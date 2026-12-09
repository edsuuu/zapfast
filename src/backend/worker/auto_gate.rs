//! When automatic phone-history requests may go out.
//!
//! Every request for history wakes the phone, and an iPhone that is not in
//! the foreground answers it with a notification: "Finished syncing", or,
//! when iOS cuts the upload short, that the sync with this device "was
//! interrupted". The reader's own requests are theirs to make. The automatic
//! ones (the background fetch, a visible poll's votes, a short chat opened
//! with Fetch older history on) go through this gate, which holds them:
//!
//! - for [`CONNECT_SETTLE`] after the link connects, since the phone may be
//!   sending its own chunks and nothing says so until the first one lands;
//! - after [`SILENCE_LIMIT`] automatic requests in a row that the phone never
//!   answered, for a pause that doubles with each further one. A phone that
//!   cannot serve the requests (an iPhone in the background drops them) is
//!   not asked again at the same pace, and a reconnect does not start the
//!   count over: that is what made the notification come every few minutes.
//!
//! Any history answer from the phone, however late, ends the pause.

use std::time::{Duration, Instant};

/// How long after the link connects automatic requests keep waiting.
pub(super) const CONNECT_SETTLE: Duration = Duration::from_secs(60);
/// Automatic requests in a row left unanswered before the pause begins.
pub(super) const SILENCE_LIMIT: u32 = 3;
/// The first pause. Each further unanswered request doubles it.
const PAUSE: Duration = Duration::from_secs(30 * 60);
/// The longest pause.
const PAUSE_MAX: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Debug, Default)]
pub(super) struct Gate {
    connected: Option<Instant>,
    silent: u32,
    paused_until: Option<Instant>,
}

impl Gate {
    /// The link connected, again or for the first time.
    pub fn connected(&mut self, now: Instant) {
        self.connected = Some(now);
    }

    /// Whether automatic requests wait now.
    pub fn holds(&self, now: Instant) -> bool {
        self.connected
            .is_some_and(|at| now.saturating_duration_since(at) < CONNECT_SETTLE)
            || self.paused_until.is_some_and(|until| now < until)
    }

    /// An automatic request the phone never answered. Returns the pause that
    /// begins with it, once there have been enough.
    pub fn unanswered(&mut self, now: Instant) -> Option<Duration> {
        self.silent = self.silent.saturating_add(1);
        if self.silent < SILENCE_LIMIT {
            return None;
        }
        let pause = (PAUSE * 2u32.pow((self.silent - SILENCE_LIMIT).min(3))).min(PAUSE_MAX);
        self.paused_until = Some(now + pause);
        Some(pause)
    }

    /// The phone answered a history request: it is listening again.
    pub fn answered(&mut self) {
        self.silent = 0;
        self.paused_until = None;
    }

    /// Automatic requests in a row the phone has left unanswered.
    pub fn silent(&self) -> u32 {
        self.silent
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_wait_while_the_link_settles() {
        let now = Instant::now();
        let mut gate = Gate::default();
        assert!(
            !gate.holds(now),
            "a link that never connected holds nothing"
        );
        gate.connected(now);
        assert!(gate.holds(now));
        assert!(gate.holds(now + CONNECT_SETTLE - Duration::from_secs(1)));
        assert!(!gate.holds(now + CONNECT_SETTLE));
        // A reconnect settles again.
        let later = now + Duration::from_secs(600);
        gate.connected(later);
        assert!(gate.holds(later));
    }

    #[test]
    fn a_silent_phone_is_asked_less_and_less_often() {
        let now = Instant::now();
        let mut gate = Gate::default();
        for _ in 1..SILENCE_LIMIT {
            assert_eq!(gate.unanswered(now), None);
            assert!(!gate.holds(now), "a few silences do not pause anything");
        }
        assert_eq!(gate.unanswered(now), Some(PAUSE));
        assert!(gate.holds(now + PAUSE - Duration::from_secs(1)));
        assert!(!gate.holds(now + PAUSE));
        // The request that follows the pause is silent too: twice as long.
        let again = now + PAUSE;
        assert_eq!(gate.unanswered(again), Some(PAUSE * 2));
        assert!(gate.holds(again + PAUSE));
        assert!(!gate.holds(again + PAUSE * 2));
    }

    #[test]
    fn the_pause_stops_growing() {
        let now = Instant::now();
        let mut gate = Gate::default();
        let mut last = None;
        for _ in 0..SILENCE_LIMIT + 10 {
            last = gate.unanswered(now);
        }
        assert_eq!(last, Some(PAUSE_MAX));
        assert!(gate.holds(now + PAUSE_MAX - Duration::from_secs(1)));
        assert!(!gate.holds(now + PAUSE_MAX));
    }

    #[test]
    fn any_answer_ends_the_pause_and_the_count() {
        let now = Instant::now();
        let mut gate = Gate::default();
        for _ in 0..SILENCE_LIMIT {
            gate.unanswered(now);
        }
        assert!(gate.holds(now));
        gate.answered();
        assert!(!gate.holds(now));
        assert_eq!(gate.silent(), 0);
        // The count starts over: two more silences pause nothing.
        assert_eq!(gate.unanswered(now), None);
        assert_eq!(gate.unanswered(now), None);
        assert!(!gate.holds(now));
    }

    #[test]
    fn a_reconnect_does_not_forgive_a_silent_phone() {
        let now = Instant::now();
        let mut gate = Gate::default();
        for _ in 0..SILENCE_LIMIT {
            gate.unanswered(now);
        }
        // The link drops and comes back after the settling time, with the
        // pause still running: nothing goes out.
        let back = now + Duration::from_secs(5 * 60);
        gate.connected(back);
        let settled = back + CONNECT_SETTLE;
        assert!(gate.holds(settled));
        assert!(!gate.holds(now + PAUSE));
    }
}
