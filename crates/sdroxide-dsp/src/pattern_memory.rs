//! Pattern memory for SAM (MRC+MEM): fading notches in music filled from the
//! moments around them that sounded alike.
//!
//! # Why
//!
//! The combiner and its noise filter work frame by frame. Where both sidebands
//! fade together — the comb symmetric about the carrier, or the whole band
//! going down for a few hundred milliseconds — there is nothing left in that
//! frame to combine. Music, though, is redundant over seconds: a held chord, a
//! partial at a fixed multiple of its fundamental, a bar that repeats. What a
//! fade takes out for 100–300 ms is mostly present just before and just after.
//! The noise filter (and HDZ's SK post-filter) remember per *frequency*; this
//! remembers whole *patterns* — 2.5 s back and 0.5 s ahead.
//!
//! # How
//!
//! Every frame of the combined spectrum goes into a ring with its denoised
//! magnitude `A`, its reliability `ρ = ξ/(1+ξ)` (the noise filter's a-priori
//! SNR) and the observed phase. The frame that leaves, 0.5 s late, is the
//! target `τ`:
//!
//! 1. **Look-alikes.** Each frame is summarised in 24 log-spaced bands (log
//!    energy, mean reliability). The distance from `τ` to every frame in the
//!    window is a mean squared log difference *weighted by both frames'
//!    reliability*: a band lost in the fade does not count, so the frames
//!    found are those that match what did come through (non-local means /
//!    REPET-SIM, Rafii & Pardo 2012). Eight are taken, at least three frames
//!    apart, past and future alike.
//! 2. **Prior.** Per bin, the reliability- and similarity-weighted mean of
//!    their magnitudes `μ`, and how much the memory has to say there, `π`.
//! 3. **Channel, not music.** A fade is the channel and smooth over hundreds
//!    of hertz; a note that stops is the music and sits on its own partials.
//!    So the fade depth is the log ratio of observed to remembered power,
//!    averaged over ±6 bins (±280 Hz) and weighted by `μ²`: one stopped note
//!    among others barely moves it, a fade moves all of them.
//! 4. **Fill.** Where there is a fade, the magnitude moves from the observation
//!    towards the memory: the reliable part of the observation is equalised by
//!    the fade (at most twice `μ`), the unreliable part replaced by `μ`. No
//!    fade, no change: the output is MRC+NR's. A fill decays like a
//!    reverberation (τ 0.15 s × strength), and a filled frame never holds
//!    more energy than the last good frame would still hold, decaying. How
//!    much is filled follows the memory's confidence (how close the best match
//!    is): music finds near-twins, speech does not and is spared on its own.
//!    Bins as steady as a hum line or a carrier are not filled at all.
//! 5. **Continuation, not freeze.** When most of the band goes, the fill is
//!    not the look-alikes' average (that stands still, "a synth with a bad
//!    loop") but a continuation: the memory finds a moment at least 0.3 s
//!    back that sounded like the last good frame before the gap, and plays
//!    what came after it, frame by frame — the beat goes on, nothing loops.
//! 6. **Phase.** The fill takes its phase *evolution* from its source frame
//!    (each partial at its own frequency, not the bin centre), with identity
//!    phase locking (Laroche & Dolson 1999): a spectral peak advances by its
//!    instantaneous frequency, the bins around it keep their phase offsets
//!    from the source, so a partial stays one partial. Observation and fill
//!    are mixed as complex numbers by their weights — no switching between
//!    observed and continued phase, which made half-filled bins flutter
//!    ("metallisch", HDZ 2026-11-28).
//
// Why: HDZ 2026-11-27: "es müsste doch möglich sein, dass ein musikstück wie
//      2-3 sek gut durchgehen, genug information hat um das fading
//      auszugleichen und zu reparieren, seis mit einer art bayes oder
//      granularsynthese … wir bräuchten ein 'musterspeicher' der etwas
//      langfristigere längere info bereithält"; "0.5 sek sind gut vertretbar,
//      entwickle was schönes dazu".
// Invariant: no fade detected → output equals the MRC+NR frame (delayed).

use crate::Complex32;

