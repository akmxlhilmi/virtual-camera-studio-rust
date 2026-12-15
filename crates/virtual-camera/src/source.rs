//! The camera media source: one live NV12 stream. Mirrors SimpleMediaSource from the
//! Windows-Camera VirtualCamera sample (events, state rules, attributes).

use crate::stream::Stream;
use shared_memory::{ATTR_MODE, Mode};
use std::{ffi::c_void, sync::Mutex};
use windows::{
    Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, ERROR_SET_NOT_FOUND, S_OK},
    Win32::Media::KernelStreaming::{IKsControl, IKsControl_Impl, KSCAMERAPROFILE_Legacy, KSIDENTIFIER},
    Win32::Media::MediaFoundation::*,
    Win32::System::Com::StructuredStorage::PROPVARIANT,
    core::{ComObject, GUID, HSTRING, IUnknown, Interface, PCWSTR, Ref, Result, implement},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Stopped,
    Started,
    Shutdown,
}

struct Inner {
    state: State,
    queue: Option<IMFMediaEventQueue>,
    pd: Option<IMFPresentationDescriptor>,
    attrs: Option<IMFAttributes>,
    stream: Option<ComObject<Stream>>,
}

#[implement(IMFMediaSourceEx, IMFGetService, IKsControl, IMFSampleAllocatorControl)]
pub struct Source {
    inner: Mutex<Inner>,
}

pub fn create(activate_attrs: &IMFAttributes) -> Result<IMFMediaSource> {
    unsafe {
        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 4)?;
        let attrs = attrs.unwrap();
        activate_attrs.CopyAllItems(&attrs)?;
        // Set by the app on the virtual camera before Start; absent or unknown = 720p30.
        let mode = Mode::unpack(activate_attrs.GetUINT64(&ATTR_MODE).unwrap_or(0));
        crate::log(format!("source mode {}x{}@{}", mode.width, mode.height, mode.fps));
        if let Err(e) = add_sensor_profile(&attrs, mode) {
            crate::log(format!("sensor profile skipped: {e}"));
        }
        let src = ComObject::new(Source {
            inner: Mutex::new(Inner { state: State::Stopped, queue: Some(MFCreateEventQueue()?), pd: None, attrs: Some(attrs), stream: None }),
        });
        let iface: IMFMediaSource = src.to_interface::<IMFMediaSourceEx>().cast()?;
        let stream = Stream::create(iface.clone(), mode)?;
        let pd = MFCreatePresentationDescriptor(Some(&[Some(stream.descriptor())]))?;
        pd.SelectStream(0)?;
        let mut i = src.inner.lock().unwrap();
        i.pd = Some(pd);
        i.stream = Some(stream);
        Ok(iface)
    }
}

/// Same "legacy" profile the Microsoft sample advertises; lets Windows pick our media type.
unsafe fn add_sensor_profile(attrs: &IMFAttributes, mode: Mode) -> Result<()> {
    unsafe {
        let coll = MFCreateSensorProfileCollection()?;
        let p = MFCreateSensorProfile(&KSCAMERAPROFILE_Legacy, 0, PCWSTR::null())?;
        p.AddProfileFilter(0, &HSTRING::from(format!("((RES==;FRT<={},1;SUT==))", mode.fps)))?;
        coll.AddProfile(&p)?;
        attrs.SetUnknown(&MF_DEVICEMFT_SENSORPROFILE_COLLECTION, &coll)
    }
}

impl Source_Impl {
    fn live(&self) -> Result<std::sync::MutexGuard<'_, Inner>> {
        let i = self.inner.lock().unwrap();
        if i.state == State::Shutdown { Err(MF_E_SHUTDOWN.into()) } else { Ok(i) }
    }

    fn queue(&self) -> Result<IMFMediaEventQueue> {
        self.live()?.queue.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }

    fn stream(&self) -> Result<ComObject<Stream>> {
        self.live()?.stream.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }
}

