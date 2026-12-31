//! [`WasapiOutput`]: the default render endpoint in shared mode, event driven, with Windows
//! converting the sample rate and channel layout to the device's. [`devices`] lists the outputs, and
//! [`watch_devices`] hears Windows say they changed.

use std::time::Duration;

use windows::core::{implement, w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, PROPERTYKEY};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::MediaFoundation::MFAudioFormat_Float;
use windows::Win32::System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, WaitForMultipleObjects,
};

use crate::error::{Error, ErrorKind};
use crate::output::AudioOutput;
use crate::win::{ensure_com, millis, Wake};
use crate::Format;

const E_NOTFOUND: u32 = 0x8007_0490;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// The buffer asked of Windows. Event driven, the render thread tops it up every device period
/// (about 10 ms), so this is headroom against a late wake-up, and the most audio a pause or a
/// volume change waits behind.
const BUFFER: Duration = Duration::from_millis(100);

struct Stream {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    buffer_frames: u32,
    channels: usize,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the client is stopped before its event handle closes; both are owned here.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

/// The default audio output through WASAPI, shared mode, event driven
/// (`AUDCLNT_STREAMFLAGS_EVENTCALLBACK`), opened in the track's own format with
/// `AUTOCONVERTPCM | SRC_DEFAULT_QUALITY` so Windows converts it for the device.
///
/// Creating one touches no device; the player's render thread opens it. While open it registers
/// the render thread with the Multimedia Class Scheduler ("Audio") so playback keeps time under
/// load.
pub struct WasapiOutput {
    stream: Option<Stream>,
    mmcss: Option<HANDLE>,
    /// The endpoint chosen in Settings, by its id; None plays on Windows' default output.
    device: Option<String>,
    /// The latest open landed on Windows' default output, not on the chosen endpoint.
    on_default: bool,
}

// SAFETY: the WASAPI objects are created and used in the multithreaded apartment by the render
// thread alone; before `open` the value holds no COM object at all.
unsafe impl Send for WasapiOutput {}

impl WasapiOutput {
    pub fn new() -> WasapiOutput {
        WasapiOutput::with_device(None)
    }

    /// An output on the endpoint with this id (see [`devices`]), or on Windows' default output
    /// for None. An endpoint that is gone plays on the default output instead: the player says
    /// so (it finds out by listing the devices, never here).
    pub fn with_device(device: Option<String>) -> WasapiOutput {
        WasapiOutput { stream: None, mmcss: None, device, on_default: true }
    }

