//! SAM-MRC: the two sidebands of a locked AM signal, combined frequency by
//! frequency in proportion to how well each one came through.
//!
//! # Why
//!
//! On HF the two paths of a skywave arrive a millisecond or so apart, and a
//! delay is a phase that turns with frequency: the channel becomes a comb that
//! drifts across the signal. A notch on the carrier makes the envelope
//! detector distort (the sidebands outgrow what is left of the carrier); a
//! notch at `fc + f` takes out the upper sideband at audio frequency `f` while
//! the lower one at `fc − f` usually still has it. Plain synchronous AM adds
//! the two with equal weight, so a notch in one costs that frequency half its
//! amplitude and the other sideband's full noise. Choosing one sideband for
//! the whole band, as the usual "SAM-U / SAM-L" switch does, trades one
//! notch for the other.
//!
//! # How
//!
//! After the carrier loop has de-rotated the signal, bin `k` of a short-time
//! spectrum carries the upper sideband as `a = X[+k]` and the lower one,
//! mirrored, as `b = conj X[−k]`. Both are the same message through different
//! channels: `a = h_u·M + n`, `b = h_l·M + n'`, with noise of equal power `N`
//! in both. The 2×2 covariance of `(a, b)`, smoothed over a quarter of a second
//! and ±2 bins, is rank one plus `N·I`: its smaller eigenvalue is the noise and
//! its principal eigenvector the maximal-ratio weights. The output is
//! `w₁*·a + w₂*·b`, with the eigenvector's free phase fixed so that `w₁ + w₂`
//! is real — on a flat channel that is `(a + b)/√2`, i.e. exactly what plain
//! SAM gives, scaled back by `1/√2` to the same level.
//!
//! # Prior art, and what is changed
//!
//! The weighted sum of the two sidebands, also per subband, is B. W. Kroeger,
//! *Coherent AM demodulator using a weighted LSB/USB sum for interference
//! mitigation*, US 7 127 008 B2 (iBiquity Digital, filed 2003-02-24, granted
//! 2006-10-24). There the weights are real, taken from each sideband's
//! estimated noise and interference, with the wanted signal assumed equally
//! strong in both; the target is adjacent-channel and IBOC interference.
//! Modified by Hans-Dieter Zucht for selective fading, where that assumption
//! fails: the signal itself differs between the sidebands in level *and*
//! phase, so the weights here are complex, from the full sideband covariance,
//! and line the two sidebands up in phase before they are added.
//!
//! # One sideband alone
//!
//! The same frames give SAM-USB and SAM-LSB for free: the output is `a` or `b`
//! instead of their combination, at the same level as plain SAM. That is the
//! answer to an interferer on one side, which the combination cannot tell
//! from signal (it assumes equal noise in both sidebands).
//!
//! # Unequal noise, and the noise filter (MRC+NR)
//!
//! The principal eigenvector is the maximal-ratio combination only while both
//! sidebands carry the same noise. On the band they rarely do: a station or a
//! data signal next door sits on one side. Where that side's noise outweighs
//! the programme, the principal axis points at the *noisier* sideband. So the
//! noise is estimated per sideband: the cross-spectrum `Sab` carries signal
//! only (the two noises are independent), and while the channel changes slower
//! than two seconds each bin follows a straight line over time,
//! `Saa = √r·|Sab| + N₁`, `Sbb = |Sab|/√r + N₂`. The programme supplies the
//! spread along the line, the intercept is the noise. A difference between
//! `N₁` and `N₂` that is small against the estimate's own scatter (σ 2 dB) is
//! shrunk to "equal" — there the old weights are optimal and stay. The weights
//! are then `w ∝ (h₁/N₁, h₂/N₂)`, with `|h|²` the signal power per side and
//! the relative phase from `Sab`; a small prior of equal signal (5 % of the
//! noise) makes a noise-only bin take the quieter side.
//!
//! # Noise per side that holds in a fade
//!
//! The line above needs the sideband ratio to hold still for two seconds. In
//! selective fading it does not: the comb moves through each bin faster, the
//! line tilts, and programme lands in the intercept (the noise came out about
//! 3 dB high on the bench, and the weights followed it). The weights therefore
//! take their noise from the identity every bin obeys at every moment,
//! `(Saa − N₁)(Sbb − N₂) = |Sab|²`, fitted by least squares over a quarter of a
//! second per bin. It assumes only that the noise holds still that long, not
//! the ratio; the programme and the fades themselves supply the spread that
//! makes `N₁` and `N₂` separable. With `N₂` fixed the residual is linear in
//! `N₁` and back, so a few alternating closed-form steps per frame, warm from
//! the frame before, solve it from running moments. `|Sab|²` is first
//! corrected for its own noise bias, `Saa·Sbb/K` with `K` the number of
//! independent averages in the covariance.
//!
//! With NR on, the combined bin goes through an Ephraim–Malah log-spectral
//! amplitude gain (decision-directed a-priori SNR, α 0.98, floor −15 dB) whose
//! noise is *measured*, not guessed from pauses: per side, `N₁ = Saa − √r·|Sab|`
//! and `N₂ = Sbb − |Sab|/√r` over 0.1 s, with `√r` from the slow line, so a
//! flickering interferer is followed at once. That is why it suits music,
//! which has no pauses for the usual noise trackers.
//! The NR keeps the fast estimate below for its noise; the weights take the
//! fitted one.
//!
//! The frame is 1024 samples at 48 kHz (47 Hz bins, 21 ms), hop a quarter of
//! it, square-root Hann in and out; the delay is one frame plus one hop.
//
// Why: HDZ 2026-11-27: "kannst du den demodulator (SAM oder AM) experimentell
//      … mit bayesian stats oder guter mathe verbessern … (rauschen, schrott)",
//      "vor allem auch für musik", then "rauschen bekämpfen, mach a, repariere
//      mrc". Bench `tools/am-qref-nachfilter-prototyp.py` (music through AM,
//      real band noise from the 49 m IQ with a one-sided interferer 16 dB over
//      the floor, flat and two-path fading, signal and noise parts tracked
//      separately): repaired MRC 14.3 → 20.2 dB (flat, CNR 30), 8.2 → 12.6 dB
//      (CNR 24); 0.2–1.4 dB below the old MRC in pure white noise. MRC+NR
//      against NR2 Medium on the same output: 23.5 vs 18.4 dB and music
//      fidelity 23.6 vs 5.9 dB (flat, CNR 30), 15.0 vs 11.6 / 8.6 vs 6.0 dB
//      (fading, CNR 24).
//
// Why: HDZ 2026-11-16, 49 m AM in deep fading: "kannst du da was an der
//      Demodulation tun?"; after the A/B on 90 s of his own IQ (5.860 MHz,
//      16.11. 01:03): "das mrc klang gut", "machst du das als Toggle-Knopf".
//      Bench (`tools/fading-pruefstand.py` in HDZ's notes, noise taken from an
//      empty stretch of the same band through the same weights, the null
//      test's bias removed): audio S/N +1.1 dB over plain SAM overall, +3.7 dB
//      in the median time-frequency cell; one sideband per frame for the whole
//      band came out 0.8 dB *below* plain SAM.

