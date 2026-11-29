//! Keeping old audio from standing in the speaker ring.
//!
//! The ring between the engine and the sound card holds up to a second. The
//! engine writes what it receives and the card plays at its own pace, so once
//! the ring has filled it stays filled: receive runs while the output is still
//! being opened, or the machine stalls for a moment, the engine then works off
//! what piled up all at once, and from there on everything is heard that much
//! late.
//!
//! How full the ring is at any one moment says little. Audio arrives in blocks,
//! some sources deliver in bursts, and that ebb and flow is what the ring is
//! there for. What tells is its **lowest** level over a stretch of time: that
//! much lay there throughout without ever being needed. It is delay and nothing
//! else, so it is what gets left out, keeping a small reserve. Having never run
//! lower than that, the ring does not run dry for the cut either.

/// How long the level is watched before it is judged.
const WATCH_S: f64 = 2.0;

/// A lowest level up to this is let be.
const LIMIT_S: f64 = 0.10;

/// What is left of the lowest level after a cut.
const RESERVE_S: f64 = 0.05;

/// Watches the speaker ring and says what to leave out of it. All counts are in
/// frames.
pub(crate) struct BacklogGuard {
    watch: usize,
    limit: usize,
    reserve: usize,
    /// Written since the current watch began.
    seen: usize,
    /// The lowest level found in it.
    lowest: usize,
    /// Still to be left out, from the last verdict.
    excess: usize,
}

impl BacklogGuard {
    /// A guard for a ring played at `rate_hz`.
    pub(crate) fn new(rate_hz: f64) -> Self {
        let frames = |seconds: f64| (rate_hz * seconds) as usize;
        BacklogGuard {
            watch: frames(WATCH_S),
            limit: frames(LIMIT_S),
            reserve: frames(RESERVE_S),
            seen: 0,
            lowest: usize::MAX,
            excess: 0,
        }
    }

    /// Call before writing a block of `n` frames, with `queued` frames still
    /// waiting to be played. Returns how many frames of the block, counted from
    /// its start, to leave out.
    pub(crate) fn frames_to_skip(&mut self, queued: usize, n: usize) -> usize {
        // No watching while a cut is under way: the level is falling then
        // because of it.
        if self.excess == 0 {
            self.lowest = self.lowest.min(queued);
            self.seen += n;
            if self.seen >= self.watch {
                if self.lowest > self.limit {
                    self.excess = self.lowest - self.reserve;
                    tracing::info!(frames = self.excess, "speaker audio running late, catching up");
                }
                self.seen = 0;
                self.lowest = usize::MAX;
            }
        }
        let skip = self.excess.min(n);
        self.excess -= skip;
        skip
    }
}

#[cfg(test)]
mod tests {
    use super::BacklogGuard;

    const RATE: usize = 48_000;

    /// A sound card playing as fast as audio arrives. Each round the card takes
    /// what `arriving` holds on average, then a block is written. Returns the
    /// level just before each write, and how many frames were left out.
    fn run(start: usize, arriving: &[usize], rounds: usize) -> (Vec<usize>, usize) {
        let mut guard = BacklogGuard::new(RATE as f64);
        let played = arriving.iter().sum::<usize>() / arriving.len();
        let (mut level, mut skipped) = (start, 0);
        let mut levels = Vec::new();
        for &n in arriving.iter().cycle().take(rounds) {
            level = level.saturating_sub(played);
            levels.push(level);
            let skip = guard.frames_to_skip(level, n);
            skipped += skip;
            level += n - skip;
        }
        (levels, skipped)
    }

    /// The case it is for: a ring found full stays full on its own. It is cut
    /// back to the reserve, once.
    #[test]
    fn a_standing_backlog_is_cut_to_the_reserve() {
        let (levels, skipped) = run(RATE, &[1024], 600);
        let reserve = RATE / 20;
        assert_eq!(*levels.last().unwrap(), reserve);
        // The ring began a block short of a second by the first write.
        assert_eq!(skipped, RATE - 1024 - reserve);
    }

    /// A short delay is left alone.
    #[test]
    fn a_ring_that_runs_low_is_not_touched() {
        let (_, skipped) = run(RATE / 20, &[1024], 600);
        assert_eq!(skipped, 0);
    }

    /// A source that delivers in bursts fills the ring high and lets it run
    /// nearly empty. That is what the ring is for, however high it gets.
    #[test]
    fn bursts_that_drain_again_are_not_touched() {
        // Nothing for nine rounds, then ten blocks' worth at once.
        let mut bursts = [0usize; 10];
        bursts[0] = 20_000;
        let (levels, skipped) = run(2_000, &bursts, 1_000);
        assert!(levels.iter().max().unwrap() > &(RATE / 3), "the bursts should reach high");
        assert_eq!(skipped, 0);
    }

    /// The same bursts on top of a backlog lose the backlog, and only that: the
    /// ring never runs lower than the reserve afterwards.
    #[test]
    fn bursts_on_a_backlog_lose_only_the_backlog() {
        let mut bursts = [0usize; 10];
        bursts[0] = 10_000;
        let (levels, skipped) = run(30_000, &bursts, 1_000);
        assert!(skipped > 0);
        let after = &levels[levels.len() - 100..];
        assert_eq!(*after.iter().min().unwrap(), RATE / 20);
    }
}
