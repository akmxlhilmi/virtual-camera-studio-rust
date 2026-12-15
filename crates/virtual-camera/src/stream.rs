//! The single NV12 1280x720@30 video stream. Pulls the latest frame from shared memory on
//! every RequestSample; shows an animated idle pattern when the desktop app is not producing.

use shared_memory::{FPS, FRAME_LEN, HEIGHT, Read, SharedFrames, WIDTH};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use windows::{
    Win32::Foundation::S_OK,
    Win32::Media::KernelStreaming::PINNAME_VIDEO_CAPTURE,
    Win32::Media::MediaFoundation::*,
    Win32::System::Com::StructuredStorage::PROPVARIANT,
    core::{ComObject, GUID, IUnknown, Interface, Ref, Result, implement},
};

const SAMPLE_DURATION: i64 = 10_000_000 / FPS as i64; // 100 ns units

/// Frame source for the stream: shared memory when the app is producing, idle pattern otherwise.
struct Feed {
    shared: Option<SharedFrames>,
    last_try: Option<Instant>,
    nv12: Vec<u8>,
    last_seq: u64,
    live: bool,
    tick: u64,
}

impl Feed {
    fn new() -> Self {
        Self { shared: None, last_try: None, nv12: vec![0; FRAME_LEN], last_seq: 0, live: false, tick: 0 }
    }

    fn next(&mut self) -> &[u8] {
        self.tick += 1;
        if self.shared.is_none() && self.last_try.is_none_or(|t| t.elapsed() > Duration::from_secs(1)) {
            self.last_try = Some(Instant::now());
            match SharedFrames::create() {
                Ok(s) => {
                    crate::log(format!("frame mapping ready: {}", s.name));
                    self.shared = Some(s);
                }
                Err(e) => crate::log(format!("frame mapping unavailable: {e}")),
            }
        }
        let read = self.shared.as_ref().map(|s| s.read(self.last_seq, &mut self.nv12));
        let live = match read {
            Some(Read::New(seq)) => {
                self.last_seq = seq;
                true
            }
            Some(Read::Unchanged) => true,
            _ => false,
        };
        if live != self.live {
            crate::log(if live { "producer connected" } else { "producer gone: idle pattern" });
            self.live = live;
            self.last_seq = 0; // force a fresh copy on reconnect
        }
        if !live {
            idle_pattern(&mut self.nv12, self.tick);
        }
        &self.nv12
    }
}

/// Dark slate with a sweeping bar so a consumer can see the camera is alive.
fn idle_pattern(nv12: &mut [u8], tick: u64) {
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    let (y_plane, uv) = nv12.split_at_mut(w * h);
    y_plane.fill(40);
    uv.fill(128);
    let x0 = (tick as usize * 8) % w;
    for row in y_plane.chunks_exact_mut(w).skip(h / 2 - 20).take(40) {
        for x in x0..(x0 + 48).min(w) {
            row[x] = 200;
        }
    }
}

struct Inner {
    parent: Option<IMFMediaSource>,
    queue: Option<IMFMediaEventQueue>,
    attrs: IMFAttributes,
    sd: Option<IMFStreamDescriptor>,
    media_type: IMFMediaType,
    allocator: Option<IMFVideoSampleAllocator>,
    allocator_ready: bool,
    state: MF_STREAM_STATE,
    selected: bool,
    shutdown: bool,
    feed: Feed,
}

#[implement(IMFMediaStream2)]
pub struct Stream {
    inner: Mutex<Inner>,
    /// When the next sample is due; keeps delivery at FPS however fast the consumer asks.
    next_due: Mutex<Instant>,
}

const FRAME_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / FPS as u64);

/// How long to wait before the next sample, advancing the schedule. Resyncs after a stall
/// instead of bursting to catch up.
fn pace(next_due: &mut Instant, now: Instant) -> Duration {
    let due = if *next_due + FRAME_INTERVAL < now { now } else { *next_due };
    *next_due = due + FRAME_INTERVAL;
    due.saturating_duration_since(now)
}

