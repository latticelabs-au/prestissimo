//! A2DP receives the phone's audio. Apple Media Service (AMS) independently
//! supplies Now Playing events and transport controls on a paired iPhone.
//! A slow media-service lookup must never delay releasing the audio route.

use super::{display_text, Button, Event, Media, Notifier, Request, Screen, Sender};
use crate::inbox::Update;
use anyhow::{bail, ensure, Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Instant;
use windows::core::{IInspectable, GUID, HSTRING};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattClientCharacteristicConfigurationDescriptorValue as Ccc, GattCommunicationStatus as Status, GattDeviceService,
    GattValueChangedEventArgs,
};
use windows::Devices::Bluetooth::{BluetoothCacheMode, BluetoothConnectionStatus, BluetoothLEDevice};
use windows::Devices::Enumeration::DeviceInformation;
use windows::Foundation::TypedEventHandler;
use windows::Media::Audio::{AudioPlaybackConnection, AudioPlaybackConnectionOpenResultStatus as OpenStatus, AudioPlaybackConnectionState};
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows::Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED};

const AMS: GUID = GUID::from_u128(0x89d3502b_0f36_433a_8ef4_c502ad55f8dc);
const COMMAND: GUID = GUID::from_u128(0x9b3c81d8_57b1_4a8a_b8df_0e56f7ca51c2);
const UPDATE: GUID = GUID::from_u128(0x2f7cabce_808d_411f_9a0c_bb92ba96c102);
const ATTRIBUTE: GUID = GUID::from_u128(0xc6b2f38c_23ab_46d8_a6ab_a3a870bbd5d7);

pub(super) fn start(notifier: Notifier, generation: Arc<AtomicU64>) -> std::io::Result<Sender> {
    let (tx, rx) = mpsc::channel();
    let callbacks = tx.clone();
    std::thread::Builder::new().name("prologue".into()).spawn(move || {
        // SAFETY: a dedicated worker, balanced after the last WinRT object is dropped.
        let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };
        let mut phones = Vec::new();
        let mut player: Option<Connection> = None;
        for (id, request) in rx {
            if generation.load(Ordering::Acquire) != id {
                continue;
            }
            let show = |screen| notifier.send(Update::Prologue(Box::new(Event { generation: id, screen })));
            let result = match request {
                Request::Quit => break,
                Request::Close | Request::Discover => {
                    player = None;
                    phones.clear();
                    if matches!(request, Request::Close) {
                        continue;
                    }
                    if initialized.is_err() {
                        show(Screen::Failed("Windows Bluetooth is unavailable.".into()));
                        continue;
                    }
                    discover(&mut phones).map(|names| Screen::Phones { names, selected: 0 })
                }
                Request::BluetoothSettings => {
                    if let Err(message) = crate::app::settings::open_target("ms-settings:bluetooth") {
                        show(Screen::Failed(format!("Open Bluetooth in Windows Settings. {message}")));
                    }
                    continue;
                }
                Request::Connect(index) => {
                    let Some(phone) = phones.get(index) else { continue };
                    match Connection::listen(phone, id, &callbacks) {
                        Ok(connection) => player = Some(connection),
                        Err(e) => show(Screen::Failed(e.to_string())),
                    }
                    continue;
                }
                Request::Started(result) => {
                    let Some(connection) = player.as_ref() else { continue };
                    if connection.opened() {
                        // The phone initiated a connection during StartAsync.
                        let _ = callbacks.send((id, Request::AudioChanged));
                    } else if let Err(message) = result.and_then(|_| connection.open(id, &callbacks).map_err(|e| e.to_string())) {
                        show(Screen::Failed(message));
                    }
                    continue;
                }
                Request::Opened(_) | Request::AudioChanged => {
                    let Some(connection) = player.as_mut() else { continue };
                    if connection.opened() {
                        if connection.was_open {
                            continue;
                        }
                        connection.was_open = true;
                        // A single BLE match is insufficient when multiple classic
                        // audio sources have the same name.
                        let unique = !connection.name.is_empty() && phones.iter().filter(|p| p.name == connection.name).count() == 1;
                        if unique {
                            show(connection.screen(Media::default(), "Connecting controls...".into()));
                            connection.controls = Controller::start(connection.name.clone(), id, &callbacks, generation.clone()).ok();
                        }
                        if connection.controls.is_none() {
                            show(connection.screen(Media::default(), AUDIO_ONLY.into()));
                        }
                    } else if connection.was_open {
                        // Stop callbacks on this session before the next discovery.
                        player = None;
                        show(Screen::Failed("Phone disconnected. Press r to reconnect.".into()));
                    } else if let Request::Opened(Err(message)) = request {
                        // Keep listening after a failed outgoing request. The
                        // phone can still initiate a connection until Esc.
                        show(Screen::Failed(message));
                    }
                    continue;
                }
                Request::Controls(media, message) => {
                    let Some(connection) = player.as_ref().filter(|c| c.opened()) else { continue };
                    Ok(connection.screen(*media, message))
                }
                Request::Press(button) => {
                    if let Some(c) = player.as_ref().filter(|c| c.opened()) {
                        if let Some(controller) = &c.controls {
                            let _ = controller.commands.send(Control::Press(button));
                        }
                    }
                    continue;
                }
            };
            show(result.unwrap_or_else(|e| Screen::Failed(e.to_string())));
        }
        drop(player);
        drop(phones);
        if initialized.is_ok() {
            unsafe { RoUninitialize() };
        }
    })?;
    Ok(tx)
}