use std::collections::VecDeque;
use std::sync::Arc;

use rustfft::{Fft, FftPlanner};

use crate::Complex32;

/// Frame length at 48 kHz; scaled with the rate to keep ~47 Hz bins.
const FRAME_AT_48K: usize = 1024;
/// Smoothing of the sideband covariance to start with ([`SidebandMrc::set_tau`]
/// changes it; the menu offers 0.2, 0.5 and 1 s). Long enough to average over
/// the programme's own spectral changes, short against the fades (their
/// carrier coherence time measured 1.1 s on the bench recording).
const COV_TAU_S: f64 = 0.2;
/// Bins either side averaged into the covariance: the comb's notches are
/// hundreds of hertz wide, a bin is 47.
const COV_BINS: usize = 2;
/// The line through (|Sab|, Saa) is fitted over this long: the channel's
/// sideband ratio must hold still that long, the noise longer.
const NOISE_TAU_S: f64 = 2.0;
/// Squared coefficient of variation of |Sab| a line fit needs (CV ≈ 0.32).
const FIT_MIN_CV2: f64 = 0.1;
/// The fast noise estimate behind NR follows an interferer this quickly.
const FAST_TAU_S: f64 = 0.1;
/// A sideband noise difference this small against the estimate's scatter
/// counts as none (Bayes shrinkage of the log ratio).
const SHRINK_SIGMA_DB: f64 = 2.0;
/// Bins either side over which the log noise ratio is smoothed first.
const SHRINK_BINS: usize = 4;
/// Prior of equal signal in both sidebands, as a share of the noise.
const PRIOR_SIGNAL: f32 = 0.05;
/// The fast noise estimate never drops below this share of the slow one
/// (|Sab| over 0.1 s is biased upward by noise, so `Saa − √r·|Sab|` low).
const FAST_FLOOR: f32 = 0.3;
/// The identity fit for the weights' noise runs over this long per bin.
const HY_TAU_S: f64 = 0.25;
/// Alternating steps of the identity fit per frame, warm from the last.
const HY_STEPS: usize = 4;
/// Independent averages in the covariance per second of its time constant
/// and per frame per second (±2 bins, square-root Hann, hop a quarter): the
/// bias of |Sab|² is Saa·Sbb/K with K = this · τ · frames per second.
/// Measured on two independent noise sides (test `cross_spectrum_bias…`, and
/// 110 at τ 0.25 s, 156 frames/s on the bench).
const HY_K_PER_TAU_FPS: f64 = 2.82;
/// Decision-directed smoothing and gain floor of the NR (−15 dB).
const LSA_ALPHA: f32 = 0.98;
const LSA_FLOOR: f32 = 0.177_827_94;

/// Below this the output is cut: the carrier's own slow fading lives here.
const LOW_CUT_HZ: f64 = 70.0;
/// The carrier is taken out before the frames are cut, as plain SAM's DC
/// blocker does: left in, a steady carrier leaks from bin 0 into the bins
/// above the cut, and the overlap-add turns that into a buzz at the hop rate.
const DC_CORNER_HZ: f64 = 20.0;

/// What the combiner puts out per frequency.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// Maximal-ratio combination of both sidebands.
    Mrc,
    /// The same, then the noise filter on the combined spectrum.
    MrcNr,
    /// MRC+NR, then fading notches filled from the pattern memory
    /// ([`crate::pattern_memory`]); 0.5 s more delay.
    MrcMem,
    /// The upper sideband alone.
    Upper,
    /// The lower sideband alone.
    Lower,
}