    fn stream(&mut self) -> Result<&mut Stream, Error> {
        self.stream.as_mut().ok_or_else(|| Error::new(ErrorKind::Output, "The audio output is not open."))
    }
}

impl Default for WasapiOutput {
    fn default() -> Self {
        WasapiOutput::new()
    }
}

fn output_error(e: &windows::core::Error, what: &str) -> Error {
    let code = e.code().0 as u32;
    let (kind, message) = match code {
        E_NOTFOUND => (ErrorKind::NoOutput, "No audio output is available. Connect speakers or headphones, then press play."),
        0x8889_0004 => (ErrorKind::Output, "The audio output was disconnected."),
        0x8889_000A => (ErrorKind::Output, "The audio output is in use by another app."),
        0x8889_0008 => (ErrorKind::Output, "The audio output does not accept this format."),
        _ => (ErrorKind::Output, what),
    };
    Error::new(kind, message).with_code(code as i32)
}

/// The speaker positions for a channel count (the usual layouts; zero leaves it to Windows).
fn channel_mask(channels: u16) -> u32 {
    match channels {
        1 => 0x4,
        2 => 0x3,
        3 => 0x7,
        4 => 0x33,
        5 => 0x37,
        6 => 0x3F,
        7 => 0x13F,
        8 => 0x63F,
        _ => 0,
    }
}

impl AudioOutput for WasapiOutput {
    fn open(&mut self, format: Format) -> Result<(), Error> {
        self.stream = None;
        ensure_com();
        if self.mmcss.is_none() {
            let mut index = 0u32;
            // SAFETY: registers the calling (render) thread; reverted in close on the same thread.
            self.mmcss = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index) }.ok();
        }
        let failed = |e: windows::core::Error| output_error(&e, "The audio output could not be opened.");
        let channels = format.channels.max(1);
        let block = channels as u32 * 4;
        let wfx = WAVEFORMATEXTENSIBLE {
            Format: WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_EXTENSIBLE,
                nChannels: channels,
                nSamplesPerSec: format.sample_rate,
                nAvgBytesPerSec: format.sample_rate * block,
                nBlockAlign: block as u16,
                wBitsPerSample: 32,
                cbSize: 22,
            },
            Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
            dwChannelMask: channel_mask(channels),
            SubFormat: MFAudioFormat_Float, // the same GUID as KSDATAFORMAT_SUBTYPE_IEEE_FLOAT
        };
        // SAFETY: COM calls on objects created here; the format struct outlives Initialize, which
        // copies it.
        unsafe {
            let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(failed)?;
            let chosen = self.device.as_deref().and_then(|id| {
                let id: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
                let device = enumerator.GetDevice(PCWSTR(id.as_ptr())).ok()?;
                // One that was unplugged is still known to Windows, but is not active.
                (device.GetState().ok()? == DEVICE_STATE_ACTIVE).then_some(device)
            });
            self.on_default = chosen.is_none();
            let device = match chosen {
                Some(device) => device,
                None => enumerator.GetDefaultAudioEndpoint(eRender, eConsole).map_err(failed)?,
            };
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(failed)?;
            let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            let hns = (BUFFER.as_nanos() / 100) as i64;
            client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, flags, hns, 0, &wfx as *const _ as *const WAVEFORMATEX, None)
                .map_err(failed)?;
            let event = CreateEventW(None, false, false, None).map_err(failed)?;
            let stream_ok = (|| -> windows::core::Result<(IAudioRenderClient, u32)> {
                client.SetEventHandle(event)?;
                let frames = client.GetBufferSize()?;
                let render: IAudioRenderClient = client.GetService()?;
                Ok((render, frames))
            })();
            match stream_ok {
                Ok((render, buffer_frames)) => {
                    self.stream = Some(Stream { client, render, event, buffer_frames, channels: channels as usize });
                    Ok(())
                }
                Err(e) => {
                    let _ = CloseHandle(event);
                    Err(failed(e))
                }
            }
        }
    }

    fn writable(&mut self) -> Result<usize, Error> {
        let s = self.stream()?;
        // SAFETY: a live client.
        let padding = unsafe { s.client.GetCurrentPadding() }.map_err(|e| output_error(&e, "The audio output stopped working."))?;
        Ok(s.buffer_frames.saturating_sub(padding) as usize)
    }

    fn queued(&mut self) -> Result<usize, Error> {
        let s = self.stream()?;
        // SAFETY: a live client.
        let padding = unsafe { s.client.GetCurrentPadding() }.map_err(|e| output_error(&e, "The audio output stopped working."))?;
        Ok(padding as usize)
    }

    fn write(&mut self, samples: &[f32]) -> Result<(), Error> {
        let s = self.stream()?;
        let frames = samples.len() / s.channels;
        if frames == 0 {
            return Ok(());
        }
        let failed = |e: windows::core::Error| output_error(&e, "The audio output stopped working.");
        // SAFETY: GetBuffer hands out room for `frames` frames of the stream's format (32-bit
        // float, `channels` wide), which is exactly what is copied before ReleaseBuffer.
        unsafe {
            let data = s.render.GetBuffer(frames as u32).map_err(failed)?;
            std::ptr::copy_nonoverlapping(samples.as_ptr(), data as *mut f32, frames * s.channels);
            s.render.ReleaseBuffer(frames as u32, 0).map_err(failed)
        }
    }

    fn start(&mut self) -> Result<(), Error> {
        let s = self.stream()?;
        // SAFETY: a live client.
        unsafe { s.client.Start() }.map_err(|e| output_error(&e, "The audio output could not start."))
    }

    fn stop(&mut self) -> Result<(), Error> {
        let s = self.stream()?;
        // SAFETY: a live client.
        unsafe { s.client.Stop() }.map_err(|e| output_error(&e, "The audio output could not stop."))
    }

    fn reset(&mut self) -> Result<(), Error> {
        let s = self.stream()?;
        // SAFETY: a live, stopped client.
        unsafe { s.client.Reset() }.map_err(|e| output_error(&e, "The audio output could not reset."))
    }

    fn wait(&mut self, wake: &Wake, timeout: Duration) {
        match &self.stream {
            // SAFETY: both handles stay open for the wait.
            Some(s) => unsafe {
                WaitForMultipleObjects(&[wake.handle(), s.event], false, millis(Some(timeout)));
            },
            None => {
                wake.wait(Some(timeout));
            }
        }
    }

    fn close(&mut self) {
        self.stream = None;
        if let Some(h) = self.mmcss.take() {
            // SAFETY: reverting the registration made by open on this same thread.
            let _ = unsafe { AvRevertMmThreadCharacteristics(h) };
        }
    }

    fn on_default(&self) -> bool {
        self.on_default
    }
}

