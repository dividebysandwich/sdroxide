//! What an unknown burst looks like: its pulses and gaps, a guess at the line
//! code, and a flex spec that would decode it.
//!
//! rtl_433 has an analyser for exactly this (`-A`), but it prints to stderr and
//! nothing comes back to the caller, so this is the same idea written for the
//! ledger: slice the envelope (OOK) or the instantaneous frequency (FSK) into
//! runs, cluster the run lengths, and name the pattern the clusters make. The
//! names and the flex keys are rtl_433's own, so a suggestion pastes straight
//! into `rtl433_flex.conf` — see rtl_433's `docs/ANALYZE.md` for the method this
//! follows.
//!
//! It is a suggestion. A guess on one burst is often right for the simple
//! remotes and sensors this band is full of (fixed-width PWM, PPM) and needs a
//! human for anything with a preamble of its own timing or a Manchester code
//! that never repeats a symbol twice.

use sdroxide_dsp::Complex32 as C32;

/// What the analysis found.
#[derive(Debug, Clone, PartialEq)]
pub struct Analysis {
    /// rtl_433's modulation name: `OOK_PWM`, `OOK_PPM`, `OOK_PCM`, `OOK_MC_ZEROBIT`,
    /// `FSK_PCM`, `FSK_PWM`. Empty when nothing could be told.
    pub modulation: String,
    /// The line in words, for the ledger row: `OOK_PWM 400/1200 µs, 3×24 bits`.
    pub summary: String,
    /// A flex spec for `rtl433_flex.conf`, or empty.
    pub flex: String,
    /// Short and long symbol, µs, in rtl_433's sense for the modulation (PWM:
    /// pulses, PPM: gaps, PCM and Manchester: the base twice). 0 when unread.
    pub short_us: f64,
    pub long_us: f64,
    /// The bit rows, rtl_433 style (`{24}a5c3f0`), read with rtl_433's own
    /// conventions: PWM short pulse = 1, PPM long gap = 1, PCM pulse = 1. A
    /// Manchester burst is shown as its raw half-bit PCM.
    pub rows: Vec<String>,
}

/// Shortest run counted, µs. Shorter is ringing at an edge.
const MIN_RUN_US: f64 = 30.0;
/// Shortest symbol believed, µs. See the check in [`analyse`].
const MIN_SYMBOL_US: f64 = 80.0;
/// Shortest FSK symbol believed, µs, whatever the rate.
const MIN_FSK_SYMBOL_US: f64 = 8.0;
/// Two run lengths within this fraction of each other are one symbol.
const CLUSTER_TOL: f64 = 0.25;

