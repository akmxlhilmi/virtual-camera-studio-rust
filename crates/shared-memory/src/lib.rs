//! Frame transport between the desktop app (producer) and the camera source DLL (consumer).
//!
//! Layout of the mapping: a 4 KiB [`Header`] followed by one NV12 frame.
//! Publication uses a seqlock: `seq` is odd while the producer writes, even when the frame is
//! consistent. The reader copies the frame and retries if `seq` moved, so it never keeps a torn
//! frame. Only atomics and plain bytes live in the mapping; no pointers cross processes.
//!
//! The camera DLL creates the mapping: it runs as LocalService in the Frame Server, which holds
//! SeCreateGlobalPrivilege, while a normal desktop app does not. The app opens it when it appears.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use windows::{
    Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree},
    Win32::Security::{
        Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1},
        PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    },
    Win32::System::Memory::{
        CreateFileMappingW, FILE_MAP_ALL_ACCESS, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
        MapViewOfFile, OpenFileMappingW, PAGE_READWRITE, UnmapViewOfFile,
    },
    Win32::System::SystemInformation::GetTickCount64,
    core::{GUID, HSTRING, Result, w},
};

/// COM class of the camera media source (the DLL) and the id passed to MFCreateVirtualCamera.
pub const CLSID: GUID = GUID::from_u128(0xB2115BE6_510B_4E68_938E_0B086B79D8C8);
pub const CLSID_STR: &str = "{B2115BE6-510B-4E68-938E-0B086B79D8C8}";
pub const CAMERA_NAME: &str = "Rust Virtual Camera";

pub const WIDTH: u32 = 1280;
pub const HEIGHT: u32 = 720;
pub const FPS: u32 = 30;
pub const FRAME_LEN: usize = (WIDTH * HEIGHT * 3 / 2) as usize;

pub const MAGIC: u32 = u32::from_le_bytes(*b"RVCF");
pub const VERSION: u32 = 1;
pub const FOURCC_NV12: u32 = u32::from_le_bytes(*b"NV12");
const HEADER_SIZE: usize = 4096;
const MAP_SIZE: usize = HEADER_SIZE + FRAME_LEN;
/// A producer or consumer silent for longer than this is treated as gone.
pub const STALE_MS: u64 = 1000;

const NAMES: [&str; 2] = ["Global\\RustVirtualCameraFrames", "Local\\RustVirtualCameraFrames"];
// SYSTEM, LocalService, admins: full; interactive users (the app): read/write. Nobody else.
const SDDL: windows::core::PCWSTR = w!("D:P(A;;GA;;;SY)(A;;GA;;;LS)(A;;GA;;;BA)(A;;GRGW;;;IU)");

#[repr(C)]
pub struct Header {
    pub magic: AtomicU32,
    pub version: AtomicU32,
    pub width: AtomicU32,
    pub height: AtomicU32,
    pub fourcc: AtomicU32,
    pub frame_len: AtomicU32,
    pub seq: AtomicU64,
    /// GetTickCount64() of the producer's last output tick (system-wide clock).
    pub producer_heartbeat_ms: AtomicU64,
    /// GetTickCount64() of the consumer's last frame request.
    pub consumer_heartbeat_ms: AtomicU64,
}
const _: () = assert!(size_of::<Header>() <= HEADER_SIZE);

#[derive(Debug, PartialEq, Eq)]
pub enum Read {
    /// A new consistent frame was copied out; carries its sequence number.
    New(u64),
    /// Producer is alive but has not published anything newer.
    Unchanged,
    /// No producer heartbeat recently (app closed or never connected).
    NoProducer,
    /// Header does not describe a frame this build understands.
    Invalid,
}

pub struct SharedFrames {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    pub name: &'static str,
}

// The view is plain shared memory accessed only through atomics / raw copies.
unsafe impl Send for SharedFrames {}
unsafe impl Sync for SharedFrames {}

fn now_ms() -> u64 {
    unsafe { GetTickCount64() }
}

