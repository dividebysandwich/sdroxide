//! Burst finder: where in the window something transmitted, and when.
//!
//! The window is read as a spectrogram — one FFT per millisecond, about 1 kHz a
//! bin — and every cell that stands far enough above the noise in its own bin
//! belongs to a burst. Cells that touch in time or frequency are one burst.
//!
//! # Why a spectrogram and not a power gate
//!
//! A power gate over the window, which is what rtl_433's own pulse detector
//! amounts to, measures a burst against the noise of the *whole* window. A
//! sensor 5 kHz wide that stands 10 dB above the floor of its own bins is about
//! 7 dB below the floor of a 250 kHz window and never opens the gate. In a
//! spectrogram it is measured against the noise of the bins it occupies, so the
//! window can be as wide as the receiver delivers without costing sensitivity.
//!
//! # The noise
//!
//! Each bin tracks its own floor slowly, and only while nothing is in it. On top
//! of that every frame is corrected for a *broadband* rise: the median across the
//! window of how far each bin stands above its floor. A strong transmitter close
//! by lifts the whole window — by splatter or by overloading the receiver — and
//! measured against the quiet floor, every bin of the window would turn into a
//! burst for as long as it is on. On a 433.92 MHz capture that was the
//! difference between 31 bursts in twenty seconds and 1 225.
//!
//! # Weak bursts: hysteresis
//!
//! A cell has to clear the threshold to *start* a burst, but once one has,
//! cells down to [`WEAK_DROP_DB`] below it still belong to it — its skirts and
//! its weaker pulses. And a burst none of whose cells clears the threshold is
//! still taken when it is *large*: at least [`WEAK_MIN_CELLS`] connected cells
//! over at least [`WEAK_MIN_FRAMES`] frames. A smoothed noise cell clears
//! 4 dB about once in a million; a connected patch of thirty of them over ten
//! milliseconds does not happen. That is where a sensor a few dB too weak for
//! any one cell is found anyway: by its extent.
//!
//! # Smoothing
//!
//! The power is averaged over 3 frames × 5 bins before it is compared. A single
//! cell of noise clears median + 8 dB about 1.3 % of the time, which at a
//! thousand frames of a thousand bins a second is thousands of false cells; the
//! mean of fifteen practically never does.

use std::sync::Arc;

use rustfft::{Fft, FftPlanner};
use sdroxide_dsp::Complex32 as C32;

/// Smoothing, frames × bins. See the module notes.
const SMOOTH_FRAMES: usize = 3;
const SMOOTH_BINS: usize = 5;
/// Bins of gap still bridged inside one burst (frequency).
const BRIDGE_BINS: usize = 3;
/// Silence that ends a burst, ms. Long enough to hold the gaps between the
/// pulses of an OOK frame and between its repeats, which rtl_433 wants to see
/// together; short enough that two sensors a second apart stay two bursts.
const GAP_MS: f64 = 10.0;
/// Widest a burst can be and still be one transmitter: wireless M-Bus mode T
/// runs ±50 kHz, the widest thing on these bands. Two simultaneous signals
/// further apart than this are two bursts; the two tones of one FSK sender,
/// which appear as two separate stripes, are one.
const FSK_SPAN_HZ: f64 = 120_000.0;
/// How fast a bin's floor follows, per frame, while nothing is in it.
const FLOOR_ALPHA: f32 = 0.002;
/// Below this broadband rise (dB) the window counts as quiet and the floor
/// follows it at the full rate.
const RISE_QUIET_DB: f32 = 3.0;
/// Frames before the floor is trusted. Nothing is reported before.
const WARMUP_FRAMES: u64 = 200;
/// How far under the threshold a cell still counts (hysteresis), dB.
pub const WEAK_DROP_DB: f32 = 5.0;
/// Never under this, whatever the threshold: below it single noise cells
/// stop being rare.
const WEAK_FLOOR_DB: f32 = 4.0;
/// A burst with no cell over the threshold needs this many cells …
const WEAK_MIN_CELLS: u32 = 30;
/// … spread over at least this many frames (ms) …
const WEAK_MIN_FRAMES: u64 = 10;
/// … and filling at least this share of (the bins it touched × its frames). A
/// carrier, or the two tones of an FSK sender, fills its own bins for most of
/// its length; noise cells that happen to clear the floor are scattered, and
/// bridged together they make a large, thin patch (six of them in five
/// seconds of pure noise at a 4 dB floor, before this).
const WEAK_MIN_FILL: f64 = 0.3;
/// Usable part of the window, as a fraction of the rate (the anti-alias filter
/// eats the edges).
const USABLE: f64 = 0.75;