impl Drop for WasapiOutput {
    fn drop(&mut self) {
        self.close();
    }
}

/// One active audio output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    /// The endpoint id, which [`WasapiOutput::with_device`] opens.
    pub id: String,
    /// What Windows calls it ("Speakers (Realtek Audio)").
    pub name: String,
    /// Whether it is Windows' default output now.
    pub default: bool,
}

/// The active outputs, in Windows' order. Asks Windows, so never on the UI thread.
///
/// An endpoint that cannot be read as it is listed (one going away at that moment, as a device is
/// unplugged) is left out, rather than failing the whole list: the change that takes it away is
/// said ([`watch_devices`]), and the next list is whole again.
pub fn devices() -> Result<Vec<Device>, Error> {
    use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
    use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
    use windows::Win32::System::Com::STGM_READ;
    ensure_com();
    let failed = |e: windows::core::Error| output_error(&e, "The audio outputs could not be listed.");
    // SAFETY: COM enumeration of the audio endpoints; strings are copied out, and the ones Windows
    // allocated freed ([`taken`]), before the call returns.
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(failed)?;
        // No default (nothing is plugged in) is no output at all, not an error.
        let default_id = enumerator.GetDefaultAudioEndpoint(eRender, eConsole).ok().and_then(|d| d.GetId().ok()).and_then(|id| taken(id));
        let all = enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).map_err(failed)?;
        let mut out = Vec::new();
        for i in 0..all.GetCount().map_err(failed)? {
            let Ok(device) = all.Item(i) else { continue };
            let Some(id) = device.GetId().ok().and_then(|id| taken(id)) else { continue };
            let name = device
                .OpenPropertyStore(STGM_READ)
                .and_then(|props| props.GetValue(&PKEY_Device_FriendlyName))
                .ok()
                .and_then(|v| PropVariantToStringAlloc(&v).ok())
                .and_then(|p| taken(p))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "Audio output".to_owned());
            out.push(Device { default: default_id.as_deref() == Some(id.as_str()), id, name });
        }
        Ok(out)
    }
}

/// The text of a string Windows allocated for us (an endpoint's id, a property's value), which is
/// then freed as Windows asks.
///
/// # Safety
/// `text` is a string from `CoTaskMemAlloc` that nothing else frees.
unsafe fn taken(text: windows::core::PWSTR) -> Option<String> {
    // SAFETY: as the caller promises, read once, then freed once.
    unsafe {
        let copied = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as *const _));
        copied
    }
}

/// Windows' word when the audio outputs change, for as long as this lives (see [`watch_devices`]).
/// Dropping it unregisters the callback: after the drop returns, it is not called again.
pub struct DeviceWatch {
    enumerator: IMMDeviceEnumerator,
    client: IMMNotificationClient,
}

// SAFETY: the device enumerator is an in-process object Windows makes free threaded (its class is
// registered "Both"), and the client is our own, which only calls a `Send + Sync` closure. Moving
// the watch to another thread of the process and unregistering there is what Windows allows.
unsafe impl Send for DeviceWatch {}

impl Drop for DeviceWatch {
    fn drop(&mut self) {
        // SAFETY: the client registered with this enumerator in `watch_devices`.
        unsafe {
            let _ = self.enumerator.UnregisterEndpointNotificationCallback(&self.client);
        }
    }
}

impl std::fmt::Debug for DeviceWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DeviceWatch")
    }
}