impl SharedFrames {
    /// Consumer side (camera DLL): create, preferring the cross-session Global namespace.
    pub fn create() -> Result<Self> {
        let mut last = None;
        for name in NAMES {
            match Self::create_named(name) {
                Ok(s) => return Ok(s),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap())
    }

    /// Producer side (desktop app): open whichever namespace the camera created.
    pub fn open() -> Result<Self> {
        let mut last = None;
        for name in NAMES {
            match Self::open_named(name) {
                Ok(s) => return Ok(s),
                Err(e) => last = Some(e),
            }
        }
        Err(last.unwrap())
    }

    pub fn create_named(name: &'static str) -> Result<Self> {
        unsafe {
            let mut sd = PSECURITY_DESCRIPTOR::default();
            ConvertStringSecurityDescriptorToSecurityDescriptorW(SDDL, SDDL_REVISION_1, &mut sd, None)?;
            let sa = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            };
            let handle = CreateFileMappingW(INVALID_HANDLE_VALUE, Some(&sa), PAGE_READWRITE, 0, MAP_SIZE as u32, &HSTRING::from(name));
            let _ = LocalFree(Some(HLOCAL(sd.0)));
            Self::map(handle?, name, FILE_MAP_ALL_ACCESS)
        }
    }

    pub fn open_named(name: &'static str) -> Result<Self> {
        unsafe {
            let access = FILE_MAP_READ | FILE_MAP_WRITE;
            let handle = OpenFileMappingW(access.0, false, &HSTRING::from(name))?;
            Self::map(handle, name, access)
        }
    }

    unsafe fn map(handle: HANDLE, name: &'static str, access: windows::Win32::System::Memory::FILE_MAP) -> Result<Self> {
        unsafe {
            let view = MapViewOfFile(handle, access, 0, 0, MAP_SIZE);
            if view.Value.is_null() {
                let e = windows::core::Error::from_thread();
                let _ = CloseHandle(handle);
                return Err(e);
            }
            Ok(Self { handle, view, name })
        }
    }

    pub fn header(&self) -> &Header {
        // SAFETY: the view is MAP_SIZE bytes, page aligned, and Header is all atomics.
        unsafe { &*(self.view.Value as *const Header) }
    }

    fn data(&self) -> *mut u8 {
        unsafe { (self.view.Value as *mut u8).add(HEADER_SIZE) }
    }

    /// Producer: publish one NV12 frame.
    pub fn publish(&self, nv12: &[u8]) {
        assert_eq!(nv12.len(), FRAME_LEN);
        let h = self.header();
        h.width.store(WIDTH, Ordering::Relaxed);
        h.height.store(HEIGHT, Ordering::Relaxed);
        h.fourcc.store(FOURCC_NV12, Ordering::Relaxed);
        h.frame_len.store(FRAME_LEN as u32, Ordering::Relaxed);
        h.version.store(VERSION, Ordering::Relaxed);
        h.magic.store(MAGIC, Ordering::Relaxed);
        let s = h.seq.load(Ordering::Relaxed) | 1; // odd: writing
        h.seq.store(s, Ordering::Relaxed);
        fence(Ordering::Release);
        unsafe { std::ptr::copy_nonoverlapping(nv12.as_ptr(), self.data(), FRAME_LEN) };
        h.seq.store(s + 1, Ordering::Release);
        self.heartbeat();
    }

    /// Producer: "still alive" even when the picture did not change.
    pub fn heartbeat(&self) {
        self.header().producer_heartbeat_ms.store(now_ms(), Ordering::Release);
    }

    pub fn consumer_alive(&self) -> bool {
        now_ms().saturating_sub(self.header().consumer_heartbeat_ms.load(Ordering::Acquire)) < STALE_MS
    }