/// Analyse a burst's channel samples at `rate_hz`, centred on the burst.
/// `name` becomes the flex decoder's name (`U7`).
pub fn analyse(chan: &[C32], rate_hz: f64, name: &str) -> Analysis {
    let none = Analysis {
        modulation: String::new(),
        summary: String::new(),
        flex: String::new(),
        short_us: 0.0,
        long_us: 0.0,
        rows: Vec::new(),
    };
    if chan.len() < 64 {
        return none;
    }
    let us = 1e6 / rate_hz;

    // OOK first: the envelope, smoothed over ~20 µs. Unsmoothed, the noise on
    // a weak burst crosses any threshold every few samples and the "pulses"
    // come out at the sample rate (first pass over the 433.92 MHz capture:
    // nearly every unknown read as OOK_PCM at 35 µs).
    let raw: Vec<f32> = chan.iter().map(|s| s.norm()).collect();
    let k = ((20.0 / us).round() as usize).max(1);
    let env = boxcar(&raw, k);
    let (ook_runs, ook_depth) = slice(&env);
    // FSK: the sign of the instantaneous frequency, only where there is signal.
    let peak = env.iter().copied().fold(0.0f32, f32::max);
    let gate = peak * 0.25;
    let fm: Vec<f32> = chan
        .windows(2)
        .map(|w| if w[1].norm() > gate { (w[1] * w[0].conj()).arg() } else { f32::NAN })
        .collect();

    // A carrier that is off for under a tenth of its burst is not keyed.
    let fsk = ook_depth < 0.1;
    let runs = if fsk { slice_fsk(&fm) } else { ook_runs };
    // OOK edges ring for tens of µs; an FSK chip can be 10 µs long.
    let min_run = if fsk { (3.0 * us).max(4.0) } else { MIN_RUN_US };
    let seq = clean(&runs, us, min_run);
    let pulses: Vec<f64> = seq.iter().filter(|r| r.0).map(|r| r.1).collect();
    let gaps: Vec<f64> = seq.iter().filter(|r| !r.0).map(|r| r.1).collect();
    if pulses.len() < 4 {
        return Analysis {
            summary: if fsk { "FSK, too few symbols".into() } else { "too few pulses".into() },
            ..none
        };
    }

    let pc = cluster(&pulses);
    // A gap ends a row (the frame repeats) when it is far longer than both the
    // pulses and the typical gap: PPM's long gap is twice its short one and
    // must not be read as a row break.
    let longest_pulse = pc.iter().map(|c| c.0).fold(0.0, f64::max);
    let median_gap = {
        let mut g = gaps.clone();
        g.sort_by(|a, b| a.total_cmp(b));
        g.get(g.len() / 2).copied().unwrap_or(0.0)
    };
    let row_break = (4.0 * longest_pulse).max(3.0 * median_gap);
    let in_row: Vec<f64> = gaps.iter().copied().filter(|&g| g < row_break).collect();
    let row_gaps: Vec<f64> = gaps.iter().copied().filter(|&g| g >= row_break).collect();
    let gc = cluster(&in_row);
    let rows = row_gaps.len() + 1;
    let bits = pulses.len() / rows.max(1);
    let reset = row_gaps
        .iter()
        .copied()
        .fold(f64::NAN, f64::min)
        .min(longest_pulse * 8.0)
        .max(in_row.iter().copied().fold(0.0, f64::max) * 1.5)
        .max(longest_pulse * 3.0);
    let gap_limit = in_row.iter().copied().fold(0.0, f64::max) * 1.3;

    let p = |i: usize| pc.get(i).map(|c| c.0).unwrap_or(0.0);
    let g = |i: usize| gc.get(i).map(|c| c.0).unwrap_or(0.0);
    let pre = if fsk { "FSK" } else { "OOK" };

    // Manchester: pulses and gaps in T and 2T only, on one base.
    let two_t = |c: &[(f64, usize)]| c.len() == 2 && (c[1].0 / c[0].0 - 2.0).abs() < 0.3;
    let mc = (pc.len() == 2 || gc.len() == 2)
        && (pc.len() == 1 || two_t(&pc))
        && (gc.len() == 1 || two_t(&gc))
        && (p(0) - g(0)).abs() < 0.3 * p(0).max(g(0));
    let (modulation, s, l) = if mc {
        (format!("{pre}_MC_ZEROBIT"), p(0).min(g(0)), p(0).min(g(0)))
    } else if pc.len() == 2 {
        // Two pulse widths: the width carries the bit (rtl_433: short = 1).
        (format!("{pre}_PWM"), p(0), p(1))
    } else if pc.len() == 1 && gc.len() == 2 && !fsk {
        // One pulse width, two gaps: the gap carries the bit.
        ("OOK_PPM".to_string(), g(0), g(1))
    } else {
        // Everything a multiple of one base: plain PCM.
        let base = pc.iter().chain(gc.iter()).map(|c| c.0).fold(f64::INFINITY, f64::min);
        (format!("{pre}_PCM"), base, base)
    };

    // OOK in these bands keys no faster than about 100 µs a symbol; a base far
    // under that is the slicer cutting noise, not a code. FSK runs far faster
    // (wireless M-Bus mode C/T: 10 µs a chip), and there the floor is what the
    // sample rate can resolve, six samples a symbol.
    let min_symbol = if fsk { (6.0 * us).max(MIN_FSK_SYMBOL_US) } else { MIN_SYMBOL_US };
    if s < min_symbol {
        return Analysis { summary: "no clear pulses".into(), ..none };
    }

    let summary = if s == l {
        format!("{modulation} {s:.0} µs, {rows}×{bits} symbols")
    } else {
        format!("{modulation} {s:.0}/{l:.0} µs, {rows}×{bits} bits")
    };
    // rtl_433's flex keys: n name, m modulation, s short, l long, r reset,
    // g gap limit. PWM/PPM need both widths; PCM wants short=long.
    let mut flex = if modulation.ends_with("MC_ZEROBIT") {
        format!("n={name},m={modulation},s={s:.0},l={l:.0},r={reset:.0}")
    } else {
        format!("n={name},m={modulation},s={s:.0},l={l:.0},r={reset:.0},g={gap_limit:.0}")
    };
    let rows = bit_rows(&seq, &modulation, s, l, row_break);
    // The row length it was seen with. Without it a flex decoder fires on any
    // burst of about the same keying: the first one made from the ledger
    // ("P8", OOK_PPM 1873/4133 µs) took 151 of the 573 bursts of the 433.92 MHz
    // capture, against 6 with `bits=24`. PWM and PPM only: there a row of the
    // analysis is a row of rtl_433's, which for PCM and Manchester it is not.
    if (modulation.ends_with("_PWM") || modulation.ends_with("_PPM"))
        && let Some(n) = modal_bits(&rows).filter(|&n| n >= 8)
    {
        flex.push_str(&format!(",bits={n}"));
    }
    Analysis { modulation, summary, flex, short_us: s, long_us: l, rows }
}

