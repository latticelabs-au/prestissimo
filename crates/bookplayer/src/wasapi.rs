//! [`WasapiOutput`]: the chosen render endpoint, or Windows' default one, in shared mode, event
//! driven, with Windows converting the sample rate and channel layout to the device's. [`devices`]
//! lists the outputs, and [`watch_devices`] hears Windows say they changed.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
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
use crate::output::{after_device_word, AfterWord, AudioOutput, EndpointReads, StreamAnswer};
use crate::win::{ensure_com, millis, Wake};
use crate::Format;

const E_NOTFOUND: u32 = 0x8007_0490;
/// AUDCLNT_E_DEVICE_INVALIDATED: the device went (unplugged, disabled, removed).
const DEVICE_INVALIDATED: u32 = 0x8889_0004;
/// AUDCLNT_E_ENDPOINT_CREATE_FAILED: Initialize could not make the stream because the endpoint "has
/// been unplugged, or ... reconfigured, disabled, removed" (Microsoft's words), as a default Windows
/// has not finished switching away from can fail.
const ENDPOINT_CREATE_FAILED: u32 = 0x8889_000F;
/// AUDCLNT_E_RESOURCES_INVALIDATED: the endpoint was reconfigured under the stream, which must be
/// made again.
const RESOURCES_INVALIDATED: u32 = 0x8889_0026;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
/// The buffer asked of Windows. Event driven, the render thread tops it up every device period
/// (about 10 ms), so this is headroom against a late wake-up, and the most audio a pause or a
/// volume change waits behind.
const BUFFER: Duration = Duration::from_millis(100);
/// The role whose default output a stream with no output chosen opens, and follows.
const ROLE: ERole = eConsole;

struct Stream {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: HANDLE,
    buffer_frames: u32,
    channels: usize,
    /// The format it was opened in, which a stream on the next default takes on.
    format: Format,
    /// The endpoint it plays on: its state says whether it is still there.
    device: IMMDevice,
    /// That endpoint's id, to tell a stream made on it again from one made elsewhere (None when
    /// Windows would not say).
    id: Option<String>,
    /// For a stream that follows Windows' default output (no output chosen), the id of the default
    /// it opened on. None on a chosen endpoint, which never moves with the default.
    follows: Option<String>,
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

/// The chosen audio output, or Windows' default one, through WASAPI, shared mode, event driven
/// (`AUDCLNT_STREAMFLAGS_EVENTCALLBACK`), opened in the track's own format with
/// `AUTOCONVERTPCM | SRC_DEFAULT_QUALITY` so Windows converts it for the device.
///
/// Creating one touches no device; the player's render thread opens it. While open it registers
/// the render thread with the Multimedia Class Scheduler ("Audio") so playback keeps time under
/// load.
///
/// While open it also hears Windows say the outputs changed (the client [`watch_devices`]
/// registers, registered once at the first open and held until [`AudioOutput::close`], so a stream
/// opened again costs no registration). Windows' word wakes the render thread's wait at once, so a
/// device that goes (unplugged, disabled, removed), which never signals its stream again, is
/// noticed then and not when the wait runs out, and the player falls back on the default output.
/// What a word about the devices means for the stream is [`after_device_word`]: a healthy stream on
/// an active endpoint is never judged lost, so the words Windows says as an endpoint comes up leave
/// it playing. A stream whose endpoint reads as gone while it still answers is replaced only by a
/// stream that opens elsewhere, made while it plays on.
/// An output with no endpoint chosen follows Windows' default output: when Windows makes another
/// output the default, a stream there takes the old one's place and the book plays on at the same
/// place ([`AudioOutput::moved`]). The new stream is made while the old one plays on, so a default
/// that cannot be opened (another app holds it alone, it refuses the format) leaves the book
/// playing where it was, and Windows' next word that the default changed tries again. An output on
/// a chosen endpoint never moves with the default, nor does one playing on the default only because
/// its chosen endpoint is missing (the player service moves it back when that endpoint is listed
/// again).
pub struct WasapiOutput {
    stream: Option<Stream>,
    mmcss: Option<HANDLE>,
    /// The endpoint chosen in Settings, by its id; None plays on Windows' default output.
    device: Option<String>,
    /// The latest open landed on Windows' default output, not on the chosen endpoint.
    on_default: bool,
    /// Windows' word that the outputs changed, from the first open until close.
    listening: Option<Listening>,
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
        WasapiOutput { stream: None, mmcss: None, device, on_default: true, listening: None }
    }

    fn stream(&mut self) -> Result<&mut Stream, Error> {
        self.stream.as_mut().ok_or_else(|| Error::new(ErrorKind::Output, "The audio output is not open."))
    }

