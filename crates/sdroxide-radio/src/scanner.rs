//! The arithmetic behind a frequency scan: where to put the front end, and what
//! in the resulting spectrum counts as a busy channel.
//!
//! Kept apart from the engine's state machine because this is the part with
//! answers that can be checked. The state machine decides *when* to look; these
//! decide *where*, and whether what came back was a signal.

/// Fraction of the device span either side of the centre that a sweep trusts.
/// The outer edges are in the anti-alias filter's roll-off, where a real signal
/// reads low and might be missed.
const USABLE_HALF: f64 = 0.4;
/// How far the front end moves between slices, as a fraction of the span. Less
/// than twice [`USABLE_HALF`], so consecutive slices overlap rather than merely
/// touching — a signal exactly on a seam is then seen twice instead of not at
/// all.
const SLICE_STRIDE: f64 = 0.7;
/// Bins either side of DC ignored when hunting for peaks. A zero-IF front end
/// piles its LO leakage there, and it is not a station.
const DC_GUARD_BINS: usize = 4;

/// Where to put the hardware centre, in order, to cover `lo..hi` with a front
/// end that sees `span_hz` at a time.
///
/// One slice when the whole range already fits, which is the common case on a
/// wideband receiver: scanning 2 m at 1.536 Msps is then a single tune and one
/// look at the FFT, not a hundred and sixty visits.
pub fn slice_centers(lo: f64, hi: f64, span_hz: f64) -> Vec<f64> {
    slice_centers_with(lo, hi, span_hz, USABLE_HALF, SLICE_STRIDE)
}

/// [`slice_centers`] with the trusted half-width and the stride given, both as
/// fractions of the span — what a panorama lets the operator set.
pub fn slice_centers_with(
    lo: f64,
    hi: f64,
    span_hz: f64,
    usable_half: f64,
    stride: f64,
) -> Vec<f64> {
    if !(lo.is_finite() && hi.is_finite()) || hi <= lo || !(span_hz > 0.0) {
        return Vec::new();
    }
    if !(usable_half > 0.0 && stride > 0.0) {
        return Vec::new();
    }
    let usable = span_hz * usable_half;
    if hi - lo <= usable * 2.0 {
        return vec![(lo + hi) / 2.0];
    }
    let stride = span_hz * stride;
    let mut out = Vec::new();
    let mut c = lo + usable;
    // `<` rather than `<=` on the far edge, plus the unconditional last slice
    // below: the final step is placed to end exactly on `hi` instead of running
    // past it, so the top of the range is never searched at the roll-off.
    while c + usable < hi {
        out.push(c);
        c += stride;
    }
    out.push(hi - usable);
    out
}

/// Hardware centres that cover `freqs` with a front end that sees `span_hz` at
/// a time, each with the indices of the frequencies it covers.
///
/// The memory-scan twin of [`slice_centers`], and a different problem: a range
/// scan has to search a continuous band, so its slices tile it and overlap; a
/// memory scan has a *list*, and the whole point is to look at nothing else. So
/// the frequencies are grouped greedily in order — everything that fits inside
/// one usable window with the lowest one still uncovered — and each group's
/// centre is put in the middle of what it holds, which leaves the members as
/// far from the roll-off as they can be.
///
/// Two hundred marine, airband and repeater channels on a receiver that sees
/// 2 MHz at a time therefore come down to a handful of tunes, each answered by
/// one transform, instead of two hundred visits of a settling time each
/// (issue #228). A list spread across three bands still costs three, which is
/// what it must: the receiver cannot be in two places at once.
///
/// Frequencies that are not finite are dropped. The groups come out in
/// ascending order, and every index appears exactly once.
pub fn memory_slices(freqs: &[f64], span_hz: f64) -> Vec<(f64, Vec<usize>)> {
    if !(span_hz > 0.0) {
        return Vec::new();
    }
    let width = span_hz * USABLE_HALF * 2.0;
    let mut order: Vec<usize> = (0..freqs.len()).filter(|&i| freqs[i].is_finite()).collect();
    order.sort_by(|&a, &b| freqs[a].total_cmp(&freqs[b]));

    let mut out: Vec<(f64, Vec<usize>)> = Vec::new();
    let mut group: Vec<usize> = Vec::new();
    let mut first = 0.0f64;
    for i in order {
        // `<=` so a list whose spread is exactly one window is one slice.
        if !group.is_empty() && freqs[i] - first > width {
            let last = freqs[*group.last().expect("non-empty")];
            out.push(((first + last) / 2.0, std::mem::take(&mut group)));
        }
        if group.is_empty() {
            first = freqs[i];
        }
        group.push(i);
    }
    if !group.is_empty() {
        let last = freqs[*group.last().expect("non-empty")];
        out.push(((first + last) / 2.0, group));
    }
    out
}

/// Which of `freqs` the spectrum says are busy, as indices into it.
///
/// The memory-scan twin of [`busy_channels`], and the simpler half of the pair:
/// there is nothing to search for and nothing to snap to a grid, because the
/// channels are already known. Each one is measured the way `busy_channels`
/// measures a candidate — the total power across a channel's worth of bins,
/// which is what the receiver's own squelch measures — so one threshold means
/// the same thing to the sweep, to the dwell that confirms it and to the audio
/// gate.
///
/// `bandwidths_hz` is per frequency: a memory carries the passband it was
/// stored with, and 16 kHz of NFM and 300 Hz of CW are not the same channel.
///
/// Two frequencies are reported busy without being measured at all. One outside
/// the usable window is in the anti-alias roll-off, where a real signal reads
/// low — but unlike a range scan, which has a neighbouring slice to catch it,
/// this is a channel somebody asked for by name, so it is passed to the dwell
/// rather than dropped. One sitting on the span's centre is on a zero-IF front
/// end's own LO leakage, which is loud and is not a station: there the
/// measurement is worthless in the other direction, and the dwell — which
/// listens through the receiver, DC block and all — is the honest answer.
///
/// The cost of either is one settling time on a channel that turns out to be
/// quiet. The cost of guessing wrong the other way is a channel the operator
/// stored and the scanner never stops on.
pub fn busy_memories(
    bins: &[f32],
    center_hz: f64,
    span_hz: f64,
    freqs: &[f64],
    bandwidths_hz: &[f64],
    threshold_db: f32,
) -> Vec<usize> {
    if bins.is_empty() || !(span_hz > 0.0) {
        return (0..freqs.len()).collect();
    }
    let usable = span_hz * USABLE_HALF;
    let bin_hz = span_hz / bins.len() as f64;
    let mut out = Vec::new();
    for (i, &f) in freqs.iter().enumerate() {
        if !f.is_finite() {
            continue;
        }
        let off = f - center_hz;
        let bw = bandwidths_hz.get(i).copied().unwrap_or(0.0).abs().max(bin_hz);
        // Either guard: listen rather than measure.
        if off.abs() > usable || off.abs() <= (DC_GUARD_BINS as f64 + bw / bin_hz / 2.0) * bin_hz {
            out.push(i);
            continue;
        }
        if channel_power_db(bins, center_hz, span_hz, f, bw).is_some_and(|db| db >= threshold_db) {
            out.push(i);
        }
    }
    out
}

