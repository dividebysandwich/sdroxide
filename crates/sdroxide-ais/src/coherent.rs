//! The coherent receiver: the one that hears the weak ships.
//!
//! [`crate::demod`] reads a transmission off a frequency discriminator, which
//! needs neither carrier phase nor much care — and pays for it. A discriminator
//! has a threshold: below about ten decibels of signal to noise *in the filter
//! in front of it*, which has to be some 28 kHz wide to allow for a mistuned
//! receiver, it produces clicks rather than bits, and every one of them loses
//! the frame. Other AIS receivers detect coherently, in the bandwidth of the
//! signal itself, and on the same aerial heard several times the ships (issue
//! #565).
//!
//! This is that receiver. It runs beside the other rather than instead of it:
//! the discriminator goes on reading what is strong but not quite the waveform
//! the standard describes, and [`crate::channel`] drops whichever copy comes
//! second.
//!
//! # How
//!
//! ```text
//!           ┌▶ z² ▶ FFT ▶ carrier offset ─┐
//! channel ──┴─────────────────▶ mix ──────┴▶ matched ▶ one lane per ▶ flags,
//!  I/Q                                       filter    bit phase      FCS
//! ```
//!
//! GMSK at a modulation index of one half is MSK, and MSK is a carrier that
//! turns a quarter of the way round every bit, one way or the other. Two things
//! follow, and between them they are the whole receiver:
//!
//! * **Squared, it has two lines**, half the bit rate either side of twice the
//!   carrier offset. So the offset is measured from the signal, over some
//!   ninety bits, with no loop that has to have locked before the flag goes by.
//!   Each stretch takes it from whichever measurement near it was the clearest
//!   ([`REACH`]): the training sequence in front of the flag is a tone, and the
//!   square of that has lines of its own in the wrong places.
//! * **Turned back a quarter per bit, it is BPSK.** With `d(k)` the sign after
//!   that, the line went up if `d(k) = d(k−1)`, and the data bit is a one if it
//!   did the same as last time: `b(k) = d(k)·d(k−2)`.
//!
//! The carrier phase is measured for every bit, over the twelve either side of it,
//! against what those bits would have looked like — see [`Lane::refine`].
//!
//! There is no gate and no timing recovery. Eight bit phases are
//! decoded side by side, each by a [`Lane`] of its own, all the time, and the
//! frame check sequence says which of them was right. That is what makes a
//! transmission weaker than anything a gate could open on decodable at all.
//!
//! # What it is worth
//!
//! Measured against [`crate::tx`] in white noise: half the position reports
//! decode at six decibels of energy per bit over noise density and all of them
//! at ten, on frequency or 4.5 kHz off it. The discriminator path behind its
//! gate needs fourteen and eighteen.
//!
//! # What keeps the noise out
//!
//! Sixteen bits of check sequence are not enough on their own for that many
//! lanes listening to noise around the clock: one false ship every half an hour
//! or so. But a coherent receiver knows one thing more. Every bit of a signal
//! comes out the same size, one way or the other, where noise comes out any
//! size at all. [`MIN_STEADY`] is how alike a frame's bits have to be.
//!
//! Sources: ITU-R M.1371-5 §3.2.2 for the waveform; P. A. Laurent, "Exact and
//! approximate construction of digital phase modulations by superposition of
//! amplitude modulated pulses", IEEE Trans. Comm. 34(2), 1986, for the matched
//! filter; A. J. and A. M. Viterbi, "Nonlinear estimation of PSK-modulated
//! carrier phase", IEEE Trans. Inf. Theory 29(4), 1983, for the phase.

use std::collections::VecDeque;
use std::f64::consts::{PI, TAU};
use std::sync::Arc;

use rustfft::{Fft, FftPlanner};
use sdroxide_dsp::Complex32;
use sdroxide_types::AIS_BIT_RATE;

use crate::hdlc::Deframer;