    /// Hears Windows' word that the outputs changed: registered at the first open and held until
    /// close. What was heard before an open is settled by the open itself (it looks the device up
    /// afresh), so it is forgotten here, before the look. Windows refusing the callback leaves the
    /// player's own safety net (a wait on the output runs out); the next open asks again.
    fn listen(&mut self, enumerator: &IMMDeviceEnumerator) {
        match &self.listening {
            Some(l) => l.heard.forget(),
            None => self.listening = Listening::start(enumerator).ok(),
        }
    }

    /// A stream for `format` on the chosen endpoint, or on Windows' default output, made while the
    /// stream open (if any) is left as it is. Called on the render thread, with COM up.
    fn build(&mut self, format: Format) -> Result<Stream, Error> {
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
        // copies it. The id Windows allocates is copied out and freed ([`taken`]).
        unsafe {
            // The enumerator the output listens through, once it does: one fewer step when a lost
            // stream opens again.
            let enumerator: IMMDeviceEnumerator = match &self.listening {
                Some(l) => l.watch.enumerator.clone(),
                None => CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(failed)?,
            };
            // Before the device is looked up, so no change after the look goes unheard.
            self.listen(&enumerator);
            let chosen = self.device.as_deref().and_then(|id| {
                let id: Vec<u16> = id.encode_utf16().chain(Some(0)).collect();
                let device = enumerator.GetDevice(PCWSTR(id.as_ptr())).ok()?;
                // One that was unplugged is still known to Windows, but is not active.
                (device.GetState().ok()? == DEVICE_STATE_ACTIVE).then_some(device)
            });
            self.on_default = chosen.is_none();
            let device = match chosen {
                Some(device) => device,
                None => enumerator.GetDefaultAudioEndpoint(eRender, ROLE).map_err(failed)?,
            };
            // Only a stream with no output chosen follows the default: the one it opened on is kept,
            // to tell a default Windows names from the one it plays on.
            let id = device.GetId().ok().and_then(|id| taken(id));
            let follows = if self.device.is_none() { id.clone() } else { None };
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
                    Ok(Stream { client, render, event, buffer_frames, channels: channels as usize, format, device, id, follows })
                }
                Err(e) => {
                    let _ = CloseHandle(event);
                    Err(failed(e))
                }
            }
        }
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
        DEVICE_INVALIDATED => (ErrorKind::Output, "The audio output was disconnected."),
        0x8889_000A => (ErrorKind::Output, "The audio output is in use by another app."),
        0x8889_0008 => (ErrorKind::Output, "The audio output does not accept this format."),
        _ => (ErrorKind::Output, what),
    };
    Error::new(kind, message).with_code(code as i32)
}

/// Whether an open that failed this way may work once Windows names another output or brings one
/// back: none was found ([`ErrorKind::NoOutput`], as while Windows has yet to name the next default
/// after one went), the device went as it was opened, the endpoint could not make the stream
/// because it went or is being reconfigured, or it was reconfigured under the stream. Another app
/// holding the output alone, a format it refuses, or any other failure is not something a device
/// change fixes. An output that is not WASAPI says it found none through [`ErrorKind::NoOutput`].
pub(crate) fn device_change_may_fix(e: &Error) -> bool {
    e.kind() == ErrorKind::NoOutput || [DEVICE_INVALIDATED, ENDPOINT_CREATE_FAILED, RESOURCES_INVALIDATED].iter().any(|code| e.code() == Some(*code as i32))
}

/// The error a stream whose device went gives, as its next call would.
fn lost_stream() -> Error {
    output_error(&windows::core::HRESULT(DEVICE_INVALIDATED as i32).into(), "The audio output stopped working.")
}

/// What Windows' word that a device changed means for a stream ([`after_device_word`]): what its
/// client answers, and what its endpoint's state reads.
fn look_at(s: &Stream) -> AfterWord {
    // SAFETY: plain getters on the live client and its endpoint.
    let (padding, state) = unsafe { (s.client.GetCurrentPadding(), s.device.GetState()) };
    let stream = match padding {
        Ok(_) => StreamAnswer::Answers,
        Err(e) if e.code().0 as u32 == DEVICE_INVALIDATED => StreamAnswer::DeviceGone,
        Err(_) => StreamAnswer::Failed,
    };
    let endpoint = match state {
        Ok(state) if state == DEVICE_STATE_ACTIVE => EndpointReads::Active,
        Ok(_) => EndpointReads::NotActive,
        Err(_) => EndpointReads::Unknown,
    };
    after_device_word(stream, endpoint)
}