/// The most common row length among `{n}hex` rows.
fn modal_bits(rows: &[String]) -> Option<usize> {
    let mut counts: Vec<(usize, usize)> = Vec::new();
    for r in rows {
        let n: usize = r.strip_prefix('{')?.split('}').next()?.parse().ok()?;
        match counts.iter_mut().find(|c| c.0 == n) {
            Some(c) => c.1 += 1,
            None => counts.push((n, 1)),
        }
    }
    counts.into_iter().max_by_key(|c| (c.1, c.0)).map(|c| c.0)
}

/// The burst as bit rows, the way rtl_433 would slice it before a decoder
/// looks: a gap at or past `row_break` ends a row.
fn bit_rows(seq: &[(bool, f64)], modulation: &str, s: f64, l: f64, row_break: f64) -> Vec<String> {
    let mut rows: Vec<Vec<bool>> = vec![Vec::new()];
    let near_short = |x: f64| (x - s).abs() <= (x - l).abs();
    let pwm = modulation.ends_with("_PWM");
    let ppm = modulation == "OOK_PPM";
    for &(on, len) in seq {
        let row = rows.last_mut().expect("never empty");
        if !on && len >= row_break {
            rows.push(Vec::new());
            continue;
        }
        if pwm {
            if on {
                row.push(near_short(len));
            }
        } else if ppm {
            if !on {
                row.push(!near_short(len));
            }
        } else {
            // PCM, and Manchester shown as its half-bits: so many symbols of
            // this level as the run is long.
            let n = (len / s).round().max(1.0) as usize;
            row.extend(std::iter::repeat_n(on, n.min(64)));
        }
    }
    rows.retain(|r| !r.is_empty());
    rows.iter().map(|r| fmt_row(r)).collect()
}

/// `{24}a5c3f0`: the bit count, then the bits as hex, padded on the right.
fn fmt_row(bits: &[bool]) -> String {
    let mut out = format!("{{{}}}", bits.len());
    for nib in bits.chunks(4) {
        let mut v = 0u8;
        for (i, &b) in nib.iter().enumerate() {
            if b {
                v |= 8 >> i;
            }
        }
        out.push(char::from_digit(v as u32, 16).expect("nibble"));
    }
    out
}