/// Bits the carrier offset is measured over, and how often.
const WINDOW_BITS: f64 = 96.0;
const HOP_BITS: f64 = 32.0;
/// Hops either way a stretch may borrow its offset from. Two reach past the
/// training sequence at one end of a transmission and stay inside it at the
/// other, and not into the next slot.
const REACH: usize = 2;
/// How far off frequency a transmission may be: what the receive filter in
/// front of this lets through whole.
const MAX_OFFSET_HZ: f64 = 5_000.0;
/// Bits the carrier phase is measured over, around the one being decided.
const HELD_BITS: usize = 25;
/// How much of each neighbouring bit comes out of the matched filter a quarter
/// turn from this one. [`tests::the_neighbour_figure_is_the_pulses_own`]
/// measures it.
const NEIGHBOUR: f32 = 0.456;
/// How much better a newly found phase has to fit before it is believed over
/// the one in use.
const PHASE_JUMP: f32 = 1.1;
const PI32: f32 = std::f32::consts::PI;

/// Bit phases decoded side by side. An eighth of a bit apart, so the worst
/// placed transmission is a sixteenth out, which costs it a tenth of a decibel.
const LANES: usize = 8;
/// Bits the matched filter spans.
const PULSE_BITS: f64 = 3.0;
/// How steady the size of a frame's bits has to be: the square of the mean over
/// the mean of the square.
///
/// One for a perfect signal, 0.64 for noise. The weakest signal that decodes at
/// all has better than 0.85, and a frame's worth of noise is within a few
/// hundredths of its average.
const MIN_STEADY: f32 = 0.80;

/// A frame whose check sequence passed.
pub struct Frame {
    pub bits: Vec<bool>,
    /// Mean power over it, in the units of the samples handed in.
    pub power: f32,
    /// How far off frequency it was, in Hz.
    pub offset_hz: f32,
}

/// One bit phase of the stream, decoded as though it were the right one.
struct Lane {
    /// Derotated bits; the one being decided is in the middle.
    held: VecDeque<Complex32>,
    /// Quarter turns taken back so far.
    turns: u8,
    /// The phase last used, so the half-turn a square cannot see is not taken
    /// for a bit.
    phase: f32,
    signs: [bool; 2],
    deframer: Deframer,
    /// Sums of the size of each bit along the carrier, its square, and the
    /// power, since the last flag.
    size: f32,
    square: f32,
    total: f32,
    bits: u32,
}

impl Lane {
    fn new() -> Lane {
        Lane {
            held: VecDeque::with_capacity(HELD_BITS + 1),
            turns: 0,
            phase: 0.0,
            signs: [false; 2],
            deframer: Deframer::new(),
            size: 0.0,
            square: 0.0,
            total: 0.0,
            bits: 0,
        }
    }

    /// The phase the squares of the held bits point at, on the side nearer the
    /// last one: a square knows it only to half a turn, and the other half is
    /// not a new carrier but every bit turned over.
    fn square_phase(&self) -> f32 {
        let sum: Complex32 = self.held.iter().map(|x| x * x).sum();
        let half = sum.arg() / 2.0;
        half + PI32 * ((self.phase - half) / PI32).round()
    }

    /// The phase that best fits the held bits, given one near enough to read
    /// them with, and how well it fits.
    ///
    /// Read off what those bits should have looked like rather than off the
    /// bits alone: each is its own sign along the carrier plus
    /// [`NEIGHBOUR`] of its neighbours' across it.
    fn refine(&self, phase: f32) -> (f32, f32) {
        let turn = Complex32::from_polar(1.0, -phase);
        let sign: [f32; HELD_BITS] =
            std::array::from_fn(|i| if (self.held[i] * turn).re > 0.0 { 1.0 } else { -1.0 });
        let mut fit = Complex32::default();
        let mut size = 0.0;
        for i in 1..HELD_BITS - 1 {
            let want = Complex32::new(sign[i], NEIGHBOUR * (sign[i + 1] - sign[i - 1]));
            fit += self.held[i] * want.conj();
            size += want.norm_sqr();
        }
        // Near the phase given, and so on the same side of the half turn.
        let off = (fit * turn).arg();
        (phase + off, fit.norm_sqr() / size)
    }

