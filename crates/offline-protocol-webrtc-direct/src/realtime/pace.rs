//! What a link learns about its network: the round trip, and from it how long
//! to wait before a resend, how long a frame may live, and how much may be on
//! the way at once.
//!
//! Pure state over the times it is given, so each rule is tested here without
//! a connection.

use offline_protocol_core::time::{Duration, Instant};

/// The bounds on the wait before a resend, and the wait before the first
/// round trip is measured.
const RESEND_MIN: Duration = Duration::from_millis(20);
pub(super) const RESEND_MAX: Duration = Duration::from_millis(500);
const RESEND_INITIAL: Duration = Duration::from_millis(100);

/// The least the resend wait adds to the smoothed round trip. Many samples
/// arrive in each round trip, so the variation falls to nothing on a steady
/// network, and the first late acknowledgement would be taken for a loss.
const RESEND_MARGIN: Duration = Duration::from_millis(10);

/// The most times the wait before a resend doubles: 20 ms becomes 640 ms,
/// past [`RESEND_MAX`].
const MAX_DOUBLINGS: u32 = 5;

/// A round trip this far above the shortest means a queue is building on the
/// way, and one this near it means there is none.
const QUEUE_HIGH: Duration = Duration::from_millis(30);
const QUEUE_LOW: Duration = Duration::from_millis(10);

/// How long the shortest round trip is remembered, at least. A network whose
/// delay really grew would otherwise look queued for good.
const LEAST_KEPT: Duration = Duration::from_secs(5);

/// How many expected round trips a frame lives. It must outlive one, or it
/// expires before its acknowledgement and the SCTP crate floods the network
/// (ADR 0040). At two, SCTP's own quick resend repairs most losses before
/// they expire, which matters for the same reason: at just over one, values
/// of 8 bytes, 250 a second both ways, made 4,900 packets a second at 100 ms
/// each way and 5% loss. Past two, a lost frame fills SCTP's window longer.
const LIFETIME_ROUND_TRIPS: u32 = 2;

/// The round trip and what follows from it.
#[derive(Debug)]
pub(super) struct Pace {
    /// The budget's bounds, and what it grows by.
    floor: usize,
    ceiling: usize,
    step: usize,
    budget: usize,
    /// When the budget may next change: once a round trip, or one queue would
    /// be answered many times.
    change_at: Instant,
    /// The smoothed round trip and how much it varies (RFC 6298).
    smoothed: Option<Duration>,
    variation: Duration,
    /// The shortest round trip in this period and the one before.
    least: [Duration; 2],
    period_ends: Instant,
}

impl Pace {
    pub(super) fn new(floor: usize, ceiling: usize, step: usize, now: Instant) -> Self {
        Self {
            floor,
            ceiling,
            step,
            budget: floor,
            change_at: now,
            smoothed: None,
            variation: Duration::ZERO,
            least: [Duration::MAX; 2],
            period_ends: now + LEAST_KEPT,
        }
    }

    /// Takes one measured round trip. `limited` says writes have waited for
    /// the budget since the last, without which a short queue proves nothing
    /// about a larger budget. Returns whether the budget grew.
    pub(super) fn sample(&mut self, now: Instant, round_trip: Duration, limited: bool) -> bool {
        let smoothed = match self.smoothed {
            Some(smoothed) => {
                let error = smoothed.abs_diff(round_trip);
                self.variation = (self.variation * 3 + error) / 4;
                (smoothed * 7 + round_trip) / 8
            }
            None => {
                self.variation = round_trip / 2;
                round_trip
            }
        };
        self.smoothed = Some(smoothed);
        if now >= self.period_ends {
            self.least = [Duration::MAX, self.least[0]];
            self.period_ends = now + LEAST_KEPT;
        }
        self.least[0] = self.least[0].min(round_trip);
        if now < self.change_at {
            return false;
        }
        let queue = round_trip.saturating_sub(self.least[0].min(self.least[1]));
        if queue > QUEUE_HIGH {
            self.budget = (self.budget / 2).max(self.floor);
        } else if limited && queue < QUEUE_LOW && self.budget < self.ceiling {
            self.budget = (self.budget + self.step).min(self.ceiling);
        } else {
            return false;
        }
        self.change_at = now + round_trip;
        queue < QUEUE_LOW
    }

