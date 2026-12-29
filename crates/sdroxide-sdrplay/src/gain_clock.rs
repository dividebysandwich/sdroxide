//! Which gain the samples now arriving were taken with.
//!
//! The service's GainChange event and the samples are two streams that do not
//! run together. The event comes as the service programs the tuner, while the
//! blocks behind it in the pipe are still the old gain's, so taking it at its
//! word puts a step in the S-meter the antenna never saw.
//!
//! `grChanged` on a block is the service saying "from here on". **Measured on
//! an RSPdx against a constant-envelope FM carrier, it is exact where it comes
//! and it does not always come.** With the AGC off, 57 commanded steps at
//! 2 Msps moved the level on the flagged block, 6 to 40 ms after the event.
//! The hardware AGC's own steps are never flagged, and the AGC is on by
//! default.
//!
//! What those have instead is a constant distance. The service delivers in
//! bursts — 64512 samples every 32 ms at 2 Msps, 96768 and 129024 every 16 ms
//! at 6 and 8 Msps — and an AGC step reaches the samples one burst after its
//! event: 32 ms in the median at 2 Msps, 16 ms at 6 and at 8. So an unflagged
//! announcement is adopted that many *samples* on, by count and not by the
//! clock, because a whole burst arrives at one moment.
//!
//! Every announcement waits its own turn. A single timer restarted by each new
//! one never runs out while the loop is hunting: at 6 and 8 Msps the AGC
//! announces every 16 ms, a 25 ms timer adopted nothing until the ramp was
//! over, and the gain was up to 18.9 dB stale. Taken in turn, what is
//! left is up to 6 dB for the few milliseconds a step lands early or late.

use std::collections::VecDeque;
use std::time::Duration;

/// A pause between two blocks this long ends a burst. Blocks inside one follow
/// each other in microseconds; the bursts measured were 16 and 32 ms apart.
const BURST_GAP: Duration = Duration::from_millis(3);

/// How long an announcement waits where the service delivers with no pauses to
/// tell bursts by, as at the start of a session.
const UNPACED_WAIT: Duration = Duration::from_millis(25);

/// Bursts the length is taken from, as their median: one late callback runs two
/// bursts together or cuts one in half, and must not move the figure.
const BURSTS: usize = 5;

/// How far ahead of the burst an unflagged step can land, and how far behind.
/// Over the RSPdx recordings these bounds leave a transform within 0.2 dB of the
/// truth at 2 Msps and 0.5 dB at 6, for one transform in twelve to twenty left
/// out; none left out is up to 3 dB.
const EARLY: Duration = Duration::from_millis(5);
const LATE: Duration = Duration::from_millis(10);

/// Announcements kept waiting. A burst holds one or two; this only bounds a
/// tuner whose stream has stopped while its events go on.
const MAX_WAITING: usize = 64;

#[derive(Debug, Clone, Copy)]
struct Announced {
    milli_db: i64,
    /// Samples delivered when it was announced, and the time.
    sample: u64,
    at: Duration,
}

/// The gain a block was taken with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BlockGain {
    pub(crate) milli_db: i64,
    /// An unflagged step is due about here, so the block may hold some of the
    /// gain on its other side.
    pub(crate) settling: bool,
}

/// One tuner's announcements, waiting for their samples.
#[derive(Debug, Default)]
pub(crate) struct GainClock {
    samples: u64,
    waiting: VecDeque<Announced>,
    live: Option<i64>,
    last_block: Option<Duration>,
    /// Where the burst in hand began; `None` until a pause has been seen, so
    /// that the part of a burst a session opens on is not taken for a whole.
    burst_from: Option<u64>,
    bursts: VecDeque<u64>,
    /// Samples a second as delivered; zero until the session says.
    rate_hz: f64,
    /// Where the last unflagged step was taken.
    unflagged_at: Option<u64>,
}

impl GainClock {
    pub(crate) fn set_rate(&mut self, rate_hz: f64) {
        self.rate_hz = rate_hz;
    }

    /// The service announced a system gain, `now` since the session's epoch.
    pub(crate) fn announce(&mut self, milli_db: i64, now: Duration) {
        // An event that repeats the gain (the overload acknowledgement's, a
        // set point's) is not a step.
        if self.waiting.back().map(|a| a.milli_db).or(self.live) == Some(milli_db) {
            return;
        }
        if self.waiting.len() == MAX_WAITING {
            self.waiting.pop_front();
        }
        self.waiting.push_back(Announced { milli_db, sample: self.samples, at: now });
    }

