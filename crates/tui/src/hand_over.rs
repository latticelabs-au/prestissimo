//! A player taking over from a headless player of another build (see
//! [`crate::control::start_player`]), both sides. One player per user runs plugins: the one that
//! serves the control pipe.
//!
//! The headless player answers [`ControlRequest::HandOver`] with what Apple Music plays: its
//! queue in the order it plays, the song it is on and the place in it, whether it plays, and the
//! volume. When a plugin plays instead, the answer names it. The player then goes quiet at once
//! (its engine shuts down), every plugin hears Quit (they share their limit to finish, as when
//! the player quits) and its loop ends. Before the player exits, its answer reaches the asker
//! whole ([`App::hand_over_sent`]); a request that comes meanwhile is refused, saying why.
//!
//! A player that keeps Apple Music's queue in a file ([`crate::queue_file`]) says so in its answer
//! (`queue_kept`) and writes the queue's last state to it as its loop ends, whole: the station, the
//! shuffle order, repeat and the Autoplay songs, which the answer's queue does not carry. The asking
//! player starts once this process has exited, so the file is complete by then, and leaves it as it
//! is until its own queue changes ([`App::take_handed_over`]).
//!
//! The player hands over only to a player of another build. The asker says its build with the
//! request. An asker with none (a window from before this change) is refused with
//! [`HAS_A_WINDOW`], the words such a window already knows as a refusal; one of this player's own
//! build is refused with [`SAME_BUILD`].
//!
//! A hand-over through the pipe comes with a claim ([`App::hand_over_asked`]): the player hands
//! over only while the pipe server still waits for its answer, so an asker that was told the
//! player is busy never finds it gone quiet afterwards.
//!
//! The asking player plays on from there ([`App::take_handed_over`]). The plugin named, which
//! noted its place at Quit, hears `PlayOn` there right after `Started`, and plays on itself.
//! Nothing else a plugin played crosses over.
//!
//! The asking player takes over like a prepared song: before it asks, it warms its engine and
//! prepares the song that plays here, at the place it plays at, while this player plays on
//! ([`crate::control::start_player_prepared`]). Its engine then has the song built there, and
//! downloaded a little past it, when the answer gives the exact place a moment later. It knows this
//! player will hand over from the build that a `NowPlaying` answer carries
//! ([`crate::control::peek`]): a player that would refuse is not prepared for. The song after the
//! one that plays is prepared too, from its start. As the answer arrives, the asking player sends its
//! engine the Play ([`crate::control::HandedOver::started`]): this player's engine went quiet as it
//! answered, so the song starts without waiting for this player to exit or for the asking player to
//! start up.
//!
//! This module is a child of crate::app (declared there), so its `impl App` block reaches the
//! app's private state the way app.rs itself does.
//!
//! [`ControlRequest::HandOver`]: prestissimo_protocol::control::ControlRequest::HandOver

use super::{song_info, App, Hold, PlayState};
use crate::catalog::Catalog;
use crate::control::{hands_over_to, HandOverClaim, HandedOver, HANDING_OVER, HAS_A_WINDOW, NOT_HANDED_OVER, SAME_BUILD};
use crate::engine::EngineLink;
use crate::inbox::Update;
use prestissimo_apple::Song;
use prestissimo_protocol::control::{ControlRequest, ControlResponse, SongInfo};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The most songs handed over: the queue of a whole 50,000-song library goes whole. Of a longer
/// one, the 50,000 songs from [`HAND_OVER_BEFORE`] before the current one go.
pub const HAND_OVER_MAX: usize = 50_000;

/// How many songs before the current one go with a queue longer than [`HAND_OVER_MAX`].
const HAND_OVER_BEFORE: usize = 1_000;

/// How long a player that handed over waits for its answer to reach the asker: the time its
/// plugins have to quit, which runs meanwhile.
const HAND_OVER_SEND: Duration = crate::plugins_dll::QUIT_LIMIT;

impl<C: Catalog, E: EngineLink> App<C, E> {
    /// This is the player, which runs with no terminal of its own: it has no window until one
    /// attaches ([`App::window_attached`]).
    pub fn set_headless(&mut self) {
        self.window = false;
    }

