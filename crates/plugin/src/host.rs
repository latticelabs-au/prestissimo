//! [`Host`]: a plugin's way to Prestissimo.

use crate::abi::HostVtable;
use crate::types::*;
use crate::MAX_MESSAGE;
use std::ffi::c_void;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;

/// Prestissimo, as a plugin sees it. Cheap to clone, and usable from any of the plugin's threads.
///
/// Each method sends one call across the boundary and waits for the answer, which Prestissimo
/// gives on the calling thread. Every call but [`Host::act`] is answered at once. `act` waits for
/// Prestissimo's player, for up to 5 seconds, so make it from a thread the plugin starts and not
/// from [`crate::Plugin::event`]. A call that Prestissimo refuses (after the plugin stopped, say)
/// comes back at once: as an `Err` where the method returns a `Result`, and otherwise as nothing
/// or an empty value.
#[derive(Clone)]
pub struct Host {
    vtable: &'static HostVtable,
}

impl std::fmt::Debug for Host {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Host")
    }
}

/// Where an answer's bytes are written, on the caller's side.
struct Sink {
    bytes: Vec<u8>,
    over: bool,
}

/// Appends the host's answer to the caller's [`Sink`]. The host's bytes are copied, so no memory
/// changes sides.
unsafe extern "C" fn write_answer(out: *mut c_void, ptr: *const u8, len: usize) {
    if out.is_null() || len == 0 || ptr.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: `out` is the `Sink` that `Host::call` passed for this call, alive until the call
        // returns, and the host passes `len` readable bytes at `ptr`.
        let sink = unsafe { &mut *(out as *mut Sink) };
        if sink.over || sink.bytes.len() + len > MAX_MESSAGE {
            sink.over = true;
            return;
        }
        sink.bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, len) });
    }));
}

impl Host {
    /// A host from the table Prestissimo passed in at start. The table lives as long as the
    /// process does.
    pub(crate) fn from_vtable(vtable: &'static HostVtable) -> Host {
        Host { vtable }
    }

    /// Sends one call and reads the answer. A call too long to send is refused on this side and
    /// logged.
    pub fn call(&self, call: &HostCall) -> HostAnswer {
        let request = match serde_json::to_vec(call) {
            Ok(request) => request,
            Err(e) => return HostAnswer::Refused(format!("The call could not be written: {e}")),
        };
        if request.len() > MAX_MESSAGE {
            let why = format!("Prestissimo refused a message of {} bytes: the limit is 16 MiB.", request.len());
            // Short, so it is always sent.
            self.send(&HostCall::Log { line: why.clone() });
            return HostAnswer::Refused(why);
        }
        self.send_bytes(&request)
    }

    fn send(&self, call: &HostCall) -> HostAnswer {
        match serde_json::to_vec(call) {
            Ok(request) if request.len() <= MAX_MESSAGE => self.send_bytes(&request),
            _ => HostAnswer::Refused("The call could not be sent.".into()),
        }
    }

    fn send_bytes(&self, request: &[u8]) -> HostAnswer {
        let mut sink = Sink { bytes: Vec::new(), over: false };
        // SAFETY: the table is Prestissimo's, with its own `ctx`; `request` is readable for the
        // whole call, and `write_answer` gets the `Sink` it expects, alive until the call returns.
        let _status = unsafe { (self.vtable.call)(self.vtable.ctx, request.as_ptr(), request.len(), &mut sink as *mut Sink as *mut c_void, write_answer) };
        if sink.over {
            return HostAnswer::Refused("Prestissimo's answer was over 16 MiB.".into());
        }
        // A refusal (status 1) carries its reason as a `Refused` answer, so the answer alone says
        // what happened.
        serde_json::from_slice(&sink.bytes).unwrap_or_else(|_| HostAnswer::Refused("Prestissimo's answer could not be read.".into()))
    }

    fn done(&self, call: HostCall) -> Result<(), String> {
        match self.call(&call) {
            HostAnswer::Ok => Ok(()),
            HostAnswer::Refused(why) => Err(why),
            other => Err(format!("Prestissimo answered {other:?}.")),
        }
    }

    // Screens.

    /// Publishes the plugin's screen. Prestissimo draws the latest one it has.
    pub fn show(&self, screen: Screen) {
        self.call(&HostCall::Show(screen));
    }

    /// A one-line notice in the plugin's mode, until the next key. While another mode is on
    /// screen, it shows there instead, after the plugin's name: on Apple Music's status line, or
    /// in place of another plugin's hints.
    pub fn notice(&self, text: &str) {
        self.call(&HostCall::Notice { text: text.into() });
    }

    /// A yes or no question in the plugin's mode. The answer comes back as [`Event::Answer`].
    ///
    /// - The question waits in the mode until the user answers it. While another mode is on
    ///   screen, a notice there says the plugin asks.
    /// - A newer question replaces one still waiting, which then gets no answer.
    /// - A plugin without a mode gets `no` at once.
    pub fn ask(&self, id: &str, question: &str) {
        self.call(&HostCall::Ask { id: id.into(), question: question.into() });
    }