struct Phone {
    name: String,
    id: HSTRING,
}

fn discover(phones: &mut Vec<Phone>) -> Result<Vec<String>> {
    let selector = AudioPlaybackConnection::GetDeviceSelector()?;
    let sources = DeviceInformation::FindAllAsyncAqsFilter(&selector)?.join()?;
    for device in &sources {
        phones.push(Phone { name: display_text(&device.Name()?.to_string_lossy()), id: device.Id()? });
    }
    ensure!(!phones.is_empty(), "Pair your phone in Windows Bluetooth settings, then press r.");
    phones.sort_by_key(|p| p.name.to_lowercase());
    Ok(phones.iter().map(|phone| phone.name.clone()).collect())
}

struct Connection {
    name: String,
    audio: AudioPlaybackConnection,
    changed: i64,
    was_open: bool,
    controls: Option<Controller>,
}

impl Connection {
    fn listen(phone: &Phone, id: u64, tx: &Sender) -> Result<Self> {
        let audio = AudioPlaybackConnection::TryCreateFromId(&phone.id).context("Windows could not open this audio source.")?;
        let updates = tx.clone();
        let changed = audio.StateChanged(&TypedEventHandler::<AudioPlaybackConnection, IInspectable>::new(move |_, _| {
            let _ = updates.send((id, Request::AudioChanged));
            Ok(())
        }))?;
        let connection = Self { name: phone.name.clone(), audio, changed, was_open: false, controls: None };
        // Complete asynchronously so Esc can close a receiver whose phone is
        // asleep. Late completions are tagged with this connection's generation.
        let events = tx.clone();
        connection.audio.StartAsync()?.when(move |result| {
            let result = result.map_err(|_| "Turn on Bluetooth in Windows and on the phone.".into());
            let _ = events.send((id, Request::Started(result)));
        })?;
        Ok(connection)
    }

    fn open(&self, id: u64, tx: &Sender) -> Result<()> {
        let events = tx.clone();
        self.audio.OpenAsync()?.when(move |result| {
            let status = (|| -> Result<()> {
                let result = result?;
                match result.Status()? {
                    OpenStatus::Success => Ok(()),
                    OpenStatus::DeniedBySystem => bail!("Windows denied the audio connection. Check Bluetooth settings."),
                    OpenStatus::RequestTimedOut => bail!("The phone did not respond. Move it closer and press r."),
                    _ => {
                        let code = result.ExtendedError()?.0 as u32;
                        // ERROR_GEN_FAILURE can also mean that the devices no
                        // longer agree on their saved Bluetooth pairing.
                        if code == 0x8007001F {
                            bail!("Windows couldn't connect ({code:#010X}). Check Bluetooth on both devices. If it keeps failing, pair them again.");
                        }
                        bail!("Choose this PC in the phone's Bluetooth settings or press r to retry ({code:#010X}).");
                    }
                }
            })();
            let _ = events.send((id, Request::Opened(status.map_err(|e| e.to_string()))));
        })?;
        Ok(())
    }

    fn opened(&self) -> bool {
        self.audio.State() == Ok(AudioPlaybackConnectionState::Opened)
    }

