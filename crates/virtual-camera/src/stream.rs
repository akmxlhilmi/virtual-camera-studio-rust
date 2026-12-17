//! The single video stream, in the mode the app asked for (320x240 up to 1080p, 15-60 FPS).
//! Advertises NV12, I420, YUY2 and YV12 and converts to whichever one the consumer selects.
//! Pulls the latest frame from shared memory on every RequestSample; shows an animated idle
//! pattern when the desktop app is not producing.

use shared_memory::{Mode, Read, SharedFrames};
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

/// Frame source for the stream: shared memory when the app is producing, idle pattern otherwise.
struct Feed {
    mode: Mode,
    shared: Option<SharedFrames>,
    last_try: Option<Instant>,
    nv12: Vec<u8>,
    last_seq: u64,
    live: bool,
    tick: u64,
}

impl Feed {
    fn new(mode: Mode) -> Self {
        Self { mode, shared: None, last_try: None, nv12: vec![0; mode.frame_len()], last_seq: 0, live: false, tick: 0 }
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
        let read = self.shared.as_ref().map(|s| s.read(self.mode, self.last_seq, &mut self.nv12));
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
            idle_pattern(&mut self.nv12, self.mode, self.tick);
        }
        &self.nv12
    }
}

/// Dark slate with a sweeping bar so a consumer can see the camera is alive.
fn idle_pattern(nv12: &mut [u8], mode: Mode, tick: u64) {
    let (w, h) = (mode.width as usize, mode.height as usize);
    let (y_plane, uv) = nv12.split_at_mut(w * h);
    y_plane.fill(40);
    uv.fill(128);
    let x0 = (tick as usize * 240 / mode.fps as usize) % w; // same speed at any fps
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
    /// The type the consumer selected; frames are converted to its subtype.
    media_type: IMFMediaType,
    /// Subtype the media type above was built for; re-checked every RequestSample.
    subtype: GUID,
    samples: u64,
    /// Reused conversion buffer for non-NV12 output.
    scratch: Vec<u8>,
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
    /// When the next sample is due; keeps delivery at the mode's rate however fast the consumer asks.
    next_due: Mutex<Instant>,
    interval: Duration,
    mode: Mode,
}