    /// One bit's sample. `frames` is scratch.
    fn push(&mut self, z: Complex32, frames: &mut Vec<Vec<bool>>) -> Option<(Vec<bool>, f32)> {
        let z = match self.turns {
            0 => z,
            1 => Complex32::new(z.im, -z.re),
            2 => -z,
            _ => Complex32::new(-z.im, z.re),
        };
        self.turns = (self.turns + 1) % 4;
        self.held.push_back(z);
        if self.held.len() > HELD_BITS {
            self.held.pop_front();
        }
        if self.held.len() < HELD_BITS {
            return None;
        }
        // The last phase carried on, or the one the square says — whichever
        // makes the bits it leads to look more like a signal. The second is
        // what finds a new transmission; the first is what stays put through
        // the bit patterns that leave the square little to go on.
        let square = self.square_phase();
        let (mut phase, mut fit) = self.refine(self.phase);
        fit *= PHASE_JUMP;
        for start in [square, square + PI32 / 2.0] {
            let (found, better) = self.refine(start);
            if better > fit {
                (phase, fit) = (found, better);
            }
        }
        self.phase = phase;
        let x = self.held[HELD_BITS / 2];
        let along = x.re * self.phase.cos() + x.im * self.phase.sin();
        self.size += along.abs();
        self.square += along * along;
        self.total += x.norm_sqr();
        self.bits += 1;

        let sign = along > 0.0;
        let bit = sign == self.signs[1];
        self.signs = [sign, self.signs[0]];

        let was_in_frame = self.deframer.in_frame();
        self.deframer.push_bit(bit, frames);
        self.deframer.rejects.clear();
        let done = frames.pop().and_then(|f| {
            frames.clear();
            let n = self.bits.max(1) as f32;
            (self.size * self.size >= MIN_STEADY * self.square * n).then_some((f, self.total / n))
        });
        // A flag starts the count again: everything since the last one was
        // this frame, or was not one.
        if self.deframer.at_flag() || !was_in_frame {
            (self.size, self.square, self.total, self.bits) = (0.0, 0.0, 0.0, 0);
        }
        done
    }
}

/// The coherent receiver for one channel.
pub struct Coherent {
    rate_hz: f64,
    sps: f64,
    /// Input samples not yet done with: the newest measuring window, and the
    /// [`REACH`] hops before it, the middle of whose first is mixed next.
    held: Vec<Complex32>,
    hop: usize,
    fft: Arc<dyn Fft<f32>>,
    buf: Vec<Complex32>,
    /// The offset measured over each of the last windows, in Hz, and how
    /// clearly.
    seen: VecDeque<(f64, f32)>,
    /// The offset in use.
    offset_hz: f64,
    /// Phase of the mixer, turns.
    mix: f64,
    pulse: Vec<f32>,
    /// Mixed samples the matched filter still needs.
    mixed: Vec<Complex32>,
    lanes: Vec<Lane>,
    /// Where in the bit the next sample falls, in lanes.
    at: f64,
    last_lane: usize,
    scratch: Vec<Vec<bool>>,
}

impl Coherent {
    pub fn new(rate_hz: f64) -> Coherent {
        let sps = rate_hz / AIS_BIT_RATE;
        let window = (WINDOW_BITS * sps).round() as usize;
        // Padded, for lines closer together than the window alone would give.
        let n = (2 * window).next_power_of_two();
        let pulse = matched_pulse(sps);
        Coherent {
            rate_hz,
            sps,
            held: Vec::new(),
            hop: (HOP_BITS * sps).round() as usize,
            fft: FftPlanner::new().plan_fft_forward(n),
            buf: vec![Complex32::default(); n],
            seen: VecDeque::with_capacity(2 * REACH + 2),
            offset_hz: 0.0,
            mix: 0.0,
            pulse,
            mixed: Vec::new(),
            lanes: (0..LANES).map(|_| Lane::new()).collect(),
            at: 0.0,
            last_lane: usize::MAX,
            scratch: Vec::new(),
        }
    }