/// Calls `changed` whenever Windows adds or removes an audio endpoint, changes one's state (a
/// device unplugged, disabled or plugged back in), or changes the default output. Recording
/// endpoints are among them: the callback cannot tell them apart without opening the device, which
/// Windows advises against inside it, so the caller lists the outputs ([`devices`]) to see what
/// changed. Windows calls `changed` on a thread of its own, often several times for one change,
/// and nothing runs between changes (no timer). `changed` must return at once and never wait:
/// Windows asks that of the callback. Registering asks Windows, so never on the UI thread.
///
/// This is the one listener for Windows' endpoint notifications in Prestissimo: the engine uses it
/// to hear an output arrive (and its chosen output come and go), and the player to list the outputs
/// again.
pub fn watch_devices(changed: impl Fn() + Send + Sync + 'static) -> Result<DeviceWatch, Error> {
    ensure_com();
    let failed = |e: windows::core::Error| output_error(&e, "Windows does not say when the audio outputs change.");
    // SAFETY: COM activation of the device enumerator and registration of our own client, which
    // the enumerator holds a reference to until it is unregistered (in Drop).
    unsafe {
        let enumerator: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(failed)?;
        let client: IMMNotificationClient = Changes { changed: Box::new(changed) }.into();
        enumerator.RegisterEndpointNotificationCallback(&client).map_err(failed)?;
        Ok(DeviceWatch { enumerator, client })
    }
}

/// The client Windows calls about endpoints: every change that may bring, take or move an output
/// is passed on.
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
        // A null id too: there is no default output any more.
        if flow == eRender {
            (self.changed)();
        }
        Ok(())
    }

    fn OnPropertyValueChanged(&self, _device: &PCWSTR, _key: &PROPERTYKEY) -> windows::core::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    /// What Windows says of an endpoint, straight to the client as Windows would call it: every
    /// change that may bring, take or move an output is passed on, and nothing else (a property, a
    /// microphone becoming the default recording device).
    #[test]
    fn every_change_that_may_bring_take_or_move_an_output_is_passed_on() {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let client: IMMNotificationClient = Changes {
            changed: Box::new(move || {
                counted.fetch_add(1, Ordering::SeqCst);
            }),
        }
        .into();
        let heard = |what: &str, before: usize, more: usize| assert_eq!(calls.load(Ordering::SeqCst), before + more, "{what}");
        // SAFETY: calls on our own client, with strings that outlive each call.
        unsafe {
            client.OnDeviceAdded(w!("{a}")).unwrap();
            heard("added", 0, 1);
            client.OnDeviceStateChanged(w!("{a}"), DEVICE_STATE_UNPLUGGED).unwrap();
            heard("unplugged", 1, 1);
            client.OnDeviceRemoved(w!("{a}")).unwrap();
            heard("removed", 2, 1);
            client.OnDefaultDeviceChanged(eRender, eConsole, w!("{b}")).unwrap();
            heard("a new default output", 3, 1);
            client.OnDefaultDeviceChanged(eRender, eMultimedia, PCWSTR::null()).unwrap();
            heard("no default output any more", 4, 1);
            client.OnDefaultDeviceChanged(eCapture, eConsole, w!("{mic}")).unwrap();
            heard("a microphone", 5, 0);
            client.OnPropertyValueChanged(w!("{a}"), PROPERTYKEY::default()).unwrap();
            heard("a property", 5, 0);
        }
    }

    /// Registering with Windows and dropping the watch, which unregisters: both return at once. A
    /// PC (or a CI runner) whose audio service is not running may refuse the callback: the test then
    /// says so and passes, since there is nothing of ours to check.
    #[test]
    fn a_watch_registers_and_its_drop_unregisters() {
        let started = std::time::Instant::now();
        let watch = match watch_devices(|| {}) {
            Ok(watch) => watch,
            Err(e) => {
                eprintln!("Windows would not take the callback here ({}): nothing to check", e.message());
                return;
            }
        };
        drop(watch);
        assert!(started.elapsed() < Duration::from_secs(2), "registering and unregistering took {:?}", started.elapsed());
        // A second watch after the first is gone registers again.
        drop(watch_devices(|| {}).expect("registers again"));
    }
}