    /// A block of `n` samples has arrived: the gain it was taken with, or
    /// `None` before the first announcement.
    ///
    /// `flagged` is the block's `grChanged`. `flags_expected` is whether every
    /// step is going to get one, which is so with the AGC off: an unflagged
    /// announcement is then only overdue after two bursts, since a flag can
    /// come up to 40 ms behind its event where a burst is 32.
    pub(crate) fn block(
        &mut self,
        n: u64,
        flagged: bool,
        flags_expected: bool,
        now: Duration,
    ) -> Option<BlockGain> {
        if self.last_block.is_some_and(|t| now.saturating_sub(t) >= BURST_GAP) {
            if let Some(from) = self.burst_from {
                if self.bursts.len() == BURSTS {
                    self.bursts.pop_front();
                }
                self.bursts.push_back(self.samples - from);
            }
            self.burst_from = Some(self.samples);
        }
        self.last_block = Some(now);

        // The first gain of a session is a reading rather than a change, and
        // the meter has nothing to say until it is taken.
        let from = self.samples;
        let span = |d: Duration| (d.as_secs_f64() * self.rate_hz) as u64;
        let (early, late) = (span(EARLY), span(LATE));
        let mut ahead = false;
        if flagged || self.live.is_none() {
            if let Some(a) = self.waiting.back() {
                self.live = Some(a.milli_db);
                self.waiting.clear();
                self.unflagged_at = None;
            }
        } else {
            let wait = self.burst().map(|b| if flags_expected { 2 * b } else { b });
            while let Some(a) = self.waiting.front() {
                let due = match wait {
                    // To the nearest block, which is a quarter of a millisecond.
                    Some(w) => a.sample + w <= self.samples + n / 2,
                    None => now.saturating_sub(a.at) >= UNPACED_WAIT,
                };
                if !due {
                    break;
                }
                self.live = Some(a.milli_db);
                self.unflagged_at = Some(from);
                self.waiting.pop_front();
            }
            // With the AGC off the flag will say where the step is.
            ahead = !flags_expected
                && self
                    .waiting
                    .front()
                    .is_some_and(|a| wait.is_none_or(|w| a.sample + w <= from + n + early));
        }
        self.samples += n;
        let behind = self.unflagged_at.is_some_and(|at| from < at + late);
        self.live.map(|milli_db| BlockGain { milli_db, settling: ahead || behind })
    }