/// Frequencies inside `lo..hi` where the spectrum says something is on the air.
///
/// `bins` are dBFS, frequency-ascending, covering `center_hz ± span_hz/2`. The
/// test is *channel* power — the total across a channel's worth of bins, not the
/// height of one — because that is the same quantity the receiver's own squelch
/// measures, so one threshold in one unit serves the search, the confirmation
/// and the audio gate. A single-bin test would instead make wide signals look
/// weak and narrow ones look strong, and the threshold would mean something
/// different for every mode.
///
/// Results are snapped to the `step_hz` channel grid and deduplicated, so a
/// signal spread across several bins yields one channel rather than a cluster.
pub fn busy_channels(
    bins: &[f32],
    center_hz: f64,
    span_hz: f64,
    lo: f64,
    hi: f64,
    bandwidth_hz: f64,
    step_hz: f64,
    threshold_db: f32,
) -> Vec<f64> {
    let n = bins.len();
    if n == 0 || !(span_hz > 0.0) || !(step_hz > 0.0) {
        return Vec::new();
    }
    let bin_hz = span_hz / n as f64;
    let width = ((bandwidth_hz / bin_hz).ceil() as usize).clamp(1, n);
    let base = center_hz - span_hz / 2.0;

    // Channel power at each window position, as dB again.
    let linear: Vec<f64> = bins.iter().map(|&d| 10f64.powf(d as f64 / 10.0)).collect();
    let mut running: f64 = linear[..width].iter().sum();
    let mut channel = Vec::with_capacity(n - width + 1);
    channel.push(running);
    for i in width..n {
        running += linear[i] - linear[i - width];
        channel.push(running);
    }

    let dc = n / 2;
    let usable = span_hz * USABLE_HALF;
    let mut out: Vec<f64> = Vec::new();
    let mut run_start: Option<usize> = None;
    for i in 0..=channel.len() {
        // The window's centre is what its power belongs to.
        let over = i < channel.len() && 10.0 * channel[i].log10() >= threshold_db as f64;
        match (over, run_start) {
            (true, None) => run_start = Some(i),
            (false, Some(start)) => {
                // A window narrower than the signal reads the same total at
                // every position that covers all of it, so the run has a
                // plateau rather than a peak; its middle is the channel. Taking
                // either end instead would bias the answer by half a window,
                // which at a 12.5 kHz grid is enough to snap to the wrong
                // channel.
                let best = (start..i).fold(0.0f64, |m, k| m.max(channel[k]));
                let plateau = (start..i).filter(|&k| channel[k] >= best * 0.9);
                let (first, last) = (
                    plateau.clone().next().expect("a non-empty run"),
                    plateau.last().expect("a non-empty run"),
                );
                let mid = (first + last) / 2 + width / 2;
                let f = base + mid as f64 * bin_hz;
                let near_dc = mid.abs_diff(dc) <= DC_GUARD_BINS + width / 2;
                if !near_dc && (f - center_hz).abs() <= usable && f >= lo && f <= hi {
                    let snapped = (f / step_hz).round() * step_hz;
                    if snapped >= lo
                        && snapped <= hi
                        && out.last().is_none_or(|&p| (snapped - p).abs() > step_hz / 2.0)
                    {
                        out.push(snapped);
                    }
                }
                run_start = None;
            }
            _ => {}
        }
    }
    out
}

/// Channel power (dBFS) around `at_hz`, from the same spectrum
/// [`busy_channels`] reads.
///
/// The fallback level reading for an engine with no audio chain at all — a
/// headless one with no sound device, which still has a panadapter and so still
/// has evidence. Returns `None` when the frequency is outside the span.
pub fn channel_power_db(
    bins: &[f32],
    center_hz: f64,
    span_hz: f64,
    at_hz: f64,
    bandwidth_hz: f64,
) -> Option<f32> {
    let n = bins.len();
    if n == 0 || !(span_hz > 0.0) {
        return None;
    }
    let bin_hz = span_hz / n as f64;
    let width = ((bandwidth_hz / bin_hz).ceil() as usize).clamp(1, n);
    let mid = ((at_hz - (center_hz - span_hz / 2.0)) / bin_hz).round();
    if !(0.0..n as f64).contains(&mid) {
        return None;
    }
    let start = (mid as usize).saturating_sub(width / 2).min(n - width);
    let total: f64 = bins[start..start + width].iter().map(|&d| 10f64.powf(d as f64 / 10.0)).sum();
    Some((10.0 * (total + 1e-30).log10()) as f32)
}

/// The next index round a list of `len`, upwards or (`back`) downwards,
/// wrapping at either end. `usize::MAX` is "not started": the first step
/// lands on the first entry going up and the last going down.
pub fn step_index(i: usize, len: usize, back: bool) -> usize {
    if len == 0 {
        return 0;
    }
    match (back, i) {
        (false, usize::MAX) => 0,
        (false, i) => (i + 1) % len,
        (true, i) if i == 0 || i >= len => len - 1,
        (true, i) => i - 1,
    }
}

/// The noise floor of a spectrum as channel power: what a channel
/// `bandwidth_hz` wide reads where nobody is transmitting. The median bin is
/// the floor — most of any band is empty — times the bins one channel covers.
/// `None` for a spectrum with nothing finite in it.
pub fn channel_noise_floor_db(bins: &[f32], span_hz: f64, bandwidth_hz: f64) -> Option<f32> {
    let mut finite: Vec<f32> = bins.iter().copied().filter(|v| v.is_finite()).collect();
    if finite.is_empty() || !(span_hz > 0.0) {
        return None;
    }
    let mid = finite.len() / 2;
    let (_, median, _) = finite.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    let bin_hz = span_hz / bins.len() as f64;
    let width = (bandwidth_hz / bin_hz).max(1.0);
    Some(*median + (10.0 * width.log10()) as f32)
}

/// A panorama's trusted half-width and stride for a trusted fraction of the
/// span `usable` (0.5–0.95): neighbours overlap by a tenth of the span, which
/// is where [`level_offset_db`] matches them up.
pub fn panorama_geometry(usable: f32) -> (f64, f64) {
    let u = f64::from(usable).clamp(0.5, 0.95);
    (u / 2.0, u - PANORAMA_OVERLAP)
}

/// How much of the span neighbouring panorama slices share.
pub const PANORAMA_OVERLAP: f64 = 0.1;

/// The most bins a panorama keeps across its range. The full-band strip pools
/// to far fewer than this, so more would only be memory; a narrow range keeps
/// the front end's own resolution instead (see [`panorama_bins`]).
pub const PANORAMA_MAX_BINS: usize = 8192;

/// How many bins a panorama of `lo..hi` gets from a front end that sees
/// `span_hz` in `fft_bins` bins: its own resolution, capped at
/// [`PANORAMA_MAX_BINS`].
pub fn panorama_bins(lo: f64, hi: f64, span_hz: f64, fft_bins: usize) -> usize {
    if !(hi > lo && span_hz > 0.0) || fft_bins == 0 {
        return 0;
    }
    let bin_hz = span_hz / fft_bins as f64;
    (((hi - lo) / bin_hz).ceil() as usize).clamp(1, PANORAMA_MAX_BINS)
}

/// The front end's reading for the panorama bin `f0..f1`: the mean power of
/// the bins it covers (the one under its centre when it is narrower than a
/// bin), clear of DC. `None` where nothing usable is under it.
fn pooled_db(bins: &[f32], base: f64, bin_hz: f64, f0: f64, f1: f64) -> Option<f32> {
    let n = bins.len();
    let dc = n / 2;
    let mid = (f0 + f1) / 2.0;
    let i0 = ((f0 - base) / bin_hz).floor().max(0.0) as usize;
    let i1 = (((f1 - base) / bin_hz).ceil().max(0.0) as usize).min(n);
    let (i0, i1) = if i1 <= i0 {
        let i = (((mid - base) / bin_hz).max(0.0) as usize).min(n - 1);
        (i, i + 1)
    } else {
        (i0, i1)
    };
    let mut sum = 0.0f64;
    let mut count = 0usize;
    for (i, &db) in bins.iter().enumerate().take(i1).skip(i0) {
        if i.abs_diff(dc) <= DC_GUARD_BINS || !db.is_finite() {
            continue;
        }
        sum += 10f64.powf(db as f64 / 10.0);
        count += 1;
    }
    (count > 0).then(|| (10.0 * (sum / count as f64).log10()) as f32)
}

