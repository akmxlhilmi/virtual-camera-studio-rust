//! Registers and starts the Windows virtual camera (session lifetime: removed when stopped or
//! when this process exits). Runs on its own thread because MFCreateVirtualCamera can block
//! (e.g. on a camera-privacy consent prompt) and must not stall frame output.

use crossbeam_channel::{Sender, bounded};
use std::{
    sync::{Arc, Mutex},
    thread::JoinHandle,
};
use windows::{Win32::Media::MediaFoundation::*, core::HSTRING};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CameraState {
    #[default]
    Off,
    Starting,
    On,
    Error(String),
}

#[derive(Default)]
pub struct VirtualCamera {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
    state: Arc<Mutex<CameraState>>,
}

impl VirtualCamera {
    pub fn state(&self) -> CameraState {
        self.state.lock().unwrap().clone()
    }

    pub fn is_running(&self) -> bool {
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    /// Starts a camera that offers `mode`; the source DLL reads it from the camera's attributes.
    pub fn start(&mut self, mode: shared_memory::Mode) {
        if self.is_running() {
            return;
        }
        let (tx, rx) = bounded::<()>(1);
        let state = self.state.clone();
        *state.lock().unwrap() = CameraState::Starting;
        self.stop = Some(tx);
        self.thread = Some(std::thread::spawn(move || {
            let set = |s| *state.lock().unwrap() = s;
            let cam = match create_and_start(mode) {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!("virtual camera: {e}");
                    return set(CameraState::Error(describe(&e)));
                }
            };
            set(CameraState::On);
            let _ = rx.recv(); // until stop() or drop
            unsafe {
                let _ = cam.Stop();
                let _ = cam.Remove();
                let _ = cam.Shutdown();
            }
            set(CameraState::Off);
        }));
    }

    pub fn stop(&mut self) {
        self.stop.take(); // disconnects the channel, waking the thread
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        let mut s = self.state.lock().unwrap();
        if matches!(*s, CameraState::Error(_)) {
            *s = CameraState::Off;
        }
    }
}

impl Drop for VirtualCamera {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_and_start(mode: shared_memory::Mode) -> windows::core::Result<IMFVirtualCamera> {
    crate::decoder::init_thread()?;
    unsafe {
        let cam = MFCreateVirtualCamera(
            MFVirtualCameraType_SoftwareCameraSource,
            MFVirtualCameraLifetime_Session,
            MFVirtualCameraAccess_CurrentUser,
            &HSTRING::from(shared_memory::CAMERA_NAME),
            &HSTRING::from(shared_memory::CLSID_STR),
            None,
        )?;
        cam.SetUINT64(&shared_memory::ATTR_MODE, mode.pack())?;
        cam.Start(None)?;
        Ok(cam)
    }
}

fn describe(e: &windows::core::Error) -> String {
    const REGDB_E_CLASSNOTREG: i32 = 0x80040154_u32 as i32;
    match e.code().0 {
        REGDB_E_CLASSNOTREG => "Camera source DLL is not registered. Run scripts\\install-camera.ps1 as administrator.".into(),
        _ => format!("Could not start virtual camera: {}", e.message()),
    }
}
