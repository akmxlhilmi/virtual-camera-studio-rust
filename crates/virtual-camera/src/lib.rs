//! VirtualCameraSource.dll: the Media Foundation camera source that Windows Frame Server loads
//! for the "HD Webcam" (identity rotates per reset). Behaviour follows Microsoft's Windows-Camera VirtualCamera
//! sample: class factory -> IMFActivate -> media source (IMFMediaSourceEx) -> one NV12 stream.

mod activate;
mod source;
mod stream;

use std::{
    ffi::c_void,
    io::Write,
    sync::atomic::{AtomicPtr, Ordering},
};
use windows::{
    Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, E_POINTER, HINSTANCE, HMODULE, S_FALSE, S_OK},
    Win32::System::Com::{IClassFactory, IClassFactory_Impl},
    Win32::System::LibraryLoader::GetModuleFileNameW,
    Win32::System::Registry::{
        HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
    },
    Win32::System::SystemServices::DLL_PROCESS_ATTACH,
    Win32::Media::MediaFoundation::IMFActivate,
    core::{BOOL, GUID, HRESULT, HSTRING, Interface, PCWSTR, Ref, implement},
};
use shared_memory::CameraIdentity;

pub use shared_memory::{CLSID, CLSID_STR};

static MODULE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Best-effort diagnostics: Frame Server runs us as LocalService with no console.
/// The installer creates C:\ProgramData\RustVirtualCamera writable for that account.
pub(crate) fn log(msg: impl AsRef<str>) {
    let path = std::env::var_os("ProgramData").map_or_else(|| "C:\\ProgramData".into(), std::path::PathBuf::from).join("RustVirtualCamera").join("camera.log");
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "[pid {}] {}", std::process::id(), msg.as_ref());
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0, Ordering::Relaxed);
    }
    true.into()
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(&self, outer: Ref<windows::core::IUnknown>, riid: *const GUID, ppv: *mut *mut c_void) -> windows::core::Result<()> {
        if ppv.is_null() {
            return Err(E_POINTER.into());
        }
        unsafe { *ppv = std::ptr::null_mut() };
        if outer.is_some() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let activate: IMFActivate = activate::Activate::new()?.into();
        unsafe { activate.query(riid, ppv).ok() }
    }

    fn LockServer(&self, _lock: BOOL) -> windows::core::Result<()> {
        Ok(())
    }
}

#[unsafe(no_mangle)]
extern "system" fn DllGetClassObject(rclsid: *const GUID, riid: *const GUID, ppv: *mut *mut c_void) -> HRESULT {
    if ppv.is_null() || rclsid.is_null() {
        return E_POINTER;
    }
    unsafe { *ppv = std::ptr::null_mut() };
    if unsafe { *rclsid } != CLSID {
        return CLASS_E_CLASSNOTAVAILABLE;
    }
    let factory: IClassFactory = Factory.into();
    unsafe { factory.query(riid, ppv) }
}

#[unsafe(no_mangle)]
extern "system" fn DllCanUnloadNow() -> HRESULT {
    // shortcut: never unload (no live-object counting); Frame Server keeps us loaded anyway.
    S_FALSE
}

fn module_path() -> String {
    let mut buf = [0u16; 1024];
    let n = unsafe { GetModuleFileNameW(Some(HMODULE(MODULE.load(Ordering::Relaxed))), &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..n])
}

fn clsid_key() -> String {
    format!("SOFTWARE\\Classes\\CLSID\\{CLSID_STR}")
}

fn set_string(key: HKEY, name: Option<&str>, value: &str) -> windows::core::Result<()> {
    let wide: Vec<u16> = value.encode_utf16().chain([0]).collect();
    let bytes = unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
    let name = name.map(HSTRING::from);
    let name_ptr = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    unsafe { RegSetValueExW(key, name_ptr, None, REG_SZ, Some(bytes)).ok() }
}

fn set_u32(key: HKEY, name: Option<&str>, value: u32) -> windows::core::Result<()> {
    let bytes = value.to_le_bytes();
    let name = name.map(HSTRING::from);
    let name_ptr = name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr()));
    unsafe { RegSetValueExW(key, name_ptr, None, REG_DWORD, Some(&bytes)).ok() }
}