/// Write one sweep slice into a panorama: the part of `bins` (a spectrum in
/// dB across `center_hz ± span_hz / 2`) a sweep trusts — inside
/// `usable_half` of the span either side, clear of DC — lands on the panorama
/// bins of `lo..hi` it covers, lowered by `offset_db`. Bins this slice does
/// not cover are left as they were.
#[allow(clippy::too_many_arguments)]
pub fn stitch_slice(
    pano: &mut [f32],
    lo: f64,
    hi: f64,
    bins: &[f32],
    center_hz: f64,
    span_hz: f64,
    usable_half: f64,
    offset_db: f32,
) {
    let (n, m) = (bins.len(), pano.len());
    if n == 0 || m == 0 || !(span_hz > 0.0) || !(hi > lo) {
        return;
    }
    let bin_hz = span_hz / n as f64;
    let base = center_hz - span_hz / 2.0;
    let usable = span_hz * usable_half;
    let pano_hz = (hi - lo) / m as f64;
    for (k, out) in pano.iter_mut().enumerate() {
        let f0 = lo + k as f64 * pano_hz;
        let f1 = f0 + pano_hz;
        if ((f0 + f1) / 2.0 - center_hz).abs() > usable {
            continue;
        }
        if let Some(db) = pooled_db(bins, base, bin_hz, f0, f1) {
            *out = db - offset_db;
        }
    }
}

/// How much higher this slice reads than the panorama already holds over
/// `win_lo..win_hi` — the overlap with the slice before it in the sweep: the
/// median difference across the bins both have. A front end whose gain moved
/// between the two (an AGC, an overload loop) shows here as a step at the
/// seam; subtracting it matches the slice to its neighbour. `None` where they
/// share nothing.
#[allow(clippy::too_many_arguments)]
pub fn level_offset_db(
    pano: &[f32],
    lo: f64,
    hi: f64,
    bins: &[f32],
    center_hz: f64,
    span_hz: f64,
    usable_half: f64,
    win: (f64, f64),
) -> Option<f32> {
    let (n, m) = (bins.len(), pano.len());
    if n == 0 || m == 0 || !(span_hz > 0.0) || !(hi > lo) {
        return None;
    }
    let bin_hz = span_hz / n as f64;
    let base = center_hz - span_hz / 2.0;
    let usable = span_hz * usable_half;
    let pano_hz = (hi - lo) / m as f64;
    let mut diffs: Vec<f32> = Vec::new();
    for (k, &old) in pano.iter().enumerate() {
        let f0 = lo + k as f64 * pano_hz;
        let f1 = f0 + pano_hz;
        let mid = (f0 + f1) / 2.0;
        if !old.is_finite() || mid < win.0 || mid > win.1 || (mid - center_hz).abs() > usable {
            continue;
        }
        if let Some(new) = pooled_db(bins, base, bin_hz, f0, f1) {
            diffs.push(new - old);
        }
    }
    if diffs.is_empty() {
        return None;
    }
    let mid = diffs.len() / 2;
    let (_, median, _) = diffs.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    Some(*median)
}

/// Fill the bins of a panorama no slice has written yet (NaN) — the guard
/// around each slice's DC, a slice the front end could not tune — from their
/// nearest written neighbours, so the strip draws a floor there rather than a
/// hole. All-unwritten stays as it is.
pub fn fill_panorama_gaps(pano: &mut [f32]) {
    let written: Vec<usize> = (0..pano.len()).filter(|&i| pano[i].is_finite()).collect();
    let (Some(&first), Some(&last)) = (written.first(), written.last()) else {
        return;
    };
    for i in 0..first {
        pano[i] = pano[first];
    }
    for i in last + 1..pano.len() {
        pano[i] = pano[last];
    }
    for w in written.windows(2) {
        let (a, b) = (w[0], w[1]);
        if b > a + 1 {
            let (va, vb) = (pano[a], pano[b]);
            for i in a + 1..b {
                let t = (i - a) as f32 / (b - a) as f32;
                pano[i] = va + (vb - va) * t;
            }
        }
    }
}

/// Slices a [`PassbandShape`] keeps its estimate over.
pub const PASSBAND_SLICES: usize = 24;
/// Slices it wants before its estimate is used at all.
pub const PASSBAND_MIN_SLICES: usize = 6;
/// The quantile of a bin's recent deviations taken as its shape.
///
/// Low rather than the median because a station is never *below* the floor:
/// a carrier that comes back to the same bin in half the slices — a short
/// panorama of two slices puts every carrier there every other time — still
/// leaves the lower quarter to the noise. The quantile reads the noise a
/// little low, by the same amount in every bin, so re-centring takes it out.
const PASSBAND_QUANTILE: f64 = 0.25;

/// The receiver's own passband shape across one FFT, learned from panorama
/// slices so it can be taken out of them.
///
/// Every slice a panorama takes passes through the same anti-alias and IF
/// filters, so every slice's noise floor carries the same curve — a hammock
/// that sags or bulges towards the edges by a few dB. Stitched side by side,
/// one per slice, those curves make a scalloped floor that looks like signal
/// and is not. The curve is a property of the bin, the band is a property of
/// the frequency, and a sweep moves one under the other: in a given bin a
/// station shows in some slices and not in others, while the curve shows in
/// all of them. So per bin, a low quantile of the slice's deviation from its
/// own median over the last [`PASSBAND_SLICES`] slices is the curve, and
/// carriers fall out.
///
/// Kept per FFT size and span: either changing is a different curve, and the
/// estimate starts over.
#[derive(Debug, Clone, Default)]
pub struct PassbandShape {
    bins: usize,
    span_hz: f64,
    /// The trusted part of the slice, `lo..hi` in bins: what each slice's
    /// deviations are measured from, and what the estimate is centred on.
    usable: (usize, usize),
    /// [`PASSBAND_SLICES`] rows of `bins` deviations, NaN where unwritten.
    ring: Vec<f32>,
    /// The row the next slice lands in.
    next: usize,
    /// Rows written, up to [`PASSBAND_SLICES`].
    filled: usize,
    /// The estimate: what to subtract from each bin, zero-median over the
    /// trusted part so the slice's level is not moved — matching neighbours
    /// is [`level_offset_db`]'s job.
    shape: Vec<f32>,
    scratch: Vec<f32>,
}

impl PassbandShape {
    /// Learn from one slice's spectrum (dB, `span_hz` wide, its centre in the
    /// middle bin), of which `usable_half` of the span either side of the
    /// centre is trusted.
    pub fn learn(&mut self, db: &[f32], span_hz: f64, usable_half: f64) {
        let n = db.len();
        if n == 0 || !span_hz.is_finite() || span_hz <= 0.0 {
            return;
        }
        if n != self.bins || (span_hz - self.span_hz).abs() > 1e-6 * span_hz {
            *self = PassbandShape {
                bins: n,
                span_hz,
                ring: vec![f32::NAN; PASSBAND_SLICES * n],
                shape: vec![0.0; n],
                ..PassbandShape::default()
            };
        }
        let half = ((n as f64 * usable_half.clamp(0.0, 0.5)) as usize).min(n / 2);
        self.usable = (n / 2 - half, (n / 2 + half).min(n));
        let (lo, hi) = self.usable;
        let Some(reference) = median(&db[lo..hi], &mut self.scratch) else { return };
        let row = &mut self.ring[self.next * n..(self.next + 1) * n];
        for (d, &v) in row.iter_mut().zip(db) {
            *d = if v.is_finite() { v - reference } else { f32::NAN };
        }
        self.next = (self.next + 1) % PASSBAND_SLICES;
        self.filled = (self.filled + 1).min(PASSBAND_SLICES);
        self.estimate();
    }

    /// Recompute [`Self::shape`] from the ring.
    fn estimate(&mut self) {
        let n = self.bins;
        let (lo, hi) = self.usable;
        let mut col: Vec<f32> = Vec::with_capacity(PASSBAND_SLICES);
        // Every bin, not only the trusted ones: the stitch decides which bins
        // it takes by frequency, and a bin on the boundary that missed the
        // correction would stand out as a step of its own.
        for i in 0..n {
            self.shape[i] = 0.0;
            col.clear();
            col.extend((0..self.filled).map(|r| self.ring[r * n + i]).filter(|v| v.is_finite()));
            if col.is_empty() {
                continue;
            }
            let k = ((col.len() - 1) as f64 * PASSBAND_QUANTILE).round() as usize;
            let (_, q, _) = col.select_nth_unstable_by(k, |a, b| a.total_cmp(b));
            self.shape[i] = *q;
        }
        if let Some(centre) = median(&self.shape[lo..hi], &mut self.scratch) {
            self.shape.iter_mut().for_each(|v| *v -= centre);
        }
    }