    /// What a player of another build handed over is still to be taken in
    /// ([`App::take_handed_over`], after the first frame). Until it is, nothing warms the engine:
    /// a window that attaches first would warm it with the library's first song, and the warm-up
    /// the song handed over needs would then wait out [`crate::app::WARM_RETRY`]. The warm-up
    /// starts once it has been taken in (see [`App::enable_auto_warm`]). Nor does the engine hear a
    /// new set of songs to prefetch: the song it built for the hand-over is the one it keeps until
    /// the Play, and a set that leaves it out would make it drop that song.
    pub fn hold_warm_up_for_hand_over(&mut self) {
        self.hand_over_waiting = true;
    }

    /// The engine was sent the song handed over to play already ([`HandedOver::started`]), the
    /// moment the answer came and before this app was built. What the engine says of it (it
    /// plays, its place) would be taken for a stale report of a song nobody asked for until
    /// [`App::take_handed_over`] has put the song in the queue, so [`App::poll_engine`] leaves what
    /// it says in the link until then.
    ///
    /// [`HandedOver::started`]: crate::control::HandedOver::started
    pub fn hold_engine_events_for_started_play(&mut self) {
        self.engine_events_held = true;
    }

    /// Whether this player handed over to another player.
    pub fn handed_over(&self) -> bool {
        self.handing_over.is_some()
    }

    /// A player's hand-over through the control pipe ([`Update::HandOver`]), asked by the player
    /// of build `asker` (None when it sent none). Carried out only if this loop takes `claim` on,
    /// that is while the pipe server still waits for the answer. One the server gave up on (this
    /// loop came to it after [`crate::control::REPLY_TIMEOUT`]) is dropped: the asker was told
    /// this player is busy and runs without the pipe, so this player plays on and keeps it.
    pub(super) fn hand_over_asked(&mut self, claim: &HandOverClaim, asker: Option<String>) -> ControlResponse {
        if !claim.take() {
            return ControlResponse::Error { message: NOT_HANDED_OVER.into() };
        }
        self.handle_control(ControlRequest::HandOver { build: asker })
    }

    /// A player asks to take over ([`App::handle_control`] calls this), saying its build as
    /// `asker`. The player answers an asker of another build with what Apple Music plays, then
    /// goes quiet, lets its plugins quit, and quits. An asker with no build is refused with
    /// [`HAS_A_WINDOW`] and one of this player's own build with [`SAME_BUILD`]: this player plays
    /// on and keeps the pipe.
    pub(super) fn hand_over(&mut self, asker: Option<&str>) -> ControlResponse {
        if asker.is_none() {
            return ControlResponse::Error { message: HAS_A_WINDOW.into() };
        }
        // The one rule, which a look at this player follows too ([`crate::control::peek`]).
        if !hands_over_to(self.build.as_deref(), asker) {
            return ControlResponse::Error { message: SAME_BUILD.into() };
        }
        let entries = self.queue.entries();
        let pos = self.queue.pos();
        let start = match pos {
            Some(p) if entries.len() > HAND_OVER_MAX => p.saturating_sub(HAND_OVER_BEFORE).min(entries.len() - HAND_OVER_MAX),
            _ => 0,
        };
        let songs: Vec<SongInfo> = entries[start..].iter().take(HAND_OVER_MAX).map(|e| song_info(&e.song)).collect();
        let current = pos.map(|p| p - start);
        let p = &self.player;
        // A song still loading counts as playing: it was about to.
        let playing = matches!(p.state, PlayState::Playing | PlayState::Loading);
        // Playing, the place is the engine's last report moved on by the time since.
        let position = match (p.state, p.at) {
            (PlayState::Playing, Some(at)) => {
                let moved = p.position + at.elapsed().as_secs_f64();
                if p.duration > 0.0 {
                    moved.min(p.duration)
                } else {
                    moved
                }
            }
            _ => p.shown,
        };
        // A plugin playing rather than Apple Music: named, so the window tells it to play on.
        let plugin = self.plugin_playing();
        // The loop writes the queue's last state to its file as this pass ends, whole, before the
        // player goes ([`crate::player`]): the asker is told so, and leaves that file as it is.
        let queue_kept = self.keeps_queue_file;
        let answer = ControlResponse::HandedOver { songs, current, position, playing, volume: self.volume.percent(), plugin, queue_kept };
        // Quiet at once: the engine shuts down, and every plugin hears Quit now.
        self.quit();
        for plugin in &mut self.plugins {
            plugin.quitting();
        }
        self.handing_over = Some(Instant::now() + HAND_OVER_SEND);
        answer
    }

