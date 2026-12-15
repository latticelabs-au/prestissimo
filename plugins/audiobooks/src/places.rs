//! The place rules, moved verbatim from the Audiobooks compiled into Prestissimo (its
//! worker.rs, through five review rounds): what the server can hold of ours, and when its place
//! was set elsewhere since. A playing session always reports; a paused one writes only when the
//! server's place is ours; a newer place set elsewhere wins.

/// What the server can hold of ours, and the server's clock for it. The server holds either the
/// last place it acknowledged from us (or the place the session opened at, or one adopted from
/// elsewhere), or a place we sent after it whose answer never came back. Nothing older: the server
/// holding anything else means another app moved the book on.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Ours {
    places: Vec<f64>,
    /// A report of ours reached the server (the baseline read at open no longer applies).
    acked: bool,
    /// The server's time (`lastUpdate`) for the place it holds of ours.
    server_ms: i64,
}

impl Ours {
    pub(crate) fn opened(at: f64) -> Ours {
        Ours { places: vec![at], acked: false, server_ms: 0 }
    }

    /// The server's own place and clock as the session opened (a finished book's session opens
    /// at 0 while its place stays at the end), until a report of ours lands.
    pub(crate) fn baseline(&mut self, place: f64, server_ms: i64) {
        if !self.acked {
            self.server_ms = server_ms;
            note_ours(&mut self.places, place);
        }
    }

    /// A report about to be sent: even if its answer is lost, the server may hold it.
    pub(crate) fn sent(&mut self, place: f64) {
        note_ours(&mut self.places, place);
    }

    /// The server acknowledged this report: it holds exactly this now.
    pub(crate) fn acknowledged(&mut self, place: f64) {
        self.places = vec![place];
        self.acked = true;
    }

    /// We took a place another app set: the server holding it means nothing new.
    pub(crate) fn adopted(&mut self, place: f64) {
        self.places = vec![place];
    }

    /// The server's time for the place just acknowledged.
    pub(crate) fn server_time(&mut self, server_ms: i64) {
        self.server_ms = server_ms;
    }

    /// Whether the server's place was set by another app since: none of ours, newer than our
    /// last on the server's clock, and different from where we are.
    pub(crate) fn elsewhere(&self, server_place: f64, server_update_ms: i64, here: f64) -> bool {
        elsewhere(server_place, server_update_ms, &self.places, self.server_ms, here)
    }
}

/// The decision behind [`moved_elsewhere`]: the server's place is none of ours, it was set after
/// our last report (server clock), and it differs from where we are.
pub(crate) fn elsewhere(server_place: f64, server_update_ms: i64, ours: &[f64], our_report_server_ms: i64, here: f64) -> bool {
    let our_own = ours.iter().any(|r| (r - server_place).abs() <= 2.0);
    !our_own && newer_place_elsewhere(server_update_ms, our_report_server_ms, server_place, here)
}

/// Remembers a place as ours (bounded: the newest few hundred are plenty for one session).
fn note_ours(ours: &mut Vec<f64>, place: f64) {
    if ours.last().is_some_and(|last| (last - place).abs() <= 0.5) {
        return;
    }
    if ours.len() >= 512 {
        ours.remove(0);
    }
    ours.push(place);
}

/// Whether the server holds a place set elsewhere after our last report (both times on the
/// server's clock), worth jumping to.
pub(crate) fn newer_place_elsewhere(server_update_ms: i64, our_report_server_ms: i64, server_time: f64, ours: f64) -> bool {
    server_update_ms > our_report_server_ms && (server_time - ours).abs() > 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_place_we_wrote_found_or_adopted_is_never_elsewhere() {
        // We opened at the server's 1000 and sent 1015 (its answer lost), 1030 and 1040.
        let ours = [1000.0, 1015.0, 1030.0, 1040.0];
        assert!(!elsewhere(1015.0, 9_000, &ours, 5_000, 1040.0), "the server holds a place we sent");
        assert!(!elsewhere(1000.0, 9_000, &ours, 5_000, 1040.0), "still the place we opened at");
        assert!(elsewhere(2400.0, 9_000, &ours, 5_000, 1040.0), "the phone moved on");
        assert!(!elsewhere(2400.0, 4_000, &ours, 5_000, 1040.0), "older than our last report");
        // A finished book restarted here: the server keeps the finished place, which is ours.
        assert!(!elsewhere(36_000.0, 9_000, &[36_000.0, 0.0], 9_000, 40.0));
        let mut noted = Vec::new();
        for place in [1.0, 1.2, 5.0] {
            note_ours(&mut noted, place);
        }
        assert_eq!(noted, [1.0, 5.0], "near repeats are kept once");
    }

    #[test]
    fn what_counts_as_ours_follows_what_the_server_can_hold() {
        // A finished book restarted here: the session opens at 0, the server keeps the end.
        let mut ours = Ours::opened(0.0);
        ours.baseline(36_000.0, 7_000);
        assert!(!ours.elsewhere(36_000.0, 7_000, 40.0), "the finished place we opened on is ours");
        // Sent at 15 s and 30 s; the second answer was lost.
        ours.sent(15.0);
        ours.acknowledged(15.0);
        ours.server_time(8_000);
        ours.baseline(36_000.0, 7_000);
        assert!(ours.elsewhere(36_000.0, 9_000, 40.0), "once a report landed, the old baseline is history");
        ours.sent(30.0);
        assert!(!ours.elsewhere(30.0, 9_000, 40.0), "a place we sent whose answer was lost");
        // Acknowledged at 1300: an old place of ours set again later is someone else's.
        ours.acknowledged(1300.0);
        ours.server_time(10_000);
        assert!(ours.elsewhere(15.0, 11_000, 1300.0), "a phone rewind onto ground we played");
        assert!(ours.elsewhere(30.0, 11_000, 1300.0));
        assert!(!ours.elsewhere(1300.0, 11_000, 1305.0), "the place we last reported");
        // Adopting the phone's place makes it ours.
        ours.adopted(2400.0);
        assert!(!ours.elsewhere(2400.0, 11_000, 2400.0));
        assert!(ours.elsewhere(5000.0, 12_000, 2400.0), "and only it");
    }

    #[test]
    fn only_a_newer_and_different_place_elsewhere_wins() {
        assert!(newer_place_elsewhere(10_000, 5_000, 900.0, 300.0));
        assert!(!newer_place_elsewhere(5_000, 5_000, 900.0, 300.0), "our own report");
        assert!(!newer_place_elsewhere(10_000, 5_000, 301.0, 300.0), "the same place");
        assert!(!newer_place_elsewhere(1_000, 5_000, 900.0, 300.0), "older than ours");
    }
}
