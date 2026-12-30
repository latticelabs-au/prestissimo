//! The default speaker endpoint's peak level: evidence that sound actually leaves the PC,
//! not just that a playback clock is ticking. Also whether there is an output at all and which is
//! the default ([`default_output`]), and Windows' word when the endpoints change ([`watch_outputs`]).

use anyhow::Result;
use windows::core::{implement, PCWSTR};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    eConsole, eRender, EDataFlow, ERole, IMMDeviceEnumerator, IMMNotificationClient, IMMNotificationClient_Impl, MMDeviceEnumerator, DEVICE_STATE,
};
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};

pub struct Meter(IAudioMeterInformation);

impl Meter {
    pub fn open() -> Result<Meter> {
        prestissimo_media::win::ensure_com();
        // SAFETY: COM activation of the device enumerator and the endpoint's meter.
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = e.GetDefaultAudioEndpoint(eRender, eConsole)?;
            Ok(Meter(dev.Activate(CLSCTX_ALL, None)?))
        }
    }

    /// Peak sample level (0..1) on the endpoint since the last call.
    pub fn peak(&self) -> f32 {
        // SAFETY: a plain getter on a live meter.
        unsafe { self.0.GetPeakValue() }.unwrap_or(0.0)
    }
}

/// Active render endpoints: (friendly name, driver description, is default).
pub fn render_devices() -> Result<Vec<(String, String, bool)>> {
    use windows::Win32::Devices::FunctionDiscovery::{PKEY_Device_DeviceDesc, PKEY_Device_FriendlyName};
    use windows::Win32::Media::Audio::DEVICE_STATE_ACTIVE;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::STGM_READ;
    prestissimo_media::win::ensure_com();
    // SAFETY: COM enumeration of audio endpoints; strings are copied out before the call returns.
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let default_id = e.GetDefaultAudioEndpoint(eRender, eConsole)?.GetId()?.to_string()?;
        let all = e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut out = Vec::new();
        for i in 0..all.GetCount()? {
            let d = all.Item(i)?;
            let id = d.GetId()?.to_string()?;
            let props = d.OpenPropertyStore(STGM_READ)?;
            let get = |k| props.GetValue(k).ok().and_then(|v| PropVariantToStringAlloc(&v).ok()).and_then(|p| p.to_string().ok()).unwrap_or_default();
            out.push((get(&PKEY_Device_FriendlyName), get(&PKEY_Device_DeviceDesc), id == default_id));
        }
        Ok(out)
    }
}

/// Whether Windows has a default speaker or headphone output right now.
pub fn output_available() -> bool {
    Meter::open().is_ok()
}

/// The default speaker or headphone output's Windows id right now; None when there is none.
pub fn default_output() -> Option<String> {
    prestissimo_media::win::ensure_com();
    // SAFETY: COM activation of the device enumerator; the id Windows allocated is copied out, then
    // freed as GetId asks.
    unsafe {
        let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let id = e.GetDefaultAudioEndpoint(eRender, eConsole).ok()?.GetId().ok()?;
        let text = id.to_string().ok();
        CoTaskMemFree(Some(id.0 as *const _));
        text
    }
}

/// Windows' endpoint notifications, for as long as this lives: whatever it was given is called
/// when an audio endpoint is added, removed or changes state, or the default output changes (to
/// none too). Windows calls it on a thread of its own, and nothing runs between changes (no
/// timer).
pub struct OutputWatch {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

impl Drop for OutputWatch {
    fn drop(&mut self) {
        // SAFETY: the client registered with this enumerator in `watch_outputs`.
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

/// Calls `changed` whenever Windows adds, removes or changes the state of an audio endpoint, or
/// changes the default output (an output arriving, say, or the last one going). Endpoints for
/// recording (a microphone) are among them: the callback cannot tell them apart without opening
/// the device, which Windows advises against inside it, so the one who listens looks at the default
/// output ([`default_output`]) and acts only when that changed. None when Windows would not take
/// the callback. `changed` must not wait on anything: Windows asks that of the callback.
pub fn watch_outputs(changed: impl Fn() + Send + Sync + 'static) -> Option<OutputWatch> {
    prestissimo_media::win::ensure_com();
    // SAFETY: COM activation of the device enumerator and registration of our own client, which
    // the enumerator holds a reference to until it is unregistered.
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let client: IMMNotificationClient = Changes { changed: Box::new(changed) }.into();
        enumerator.RegisterEndpointNotificationCallback(&client).ok()?;
        Some(OutputWatch { enumerator, client })
    }
}

/// The client Windows calls about endpoints: a change that may bring or take the default output is
/// passed on.
#[implement(IMMNotificationClient)]
struct Changes {
    changed: Box<dyn Fn() + Send + Sync>,
}

impl IMMNotificationClient_Impl for Changes_Impl {
    fn OnDeviceStateChanged(&self, _device: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        (self.changed)();
        Ok(())
    }

    fn OnDeviceAdded(&self, _device: &PCWSTR) -> windows::core::Result<()> {
        (self.changed)();
        Ok(())
    }

    fn OnDeviceRemoved(&self, _device: &PCWSTR) -> windows::core::Result<()> {
        (self.changed)();
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, _role: ERole, _device: &PCWSTR) -> windows::core::Result<()> {
        // A null id too: there is no default output any more, and nothing is prepared ahead from then.
        if flow == eRender {
            (self.changed)();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _device: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}