    /// Until when a headless player that handed over waits for its answer to reach the asker.
    /// None when it did not hand over, or the answer is there.
    pub fn hand_over_due(&self) -> Option<Instant> {
        self.handing_over.filter(|_| !self.hand_over_sent)
    }

    /// After its loop, in a headless player that handed over: takes what the inbox holds, and
    /// says whether the answer has reached the asker. A request that came meanwhile is refused,
    /// saying why; anything else is let go, as the player is going.
    pub fn hand_over_sent(&mut self) -> bool {
        while let Some(update) = self.inbox.as_ref().and_then(|i| i.try_recv()) {
            match update {
                Update::HandOverSent => self.hand_over_sent = true,
                Update::Control { reply, .. } | Update::HandOver { reply, .. } => {
                    let _ = reply.send(ControlResponse::Error { message: HANDING_OVER.into() });
                }
                _ => {}
            }
        }
        self.hand_over_sent
    }

    /// What a headless player handed over as this player took remote control from it (see
    /// [`crate::control::start_player`]): its queue becomes this one, in the order it played, on the
    /// song it was on, at its volume. That song plays on from its place when it was playing;
    /// otherwise it waits there, paused, and Space plays it from there. A plugin that was playing
    /// there instead hears `PlayOn` here, so it is called once this player's plugins are loaded.
    ///
    /// A song already sent to the engine ([`HandedOver::started`]) is taken in as playing, with no
    /// second Play: the engine has it, at the place and the volume it was handed over at.
    pub fn take_handed_over(&mut self, handed: HandedOver) {
        self.hand_over_waiting = false;
        self.engine_events_held = false;
        let HandedOver { songs, current, position, playing, volume, plugin, queue_kept, started } = handed;
        if let Some(id) = plugin {
            self.play_on(&id);
        }
        if volume <= 100 && volume != self.volume.percent() {
            self.change_volume(volume as i16 - self.volume.percent() as i16);
        }
        let playable = |s: &SongInfo| s.catalog_id.as_deref().is_some_and(|id| !id.trim().is_empty());
        // The current song's place among the playable songs, which are all the queue keeps.
        let current = current.filter(|&c| songs.get(c).is_some_and(playable)).map(|c| songs[..c].iter().filter(|s| playable(s)).count());
        let queue: Vec<Arc<Song>> = songs.into_iter().filter_map(Self::control_song).collect();
        if queue.is_empty() {
            // Nothing for Apple Music to play on: what a window shows is prefetched, as it was not
            // while this waited.
            self.update_prefetch();
            return;
        }
        self.pending_fill = None;
        self.restart_autoplay();
        // In the order it played, whatever shuffle was here.
        self.queue.set_shuffle(false, &mut self.rng);
        self.queue.replace(queue, &mut self.rng);
        let position = if position.is_finite() { position.max(0.0) } else { 0.0 };
        if let Some(i) = current {
            self.queue.jump(i);
            if playing {
                self.start_current_as((position > 0.0).then_some(position), true, !started);
                self.update_prefetch();
            } else {
                // Paused there, with no track in the engine: Space plays it from its place.
                let duration = self.queue.current().map_or(0.0, |s| s.duration_ms as f64 / 1000.0);
                let p = &mut self.player;
                p.state = PlayState::Paused;
                p.position = position;
                p.shown = position;
                p.duration = duration;
                p.at = None;
                p.hold = Hold::Released;
            }
        }
        self.queue_cursor.fit(self.queue.len(), self.rows);
        // A player that keeps its queue wrote it to the file as it handed over, with what a hand-over
        // does not carry (the station, the shuffle order, repeat and the Autoplay songs): the file is
        // left as it is until this queue changes, and not written over a second from now with the
        // reduced queue handed over. From a player that keeps none (an older build) there is no such
        // file, and the queue handed over is kept as a queue changed is, a second from now.
        if queue_kept {
            self.queue_kept = self.queue_stamp();
        }
        // Held while this waited ([`App::hold_warm_up_for_hand_over`]): the songs that come next, and
        // the one under a window's cursor, go to the engine now. After the Play, so the engine has
        // played the song it built by then.
        self.update_prefetch();
        self.dirty = true;
    }
}