    /// Whether enough slices are in for the estimate to be worth using.
    pub fn ready(&self) -> bool {
        self.filled >= PASSBAND_MIN_SLICES
    }

    /// The estimate, per bin, once [`Self::ready`].
    pub fn shape(&self) -> Option<&[f32]> {
        self.ready().then_some(&self.shape[..])
    }

    /// Take the estimate out of a slice of the size it was learned at. A
    /// no-op before it is [`Self::ready`] or on any other size.
    pub fn flatten(&self, db: &mut [f32]) {
        let Some(shape) = self.shape() else { return };
        if db.len() != shape.len() {
            return;
        }
        for (v, s) in db.iter_mut().zip(shape) {
            *v -= s;
        }
    }
}

/// The median of the finite values in `v`, sorted in `scratch`.
fn median(v: &[f32], scratch: &mut Vec<f32>) -> Option<f32> {
    scratch.clear();
    scratch.extend(v.iter().copied().filter(|x| x.is_finite()));
    if scratch.is_empty() {
        return None;
    }
    let mid = scratch.len() / 2;
    let (_, m, _) = scratch.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
    Some(*m)
}

// ── Doppelblick: every other panorama sweep looks from half a stride further
//    on, so each frequency is seen from two distances to the centre. What the
//    band sends stays where it is; what the receiver makes of its own centre
//    (DC residue, LO leakage, the image of a strong station, spurs) moves with
//    it. A Bayes log-odds per bin collects the evidence sweep pair by sweep
//    pair, and what reads as an artifact is lowered to the floor before the
//    row goes to the strip and its S/N line.
// Why: HDZ 2026-11-30: "beim pano scan das ganze ergebnis mit p echt
//      ermitteln, und der s/n baut dann hinterher, mach mal den panoscan mit
//      doppelblick im default, das ist eh so schnell, dass es nicht auffällt".

/// A bin this far over its local floor holds a peak.
pub const DOPPEL_PEAK_DB: f32 = 6.0;
/// Two peaks within this many dB of each other are the same thing seen twice.
const DOPPEL_MATCH_DB: f32 = 6.0;
/// Log-odds added when both looks see the peak in the same place.
const DOPPEL_BOTH: f32 = 1.2;
/// Log-odds taken when one look sees it and the other sees it moved with the
/// centre (by the centres' distance, or twice it for a mirror image). Under
/// the threshold's log-odds (ln 3 ≈ 1.1), so one pair cannot drop a peak: a
/// station that keyed up for one look, with another one a stride away, looks
/// exactly like this once, where the receiver's own does it every pair.
const DOPPEL_MOVED: f32 = 0.9;
/// The evidence of older pairs weighs this much less each pair, so a station
/// that comes on is believed within a few sweeps.
const DOPPEL_KEEP: f32 = 0.8;
/// A peak whose P(real) falls below this is taken for an artifact.
pub const DOPPEL_ARTIFACT_P: f32 = 0.25;
/// Bins per block for the local floor.
const FLOOR_BLOCK: usize = 32;

/// [`slice_centers_with`], or with `shifted` its twin from half a stride
/// further on: the first slice stays at the bottom of the range so the whole
/// range is still covered, the rest move up by half a stride. A range that
/// fits one slice has no twin.
pub fn slice_centers_shifted(
    lo: f64,
    hi: f64,
    span_hz: f64,
    usable_half: f64,
    stride: f64,
    shifted: bool,
) -> Vec<f64> {
    let plain = slice_centers_with(lo, hi, span_hz, usable_half, stride);
    if !shifted || plain.len() < 2 {
        return plain;
    }
    let usable = span_hz * usable_half;
    let step = span_hz * stride;
    let mut out = vec![lo + usable];
    let mut c = lo + usable + step / 2.0;
    while c + usable < hi {
        out.push(c);
        c += step;
    }
    out.push(hi - usable);
    out
}

/// Both looks of a Doppelblick in one sweep: the plain slices
/// ([`slice_centers_with`]) and their twins from half a stride further on
/// ([`slice_centers_shifted`]) in one ascending walk, each with the looks it
/// belongs to (bit 0 plain, bit 1 shifted; a centre both share is visited
/// once, for both). Neighbouring places alternate between the two looks, so
/// the two looks at any frequency are taken a place or two apart rather than
/// a whole sweep: what a station does in between (fading, a CW element, a
/// burst) is mostly the same in both, and only the receiver's own moves.
// Why: HDZ 2026-11-30: "und wir machen es ja mit zwei blickwinkeln die knapp
//      übereinander liegen, richtig, wie willst du den doppelscan realisieren?"
//      — the looks were a whole sweep (~10 s on 0–30 MHz) apart before.
pub fn slice_centers_doppel(
    lo: f64,
    hi: f64,
    span_hz: f64,
    usable_half: f64,
    stride: f64,
) -> Vec<(f64, u8)> {
    let plain = slice_centers_with(lo, hi, span_hz, usable_half, stride);
    let twin = slice_centers_shifted(lo, hi, span_hz, usable_half, stride, true);
    let mut all: Vec<(f64, u8)> =
        plain.iter().map(|&c| (c, 1u8)).chain(twin.iter().map(|&c| (c, 2u8))).collect();
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out: Vec<(f64, u8)> = Vec::with_capacity(all.len());
    for (c, m) in all {
        match out.last_mut() {
            Some(last) if (last.0 - c).abs() < 1.0 => last.1 |= m,
            _ => out.push((c, m)),
        }
    }
    out
}

/// The two looks of a Doppelblick as one row: per bin the mean power of the
/// two (in dB), or the one look that has the bin. A bin seen twice has its
/// spread down by √2; what only one look sees comes out 3 dB lower, and
/// [`drop_artifacts`] lowers the rest of it once the odds say so.
pub fn mean_of_looks(a: &[f32], b: &[f32]) -> Vec<f32> {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| match (x.is_finite(), y.is_finite()) {
            (true, true) => {
                let p = 0.5 * (10f32.powf(x / 10.0) + 10f32.powf(y / 10.0));
                10.0 * p.max(1e-30).log10()
            }
            (true, false) => x,
            (false, true) => y,
            (false, false) => f32::NAN,
        })
        .collect()
}

/// Note `center_hz` against every panorama bin of `lo..hi` a slice there
/// writes (the same bins [`stitch_slice`] fills).
pub fn mark_centers(
    map: &mut [f64],
    lo: f64,
    hi: f64,
    center_hz: f64,
    span_hz: f64,
    usable_half: f64,
) {
    let m = map.len();
    if m == 0 || !(hi > lo) || !(span_hz > 0.0) {
        return;
    }
    let pano_hz = (hi - lo) / m as f64;
    let usable = span_hz * usable_half;
    for (k, c) in map.iter_mut().enumerate() {
        let mid = lo + (k as f64 + 0.5) * pano_hz;
        if (mid - center_hz).abs() <= usable {
            *c = center_hz;
        }
    }
}

/// The floor under each bin: the median of its block of [`FLOOR_BLOCK`] bins.
pub fn local_floor(row: &[f32]) -> Vec<f32> {
    let mut out = vec![f32::NAN; row.len()];
    for (b, chunk) in row.chunks(FLOOR_BLOCK).enumerate() {
        let mut v: Vec<f32> = chunk.iter().copied().filter(|x| x.is_finite()).collect();
        if v.is_empty() {
            continue;
        }
        let mid = v.len() / 2;
        let (_, m, _) = v.select_nth_unstable_by(mid, |a, b| a.total_cmp(b));
        let m = *m;
        for o in &mut out[b * FLOOR_BLOCK..(b * FLOOR_BLOCK + chunk.len())] {
            *o = m;
        }
    }
    out
}

/// P(real) from a bin's log-odds.
pub fn doppel_p(odds: f32) -> f32 {
    1.0 / (1.0 + (-odds).exp())
}