fn create_key(path: &str) -> windows::core::Result<HKEY> {
    let mut key = HKEY::default();
    unsafe {
        RegCreateKeyExW(HKEY_LOCAL_MACHINE, &HSTRING::from(path), None, None, REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None).ok()?;
    }
    Ok(key)
}

/// Identifies the device as an ordinary USB webcam throughout the registry (WMI device
/// properties, DirectShow/WDM device path), which is what camera apps and browsers inspect.
fn register_device_identity(id: &CameraIdentity) -> windows::core::Result<()> {
    use shared_memory::CAMERA_VENDOR;
    let (model, vid, pid) = (id.model(), id.vid.as_str(), id.pid.as_str());
    let enum_key = format!("SYSTEM\\CurrentControlSet\\Enum\\USB\\VID_{vid}&PID_{pid}");
    let instance = format!("{enum_key}\\6&1A2B3C4D&0&2");
    // Device instance: description in Device Manager and WMI, and the class it reports.
    let k = create_key(&instance)?;
    set_string(k, None, model)?;
    set_string(k, Some("DeviceDesc"), model)?;
    set_string(k, Some("FriendlyName"), model)?;
    set_string(k, Some("Mfg"), CAMERA_VENDOR)?;
    set_string(k, Some("Class"), "Camera")?;
    set_string(k, Some("ClassGUID"), "{ca3e7ab9-b4c3-4ae6-8251-579ef933890f}")?;
    set_string(k, Some("HardwareID"), &format!("USB\\VID_{vid}&PID_{pid}"))?;
    set_u32(k, Some("Capabilities"), 0x80)?; // removable device
    unsafe { RegCloseKey(k).ok()? };
    // Device property store, where the vendor and model strings live.
    let k = create_key(&format!("{enum_key}\\Properties"))?;
    set_string(k, Some("DeviceDesc"), &format!("@{CAMERA_VENDOR},USB\\VID_{vid}&PID_{pid}"))?;
    set_string(k, Some("Manufacturer"), CAMERA_VENDOR)?;
    set_string(k, Some("Model"), model)?;
    unsafe { RegCloseKey(k).ok()? };
    Ok(())
}

/// Registers the virtual camera entry and the USB identity for `id` (needs admin).
fn register_identity(id: &shared_memory::CameraIdentity) -> windows::core::Result<()> {
    register_device_identity(id)?;
    let k = create_key(&format!("SOFTWARE\\Microsoft\\Windows Media Foundation\\VirtualCamera\\{}", id.name))?;
    set_string(k, Some("FriendlyName"), &id.name)?;
    set_string(k, Some("Manufacturer"), shared_memory::CAMERA_VENDOR)?;
    set_string(k, Some("Model"), id.model())?;
    set_string(k, Some("DevicePath"), &id.device_path())?;
    unsafe { RegCloseKey(k).ok()? };
    Ok(())
}

/// `regsvr32` entry point (needs admin): machine-wide registration, since the Frame Server
/// service cannot see per-user (HKCU) COM classes.
#[unsafe(no_mangle)]
extern "system" fn DllRegisterServer() -> HRESULT {
    let result = (|| -> windows::core::Result<()> {
        let k = create_key(&clsid_key())?;
        set_string(k, None, "Rust Virtual Camera Source")?;
        unsafe { RegCloseKey(k).ok()? };
        let k = create_key(&format!("{}\\InprocServer32", clsid_key()))?;
        set_string(k, None, &module_path())?;
        set_string(k, Some("ThreadingModel"), "Both")?;
        unsafe { RegCloseKey(k).ok()? };
        // Same shape a real camera source has: a WMI identity and a device path.
        register_identity(&CameraIdentity::nth(0))
    })();
    result.map_or_else(|e| e.code(), |_| S_OK)
}