    /// Feed filtered channel samples; append the frames that passed.
    pub fn push(&mut self, iq: &[Complex32], out: &mut Vec<Frame>) {
        let window = (WINDOW_BITS * self.sps).round() as usize;
        self.held.extend_from_slice(iq);
        let mut pos = 0;
        let reach = REACH * self.hop;
        while pos + reach + window <= self.held.len() {
            let before = (window - self.hop) / 2;
            let seen = self.measure(pos + reach, window);
            self.seen.push_back(seen);
            if self.seen.len() > 2 * REACH + 1 {
                self.seen.pop_front();
            }
            let clearest = self.seen.iter().max_by(|a, b| a.1.total_cmp(&b.1));
            self.offset_hz = clearest.map_or(0.0, |&(hz, _)| hz);
            let step = self.offset_hz / self.rate_hz;
            for i in 0..self.hop {
                let z = self.held[pos + before + i];
                let turn = Complex32::from_polar(1.0, (-TAU * self.mix) as f32);
                self.mix = (self.mix + step).rem_euclid(1.0);
                self.mixed.push(z * turn);
            }
            self.detect(out);
            pos += self.hop;
        }
        self.held.drain(..pos);
    }

    /// The carrier offset over one window, off the two lines in the square, and
    /// how clearly they stood.
    fn measure(&mut self, pos: usize, window: usize) -> (f64, f32) {
        let n = self.buf.len();
        for (b, z) in self.buf.iter_mut().zip(&self.held[pos..pos + window]) {
            // Unit magnitude first, so one loud neighbour's edge does not
            // speak for the whole window.
            let p = z.norm_sqr();
            *b = if p > 0.0 { z * z / p } else { Complex32::default() };
        }
        self.buf[window..].fill(Complex32::default());
        self.fft.process(&mut self.buf);
        let bin = self.rate_hz / n as f64;
        let line = |hz: f64| {
            let k = (hz / bin).round() as i64;
            self.buf[k.rem_euclid(n as i64) as usize].norm_sqr()
        };
        let steps = (2.0 * MAX_OFFSET_HZ / bin) as i64;
        let score = |k: i64| {
            let hz = k as f64 * bin;
            line(hz + AIS_BIT_RATE / 2.0) + line(hz - AIS_BIT_RATE / 2.0)
        };
        let best = (-steps..=steps).max_by(|&a, &b| score(a).total_cmp(&score(b))).unwrap_or(0);
        // Between the bins, off the two beside it.
        let (l, m, r) = (score(best - 1).sqrt(), score(best).sqrt(), score(best + 1).sqrt());
        let lean = f64::from((r - l) / (2.0 * (2.0 * m - l - r)).max(1e-9)).clamp(-0.5, 0.5);
        ((best as f64 + lean) * bin / 2.0, m)
    }

    /// Matched filter, and each output sample to the lane whose bit phase it
    /// falls on.
    fn detect(&mut self, out: &mut Vec<Frame>) {
        let n = self.pulse.len();
        if self.mixed.len() < n {
            return;
        }
        let lanes = self.lanes.len() as f64;
        for w in self.mixed.windows(n) {
            // One sample a bit to every lane, exactly. The samples do not fall
            // on the lanes' grid: where there are more of them a lane takes the
            // first and leaves the rest, and where there are fewer it takes its
            // neighbour's. Either is a fraction of a bit of jitter; a bit more
            // or less would be the end of the frame.
            let lane = self.at as usize;
            self.at = (self.at + lanes / self.sps) % lanes;
            if lane == self.last_lane {
                continue;
            }
            let acc: Complex32 = w.iter().zip(&self.pulse).map(|(z, &h)| z * h).sum();
            let skipped = if self.last_lane == usize::MAX {
                0
            } else {
                (lane + self.lanes.len() - self.last_lane - 1) % self.lanes.len()
            };
            for back in (0..=skipped).rev() {
                let i = (lane + self.lanes.len() - back) % self.lanes.len();
                if let Some((bits, power)) = self.lanes[i].push(acc, &mut self.scratch) {
                    out.push(Frame { bits, power, offset_hz: self.offset_hz as f32 });
                }
            }
            self.last_lane = lane;
        }
        let keep = n - 1;
        let drop = self.mixed.len() - keep;
        self.mixed.drain(..drop);
    }
}

