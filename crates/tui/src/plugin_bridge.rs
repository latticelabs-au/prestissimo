//! The player's side of the plugin host ([`prestissimo_pluginhost::Bridge`]): what a DLL plugin
//! asks of the player arrives on the plugin's own thread and is posted to the player's inbox, so
//! it returns at once and the UI picks it up on its own thread. The UI thread never calls into a
//! plugin's code or waits on it.

use crate::inbox::{Notifier, Update};
use prestissimo_plugin::{ControlAnswer, ControlOp, Form, Screen};
use prestissimo_pluginhost::Bridge;
use std::sync::mpsc::Sender;

/// Posts each call from a plugin to the player's inbox. A plugin's screens, notices, questions,
/// settings pages and word that what it plays changed wait one of each at a time: a newer one
/// replaces the one still waiting (see [`Notifier::send`]).
pub struct TuiBridge {
    notifier: Notifier,
}

impl TuiBridge {
    pub fn new(notifier: Notifier) -> TuiBridge {
        TuiBridge { notifier }
    }
}

impl Bridge for TuiBridge {
    fn screen(&self, plugin: usize, screen: Screen) {
        self.notifier.send(Update::PluginScreen { plugin, screen });
    }

    fn notice(&self, plugin: usize, text: String) {
        self.notifier.send(Update::PluginNotice { plugin, text });
    }

    fn ask(&self, plugin: usize, id: String, question: String) {
        self.notifier.send(Update::PluginAsk { plugin, id, question });
    }

    /// The plugin's page under Settings › Plugins: the latest one waits.
    fn settings_form(&self, plugin: usize, form: Form) {
        self.notifier.send(Update::PluginSettingsForm { plugin, form });
    }

    fn act(&self, plugin: usize, op: ControlOp, reply: Sender<ControlAnswer>) {
        self.notifier.send(Update::PluginAct { plugin, op, reply });
    }

    fn stopped(&self, plugin: usize, why: String) {
        self.notifier.send(Update::PluginStopped { plugin, why });
    }

    fn audio_changed(&self, plugin: usize) {
        self.notifier.send(Update::PluginAudio { plugin });
    }
}