    /// The plugin's page under Settings › Plugins. Submitting it sends [`Event::Settings`].
    pub fn settings_form(&self, form: Form) {
        self.call(&HostCall::SettingsForm(form));
    }

    // The player service.

    /// Plays these tracks. Whatever else plays stops first.
    pub fn play(&self, request: PlayRequest) -> Result<(), String> {
        self.done(HostCall::Play(request))
    }

    pub fn player(&self, command: PlayerCommand) -> Result<(), String> {
        self.done(HostCall::Player(command))
    }

    /// Where the player service is in what this plugin plays, in seconds.
    pub fn position(&self) -> Option<f64> {
        match self.call(&HostCall::Position) {
            HostAnswer::Position(at) => at,
            _ => None,
        }
    }

    /// For a plugin that plays its own audio: what plays now, so watchers and the media overlay
    /// see it. `None` when it stopped.
    pub fn report_playing(&self, playing: Option<Playing>) {
        self.call(&HostCall::ReportPlaying(playing));
    }

    // The download service.

    /// Starts a job, or queues it behind this plugin's running one.
    pub fn download(&self, job: DownloadJob) -> Result<(), String> {
        self.done(HostCall::Download(job))
    }

    pub fn stop_download(&self, job: &str) {
        self.call(&HostCall::StopDownload { job: job.into() });
    }

    /// Deletes a job's files. A file still open (a book stopped just before, whose player is
    /// closing) is waited for, up to 2 seconds.
    pub fn remove_download(&self, job: &str) -> Result<(), String> {
        self.done(HostCall::RemoveDownload { job: job.into() })
    }

    pub fn downloads(&self) -> Vec<DownloadStatus> {
        match self.call(&HostCall::Downloads) {
            HostAnswer::Downloads(list) => list,
            _ => Vec::new(),
        }
    }

    /// The path of the file whose [`DownloadFile`](crate::DownloadFile) id is `file_id` (its id,
    /// not its name), in job `job_id`, once that job is wholly on disk.
    pub fn local_file(&self, job_id: &str, file_id: &str) -> Option<PathBuf> {
        match self.call(&HostCall::LocalFile { job: job_id.into(), file: file_id.into() }) {
            HostAnswer::LocalFile(path) => path,
            _ => None,
        }
    }

    // Watching and acting.

    /// Turns [`Event::Watch`] on or off.
    pub fn watch(&self, on: bool) {
        self.call(&HostCall::Watch { on });
    }

    /// Acts on Prestissimo's own player. Unlike every other call, this one waits for the player,
    /// for up to 5 seconds, so make it from a thread the plugin starts and not from
    /// [`crate::Plugin::event`]. While Prestissimo quits, it is answered at once with an error.
    pub fn act(&self, op: ControlOp) -> ControlAnswer {
        match self.call(&HostCall::Act(op)) {
            HostAnswer::Control(answer) => answer,
            HostAnswer::Refused(why) => ControlAnswer::Error(why),
            other => ControlAnswer::Error(format!("Prestissimo answered {other:?}.")),
        }
    }

    // Storage.

    /// The plugin's own folder, `%APPDATA%\prestissimo\plugin-data\<id>`. A refusal (after the
    /// plugin stopped, say) is an `Err`, never an empty path that would point at the current
    /// folder.
    pub fn data_dir(&self) -> Result<PathBuf, String> {
        match self.call(&HostCall::DataDir) {
            HostAnswer::DataDir(path) if path.is_absolute() => Ok(path),
            HostAnswer::DataDir(path) => Err(format!("Prestissimo answered a folder that is not a full path: {}.", path.display())),
            HostAnswer::Refused(why) => Err(why),
            other => Err(format!("Prestissimo answered {other:?}.")),
        }
    }

    pub fn setting(&self, key: &str) -> Option<serde_json::Value> {
        match self.call(&HostCall::Setting { key: key.into() }) {
            HostAnswer::Setting(value) => value,
            _ => None,
        }
    }

    pub fn set_setting(&self, key: &str, value: serde_json::Value) {
        self.call(&HostCall::SetSetting { key: key.into(), value });
    }

    /// A secret, kept in a file only the user's account can read.
    pub fn secret(&self, key: &str) -> Option<String> {
        match self.call(&HostCall::Secret { key: key.into() }) {
            HostAnswer::Secret(value) => value.map(|v| v.0),
            _ => None,
        }
    }

    /// Stores a secret, or removes it with `None`.
    pub fn set_secret(&self, key: &str, value: Option<&str>) {
        self.call(&HostCall::SetSecret { key: key.into(), value: value.map(|v| Hidden(v.into())) });
    }

    /// A line in Prestissimo's log for this plugin.
    pub fn log(&self, line: &str) {
        self.call(&HostCall::Log { line: line.into() });
    }
}
