//! The audio output: which device Prestissimo plays on, chosen once for every source (Apple Music
//! through the engine, every plugin's books through the player service) and remembered.
//!
//! The choice is the endpoint's id and the name it had, so that when the device goes away the
//! player can say which one: it plays on the system default output meanwhile and says so. The
//! choice is kept, and applied again when a later listing shows the device back. The rest of this
//! module is the logic over what Windows lists.
//!
//! The outputs are listed on a thread of their own ([`Watch`]), never on the UI thread and never
//! behind Settings' slow work (an update check, a plugin download). That thread registers for
//! Windows' word that the outputs changed (an output plugged in or pulled out, turned on or off,
//! asleep or awake, or a new default) as the player starts, and lists them at once on each burst of
//! it, as well as whenever the app asks ([`crate::settings::Request::Outputs`]). Each list reaches
//! the app through the inbox ([`crate::settings::Outcome::Outputs`]), with a window attached or not.
//! So a chosen output that goes away mid-song, or comes back, is acted on then, not at the next
//! song. Nothing runs between changes: no timer. Each list Windows' word brings goes to
//! `headless.log`, by name, when it differs from the one logged before ([`ListingLog`]): Windows says
//! one change three or four times over.

pub use prestissimo_pluginhost::OutputDevice;

use crate::inbox::{Notifier, Update};
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

/// What the player falls back on when Windows will not say that the outputs changed.
pub const WITHOUT_WORD: &str = "The player looks at the outputs when a song fails or finds no output, when a missing choice may be back as a song starts, and when Settings opens.";

/// How long dropping a [`Watch`] waits for its thread to let go of Windows' word.
const STOP_WAIT: Duration = Duration::from_millis(500);

/// What wakes the outputs thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// Windows says the outputs changed.
    Windows,
    /// The app asks for them.
    App,
    /// The watch is going.
    Stop,
}

/// The outputs, listed on a thread of their own: on each burst of Windows' word that they changed,
/// and whenever the app asks ([`Watch::list`]). Dropping it lets go of Windows' word (on that
/// thread, waited for at most [`STOP_WAIT`]), so nothing is called after the player has gone.
pub struct Watch {
    asks: Sender<Ask>,
    /// Closed by the thread as it ends, once Windows' word is let go.
    ended: Receiver<()>,
}

impl Watch {
    /// The real PC's: Windows' word through [`prestissimo_pluginhost::watch_output_devices`], the
    /// outputs from [`prestissimo_pluginhost::output_devices`], each list to the app through
    /// `notifier`, and a line to `log` (headless.log) for each list Windows' word brought.
    pub fn start(notifier: Notifier, log: fn(&str)) -> Watch {
        let mut logged = ListingLog::default();
        Watch::start_with(
            |word| prestissimo_pluginhost::watch_output_devices(word).map_err(|e| e.message().to_owned()),
            || prestissimo_pluginhost::output_devices().map_err(|e| e.message().to_owned()),
            move |list, windows| {
                if let Some(line) = logged.line(&list, windows) {
                    log(&line);
                }
                notifier.send(Update::Settings(crate::settings::Outcome::Outputs(list)));
            },
            log,
        )
    }