    /// The bytes that may be on the way at once.
    pub(super) fn budget(&self) -> usize {
        self.budget
    }

    /// The smoothed round trip and four times its variation.
    fn expected(&self) -> Option<Duration> {
        self.smoothed
            .map(|smoothed| smoothed + (self.variation * 4).max(RESEND_MARGIN))
    }

    /// How long an unacknowledged message waits before write `writes + 1`,
    /// doubled for each write after the first.
    pub(super) fn resend_after(&self, writes: u32) -> Duration {
        let base = self
            .expected()
            .unwrap_or(RESEND_INITIAL)
            .clamp(RESEND_MIN, RESEND_MAX);
        let doublings = writes.saturating_sub(1).min(MAX_DOUBLINGS);
        (base * (1 << doublings)).min(RESEND_MAX)
    }

    /// How long a frame should live, or `None` before anything is measured.
    pub(super) fn lifetime(&self) -> Option<Duration> {
        self.expected()
            .map(|expected| expected * LIFETIME_ROUND_TRIPS)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const MS: Duration = Duration::from_millis(1);

    fn pace(now: Instant) -> Pace {
        Pace::new(2000, 10_000, 1000, now)
    }

    /// Feeds `count` samples 100 ms apart, and returns the time after them.
    fn feed(
        pace: &mut Pace,
        mut now: Instant,
        rtt: Duration,
        limited: bool,
        count: u32,
    ) -> Instant {
        for _ in 0..count {
            now += MS * 100;
            pace.sample(now, rtt, limited);
        }
        now
    }

    #[test]
    fn the_budget_grows_only_while_it_limits_and_stops_at_its_ceiling() {
        let now = Instant::now();
        let mut pace = pace(now);
        let now = feed(&mut pace, now, MS * 5, false, 20);
        assert_eq!(pace.budget(), 2000);
        feed(&mut pace, now, MS * 5, true, 20);
        assert_eq!(pace.budget(), 10_000);
    }

    #[test]
    fn a_queue_shrinks_the_budget_to_its_floor() {
        let now = Instant::now();
        let mut pace = pace(now);
        let now = feed(&mut pace, now, MS * 5, true, 20);
        feed(&mut pace, now, MS * 50, true, 10);
        assert_eq!(pace.budget(), 2000);
    }

    /// A delay that really grew is the new shortest once the old is forgotten.
    #[test]
    fn a_longer_network_is_learned_rather_than_taken_for_a_queue() {
        let now = Instant::now();
        let mut pace = pace(now);
        let now = feed(&mut pace, now, MS * 5, true, 20);
        feed(&mut pace, now, MS * 100, true, 150);
        assert_eq!(pace.budget(), 10_000);
    }

    #[test]
    fn the_resend_wait_follows_the_round_trip_and_doubles() {
        let now = Instant::now();
        let mut pace = pace(now);
        assert_eq!(pace.resend_after(1), RESEND_INITIAL);
        feed(&mut pace, now, MS * 2, false, 50);
        assert_eq!(pace.resend_after(1), RESEND_MIN);
        assert_eq!(pace.resend_after(2), RESEND_MIN * 2);
        assert_eq!(pace.resend_after(9), RESEND_MAX);
    }

    #[test]
    fn a_frame_outlives_the_round_trip() {
        let now = Instant::now();
        let mut pace = pace(now);
        assert_eq!(pace.lifetime(), None);
        feed(&mut pace, now, MS * 200, false, 50);
        assert!(pace.lifetime().unwrap() > MS * 400);
    }
}