impl IMFMediaEventGenerator_Impl for Source_Impl {
    fn GetEvent(&self, flags: MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS) -> Result<IMFMediaEvent> {
        // Blocking call: never hold our lock while waiting.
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

impl IMFMediaSource_Impl for Source_Impl {
    fn GetCharacteristics(&self) -> Result<u32> {
        drop(self.live()?);
        Ok(MFMEDIASOURCE_IS_LIVE.0 as u32)
    }

    fn CreatePresentationDescriptor(&self) -> Result<IMFPresentationDescriptor> {
        let pd = self.live()?.pd.clone().ok_or(windows::core::Error::from(MF_E_SHUTDOWN))?;
        unsafe { pd.Clone() }
    }

    fn Start(&self, pd: Ref<IMFPresentationDescriptor>, time_format: *const GUID, start: *const PROPVARIANT) -> Result<()> {
        let pd = pd.ok()?;
        if start.is_null() {
            return Err(E_INVALIDARG.into());
        }
        if !time_format.is_null() && unsafe { *time_format } != GUID::zeroed() {
            return Err(MF_E_UNSUPPORTED_TIME_FORMAT.into());
        }
        let mut i = self.live()?;
        let (queue, own_pd, stream) = (i.queue.clone().unwrap(), i.pd.clone().unwrap(), i.stream.clone().unwrap());
        unsafe {
            if pd.GetStreamDescriptorCount()? != 1 {
                return Err(E_INVALIDARG.into());
            }
            let (mut selected, mut sd) = (windows::core::BOOL(0), None);
            pd.GetStreamDescriptorByIndex(0, &mut selected, &mut sd)?;
            let was_selected = stream.is_selected();
            if selected.as_bool() {
                own_pd.SelectStream(0)?;
                let ev = if was_selected { MEUpdatedStream } else { MENewStream };
                let unk: IUnknown = stream.to_interface();
                queue.QueueEventParamUnk(ev.0 as u32, &GUID::zeroed(), S_OK, &unk)?;
                stream.start(true)?;
            } else if was_selected {
                own_pd.DeselectStream(0)?;
                stream.stop(true)?;
            }
            let t = PROPVARIANT::from(MFGetSystemTime());
            queue.QueueEventParamVar(MESourceStarted.0 as u32, &GUID::zeroed(), S_OK, &t)?;
        }
        i.state = State::Started;
        crate::log("source started");
        Ok(())
    }

    fn Stop(&self) -> Result<()> {
        let mut i = self.live()?;
        if i.state != State::Started {
            return Err(MF_E_INVALID_STATE_TRANSITION.into());
        }
        let (queue, own_pd, stream) = (i.queue.clone().unwrap(), i.pd.clone().unwrap(), i.stream.clone().unwrap());
        stream.stop(true)?;
        unsafe {
            own_pd.DeselectStream(0)?;
            let t = PROPVARIANT::from(MFGetSystemTime());
            queue.QueueEventParamVar(MESourceStopped.0 as u32, &GUID::zeroed(), S_OK, &t)?;
        }
        i.state = State::Stopped;
        crate::log("source stopped");
        Ok(())
    }

    fn Pause(&self) -> Result<()> {
        Err(MF_E_INVALID_STATE_TRANSITION.into())
    }

    fn Shutdown(&self) -> Result<()> {
        let mut i = self.inner.lock().unwrap();
        if i.state == State::Shutdown {
            return Ok(());
        }
        i.state = State::Shutdown;
        if let Some(q) = i.queue.take() {
            let _ = unsafe { q.Shutdown() };
        }
        if let Some(s) = i.stream.take() {
            s.shutdown(); // breaks the stream -> source reference cycle
        }
        (i.pd, i.attrs) = (None, None);
        crate::log("source shut down");
        Ok(())
    }
}

impl IMFMediaSourceEx_Impl for Source_Impl {
    fn GetSourceAttributes(&self) -> Result<IMFAttributes> {
        self.live()?.attrs.clone().ok_or_else(|| MF_E_SHUTDOWN.into())
    }

    fn GetStreamAttributes(&self, id: u32) -> Result<IMFAttributes> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        Ok(self.stream()?.attributes())
    }

    fn SetD3DManager(&self, _manager: Ref<IUnknown>) -> Result<()> {
        Err(E_NOTIMPL.into()) // system-memory samples only; the framework ignores this result
    }
}

impl IMFGetService_Impl for Source_Impl {
    fn GetService(&self, _service: *const GUID, _riid: *const GUID, _ppv: *mut *mut c_void) -> Result<()> {
        Err(MF_E_UNSUPPORTED_SERVICE.into())
    }
}

impl IKsControl_Impl for Source_Impl {
    fn KsProperty(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.to_hresult().into())
    }
    fn KsMethod(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.to_hresult().into())
    }
    fn KsEvent(&self, _p: *const KSIDENTIFIER, _pl: u32, _d: *mut c_void, _dl: u32, _r: *mut u32) -> Result<()> {
        Err(ERROR_SET_NOT_FOUND.to_hresult().into())
    }
}

impl IMFSampleAllocatorControl_Impl for Source_Impl {
    fn SetDefaultAllocator(&self, id: u32, allocator: Ref<IUnknown>) -> Result<()> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        self.stream()?.set_allocator(allocator.ok()?.cast()?)
    }

    fn GetAllocatorUsage(&self, id: u32, input_id: *mut u32, usage: *mut MFSampleAllocatorUsage) -> Result<()> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        if input_id.is_null() || usage.is_null() {
            return Err(windows::Win32::Foundation::E_POINTER.into());
        }
        unsafe {
            *input_id = id;
            *usage = MFSampleAllocatorUsage_UsesProvidedAllocator;
        }
        Ok(())
    }
}