    fn screen(&self, media: Media, message: String) -> Screen {
        Screen::Connected { phone: self.name.clone(), media, message }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.controls = None;
        let _ = self.audio.RemoveStateChanged(self.changed);
        let _ = self.audio.Close();
    }
}

const AUDIO_ONLY: &str = "Audio connected. Use Prologue on your phone for controls.";

enum Control {
    Entity(Vec<u8>, Instant),
    Commands(Vec<u8>),
    Press(Button),
    Disconnected,
}

/// AMS discovery and reads can block for seconds. Release A2DP immediately
/// on Esc even if Windows is waiting for a low energy device to respond.
struct Controller {
    commands: mpsc::Sender<Control>,
    closed: Arc<AtomicBool>,
}

impl Controller {
    fn start(name: String, id: u64, tx: &Sender, generation: Arc<AtomicU64>) -> std::io::Result<Self> {
        let (commands, rx) = mpsc::channel();
        let controller = Self { commands: commands.clone(), closed: Arc::default() };
        let closed = controller.closed.clone();
        let events = tx.clone();
        std::thread::Builder::new().name("prologue-controls".into()).spawn(move || {
            let cancelled = || closed.load(Ordering::Acquire) || generation.load(Ordering::Acquire) != id;
            let show = |media: &Media, message: &str| {
                if !cancelled() {
                    let _ = events.send((id, Request::Controls(Box::new(media.clone()), message.into())));
                }
            };
            // SAFETY: WinRT lives on this worker until the remote is dropped.
            if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
                show(&Media::default(), AUDIO_ONLY);
                return;
            }
            if let Ok(remote) = Remote::connect(&name, &commands, &cancelled) {
                let mut media = Media::default();
                show(&media, "Play a book in Prologue on your phone.");
                for event in rx {
                    if cancelled() || matches!(event, Control::Disconnected) {
                        break;
                    }
                    match remote.receive(&mut media, event) {
                        Ok(false) => continue,
                        Ok(true) if media.track.is_none() => show(&media, "Play a book in Prologue on your phone."),
                        Ok(true) => show(&media, ""),
                        Err(e) => show(&media, &e.to_string()),
                    }
                }
            }
            show(&Media::default(), AUDIO_ONLY);
            unsafe { RoUninitialize() };
        })?;
        Ok(controller)
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.commands.send(Control::Disconnected);
    }
}

fn characteristic(service: &GattDeviceService, uuid: GUID) -> Result<GattCharacteristic> {
    let found = service.GetCharacteristicsForUuidAsync(uuid)?.join()?;
    ensure!(found.Status()? == Status::Success, "Bluetooth media characteristic unavailable");
    Ok(found.Characteristics()?.GetAt(0)?)
}

fn write(ch: &GattCharacteristic, bytes: &[u8]) -> Result<()> {
    let data = DataWriter::new()?;
    data.WriteBytes(bytes)?;
    let status = ch.WriteValueAsync(&data.DetachBuffer()?)?.join()?;
    ensure!(status == Status::Success, "Media service write failed ({})", status.0);
    Ok(())
}

fn read(buffer: IBuffer) -> windows::core::Result<Vec<u8>> {
    let reader = DataReader::FromBuffer(&buffer)?;
    let mut bytes = vec![0; reader.UnconsumedBufferLength()? as usize];
    reader.ReadBytes(&mut bytes)?;
    Ok(bytes)
}

struct Subscription(GattCharacteristic, i64);

impl Subscription {
    fn new(ch: &GattCharacteristic, tx: &mpsc::Sender<Control>, packet: fn(Vec<u8>) -> Control) -> Result<Self> {
        let tx = tx.clone();
        let cookie = ch.ValueChanged(&TypedEventHandler::<GattCharacteristic, GattValueChangedEventArgs>::new(move |_, ev| {
            if let Some(ev) = ev.as_ref() {
                let _ = tx.send(packet(read(ev.CharacteristicValue()?)?));
            }
            Ok(())
        }))?;
        let subscription = Self(ch.clone(), cookie);
        let status = ch.WriteClientCharacteristicConfigurationDescriptorAsync(Ccc::Notify)?.join()?;
        ensure!(status == Status::Success, "Phone notifications unavailable ({})", status.0);
        Ok(subscription)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        let _ = self.0.RemoveValueChanged(self.1);
    }
}

struct Remote {
    device: BluetoothLEDevice,
    service: GattDeviceService,
    command: GattCharacteristic,
    update: GattCharacteristic,
    changed: i64,
    subscriptions: Vec<Subscription>,
}