/// Whether a stream is lost (see [`after_device_word`]).
fn stream_lost(s: &Stream) -> bool {
    look_at(s) == AfterWord::Lost
}

/// What becomes of a stream in doubt ([`AfterWord::InDoubt`]) once a stream was made, while it played
/// on, where the output opens now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doubt {
    /// The stream made is let go and the old one plays on: it opened on the same endpoint (which is
    /// there after all), or none could be made.
    KeepOld,
    /// The stream made elsewhere takes the old one's place.
    TakeNew,
    /// None could be made and the old one went meanwhile: lost, as its next call would say.
    Lost,
}

/// [`Doubt`] for a stream on the endpoint `old` (its id), given the id of the endpoint the new stream
/// opened on (`built`, Err when none could be made; None inside when Windows would not say), and
/// whether the old one is lost by now (`lost`, asked only when none could be made). A stream on an
/// endpoint whose id is not known is taken: it cannot be told from one elsewhere.
fn settle_doubt(old: Option<&str>, built: Result<Option<&str>, ()>, lost: impl FnOnce() -> bool) -> Doubt {
    match built {
        Ok(Some(new)) if old == Some(new) => Doubt::KeepOld,
        Ok(_) => Doubt::TakeNew,
        Err(()) if lost() => Doubt::Lost,
        Err(()) => Doubt::KeepOld,
    }
}

/// Puts a stream made on Windows' new default output (`built`) in place of the one that followed
/// the old default, which played on while it was made. True when it took its place. One that could
/// not be made leaves the old stream playing where it is (false), and Windows' next word that the
/// default changed tries again; unless the old stream went meanwhile (`lost`), which is said as its
/// loss.
fn take_the_new<S>(stream: &mut Option<S>, built: Result<S, Error>, lost: impl FnOnce(&S) -> bool) -> Result<bool, Error> {
    match built {
        Ok(new) => {
            *stream = Some(new);
            Ok(true)
        }
        Err(_) if stream.as_ref().is_some_and(lost) => Err(lost_stream()),
        Err(_) => Ok(false),
    }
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
        // The old stream goes first: one that was lost never signals again, and must not be
        // waited on while the output is opened again.
        self.stream = None;
        ensure_com();
        if self.mmcss.is_none() {
            let mut index = 0u32;
            // SAFETY: registers the calling (render) thread; reverted in close on the same thread.
            self.mmcss = unsafe { AvSetMmThreadCharacteristicsW(w!("Audio"), &mut index) }.ok();
        }
        self.stream = Some(self.build(format)?);
        Ok(())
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
        // The player's wake, the stream's event while one is open, and Windows' word while it is
        // heard: a device that goes never signals its stream again, but Windows says it went.
        let mut handles = [wake.handle(); 3];
        let mut count = 1;
        if let Some(s) = &self.stream {
            handles[count] = s.event;
            count += 1;
        }
        if let Some(l) = &self.listening {
            handles[count] = l.heard.wake.handle();
            count += 1;
        }
        // SAFETY: every handle stays open for the wait.
        unsafe {
            WaitForMultipleObjects(&handles[..count], false, millis(Some(timeout)));
        }
    }

    fn moved(&mut self) -> Result<bool, Error> {
        let (said, format) = {
            let (Some(s), Some(l)) = (&self.stream, &self.listening) else { return Ok(false) };
            let Some(news) = l.heard.take() else { return Ok(false) };
            // SAFETY: plain getters on the enumerator for the default output, whose id is copied
            // out and freed ([`taken`]).
            let default_now = || unsafe {
                l.watch.enumerator.GetDefaultAudioEndpoint(eRender, ROLE).and_then(|d| d.GetId()).ok().and_then(|id| taken(id))
            };
            (verdict(news, || look_at(s), s.follows.as_deref(), default_now), s.format)
        };
        match said {
            Verdict::Stay => Ok(false),
            Verdict::Lost => Err(lost_stream()),
            Verdict::Follow => {
                // Made while the old stream plays on, which it replaces only once it is there.
                let built = self.build(format);
                take_the_new(&mut self.stream, built, stream_lost)
            }
            Verdict::Doubt => {
                // Made while the old stream plays on, where the output opens now: on its chosen
                // device when that is active, else on the default. Where it lands is kept only if
                // the new stream takes the old one's place.
                let was_on_default = self.on_default;
                let built = self.build(format);
                let old = self.stream.as_ref().and_then(|s| s.id.clone());
                let settled = settle_doubt(old.as_deref(), built.as_ref().map(|s| s.id.as_deref()).map_err(|_| ()), || self.stream.as_ref().is_some_and(stream_lost));
                match (settled, built) {
                    (Doubt::TakeNew, Ok(new)) => {
                        self.stream = Some(new);
                        Ok(true)
                    }
                    (Doubt::Lost, _) => Err(lost_stream()),
                    _ => {
                        self.on_default = was_on_default;
                        Ok(false)
                    }
                }
            }
        }
    }

    fn outputs_changed(&mut self) -> bool {
        self.listening.as_ref().is_some_and(|l| l.heard.take().is_some())
    }

    fn close(&mut self) {
        self.stream = None;
        // Windows' word is let go with the stream: once this returns, nothing calls back.
        self.listening = None;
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

/// Windows' word for one [`WasapiOutput`], from its first open until it closes.
struct Listening {
    /// Dropped first: unregistered before what it tells goes.
    watch: DeviceWatch,
    heard: Arc<Heard>,
}

impl Listening {
    /// Registers with Windows through `enumerator`, the one the output opens its streams with.
    fn start(enumerator: &IMMDeviceEnumerator) -> Result<Listening, Error> {
        let heard = Arc::new(Heard::new()?);
        let told = Arc::clone(&heard);
        let watch = watch_with(enumerator.clone(), move |change| told.hear(change))?;
        Ok(Listening { watch, heard })
    }
}

/// What Windows said since the render thread last looked, and the event that wakes it.
struct Heard {
    wake: Wake,
    /// A device's state changed, or one was removed: the stream may be lost.
    device: AtomicBool,
    /// Windows' default output (for [`ROLE`]) changed: a stream that follows it may move.
    default: AtomicBool,
}

/// What was heard at one look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct News {
    device: bool,
    default: bool,
}

