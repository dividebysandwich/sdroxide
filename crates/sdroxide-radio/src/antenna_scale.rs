//! The panadapter's levels as dBm at the antenna.
//!
//! The samples are scaled by the front end's gain *before* the transform, on
//! the display's lanes alone. Everything downstream of the transform — the
//! average, the peak hold, WELCH, REASSIGN, a zoom — then works on levels that
//! are already right, and a step in the gain needs no special case in any of
//! them. Taking the gain off finished frames instead would leave the average
//! holding rows from both sides of the step.
//!
//! Nothing here lowers a noise floor that rises as the gain comes down: with
//! little gain the converter's own noise is what sets the floor, and referred
//! to the antenna it really is that much higher.

use sdroxide_dsp::SpectrumAnalyzer;

use crate::Complex32;
use crate::source::BlockGain;

/// The longest transform that is worth leaving out for a doubtful step. The
/// doubt lasts some 15 ms, so a longer one holds it as a small share of its
/// window, and leaving it out would cost far more of the picture than that.
const SKIP_UP_TO_S: f64 = 0.05;

/// The longest the picture stands still for a gain that will not settle. An
/// AGC ramp on an RSPdx runs up to some 0.35 s; past this a picture that is out
/// by one AGC step is worth more than an old one.
const STILL_FOR_S: f64 = 0.25;

/// Decides, for one lane, which blocks are drawn.
#[derive(Debug, Default)]
pub(crate) struct Gate {
    transforms: u64,
    /// Signal gone by since the lane last finished a transform.
    dry_s: f64,
}

impl Gate {
    /// Whether to feed `lane`, running at `rate_hz`, a block of `secs`. If not,
    /// the transform it was filling is dropped too.
    pub(crate) fn opens(
        &mut self,
        lane: &mut SpectrumAnalyzer,
        rate_hz: f64,
        secs: f64,
        settling: bool,
    ) -> bool {
        if self.transforms != lane.transforms() {
            self.transforms = lane.transforms();
            self.dry_s = 0.0;
        }
        self.dry_s += secs;
        let leave_out = settling
            && lane.window_len() as f64 / rate_hz <= SKIP_UP_TO_S
            && self.dry_s < STILL_FOR_S;
        if leave_out {
            lane.skip();
        }
        !leave_out
    }
}

#[derive(Debug, Default)]
pub(crate) struct AntennaScale {
    /// dBFS plus this is dBm at the antenna, for the block in hand.
    ref_db: Option<f32>,
    on: bool,
    settling: bool,
    pub(crate) wide: Gate,
    pub(crate) zoom: Gate,
    /// The block in hand, scaled. Lent out by [`Self::lend`].
    buf: Vec<Complex32>,
}

impl AntennaScale {
    /// Take a new block's gain. Returns the dB by which everything the lanes
    /// hold has to move, when this block is where the scale changes.
    pub(crate) fn take(
        &mut self,
        gain: Option<BlockGain>,
        cal_db: f32,
        asked: bool,
    ) -> Option<f32> {
        let was = self.ref_db;
        self.ref_db = gain.map(|g| cal_db - g.db);
        let on = asked && gain.is_some();
        self.settling = on && gain.is_some_and(|g| g.settling);
        let turned = on != self.on;
        self.on = on;
        match (turned, on) {
            (false, _) => None,
            (true, true) => self.ref_db,
            (true, false) => was.map(|db| -db),
        }
    }

    pub(crate) fn on(&self) -> bool {
        self.on
    }

    pub(crate) fn settling(&self) -> bool {
        self.settling
    }

    pub(crate) fn ref_db(&self) -> Option<f32> {
        self.ref_db
    }

    /// `iq` at the antenna's scale, in a buffer to be handed back with
    /// [`Self::give_back`]. `None` in dBFS, where `iq` itself is what is drawn.
    pub(crate) fn lend(&mut self, iq: &[Complex32]) -> Option<Vec<Complex32>> {
        let db = self.ref_db.filter(|_| self.on)?;
        let amp = 10f32.powf(db / 20.0);
        let mut buf = std::mem::take(&mut self.buf);
        buf.clear();
        buf.extend(iq.iter().map(|x| x * amp));
        Some(buf)
    }

    pub(crate) fn give_back(&mut self, buf: Option<Vec<Complex32>>) {
        if let Some(buf) = buf {
            self.buf = buf;
        }
    }

    /// Levels read off a lane, back in dBFS: the scanner's thresholds and the
    /// receiver's squelch are levels at the converter.
    pub(crate) fn to_dbfs(&self, levels: &mut [f32]) {
        if let Some(db) = self.ref_db.filter(|_| self.on) {
            levels.iter_mut().for_each(|v| *v -= db);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 2.0e6;

    fn gain(db: f32) -> Option<BlockGain> {
        Some(BlockGain { db, settling: false })
    }

    #[test]
    fn the_scale_moves_what_is_held_only_where_it_changes() {
        let mut a = AntennaScale::default();
        assert_eq!(a.take(gain(40.0), 5.0, false), None);
        assert_eq!((a.on(), a.ref_db()), (false, Some(-35.0)), "offered, not taken");
        assert_eq!(a.take(gain(40.0), 5.0, true), Some(-35.0));
        assert_eq!(a.take(gain(30.0), 5.0, true), None, "a gain step is the samples' business");
        assert_eq!(a.take(gain(30.0), 5.0, false), Some(25.0));
        assert_eq!(a.take(gain(30.0), 5.0, true), Some(-25.0));
        assert_eq!(a.take(None, 5.0, true), Some(25.0), "back to dBFS when the gain is lost");
        assert_eq!((a.on(), a.ref_db()), (false, None));
    }

    /// Without a gain, or without being asked, nothing is copied or scaled.
    #[test]
    fn dbfs_is_the_block_itself() {
        let mut a = AntennaScale::default();
        let iq = [Complex32::new(0.5, 0.0); 4];
        a.take(None, 5.0, true);
        assert!(a.lend(&iq).is_none());
        a.take(gain(20.0), 0.0, false);
        assert!(a.lend(&iq).is_none());
        a.take(gain(20.0), 0.0, true);
        let shown = a.lend(&iq).unwrap();
        assert!((shown[0].re - 0.05).abs() < 1e-6);
    }

    #[test]
    fn a_doubtful_step_stops_a_short_lane_for_a_while_and_a_long_one_never() {
        let block = vec![Complex32::new(1.0, 0.0); 4096];
        let secs = block.len() as f64 / RATE;
        let mut lane = SpectrumAnalyzer::new(16_384, RATE, 0.0);
        let mut gate = Gate::default();
        let mut still = 0.0;
        while !gate.opens(&mut lane, RATE, secs, true) {
            still += secs;
            assert!(still < 1.0, "a gain that never settles froze the picture");
        }
        assert!(still > 0.2, "{still}");
        // Once open it stays open until a transform is through.
        while lane.transforms() == 0 {
            assert!(gate.opens(&mut lane, RATE, secs, true));
            lane.process(&block);
        }
        assert!(!gate.opens(&mut lane, RATE, secs, true));

        let mut long = SpectrumAnalyzer::new(262_144, RATE, 0.0);
        assert!(Gate::default().opens(&mut long, RATE, secs, true));
    }
}
