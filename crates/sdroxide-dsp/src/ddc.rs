//! Digital down-converter: NCO mix to baseband, then multistage decimation
//! from the device rate to a ~48 kHz channel rate.

use crate::Complex32;
use crate::decim::{FirDecim, HalfbandDecim, lowpass_taps};
use crate::interp::HalfbandInterp;
use crate::nco::Nco;
use crate::resample::ComplexResampler;

pub struct Ddc {
    nco: Nco,
    in_rate: f64,
    halfbands: Vec<HalfbandDecim>,
    final_decim: Option<FirDecim>,
    out_rate: f64,
    tmp_a: Vec<Complex32>,
    tmp_b: Vec<Complex32>,
}

impl Ddc {
    /// Build a chain from `in_rate` down to as close to `target_rate` as an
    /// integer decimation allows. The exact rate is [`Self::out_rate`] —
    /// callers resample audio afterwards if they need the target exactly.
    pub fn new(in_rate: f64, target_rate: f64) -> Self {
        let mut rate = in_rate;
        let mut halfbands = Vec::new();
        while rate > target_rate * 8.0 {
            halfbands.push(HalfbandDecim::new());
            rate /= 2.0;
        }
        let m = (rate / target_rate).round().max(1.0) as usize;
        let final_decim = (m > 1).then(|| FirDecim::new(m));
        let out_rate = rate / m as f64;

        Ddc {
            nco: Nco::new(0.0, in_rate),
            in_rate,
            halfbands,
            final_decim,
            out_rate,
            tmp_a: Vec::new(),
            tmp_b: Vec::new(),
        }
    }

    /// The rate [`Ddc::new`] would settle on, without building one. Lets a
    /// caller advertise or compare the achievable rate on a hot path (the TCI
    /// server publishes it on every state tick) instead of constructing filters.
    pub fn rate_for(in_rate: f64, target_rate: f64) -> f64 {
        let mut rate = in_rate;
        while rate > target_rate * 8.0 {
            rate /= 2.0;
        }
        rate / (rate / target_rate).round().max(1.0)
    }

    pub fn out_rate(&self) -> f64 {
        self.out_rate
    }

    /// Tune: `offset_hz` is the wanted signal's offset from the hardware
    /// center frequency; it gets mixed down to DC.
    pub fn set_offset_hz(&mut self, offset_hz: f64) {
        self.nco.set_freq(-offset_hz, self.in_rate);
    }

    /// Appends channel-rate samples to `out`.
    pub fn process(&mut self, input: &[Complex32], out: &mut Vec<Complex32>) {
        self.tmp_a.clear();
        self.nco.mix(input, &mut self.tmp_a);

        for hb in &mut self.halfbands {
            self.tmp_b.clear();
            hb.process(&self.tmp_a, &mut self.tmp_b);
            std::mem::swap(&mut self.tmp_a, &mut self.tmp_b);
        }

        match &mut self.final_decim {
            Some(d) => d.process(&self.tmp_a, out),
            None => out.extend_from_slice(&self.tmp_a),
        }
    }
}

/// A down-converter that comes out at *exactly* the rate asked for, flat to
/// nearly the edge of it: for a consumer that has the rate written into it and
/// decodes the whole window, where [`Ddc`]'s nearest integer divisor and gentle
/// skirts will not do.
///
/// A coarse [`Ddc`] takes the stream to a few times the target, one sharp
/// low-pass sets the window's edges, and a fractional resampler follows only if
/// the rates do not divide. A stream slower than the target is interpolated up,
/// leaving the window empty outside what the device delivers.
pub struct ExactDdc {
    coarse: Ddc,
    interp: Vec<HalfbandInterp>,
    edge: Option<FirDecim>,
    resample: Option<ComplexResampler>,
    tmp_a: Vec<Complex32>,
    tmp_b: Vec<Complex32>,
}

impl ExactDdc {
    pub fn new(in_rate: f64, out_rate: f64) -> Self {
        let same = |a: f64, b: f64| (a - b).abs() < 0.01;
        // A small multiple of the target where the device rate has one, so the
        // sharp filter can do the last step itself.
        let coarse_target = [2.0, 3.0, 4.0]
            .into_iter()
            .map(|k| k * out_rate)
            .find(|&r| same(Ddc::rate_for(in_rate, r), r))
            .unwrap_or(out_rate * 8.0 / 3.0);
        let coarse = Ddc::new(in_rate, coarse_target);
        let mut rate = coarse.out_rate();
        let mut interp = Vec::new();
        while rate < out_rate - 0.01 {
            interp.push(HalfbandInterp::new());
            rate *= 2.0;
        }
        let (mut edge, mut resample) = (None, None);
        if !same(rate, out_rate) {
            let ratio = rate / out_rate;
            let whole = (ratio - ratio.round()).abs() < 1e-6;
            let factor = if whole { ratio.round() as usize } else { 1 };
            // Half amplitude at 0.48 of the output rate; the window's skirt is
            // four bins of the filter length either side of that.
            let ntaps = (4.0 * ratio / 0.03).ceil() as usize | 1;
            edge = Some(FirDecim::with_taps(lowpass_taps(ntaps, 0.48 / ratio), factor));
            if !whole {
                resample = ComplexResampler::new(rate, out_rate);
            }
        }
        ExactDdc { coarse, interp, edge, resample, tmp_a: Vec::new(), tmp_b: Vec::new() }
    }