/// A burst the finder has closed.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    /// First and one-past-last sample of the window stream it occupies.
    pub start: u64,
    pub end: u64,
    /// Offset of its power-weighted middle from the window centre, Hz.
    pub offset_hz: f64,
    /// Occupied width, Hz.
    pub width_hz: f64,
    /// Peak S/N in its own bins, dB.
    pub snr_db: f32,
    /// Largest broadband rise of the window while it was on, dB.
    pub rise_db: f32,
    /// Closed because it ran past `max_len`, not because it ended.
    pub truncated: bool,
    /// No cell of it cleared the threshold: found by its extent (see the
    /// module notes on hysteresis).
    pub weak: bool,
}

struct Active {
    lo: usize,
    hi: usize,
    first_frame: u64,
    last_hit: u64,
    cells: u32,
    /// Cells over the full threshold.
    strong: u32,
    /// The bins it has touched.
    bins: std::collections::BTreeSet<usize>,
    peak_snr: f32,
    sum_w: f64,
    sum_fw: f64,
    rise: f32,
}

pub struct Finder {
    rate_hz: f64,
    nfft: usize,
    fft: Arc<dyn Fft<f32>>,
    win: Vec<f32>,
    scratch: Vec<C32>,
    inbuf: Vec<C32>,
    /// Samples consumed into frames so far.
    pos: u64,
    frame: u64,
    /// The last `SMOOTH_FRAMES` power frames, ring.
    hist: Vec<Vec<f32>>,
    smooth_db: Vec<f32>,
    floor_db: Vec<f32>,
    over: Vec<bool>,
    /// Over the threshold itself, not just the hysteresis floor.
    strong: Vec<bool>,
    lo_bin: usize,
    hi_bin: usize,
    threshold_db: f32,
    gap_frames: u64,
    max_frames: u64,
    active: Vec<Active>,
    /// Patches of cells over the hysteresis floor, tracked apart from the
    /// strong bursts so these keep exactly the extent they had without it.
    active_weak: Vec<Active>,
    out: Vec<Found>,
}

impl Finder {
    /// `max_len_s`: longest burst held whole; longer ones are closed there and
    /// marked truncated.
    pub fn new(rate_hz: f64, threshold_db: f32, max_len_s: f64) -> Finder {
        // About 1 kHz a bin and a millisecond a frame at any rate.
        let nfft = ((rate_hz / 1000.0).round() as usize).next_power_of_two().clamp(64, 8192);
        let fft = FftPlanner::<f32>::new().plan_fft_forward(nfft);
        let win: Vec<f32> = (0..nfft)
            .map(|i| {
                let x = std::f32::consts::TAU * i as f32 / (nfft - 1) as f32;
                0.5 - 0.5 * x.cos()
            })
            .collect();
        let half = (nfft as f64 * USABLE / 2.0) as usize;
        let frame_s = nfft as f64 / rate_hz;
        Finder {
            rate_hz,
            nfft,
            fft,
            win,
            scratch: vec![C32::default(); nfft],
            inbuf: Vec::with_capacity(nfft),
            pos: 0,
            frame: 0,
            hist: vec![vec![0.0; nfft]; SMOOTH_FRAMES],
            smooth_db: vec![0.0; nfft],
            floor_db: vec![0.0; nfft],
            over: vec![false; nfft],
            strong: vec![false; nfft],
            lo_bin: nfft / 2 - half,
            hi_bin: nfft / 2 + half,
            threshold_db,
            gap_frames: ((GAP_MS / 1000.0) / frame_s).ceil().max(1.0) as u64,
            max_frames: (max_len_s / frame_s) as u64,
            active: Vec::new(),
            active_weak: Vec::new(),
            out: Vec::new(),
        }
    }

    pub fn set_threshold_db(&mut self, db: f32) {
        self.threshold_db = db;
    }

    pub fn bin_hz(&self) -> f64 {
        self.rate_hz / self.nfft as f64
    }

    /// Feed window IQ; returns the bursts that closed.
    pub fn push(&mut self, iq: &[C32]) -> Vec<Found> {
        let mut i = 0;
        while i < iq.len() {
            let take = (self.nfft - self.inbuf.len()).min(iq.len() - i);
            self.inbuf.extend_from_slice(&iq[i..i + take]);
            i += take;
            if self.inbuf.len() == self.nfft {
                self.frame_once();
                self.inbuf.clear();
                self.pos += self.nfft as u64;
            }
        }
        std::mem::take(&mut self.out)
    }