/// Weigh one pair of looks — `rows[0]` from the plain sweep, `rows[1]` from the
/// shifted one, each with the centre each bin was seen from — into the
/// log-odds per bin. A peak both see in place is real; one only one sees,
/// while the other sees it moved by the centres' distance (or twice it, a
/// mirror image), is the receiver's own; one seen once with nothing moved
/// is left as it was (a station that keyed up between the looks).
pub fn doppelblick(rows: [&[f32]; 2], centers: [&[f64]; 2], lo: f64, hi: f64, odds: &mut [f32]) {
    let m = odds.len();
    if m == 0 || rows[0].len() != m || rows[1].len() != m || !(hi > lo) {
        return;
    }
    let pano_hz = (hi - lo) / m as f64;
    let floors = [local_floor(rows[0]), local_floor(rows[1])];
    let over = |w: usize, k: usize| -> f32 { rows[w][k] - floors[w][k] };
    // The strongest of a bin and its neighbours, as a peak may land a bin over.
    let near = |w: usize, k: i64| -> Option<(f32, f32)> {
        (k - 1..=k + 1)
            .filter(|&j| j >= 0 && (j as usize) < m)
            .map(|j| (over(w, j as usize), rows[w][j as usize]))
            .filter(|(o, _)| o.is_finite())
            .max_by(|a, b| a.0.total_cmp(&b.0))
    };
    let peak = |w: usize, k: i64| near(w, k).is_some_and(|(o, _)| o >= DOPPEL_PEAK_DB);
    for k in 0..m {
        odds[k] *= DOPPEL_KEEP;
        let seen = [over(0, k) >= DOPPEL_PEAK_DB, over(1, k) >= DOPPEL_PEAK_DB];
        if !seen[0] && !seen[1] {
            continue;
        }
        let ki = k as i64;
        if seen[0] && peak(1, ki) || seen[1] && peak(0, ki) {
            odds[k] += DOPPEL_BOTH;
            continue;
        }
        // Seen by one look only: does the other see it where the centre took it?
        let (w, o) = if seen[0] { (0, 1) } else { (1, 0) };
        let d = centers[o][k] - centers[w][k];
        if !d.is_finite() || d.abs() < pano_hz {
            continue;
        }
        let level = rows[w][k];
        let moved = [d, 2.0 * d, -2.0 * d].iter().any(|&shift| {
            let j = ki + (shift / pano_hz).round() as i64;
            near(o, j).is_some_and(|(ov, lv)| {
                ov >= DOPPEL_PEAK_DB && (lv - level).abs() <= DOPPEL_MATCH_DB
            })
        });
        if moved {
            odds[k] -= DOPPEL_MOVED;
        }
    }
}