    /// Consumer: copy the latest frame into `out` if it is newer than `last_seq`.
    pub fn read(&self, last_seq: u64, out: &mut [u8]) -> Read {
        let h = self.header();
        h.consumer_heartbeat_ms.store(now_ms(), Ordering::Release);
        if h.magic.load(Ordering::Acquire) != MAGIC
            || h.version.load(Ordering::Relaxed) != VERSION
            || h.width.load(Ordering::Relaxed) != WIDTH
            || h.height.load(Ordering::Relaxed) != HEIGHT
            || h.fourcc.load(Ordering::Relaxed) != FOURCC_NV12
            || h.frame_len.load(Ordering::Relaxed) as usize != FRAME_LEN
            || out.len() != FRAME_LEN
        {
            return if h.magic.load(Ordering::Relaxed) == 0 { Read::NoProducer } else { Read::Invalid };
        }
        if now_ms().saturating_sub(h.producer_heartbeat_ms.load(Ordering::Acquire)) > STALE_MS {
            return Read::NoProducer;
        }
        for _ in 0..4 {
            let s1 = h.seq.load(Ordering::Acquire);
            if s1 & 1 == 1 {
                std::thread::yield_now();
                continue;
            }
            if s1 == last_seq {
                return Read::Unchanged;
            }
            // Seqlock read: may observe a concurrent write, which the seq re-check discards.
            unsafe { std::ptr::copy_nonoverlapping(self.data(), out.as_mut_ptr(), FRAME_LEN) };
            fence(Ordering::Acquire);
            if h.seq.load(Ordering::Relaxed) == s1 {
                return Read::New(s1);
            }
        }
        Read::Unchanged // writer kept us busy; keep showing the previous frame
    }
}

impl Drop for SharedFrames {
    fn drop(&mut self) {
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// RGBA → NV12, BT.601 limited range, 2x2 chroma average. `w` and `h` must be even.
pub fn rgba_to_nv12(rgba: &[u8], w: usize, h: usize, out: &mut [u8]) {
    assert!(w % 2 == 0 && h % 2 == 0 && rgba.len() >= w * h * 4 && out.len() >= w * h * 3 / 2);
    let (y_plane, uv_plane) = out.split_at_mut(w * h);
    for (i, px) in rgba.chunks_exact(4).take(w * h).enumerate() {
        let (r, g, b) = (px[0] as i32, px[1] as i32, px[2] as i32);
        y_plane[i] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
    }
    for cy in 0..h / 2 {
        for cx in 0..w / 2 {
            let (mut r, mut g, mut b) = (0i32, 0i32, 0i32);
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let p = ((cy * 2 + dy) * w + cx * 2 + dx) * 4;
                r += rgba[p] as i32;
                g += rgba[p + 1] as i32;
                b += rgba[p + 2] as i32;
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let o = cy * w + cx * 2;
            uv_plane[o] = (((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
            uv_plane[o + 1] = (((112 * r - 94 * g - 18 * b + 128) >> 8) + 128).clamp(0, 255) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_known_colours() {
        let mut out = [0u8; 6];
        for (rgb, yuv) in [([255, 255, 255], [235, 128, 128]), ([0, 0, 0], [16, 128, 128]), ([255, 0, 0], [82, 90, 240])] {
            let rgba: Vec<u8> = [rgb[0], rgb[1], rgb[2], 255].repeat(4);
            rgba_to_nv12(&rgba, 2, 2, &mut out);
            assert_eq!([out[0], out[4], out[5]], yuv, "{rgb:?}");
        }
    }

    #[test]
    fn publish_read_roundtrip() {
        // Local namespace + test-only name so this never touches a real camera mapping.
        let consumer = SharedFrames::create_named("Local\\RustVirtualCameraFramesTest").unwrap();
        let mut out = vec![0u8; FRAME_LEN];
        assert_eq!(consumer.read(0, &mut out), Read::NoProducer);

        let producer = SharedFrames::open_named("Local\\RustVirtualCameraFramesTest").unwrap();
        let frame: Vec<u8> = (0..FRAME_LEN).map(|i| (i % 251) as u8).collect();
        producer.publish(&frame);
        let Read::New(seq) = consumer.read(0, &mut out) else { panic!("expected a frame") };
        assert_eq!(out, frame);
        assert_eq!(consumer.read(seq, &mut out), Read::Unchanged);
        assert!(producer.consumer_alive());

        consumer.header().producer_heartbeat_ms.store(0, Ordering::Release);
        assert_eq!(consumer.read(seq, &mut out), Read::NoProducer);
    }
}