    /// [`Watch::start`] with the parts given (fakes in tests). On its thread, `register` is handed
    /// what Windows' word calls, once, first thing, and returns what keeps that word coming until it
    /// is dropped (an error says why there is none: `log` hears it). Then `list` runs once for each
    /// burst of that word and each ask, for all of it at once: a burst that comes while it lists
    /// brings one list more, so nothing said is missed, and none waits behind another job. `post`
    /// gets each list, and whether Windows' word brought it.
    pub fn start_with<G: 'static>(
        register: impl FnOnce(Box<dyn Fn() + Send + Sync>) -> Result<G, String> + Send + 'static,
        mut list: impl FnMut() -> Result<Vec<OutputDevice>, String> + Send + 'static,
        mut post: impl FnMut(Result<Vec<OutputDevice>, String>, bool) + Send + 'static,
        log: impl Fn(&str) + Send + 'static,
    ) -> Watch {
        let (asks, rx) = mpsc::channel::<Ask>();
        let (said_ended, ended) = mpsc::channel::<()>();
        let windows = asks.clone();
        let started = std::thread::Builder::new().name("outputs".into()).spawn(move || {
            let _ended = said_ended;
            // Never waits: Windows asks that of its callback. A message is all it costs.
            let word: Box<dyn Fn() + Send + Sync> = Box::new(move || {
                let _ = windows.send(Ask::Windows);
            });
            let watch = register(word).map_err(|why| log(&format!("{why} {WITHOUT_WORD}"))).ok();
            serve(&rx, &mut list, &mut post);
            drop(watch);
        });
        if let Err(e) = started {
            crate::state::log_headless(&format!("The audio outputs could not be watched ({e}). {WITHOUT_WORD}"));
        }
        Watch { asks, ended }
    }

    /// Lists the outputs on the watch's thread, now; the list reaches the app as every list does.
    /// Never waits.
    pub fn list(&self) {
        let _ = self.asks.send(Ask::App);
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        if self.asks.send(Ask::Stop).is_ok() {
            // Done when the thread ends (the channel closes), or the wait is up.
            let _ = self.ended.recv_timeout(STOP_WAIT);
        }
    }
}

/// The outputs thread's loop: asleep until something is asked, then one list for everything asked
/// by then, until the watch goes.
fn serve(rx: &Receiver<Ask>, list: &mut impl FnMut() -> Result<Vec<OutputDevice>, String>, post: &mut impl FnMut(Result<Vec<OutputDevice>, String>, bool)) {
    while let Ok(first) = rx.recv() {
        let asked: Vec<Ask> = std::iter::once(first).chain(rx.try_iter()).collect();
        if asked.contains(&Ask::Stop) {
            return;
        }
        post(list(), asked.contains(&Ask::Windows));
    }
}

/// What of the lists Windows' word brings goes to `headless.log`: a line only when it differs from
/// the one logged before. Windows says one change three or four times over, and each word brought a
/// list, and an identical line, of its own.
#[derive(Debug, Default)]
pub struct ListingLog {
    last: Option<String>,
}

impl ListingLog {
    /// The line to log for `list`, which Windows' word brought when `windows` (one the app asked for
    /// is never logged): None when it is the line logged last.
    pub fn line(&mut self, list: &Result<Vec<OutputDevice>, String>, windows: bool) -> Option<String> {
        if !windows {
            return None;
        }
        let line = listing_line(list);
        if self.last.as_deref() == Some(line.as_str()) {
            return None;
        }
        self.last = Some(line.clone());
        Some(line)
    }
}

/// The line `headless.log` gets when Windows says the outputs changed and they are listed: their
/// names, the default marked, and never an id.
pub fn listing_line(list: &Result<Vec<OutputDevice>, String>) -> String {
    match list {
        Ok(devices) if devices.is_empty() => "Windows says the audio outputs changed: none is active".to_owned(),
        Ok(devices) => {
            let names: Vec<String> = devices.iter().map(|d| if d.default { format!("{} (default)", d.name) } else { d.name.clone() }).collect();
            format!("Windows says the audio outputs changed: {}", names.join(", "))
        }
        Err(why) => format!("Windows says the audio outputs changed, and they could not be listed: {why}"),
    }
}

/// Whether two Windows endpoint ids name the same output: Windows does not tell their letters'
/// case apart (a GUID may be written in capitals).
fn same_id(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// The output chosen: a Windows audio endpoint id, and its name when it was chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub name: String,
}

/// What Settings lists first, and the output of a player that has none chosen.
pub const SYSTEM_DEFAULT: &str = "System default";

/// What a fresh list of the outputs meant for the choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Listed {
    /// The choice stands.
    Same,
    /// The chosen output is not there (named): everything plays on the system default until it
    /// is listed again. The choice itself is kept.
    Gone(String),
    /// The chosen output is listed again (named): it is played on again.
    Back(String),
}

