//! The claude.ai relay in the player (docs/remote-mcp.md). While claude.ai is connected (a valid
//! `relay.json` with no `.exposed` note beside it), the player that serves the control pipe keeps
//! the link to the user's own Worker on threads of its own ([`prestissimo_mcp::relay::host`]) and
//! answers claude.ai with the handler `prestissimo-mcp` serves over stdio, so the answers are the
//! same (`crates/mcp/tests/parity.rs`).
//!
//! - It starts after the player's first frame, as the plugins load, so nothing of it is on the
//!   first frame's path, and when `prestissimo connect claude-web` asks
//!   ([`prestissimo_protocol::control::ControlRequest::StartRelay`]). With claude.ai not
//!   connected its thread reads relay.json and ends; nothing runs.
//! - The tools reach the player through its own loop, not through the pipe ([`LoopPlayer`]): each
//!   request goes to the inbox as a pipe request does ([`crate::control::ask_loop`]), and a tool's
//!   blocking thread waits for the answer, at most as long as the pipe's server does. The loop
//!   never waits on the relay or the network, and the relay never starts another player. Searches
//!   read `library.db` and ask Apple, off the loop, as `prestissimo-mcp` does; a search that needs
//!   a sign-in opens the player's own sign-in window.
//! - It stops as the loop ends (the player quits or hands over): the link is closed and the
//!   player that took over starts its own after its first frame.
//!
//! The demo runs none: its songs are not Apple Music's.

use crate::control;
use crate::inbox::{Notifier, Update};
use crate::signin::{self, Trigger};
use prestissimo_mcp::player::Player;
use prestissimo_mcp::relay::host::Host;
use prestissimo_mcp::server::AmServer;
use prestissimo_mcp::sources::{AppleCatalogue, LocalLibrary};
use prestissimo_protocol::control::{ControlRequest, ControlResponse};

/// What a relay tool is told for a request that is not a tool's to make.
pub const NOT_A_TOOLS_REQUEST: &str = "this request is not one a tool makes";

/// The player as the relay's tools see it: each request goes through the player's own loop, as a
/// request over the control pipe does, and comes back with the same answer.
pub struct LoopPlayer {
    notifier: Notifier,
}

impl LoopPlayer {
    pub fn new(notifier: Notifier) -> LoopPlayer {
        LoopPlayer { notifier }
    }
}

impl Player for LoopPlayer {
    fn request(&self, request: ControlRequest) -> anyhow::Result<ControlResponse> {
        // The tools ask about playing and the queue. What a window or another player asks is never
        // theirs to ask, and the loop is not troubled with it.
        if matches!(request, ControlRequest::HandOver { .. } | ControlRequest::Attach { .. } | ControlRequest::StartRelay) {
            return Ok(ControlResponse::Error { message: NOT_A_TOOLS_REQUEST.into() });
        }
        Ok(control::ask_loop(request, &self.notifier))
    }
}

/// The handler the relay answers claude.ai with: the stdio server's, over this player, the user's
/// library and Apple Music's catalogue.
pub fn server(notifier: &Notifier) -> AmServer {
    let sign_in = notifier.clone();
    AmServer::with(
        LoopPlayer::new(notifier.clone()),
        LocalLibrary::new(prestissimo_library::default_path()),
        AppleCatalogue::new(move || {
            // The player's own sign-in window, quiet for a while after the person closed one; the
            // app hears how it ended, as for its own requests.
            let n = sign_in.clone();
            signin::request(Trigger::Background, move |finished| n.send(Update::SignInFinished(finished)));
        }),
    )
}

/// The relay of this Windows account, for the player whose inbox `notifier` feeds. Nothing runs
/// until [`Host::start`].
pub fn host(notifier: Notifier) -> Host {
    Host::for_this_account(move || server(&notifier))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::{inbox, Update};
    use std::time::{Duration, Instant};

    #[test]
    fn the_relays_player_asks_the_loop_and_gets_its_answer() {
        let (n, inbox) = inbox();
        let player = LoopPlayer::new(n);
        let lp = std::thread::spawn(move || {
            // A loop that answers the one request it is sent.
            loop {
                if let Some(Update::Control { request, reply }) = inbox.try_recv() {
                    assert_eq!(request, ControlRequest::Next);
                    let _ = reply.send(ControlResponse::Error { message: "end of the queue".into() });
                    return inbox;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        assert_eq!(player.request(ControlRequest::Next).unwrap(), ControlResponse::Error { message: "end of the queue".into() });
        let inbox = lp.join().unwrap();

        // A loop that has gone (the player quits) answers at once that it is shutting down.
        drop(inbox);
        let t = Instant::now();
        assert_eq!(player.request(ControlRequest::Pause).unwrap(), ControlResponse::Error { message: control::SHUTTING_DOWN.into() });
        assert!(t.elapsed() < Duration::from_millis(500), "{:?}", t.elapsed());
    }

    #[test]
    fn what_a_window_or_another_player_asks_never_reaches_the_loop_from_the_relay() {
        let (n, inbox) = inbox();
        let player = LoopPlayer::new(n);
        for request in [
            ControlRequest::HandOver { build: Some("b".into()) },
            ControlRequest::Attach { build: "b".into(), width: 80, height: 24, open: None, session: None },
            ControlRequest::StartRelay,
        ] {
            assert_eq!(player.request(request).unwrap(), ControlResponse::Error { message: NOT_A_TOOLS_REQUEST.into() });
        }
        assert!(inbox.try_recv().is_none(), "the loop heard nothing");
    }
}