unsafe fn set_stream_attrs(a: &IMFAttributes) -> Result<()> {
    unsafe {
        a.SetGUID(&MF_DEVICESTREAM_STREAM_CATEGORY, &PINNAME_VIDEO_CAPTURE)?;
        a.SetUINT32(&MF_DEVICESTREAM_STREAM_ID, 0)?;
        a.SetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED, 1)?;
        a.SetUINT32(&MF_DEVICESTREAM_ATTRIBUTE_FRAMESOURCE_TYPES, MFFrameSourceTypes_Color.0 as u32)
    }
}

pub fn nv12_media_type() -> Result<IMFMediaType> {
    unsafe {
        let mt = MFCreateMediaType()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mt.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, ((WIDTH as u64) << 32) | HEIGHT as u64)?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, ((FPS as u64) << 32) | 1)?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        mt.SetUINT32(&MF_MT_AVG_BITRATE, (FRAME_LEN as u32) * 8 * FPS)?;
        Ok(mt)
    }
}

impl Stream {
    pub fn create(parent: IMFMediaSource) -> Result<ComObject<Stream>> {
        unsafe {
            let media_type = nv12_media_type()?;
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 4)?;
            let attrs = attrs.unwrap();
            set_stream_attrs(&attrs)?;
            let sd = MFCreateStreamDescriptor(0, &[Some(media_type.clone())])?;
            sd.GetMediaTypeHandler()?.SetCurrentMediaType(&media_type)?;
            set_stream_attrs(&sd)?;
            Ok(ComObject::new(Stream {
                next_due: Mutex::new(Instant::now()),
                inner: Mutex::new(Inner {
                    parent: Some(parent),
                    queue: Some(MFCreateEventQueue()?),
                    attrs,
                    sd: Some(sd),
                    media_type,
                    allocator: None,
                    allocator_ready: false,
                    state: MF_STREAM_STATE_STOPPED,
                    selected: false,
                    shutdown: false,
                    feed: Feed::new(),
                }),
            }))
        }
    }

    pub fn descriptor(&self) -> IMFStreamDescriptor {
        self.inner.lock().unwrap().sd.clone().expect("descriptor before shutdown")
    }

    pub fn attributes(&self) -> IMFAttributes {
        self.inner.lock().unwrap().attrs.clone()
    }

    pub fn is_selected(&self) -> bool {
        self.inner.lock().unwrap().selected
    }

    pub fn set_allocator(&self, a: IMFVideoSampleAllocator) -> Result<()> {
        let mut i = self.inner.lock().unwrap();
        if i.state == MF_STREAM_STATE_RUNNING {
            return Err(MF_E_INVALIDREQUEST.into());
        }
        i.allocator = Some(a);
        i.allocator_ready = false;
        Ok(())
    }

    pub fn start(&self, send_event: bool) -> Result<()> {
        let mut i = self.inner.lock().unwrap();
        i.selected = true;
        Self::run(&mut i, send_event)
    }

    fn run(i: &mut Inner, send_event: bool) -> Result<()> {
        if i.shutdown {
            return Err(MF_E_SHUTDOWN.into());
        }
        unsafe {
            if i.allocator.is_none() {
                // Frame Server normally provides one (SetDefaultAllocator); fall back to our own.
                let mut p = std::ptr::null_mut();
                MFCreateVideoSampleAllocatorEx(&IMFVideoSampleAllocator::IID, &mut p)?;
                i.allocator = Some(IMFVideoSampleAllocator::from_raw(p));
                crate::log("using own sample allocator");
            }
            if !i.allocator_ready {
                i.allocator.as_ref().unwrap().InitializeSampleAllocator(10, &i.media_type)?;
                i.allocator_ready = true;
            }
            if send_event && let Some(q) = &i.queue {
                q.QueueEventParamVar(MEStreamStarted.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())?;
            }
        }
        i.state = MF_STREAM_STATE_RUNNING;
        Ok(())
    }

    pub fn stop(&self, send_event: bool) -> Result<()> {
        let mut i = self.inner.lock().unwrap();
        i.selected = false;
        i.state = MF_STREAM_STATE_STOPPED;
        if send_event && let Some(q) = &i.queue {
            unsafe { q.QueueEventParamVar(MEStreamStopped.0 as u32, &GUID::zeroed(), S_OK, std::ptr::null())? };
        }
        Ok(())
    }

    pub fn shutdown(&self) {
        let mut i = self.inner.lock().unwrap();
        i.shutdown = true;
        i.state = MF_STREAM_STATE_STOPPED;
        if let Some(q) = i.queue.take() {
            let _ = unsafe { q.Shutdown() };
        }
        if let Some(a) = i.allocator.take() {
            let _ = unsafe { a.UninitializeSampleAllocator() };
        }
        (i.parent, i.sd) = (None, None);
    }
}