impl Remote {
    fn connect(name: &str, tx: &mpsc::Sender<Control>, cancelled: &dyn Fn() -> bool) -> Result<Self> {
        ensure!(!cancelled(), "Connection closed");
        // Windows enumerates classic audio and LE separately. Never send
        // controls to a different phone when the matching name is ambiguous.
        let filter = BluetoothLEDevice::GetDeviceSelectorFromPairingState(true)?;
        let paired = DeviceInformation::FindAllAsyncAqsFilter(&filter)?.join()?;
        let mut matches = Vec::new();
        for device in &paired {
            if device.Name()?.to_string_lossy() == name {
                matches.push(device.Id()?);
            }
        }
        ensure!(matches.len() == 1, "No unique paired media controller");
        ensure!(!cancelled(), "Connection closed");
        let device = BluetoothLEDevice::FromIdAsync(&matches[0])?.join()?;
        let services = device.GetGattServicesForUuidWithCacheModeAsync(AMS, BluetoothCacheMode::Uncached)?.join()?;
        ensure!(services.Status()? == Status::Success, "Phone media service unavailable");
        ensure!(!cancelled(), "Connection closed");
        let service = services.Services()?.GetAt(0)?;
        let command = characteristic(&service, COMMAND)?;
        let update = characteristic(&service, UPDATE)?;
        let events = tx.clone();
        let changed = device.ConnectionStatusChanged(&TypedEventHandler::<BluetoothLEDevice, IInspectable>::new(move |source, _| {
            if let Some(phone) = source.as_ref() {
                if phone.ConnectionStatus()? == BluetoothConnectionStatus::Disconnected {
                    let _ = events.send(Control::Disconnected);
                }
            }
            Ok(())
        }))?;
        let mut remote = Self { device, service, command, update, changed, subscriptions: Vec::new() };
        // Stamp playback information at receipt. Reading a long title can
        // otherwise move the displayed clock behind the actual phone.
        remote.subscriptions.push(Subscription::new(&remote.update, tx, |bytes| Control::Entity(bytes, Instant::now()))?);
        if let Ok(commands) = Subscription::new(&remote.command, tx, Control::Commands) {
            remote.subscriptions.push(commands);
        }
        ensure!(!cancelled(), "Connection closed");
        // Request only the active player's name until Prologue has focus.
        write(&remote.update, &[0, 0])?;
        Ok(remote)
    }

    fn receive(&self, media: &mut Media, event: Control) -> Result<bool> {
        match event {
            Control::Commands(commands) => media.supported = Some(commands),
            Control::Entity(bytes, received) => {
                let active = media.track.is_some();
                if !media.notification(&bytes, received, |entity, attribute| self.full_value(entity, attribute).ok()) {
                    return Ok(false);
                }
                if active != media.track.is_some() {
                    // Refresh the timeline on every change of active player.
                    self.watch_track(!active)?;
                }
            }
            Control::Press(button) => {
                if let Some(id) = media.command(button).map_err(anyhow::Error::msg)? {
                    write(&self.command, &[id]).context("Phone control failed. Press r to reconnect.")?;
                }
            }
            Control::Disconnected => return Ok(false),
        }
        Ok(true)
    }

    fn watch_track(&self, active: bool) -> Result<()> {
        // Player: name, playback state/rate/elapsed, volume. Track: artist,
        // album (book), title (often a chapter), timeline duration.
        write(&self.update, if active { &[0, 0, 1, 2] } else { &[0, 0] })?;
        write(&self.update, if active { &[2, 0, 1, 2, 3] } else { &[2] })
    }

    fn full_value(&self, entity: u8, attribute: u8) -> Result<Vec<u8>> {
        let attribute_reader = characteristic(&self.service, ATTRIBUTE)?;
        write(&attribute_reader, &[entity, attribute])?;
        let result = attribute_reader.ReadValueWithCacheModeAsync(BluetoothCacheMode::Uncached)?.join()?;
        ensure!(result.Status()? == Status::Success, "Full media attribute unavailable");
        Ok(read(result.Value()?)?)
    }
}

impl Drop for Remote {
    fn drop(&mut self) {
        let _ = self.device.RemoveConnectionStatusChanged(self.changed);
        self.subscriptions.clear();
        let _ = self.service.Close();
        let _ = self.device.Close();
    }
}