/// Look-ahead: the frame repaired is this late.
const AHEAD_S: f64 = 0.5;
/// How far back the memory reaches.
const BACK_S: f64 = 2.5;
/// Bands of the frame summary, log-spaced between these edges.
const BANDS: usize = 24;
const BAND_LO_HZ: f64 = 100.0;
const BAND_HI_HZ: f64 = 5000.0;
/// Look-alikes per frame at strength 1 (4 + 4·strength, at most K_MAX), and
/// their least spacing in frames.
const K: usize = 8;
const K_MAX: usize = 16;
const SPACING: usize = 3;
/// A band takes part in the comparison only where both frames are at least
/// this reliable: a faded band compared with anything is noise.
const BAND_RHO: f32 = 0.3;
/// Distance assumed for bands without evidence, and its weight (in bands):
/// with little overlap the match shrinks towards "unknown".
const D_PRIOR: f32 = 1.0;
const D_PRIOR_W: f32 = 1.0;
/// Penalties: an unreliable candidate frame, and distance in time (per s).
const PEN_UNRELIABLE: f32 = 3.0;
const PEN_PER_S: f32 = 0.3;
/// Bins either side over which the fade is judged (channel = smooth).
const FADE_BINS: usize = 6;
/// A fill decays like a reverberation: exp(−t/τ), τ this × strength. Tone
/// energy does not stand still (HDZ 2026-11-28: "der nachhall muss einen
/// schnelleren zerfall haben, sonst wirkt es unphysikalisch").
const DECAY_S: f64 = 0.15;
/// Confidence of the memory: exp(−d/D_CONF) of the best match's mean squared
/// log band difference. Music finds near-twins (d ≈ 0.05–0.2), speech does
/// not (d ≈ 0.5–2), so speech is filled little on its own.
const D_CONF: f32 = 0.4;
/// A bin whose level stays this constant (squared coefficient of variation
/// over STAT_TAU_S) is a hum line or a carrier: the memory leaves it alone,
/// it would only make it ring (HDZ: "der hum resoniert … besonders").
const STAT_TAU_S: f64 = 1.5;
const STAT_CV2: f32 = 0.05;
/// A frame with at least this mean band reliability counts as good; below it
/// a gap begins and the fill becomes a continuation.
const FRAME_RELIABLE: f32 = 0.5;
/// The continuation's source lies at least this far before the last good
/// frame (a beat or so: shorter would loop a sustained tone).
const MIN_PERIOD_S: f64 = 0.3;
/// A gap is continued from the last good frame only this long.
const MAX_GAP_S: f64 = 1.0;
/// Share of the continuation in the fill magnitude (rest: look-alike mean).
const SEQ_SHARE: f32 = 0.7;

struct Frame {
    y: Vec<Complex32>,
    a: Vec<f32>,
    rho: Vec<f32>,
    noise: Vec<f32>,
    feat: [f32; BANDS],
    rel: [f32; BANDS],
    relmean: f32,
    energy: f32,
}

pub(crate) struct PatternMemory {
    ring: Vec<Frame>,
    count: usize,
    ahead: usize,
    back: usize,
    band_of: Vec<Option<usize>>,
    /// Per bin: bin-centre phase advance per hop, the phase put out, and how
    /// many frames the bin has been filled.
    omega: Vec<f32>,
    phase: Vec<f32>,
    /// The continuation: (source frame, last good frame) while in a gap.
    anchor: Option<(usize, usize)>,
    /// The anchor match's mean squared log band difference.
    anchor_d: f32,
    /// Running mean of |A| and |A|² per bin (stationarity).
    m1: Vec<f32>,
    m2: Vec<f32>,
    alpha_stat: f32,
    decay: f32,
    mags: Vec<f32>,
    last_good: Option<usize>,
    min_period: usize,
    max_gap: usize,
    held: Vec<u32>,
    fps: f32,
    /// Strength 0–1 (`set_boost`): 0 rests, 1 full; scales the fill depth,
    /// the decay time and the number of look-alikes (4 + 4·strength).
    boost: f32,
    lo_bin: usize,
    // scratch
    mu: Vec<f32>,
    pi: Vec<f32>,
    cand: Vec<(f32, usize, f32)>,
    fillmu: Vec<f32>,
    peaks: Vec<usize>,
    owner: Vec<usize>,
}