/// How long to wait before the next sample, advancing the schedule. Resyncs after a stall
/// instead of bursting to catch up.
fn pace(next_due: &mut Instant, now: Instant, interval: Duration) -> Duration {
    let due = if *next_due + interval < now { now } else { *next_due };
    *next_due = due + interval;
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

/// Subtypes offered to consumers, in preference order. WebRTC stacks pick I420 or YUY2
/// when they are available and fall back to NV12 otherwise.
pub const SUBTYPES: [GUID; 4] = [MFVideoFormat_NV12, MFVideoFormat_I420, MFVideoFormat_YUY2, MFVideoFormat_YV12];

pub fn media_type(m: Mode, subtype: &GUID) -> Result<IMFMediaType> {
    unsafe {
        let mt = MFCreateMediaType()?;
        mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        mt.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        mt.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        mt.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        mt.SetUINT64(&MF_MT_FRAME_SIZE, ((m.width as u64) << 32) | m.height as u64)?;
        mt.SetUINT64(&MF_MT_FRAME_RATE, ((m.fps as u64) << 32) | 1)?;
        mt.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        mt.SetUINT32(&MF_MT_AVG_BITRATE, (m.frame_len() as u32) * 8 * m.fps)?;
        Ok(mt)
    }
}

pub fn nv12_media_type(m: Mode) -> Result<IMFMediaType> {
    media_type(m, &MFVideoFormat_NV12)
}

impl Stream {
    pub fn create(parent: IMFMediaSource, mode: Mode) -> Result<ComObject<Stream>> {
        unsafe {
            let current = nv12_media_type(mode)?;
            // All supported subtypes are offered; the handler's current type starts as NV12.
            let mut types = Vec::with_capacity(SUBTYPES.len());
            for st in SUBTYPES {
                types.push(Some(media_type(mode, &st)?));
            }
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 4)?;
            let attrs = attrs.unwrap();
            set_stream_attrs(&attrs)?;
            let sd = MFCreateStreamDescriptor(0, &types)?;
            sd.GetMediaTypeHandler()?.SetCurrentMediaType(&current)?;
            set_stream_attrs(&sd)?;
            Ok(ComObject::new(Stream {
                next_due: Mutex::new(Instant::now()),
                interval: Duration::from_nanos(1_000_000_000 / mode.fps as u64),
                mode,
                inner: Mutex::new(Inner {
                    parent: Some(parent),
                    queue: Some(MFCreateEventQueue()?),
                    attrs,
                    sd: Some(sd),
                    media_type: current,
                    subtype: MFVideoFormat_NV12,
                    samples: 0,
                    scratch: Vec::new(),
                    allocator: None,
                    allocator_ready: false,
                    state: MF_STREAM_STATE_STOPPED,
                    selected: false,
                    shutdown: false,
                    feed: Feed::new(mode),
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
        let subtype_name = subtype_name(&i.subtype);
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
                let m = i.feed.mode;
                crate::log(format!("stream started: {subtype_name} {}x{} @ {} fps", m.width, m.height, m.fps));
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

pub fn subtype_name(st: &GUID) -> &'static str {
    if *st == MFVideoFormat_NV12 {
        "NV12"
    } else if *st == MFVideoFormat_I420 {
        "I420"
    } else if *st == MFVideoFormat_YUY2 {
        "YUY2"
    } else if *st == MFVideoFormat_YV12 {
        "YV12"
    } else {
        "unknown"
    }
}

/// Packed length of one frame in the given subtype.
pub fn frame_len(m: Mode, subtype: &GUID) -> usize {
    if *subtype == MFVideoFormat_YUY2 { m.width as usize * m.height as usize * 2 } else { m.frame_len() }
}

/// NV12 -> planar 4:2:0 (I420, or YV12 when `swap`), written packed into `dst`.
pub fn nv12_to_planar(src: &[u8], mode: Mode, dst: &mut [u8], swap: bool) {
    let (w, h) = (mode.width as usize, mode.height as usize);
    let (half_w, half_h) = (w / 2, h / 2);
    let (y, uv) = src.split_at(w * h);
    let (y_out, chroma) = dst.split_at_mut(w * h);
    y_out.copy_from_slice(y);
    let (first, second) = chroma.split_at_mut(half_w * half_h);
    let (u_out, v_out) = if swap { (second, first) } else { (first, second) };
    for (r, row) in uv.chunks_exact(w).take(half_h).enumerate() {
        for i in 0..half_w {
            u_out[r * half_w + i] = row[2 * i];
            v_out[r * half_w + i] = row[2 * i + 1];
        }
    }
}

/// NV12 -> packed 4:2:2 (YUY2), written packed into `dst`; chroma rows are duplicated.
pub fn nv12_to_yuy2(src: &[u8], mode: Mode, dst: &mut [u8]) {
    let (w, h) = (mode.width as usize, mode.height as usize);
    let (y, uv) = src.split_at(w * h);
    for row in 0..h {
        let y_row = &y[row * w..(row + 1) * w];
        let uv_row = &uv[(row / 2) * w..(row / 2 + 1) * w];
        let out = &mut dst[row * w * 2..(row + 1) * w * 2];
        for i in 0..w / 2 {
            out[4 * i] = y_row[2 * i];
            out[4 * i + 1] = uv_row[2 * i];
            out[4 * i + 2] = y_row[2 * i + 1];
            out[4 * i + 3] = uv_row[2 * i + 1];
        }
    }
}

/// Copy one row of `row_bytes` `rows` times from packed `src` into a (possibly padded) buffer.
unsafe fn copy_rows(src: &[u8], dst: *mut u8, pitch: usize, rows: usize, row_bytes: usize) {
    for r in 0..rows {
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr().add(r * row_bytes), dst.add(r * pitch), row_bytes) };
    }
}

/// Copy a packed NV12 frame into a (possibly padded) locked MF buffer.
unsafe fn write_nv12(src: &[u8], mode: Mode, scan0: *mut u8, pitch: i32, start: *mut u8, len: u32) -> Result<()> {
    let (w, h) = (mode.width as usize, mode.height as usize);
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

/// Copy a packed frame of the negotiated subtype into a (possibly padded) locked MF buffer.
unsafe fn write_frame(src: &[u8], mode: Mode, subtype: &GUID, scan0: *mut u8, pitch: i32, start: *mut u8, len: u32, scratch: &mut Vec<u8>) -> Result<()> {
    if *subtype == MFVideoFormat_NV12 {
        return unsafe { write_nv12(src, mode, scan0, pitch, start, len) };
    }
    let (w, h) = (mode.width as usize, mode.height as usize);
    let pitch = pitch as usize;
    let len = len as usize;
    let offset = scan0 as usize - start as usize;
    scratch.resize(frame_len(mode, subtype), 0);
    if *subtype == MFVideoFormat_YUY2 {
        nv12_to_yuy2(src, mode, scratch);
    } else {
        nv12_to_planar(src, mode, scratch, *subtype == MFVideoFormat_YV12);
    }
    let (rows, row_bytes) = if *subtype == MFVideoFormat_YUY2 { (h, w * 2) } else { (h * 3 / 2, w) };
    if pitch < row_bytes || offset + pitch * rows > len {
        return Err(MF_E_BUFFERTOOSMALL.into());
    }
    unsafe { copy_rows(scratch, scan0, pitch, rows, row_bytes) };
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
        let wait = pace(&mut self.next_due.lock().unwrap(), Instant::now(), self.interval);
        std::thread::sleep(wait);
        let mut i = self.inner.lock().unwrap();
        if i.shutdown {
            return Err(MF_E_SHUTDOWN.into());
        }
        if i.state != MF_STREAM_STATE_RUNNING {
            return Err(MF_E_INVALIDREQUEST.into());
        }
        // The consumer may select a different subtype after the stream started; follow it.
        unsafe {
            if let Some(sd) = &i.sd
                && let Ok(st) = sd.GetMediaTypeHandler().and_then(|h| h.GetCurrentMediaType()).and_then(|t| t.GetGUID(&MF_MT_SUBTYPE))
                && st != i.subtype
            {
                i.subtype = st;
                i.media_type = media_type(self.mode, &st)?;
                if let Some(a) = &i.allocator {
                    a.UninitializeSampleAllocator()?;
                }
                i.allocator_ready = false;
                crate::log(format!("consumer selected {}", subtype_name(&st)));
            }
        }
        if i.allocator.is_none() || !i.allocator_ready {
            Stream::run(&mut i, false)?;
        }
        unsafe {
            let sample = i.allocator.as_ref().ok_or(windows::core::Error::from(MF_E_NOT_INITIALIZED))?.AllocateSample()?;
            let media_buffer = sample.GetBufferByIndex(0)?;
            let buffer: IMF2DBuffer2 = media_buffer.cast()?;
            let (mut scan0, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
            buffer.Lock2DSize(MF2DBuffer_LockFlags_Write, &mut scan0, &mut pitch, &mut start, &mut len)?;
            let mode = self.mode;
            let Inner { feed, subtype, scratch, .. } = &mut *i;
            let written = write_frame(feed.next(), mode, subtype, scan0, pitch, start, len, scratch);
            buffer.Unlock2D()?;
            written.inspect_err(|e| {
                if i.samples == 0 {
                    crate::log(format!("first sample failed: {e} ({})", subtype_name(&i.subtype)));
                }
            })?;
            i.samples += 1;
            if i.samples.is_power_of_two() {
                crate::log(format!("{} samples delivered ({})", i.samples, subtype_name(&i.subtype)));
            }
            // Recycled samples keep a stale/zero length otherwise.
            media_buffer.SetCurrentLength(buffer.GetContiguousLength()?)?;
            sample.SetSampleTime(MFGetSystemTime())?;
            sample.SetSampleDuration(10_000_000 / mode.fps as i64)?; // 100 ns units
            if let Some(s) = &i.feed.shared {
                s.count_frame();
            }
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
        let m = Mode { width: 1920, height: 1080, fps: 60 };
        #[allow(non_snake_case)]
        let (WIDTH, HEIGHT, FRAME_LEN) = (m.width, m.height, m.frame_len());
        let src: Vec<u8> = (0..FRAME_LEN).map(|i| (i % 253) as u8).collect();
        let pitch = WIDTH as usize + 64;
        let mut dst = vec![0u8; pitch * HEIGHT as usize * 3 / 2];
        let p = dst.as_mut_ptr();
        unsafe { write_nv12(&src, m, p, pitch as i32, p, dst.len() as u32).unwrap() };
        let w = WIDTH as usize;
        assert_eq!(&dst[pitch * 5..pitch * 5 + w], &src[w * 5..w * 6]);
        let uv_row = HEIGHT as usize + 3; // a chroma row
        assert_eq!(&dst[pitch * uv_row..pitch * uv_row + w], &src[w * uv_row..w * (uv_row + 1)]);
        assert!(unsafe { write_nv12(&src, m, p, pitch as i32, p, 100) }.is_err());
    }

    #[test]
    fn pacing_holds_fps_and_resyncs_after_stall() {
        const FRAME_INTERVAL: Duration = Duration::from_nanos(1_000_000_000 / 60);
        let t0 = Instant::now();
        let mut next = t0;
        assert_eq!(pace(&mut next, t0, FRAME_INTERVAL), Duration::ZERO); // first frame immediately
        assert_eq!(pace(&mut next, t0, FRAME_INTERVAL), FRAME_INTERVAL); // eager consumer waits one interval
        // After a long stall: deliver now, no burst of catch-up frames.
        let late = t0 + Duration::from_secs(5);
        assert_eq!(pace(&mut next, late, FRAME_INTERVAL), Duration::ZERO);
        assert_eq!(pace(&mut next, late, FRAME_INTERVAL), FRAME_INTERVAL);
    }

    #[test]
    fn nv12_converts_to_i420_yv12_and_yuy2() {
        let m = Mode { width: 4, height: 4, fps: 30 };
        // Y = 16.., UV = alternating U/V pairs 100,110 / 120,130 ...
        let mut src = vec![0u8; m.frame_len()];
        for (i, v) in src.iter_mut().enumerate() {
            *v = if i < 16 { i as u8 } else { 100 + (i - 16) as u8 };
        }
        let mut i420 = vec![0u8; m.frame_len()];
        nv12_to_planar(&src, m, &mut i420, false);
        assert_eq!(&i420[..16], &src[..16], "luma is copied");
        assert_eq!(&i420[16..20], &[100, 102, 104, 106], "U plane gathers even bytes");
        assert_eq!(&i420[20..24], &[101, 103, 105, 107], "V plane gathers odd bytes");
        let mut yv12 = vec![0u8; m.frame_len()];
        nv12_to_planar(&src, m, &mut yv12, true);
        assert_eq!(&yv12[16..20], &i420[20..24]);
        assert_eq!(&yv12[20..24], &i420[16..20]);

        let mut yuy2 = vec![0u8; m.width as usize * m.height as usize * 2];
        nv12_to_yuy2(&src, m, &mut yuy2);
        let uv_row = &src[16..20];
        assert_eq!(&yuy2[..8], &[0, uv_row[0], 1, uv_row[1], 2, uv_row[2], 3, uv_row[3]]);
        assert_eq!(&yuy2[8..16], &[4, uv_row[0], 5, uv_row[1], 6, uv_row[2], 7, uv_row[3]], "second luma row reuses chroma row 0");
        assert_eq!(&yuy2[16..24], &[8, 104, 9, 105, 10, 106, 11, 107], "third luma row uses chroma row 1");
    }

    #[test]
    fn write_frame_respects_subtype_pitch_and_bounds() {
        let m = Mode { width: 4, height: 4, fps: 30 };
        let src = vec![0x7Fu8; m.frame_len()];
        let pitch = 16usize;
        let mut dst = vec![0u8; pitch * 6];
        let p = dst.as_mut_ptr();
        let mut scratch = Vec::new();
        // I420: 6 rows of 4 bytes, padded to a 16-byte pitch.
        unsafe { write_frame(&src, m, &MFVideoFormat_I420, p, pitch as i32, p, dst.len() as u32, &mut scratch).unwrap() };
        assert_eq!(&dst[..4], &[0x7F; 4]);
        assert_eq!(&dst[4..pitch], &[0u8; 12], "padding is untouched");
        assert_eq!(&dst[pitch * 5..pitch * 5 + 4], &[0x7F; 4]);
        // Too small for YUY2 (needs 8 bytes per row).
        let mut small = vec![0u8; 8];
        let q = small.as_mut_ptr();
        assert!(unsafe { write_frame(&src, m, &MFVideoFormat_YUY2, q, 8, q, small.len() as u32, &mut scratch) }.is_err());
        assert_eq!(subtype_name(&MFVideoFormat_I420), "I420");
    }

    #[test]
    fn idle_pattern_moves() {
        let m = Mode::DEFAULT;
        let (mut a, mut b) = (vec![0u8; m.frame_len()], vec![0u8; m.frame_len()]);
        idle_pattern(&mut a, m, 1);
        idle_pattern(&mut b, m, 2);
        assert_ne!(a, b);
    }
}