    /// As [`Ddc::set_offset_hz`].
    pub fn set_offset_hz(&mut self, offset_hz: f64) {
        self.coarse.set_offset_hz(offset_hz);
    }

    /// Appends samples at the output rate to `out`.
    pub fn process(&mut self, input: &[Complex32], out: &mut Vec<Complex32>) {
        self.tmp_a.clear();
        self.coarse.process(input, &mut self.tmp_a);
        for stage in &mut self.interp {
            self.tmp_b.clear();
            stage.process(&self.tmp_a, &mut self.tmp_b);
            std::mem::swap(&mut self.tmp_a, &mut self.tmp_b);
        }
        if let Some(edge) = &mut self.edge {
            self.tmp_b.clear();
            edge.process(&self.tmp_a, &mut self.tmp_b);
            std::mem::swap(&mut self.tmp_a, &mut self.tmp_b);
        }
        match &mut self.resample {
            Some(r) => r.push(&self.tmp_a, out),
            None => out.extend_from_slice(&self.tmp_a),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Amplitude of a unit tone at `tone_hz` as it comes out of a 96 kHz
    /// window at `probe_hz`, and how many samples came out per second.
    fn exact_response(in_rate: f64, tone_hz: f64, probe_hz: f64) -> (f64, f64) {
        const OUT: f64 = 96_000.0;
        let secs = 0.25;
        let n = (in_rate * secs) as usize;
        let mut ddc = ExactDdc::new(in_rate, OUT);
        let mut out = Vec::new();
        let tone: Vec<Complex32> = (0..n)
            .map(|i| {
                let p = std::f64::consts::TAU * (tone_hz * i as f64 / in_rate).fract();
                Complex32::new(p.cos() as f32, p.sin() as f32)
            })
            .collect();
        for block in tone.chunks(4096) {
            ddc.process(block, &mut out);
        }
        let tail = &out[2000..2000 + 9600];
        let (mut re, mut im) = (0.0f64, 0.0f64);
        for (i, z) in tail.iter().enumerate() {
            let w = std::f64::consts::TAU * (probe_hz * i as f64 / OUT).fract();
            re += z.re as f64 * w.cos() + z.im as f64 * w.sin();
            im += z.im as f64 * w.cos() - z.re as f64 * w.sin();
        }
        (re.hypot(im) / tail.len() as f64, out.len() as f64 / secs)
    }

    /// The rates real front ends run at: whole multiples of 96 kHz and not.
    #[test]
    fn exact_ddc_is_flat_exact_and_free_of_aliases() {
        for in_rate in [192_000.0, 250_000.0, 384_000.0, 768_000.0, 2_048_000.0, 2_400_000.0] {
            for f in [0.0, -20_000.0, 40_000.0, -42_000.0] {
                let (a, rate) = exact_response(in_rate, f, f);
                assert!((a - 1.0).abs() < 0.06, "{in_rate}: {f} Hz came out at {a}");
                assert!((rate - 96_000.0).abs() < 8_000.0, "{in_rate}: {rate} samples/s");
            }
            for f in [52_000.0, -60_000.0, 80_000.0] {
                let folded = f - 96_000.0 * f64::signum(f);
                let (a, _) = exact_response(in_rate, f, folded);
                assert!(a < 1e-3, "{in_rate}: {f} Hz aliased in at {a}");
            }
        }
    }

    /// A 48 kHz receiver fills the middle half of the window and no more.
    #[test]
    fn exact_ddc_interpolates_a_narrow_stream() {
        let (a, rate) = exact_response(48_000.0, 10_000.0, 10_000.0);
        assert!((a - 1.0).abs() < 0.06, "{a}");
        assert!((rate - 96_000.0).abs() < 2_000.0, "{rate}");
        let (image, _) = exact_response(48_000.0, 10_000.0, 10_000.0 - 48_000.0);
        assert!(image < 1e-2, "{image}");
        assert!((exact_response(96_000.0, 47_000.0, 47_000.0).0 - 1.0).abs() < 0.01);
    }

    /// `rate_for` must agree with the constructed chain — it exists so callers
    /// can skip building one, which is only safe while the two stay in step.
    #[test]
    fn rate_for_matches_constructed() {
        for &in_rate in &[1_536_000.0, 2_000_000.0, 768_000.0, 48_000.0, 122_880.0] {
            for &target in &[48_000.0, 96_000.0, 192_000.0, 256_000.0] {
                assert_eq!(
                    Ddc::rate_for(in_rate, target),
                    Ddc::new(in_rate, target).out_rate(),
                    "in={in_rate} target={target}"
                );
            }
        }
    }
}