pub struct SidebandMrc {
    pick: Pick,
    n: usize,
    hop: usize,
    win: Vec<f32>,
    /// Synthesis gain of the square-root Hann pair at this overlap.
    ola_gain: f32,
    fwd: Arc<dyn Fft<f32>>,
    inv: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    ring: Vec<Complex32>,
    pos: usize,
    since: usize,
    frame: Vec<Complex32>,
    saa: Vec<f32>,
    sbb: Vec<f32>,
    sab: Vec<Complex32>,
    saa_f: Vec<f32>,
    sbb_f: Vec<f32>,
    sab_f: Vec<Complex32>,
    alpha_f: f32,
    /// Running means for the line fit per bin: x = |Sab|, y₁ = Saa, y₂ = Sbb.
    reg: Vec<[f64; 6]>,
    alpha_reg: f64,
    /// Running moments for the identity fit per bin (A = Saa, B = Sbb,
    /// c = |Sab|² debiased): A, B, A², B², AB, A²B, AB², c, Ac, Bc; and the
    /// fitted (N₁, N₂), 0 until the first fit.
    hy: Vec<[f64; 10]>,
    hy_n: Vec<(f64, f64)>,
    alpha_hy: f64,
    frames: u64,
    /// Per bin, this frame: ln(N₁/N₂), √(N₁N₂), √r, and the bin-averaged
    /// covariances (slow and fast).
    lnq: Vec<f64>,
    gmean: Vec<f64>,
    sr: Vec<f64>,
    avg: Vec<(f32, f32, Complex32, f32, f32, Complex32)>,
    /// The NR's |G·Y|² from the frame before, per bin.
    lsa_prev: Vec<f32>,
    /// MRC+MEM only: the memory, and this frame's reliability and noise.
    mem: Option<crate::pattern_memory::PatternMemory>,
    mem_boost: f32,
    mem_rho: Vec<f32>,
    mem_noise: Vec<f32>,
    mem_out: Vec<Complex32>,
    /// The common phase each bin's pair was turned by the frame before.
    rot_prev: Vec<Complex32>,
    alpha: f32,
    tau_s: f32,
    rate: f64,
    lo_bin: usize,
    ola: Vec<f32>,
    fifo: VecDeque<f32>,
    spec: Vec<Complex32>,
    dc: Complex32,
    dc_alpha: f32,
}