/// The choice and the outputs last found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Output {
    chosen: Option<Choice>,
    /// The choice was not among the outputs of the last listing: it plays on the default.
    absent: bool,
    known: Vec<OutputDevice>,
}

impl Output {
    /// Plays on `chosen`, or on the system default.
    pub fn new(chosen: Option<Choice>) -> Output {
        Output { chosen, absent: false, known: Vec::new() }
    }

    /// The choice is made but its output is not listed now.
    pub fn is_absent(&self) -> bool {
        self.absent
    }

    /// The choice, for saving.
    pub fn choice(&self) -> Option<&Choice> {
        self.chosen.as_ref()
    }

    /// The endpoint id to play on: None is the system default, which is also what plays while
    /// the choice is absent.
    pub fn device(&self) -> Option<&str> {
        self.chosen.as_ref().filter(|_| !self.absent).map(|c| c.id.as_str())
    }

    /// What it is called: the chosen output's name, or "System default".
    pub fn name(&self) -> &str {
        self.chosen.as_ref().map_or(SYSTEM_DEFAULT, |c| c.name.as_str())
    }

    /// How many choices Settings lists: the system default, then each output found.
    pub fn len(&self) -> usize {
        1 + self.known.len()
    }

    /// Always at least the system default.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Choice `i`'s name: 0 is "System default".
    pub fn label(&self, i: usize) -> &str {
        match i.checked_sub(1).and_then(|k| self.known.get(k)) {
            Some(device) => &device.name,
            None => SYSTEM_DEFAULT,
        }
    }

    /// Whether choice `i` is the one in use.
    pub fn is_chosen(&self, i: usize) -> bool {
        match (i.checked_sub(1).and_then(|k| self.known.get(k)), self.chosen.as_ref().filter(|_| !self.absent)) {
            (None, None) => i == 0,
            (Some(device), Some(c)) => same_id(&device.id, &c.id),
            _ => false,
        }
    }

    /// Chooses choice `i` of the list. False when it was already in use, or there is none.
    pub fn choose(&mut self, i: usize) -> bool {
        // The system default, chosen while a missing output is kept, lets that choice go.
        let lets_go = i == 0 && self.chosen.is_some();
        if i >= self.len() || (self.is_chosen(i) && !lets_go) {
            return false;
        }
        self.absent = false;
        self.chosen = i.checked_sub(1).and_then(|k| self.known.get(k)).map(|d| Choice { id: d.id.clone(), name: d.name.clone() });
        true
    }