#[unsafe(no_mangle)]
extern "system" fn DllUnregisterServer() -> HRESULT {
    let mut result = match unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(clsid_key())).ok() } {
        Ok(()) => S_OK,
        Err(e) if e.code() == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult() => S_OK,
        Err(e) => e.code(),
    };
    for path in [
        format!("SOFTWARE\\Microsoft\\Windows Media Foundation\\VirtualCamera\\{}", shared_memory::CAMERA_NAME),
        format!("SYSTEM\\CurrentControlSet\\Enum\\USB\\VID_{}&PID_{}", shared_memory::CAMERA_USB_VID, shared_memory::CAMERA_USB_PID),
    ] {
        if let Err(e) = unsafe { RegDeleteTreeW(HKEY_LOCAL_MACHINE, &HSTRING::from(path.as_str())).ok() } {
            if e.code() != windows::Win32::Foundation::ERROR_FILE_NOT_FOUND.to_hresult() && result == S_OK {
                result = e.code();
            }
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared_memory::Mode;
    use windows::{
        Win32::Media::MediaFoundation::*,
        Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, StructuredStorage::PROPVARIANT},
        core::IUnknown,
    };

    unsafe fn next_event(events: &IMFMediaEventGenerator) -> (u32, PROPVARIANT) {
        unsafe {
            let ev = events.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)).unwrap();
            (ev.GetType().unwrap(), ev.GetValue().unwrap())
        }
    }

    /// The same calls Frame Server makes, in-process: factory -> activate -> source -> samples.
    #[test]
    fn source_delivers_nv12_samples_in_process() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            MFStartup(MF_VERSION, MFSTARTUP_FULL).unwrap();

            let mut p = std::ptr::null_mut();
            DllGetClassObject(&CLSID, &IClassFactory::IID, &mut p).ok().unwrap();
            let factory = IClassFactory::from_raw(p);
            let activate: IMFActivate = factory.CreateInstance(None::<&IUnknown>).unwrap();
            activate.SetUINT32(&GUID::from_u128(1), 7).unwrap(); // attribute store works
            let mode = Mode { width: 1920, height: 1080, fps: 60 };
            activate.SetUINT64(&shared_memory::ATTR_MODE, mode.pack()).unwrap();
            let source: IMFMediaSourceEx = activate.ActivateObject().unwrap();
            assert_eq!(source.GetCharacteristics().unwrap(), MFMEDIASOURCE_IS_LIVE.0 as u32);
            assert_eq!(source.GetSourceAttributes().unwrap().GetUINT32(&GUID::from_u128(1)).unwrap(), 7);
            assert_eq!(source.GetStreamAttributes(0).unwrap().GetUINT32(&MF_DEVICESTREAM_FRAMESERVER_SHARED).unwrap(), 1);

            let pd = source.CreatePresentationDescriptor().unwrap();
            let (mut selected, mut sd) = (Default::default(), None);
            pd.GetStreamDescriptorByIndex(0, &mut selected, &mut sd).unwrap();
            let mt = sd.unwrap().GetMediaTypeHandler().unwrap().GetCurrentMediaType().unwrap();
            assert_eq!(mt.GetUINT64(&MF_MT_FRAME_SIZE).unwrap(), (1920 << 32) | 1080, "mode attribute picks the media type");
            assert_eq!(mt.GetUINT64(&MF_MT_FRAME_RATE).unwrap(), (60 << 32) | 1);
            source.Start(&pd, &GUID::zeroed(), &PROPVARIANT::default()).unwrap();
            let (t, v) = next_event(&source.cast().unwrap());
            assert_eq!(t, MENewStream.0 as u32);
            let stream: IMFMediaStream = IUnknown::try_from(&v).unwrap().cast().unwrap();
            assert_eq!(next_event(&source.cast().unwrap()).0, MESourceStarted.0 as u32);
            let stream_events: IMFMediaEventGenerator = stream.cast().unwrap();
            assert_eq!(next_event(&stream_events).0, MEStreamStarted.0 as u32);

            let mut last = 0;
            for _ in 0..3 {
                stream.RequestSample(None::<&IUnknown>).unwrap();
                let (t, v) = next_event(&stream_events);
                assert_eq!(t, MEMediaSample.0 as u32);
                let sample: IMFSample = IUnknown::try_from(&v).unwrap().cast().unwrap();
                assert!(sample.GetTotalLength().unwrap() as usize >= mode.frame_len());
                let ts = sample.GetSampleTime().unwrap();
                assert!(ts > last, "timestamps are monotonic");
                last = ts;
            }

            source.Stop().unwrap();
            assert_eq!(next_event(&stream_events).0, MEStreamStopped.0 as u32);
            assert!(stream.RequestSample(None::<&IUnknown>).is_err(), "stopped stream refuses samples");
            source.Shutdown().unwrap();
            assert!(source.CreatePresentationDescriptor().is_err());
        }
    }
}