impl SidebandMrc {
    pub fn new(rate: f64, pick: Pick) -> Self {
        let n =
            ((FRAME_AT_48K as f64 * rate / 48_000.0).round() as usize).next_power_of_two().max(64);
        let hop = n / 4;
        let win: Vec<f32> = (0..n)
            .map(|i| {
                (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n as f64).cos()).sqrt() as f32
            })
            .collect();
        let mut planner = FftPlanner::<f32>::new();
        let fwd = planner.plan_fft_forward(n);
        let inv = planner.plan_fft_inverse(n);
        let scratch_len = fwd.get_inplace_scratch_len().max(inv.get_inplace_scratch_len());
        let half = n / 2 + 1;
        SidebandMrc {
            pick,
            n,
            hop,
            win,
            ola_gain: 1.0 / (0.5 * n as f32 / hop as f32),
            fwd,
            inv,
            scratch: vec![Complex32::new(0.0, 0.0); scratch_len],
            ring: vec![Complex32::new(0.0, 0.0); n],
            pos: 0,
            since: 0,
            frame: vec![Complex32::new(0.0, 0.0); n],
            saa: vec![0.0; half],
            sbb: vec![0.0; half],
            sab: vec![Complex32::new(0.0, 0.0); half],
            saa_f: vec![0.0; half],
            sbb_f: vec![0.0; half],
            sab_f: vec![Complex32::new(0.0, 0.0); half],
            alpha_f: (1.0 - (-(hop as f64) / (rate * FAST_TAU_S)).exp()) as f32,
            reg: vec![[0.0; 6]; half],
            alpha_reg: 1.0 - (-(hop as f64) / (rate * NOISE_TAU_S)).exp(),
            hy: vec![[0.0; 10]; half],
            hy_n: vec![(0.0, 0.0); half],
            alpha_hy: 1.0 - (-(hop as f64) / (rate * HY_TAU_S)).exp(),
            frames: 0,
            lnq: vec![0.0; half],
            gmean: vec![0.0; half],
            sr: vec![1.0; half],
            avg: vec![
                (0.0, 0.0, Complex32::new(0.0, 0.0), 0.0, 0.0, Complex32::new(0.0, 0.0));
                half
            ],
            lsa_prev: vec![0.0; half],
            mem: None,
            mem_boost: 1.0,
            mem_rho: vec![0.0; n / 2],
            mem_noise: vec![0.0; n / 2],
            mem_out: vec![Complex32::new(0.0, 0.0); n / 2],
            rot_prev: vec![Complex32::new(1.0, 0.0); half],
            alpha: (1.0 - (-(hop as f64) / (rate * COV_TAU_S)).exp()) as f32,
            tau_s: COV_TAU_S as f32,
            rate,
            lo_bin: (LOW_CUT_HZ * n as f64 / rate).ceil() as usize,
            ola: vec![0.0; n],
            fifo: std::iter::repeat_n(0.0, hop).collect(),
            spec: vec![Complex32::new(0.0, 0.0); n / 2],
            dc: Complex32::new(0.0, 0.0),
            dc_alpha: (1.0 - (-std::f64::consts::TAU * DC_CORNER_HZ / rate).exp()) as f32,
        }
    }

    /// The covariance's averaging time in seconds; cheap when unchanged.
    pub fn set_tau(&mut self, tau_s: f32) {
        if tau_s == self.tau_s || !tau_s.is_finite() || tau_s <= 0.0 {
            return;
        }
        self.tau_s = tau_s;
        self.alpha = (1.0 - (-(self.hop as f64) / (self.rate * tau_s as f64)).exp()) as f32;
    }

    /// MRC+MEM's strength, 0–1 (1 = full); not a number reads as off, the
    /// engine's default.
    pub fn set_mem_boost(&mut self, boost: f32) {
        self.mem_boost = if boost.is_finite() { boost.clamp(0.0, 1.0) } else { 0.0 };
    }

    /// Switch between combining and one sideband; the covariance keeps
    /// running in every case, so a switch back to MRC starts settled.
    pub fn set_pick(&mut self, pick: Pick) {
        if pick != Pick::MrcMem {
            self.mem = None; // a fresh memory on the way back in
        }
        self.pick = pick;
        // A new pick starts from plain SAM's phase in every bin.
        self.rot_prev.fill(Complex32::new(1.0, 0.0));
    }

    /// One audio sample out for every de-rotated sample in, delayed by one
    /// frame plus one hop.
    pub fn process(&mut self, v: &[Complex32], out: &mut Vec<f32>) {
        for &z in v {
            self.dc += (z - self.dc) * self.dc_alpha;
            self.ring[self.pos] = z - self.dc;
            self.pos = (self.pos + 1) % self.n;
            self.since += 1;
            if self.since == self.hop {
                self.since = 0;
                self.frame();
            }
            out.push(self.fifo.pop_front().unwrap_or(0.0));
        }
    }

    fn frame(&mut self) {
        let n = self.n;
        for i in 0..n {
            self.frame[i] = self.ring[(self.pos + i) % n] * self.win[i];
        }
        self.fwd.process_with_scratch(&mut self.frame, &mut self.scratch);

        let half = n / 2;
        let (al, af) = (self.alpha, self.alpha_f);
        for k in 1..half {
            let a = self.frame[k];
            let b = self.frame[n - k].conj();
            let (pa, pb, ab) = (a.norm_sqr(), b.norm_sqr(), a * b.conj());
            self.saa[k] += al * (pa - self.saa[k]);
            self.sbb[k] += al * (pb - self.sbb[k]);
            self.sab[k] = self.sab[k] + (ab - self.sab[k]) * al;
            self.saa_f[k] += af * (pa - self.saa_f[k]);
            self.sbb_f[k] += af * (pb - self.sbb_f[k]);
            self.sab_f[k] = self.sab_f[k] + (ab - self.sab_f[k]) * af;
        }

        // Pass 1, every bin: the ±COV_BINS averages, the line fit and the
        // per-side noise. Runs in every pick, so a switch starts settled.
        // The line fit starts once the covariance has settled (three of its
        // time constants): its ramp from zero would draw a false line. Until
        // the fit has seen NOISE_TAU_S of programme, both sides get the old
        // equal-noise answer.
        // Pitfall: fitted at once, the first second steered MRC into the
        // notched sideband (bench test a_notched_sideband…, −9 dB).
        let secs = |f: u64| f as f64 * self.hop as f64 / self.rate;
        self.frames += 1;
        let start = (3.0 * self.tau_s as f64 * self.rate / self.hop as f64).ceil() as u64;
        let fitting = self.frames > start;
        let fitted = fitting && secs(self.frames - start) > NOISE_TAU_S;
        let ar = if fitting { self.alpha_reg.max(1.0 / (self.frames - start) as f64) } else { 0.0 };
        let ah = if fitting { self.alpha_hy.max(1.0 / (self.frames - start) as f64) } else { 0.0 };
        let k_eff = (HY_K_PER_TAU_FPS * self.tau_s as f64 * self.rate / self.hop as f64).max(1.0);
        for k in 1..half {
            let lo = k.saturating_sub(COV_BINS).max(1);
            let hi = (k + COV_BINS).min(half - 1);
            let m = (hi - lo + 1) as f32;
            let (mut aa, mut bb, mut ab) = (0.0f32, 0.0f32, Complex32::new(0.0, 0.0));
            let (mut fa, mut fb, mut fab) = (0.0f32, 0.0f32, Complex32::new(0.0, 0.0));
            for j in lo..=hi {
                aa += self.saa[j];
                bb += self.sbb[j];
                ab += self.sab[j];
                fa += self.saa_f[j];
                fb += self.sbb_f[j];
                fab += self.sab_f[j];
            }
            self.avg[k] = (aa / m, bb / m, ab / m, fa / m, fb / m, fab / m);
            let (aa, bb, ab) =
                (aa as f64 / m as f64, bb as f64 / m as f64, ab.norm() as f64 / m as f64);
            let r = &mut self.reg[k];
            for (i, v) in [ab, ab * ab, aa, ab * aa, bb, ab * bb].into_iter().enumerate() {
                r[i] += ar * (v - r[i]);
            }
            let (ex, exx) = (r[0], r[1]);
            let vx = (exx - ex * ex).max(0.0);
            // A fit needs the programme's spread, not the noise's: below a
            // coefficient of variation of about 0.3 the slope is noise.
            let ok = fitted && vx > FIT_MIN_CV2 * ex * ex && vx > 0.0;
            // Without spread along the line (a steady tone, silence) there is
            // no fit; then both sides get the old answer, the smaller
            // eigenvalue, which assumes equal noise and is safe in a fade.
            // Pitfall: "Saa − |Sab|" as fallback counts a faded side's
            // partner as noise and steers into the notch.
            let fit = |ey: f64, exy: f64| -> (f64, f64) {
                let slope = ((exy - ex * ey) / vx).max(1e-3);
                ((ey - slope * ex).clamp(1e-3 * ey + 1e-30, ey.max(1e-30)), slope)
            };
            let (n1, s1, n2, s2) = if ok {
                let (n1, s1) = fit(r[2], r[3]);
                let (n2, s2) = fit(r[4], r[5]);
                (n1, s1, n2, s2)
            } else {
                let (ya, yb) = (r[2], r[4]);
                let disc = ((ya - yb) * (ya - yb) + 4.0 * ex * ex).sqrt();
                let lmin = (0.5 * (ya + yb - disc)).max(1e-3 * (ya + yb) + 1e-30);
                (lmin, 1.0, lmin, 1.0)
            };
            self.lnq[k] = (n1 / n2).ln();
            self.gmean[k] = (n1 * n2).sqrt();
            self.sr[k] = (s1 / s2).clamp(1e-2, 1e2).sqrt();
            // The identity fit for the weights: (Saa − N₁)(Sbb − N₂) = |Sab|²
            // in least squares over HY_TAU_S. Until the line fit has settled
            // it hands on the line's (equal-noise) answer, as the weights had.
            // Why: HDZ 2026-12-01: "hast du noch etwas für die effektstärke zu
            //      bieten?". Bench tools/am-hebel-pruefstand.py: with true
            //      noise per side MRC+NR would reach 20.3 dB S/N and 8.4 dB
            //      timbre fidelity in selective fading (today 16.4 / 3.4): the
            //      noise estimate is the largest lever. These weights beat
            //      the line's in all six cases, timbre +0.5…+5.9 dB, S/N +5.7 dB
            //      at CNR 12; minimum statistics failed (music has no pauses).
            // Pitfall: |Sab|² carries a noise bias Saa·Sbb/K; left in, a
            //      noise-only bin reads as signal and both N come out low.
            let cb = (ab * ab - aa * bb / k_eff).max(0.0);
            let h = &mut self.hy[k];
            for (i, v) in [
                aa,
                bb,
                aa * aa,
                bb * bb,
                aa * bb,
                aa * aa * bb,
                aa * bb * bb,
                cb,
                aa * cb,
                bb * cb,
            ]
            .into_iter()
            .enumerate()
            {
                h[i] += ah * (v - h[i]);
            }
            // Pitfall: a steady tone has no spread, the identity then holds on
            //      a whole hyperbola of (N₁, N₂) and the steps drift into the
            //      notch (test a_notched_sideband…, −13 dB). Same guard as the
            //      line: only where |Sab| spreads (`ok`), else the line's answer.
            self.hy_n[k] = if ok {
                let [ea, eb, eaa, ebb, eab, eaab, eabb, ec, eac, ebc] = *h;
                let (mut m1, mut m2) = self.hy_n[k];
                if m1 <= 0.0 || m2 <= 0.0 {
                    (m1, m2) = (n1, n2);
                }
                for _ in 0..HY_STEPS {
                    // N₁ = Σ y(A·y − c) / Σ y², y = B − N₂; then the mirror.
                    let num = eabb - 2.0 * m2 * eab + m2 * m2 * ea - (ebc - m2 * ec);
                    let den = ebb - 2.0 * m2 * eb + m2 * m2;
                    m1 = (num / den.max(1e-30)).clamp(1e-3 * ea + 1e-30, ea.max(1e-30));
                    let num = eaab - 2.0 * m1 * eab + m1 * m1 * eb - (eac - m1 * ec);
                    let den = eaa - 2.0 * m1 * ea + m1 * m1;
                    m2 = (num / den.max(1e-30)).clamp(1e-3 * eb + 1e-30, eb.max(1e-30));
                }
                (m1, m2)
            } else {
                (n1, n2)
            };
        }

        let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
        self.spec.iter_mut().for_each(|z| *z = Complex32::new(0.0, 0.0));
        // One sideband alone: `a` (or `b`) is half the amplitude of plain
        // SAM's `a + b` on a flat channel, and so is the combination below
        // after its 1/√2, so all three come out at plain SAM's level.
        let combine = matches!(self.pick, Pick::Mrc | Pick::MrcNr | Pick::MrcMem);
        let nr = matches!(self.pick, Pick::MrcNr | Pick::MrcMem);
        self.mem_rho.iter_mut().for_each(|v| *v = 0.0);
        self.mem_noise.iter_mut().for_each(|v| *v = 1e-30);
        if !combine {
            let upper = self.pick == Pick::Upper;
            for k in self.lo_bin.max(1)..half {
                self.spec[k] = if upper { self.frame[k] } else { self.frame[n - k].conj() };
            }
        }
        let s2 = (SHRINK_SIGMA_DB * std::f64::consts::LN_10 / 10.0).powi(2);
        for k in self.lo_bin.max(1)..half {
            if !combine {
                break;
            }
            // Pass 2: shrink the noise ratio towards "equal", then weight.
            let lo = k.saturating_sub(SHRINK_BINS).max(1);
            let hi = (k + SHRINK_BINS).min(half - 1);
            let l = self.lnq[lo..=hi].iter().sum::<f64>() / (hi - lo + 1) as f64;
            let ls = l * l * l / (l * l + s2);
            let g = self.gmean[k];
            // The line's noise, shrunk: the NR's fast estimate is floored on it.
            let (r1, r2) = ((g * (ls / 2.0).exp()) as f32, (g * (-ls / 2.0).exp()) as f32);
            let (n1, n2) = (self.hy_n[k].0 as f32, self.hy_n[k].1 as f32);
            let (aa, bb, ab, fa, fb, fab) = self.avg[k];
            let d = PRIOR_SIGNAL * n1.min(n2);
            let pu = (aa - n1).max(0.0) + d;
            let pl = (bb - n2).max(0.0) + d;
            let abn = ab.norm();
            let ph = if abn > 1e-30 { ab / abn } else { Complex32::new(1.0, 0.0) };
            let mut w1 = ph * (pu.sqrt() / n1.max(1e-30));
            let mut w2 = Complex32::new(pl.sqrt() / n2.max(1e-30), 0.0);
            let nrm = (w1.norm_sqr() + w2.norm_sqr()).sqrt();
            if nrm > 1e-20 && nrm.is_finite() {
                w1 /= nrm;
                w2 /= nrm;
                // The pair's common phase: half-way between the two sidebands
                // (w2 is real, w1 carries their difference Δ), on a flat
                // channel 0 — plain SAM's — and turned by π where that keeps
                // the bin's phase from the frame before. Independent of the
                // weights' ratio, so it holds still where the sidebands stand
                // opposite.
                // Why: HDZ 2026-12-02: "der Klang klingt etwas metallen",
                //      "drehst du die Phase des rechten und linken Kanals
                //      richtig um?" Making w1 + w2 real, as before, is
                //      undefined at Δ = 180° (w1 + w2 → 0): the phase was
                //      drawn from the noise, jumped frame to frame and the
                //      overlap-add cancelled — 0.43 of the tone's power
                //      instead of 0.5 (test a_turned_sideband…), and in
                //      fading Δ sweeps through 180° all the time.
                let half_d = 0.5 * w1.arg();
                let mut rot = Complex32::new(half_d.cos(), -half_d.sin());
                if (rot * self.rot_prev[k].conj()).re < 0.0 {
                    rot = -rot;
                }
                self.rot_prev[k] = rot;
                w1 *= rot;
                w2 *= rot;
            } else {
                w1 = Complex32::new(inv_sqrt2, 0.0);
                w2 = Complex32::new(inv_sqrt2, 0.0);
                // The fallback is unrotated: the next good frame follows on
                // from it, not from a sign left over from before.
                self.rot_prev[k] = Complex32::new(1.0, 0.0);
            }
            let a = self.frame[k];
            let b = self.frame[n - k].conj();
            let mut y = (w1.conj() * a + w2.conj() * b) * inv_sqrt2;
            if nr {
                let sr = self.sr[k] as f32;
                let fx = fab.norm();
                // Why: HDZ 2026-12-01 listening test: the NR on the fitted noise
                //      (bench: +1.6 dB timbre in fading, −3.8 dB S/N on a flat
                //      channel) lost to this one; "minimale verbesserung".
                let n1f = (fa - sr * fx).max(FAST_FLOOR * r1);
                let n2f = (fb - fx / sr).max(FAST_FLOOR * r2);
                // The 1/√2 above scales the noise power by one half too.
                let nz = (0.5 * (w1.norm_sqr() * n1f + w2.norm_sqr() * n2f)).max(1e-30);
                let (gain, xi) = lsa_gain(y.norm_sqr(), nz, &mut self.lsa_prev[k]);
                y *= gain;
                self.mem_rho[k] = xi / (1.0 + xi);
                self.mem_noise[k] = nz;
            } else {
                self.lsa_prev[k] = y.norm_sqr();
            }
            self.spec[k] = y;
        }
        if self.pick == Pick::MrcMem {
            let mem = self.mem.get_or_insert_with(|| {
                crate::pattern_memory::PatternMemory::new(n, self.hop, self.rate, self.lo_bin)
            });
            mem.set_boost(self.mem_boost);
            mem.push(&self.spec, &self.mem_rho, &self.mem_noise, &mut self.mem_out);
            self.spec.copy_from_slice(&self.mem_out);
        }

        // A real signal whose positive half is the combined spectrum.
        self.frame.iter_mut().for_each(|z| *z = Complex32::new(0.0, 0.0));
        for k in 1..half {
            self.frame[k] = self.spec[k];
            self.frame[n - k] = self.spec[k].conj();
        }
        self.inv.process_with_scratch(&mut self.frame, &mut self.scratch);
        let scale = self.ola_gain / n as f32;
        for i in 0..n {
            self.ola[i] += self.frame[i].re * self.win[i] * scale;
        }
        self.fifo.extend(self.ola.drain(..self.hop));
        self.ola.extend(std::iter::repeat_n(0.0, self.hop));
    }
}