impl Heard {
    fn new() -> Result<Heard, Error> {
        Ok(Heard { wake: Wake::new()?, device: AtomicBool::new(false), default: AtomicBool::new(false) })
    }

    /// One word from Windows, on Windows' thread (it returns at once and never waits): a device's
    /// state changed or one went, or the default output for [`ROLE`] changed, each noted and
    /// waking the render thread. A device added, or another role's default, is nothing to a
    /// stream playing, and wakes nothing.
    fn hear(&self, change: Change) {
        let noted = match change {
            Change::State | Change::Removed => &self.device,
            Change::Default(role) if role == ROLE => &self.default,
            Change::Added | Change::Default(_) => return,
        };
        noted.store(true, Ordering::Release);
        self.wake.set();
    }

    /// What was heard since the last look, then forgotten; None when nothing was, which costs two
    /// reads: it is asked before every round of writing.
    fn take(&self) -> Option<News> {
        if !self.device.load(Ordering::Acquire) && !self.default.load(Ordering::Acquire) {
            return None;
        }
        Some(News { device: self.device.swap(false, Ordering::AcqRel), default: self.default.swap(false, Ordering::AcqRel) })
    }

    fn forget(&self) {
        self.device.store(false, Ordering::Release);
        self.default.store(false, Ordering::Release);
    }
}

/// What a stream does on Windows' word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    /// Plays on: the change was not about it.
    Stay,
    /// Its device went: opened again, on the default output.
    Lost,
    /// Windows' default output is another one now, and the stream follows it: opened again there.
    Follow,
    /// Its endpoint reads as gone while it still answers ([`AfterWord::InDoubt`]): a stream is made
    /// where the output opens now while it plays on, and takes its place only if that is elsewhere.
    Doubt,
}