impl Stream_Impl {
    fn queue(&self) -> Result<IMFMediaEventQueue> {
        self.inner.lock().unwrap().queue.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }
}

/// Copy a packed NV12 frame into a (possibly padded) locked MF buffer.
unsafe fn write_nv12(src: &[u8], scan0: *mut u8, pitch: i32, start: *mut u8, len: u32) -> Result<()> {
    let (w, h) = (WIDTH as usize, HEIGHT as usize);
    let pitch = pitch as isize;
    let needed = (scan0 as isize - start as isize) + pitch * (h as isize * 3 / 2);
    if pitch < w as isize || needed > len as isize {
        return Err(MF_E_BUFFERTOOSMALL.into());
    }
    for row in 0..h * 3 / 2 {
        // Y rows, then the interleaved UV rows directly after (NV12 layout).
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr().add(row * w), scan0.offset(row as isize * pitch), w) };
    }
    Ok(())
}

impl IMFMediaEventGenerator_Impl for Stream_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        let q = self.queue()?;
        unsafe { q.GetEvent(flags.0 as u32) }
    }
    fn BeginGetEvent(&self, callback: Ref<IMFAsyncCallback>, state: Ref<IUnknown>) -> Result<()> {
        unsafe { self.queue()?.BeginGetEvent(callback.as_ref(), state.as_ref()) }
    }
    fn EndGetEvent(&self, result: Ref<IMFAsyncResult>) -> Result<IMFMediaEvent> {
        unsafe { self.queue()?.EndGetEvent(result.as_ref()) }
    }
    fn QueueEvent(&self, met: u32, ext: *const GUID, hr: windows::core::HRESULT, value: *const PROPVARIANT) -> Result<()> {
        unsafe { self.queue()?.QueueEventParamVar(met, ext, hr, value) }
    }
}

impl IMFMediaStream_Impl for Stream_Impl {
    fn GetMediaSource(&self) -> Result<IMFMediaSource> {
        self.inner.lock().unwrap().parent.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }

    fn GetStreamDescriptor(&self) -> Result<IMFStreamDescriptor> {
        self.inner.lock().unwrap().sd.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }

    fn RequestSample(&self, token: Ref<IUnknown>) -> Result<()> {
        // shortcut: sleeps on the caller's (Frame Server worker) thread, outside our state lock;
        // move to an MF work queue timer if a consumer ever needs non-blocking RequestSample.
        let wait = pace(&mut self.next_due.lock().unwrap(), Instant::now());
        std::thread::sleep(wait);
        let mut i = self.inner.lock().unwrap();
        if i.shutdown {
            return Err(MF_E_SHUTDOWN.into());
        }
        if i.state != MF_STREAM_STATE_RUNNING {
            return Err(MF_E_INVALIDREQUEST.into());
        }
        unsafe {
            let sample = i.allocator.as_ref().ok_or(windows::core::Error::from(MF_E_NOT_INITIALIZED))?.AllocateSample()?;
            let media_buffer = sample.GetBufferByIndex(0)?;
            let buffer: IMF2DBuffer2 = media_buffer.cast()?;
            let (mut scan0, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
            buffer.Lock2DSize(MF2DBuffer_LockFlags_Write, &mut scan0, &mut pitch, &mut start, &mut len)?;
            let written = write_nv12(i.feed.next(), scan0, pitch, start, len);
            buffer.Unlock2D()?;
            written?;
            // Recycled samples keep a stale/zero length otherwise.
            media_buffer.SetCurrentLength(buffer.GetContiguousLength()?)?;
            sample.SetSampleTime(MFGetSystemTime())?;
            sample.SetSampleDuration(SAMPLE_DURATION)?;
            if let Some(t) = token.as_ref() {
                sample.SetUnknown(&MFSampleExtension_Token, t)?;
            }
            let q = i.queue.clone().ok_or(windows::core::Error::from(MF_E_SHUTDOWN))?;
            q.QueueEventParamUnk(MEMediaSample.0 as u32, &GUID::zeroed(), S_OK, &sample)
        }
    }
}

impl IMFMediaStream2_Impl for Stream_Impl {
    fn SetStreamState(&self, value: MF_STREAM_STATE) -> Result<()> {
        let mut i = self.inner.lock().unwrap();
        if value == i.state {
            return Ok(());
        }
        match value {
            MF_STREAM_STATE_PAUSED if i.state == MF_STREAM_STATE_RUNNING => {
                i.state = value;
                Ok(())
            }
            MF_STREAM_STATE_RUNNING => Stream::run(&mut i, false),
            MF_STREAM_STATE_STOPPED => {
                i.state = value;
                Ok(())
            }
            _ => Err(MF_E_INVALID_STATE_TRANSITION.into()),
        }
    }

    fn GetStreamState(&self) -> Result<MF_STREAM_STATE> {
        Ok(self.inner.lock().unwrap().state)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_nv12_respects_pitch_and_bounds() {
        let src: Vec<u8> = (0..FRAME_LEN).map(|i| (i % 253) as u8).collect();
        let pitch = WIDTH as usize + 64;
        let mut dst = vec![0u8; pitch * HEIGHT as usize * 3 / 2];
        let p = dst.as_mut_ptr();
        unsafe { write_nv12(&src, p, pitch as i32, p, dst.len() as u32).unwrap() };
        let w = WIDTH as usize;
        assert_eq!(&dst[pitch * 5..pitch * 5 + w], &src[w * 5..w * 6]);
        let uv_row = HEIGHT as usize + 3; // a chroma row
        assert_eq!(&dst[pitch * uv_row..pitch * uv_row + w], &src[w * uv_row..w * (uv_row + 1)]);
        assert!(unsafe { write_nv12(&src, p, pitch as i32, p, 100) }.is_err());
    }

    #[test]
    fn pacing_holds_fps_and_resyncs_after_stall() {
        let t0 = Instant::now();
        let mut next = t0;
        assert_eq!(pace(&mut next, t0), Duration::ZERO); // first frame immediately
        assert_eq!(pace(&mut next, t0), FRAME_INTERVAL); // eager consumer waits one interval
        // After a long stall: deliver now, no burst of catch-up frames.
        let late = t0 + Duration::from_secs(5);
        assert_eq!(pace(&mut next, late), Duration::ZERO);
        assert_eq!(pace(&mut next, late), FRAME_INTERVAL);
    }

    #[test]
    fn idle_pattern_moves() {
        let (mut a, mut b) = (vec![0u8; FRAME_LEN], vec![0u8; FRAME_LEN]);
        idle_pattern(&mut a, 1);
        idle_pattern(&mut b, 2);
        assert_ne!(a, b);
    }
}
