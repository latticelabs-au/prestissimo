//! The audio output: which device Prestissimo plays on, chosen once for every source (Apple Music
//! through the engine, every plugin's books through the player service) and remembered.
//!
//! The choice is the endpoint's id and the name it had, so that when the device goes away the
//! player can say which one: it plays on the system default output meanwhile and says so. The
//! choice is kept, and applied again when a later listing shows the device back. Which
//! outputs there are is asked of Windows on the settings worker ([`crate::settings::Request::Outputs`]),
//! never on the UI thread; this module is only the logic over what the worker found.

pub use prestissimo_pluginhost::OutputDevice;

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
            (Some(device), Some(c)) => device.id == c.id,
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
        match self.known.iter().find(|d| d.id == chosen.id) {
            Some(device) => {
                chosen.name.clone_from(&device.name);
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

    #[test]
    fn a_renamed_output_keeps_its_choice() {
        let mut out = Output::new(Some(Choice { id: "{a}".into(), name: "Old name".into() }));
        assert_eq!(out.listed(two()), Listed::Same);
        assert_eq!(out.name(), "Speakers (Realtek)");
    }
}