/// Runs of high/low on an envelope: (high?, length in samples). And the share
/// of the burst the carrier is off, 0 (never: FSK or a plain carrier) to ~0.5.
fn slice(env: &[f32]) -> (Vec<(bool, usize)>, f32) {
    let mut v = env.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let lo = v[v.len() / 10];
    let hi = v[v.len() * 95 / 100];
    if hi <= 0.0 {
        return (Vec::new(), 0.0);
    }
    // How much of the burst, from its first strong sample to its last, the
    // carrier is off: a keyed carrier is off between its pulses, an FSK one
    // stays on. Measured inside the burst only — the margin around it is noise
    // whatever the modulation.
    let strong = |e: f32| e > hi * 0.3;
    let first = env.iter().position(|&e| strong(e));
    let last = env.iter().rposition(|&e| strong(e));
    let depth = match (first, last) {
        (Some(a), Some(b)) if b > a + 16 => {
            env[a..=b].iter().filter(|&&e| !strong(e)).count() as f32 / (b - a + 1) as f32
        }
        _ => 0.0,
    };
    // Halfway (in amplitude) between the noise and the carrier, but never
    // under three times the noise: a weak burst sliced near its noise is noise.
    let thr = ((lo + hi) / 2.0).max(lo * 3.0).min(hi * 0.8);
    (runs(env.iter().map(|&e| e > thr)), depth)
}

/// Runs of the frequency's sign while the signal is on.
fn slice_fsk(fm: &[f32]) -> Vec<(bool, usize)> {
    let on: Vec<f32> = fm.iter().copied().filter(|x| !x.is_nan()).collect();
    if on.len() < 16 {
        return Vec::new();
    }
    let mut v = on.clone();
    v.sort_by(|a, b| a.total_cmp(b));
    let mid = (v[v.len() / 10] + v[v.len() * 9 / 10]) / 2.0;
    runs(on.iter().map(|&x| x > mid))
}

/// Moving average over `k` samples, same length out.
fn boxcar(x: &[f32], k: usize) -> Vec<f32> {
    if k <= 1 {
        return x.to_vec();
    }
    let mut out = Vec::with_capacity(x.len());
    let mut sum = 0.0f32;
    for i in 0..x.len() {
        sum += x[i];
        if i >= k {
            sum -= x[i - k];
        }
        out.push(sum / (i + 1).min(k) as f32);
    }
    out
}

fn runs(it: impl Iterator<Item = bool>) -> Vec<(bool, usize)> {
    let mut out: Vec<(bool, usize)> = Vec::new();
    for b in it {
        match out.last_mut() {
            Some((s, n)) if *s == b => *n += 1,
            _ => out.push((b, 1)),
        }
    }
    out
}

/// The runs in µs, in order, without the leading and trailing gaps and
/// without runs too short to be symbols (merged into their neighbours).
fn clean(runs: &[(bool, usize)], us: f64, min_run_us: f64) -> Vec<(bool, f64)> {
    let min = (min_run_us / us).ceil() as usize;
    let mut clean: Vec<(bool, usize)> = Vec::new();
    for &(s, n) in runs {
        match clean.last_mut() {
            Some((ls, ln)) if *ls == s || n < min => *ln += n,
            _ => clean.push((s, n)),
        }
    }
    while clean.first().is_some_and(|r| !r.0) {
        clean.remove(0);
    }
    while clean.last().is_some_and(|r| !r.0) {
        clean.pop();
    }
    clean.into_iter().map(|(s, n)| (s, n as f64 * us)).collect()
}