impl PatternMemory {
    /// `half` bins (n/2), FFT size `n`, `hop`, sample `rate`; bins below
    /// `lo_bin` are left alone.
    pub(crate) fn new(n: usize, hop: usize, rate: f64, lo_bin: usize) -> Self {
        let half = n / 2;
        let fps = rate / hop as f64;
        let ahead = (AHEAD_S * fps).round() as usize;
        let back = (BACK_S * fps).round() as usize;
        let cap = ahead + back + 1;
        let band_of = (0..half)
            .map(|k| {
                let f = k as f64 * rate / n as f64;
                (f >= BAND_LO_HZ && f < BAND_HI_HZ).then(|| {
                    let x = (f / BAND_LO_HZ).ln() / (BAND_HI_HZ / BAND_LO_HZ).ln();
                    ((x * BANDS as f64) as usize).min(BANDS - 1)
                })
            })
            .collect();
        let frame = || Frame {
            y: vec![Complex32::new(0.0, 0.0); half],
            a: vec![0.0; half],
            rho: vec![0.0; half],
            noise: vec![0.0; half],
            feat: [0.0; BANDS],
            rel: [0.0; BANDS],
            relmean: 0.0,
            energy: 0.0,
        };
        PatternMemory {
            ring: (0..cap).map(|_| frame()).collect(),
            count: 0,
            ahead,
            back,
            band_of,
            omega: (0..half)
                .map(|k| (std::f64::consts::TAU * k as f64 * hop as f64 / n as f64) as f32)
                .collect(),
            phase: vec![0.0; half],
            anchor: None,
            anchor_d: f32::INFINITY,
            m1: vec![0.0; half],
            m2: vec![0.0; half],
            alpha_stat: (1.0 - (-1.0 / (STAT_TAU_S * fps)).exp()) as f32,
            mags: vec![0.0; half],
            last_good: None,
            min_period: (MIN_PERIOD_S * fps).round() as usize,
            max_gap: (MAX_GAP_S * fps).round() as usize,
            held: vec![0; half],
            decay: (DECAY_S * fps) as f32,
            fps: fps as f32,
            boost: 1.0,
            lo_bin: lo_bin.max(1),
            mu: vec![0.0; half],
            pi: vec![0.0; half],
            cand: Vec::with_capacity(cap),
            fillmu: vec![0.0; half],
            peaks: Vec::with_capacity(half / 2),
            owner: (0..half).collect(),
        }
    }

    /// Strength 0–1; 1 is full.
    // Why 0–1: HDZ 2026-11-28: "die menge muss man gut begrenzen können …
    //      wertebereich regler 0..1.0".
    pub(crate) fn set_boost(&mut self, b: f32) {
        self.boost = b.clamp(0.0, 1.0);
    }

    /// The delay this adds, in frames.
    #[cfg(test)]
    pub(crate) fn ahead_frames(&self) -> usize {
        self.ahead
    }

    /// Store this frame (`y` combined and denoised spectrum, `rho` its
    /// reliability, `noise` its noise power per bin) and write the repaired
    /// frame from `ahead` frames ago into `out` (silence until the memory has
    /// that frame).
    pub(crate) fn push(
        &mut self,
        y: &[Complex32],
        rho: &[f32],
        noise: &[f32],
        out: &mut [Complex32],
    ) {
        let cap = self.ring.len();
        let half = y.len();
        {
            let f = &mut self.ring[self.count % cap];
            f.y.copy_from_slice(y);
            f.rho.copy_from_slice(rho);
            f.noise.copy_from_slice(noise);
            let mut e = [0.0f32; BANDS];
            let mut r = [0.0f32; BANDS];
            let mut c = [0u32; BANDS];
            for k in 0..half {
                f.a[k] = y[k].norm();
                if let Some(b) = self.band_of[k] {
                    e[b] += f.a[k] * f.a[k];
                    r[b] += rho[k];
                    c[b] += 1;
                }
            }
            for b in 0..BANDS {
                f.feat[b] = (e[b] + 1e-20).ln();
                f.rel[b] = if c[b] > 0 { r[b] / c[b] as f32 } else { 0.0 };
            }
            f.relmean = f.rel.iter().sum::<f32>() / BANDS as f32;
            f.energy = f.a[self.lo_bin..].iter().map(|v| v * v).sum();
            for k in self.lo_bin..half {
                let v = f.a[k];
                self.m1[k] += self.alpha_stat * (v - self.m1[k]);
                self.m2[k] += self.alpha_stat * (v * v - self.m2[k]);
            }
        }
        self.count += 1;
        out.iter_mut().for_each(|z| *z = Complex32::new(0.0, 0.0));
        if self.count <= self.ahead {
            return;
        }
        let t = self.count - 1;
        let tau = t - self.ahead;
        self.repair(tau, t, out);
    }