    /// The outputs Windows lists now. A chosen output that is not among them is gone: it plays on
    /// the system default meanwhile, the choice is kept, and a later listing that has it again
    /// says it is back. An output whose name changed is kept as chosen under its new name.
    pub fn listed(&mut self, devices: Vec<OutputDevice>) -> Listed {
        self.known = devices;
        let Some(chosen) = self.chosen.as_mut() else { return Listed::Same };
        match self.known.iter().find(|d| same_id(&d.id, &chosen.id)) {
            Some(device) => {
                chosen.name.clone_from(&device.name);
                // Spelled as Windows spells it now, for every player it is handed to.
                chosen.id.clone_from(&device.id);
                if std::mem::replace(&mut self.absent, false) {
                    Listed::Back(chosen.name.clone())
                } else {
                    Listed::Same
                }
            }
            None if self.absent => Listed::Same,
            None => {
                self.absent = true;
                Listed::Gone(chosen.name.clone())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str) -> OutputDevice {
        OutputDevice { id: id.into(), name: name.into(), default: false }
    }

    fn two() -> Vec<OutputDevice> {
        vec![device("{a}", "Speakers (Realtek)"), device("{b}", "Headphones (USB)")]
    }

    #[test]
    fn the_list_starts_with_the_system_default_and_names_the_one_in_use() {
        let mut out = Output::default();
        assert_eq!((out.len(), out.label(0), out.device(), out.name()), (1, SYSTEM_DEFAULT, None, SYSTEM_DEFAULT));
        assert_eq!(out.listed(two()), Listed::Same);
        let labels: Vec<&str> = (0..out.len()).map(|i| out.label(i)).collect();
        assert_eq!(labels, [SYSTEM_DEFAULT, "Speakers (Realtek)", "Headphones (USB)"]);
        assert!(out.is_chosen(0) && !out.is_chosen(1) && !out.is_chosen(2));
    }

    #[test]
    fn choosing_an_output_is_a_change_once() {
        let mut out = Output::default();
        out.listed(two());
        assert!(!out.choose(0), "the system default is already in use");
        assert!(out.choose(2));
        assert_eq!((out.device(), out.name()), (Some("{b}"), "Headphones (USB)"));
        assert!(out.is_chosen(2) && !out.is_chosen(0));
        assert!(!out.choose(2) && !out.choose(9));
        assert!(out.choose(0));
        assert_eq!(out.device(), None);
    }

    #[test]
    fn an_output_that_goes_away_falls_back_to_the_default_and_names_itself() {
        let mut out = Output::new(Some(Choice { id: "{b}".into(), name: "Headphones (USB)".into() }));
        // Before the first list, the choice stands (nothing is known yet).
        assert_eq!(out.device(), Some("{b}"));
        assert_eq!(out.listed(two()), Listed::Same);
        assert!(out.is_chosen(2));
        assert_eq!(out.listed(vec![device("{a}", "Speakers (Realtek)")]), Listed::Gone("Headphones (USB)".into()));
        assert_eq!((out.device(), out.name()), (None, "Headphones (USB)"), "plays on the default, the choice is kept");
        assert!(out.is_absent() && out.is_chosen(0) && out.choice().is_some());
        assert_eq!(out.listed(vec![device("{a}", "Speakers (Realtek)")]), Listed::Same, "told once");
        // Switched on later: played on again.
        assert_eq!(out.listed(two()), Listed::Back("Headphones (USB)".into()));
        assert_eq!(out.device(), Some("{b}"));
        assert!(!out.is_absent() && out.is_chosen(2));
        assert_eq!(out.listed(two()), Listed::Same, "told once");
    }

    #[test]
    fn the_default_can_be_chosen_while_the_choice_is_absent() {
        let mut out = Output::new(Some(Choice { id: "{b}".into(), name: "Headphones (USB)".into() }));
        out.listed(two()[..1].to_vec());
        assert!(out.choose(0), "lets the missing choice go");
        assert_eq!((out.choice(), out.is_absent()), (None, false));
        assert!(!out.choose(0));
    }

    /// What a test's outputs thread was given and did: Windows' word (to call as Windows would),
    /// how many times it registered and listed, and whether it let go of the word.
    #[derive(Default)]
    struct Seen {
        word: std::sync::Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
        registered: std::sync::atomic::AtomicUsize,
        lists: std::sync::atomic::AtomicUsize,
        let_go: std::sync::atomic::AtomicBool,
        logged: std::sync::Mutex<Vec<String>>,
    }

    /// What keeps a test's word coming: dropping it is letting go.
    struct Registered(std::sync::Arc<Seen>);

    impl Drop for Registered {
        fn drop(&mut self) {
            self.0.let_go.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    type Posted = mpsc::Receiver<(Result<Vec<OutputDevice>, String>, bool)>;

    /// A watch over stand-ins: each list says it began (to `began`), then waits for a word on
    /// `gate` before it answers, so a test can hold one while Windows speaks; each is posted to what
    /// is returned.
    fn watch(seen: &std::sync::Arc<Seen>, gate: mpsc::Receiver<()>, began: mpsc::Sender<()>, refuse: bool) -> (Watch, Posted) {
        use std::sync::atomic::Ordering;
        let (posted, posts) = mpsc::channel();
        let (reg, lister, logger) = (seen.clone(), seen.clone(), seen.clone());
        let watch = Watch::start_with(
            move |word| {
                reg.registered.fetch_add(1, Ordering::SeqCst);
                if refuse {
                    return Err("Windows does not say when the audio outputs change.".to_owned());
                }
                *reg.word.lock().unwrap() = Some(word);
                Ok(Registered(reg))
            },
            move || {
                let _ = began.send(());
                let _ = gate.recv_timeout(Duration::from_secs(5));
                lister.lists.fetch_add(1, Ordering::SeqCst);
                Ok(vec![device("{a}", "Speakers (Realtek)")])
            },
            move |list, windows| {
                let _ = posted.send((list, windows));
            },
            move |line| logger.logged.lock().unwrap().push(line.to_owned()),
        );
        (watch, posts)
    }

    fn next(posts: &Posted) -> bool {
        let (list, windows) = posts.recv_timeout(Duration::from_secs(5)).expect("a list");
        assert_eq!(list, Ok(vec![device("{a}", "Speakers (Realtek)")]));
        windows
    }

    /// The thread registers for Windows' word once, first thing, and lists on its own: for the app's
    /// ask, and for Windows' word. Windows says one change many times, on threads of its own, even as
    /// a list is being made: all of it is one list more, never one each, and none is missed. Dropping
    /// the watch lets go of the word before the drop returns.
    #[test]
    fn the_outputs_are_listed_once_for_an_ask_and_once_for_a_burst_of_windows_word() {
        use std::sync::atomic::Ordering;
        let seen = std::sync::Arc::new(Seen::default());
        let (open, gate) = mpsc::channel();
        let (began, listing) = mpsc::channel();
        let (watch, posts) = watch(&seen, gate, began, false);
        // The app asks, and the list is held open while Windows speaks: a device plugged in is added,
        // changes state, and becomes the default for each role, on 8 threads at once.
        watch.list();
        listing.recv_timeout(Duration::from_secs(5)).expect("the list began");
        assert!(seen.word.lock().unwrap().is_some(), "registered first thing");
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let seen = seen.clone();
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        (seen.word.lock().unwrap().as_ref().unwrap())();
                    }
                })
            })
            .collect();
        threads.into_iter().for_each(|t| t.join().unwrap());
        open.send(()).unwrap();
        assert!(!next(&posts), "the app's list");
        open.send(()).unwrap();
        assert!(next(&posts), "one list for all of Windows' word");
        assert!(posts.recv_timeout(Duration::from_millis(100)).is_err(), "and no more");
        assert_eq!(seen.lists.load(Ordering::SeqCst), 2);
        // Windows speaks again later: one more list.
        open.send(()).unwrap();
        (seen.word.lock().unwrap().as_ref().unwrap())();
        assert!(next(&posts));
        assert_eq!((seen.registered.load(Ordering::SeqCst), seen.lists.load(Ordering::SeqCst)), (1, 3));
        assert!(!seen.let_go.load(Ordering::SeqCst));
        drop(watch);
        assert!(seen.let_go.load(Ordering::SeqCst), "let go before the drop returned");
        // A word that comes as Windows lets go reaches nobody, and breaks nothing.
        (seen.word.lock().unwrap().as_ref().unwrap())();
        assert!(seen.logged.lock().unwrap().is_empty());
    }

    /// Windows will not take the callback: the log says so, and what the player looks at instead,
    /// and the app's asks are still listed.
    #[test]
    fn without_windows_word_the_log_says_so_and_asks_are_still_listed() {
        let seen = std::sync::Arc::new(Seen::default());
        let (open, gate) = mpsc::channel();
        let (began, _listing) = mpsc::channel();
        let (watch, posts) = watch(&seen, gate, began, true);
        open.send(()).unwrap();
        watch.list();
        assert!(!next(&posts));
        assert_eq!(*seen.logged.lock().unwrap(), [format!("Windows does not say when the audio outputs change. {WITHOUT_WORD}")]);
        drop(watch);
        assert!(!seen.let_go.load(std::sync::atomic::Ordering::SeqCst), "nothing to let go of");
    }

    /// Windows says one change three or four times over, and a list follows each word: they are the
    /// same, and headless.log gets one line for them. A list that differs from the last line logged is
    /// logged (back to the first one too), and one the app asked for never is.
    #[test]
    fn a_burst_of_identical_listings_logs_one_line() {
        let speakers = vec![device("{a}", "Speakers (Realtek)")];
        let mut log = ListingLog::default();
        let lines: Vec<String> = (0..4).filter_map(|_| log.line(&Ok(speakers.clone()), true)).collect();
        assert_eq!(lines, ["Windows says the audio outputs changed: Speakers (Realtek)"]);
        assert_eq!(log.line(&Ok(two()), false), None, "asked for by the app");
        assert_eq!(log.line(&Ok(two()), true).as_deref(), Some("Windows says the audio outputs changed: Speakers (Realtek), Headphones (USB)"));
        assert_eq!(log.line(&Ok(two()), true), None);
        assert_eq!(log.line(&Ok(speakers), true).as_deref(), Some("Windows says the audio outputs changed: Speakers (Realtek)"), "it differs from the last line");
    }

    /// The same through the outputs' thread, as [`Watch::start`] logs: four words of Windows, each
    /// bringing a list of its own, one line.
    #[test]
    fn the_outputs_thread_logs_one_line_for_a_burst_of_windows_word() {
        type Word = Box<dyn Fn() + Send + Sync>;
        let word: std::sync::Arc<std::sync::Mutex<Option<Word>>> = Default::default();
        let logged: std::sync::Arc<std::sync::Mutex<Vec<String>>> = Default::default();
        let (posted, posts) = mpsc::channel();
        let (registered, lines) = (word.clone(), logged.clone());
        let mut log = ListingLog::default();
        let watch = Watch::start_with(
            move |said| {
                *registered.lock().unwrap() = Some(said);
                Ok(())
            },
            || Ok(vec![device("{a}", "Speakers (Realtek)")]),
            move |list, windows| {
                if let Some(line) = log.line(&list, windows) {
                    lines.lock().unwrap().push(line);
                }
                let _ = posted.send(());
            },
            |_| {},
        );
        watch.list();
        posts.recv_timeout(Duration::from_secs(5)).expect("the app's list");
        for _ in 0..4 {
            (word.lock().unwrap().as_ref().expect("registered"))();
            posts.recv_timeout(Duration::from_secs(5)).expect("a list for the word");
        }
        assert_eq!(*logged.lock().unwrap(), ["Windows says the audio outputs changed: Speakers (Realtek)"]);
    }

    /// What headless.log gets for a list Windows' word brought: the names, the default marked, and
    /// never an id.
    #[test]
    fn the_log_names_the_outputs_windows_word_brought() {
        let listed = vec![OutputDevice { id: "{a}".into(), name: "Speakers (Realtek)".into(), default: true }, device("{b}", "Headphones (USB)")];
        assert_eq!(listing_line(&Ok(listed)), "Windows says the audio outputs changed: Speakers (Realtek) (default), Headphones (USB)");
        assert_eq!(listing_line(&Ok(Vec::new())), "Windows says the audio outputs changed: none is active");
        assert_eq!(listing_line(&Err("no".into())), "Windows says the audio outputs changed, and they could not be listed: no");
    }

    /// Windows does not tell an id's capitals apart: a choice saved in other capitals is the output
    /// listed, and is handed on as Windows spells it.
    #[test]
    fn a_choice_in_other_capitals_is_the_output_listed() {
        let mut out = Output::new(Some(Choice { id: "{0.0.0.00000000}.{ABCDEF}".into(), name: "Headphones (USB)".into() }));
        assert_eq!(out.listed(vec![device("{0.0.0.00000000}.{abcdef}", "Headphones (USB)")]), Listed::Same);
        assert_eq!(out.device(), Some("{0.0.0.00000000}.{abcdef}"));
        assert!(out.is_chosen(1) && !out.is_absent());
    }

    #[test]
    fn a_renamed_output_keeps_its_choice() {
        let mut out = Output::new(Some(Choice { id: "{a}".into(), name: "Old name".into() }));
        assert_eq!(out.listed(two()), Listed::Same);
        assert_eq!(out.name(), "Speakers (Realtek)");
    }
}