    fn frame_once(&mut self) {
        let n = self.nfft;
        for (k, (s, w)) in self.inbuf.iter().zip(&self.win).enumerate() {
            self.scratch[k] = s * *w;
        }
        self.fft.process(&mut self.scratch);
        // fftshift into the ring slot: bin n/2 is the window centre.
        let slot = (self.frame % SMOOTH_FRAMES as u64) as usize;
        {
            let h = &mut self.hist[slot];
            for (k, v) in h.iter_mut().enumerate() {
                *v = self.scratch[(k + n / 2) % n].norm_sqr();
            }
        }
        // 3 frames × 5 bins.
        let half = SMOOTH_BINS / 2;
        for k in 0..n {
            let a = k.saturating_sub(half);
            let b = (k + half).min(n - 1);
            let mut sum = 0.0f32;
            for h in &self.hist {
                sum += h[a..=b].iter().sum::<f32>();
            }
            let cnt = (SMOOTH_FRAMES * (b - a + 1)) as f32;
            self.smooth_db[k] = 10.0 * (sum / cnt + 1e-30).log10();
        }
        // Warm-up: the smoothing ring starts as zeros, so the first frames read
        // low; the floor is the plain mean of the frames after the ring has
        // filled, and only then starts to track slowly. Seeding it from the
        // first frame left it ~5 dB low and turned single noisy bins into
        // bursts for the next second.
        if self.frame < WARMUP_FRAMES {
            if self.frame >= SMOOTH_FRAMES as u64 {
                let k_n = (self.frame - SMOOTH_FRAMES as u64) as f32;
                for k in 0..n {
                    let f = &mut self.floor_db[k];
                    *f = if k_n == 0.0 {
                        self.smooth_db[k]
                    } else {
                        (*f * k_n + self.smooth_db[k]) / (k_n + 1.0)
                    };
                }
            }
            self.frame += 1;
            return;
        }

        // Broadband rise: median over the usable bins of (power − floor).
        let mut diffs: Vec<f32> =
            (self.lo_bin..self.hi_bin).map(|k| self.smooth_db[k] - self.floor_db[k]).collect();
        let mid = diffs.len() / 2;
        let rise = if diffs.is_empty() {
            0.0
        } else {
            *diffs.select_nth_unstable_by(mid, |a, b| a.total_cmp(b)).1
        }
        .max(0.0);

        let weak_db = (self.threshold_db - WEAK_DROP_DB).max(WEAK_FLOOR_DB).min(self.threshold_db);
        for k in 0..n {
            let snr = self.smooth_db[k] - self.floor_db[k] - rise;
            let in_use = k >= self.lo_bin && k < self.hi_bin;
            self.strong[k] = in_use && snr > self.threshold_db;
            self.over[k] = in_use && snr > weak_db;
            if !self.over[k] {
                // Learn the floor only from bins nothing is in. While the whole
                // window is up (rise past RISE_QUIET_DB) it barely moves: a
                // strong neighbour must not teach it upward, and following
                // `smooth − rise` instead would let the floor wander off — the
                // rise absorbs any offset, so a floor 25 dB low still detects
                // fine but reports a 25 dB rise over a quiet band (first Rust
                // pass over the 433.92 MHz capture). Slowly still, so that a
                // receiver whose noise really did go up (more gain) is caught up
                // with in a minute rather than never.
                let a = if rise < RISE_QUIET_DB { FLOOR_ALPHA } else { FLOOR_ALPHA / 20.0 };
                self.floor_db[k] += a * (self.smooth_db[k] - self.floor_db[k]);
            }
        }

        // Strong bursts exactly as without hysteresis; then the weak patches.
        let strong = self.strong.clone();
        let mut active = std::mem::take(&mut self.active);
        self.collect(rise, &strong, &mut active, false);
        self.active = active;
        let over = self.over.clone();
        let mut weak = std::mem::take(&mut self.active_weak);
        self.collect(rise, &over, &mut weak, true);
        self.active_weak = weak;
        self.frame += 1;
    }