/// Ephraim–Malah log-spectral amplitude gain for one bin, decision-directed:
/// `prev` holds |G·Y|² of the frame before and is updated. Returns the gain
/// and the a-priori SNR ξ.
fn lsa_gain(y2: f32, noise: f32, prev: &mut f32) -> (f32, f32) {
    // In f64: with the noise floored near 1e-30 an f32 quotient overflows to
    // infinity, and the gain below then turns NaN.
    let gam = y2 as f64 / noise as f64;
    let xi = (LSA_ALPHA as f64 * (*prev as f64 / noise as f64)
        + (1.0 - LSA_ALPHA as f64) * (gam - 1.0).max(0.0))
    .max(1e-3);
    let v = xi * gam / (1.0 + xi);
    let g = (xi / (1.0 + xi) * (0.5 * e1(v)).exp()).clamp(LSA_FLOOR as f64, 1.0) as f32;
    *prev = g * g * y2;
    (g, xi as f32)
}

/// Exponential integral E₁(x), x > 0: the series below 1, Abramowitz–Stegun
/// 5.1.56 above (error < 5·10⁻⁵ relative).
fn e1(x: f64) -> f64 {
    let x = x.max(1e-12);
    if x < 1.0 {
        let (mut s, mut term) = (0.0, 1.0);
        for k in 1..30 {
            term *= -x / k as f64;
            s += term / k as f64;
        }
        -std::f64::consts::EULER_GAMMA - x.ln() - s
    } else {
        (-x).exp() / x * (x * x + 2.334_733 * x + 0.250_621) / (x * x + 3.330_657 * x + 1.681_534)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: f64 = 48_000.0;

    /// A tone at `f` as DSB around a locked carrier, with the upper and lower
    /// sideband scaled by `gu`, `gl`, plus noise of the same power in both.
    fn dsb(f: f64, gu: f32, gl: f32, noise: f32, len: usize, seed: u64) -> Vec<Complex32> {
        let mut s = seed;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s as f64 / u64::MAX as f64 - 0.5) as f32 * 3.464 // unit variance
        };
        (0..len)
            .map(|i| {
                let ph = std::f64::consts::TAU * f * i as f64 / RATE;
                let u = Complex32::new(ph.cos() as f32, ph.sin() as f32) * (0.5 * gu);
                let l = Complex32::new(ph.cos() as f32, -(ph.sin() as f32)) * (0.5 * gl);
                Complex32::new(1.0, 0.0) + u + l + Complex32::new(rnd(), rnd()) * noise
            })
            .collect()
    }

    fn tone_and_rest(x: &[f32], f: f64) -> (f64, f64) {
        // Project onto the tone, everything else is the rest.
        let (mut c, mut s) = (0.0f64, 0.0f64);
        for (i, &v) in x.iter().enumerate() {
            let ph = std::f64::consts::TAU * f * i as f64 / RATE;
            c += v as f64 * ph.cos();
            s += v as f64 * ph.sin();
        }
        let n = x.len() as f64;
        let amp2 = 4.0 * (c * c + s * s) / (n * n);
        let total: f64 = x.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / n;
        (amp2 / 2.0, (total - amp2 / 2.0).max(0.0))
    }

    fn run(x: &[Complex32]) -> Vec<f32> {
        run_pick(x, Pick::Mrc)
    }

    fn run_pick(x: &[Complex32], pick: Pick) -> Vec<f32> {
        run_from(x, pick, 1.0) // let the covariance settle
    }

    /// The output from `skip_s` on; the per-side noise needs ~3 s (covariance
    /// settled, then two seconds of line fit).
    fn run_from(x: &[Complex32], pick: Pick, skip_s: f64) -> Vec<f32> {
        let mut m = SidebandMrc::new(RATE, pick);
        let mut out = Vec::new();
        m.process(x, &mut out);
        out[(skip_s * RATE) as usize..].to_vec()
    }

    #[test]
    fn a_flat_channel_gives_what_plain_sam_gives() {
        let x = dsb(1000.0, 1.0, 1.0, 0.0, 3 * RATE as usize, 1);
        let y = run(&x);
        let (tone, rest) = tone_and_rest(&y, 1000.0);
        // Plain SAM: Re{v} − carrier = cos(ωt), power 0.5.
        assert!((tone - 0.5).abs() < 0.03, "tone power {tone}");
        assert!(rest < 1e-3 * tone, "residue {rest}");
    }

    /// The sidebands are lined up in phase before they are added: with the
    /// upper one turned against the lower (selective phase in a fade), plain
    /// SAM loses level — at 180° all of it — and MRC keeps the full tone.
    // Why: HDZ 2026-12-02: "wenn du rekombinierst, drehst du die Phase des
    //      rechten und linken Kanals richtig um?"
    #[test]
    fn a_turned_sideband_is_turned_back() {
        for deg in [90.0f64, 180.0] {
            let rot = Complex32::new(deg.to_radians().cos() as f32, deg.to_radians().sin() as f32);
            let f = 1200.0;
            let x: Vec<Complex32> = (0..3 * RATE as usize)
                .map(|i| {
                    let ph = std::f64::consts::TAU * f * i as f64 / RATE;
                    let u = Complex32::new(ph.cos() as f32, ph.sin() as f32) * 0.5 * rot;
                    let l = Complex32::new(ph.cos() as f32, -(ph.sin() as f32)) * 0.5;
                    Complex32::new(1.0, 0.0) + u + l
                })
                .collect();
            let y = run(&x);
            let (tone, _) = tone_and_rest(&y, f);
            let sam: Vec<f32> = x[RATE as usize..].iter().map(|z| z.re - 1.0).collect();
            let (t_sam, _) = tone_and_rest(&sam, f);
            assert!((tone - 0.5).abs() < 0.03, "{deg}°: MRC tone power {tone}");
            assert!(t_sam < 0.55 * tone, "{deg}°: plain SAM {t_sam} against MRC {tone}");
            eprintln!("{deg}°: MRC {tone:.3}, plain SAM {t_sam:.3}");
        }
    }

    #[test]
    fn a_notched_sideband_is_carried_by_the_other() {
        // Upper sideband 30 dB down at the tone: plain SAM keeps about half the
        // amplitude and both noises; MRC leans on the lower sideband.
        let x = dsb(1500.0, 0.03, 1.0, 0.05, 4 * RATE as usize, 7);
        let y = run(&x);
        let (t_mrc, n_mrc) = tone_and_rest(&y, 1500.0);
        let sam: Vec<f32> = x[RATE as usize..].iter().map(|z| z.re - 1.0).collect();
        let (t_sam, n_sam) = tone_and_rest(&sam, 1500.0);
        // Compare in the tone's neighbourhood only: the wideband noise is the
        // same white floor for both, so the ratio over the whole band shows it.
        let gain_db = 10.0 * ((t_mrc / n_mrc) / (t_sam / n_sam)).log10();
        assert!(gain_db > 1.5, "MRC over SAM {gain_db:.2} dB");
    }

    #[test]
    fn one_sideband_alone_keeps_plain_sams_level_and_drops_the_other() {
        // An AM tone at 1 kHz in both sidebands, and an interferer at 2 kHz in
        // the upper one only.
        let len = 3 * RATE as usize;
        let x: Vec<Complex32> = (0..len)
            .map(|i| {
                let t = i as f64 / RATE;
                let m = std::f64::consts::TAU * 1000.0 * t;
                let q = std::f64::consts::TAU * 2000.0 * t;
                Complex32::new(1.0 + m.cos() as f32, 0.0)
                    + Complex32::new(q.cos() as f32, q.sin() as f32) * 0.5
            })
            .collect();
        for (pick, hears_interferer) in [(Pick::Upper, true), (Pick::Lower, false)] {
            let y = run_pick(&x, pick);
            let (tone, _) = tone_and_rest(&y, 1000.0);
            let (q, _) = tone_and_rest(&y, 2000.0);
            // Plain SAM gives the AM tone as cos(ωt), power 0.5; so does one
            // sideband alone.
            assert!((tone - 0.5).abs() < 0.03, "{pick:?}: tone {tone}");
            if hears_interferer {
                assert!(q > 0.1, "{pick:?}: interferer {q}");
            } else {
                assert!(q < 1e-4 * tone, "{pick:?}: interferer {q}");
            }
        }
    }

    #[test]
    fn one_sample_out_per_sample_in() {
        let mut m = SidebandMrc::new(RATE, Pick::Mrc);
        let mut out = Vec::new();
        for len in [1usize, 255, 256, 1000, 4097] {
            let before = out.len();
            m.process(&vec![Complex32::new(1.0, 0.0); len], &mut out);
            assert_eq!(out.len() - before, len);
        }
    }

    /// AM tone at `f`, white noise `noise` in both sidebands, and extra noise
    /// `extra` in the upper sideband only (positive frequencies 200..4000 Hz).
    fn dsb_one_sided(f: f64, noise: f32, extra: f32, len: usize, seed: u64) -> Vec<Complex32> {
        let mut x = dsb(f, 1.0, 1.0, noise, len, seed);
        let mut s = seed ^ 0x9e37_79b9;
        let mut rnd = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s as f64 / u64::MAX as f64 - 0.5) as f32 * 3.464
        };
        let mut planner = FftPlanner::<f32>::new();
        let mut e: Vec<Complex32> = (0..len).map(|_| Complex32::new(rnd(), rnd())).collect();
        planner.plan_fft_forward(len).process(&mut e);
        for (i, z) in e.iter_mut().enumerate() {
            let fr = i as f64 * RATE / len as f64;
            if !(200.0..4000.0).contains(&fr) {
                *z = Complex32::new(0.0, 0.0);
            }
        }
        planner.plan_fft_inverse(len).process(&mut e);
        let sc = extra / (len as f32).sqrt() * (RATE as f32 / 3800.0).sqrt();
        x.iter_mut().zip(e).for_each(|(v, z)| *v += z * sc);
        x
    }

    #[test]
    fn noise_on_one_side_is_weighted_out() {
        // The upper sideband carries 20 dB more noise in 200..4000 Hz: plain
        // SAM takes half of it, the repaired MRC leans on the lower side.
        let len = 8 * RATE as usize;
        let x = dsb_one_sided(1000.0, 0.01, 0.1, len, 3);
        let y = run_from(&x, Pick::Mrc, 4.0);
        let (t_mrc, n_mrc) = tone_and_rest(&y, 1000.0);
        let sam: Vec<f32> = x[4 * RATE as usize..].iter().map(|z| z.re - 1.0).collect();
        let (t_sam, n_sam) = tone_and_rest(&sam, 1000.0);
        let gain_db = 10.0 * ((t_mrc / n_mrc) / (t_sam / n_sam)).log10();
        assert!(gain_db > 6.0, "MRC over SAM with one-sided noise {gain_db:.2} dB");
    }

    #[test]
    fn nr_lowers_the_noise_and_keeps_the_tone() {
        let len = 8 * RATE as usize;
        let x = dsb(700.0, 0.3, 0.3, 0.02, len, 11);
        let (t0, n0) = tone_and_rest(&run_from(&x, Pick::Mrc, 4.0), 700.0);
        let (t1, n1) = tone_and_rest(&run_from(&x, Pick::MrcNr, 4.0), 700.0);
        let tone_db = 10.0 * (t1 / t0).log10();
        let noise_db = 10.0 * (n0 / n1).log10();
        assert!(tone_db.abs() < 1.5, "tone changed by {tone_db:.2} dB");
        assert!(noise_db > 6.0, "noise lowered by only {noise_db:.2} dB");
    }

    #[test]
    fn cross_spectrum_bias_matches_the_constant() {
        // Noise alone: X[+k] and X[−k] are independent, so the true
        // cross-spectrum is 0 and E|Ŝab|² = Saa·Sbb/K.
        let len = 6 * RATE as usize;
        let x = dsb(1000.0, 0.0, 0.0, 0.1, len, 5);
        let mut m = SidebandMrc::new(RATE, Pick::Mrc);
        let mut out = Vec::new();
        let (mut num, mut den) = (0.0f64, 0.0f64);
        for chunk in x.chunks(m.hop) {
            m.process(chunk, &mut out);
            if out.len() > 2 * RATE as usize {
                for k in 20..400 {
                    let (aa, bb, ab, ..) = m.avg[k];
                    num += (aa as f64) * (bb as f64);
                    den += ab.norm_sqr() as f64;
                }
            }
        }
        let k_meas = num / den;
        let k_const = HY_K_PER_TAU_FPS * m.tau_s as f64 * RATE / m.hop as f64;
        let off_db = 10.0 * (k_meas / k_const).log10();
        assert!(off_db.abs() < 1.5, "K measured {k_meas:.1}, constant {k_const:.1}");
    }

    #[test]
    fn e1_matches_known_values() {
        for (x, want) in
            [(0.1, 1.822_923_9), (0.5, 0.559_773_6), (1.0, 0.219_383_9), (2.0, 0.048_900_5)]
        {
            assert!((e1(x) - want).abs() < 2e-4 * want.max(0.1), "E1({x}) = {}", e1(x));
        }
    }
}