    /// Samples in one of the service's bursts, once one has been seen whole.
    fn burst(&self) -> Option<u64> {
        let mut b: Vec<u64> = self.bursts.iter().copied().collect();
        b.sort_unstable();
        b.get(b.len() / 2).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(g: Option<BlockGain>) -> Option<i64> {
        g.map(|g| g.milli_db)
    }

    const BLOCK: u64 = 504;
    const PER_BURST: u64 = 128;
    const BURST: u64 = BLOCK * PER_BURST;

    /// The service at 2 Msps: 128 blocks back to back every 32 ms.
    struct Service {
        clock: GainClock,
        block: u64,
        flags_expected: bool,
    }

    impl Service {
        fn new(flags_expected: bool) -> Service {
            let mut s = Service { clock: GainClock::default(), block: 0, flags_expected };
            s.clock.set_rate(2.0e6);
            s.clock.announce(40_000, Duration::ZERO);
            // Past the start, where no burst has been seen whole.
            s.run_to(4 * BURST);
            assert_eq!(s.clock.burst(), Some(BURST));
            s
        }
        fn now(&self) -> Duration {
            Duration::from_micros(self.block / PER_BURST * 32_000 + self.block % PER_BURST * 10)
        }
        fn announce(&mut self, milli_db: i64) {
            let now = self.now();
            self.clock.announce(milli_db, now);
        }
        fn block_gain(&mut self, flagged: bool) -> Option<BlockGain> {
            let g = self.clock.block(BLOCK, flagged, self.flags_expected, self.now());
            self.block += 1;
            g
        }
        fn next(&mut self, flagged: bool) -> Option<i64> {
            self.block_gain(flagged).map(|g| g.milli_db)
        }
        fn run_to(&mut self, sample: u64) -> Option<i64> {
            let mut g = None;
            while self.block * BLOCK < sample {
                g = self.next(false);
            }
            g
        }
    }

    #[test]
    fn the_first_gain_is_taken_at_once() {
        let mut c = GainClock::default();
        assert_eq!(level(c.block(BLOCK, false, false, Duration::ZERO)), None);
        c.announce(43_500, Duration::ZERO);
        assert_eq!(level(c.block(BLOCK, false, false, Duration::ZERO)), Some(43_500));
    }

    #[test]
    fn a_flagged_block_carries_the_new_gain_and_none_before_it_does() {
        let mut s = Service::new(true);
        s.announce(34_000);
        // 38 ms on, as late as they came on the RSPdx: past one burst.
        let at = s.block * BLOCK + BURST + 12 * BLOCK;
        assert_eq!(s.run_to(at), Some(40_000));
        assert_eq!(s.next(true), Some(34_000));
    }

    #[test]
    fn an_agc_step_is_taken_one_burst_after_it_was_announced() {
        let mut s = Service::new(false);
        let from = s.run_to(4 * BURST + 20 * BLOCK).map(|_| s.block * BLOCK).unwrap();
        s.announce(38_000);
        assert_eq!(s.run_to(from + BURST), Some(40_000));
        assert_eq!(s.next(false), Some(38_000));
    }

    /// The case the old timer lost: a loop announcing faster than any one
    /// announcement is allowed to stand.
    #[test]
    fn a_ramp_is_followed_step_by_step_and_not_only_at_its_end() {
        let mut s = Service::new(false);
        let from = s.block * BLOCK;
        let gains = [36_000, 32_000, 28_000, 23_000, 20_000, 22_000];
        // Two announcements to a burst, and a look just after each.
        for half in 0..8 {
            s.run_to(from + half as u64 * BURST / 2);
            if let Some(g) = gains.get(half) {
                s.announce(*g);
            }
            s.next(false);
            let have = s.next(false);
            let want = half.checked_sub(2).map_or(40_000, |k| gains[k]);
            assert_eq!(have, Some(want), "half burst {half}");
        }
    }

    /// Back to where it was before the step out has arrived: both still happen.
    #[test]
    fn a_step_out_and_back_is_not_lost() {
        let mut s = Service::new(false);
        let from = s.block * BLOCK;
        s.announce(38_000);
        s.run_to(from + BURST / 2);
        s.announce(40_000);
        assert_eq!(s.run_to(from + BURST + 2 * BLOCK), Some(38_000));
        assert_eq!(s.run_to(from + 2 * BURST), Some(40_000));
    }

    #[test]
    fn a_commanded_step_whose_flag_never_comes_is_taken_anyway() {
        let mut s = Service::new(true);
        let from = s.block * BLOCK;
        s.announce(30_000);
        assert_eq!(s.run_to(from + 2 * BURST + 2 * BLOCK), Some(30_000));
    }

    #[test]
    fn a_steady_delivery_falls_back_on_the_time() {
        let mut c = GainClock::default();
        let ms = Duration::from_millis;
        c.announce(40_000, ms(0));
        for t in 0..50 {
            c.block(2000, false, false, ms(t));
        }
        c.announce(38_000, ms(50));
        c.announce(36_000, ms(60));
        assert_eq!(level(c.block(2000, false, false, ms(52))), Some(40_000));
        for t in 53..75 {
            assert_eq!(level(c.block(2000, false, false, ms(t))), Some(40_000), "{t} ms");
        }
        assert_eq!(level(c.block(2000, false, false, ms(76))), Some(38_000));
        for t in 77..85 {
            c.block(2000, false, false, ms(t));
        }
        assert_eq!(level(c.block(2000, false, false, ms(86))), Some(36_000));
    }

    /// Only an AGC step leaves doubt about where it landed, and only near it.
    #[test]
    fn the_blocks_about_an_unflagged_step_are_marked_and_no_others() {
        let mut s = Service::new(false);
        let from = s.block * BLOCK;
        s.announce(38_000);
        let mut marked = Vec::new();
        while s.block * BLOCK < from + 2 * BURST {
            let at = s.block * BLOCK - from;
            if s.block_gain(false).unwrap().settling {
                marked.push(at);
            }
        }
        // 5 ms before the burst is up and 10 ms after it, at 2 Msps.
        let (first, last) = (marked[0], *marked.last().unwrap());
        assert!(first.abs_diff(BURST - 10_000) <= BLOCK, "{first}");
        assert!(last.abs_diff(BURST + 20_000) <= BLOCK, "{last}");
        assert_eq!(marked.len() as u64, (last - first) / BLOCK + 1);

        let mut s = Service::new(true);
        s.announce(38_000);
        for flagged in [false, false, true, false, false] {
            assert!(!s.block_gain(flagged).unwrap().settling, "a flagged step is exact");
        }
    }
}