    /// Runs of flagged bins this frame, joined to the open bursts.
    fn collect(&mut self, rise: f32, mask: &[bool], active: &mut Vec<Active>, weak_pass: bool) {
        let f = self.frame;
        let bin_hz = self.bin_hz();
        let center_bin = self.nfft / 2;

        // Runs with small gaps bridged.
        let mut runs: Vec<(usize, usize)> = Vec::new();
        let mut k = self.lo_bin;
        while k < self.hi_bin {
            if !mask[k] {
                k += 1;
                continue;
            }
            let start = k;
            let mut end = k;
            let mut j = k + 1;
            while j < self.hi_bin && j <= end + BRIDGE_BINS + 1 {
                if mask[j] {
                    end = j;
                }
                j += 1;
            }
            runs.push((start, end));
            k = end + 1;
        }

        let fsk_bins = (FSK_SPAN_HZ / bin_hz) as usize;
        for (lo, hi) in runs {
            // Overlapping (with the bridge) an open burst, or close enough to be
            // the other tone of one.
            let hit =
                active.iter().position(|a| lo <= a.hi + BRIDGE_BINS && hi + BRIDGE_BINS >= a.lo);
            let hit = hit.or_else(|| {
                active.iter().position(|a| {
                    f <= a.last_hit + self.gap_frames && hi.max(a.hi) - lo.min(a.lo) <= fsk_bins
                })
            });
            let a = match hit {
                Some(i) => &mut active[i],
                None => {
                    active.push(Active {
                        lo,
                        hi,
                        first_frame: f,
                        last_hit: f,
                        cells: 0,
                        strong: 0,
                        bins: std::collections::BTreeSet::new(),
                        peak_snr: 0.0,
                        sum_w: 0.0,
                        sum_fw: 0.0,
                        rise: 0.0,
                    });
                    active.last_mut().unwrap()
                }
            };
            a.lo = a.lo.min(lo);
            a.hi = a.hi.max(hi);
            a.last_hit = f;
            a.rise = a.rise.max(rise);
            for (b, _) in mask.iter().enumerate().take(hi + 1).skip(lo).filter(|(_, on)| **on) {
                let snr = self.smooth_db[b] - self.floor_db[b] - rise;
                a.cells += 1;
                a.bins.insert(b);
                if self.strong[b] {
                    a.strong += 1;
                }
                a.peak_snr = a.peak_snr.max(snr);
                let w = 10f64.powf(f64::from(snr) / 10.0);
                a.sum_w += w;
                a.sum_fw += w * (b as f64 - center_bin as f64) * bin_hz;
            }
        }

        // Close what has gone quiet, or run too long.
        let frame_len = self.nfft as u64;
        let mut i = 0;
        while i < active.len() {
            let a = &active[i];
            let quiet = f > a.last_hit + self.gap_frames;
            let too_long = f - a.first_frame >= self.max_frames;
            if quiet || too_long {
                let a = active.swap_remove(i);
                // One frame of smoothing reaches back; a burst needs two frames
                // and four cells to be more than a noise cell that got through.
                let frames = a.last_hit - a.first_frame + 1;
                let fill = f64::from(a.cells) / (a.bins.len().max(1) as f64 * frames as f64);
                let strong = !weak_pass && a.cells >= 4 && a.last_hit > a.first_frame;
                // A patch that touched a strong cell is a strong burst's skirt,
                // already reported by the strong pass.
                let weak = weak_pass
                    && a.strong == 0
                    && a.cells >= WEAK_MIN_CELLS
                    && frames > WEAK_MIN_FRAMES
                    && fill >= WEAK_MIN_FILL;
                if strong || weak {
                    let lag = (SMOOTH_FRAMES as u64 / 2) * frame_len;
                    let start = (a.first_frame * frame_len).saturating_sub(lag);
                    let end = (a.last_hit + 1) * frame_len;
                    self.out.push(Found {
                        start,
                        end,
                        offset_hz: if a.sum_w > 0.0 { a.sum_fw / a.sum_w } else { 0.0 },
                        width_hz: (a.hi - a.lo + 1) as f64 * bin_hz,
                        snr_db: a.peak_snr,
                        rise_db: a.rise,
                        truncated: too_long && !quiet,
                        weak,
                    });
                }
            } else {
                i += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic noise without a dependency.
    fn noise(n: usize, amp: f32, seed: &mut u64) -> Vec<C32> {
        let mut next = || {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            (*seed >> 11) as f32 / (1u64 << 53) as f32 - 0.5
        };
        (0..n).map(|_| C32::new(next() * amp, next() * amp)).collect()
    }

    fn tone(x: &mut [C32], rate: f64, f: f64, amp: f32, from: usize, to: usize) {
        for (i, s) in x.iter_mut().enumerate().take(to).skip(from) {
            let ph = std::f64::consts::TAU * f * i as f64 / rate;
            *s += C32::new((ph.cos() as f32) * amp, (ph.sin() as f32) * amp);
        }
    }

    #[test]
    fn a_narrow_burst_is_found_where_a_window_gate_would_miss_it() {
        let rate = 1_000_000.0;
        let mut seed = 0x9e37_79b9_7f4a_7c15;
        let mut x = noise(1_000_000, 0.1, &mut seed);
        // A carrier at +123 kHz, 40 ms long, whose power is a tenth of the
        // window's noise power: −10 dB against the window, far above the noise
        // of its own bin.
        let noise_p = 2.0 * (0.1f32 * 0.1) / 12.0;
        let amp = (noise_p * 0.1).sqrt();
        tone(&mut x, rate, 123_000.0, amp, 500_000, 540_000);
        let mut f = Finder::new(rate, 10.0, 2.0);
        let mut got = Vec::new();
        for chunk in x.chunks(4096) {
            got.extend(f.push(chunk));
        }
        assert_eq!(got.len(), 1, "{got:?}");
        let b = &got[0];
        assert!((b.offset_hz - 123_000.0).abs() < 2_000.0, "{b:?}");
        let len_ms = (b.end - b.start) as f64 / rate * 1e3;
        assert!((38.0..46.0).contains(&len_ms), "{len_ms}");
    }

    #[test]
    fn a_burst_under_the_threshold_is_found_by_its_extent() {
        let rate = 1_000_000.0;
        let mut seed = 0x1234_5678_9abc_def1;
        let mut x = noise(1_000_000, 0.1, &mut seed);
        // A quarter of the power of the burst above: about 6 dB less, under
        // the 10 dB threshold in every cell, 40 ms long.
        let noise_p = 2.0 * (0.1f32 * 0.1) / 12.0;
        let amp = (noise_p * 0.025).sqrt();
        tone(&mut x, rate, -210_000.0, amp, 400_000, 440_000);
        let mut f = Finder::new(rate, 10.0, 2.0);
        let got: Vec<Found> = x.chunks(4096).flat_map(|c| f.push(c)).collect();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].weak, "{:?}", got[0]);
        assert!((got[0].offset_hz + 210_000.0).abs() < 2_000.0, "{:?}", got[0]);
    }

    #[test]
    fn noise_alone_gives_nothing_at_the_lowest_threshold() {
        let rate = 1_000_000.0;
        let mut seed = 77;
        let x = noise(5_000_000, 0.2, &mut seed);
        let (lo, _) = sdroxide_types::RTL433_BURST_SNR_RANGE_DB;
        let mut f = Finder::new(rate, f32::from(lo), 2.0);
        let got: Vec<Found> = x.chunks(4096).flat_map(|c| f.push(c)).collect();
        assert!(got.is_empty(), "{} false bursts: {:?}", got.len(), got.first());
    }

    #[test]
    fn noise_alone_gives_nothing() {
        let rate = 250_000.0;
        let mut seed = 42;
        let x = noise(2_500_000, 0.2, &mut seed);
        let mut f = Finder::new(rate, 10.0, 2.0);
        let n: usize = x.chunks(1000).map(|c| f.push(c).len()).sum();
        assert_eq!(n, 0);
    }

    #[test]
    fn the_two_tones_of_fsk_are_one_burst() {
        let rate = 1_000_000.0;
        let mut seed = 7;
        let mut x = noise(600_000, 0.05, &mut seed);
        // Alternating ±40 kHz every millisecond for 30 ms.
        for ms in 0..30 {
            let f = if ms % 2 == 0 { 40_000.0 } else { -40_000.0 };
            let a = 400_000 + ms * 1000;
            tone(&mut x, rate, f, 0.05, a, a + 1000);
        }
        let mut f = Finder::new(rate, 10.0, 2.0);
        let got: Vec<Found> = x.chunks(4096).flat_map(|c| f.push(c)).collect();
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].width_hz > 70_000.0, "{:?}", got[0]);
    }

    #[test]
    fn a_broadband_rise_is_not_a_burst() {
        let rate = 1_000_000.0;
        let mut seed = 3;
        let mut x = noise(800_000, 0.05, &mut seed);
        // The whole window's noise goes up 10 dB for 100 ms.
        let loud = noise(100_000, 0.05 * 10f32.sqrt(), &mut seed);
        x[500_000..600_000].copy_from_slice(&loud);
        let mut f = Finder::new(rate, 10.0, 2.0);
        let got: Vec<Found> = x.chunks(4096).flat_map(|c| f.push(c)).collect();
        assert!(got.len() <= 1, "{} bursts from a rise: {got:?}", got.len());
    }
}