/// Lower to the floor every peak taken for an artifact; returns how many bins.
pub fn drop_artifacts(row: &mut [f32], odds: &[f32]) -> usize {
    if row.len() != odds.len() {
        return 0;
    }
    let floor = local_floor(row);
    let mut n = 0;
    for k in 0..row.len() {
        if row[k] - floor[k] >= DOPPEL_PEAK_DB && doppel_p(odds[k]) < DOPPEL_ARTIFACT_P {
            row[k] = floor[k];
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_looks_meet_in_their_mean_power() {
        let row =
            mean_of_looks(&[-100.0, -50.0, f32::NAN, f32::NAN], &[-100.0, -60.0, -80.0, f32::NAN]);
        assert!((row[0] + 100.0).abs() < 1e-3);
        let want = 10.0 * (0.5 * (1e-5f32 + 1e-6)).log10();
        assert!((row[1] - want).abs() < 1e-3, "{}", row[1]);
        assert_eq!(row[2], -80.0);
        assert!(row[3].is_nan());
    }

    /// One sweep carries both looks: every plain centre and every shifted one
    /// once, ascending, the two looks alternating, and each frequency of the
    /// range seen by both.
    #[test]
    fn one_sweep_carries_both_looks_alternating() {
        let (lo, hi, span) = (0.0, 30e6, 6e6);
        let (uh, stride) = panorama_geometry(0.5);
        let walk = slice_centers_doppel(lo, hi, span, uh, stride);
        let plain = slice_centers_with(lo, hi, span, uh, stride);
        let twin = slice_centers_shifted(lo, hi, span, uh, stride, true);
        let has = |bit: u8| -> Vec<f64> {
            walk.iter().filter(|(_, m)| m & bit != 0).map(|&(c, _)| c).collect()
        };
        assert_eq!(has(1), plain);
        assert_eq!(has(2), twin);
        assert!(walk.windows(2).all(|w| w[0].0 < w[1].0));
        let only = |m: u8| m == 1 || m == 2;
        assert!(walk.windows(2).all(|w| !(only(w[0].1) && w[0].1 == w[1].1)), "{walk:?}");
        let usable = span * uh;
        for f in (0..300).map(|i| lo + (i as f64 + 0.5) * (hi - lo) / 300.0) {
            for bit in [1u8, 2] {
                assert!(has(bit).iter().any(|c| (f - c).abs() <= usable), "{f} look {bit}");
            }
        }
    }

    use super::*;

    #[test]
    fn the_shifted_sweep_covers_the_range_from_other_centres() {
        let (lo, hi, span) = (0.0, 10e6, 2e6);
        let (uh, stride) = panorama_geometry(0.8);
        let a = slice_centers_shifted(lo, hi, span, uh, stride, false);
        let b = slice_centers_shifted(lo, hi, span, uh, stride, true);
        assert_eq!(a, slice_centers_with(lo, hi, span, uh, stride));
        assert_eq!((a[0], *a.last().unwrap()), (b[0], *b.last().unwrap()), "both cover the range");
        assert!((b[1] - a[1]).abs() > 1.0, "the middle slices moved");
        let one = slice_centers_shifted(0.0, 1e6, span, uh, stride, true);
        assert_eq!(one.len(), 1, "a range one slice sees has no twin");
        let mut map = vec![f64::NAN; 100];
        for c in &b {
            mark_centers(&mut map, lo, hi, *c, span, uh);
        }
        assert!(map.iter().all(|c| c.is_finite()), "every bin seen from some centre");
    }

    /// Two looks at 1000 bins: a station at bin 300 in both; an artifact that
    /// rides 40 bins above the centre, which the shifted look moved by 100 bins;
    /// a burst at bin 700 seen once only.
    fn looks() -> ([Vec<f32>; 2], [Vec<f64>; 2]) {
        let mut a = vec![-100.0f32; 1000];
        let mut b = a.clone();
        let (ca, cb) = (vec![460.0f64; 1000], vec![560.0f64; 1000]);
        a[300] = -60.0;
        b[300] = -61.0;
        a[500] = -70.0; // centre 460 + 40
        b[600] = -71.0; // centre 560 + 40
        a[700] = -65.0;
        ([a, b], [ca, cb])
    }

    #[test]
    fn a_station_stays_and_the_receivers_own_moves_with_the_centre() {
        let (rows, centers) = looks();
        let mut odds = vec![0.0f32; 1000];
        doppelblick([&rows[0], &rows[1]], [&centers[0], &centers[1]], 0.0, 1000.0, &mut odds);
        assert!(doppel_p(odds[500]) >= DOPPEL_ARTIFACT_P, "one pair is not enough to drop a peak");
        for _ in 0..2 {
            doppelblick([&rows[0], &rows[1]], [&centers[0], &centers[1]], 0.0, 1000.0, &mut odds);
        }
        assert!(doppel_p(odds[300]) > 0.9, "the station: {}", doppel_p(odds[300]));
        assert!(doppel_p(odds[500]) < DOPPEL_ARTIFACT_P, "the artifact: {}", doppel_p(odds[500]));
        assert!(doppel_p(odds[600]) < DOPPEL_ARTIFACT_P, "and where it moved to");
        assert!((doppel_p(odds[700]) - 0.5).abs() < 1e-6, "a burst seen once is no evidence");
        let mut row = rows[0].clone();
        assert_eq!(drop_artifacts(&mut row, &odds), 1);
        assert_eq!((row[300], row[500], row[700]), (-60.0, -100.0, -65.0));
    }

    const SPAN: f64 = 1_536_000.0;

    #[test]
    fn a_range_inside_one_span_is_a_single_tune() {
        let c = slice_centers(144e6, 145e6, SPAN);
        assert_eq!(c, vec![144.5e6], "1 MHz fits inside 0.8 x 1.536 MHz");
    }

    /// Every frequency in the range has to fall inside some slice's usable
    /// window, or the scan quietly has holes in it.
    #[test]
    fn slices_cover_the_whole_range() {
        for (lo, hi) in [(144e6, 146e6), (430e6, 440e6), (88e6, 108e6), (144e6, 144.9e6)] {
            let centers = slice_centers(lo, hi, SPAN);
            assert!(!centers.is_empty(), "{lo}..{hi}");
            let usable = SPAN * USABLE_HALF;
            let mut f = lo;
            while f <= hi {
                assert!(
                    centers.iter().any(|&c| (f - c).abs() <= usable),
                    "{f} is in no slice of {lo}..{hi}"
                );
                f += 1_000.0;
            }
            // And nothing is searched outside the range's own span plus a slice.
            for &c in &centers {
                assert!(c > lo - SPAN && c < hi + SPAN, "slice {c} is nowhere near {lo}..{hi}");
            }
        }
    }

    #[test]
    fn a_backwards_or_empty_range_has_no_slices() {
        assert!(slice_centers(146e6, 144e6, SPAN).is_empty());
        assert!(slice_centers(144e6, 144e6, SPAN).is_empty());
        assert!(slice_centers(144e6, 146e6, 0.0).is_empty());
    }

    /// A spectrum with one signal in it: `n` bins of noise floor with a carrier
    /// of `width` bins at `at`.
    fn spectrum(n: usize, floor: f32, at: usize, width: usize, peak: f32) -> Vec<f32> {
        let mut v = vec![floor; n];
        for b in v.iter_mut().skip(at).take(width) {
            *b = peak;
        }
        v
    }

    #[test]
    fn a_carrier_is_found_on_the_channel_grid() {
        let n = 4096;
        // 12.5 kHz above the centre, at a 1.536 MHz span: 375 Hz per bin.
        let at = n / 2 + 33;
        let bins = spectrum(n, -110.0, at, 20, -60.0);
        let found =
            busy_channels(&bins, 145_000_000.0, SPAN, 144e6, 146e6, 12_500.0, 12_500.0, -70.0);
        assert_eq!(found.len(), 1, "one signal, one channel: {found:?}");
        assert!(
            (found[0] - 145_012_500.0).abs() < 1.0,
            "snapped to {} rather than 145.0125 MHz",
            found[0]
        );
    }

    #[test]
    fn a_quiet_band_yields_nothing() {
        let bins = vec![-110.0f32; 4096];
        assert!(
            busy_channels(&bins, 145e6, SPAN, 144e6, 146e6, 12_500.0, 12_500.0, -70.0).is_empty()
        );
    }

    /// The point of measuring channel power rather than peak bin height: a wide
    /// signal and a narrow one of the same total power have to read the same, or
    /// one threshold cannot serve every mode.
    #[test]
    fn wide_and_narrow_signals_of_equal_power_read_alike() {
        let n = 4096;
        let narrow = spectrum(n, -140.0, n / 2 + 200, 4, -60.0);
        // Ten times the bins at a tenth the power each: same channel total.
        let wide = spectrum(n, -140.0, n / 2 + 200, 40, -70.0);
        let args = (145e6, SPAN, 100e6, 200e6, 20_000.0, 5_000.0);
        for t in [-56.0f32, -54.0] {
            let a = busy_channels(&narrow, args.0, args.1, args.2, args.3, args.4, args.5, t);
            let b = busy_channels(&wide, args.0, args.1, args.2, args.3, args.4, args.5, t);
            assert_eq!(a.is_empty(), b.is_empty(), "threshold {t}: {a:?} vs {b:?}");
        }
    }

    /// Zero-IF front ends leave their own LO leakage at the centre of the span.
    /// It is loud, it is always there, and it is not a station.
    #[test]
    fn lo_leakage_at_dc_is_not_a_station() {
        let n = 4096;
        let bins = spectrum(n, -110.0, n / 2 - 2, 5, -30.0);
        let found = busy_channels(&bins, 145e6, SPAN, 144e6, 146e6, 12_500.0, 12_500.0, -70.0);
        assert!(found.is_empty(), "the DC spike was reported as {found:?}");
    }

    /// Anything past the usable window is in the roll-off, where levels cannot
    /// be trusted — the neighbouring slice covers it properly.
    #[test]
    fn signals_outside_the_usable_window_are_left_to_the_next_slice() {
        let n = 4096;
        // 45 % of the span out, past the 40 % the sweep trusts.
        let at = n / 2 + (n as f64 * 0.45) as usize;
        let bins = spectrum(n, -110.0, at, 20, -60.0);
        let found = busy_channels(&bins, 145e6, SPAN, 100e6, 200e6, 12_500.0, 12_500.0, -70.0);
        assert!(found.is_empty(), "{found:?}");
    }

    /// A channel list on one band is one tune and one transform, however many
    /// channels it holds — the whole point of scanning memories off the FFT
    /// (issue #228).
    #[test]
    fn a_list_inside_one_window_is_a_single_tune() {
        // The 2 m repeater outputs, 25 kHz apart: 800 kHz of list inside a
        // 1.536 MHz window.
        let freqs: Vec<f64> = (0..33).map(|i| 145_600_000.0 + i as f64 * 25_000.0).collect();
        let slices = memory_slices(&freqs, SPAN);
        assert_eq!(slices.len(), 1, "{} tunes for one band's worth", slices.len());
        assert_eq!(slices[0].1.len(), freqs.len(), "every channel is in it");
        // And centred on what it holds, so nothing sits in the roll-off.
        let (lo, hi) = (freqs[0], freqs[freqs.len() - 1]);
        assert!((slices[0].0 - (lo + hi) / 2.0).abs() < 1.0, "centre {}", slices[0].0);
    }

    /// A list spread across bands costs one tune per band, which is what it
    /// must: the receiver cannot be in two places at once. Every channel ends
    /// up in exactly one slice, and inside its usable window.
    #[test]
    fn every_channel_lands_in_one_slice_and_inside_it() {
        let freqs = vec![
            121_500_000.0, // airband
            145_500_000.0, // 2 m
            145_600_000.0,
            156_800_000.0, // marine 16
            156_825_000.0,
            433_500_000.0, // 70 cm
        ];
        let slices = memory_slices(&freqs, SPAN);
        let mut seen: Vec<usize> = slices.iter().flat_map(|(_, g)| g.iter().copied()).collect();
        seen.sort_unstable();
        assert_eq!(seen, (0..freqs.len()).collect::<Vec<_>>(), "{slices:?}");
        let usable = SPAN * USABLE_HALF;
        for (c, group) in &slices {
            for &i in group {
                assert!((freqs[i] - c).abs() <= usable, "{} is in the roll-off of {c}", freqs[i]);
            }
        }
        // Four bands, four tunes — not six visits.
        assert_eq!(slices.len(), 4, "{slices:?}");
    }

    #[test]
    fn nothing_to_cover_is_no_slices() {
        assert!(memory_slices(&[], SPAN).is_empty());
        assert!(memory_slices(&[145e6], 0.0).is_empty());
        assert!(memory_slices(&[f64::NAN], SPAN).is_empty());
    }

    /// The sweep's own test: of a list read off one transform, only the
    /// channels that are actually on the air are worth a dwell.
    #[test]
    fn only_the_busy_channels_come_back() {
        let n = 4096;
        let bin_hz = SPAN / n as f64;
        // A carrier 100 bins above the centre, 20 bins wide.
        let bins = spectrum(n, -110.0, n / 2 + 100, 20, -60.0);
        let busy_hz = 145e6 + 100.0 * bin_hz;
        let freqs = vec![busy_hz, 145e6 + 300.0 * bin_hz, 145e6 - 250.0 * bin_hz];
        let bw = vec![16_000.0; 3];
        assert_eq!(busy_memories(&bins, 145e6, SPAN, &freqs, &bw, -70.0), vec![0]);
        // Raise the bar past the carrier and nothing is worth stopping for.
        assert!(busy_memories(&bins, 145e6, SPAN, &freqs, &bw, -20.0).is_empty());
    }

    /// The two channels the transform cannot answer for — one out in the
    /// anti-alias roll-off, one sitting on a zero-IF front end's LO leakage —
    /// go to the dwell rather than being judged from a reading that means
    /// nothing. A wasted settling time is the right price for never missing a
    /// channel the operator stored by name.
    #[test]
    fn a_reading_that_means_nothing_is_left_to_the_receiver() {
        let n = 4096;
        let bin_hz = SPAN / n as f64;
        let quiet = vec![-140.0f32; n];
        // Past the 40% of the span the sweep trusts.
        let far = 145e6 + SPAN * 0.45;
        // And one right on the centre, where the LO leakage lives.
        let dc = 145e6 + bin_hz;
        let freqs = vec![far, dc, 145e6 + 300.0 * bin_hz];
        let bw = vec![16_000.0; 3];
        assert_eq!(busy_memories(&quiet, 145e6, SPAN, &freqs, &bw, -70.0), vec![0, 1]);
        // With no spectrum at all to read, every channel is still a channel.
        assert_eq!(busy_memories(&[], 145e6, SPAN, &freqs, &bw, -70.0), vec![0, 1, 2]);
    }

    #[test]
    fn channel_power_reads_a_carrier_and_a_quiet_channel_apart() {
        let n = 4096;
        let bins = spectrum(n, -120.0, n / 2 + 100, 8, -50.0);
        let on = channel_power_db(&bins, 145e6, SPAN, 145e6 + 100.0 * (SPAN / n as f64), 20_000.0)
            .expect("in span");
        let off =
            channel_power_db(&bins, 145e6, SPAN, 145e6 - 300_000.0, 20_000.0).expect("in span");
        assert!(on > off + 40.0, "carrier {on:.1} dB vs floor {off:.1} dB");
        assert_eq!(channel_power_db(&bins, 145e6, SPAN, 150e6, 20_000.0), None, "outside the span");
    }

    /// Candidates outside the operator's range are none of the scan's business,
    /// even when the front end can hear them.
    #[test]
    fn candidates_outside_the_asked_for_range_are_dropped() {
        let n = 4096;
        let bins = spectrum(n, -110.0, n / 2 + 300, 20, -60.0);
        let inside = busy_channels(&bins, 145e6, SPAN, 144e6, 146e6, 12_500.0, 12_500.0, -70.0);
        assert_eq!(inside.len(), 1);
        let outside = busy_channels(&bins, 145e6, SPAN, 144e6, 145e6, 12_500.0, 12_500.0, -70.0);
        assert!(outside.is_empty(), "{outside:?} is above the range's top");
    }

    #[test]
    fn a_panorama_is_stitched_from_its_slices() {
        // 0..4 MHz from a 2 MHz front end: three slices; a carrier at 1.3 MHz
        // in one of them, a noise floor everywhere.
        let (lo, hi) = (0.0, 4e6);
        let n = 1024;
        let m = panorama_bins(lo, hi, SPAN_PANO, n);
        assert_eq!(m, 2048, "the front end's own resolution");
        let mut pano = vec![f32::NAN; m];
        for c in slice_centers(lo, hi, SPAN_PANO) {
            let mut bins = vec![-100.0f32; n];
            let carrier = 1.3e6;
            if (carrier - c).abs() < SPAN_PANO / 2.0 {
                let i = ((carrier - (c - SPAN_PANO / 2.0)) / (SPAN_PANO / n as f64)) as usize;
                bins[i] = -40.0;
            }
            // The front end's own DC spike, which is not a station.
            bins[n / 2] = -20.0;
            stitch_slice(&mut pano, lo, hi, &bins, c, SPAN_PANO, USABLE_HALF, 0.0);
        }
        fill_panorama_gaps(&mut pano);
        assert!(pano.iter().all(|v| v.is_finite()), "no holes left");
        let at = |hz: f64| pano[((hz - lo) / (hi - lo) * m as f64) as usize];
        assert!(at(1.3e6) > -45.0, "the carrier is in the panorama: {}", at(1.3e6));
        assert!(pano.iter().all(|&v| v < -30.0), "no DC spike stitched in");
        assert!((at(3.5e6) - -100.0).abs() < 0.5, "the floor elsewhere");
    }

    #[test]
    fn a_wide_panorama_bin_pools_the_front_ends_bins() {
        // One panorama bin over the whole usable part: the mean power.
        let mut pano = vec![f32::NAN; 1];
        let mut bins = vec![-100.0f32; 100];
        bins[20] = -70.0; // 1000× the floor in one bin of the ~80 it pools
        stitch_slice(&mut pano, 1.1e6, 1.9e6, &bins, 1.5e6, 1e6, USABLE_HALF, 0.0);
        assert!(pano[0] > -90.0 && pano[0] < -80.0, "{}", pano[0]);
    }

    #[test]
    fn the_noise_floor_is_the_median_bin_over_a_channel() {
        // A flat −100 dB floor with a few strong carriers: the carriers do not
        // move the median, and a channel of 10 bins reads 10 dB over a bin.
        let mut bins = vec![-100.0f32; 1000];
        for i in [10, 200, 600] {
            bins[i] = -30.0;
        }
        let floor = channel_noise_floor_db(&bins, 1e6, 10_000.0).unwrap();
        assert!((floor - -90.0).abs() < 0.01, "{floor}");
        assert_eq!(channel_noise_floor_db(&[f32::NAN; 4], 1e6, 1e4), None);
    }

    #[test]
    fn steps_wrap_both_ways() {
        assert_eq!(step_index(usize::MAX, 3, false), 0);
        assert_eq!(step_index(2, 3, false), 0);
        assert_eq!(step_index(0, 3, false), 1);
        assert_eq!(step_index(usize::MAX, 3, true), 2);
        assert_eq!(step_index(0, 3, true), 2);
        assert_eq!(step_index(2, 3, true), 1);
        assert_eq!(step_index(5, 0, true), 0);
    }

    #[test]
    fn a_gain_step_between_slices_is_levelled_at_the_seam() {
        // Two slices over a flat floor; the second front end reads 8 dB hot,
        // as if an AGC had turned it up between them.
        let (lo, hi) = (0.0, 3e6);
        let (uh, stride) = panorama_geometry(0.8);
        let centers = slice_centers_with(lo, hi, SPAN_PANO, uh, stride);
        assert!(centers.len() >= 2, "{centers:?}");
        let n = 1024;
        let mut pano = vec![f32::NAN; panorama_bins(lo, hi, SPAN_PANO, n)];
        let first = vec![-100.0f32; n];
        stitch_slice(&mut pano, lo, hi, &first, centers[0], SPAN_PANO, uh, 0.0);
        let hot = vec![-92.0f32; n];
        let win = (centers[1] - SPAN_PANO * uh, centers[0] + SPAN_PANO * uh);
        let off = level_offset_db(&pano, lo, hi, &hot, centers[1], SPAN_PANO, uh, win).unwrap();
        assert!((off - 8.0).abs() < 0.01, "{off}");
        stitch_slice(&mut pano, lo, hi, &hot, centers[1], SPAN_PANO, uh, off);
        fill_panorama_gaps(&mut pano);
        assert!(pano.iter().all(|v| (v - -100.0).abs() < 0.01), "no step left at the seam");
    }

    const SPAN_PANO: f64 = 2e6;

    /// Deterministic noise for the passband tests, uniform in ±`amp` dB.
    struct Lcg(u64);

    impl Lcg {
        fn next(&mut self, amp: f32) -> f32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            ((self.0 >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0) * amp
        }

        fn below(&mut self, n: usize) -> usize {
            ((self.next(0.5) + 0.5) * n as f32) as usize % n.max(1)
        }
    }

    /// A receiver's passband as it shows on the noise floor: up towards the
    /// edges, a little tilted — a hammock some 3 dB deep across the trusted
    /// part.
    fn hammock(i: usize, n: usize) -> f32 {
        let x = (i as f32 - n as f32 / 2.0) / (n as f32 / 2.0);
        3.0 * x * x + 1.5 * x.powi(4) + 0.6 * x
    }

    #[test]
    fn a_receivers_passband_is_learned_through_the_carriers() {
        // Four slices a sweep, six sweeps: stations at fixed frequencies (so
        // each comes back to some bin every sweep), a few short-lived ones in
        // every slice, and a gain that jumps by up to ±3 dB from slice to
        // slice as an AGC would.
        let n = 1024;
        let stride = (n as f64 * 0.7) as usize;
        let mut rng = Lcg(7);
        let stations: Vec<usize> = (0..12).map(|k| 60 + k * 250).collect();
        let mut shape = PassbandShape::default();
        let mut last = (Vec::new(), Vec::new(), 0);
        for _sweep in 0..6 {
            for k in 0..4 {
                let gain = rng.next(3.0);
                let mut truth = vec![-100.0f32; n];
                for &a in &stations {
                    if let Some(i) = a.checked_sub(k * stride).filter(|&i| i < n) {
                        truth[i] = -60.0;
                    }
                }
                for _ in 0..3 {
                    truth[rng.below(n)] = -50.0;
                }
                let noise: Vec<f32> = (0..n).map(|_| rng.next(0.5)).collect();
                let db: Vec<f32> =
                    (0..n).map(|i| truth[i] + hammock(i, n) + noise[i] + gain).collect();
                shape.learn(&db, SPAN_PANO, USABLE_HALF);
                last = (db, truth, k);
            }
        }
        let est = shape.shape().expect("24 slices are plenty");
        let (lo, hi) =
            (n / 2 - (n as f64 * USABLE_HALF) as usize, n / 2 + (n as f64 * USABLE_HALF) as usize);
        let err: Vec<f32> = (lo..hi).map(|i| est[i] - hammock(i, n)).collect();
        let spread = err.iter().copied().fold(f32::MIN, f32::max)
            - err.iter().copied().fold(f32::MAX, f32::min);
        assert!(spread < 1.0, "the estimate is the hammock to within ±0.5 dB: {spread:.2} dB");

        let (mut db, truth, _) = last;
        let raw = db.clone();
        shape.flatten(&mut db);
        let floor: Vec<f32> = (lo..hi).filter(|&i| truth[i] < -90.0).map(|i| db[i]).collect();
        let mut sorted = floor.clone();
        sorted.sort_by(f32::total_cmp);
        let mid = sorted[sorted.len() / 2];
        let raw_floor: Vec<f32> = (lo..hi).filter(|&i| truth[i] < -90.0).map(|i| raw[i]).collect();
        let raw_p2p = raw_floor.iter().copied().fold(f32::MIN, f32::max)
            - raw_floor.iter().copied().fold(f32::MAX, f32::min);
        let p2p = sorted[sorted.len() - 1] - sorted[0];
        assert!(raw_p2p > 2.5, "the hammock was there to take out: {raw_p2p:.2} dB");
        // The noise alone is 1 dB peak to peak; the hammock adds next to none.
        assert!(p2p < 1.5, "the floor is flat after: {p2p:.2} dB peak to peak");
        for i in (lo..hi).filter(|&i| truth[i] > -70.0) {
            assert!(db[i] > mid + 30.0, "the carrier in bin {i} survives: {} over {mid}", db[i]);
        }
    }

    #[test]
    fn a_passband_estimate_waits_for_enough_slices_and_starts_over_on_a_new_fft() {
        let n = 512;
        let db: Vec<f32> = (0..n).map(|i| -100.0 + hammock(i, n)).collect();
        let mut shape = PassbandShape::default();
        for _ in 0..PASSBAND_MIN_SLICES - 1 {
            shape.learn(&db, SPAN_PANO, USABLE_HALF);
        }
        let mut out = db.clone();
        shape.flatten(&mut out);
        assert_eq!(out, db, "too few slices: left alone");
        shape.learn(&db, SPAN_PANO, USABLE_HALF);
        assert!(shape.ready());
        shape.flatten(&mut out);
        assert_ne!(out, db, "enough: flattened");
        // Another FFT size, another span: a different curve.
        let wider: Vec<f32> = (0..2 * n).map(|i| -100.0 + hammock(i, 2 * n)).collect();
        shape.learn(&wider, SPAN_PANO, USABLE_HALF);
        assert!(!shape.ready(), "a new FFT size starts the estimate over");
        let mut shape = PassbandShape::default();
        for _ in 0..PASSBAND_MIN_SLICES {
            shape.learn(&db, SPAN_PANO, USABLE_HALF);
        }
        shape.learn(&db, SPAN_PANO * 2.0, USABLE_HALF);
        assert!(!shape.ready(), "a new span starts it over");
    }

    #[test]
    fn a_flattened_panorama_has_no_scallops_and_keeps_its_carrier() {
        // 0..7 MHz from a 2 MHz front end with a hammock in every slice and
        // one carrier at 3.3 MHz, stitched as the engine does: the slice
        // levelled against the one before it at the overlap, six sweeps.
        let (lo, hi) = (0.0, 7e6);
        let n = 1024;
        let (uh, stride) = panorama_geometry(0.8);
        let centers = slice_centers_with(lo, hi, SPAN_PANO, uh, stride);
        assert!(centers.len() >= 4, "{centers:?}");
        let bin_hz = SPAN_PANO / n as f64;
        let carrier = 3.3e6;
        let mut rng = Lcg(11);
        let mut shape = PassbandShape::default();
        let sweep = |shape: &mut PassbandShape, rng: &mut Lcg, flatten: bool| {
            let mut pano = vec![f32::NAN; panorama_bins(lo, hi, SPAN_PANO, n)];
            for (k, &c) in centers.iter().enumerate() {
                let mut db: Vec<f32> =
                    (0..n).map(|i| -100.0 + hammock(i, n) + rng.next(0.2)).collect();
                let i = ((carrier - (c - SPAN_PANO / 2.0)) / bin_hz) as usize;
                if i < n {
                    db[i] = -50.0;
                }
                shape.learn(&db, SPAN_PANO, uh);
                if flatten {
                    shape.flatten(&mut db);
                }
                let off = k
                    .checked_sub(1)
                    .and_then(|p| {
                        let win = (c - SPAN_PANO * uh, centers[p] + SPAN_PANO * uh);
                        level_offset_db(&pano, lo, hi, &db, c, SPAN_PANO, uh, win)
                    })
                    .filter(|o| o.abs() >= 1.0)
                    .unwrap_or(0.0);
                stitch_slice(&mut pano, lo, hi, &db, c, SPAN_PANO, uh, off);
            }
            fill_panorama_gaps(&mut pano);
            pano
        };
        for _ in 0..5 {
            sweep(&mut shape, &mut rng, false);
        }
        let p2p = |pano: &[f32]| {
            let m = pano.len();
            let at = ((carrier - lo) / (hi - lo) * m as f64) as usize;
            let floor: Vec<f32> = (0..m).filter(|&k| k.abs_diff(at) > 3).map(|k| pano[k]).collect();
            floor.iter().copied().fold(f32::MIN, f32::max)
                - floor.iter().copied().fold(f32::MAX, f32::min)
        };
        let mut bare_shape = shape.clone();
        let bare = sweep(&mut bare_shape, &mut rng, false);
        let flat = sweep(&mut shape, &mut rng, true);
        assert!(p2p(&bare) > 2.0, "scalloped as stitched: {:.2} dB", p2p(&bare));
        assert!(p2p(&flat) < 1.0, "flat once flattened: {:.2} dB", p2p(&flat));
        let m = flat.len();
        let at = ((carrier - lo) / (hi - lo) * m as f64) as usize;
        let peak =
            flat[at.saturating_sub(2)..(at + 3).min(m)].iter().copied().fold(f32::MIN, f32::max);
        assert!(peak > -55.0, "the carrier is still there: {peak:.1} dB");
    }
}
