//! Local capture harness: opens the virtual camera like any camera app and checks the stream.
//!   cargo run --release -p video-engine --example capture_probe [frames]
//! Exit code 0 = frames in a supported mode arrived with monotonic timestamps; the negotiated
//! format and measured FPS are printed so they can be checked against the studio's output setting.

use std::time::{Duration, Instant};
use windows::{Win32::Media::MediaFoundation::*, core::Result};

fn main() {
    let frames: usize = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(90);
    match probe(frames) {
        Ok(()) => println!("PASS"),
        Err(e) => {
            eprintln!("FAIL: {e}");
            std::process::exit(1);
        }
    }
}

fn probe(frames: usize) -> Result<()> {
    video_engine::decoder::init_thread()?;
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.unwrap();
        attrs.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut count) = (std::ptr::null_mut(), 0u32);
        MFEnumDeviceSources(&attrs, &mut list, &mut count)?;
        let devices = std::slice::from_raw_parts(list, count as usize);

        let mut found = None;
        for d in devices.iter().flatten() {
            let (mut name, mut len) = (windows::core::PWSTR::null(), 0);
            d.GetAllocatedString(&MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME, &mut name, &mut len)?;
            let name = name.to_string().unwrap_or_default();
            println!("camera: {name}");
            if name.contains(video_engine::CAMERA_NAME) {
                found = Some(d.clone());
            }
        }
        let Some(dev) = found else {
            return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "virtual camera not found (is the app's camera started?)"));
        };

        let source: IMFMediaSource = dev.ActivateObject()?;
        let reader = MFCreateSourceReaderFromMediaSource(&source, None)?;
        let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
        let mt = reader.GetCurrentMediaType(stream)?;
        let size = mt.GetUINT64(&MF_MT_FRAME_SIZE)?;
        let subtype = mt.GetGUID(&MF_MT_SUBTYPE)?;
        let (w, h) = ((size >> 32) as usize, size as u32 as usize);
        let rate = mt.GetUINT64(&MF_MT_FRAME_RATE)?;
        let yuv = [MFVideoFormat_NV12, MFVideoFormat_I420, MFVideoFormat_YUY2, MFVideoFormat_YV12].contains(&subtype);
        println!("format: {w}x{h} @ {}/{} fps, YUV 4:2:0/4:2:2: {yuv}", rate >> 32, rate as u32);
        let mode = video_engine::Mode { width: w as u32, height: h as u32, fps: ((rate >> 32) / (rate as u32).max(1) as u64) as u32 };
        if !yuv || !mode.is_supported() {
            return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, format!("unexpected format {mode:?}")));
        }

        let started = Instant::now();
        let (mut last_ts, mut got, mut distinct, mut prev_luma) = (i64::MIN, 0usize, 0usize, u64::MAX);
        while got < frames && started.elapsed() < Duration::from_secs(20) {
            let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
            reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
            let Some(sample) = sample else { continue };
            if ts <= last_ts {
                return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, format!("timestamp went backwards: {last_ts} -> {ts}")));
            }
            last_ts = ts;
            let buf = sample.ConvertToContiguousBuffer()?;
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            buf.Lock(&mut p, None, Some(&mut len))?;
            let y = std::slice::from_raw_parts(p, (len as usize).min(w * h));
            let luma = y.iter().step_by(97).map(|&v| v as u64).sum::<u64>();
            if got + 1 == frames && let Ok(path) = std::env::var("PROBE_SNAPSHOT") {
                save_gray_bmp(&path, y, w, h);
                println!("snapshot (luma) written to {path}");
            }
            buf.Unlock()?;
            if luma != prev_luma {
                distinct += 1;
                prev_luma = luma;
            }
            got += 1;
        }
        let secs = started.elapsed().as_secs_f64();
        println!("frames: {got} in {secs:.2}s = {:.1} fps, {distinct} distinct pictures", got as f64 / secs);
        let _ = source.Shutdown();
        if got < frames {
            return Err(windows::core::Error::new(windows::Win32::Foundation::E_FAIL, "too few frames"));
        }
        Ok(())
    }
}

/// Luma plane as a 24-bit grey BMP, to eyeball what a camera app receives.
fn save_gray_bmp(path: &str, y: &[u8], w: usize, h: usize) {
    let row = (w * 3 + 3) & !3;
    let size = 54 + row * h;
    let mut b = Vec::with_capacity(size);
    b.extend_from_slice(b"BM");
    for v in [size as u32, 0, 54, 40, w as u32, h as u32] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&24u16.to_le_bytes());
    b.extend_from_slice(&[0u8; 24]);
    for r in (0..h).rev() {
        for x in 0..w {
            let v = y.get(r * w + x).copied().unwrap_or(0);
            b.extend_from_slice(&[v, v, v]);
        }
        b.resize(b.len() + row - w * 3, 0);
    }
    let _ = std::fs::write(path, b);
}