    fn repair(&mut self, tau: usize, newest: usize, out: &mut [Complex32]) {
        let cap = self.ring.len();
        let first = tau.saturating_sub(self.back);
        let target = &self.ring[tau % cap];

        // 1. look-alikes, weighted by both frames' reliability per band
        self.cand.clear();
        for j in first..=newest {
            if j == tau {
                continue;
            }
            let f = &self.ring[j % cap];
            let (mut num, mut den) = (0.0f32, 0.0f32);
            for b in 0..BANDS {
                if target.rel[b] < BAND_RHO || f.rel[b] < BAND_RHO {
                    continue;
                }
                let w = target.rel[b] * f.rel[b];
                let d = target.feat[b] - f.feat[b];
                num += w * d * d;
                den += w;
            }
            // A whole-band fade leaves no band to compare: then the nearest
            // reliable frames, before and after, win.
            let d = (num + D_PRIOR * D_PRIOR_W) / (den + D_PRIOR_W)
                + PEN_UNRELIABLE * (1.0 - f.relmean)
                + PEN_PER_S * j.abs_diff(tau) as f32 / self.fps;
            let raw = if den > 0.0 { num / den } else { f32::INFINITY };
            self.cand.push((d, j, raw));
        }
        self.cand.sort_by(|a, b| a.0.total_cmp(&b.0));
        let k_eff = ((4.0 + 4.0 * self.boost).round() as usize).clamp(2, K_MAX);
        let _ = K;
        let mut picked: [(f32, usize); K_MAX] = [(0.0, 0); K_MAX];
        let mut np = 0;
        let best_raw = self.cand.first().map_or(f32::INFINITY, |c| c.2);
        for &(d, j, _) in &self.cand {
            if picked[..np].iter().all(|&(_, p)| p.abs_diff(j) >= SPACING) {
                picked[np] = (d, j);
                np += 1;
                if np == k_eff {
                    break;
                }
            }
        }

        // 2. prior per bin
        let half = out.len();
        let scale = picked.first().map_or(1.0, |p| p.0.max(0.05)) * 2.0;
        let mut wsum = 0.0f32;
        self.mu.iter_mut().for_each(|v| *v = 0.0);
        self.pi.iter_mut().for_each(|v| *v = 0.0);
        for &(d, j) in &picked[..np] {
            let w = (-d / scale).exp();
            wsum += w;
            let f = &self.ring[j % cap];
            for k in self.lo_bin..half {
                let wr = w * f.rho[k];
                self.mu[k] += wr * f.a[k];
                self.pi[k] += wr;
            }
        }
        for k in self.lo_bin..half {
            if self.pi[k] > 1e-9 {
                self.mu[k] /= self.pi[k];
            }
            self.pi[k] = if wsum > 0.0 { self.pi[k] / wsum } else { 0.0 };
        }

        // 3. the fill's source: in a gap a continuation, else the best match
        if target.relmean >= FRAME_RELIABLE {
            self.anchor = None;
            self.last_good = Some(tau);
        } else if self.anchor.is_none()
            && let Some(l) = self.last_good.filter(|&l| tau - l <= self.max_gap)
            && l >= first + self.min_period
        {
            let lf = &self.ring[l % cap];
            let mut best = (f32::INFINITY, None);
            for j in first..=(l - self.min_period) {
                let f = &self.ring[j % cap];
                if f.relmean < FRAME_RELIABLE {
                    continue;
                }
                let (mut num, mut den) = (0.0f32, 0.0f32);
                for b in 0..BANDS {
                    let w = lf.rel[b] * f.rel[b];
                    let d = lf.feat[b] - f.feat[b];
                    num += w * d * d;
                    den += w;
                }
                if den > 0.0 && num / den < best.0 {
                    best = (num / den, Some(j));
                }
            }
            if let Some(j) = best.1 {
                self.anchor = Some((j, l));
                self.anchor_d = best.0;
            }
        }
        let seq = self.anchor.and_then(|(j, l)| {
            let s = j + (tau - l);
            (s > first && s < tau && self.ring[s % cap].relmean >= FRAME_RELIABLE).then_some(s)
        });
        let src = seq.or_else(|| (np > 0 && picked[0].1 > first).then_some(picked[0].1));
        let conf = (-(if seq.is_some() { self.anchor_d } else { best_raw }) / D_CONF).exp();
        let decay = self.decay * self.boost.max(0.25);

        // 4. fill magnitude, its peaks and their regions (for phase locking)
        for k in self.lo_bin..half {
            self.fillmu[k] = match seq {
                Some(s) => SEQ_SHARE * self.ring[s % cap].a[k] + (1.0 - SEQ_SHARE) * self.mu[k],
                None => self.mu[k],
            };
        }
        self.peaks.clear();
        let fm = &self.fillmu;
        let mx = fm[self.lo_bin..half].iter().cloned().fold(0.0f32, f32::max);
        for k in (self.lo_bin + 2)..half.saturating_sub(2) {
            let v = fm[k];
            if v > 1e-3 * mx && v >= fm[k - 1] && v >= fm[k + 1] && v >= fm[k - 2] && v >= fm[k + 2]
            {
                self.peaks.push(k);
            }
        }
        if self.peaks.is_empty() {
            for k in 0..half {
                self.owner[k] = k;
            }
        } else {
            let (p0, pl) = (self.peaks[0], *self.peaks.last().unwrap());
            for k in 0..=p0 {
                self.owner[k] = p0;
            }
            for w in self.peaks.windows(2) {
                let (p, q) = (w[0], w[1]);
                let m = (p..=q).min_by(|&x, &y| fm[x].total_cmp(&fm[y])).unwrap_or(p);
                for k in p..m {
                    self.owner[k] = p;
                }
                for k in m..=q {
                    self.owner[k] = q;
                }
            }
            for k in pl..half {
                self.owner[k] = pl;
            }
        }
        // phase of the fill: from the source's evolution, locked to its peaks
        let srcs = src.map(|s| (&self.ring[s % cap], &self.ring[(s + cap - 1) % cap]));
        let arg = |z: Complex32| z.im.atan2(z.re);
        let mut peak_psi = vec![0.0f32; 0];
        if let Some((sf, sp)) = srcs {
            peak_psi = self
                .peaks
                .iter()
                .map(|&p| {
                    let om = self.omega[p] + wrap(arg(sf.y[p]) - arg(sp.y[p]) - self.omega[p]);
                    wrap(self.phase[p] + om)
                })
                .collect();
        }

        // 5. fade per bin from the smooth log ratio, then mix
        for k in self.lo_bin..half {
            let lo = k.saturating_sub(FADE_BINS).max(self.lo_bin);
            let hi = (k + FADE_BINS).min(half - 1);
            let (mut num, mut den) = (0.0f32, 0.0f32);
            for j in lo..=hi {
                let m2 = self.mu[j] * self.mu[j];
                if m2 <= target.noise[j] {
                    continue; // the memory knows nothing above the noise here
                }
                let ratio = (target.a[j] * target.a[j] + target.noise[j] * 0.1) / m2;
                num += m2 * ratio.ln().clamp(-7.0, 0.0);
                den += m2;
            }
            let g = if den > 0.0 { (0.5 * num / den).exp() } else { 1.0 }; // amplitude
            let b = self.boost;
            let pik = match seq {
                Some(s) => self.pi[k].max(self.ring[s % cap].rho[k]),
                None => self.pi[k],
            };
            let m1 = self.m1[k];
            let stationary = m1 > 0.0 && self.m2[k] / (m1 * m1) - 1.0 < STAT_CV2;
            let free = if stationary { 0.0 } else { 1.0 };
            let mut phi = ((1.0 - g) * pik * b * conf).min(1.0) * free;
            if phi > 0.3 {
                self.held[k] += 1;
            } else {
                self.held[k] = 0;
            }
            phi *= (-(self.held[k] as f32) / decay).exp();

            let a = target.a[k];
            let rho = target.rho[k];
            let fmk = self.fillmu[k];
            let eq = if g > 0.05 { (a / g).min(2.0 * fmk.max(a)) } else { fmk };
            let fill = (rho * eq + (1.0 - rho) * fmk).max(a);
            let mag = (1.0 - phi) * a + phi * fill;

            let psi = match srcs {
                Some((sf, _)) if !self.peaks.is_empty() => {
                    let o = self.owner[k];
                    let i = self.peaks.binary_search(&o).unwrap_or(0);
                    wrap(peak_psi[i] + arg(sf.y[k]) - arg(sf.y[o]))
                }
                _ => wrap(self.phase[k] + self.omega[k]),
            };
            // Mixed as complex numbers by weight: no flip between phases.
            let zo = target.y[k] * (1.0 - phi);
            let zf = Complex32::new(psi.cos(), psi.sin()) * (fill * phi);
            let z = zo + zf;
            let th = if z.norm() > 1e-12 * (mag + 1e-30) { arg(z) } else { psi };
            self.phase[k] = th;
            self.mags[k] = mag;
        }

        // Energy budget: a filled frame never holds more than what the last
        // good frame would still hold, decaying — or what was observed.
        let e_obs: f32 = target.a[self.lo_bin..half].iter().map(|v| v * v).sum();
        let e_ref = self.last_good.map_or(0.0, |l| {
            self.ring[l % cap].energy * (-2.0 * (tau.saturating_sub(l)) as f32 / decay).exp()
        });
        let e_out: f32 = self.mags[self.lo_bin..half].iter().map(|v| v * v).sum();
        let allowed = (e_obs.max(e_ref) - e_obs).max(0.0);
        let added = e_out - e_obs;
        let squeeze = if added > allowed && added > 0.0 { allowed / added } else { 1.0 };
        for k in self.lo_bin..half {
            let a = target.a[k];
            let mut m = self.mags[k];
            if squeeze < 1.0 && m > a {
                m = (a * a + (m * m - a * a) * squeeze).sqrt();
            }
            let th = self.phase[k];
            out[k] = Complex32::new(m * th.cos(), m * th.sin());
        }
    }
}

