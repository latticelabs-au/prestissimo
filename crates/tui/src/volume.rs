//! The player's one volume, with its mute: like one knob, whatever plays. The harness owns it
//! and applies it to every output: the engine (Apple Music) and the player service (the plugins'
//! books). A plugin's own volume sets nothing.
//!
//! A volume change unmutes, as on the web. Muting keeps the volume, which comes back with the
//! sound.

/// What `+` and `-` change the volume by, in percent.
pub const STEP: i16 = 5;

/// Volume and mute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Volume {
    percent: u8,
    muted: bool,
}

impl Volume {
    /// At `percent` (past 100 is 100), not muted.
    pub fn new(percent: u8) -> Volume {
        Volume { percent: percent.min(100), muted: false }
    }

    /// The volume, 0 to 100, as the knob stands (also while muted).
    pub fn percent(self) -> u8 {
        self.percent
    }

    pub fn muted(self) -> bool {
        self.muted
    }

    /// What is heard: 0 while muted, else the volume. This is what every output plays at.
    pub fn effective(self) -> u8 {
        if self.muted {
            0
        } else {
            self.percent
        }
    }

    /// Moves the volume by `delta` percent, clamped, and unmutes. True when what is heard changed.
    pub fn step(&mut self, delta: i16) -> bool {
        let to = (self.percent as i16 + delta).clamp(0, 100) as u8;
        self.set(to)
    }

    /// Sets the volume (past 100 is 100) and unmutes. True when what is heard changed.
    pub fn set(&mut self, percent: u8) -> bool {
        let before = *self;
        self.percent = percent.min(100);
        self.muted = false;
        before.effective() != self.effective()
    }

    /// Mutes, or unmutes when muted.
    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
    }

    /// Unmutes. True when it was muted.
    pub fn unmute(&mut self) -> bool {
        std::mem::replace(&mut self.muted, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mute_keeps_the_volume_and_a_change_unmutes() {
        let mut v = Volume::new(50);
        assert_eq!((v.percent(), v.effective(), v.muted()), (50, 50, false));
        v.toggle_mute();
        assert_eq!((v.percent(), v.effective(), v.muted()), (50, 0, true));
        assert!(v.step(5), "unmuting is heard");
        assert_eq!((v.percent(), v.effective(), v.muted()), (55, 55, false));
        v.toggle_mute();
        assert!(v.set(50) && !v.muted(), "the same volume while muted is heard too");
        v.toggle_mute();
        assert!(v.unmute() && !v.unmute());
    }

    #[test]
    fn the_volume_is_clamped_and_no_change_is_not_heard() {
        let mut v = Volume::new(250);
        assert_eq!(v.percent(), 100);
        assert!(!v.step(5), "already the loudest");
        assert!(v.step(-1000) && v.percent() == 0);
        assert!(!v.step(-5), "already silent");
    }
}