/// The matched filter: the pulse a GMSK signal is, to a very good
/// approximation, a train of — MSK's half cosine two bits long, smoothed by the
/// transmitter's Gaussian. Unit gain, so power out is about power in.
fn matched_pulse(sps: f64) -> Vec<f32> {
    const BT: f64 = 0.4;
    let sigma = 2f64.ln().sqrt() / (TAU * BT);
    let half = (PULSE_BITS / 2.0 * sps).floor() as i64;
    let taps: Vec<f64> = (-half..=half)
        .map(|i| {
            let t = i as f64 / sps;
            // The convolution, by a sum fine enough not to matter.
            (-40..=40)
                .map(|k| {
                    let u = f64::from(k) / 40.0;
                    let g = (t - u) / sigma;
                    (PI * u / 2.0).cos() * (-g * g / 2.0).exp()
                })
                .sum()
        })
        .collect();
    let sum: f64 = taps.iter().sum();
    taps.iter().map(|&x| (x / sum) as f32).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::demod::RxFilter;
    use crate::tx::{Noise, Payload, TxParams, modulate_bits, shift};

    const RATE: f64 = 75_000.0;

    fn report(mmsi: u32) -> Vec<bool> {
        Payload::new(168)
            .put(0, 6, 1)
            .put(8, 30, u64::from(mmsi))
            .put_signed(61, 28, 4_980_000)
            .put_signed(89, 27, 29_400_000)
            .put(116, 12, 900)
            .put(128, 9, u64::from(mmsi % 360))
            .bits()
    }

    /// How many of forty reports come through at `ebn0_db` and `offset_hz`, and
    /// how many frames came out that were none of them.
    fn heard(ebn0_db: f64, offset_hz: f64) -> (usize, usize) {
        const SHIPS: u32 = 40;
        let p = TxParams { sample_rate: RATE, amplitude: 0.1, ..TxParams::default() };
        let mut iq = vec![Complex32::default(); 8_000];
        for ship in 0..SHIPS {
            let mut slot = modulate_bits(&report(244_000_000 + ship), &p);
            shift(&mut slot, offset_hz, RATE);
            iq.extend(slot);
            // Not a whole number of bits, so every bit phase gets its turn.
            iq.extend(vec![Complex32::default(); 700 + ship as usize % 13]);
        }
        iq.extend(vec![Complex32::default(); 4_000]);
        // Energy per bit is the power times the samples in one; noise density is
        // the noise power per sample, half of it in each component.
        let per_bit = 0.01 * RATE / AIS_BIT_RATE;
        let sigma = (per_bit / 10f64.powf(ebn0_db / 10.0) / 2.0).sqrt();
        Noise::new(17).add(&mut iq, sigma as f32);

        let mut filtered = Vec::new();
        RxFilter::new(RATE).process(&iq, &mut filtered);
        let mut rx = Coherent::new(RATE);
        let mut frames = Vec::new();
        for block in filtered.chunks(1_001) {
            rx.push(block, &mut frames);
        }
        let sent: Vec<Vec<bool>> = (0..SHIPS).map(|s| report(244_000_000 + s)).collect();
        let got = sent.iter().filter(|s| frames.iter().any(|f| f.bits == **s)).count();
        let wrong = frames.iter().filter(|f| !sent.contains(&f.bits)).count();
        (got, wrong)
    }

    /// The reason this module exists (issue #565): at ten decibels per bit the
    /// discriminator decodes nothing at all, and this has to decode nearly
    /// everything, on frequency and at the edge of the offset budget.
    #[test]
    fn a_weak_ship_is_heard() {
        for offset in [0.0, 1_370.0, -4_500.0] {
            let (got, wrong) = heard(10.0, offset);
            assert!(got >= 38, "{offset} Hz off: only {got} of 40 at 10 dB");
            assert_eq!(wrong, 0);
            let (got, _) = heard(7.0, offset);
            assert!(got >= 26, "{offset} Hz off: only {got} of 40 at 7 dB");
        }
    }

    /// [`NEIGHBOUR`] is the matched pulse against itself one bit away, over
    /// itself in place.
    #[test]
    fn the_neighbour_figure_is_the_pulses_own() {
        let sps = 40usize;
        let p = matched_pulse(sps as f64);
        let at = |lag: usize| p[lag..].iter().zip(&p).map(|(a, b)| a * b).sum::<f32>();
        let measured = at(sps) / at(0);
        assert!((measured - NEIGHBOUR).abs() < 0.03, "the pulse says {measured}");
    }
}
