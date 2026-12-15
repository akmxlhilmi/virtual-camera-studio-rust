//! Media Foundation Source Reader → RGBA frames (software path).

use std::{path::Path, time::Duration};
use windows::{
    Win32::Media::MediaFoundation::*,
    Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, StructuredStorage::PROPVARIANT},
    core::{GUID, HSTRING, Interface, Result},
};

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// Tightly packed RGBA8.
    pub rgba: Vec<u8>,
    pub pts: Duration,
}

/// COM + MF for the calling thread. Never shut down: lives for the process.
pub fn init_thread() -> Result<()> {
    unsafe {
        // Already-initialized results are fine here.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)
    }
}

pub struct Decoder {
    reader: IMFSourceReader,
    /// Visible size (display aperture), what callers see.
    pub width: u32,
    pub height: u32,
    /// Full decoded surface width and aperture offset (H.264 pads to 16 px).
    surface_width: u32,
    crop_x: u32,
    crop_y: u32,
    pub duration: Duration,
}

// The source reader is created in the MTA (init_thread) and is free-threaded; the loader
// prepares a Decoder and hands it to the engine thread, which then uses it exclusively.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn open(path: &Path) -> Result<Self> {
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 2)?;
            let attrs = attrs.unwrap();
            // Lets the reader convert YUV → RGB32 for us; the advanced processor is the faster
            // (multithreaded) converter, and hardware decoders may be used when present.
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
            let reader = MFCreateSourceReaderFromURL(&HSTRING::from(path.as_os_str()), &attrs)?;

            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(STREAM, true)?;
            let mt = MFCreateMediaType()?;
            mt.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            mt.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            reader.SetCurrentMediaType(STREAM, None, &mt)?;

            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|pv| u64::try_from(&pv).ok())
                .map_or(Duration::ZERO, |hns| Duration::from_nanos(hns * 100));

            let mut d = Self { reader, width: 0, height: 0, surface_width: 0, crop_x: 0, crop_y: 0, duration };
            d.read_media_type()?;
            Ok(d)
        }
    }

    fn read_media_type(&mut self) -> Result<()> {
        unsafe {
            let mt = self.reader.GetCurrentMediaType(STREAM)?;
            let size = mt.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as u32, size as u32);
            self.surface_width = w;
            (self.width, self.height, self.crop_x, self.crop_y) = (w, h, 0, 0);

            let mut area = MFVideoArea::default();
            let bytes = std::slice::from_raw_parts_mut(&mut area as *mut _ as *mut u8, size_of::<MFVideoArea>());
            if mt.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, bytes, None).is_ok() {
                let (x, y) = (area.OffsetX.value.max(0) as u32, area.OffsetY.value.max(0) as u32);
                let (aw, ah) = (area.Area.cx.max(0) as u32, area.Area.cy.max(0) as u32);
                if aw > 0 && ah > 0 && x + aw <= w && y + ah <= h {
                    (self.width, self.height, self.crop_x, self.crop_y) = (aw, ah, x, y);
                }
            }
            Ok(())
        }
    }

    /// Next decoded frame, or `None` at end of stream.
    pub fn read_frame(&mut self) -> Result<Option<Frame>> {
        unsafe {
            loop {
                let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
                self.reader.ReadSample(STREAM, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                    self.read_media_type()?;
                }
                let Some(sample) = sample else { continue }; // stream tick / gap
                let rgba = self.copy_sample(&sample)?;
                return Ok(Some(Frame {
                    width: self.width,
                    height: self.height,
                    rgba,
                    pts: Duration::from_nanos(ts.max(0) as u64 * 100),
                }));
            }
        }
    }

    unsafe fn copy_sample(&self, sample: &IMFSample) -> Result<Vec<u8>> {
        unsafe {
            let buf = sample.ConvertToContiguousBuffer()?;
            if let Ok(b2) = buf.cast::<IMF2DBuffer>() {
                // Lock2D gives the first visible row and a signed pitch (negative = bottom-up).
                let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
                b2.Lock2D(&mut p, &mut pitch)?;
                let out = self.copy_rows(p, pitch as isize);
                b2.Unlock2D()?;
                Ok(out)
            } else {
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buf.Lock(&mut p, None, Some(&mut len))?;
                let pitch = self.surface_width as usize * 4;
                let needed = pitch * (self.crop_y + self.height) as usize;
                let out = if (len as usize) >= needed {
                    Ok(self.copy_rows(p, pitch as isize))
                } else {
                    Err(windows::Win32::Foundation::E_UNEXPECTED.into())
                };
                buf.Unlock()?;
                out
            }
        }
    }

    /// BGRX rows → packed RGBA, cropped to the display aperture.
    fn copy_rows(&self, base: *mut u8, pitch: isize) -> Vec<u8> {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = vec![0u8; w * h * 4];
        for y in 0..h {
            // SAFETY: MF guarantees `pitch` * surface height bytes from `base`; aperture is inside the surface.
            let row = unsafe {
                std::slice::from_raw_parts(base.offset((y as isize + self.crop_y as isize) * pitch + self.crop_x as isize * 4), w * 4)
            };
            for (dst, src) in out[y * w * 4..(y + 1) * w * 4].chunks_exact_mut(4).zip(row.chunks_exact(4)) {
                dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
            }
        }
        out
    }

    pub fn seek(&mut self, pos: Duration) -> Result<()> {
        unsafe {
            let pv = PROPVARIANT::from((pos.as_nanos() / 100) as i64);
            self.reader.SetCurrentPosition(&GUID::zeroed(), &pv)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/test_clip.mp4")
    }

    #[test]
    fn decodes_test_clip() {
        init_thread().unwrap();
        // 320x180 H.264 is padded to 192 rows internally; aperture must crop it back.
        let mut d = Decoder::open(&clip()).unwrap();
        assert_eq!((d.width, d.height), (320, 180));
        assert!((d.duration.as_secs_f64() - 2.0).abs() < 0.1, "{:?}", d.duration);

        let mut n = 0;
        while let Some(f) = d.read_frame().unwrap() {
            assert_eq!(f.rgba.len(), 320 * 180 * 4);
            n += 1;
        }
        assert!((58..=62).contains(&n), "{n} frames");

        d.seek(Duration::from_secs(1)).unwrap();
        let f = d.read_frame().unwrap().unwrap();
        assert!(f.pts <= Duration::from_secs(1), "seek lands at or before target, got {:?}", f.pts);
    }

    #[test]
    fn missing_file_errors() {
        init_thread().unwrap();
        assert!(Decoder::open(Path::new("Z:/does/not/exist.mp4")).is_err());
    }
}
