//! The default speaker endpoint's peak level: evidence that sound actually leaves the PC,
//! not just that a playback clock is ticking. Also whether there is an output at all and which is
//! the default ([`default_output`]), and whether an output chosen in Settings is there to play on
//! ([`output_active`]). Windows' word when the endpoints change is
//! [`prestissimo_bookplayer::watch_devices`], the one listener the engine and the player share.

use anyhow::Result;
use windows::core::PCWSTR;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{eConsole, eRender, IMMDeviceEnumerator, MMDeviceEnumerator, DEVICE_STATE_ACTIVE};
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

/// Whether Windows has the output with this id (its Windows id, as Settings chose it) active now:
/// one unplugged, a Bluetooth headset asleep, or one turned off in Sound settings is still known to
/// Windows, but not active, and a pipeline built on it would fail as it makes its audio sink. A look
/// at one device's state, no list: cheap, and asked only while an output is chosen (see
/// crate::machine's `Outputs`).
pub fn output_active(id: &str) -> bool {
    prestissimo_media::win::ensure_com();
    let id: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
    // SAFETY: COM activation of the device enumerator and a plain getter on the device it finds;
    // the id outlives the call.
    unsafe {
        let Ok(e) = CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) else { return false };
        e.GetDevice(PCWSTR(id.as_ptr())).and_then(|d| d.GetState()).is_ok_and(|state| state == DEVICE_STATE_ACTIVE)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Media::Audio::{DEVICE_STATE, DEVICE_STATE_DISABLED, DEVICE_STATE_NOTPRESENT, DEVICE_STATE_UNPLUGGED};

    /// The id of an output Windows knows but has not active (turned off, unplugged or gone), when it
    /// has one.
    fn an_inactive_output() -> Option<String> {
        prestissimo_media::win::ensure_com();
        let states = DEVICE_STATE(DEVICE_STATE_DISABLED.0 | DEVICE_STATE_UNPLUGGED.0 | DEVICE_STATE_NOTPRESENT.0);
        // SAFETY: test code: COM enumeration of audio endpoints; the id Windows allocated is copied
        // out, then freed as GetId asks.
        unsafe {
            let e: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let all = e.EnumAudioEndpoints(eRender, states).ok()?;
            if all.GetCount().ok()? == 0 {
                return None;
            }
            let id = all.Item(0).ok()?.GetId().ok()?;
            let text = id.to_string().ok();
            CoTaskMemFree(Some(id.0 as *const _));
            text
        }
    }

    /// The whole "not active, so the song plays on the default" rule of a chosen output rests on
    /// `output_active` (crate::machine's `Outputs`), so it is checked against Windows itself: the
    /// default output is active, an id Windows does not know is not, and neither is one it knows
    /// but has not active, when it has one. On a PC with no audio output (GitHub's runner) there is
    /// nothing to look at: it says so and passes.
    #[test]
    fn whether_an_output_is_active_is_what_windows_says_of_it() {
        let Some(default) = default_output() else {
            eprintln!("no audio output on this PC: nothing to look at");
            return;
        };
        assert!(output_active(&default), "the default output is active");
        assert!(!output_active("{not-an-endpoint}"), "an id Windows does not know is not active");
        assert!(!output_active(""), "nor is no id at all");
        match an_inactive_output() {
            Some(id) => assert!(!output_active(&id), "an output Windows has turned off, unplugged or gone is not active"),
            None => eprintln!("no output that Windows knows but has not active: that part looks at nothing"),
        }
    }
}