fn wrap(x: f32) -> f32 {
    let t = std::f32::consts::TAU;
    x - t * ((x + std::f32::consts::PI) / t).floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    const N: usize = 1024;
    const HOP: usize = 256;
    const RATE: f64 = 48_000.0;

    fn frame_of(level: f32, k0: usize) -> Vec<Complex32> {
        let mut y = vec![Complex32::new(0.0, 0.0); N / 2];
        for h in 1..6 {
            y[k0 * h] = Complex32::new(level / h as f32, 0.0);
        }
        y
    }

    #[test]
    fn no_fade_leaves_the_frame_as_it_was() {
        let mut m = PatternMemory::new(N, HOP, RATE, 2);
        let mut out = vec![Complex32::new(0.0, 0.0); N / 2];
        let rho = vec![0.9; N / 2];
        let noise = vec![1e-6; N / 2];
        for _ in 0..(m.ahead_frames() + 200) {
            m.push(&frame_of(1.0, 20), &rho, &noise, &mut out);
        }
        for h in 1..6 {
            let want = 1.0 / h as f32;
            assert!(
                (out[20 * h].norm() - want).abs() < 0.02 * want,
                "partial {h}: {}",
                out[20 * h].norm()
            );
        }
    }

    #[test]
    fn a_short_fade_is_filled_from_around_it() {
        let mut m = PatternMemory::new(N, HOP, RATE, 2);
        let mut out = vec![Complex32::new(0.0, 0.0); N / 2];
        let noise = vec![1e-4; N / 2];
        let fade = 300..340; // ~0.2 s
        let ahead = m.ahead_frames();
        let mut seen = Vec::new();
        for t in 0..(ahead + 500) {
            let faded = fade.contains(&t);
            let y = frame_of(if faded { 0.01 } else { 1.0 }, 20);
            let rho = vec![if faded { 0.02 } else { 0.95 }; N / 2];
            m.push(&y, &rho, &noise, &mut out);
            if t >= ahead {
                seen.push((t - ahead, out[20].norm()));
            }
        }
        let inside: Vec<f32> = seen.iter().filter(|(t, _)| fade.contains(t)).map(|x| x.1).collect();
        // The fill decays like a reverberation: strong at first, then less,
        // but far above the faded 0.01 throughout most of the gap.
        let early = inside[..8].iter().sum::<f32>() / 8.0;
        let late = inside[inside.len() - 8..].iter().sum::<f32>() / 8.0;
        assert!(early > 0.6, "fill at the start of the gap {early:.3} of 1");
        assert!(late < early, "fill should decay: early {early:.3}, late {late:.3}");
        assert!(late > 0.05, "fill gone too soon: {late:.3}");
    }
}