/// What Windows' word means for a stream, asking Windows only what it must: how the stream looks
/// (`look`, see [`after_device_word`]) only after a device changed, and the default output's id
/// (`default_now`) only for a stream that follows the default (`follows`: the id of the default it
/// opened on) after the default changed. The default named again being the one it plays on is no
/// move, and no default at all is none either: a stream whose device went hears that as its own
/// word.
fn verdict(news: News, look: impl FnOnce() -> AfterWord, follows: Option<&str>, default_now: impl FnOnce() -> Option<String>) -> Verdict {
    if news.device {
        match look() {
            AfterWord::Lost => return Verdict::Lost,
            AfterWord::InDoubt => return Verdict::Doubt,
            AfterWord::PlaysOn => {}
        }
    }
    match follows {
        Some(on) if news.default => match default_now() {
            Some(now) if now != on => Verdict::Follow,
            _ => Verdict::Stay,
        },
        _ => Verdict::Stay,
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
/// to hear an output arrive (and its chosen output come and go), the player to list the outputs
/// again, and each open [`WasapiOutput`] (registering the same client) to notice at once that its
/// device went or that the default it follows moved.
pub fn watch_devices(changed: impl Fn() + Send + Sync + 'static) -> Result<DeviceWatch, Error> {
    ensure_com();
    // SAFETY: COM activation of the device enumerator.
    let enumerator: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
        .map_err(|e| output_error(&e, "Windows does not say when the audio outputs change."))?;
    watch_with(enumerator, move |_| changed())
}

/// [`watch_devices`] through an enumerator the caller has, saying which kind of change each is.
fn watch_with(enumerator: IMMDeviceEnumerator, changed: impl Fn(Change) + Send + Sync + 'static) -> Result<DeviceWatch, Error> {
    let client: IMMNotificationClient = Changes { changed: Box::new(changed) }.into();
    // SAFETY: registration of our own client, which the enumerator holds a reference to until it
    // is unregistered (in DeviceWatch's Drop).
    unsafe { enumerator.RegisterEndpointNotificationCallback(&client) }
        .map_err(|e| output_error(&e, "Windows does not say when the audio outputs change."))?;
    Ok(DeviceWatch { enumerator, client })
}

/// What Windows said of the endpoints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    Added,
    /// One's state changed: unplugged, disabled, plugged back in.
    State,
    Removed,
    /// The default output for this role changed, or there is none any more.
    Default(ERole),
}

/// The client Windows calls about endpoints: every change that may bring, take or move an output
/// is passed on, saying which.
#[implement(IMMNotificationClient)]
struct Changes {
    changed: Box<dyn Fn(Change) + Send + Sync>,
}

impl IMMNotificationClient_Impl for Changes_Impl {
    fn OnDeviceStateChanged(&self, _device: &PCWSTR, _state: DEVICE_STATE) -> windows::core::Result<()> {
        (self.changed)(Change::State);
        Ok(())
    }

    fn OnDeviceAdded(&self, _device: &PCWSTR) -> windows::core::Result<()> {
        (self.changed)(Change::Added);
        Ok(())
    }

    fn OnDeviceRemoved(&self, _device: &PCWSTR) -> windows::core::Result<()> {
        (self.changed)(Change::Removed);
        Ok(())
    }

    fn OnDefaultDeviceChanged(&self, flow: EDataFlow, role: ERole, _device: &PCWSTR) -> windows::core::Result<()> {
        // A null id too: there is no default output any more.
        if flow == eRender {
            (self.changed)(Change::Default(role));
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
    use std::sync::Mutex;
    use std::time::Instant;

    /// What Windows says of an endpoint, straight to the client as Windows would call it: every
    /// change that may bring, take or move an output is passed on, saying which, and nothing else (a
    /// property, a microphone becoming the default recording device).
    #[test]
    fn every_change_that_may_bring_take_or_move_an_output_is_passed_on() {
        let calls: Arc<Mutex<Vec<Change>>> = Arc::default();
        let counted = Arc::clone(&calls);
        let client: IMMNotificationClient = Changes {
            changed: Box::new(move |change| counted.lock().unwrap().push(change)),
        }
        .into();
        let heard = |what: &str, want: Option<Change>| {
            let got = std::mem::take(&mut *calls.lock().unwrap());
            assert_eq!(got, want.into_iter().collect::<Vec<_>>(), "{what}");
        };
        // SAFETY: calls on our own client, with strings that outlive each call.
        unsafe {
            client.OnDeviceAdded(w!("{a}")).unwrap();
            heard("added", Some(Change::Added));
            client.OnDeviceStateChanged(w!("{a}"), DEVICE_STATE_UNPLUGGED).unwrap();
            heard("unplugged", Some(Change::State));
            client.OnDeviceRemoved(w!("{a}")).unwrap();
            heard("removed", Some(Change::Removed));
            client.OnDefaultDeviceChanged(eRender, eConsole, w!("{b}")).unwrap();
            heard("a new default output", Some(Change::Default(eConsole)));
            client.OnDefaultDeviceChanged(eRender, eMultimedia, PCWSTR::null()).unwrap();
            heard("no default output any more", Some(Change::Default(eMultimedia)));
            client.OnDefaultDeviceChanged(eCapture, eConsole, w!("{mic}")).unwrap();
            heard("a microphone", None);
            client.OnPropertyValueChanged(w!("{a}"), PROPERTYKEY::default()).unwrap();
            heard("a property", None);
        }
    }

    /// The words a stream hears, through the client Windows calls: a device's state changing or one
    /// going, and the default output for the stream's role changing, each wake the render thread
    /// and are there at its next look. A device added, another role's default or a property wake
    /// nothing. Several words before a look are one look.
    #[test]
    fn a_stream_is_woken_by_a_device_going_and_by_the_default_moving_only() {
        let heard = Arc::new(Heard::new().unwrap());
        let told = Arc::clone(&heard);
        let client: IMMNotificationClient = Changes { changed: Box::new(move |change| told.hear(change)) }.into();
        let woken = || heard.wake.wait(Some(Duration::ZERO));
        let device = Some(News { device: true, default: false });
        let default = Some(News { device: false, default: true });
        // SAFETY: calls on our own client, with strings that outlive each call.
        unsafe {
            client.OnDeviceStateChanged(w!("{usb}"), DEVICE_STATE_UNPLUGGED).unwrap();
            assert!(woken(), "a device unplugged");
            assert_eq!(heard.take(), device);
            client.OnDeviceStateChanged(w!("{usb}"), DEVICE_STATE_DISABLED).unwrap();
            assert!(woken(), "a device disabled");
            assert_eq!(heard.take(), device);
            client.OnDeviceRemoved(w!("{usb}")).unwrap();
            assert!(woken(), "a device removed");
            assert_eq!(heard.take(), device);
            client.OnDefaultDeviceChanged(eRender, ROLE, w!("{speakers}")).unwrap();
            assert!(woken(), "the default output moved");
            assert_eq!(heard.take(), default);
            client.OnDeviceAdded(w!("{usb}")).unwrap();
            client.OnDefaultDeviceChanged(eRender, eCommunications, w!("{headset}")).unwrap();
            client.OnDefaultDeviceChanged(eCapture, ROLE, w!("{mic}")).unwrap();
            client.OnPropertyValueChanged(w!("{usb}"), PROPERTYKEY::default()).unwrap();
            assert!(!woken(), "a device added, another role's default, a microphone or a property");
            assert_eq!(heard.take(), None);
            // Windows says one change several times: one look takes them all.
            for _ in 0..3 {
                client.OnDeviceStateChanged(w!("{usb}"), DEVICE_STATE_NOTPRESENT).unwrap();
                client.OnDefaultDeviceChanged(eRender, ROLE, w!("{speakers}")).unwrap();
            }
            assert!(woken());
            assert!(!woken(), "one wake for them all");
            assert_eq!(heard.take(), Some(News { device: true, default: true }));
            assert_eq!(heard.take(), None);
            // What an open settles is forgotten.
            client.OnDeviceRemoved(w!("{usb}")).unwrap();
            heard.forget();
            assert_eq!(heard.take(), None);
        }
    }

    /// What a stream does on Windows' word, asking Windows only what it must.
    #[test]
    fn a_stream_moves_only_when_its_device_went_or_the_default_it_follows_is_another_one() {
        let device = News { device: true, default: false };
        let default = News { device: false, default: true };
        let both = News { device: true, default: true };
        let not_asked = || -> AfterWord { panic!("the stream was looked at") };
        let no_default = || -> Option<String> { panic!("the default output was asked for") };
        let named = |id: &'static str| move || Some(id.to_owned());
        let (plays_on, lost, in_doubt) = (|| AfterWord::PlaysOn, || AfterWord::Lost, || AfterWord::InDoubt);

        // A device changed and the stream plays on: it stays, and a chosen one asks no default.
        assert_eq!(verdict(device, plays_on, None, no_default), Verdict::Stay);
        assert_eq!(verdict(device, plays_on, Some("{usb}"), no_default), Verdict::Stay);
        // Its device went: it falls back, whichever it plays on.
        assert_eq!(verdict(device, lost, None, no_default), Verdict::Lost);
        assert_eq!(verdict(device, lost, Some("{usb}"), no_default), Verdict::Lost);
        assert_eq!(verdict(both, lost, Some("{usb}"), no_default), Verdict::Lost);
        // Its endpoint reads as gone while it still answers: in doubt, whichever it plays on.
        assert_eq!(verdict(device, in_doubt, None, no_default), Verdict::Doubt);
        assert_eq!(verdict(both, in_doubt, Some("{usb}"), no_default), Verdict::Doubt);
        // The default moved under a stream that follows it: it follows.
        assert_eq!(verdict(default, not_asked, Some("{usb}"), named("{speakers}")), Verdict::Follow);
        assert_eq!(verdict(both, plays_on, Some("{usb}"), named("{speakers}")), Verdict::Follow);
        // The default named again is the one it plays on (back and forth before the look): no move.
        assert_eq!(verdict(default, not_asked, Some("{usb}"), named("{usb}")), Verdict::Stay);
        // No default any more: its own device's word says whether it went.
        assert_eq!(verdict(default, not_asked, Some("{usb}"), || None), Verdict::Stay);
        // A stream on a chosen device never moves with the default, and asks nothing.
        assert_eq!(verdict(default, not_asked, None, no_default), Verdict::Stay);
    }

    /// A stream made on the new default takes the old one's place. One that could not be made (the
    /// new default refused it) leaves the old stream playing where it is, unless that went
    /// meanwhile: then it is lost, as its next call would say.
    #[test]
    fn a_default_that_cannot_be_opened_leaves_the_stream_where_it_was() {
        let refused = || Err(output_error(&windows::core::HRESULT(0x8889_000Au32 as i32).into(), "x"));
        let not_asked = |_: &&str| -> bool { panic!("the old stream was looked at") };

        let mut stream = Some("old");
        assert_eq!(take_the_new(&mut stream, Ok("new"), not_asked), Ok(true));
        assert_eq!(stream, Some("new"));

        let mut stream = Some("old");
        assert_eq!(take_the_new(&mut stream, refused(), |_| false), Ok(false));
        assert_eq!(stream, Some("old"), "the old stream was let go");

        let mut stream = Some("old");
        let lost = take_the_new(&mut stream, refused(), |_| true).unwrap_err();
        assert_eq!((lost.kind(), lost.code()), (ErrorKind::Output, Some(DEVICE_INVALIDATED as i32)));
        assert!(device_change_may_fix(&lost), "a lost stream is opened again as Windows names the next default");
    }

    /// Only an open that failed because no output was found, or because the device went (or was
    /// being reconfigured) as it was opened, may work once Windows names another output: the others
    /// stop the book at once.
    #[test]
    fn only_an_output_that_went_or_is_not_named_yet_waits_for_windows() {
        let failed = |code: u32| output_error(&windows::core::HRESULT(code as i32).into(), "The audio output could not be opened.");
        assert!(device_change_may_fix(&failed(E_NOTFOUND)), "none found");
        assert_eq!(failed(E_NOTFOUND).kind(), ErrorKind::NoOutput);
        assert!(device_change_may_fix(&failed(DEVICE_INVALIDATED)), "the device went");
        assert!(device_change_may_fix(&failed(ENDPOINT_CREATE_FAILED)), "the endpoint went or is reconfigured as it is opened (0x8889000F)");
        assert!(device_change_may_fix(&failed(RESOURCES_INVALIDATED)), "the endpoint was reconfigured (0x88890026)");
        assert!(!device_change_may_fix(&failed(0x8889_000A)), "in use by another app");
        assert!(!device_change_may_fix(&failed(0x8889_0008)), "a format it refuses");
        assert!(!device_change_may_fix(&failed(0x8007_0005)), "access denied");
        // An output that is not WASAPI says it found none by its kind, and has no code.
        assert!(device_change_may_fix(&Error::new(ErrorKind::NoOutput, "none")));
        assert!(!device_change_may_fix(&Error::new(ErrorKind::Output, "in use")));
    }

    /// What Windows' word that a device changed means for a stream that plays: lost only when it says
    /// its device went, or fails while its endpoint reads as gone; in doubt when its endpoint reads as
    /// gone while it still answers; and a healthy stream on an active endpoint plays on, as does one
    /// whose failure may pass on an active endpoint, or whose endpoint's state cannot be read.
    #[test]
    fn a_healthy_stream_on_an_active_endpoint_is_never_judged_lost() {
        use EndpointReads::{Active, NotActive, Unknown};
        use StreamAnswer::{Answers, DeviceGone, Failed};
        assert_eq!(after_device_word(Answers, Active), AfterWord::PlaysOn, "healthy, on an active endpoint");
        assert_eq!(after_device_word(Answers, Unknown), AfterWord::PlaysOn, "healthy, its endpoint not read");
        assert_eq!(after_device_word(Failed, Active), AfterWord::PlaysOn, "a failure that may pass, as an endpoint comes up");
        assert_eq!(after_device_word(Failed, Unknown), AfterWord::PlaysOn);
        assert_eq!(after_device_word(DeviceGone, Active), AfterWord::Lost, "its device went");
        assert_eq!(after_device_word(DeviceGone, NotActive), AfterWord::Lost);
        assert_eq!(after_device_word(DeviceGone, Unknown), AfterWord::Lost);
        assert_eq!(after_device_word(Failed, NotActive), AfterWord::Lost, "it fails and its endpoint is gone");
        assert_eq!(after_device_word(Answers, NotActive), AfterWord::InDoubt, "Windows said so before the stream was cut off, or the endpoint reads so for a moment");
    }

    /// A stream in doubt is replaced only by one that opened elsewhere: one on the same endpoint (it
    /// is there after all) or none at all leaves it playing, unless it went meanwhile.
    #[test]
    fn a_stream_in_doubt_is_replaced_only_by_one_that_opened_elsewhere() {
        let not_asked = || -> bool { panic!("the old stream was looked at") };
        assert_eq!(settle_doubt(Some("{usb}"), Ok(Some("{speakers}")), not_asked), Doubt::TakeNew, "the device went: the default");
        assert_eq!(settle_doubt(Some("{usb}"), Ok(Some("{usb}")), not_asked), Doubt::KeepOld, "the same endpoint, there after all");
        assert_eq!(settle_doubt(Some("{usb}"), Ok(None), not_asked), Doubt::TakeNew, "an endpoint that cannot be told apart");
        assert_eq!(settle_doubt(None, Ok(Some("{speakers}")), not_asked), Doubt::TakeNew);
        assert_eq!(settle_doubt(Some("{usb}"), Err(()), || false), Doubt::KeepOld, "nothing opens: it plays on");
        assert_eq!(settle_doubt(Some("{usb}"), Err(()), || true), Doubt::Lost, "nothing opens, and it went meanwhile");
    }

    /// Opening a stream registers for Windows' word, opening it again keeps that one registration,
    /// and closing it unregisters: Windows lets go of the client (nothing holds what it told any
    /// more). Skips where there is no audio output to open (a CI runner).
    #[test]
    fn opening_a_stream_registers_for_windows_word_and_closing_it_unregisters() {
        let format = Format { sample_rate: 48_000, channels: 2 };
        let mut out = WasapiOutput::new();
        let started = Instant::now();
        if let Err(e) = out.open(format) {
            eprintln!("no audio output to open here ({}): nothing to check", e.message());
            return;
        }
        let opened = started.elapsed();
        let Some(listening) = &out.listening else {
            eprintln!("Windows would not take the callback here: nothing to check");
            out.close();
            return;
        };
        let heard = Arc::downgrade(&listening.heard);
        let started = Instant::now();
        out.open(format).expect("opens again");
        let reopened = started.elapsed();
        assert!(Arc::ptr_eq(&heard.upgrade().unwrap(), &out.listening.as_ref().unwrap().heard), "one registration across opens");
        // No word since the open: no move, and the stream plays on.
        assert_eq!(out.moved(), Ok(false));
        out.close();
        assert!(out.listening.is_none());
        assert!(heard.upgrade().is_none(), "Windows still holds the callback after close");
        println!("open with its registration: {opened:?}; opened again: {reopened:?}");
        // A closed output opened again registers again, and with no output chosen it follows the
        // default it opened on.
        if out.open(format).is_ok() {
            assert!(out.listening.is_some());
            assert!(out.stream.as_ref().unwrap().follows.is_some(), "it does not follow the default");
        }
        out.close();
        // On a chosen device it never follows the default, even when that device is the default.
        let Some(default) = devices().ok().and_then(|all| all.into_iter().find(|d| d.default)) else { return };
        let mut chosen = WasapiOutput::with_device(Some(default.id));
        if chosen.open(format).is_ok() {
            assert!(!chosen.on_default());
            assert!(chosen.stream.as_ref().unwrap().follows.is_none(), "a chosen device follows the default");
        }
        chosen.close();
    }

    /// Registering costs next to nothing, so it may come with an open. The first registration in a
    /// process may set things up (the app has registered its own long before a book plays), so the
    /// ones after it are timed. Skips where Windows will not take the callback.
    #[test]
    fn registering_for_windows_word_takes_under_a_few_milliseconds() {
        ensure_com();
        // SAFETY: COM activation of the device enumerator.
        let enumerator: IMMDeviceEnumerator = match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(e) => e,
            Err(e) => {
                eprintln!("no device enumerator here ({e}): nothing to check");
                return;
            }
        };
        let started = Instant::now();
        let first = match Listening::start(&enumerator) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("Windows would not take the callback here ({}): nothing to check", e.message());
                return;
            }
        };
        let first_took = started.elapsed();
        let mut took: Vec<Duration> = (0..7)
            .map(|_| {
                let started = Instant::now();
                let l = Listening::start(&enumerator).expect("registers again");
                let took = started.elapsed();
                drop(l);
                took
            })
            .collect();
        drop(first);
        took.sort();
        println!("registering: the first {first_took:?}, then {took:?}");
        assert!(took[3] < Duration::from_millis(5), "registering took {:?} (median)", took[3]);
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