/// Cluster lengths: sorted, a new cluster where one is more than `CLUSTER_TOL`
/// longer than the running mean. (mean, count), shortest first; clusters
/// holding under a tenth of the largest are dropped as glitches.
fn cluster(xs: &[f64]) -> Vec<(f64, usize)> {
    let mut v = xs.to_vec();
    v.sort_by(|a, b| a.total_cmp(b));
    let mut out: Vec<(f64, usize)> = Vec::new();
    for x in v {
        match out.last_mut() {
            Some((m, n)) if x <= *m * (1.0 + CLUSTER_TOL) => {
                *m = (*m * *n as f64 + x) / (*n + 1) as f64;
                *n += 1;
            }
            _ => out.push((x, 1)),
        }
    }
    let big = out.iter().map(|c| c.1).max().unwrap_or(0);
    out.retain(|c| c.1 * 10 >= big);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Keyed carrier: `bits` as PWM, short pulse = 1, at `rate`.
    fn pwm(bits: &[u8], short_us: f64, long_us: f64, period_us: f64, rate: f64) -> Vec<C32> {
        let s = |us: f64| (us * rate / 1e6) as usize;
        let mut v = vec![C32::new(0.001, 0.0); s(2000.0)];
        for &b in bits {
            let p = if b == 1 { short_us } else { long_us };
            v.extend(std::iter::repeat_n(C32::new(1.0, 0.0), s(p)));
            v.extend(std::iter::repeat_n(C32::new(0.001, 0.0), s(period_us - p)));
        }
        v.extend(std::iter::repeat_n(C32::new(0.001, 0.0), s(2000.0)));
        v
    }

    #[test]
    fn a_pwm_remote_is_named_and_timed() {
        let bits: Vec<u8> = (0..24).map(|i| ((0xA5C3F0u32 >> i) & 1) as u8).collect();
        let x = pwm(&bits, 400.0, 1200.0, 1600.0, 250_000.0);
        let a = analyse(&x, 250_000.0, "U1");
        assert_eq!(a.modulation, "OOK_PWM", "{a:?}");
        assert!(a.flex.starts_with("n=U1,m=OOK_PWM,s=400,l=1200"), "{}", a.flex);
        assert!(a.flex.ends_with(",bits=24"), "{}", a.flex);
        // Short pulse = 1, sent LSB first above: 0xA5C3F0 read backwards.
        let want: u32 = (0..24).fold(0, |acc, i| (acc << 1) | ((0xA5C3F0u32 >> i) & 1));
        assert_eq!(a.rows, vec![format!("{{24}}{want:06x}")], "{a:?}");
    }

    #[test]
    fn ppm_is_told_from_pwm() {
        // Fixed 500 µs pulse, gap 1000 or 2000 µs.
        let rate = 250_000.0;
        let s = |us: f64| (us * rate / 1e6) as usize;
        let mut x = vec![C32::new(0.001, 0.0); s(3000.0)];
        for i in 0..32 {
            x.extend(std::iter::repeat_n(C32::new(1.0, 0.0), s(500.0)));
            let gap = if (0xDEADBEEFu32 >> i) & 1 == 1 { 2000.0 } else { 1000.0 };
            x.extend(std::iter::repeat_n(C32::new(0.001, 0.0), s(gap)));
        }
        x.extend(std::iter::repeat_n(C32::new(1.0, 0.0), s(500.0)));
        x.extend(std::iter::repeat_n(C32::new(0.001, 0.0), s(3000.0)));
        let a = analyse(&x, rate, "U2");
        assert_eq!(a.modulation, "OOK_PPM", "{a:?}");
        assert!(a.flex.contains("s=1000") && a.flex.contains("l=2000"), "{}", a.flex);
        // Long gap = 1; 32 gaps, sent LSB first.
        let want: u32 = (0..32).fold(0, |acc, i| (acc << 1) | ((0xDEADBEEFu32 >> i) & 1));
        assert_eq!(a.rows, vec![format!("{{32}}{want:08x}")], "{a:?}");
    }

    #[test]
    fn fast_fsk_is_read_at_its_chip_rate() {
        // Wireless M-Bus mode T-like: 100 kchip/s, ±50 kHz, at 1.25 MS/s.
        let rate = 1_250_000.0;
        let mut x = vec![C32::new(0.0005, 0.0); 2000];
        let mut ph = 0.0f64;
        let bits: Vec<bool> = (0..400).map(|i| (0x5A3C_96E1u32 >> (i % 32)) & 1 == 1).collect();
        for &b in &bits {
            let f = if b { 50_000.0 } else { -50_000.0 };
            for _ in 0..(rate / 100_000.0) as usize {
                ph += std::f64::consts::TAU * f / rate;
                x.push(C32::new(ph.cos() as f32, ph.sin() as f32));
            }
        }
        x.extend(std::iter::repeat_n(C32::new(0.0005, 0.0), 2000));
        let a = analyse(&x, rate, "P");
        assert_eq!(a.modulation, "FSK_PCM", "{a:?}");
        assert!((a.short_us - 10.0).abs() < 1.5, "{a:?}");
    }
}
