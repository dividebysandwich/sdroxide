// SPDX-License-Identifier: GPL-3.0-or-later
//
// A port of fldigi's src/rsid/rsid.cxx and src/rsid/rsid_defs.cxx.
//
// Copyright (C) 2008-2014 Dave Freese, W1HKJ
// Copyright (C) 2009-2012 Stelios Bounanos, M0GLD
// Copyright (C) 2012 John Douyere, VK2ETA
//
// This program is free software: you can redistribute it and/or modify it
// under the terms of the GNU General Public License as published by the Free
// Software Foundation, either version 3 of the License, or (at your option)
// any later version. It is distributed WITHOUT ANY WARRANTY. See the GNU
// General Public License for more details: <https://www.gnu.org/licenses/>.

//! RSID: the Reed-Solomon mode identifier used by fldigi.
//!
//! Before a transmission, fldigi can send a short burst of 15 tones. The tones
//! encode a number that names the mode (for example 57 for MFSK16). The
//! receiver finds the burst anywhere in its band, so it learns both the
//! mode and the frequency of the signal that follows.
//!
//! Some modes need a second burst. The first burst then carries the code
//! ESCAPE, and the second burst, sent a little later, carries a code from a
//! second table.
//!
//! This is a port of fldigi's `rsid.cxx` and `rsid_defs.cxx` (GPL-3.0-or-later,
//! W1HKJ, M0GLD, VK2ETA). The tone grid, the code tables and the search are
//! the same, so bursts work in both directions with fldigi.
//!
//! The file only needs `num-complex` and `rustfft`. It does not use other
//! modules of this crate, so other programs can copy it as it is.
//!
//! How it works:
//! - fldigi works at 11025 Hz. One symbol lasts 1024 samples there (about
//!   93 ms). The tone spacing is 11025 / 1024 Hz (about 10.8 Hz). 16 tones
//!   fit in 172 Hz. The transmitter makes its tones directly at the output
//!   rate.
//! - A burst is 5 symbols of silence, 15 tones and 5 symbols of silence.
//!   With a second burst, 10 symbols of silence and 15 more tones come
//!   before the final silence.
//! - The receiver, [`RsidIqRx`], takes complex IQ from a wideband receiver
//!   and finds the bursts of all stations in the window at once. Every half
//!   symbol it takes an FFT whose bins are half a tone wide, as fldigi's
//!   2048 bins at 11025 Hz. For every bin it notes which of the 16 tones
//!   above it is the strongest. It then compares the last 15 symbols with
//!   the codes in the tables and accepts a code with at most one wrong
//!   symbol. To make this fast, it looks up each place's tones in an index
//!   of the codes, instead of comparing every code at every place.

use std::sync::Arc;

use num_complex::Complex;
use rustfft::{Fft, FftPlanner};

/// The rate all RSID work is done at.
pub const RSID_RATE: f64 = 11025.0;
/// Samples per symbol at [`RSID_RATE`].
const SYMBOL_LEN: usize = 1024;
/// Symbols in one burst.
const NSYMBOLS: usize = 15;
/// Spectrum rows of one burst: two per symbol, because the FFT moves half a
/// symbol.
const NTIMES: usize = NSYMBOLS * 2;
/// Rows kept from before the burst, two symbols. See [`Search::steady`].
const BEFORE: usize = 4;
/// FFT length.
const FFT_LEN: usize = 2048;
/// How far the FFT moves each time.
const HOP: usize = 512;
/// Distance between two tones, in Hz.
pub const RSID_TONE_SPACING: f64 = RSID_RATE / SYMBOL_LEN as f64;
/// Length of one symbol, in seconds.
pub const RSID_SYMBOL_SECS: f64 = SYMBOL_LEN as f64 / RSID_RATE;

/// Code of the first-table entry that announces a second burst.
pub const RSID_ESCAPE: u16 = 6;
/// Code for "end of transmission".
pub const RSID_EOT: u16 = 263;

/// One known RSID code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RsidId {
    /// The number the burst carries.
    pub code: u16,
    /// `true` if the code is from the second table. Such a code is sent as a
    /// second burst after a burst with [`RSID_ESCAPE`].
    pub extended: bool,
    /// fldigi's name for the mode, for example `"MFSK16"`.
    pub name: &'static str,
}

/// The first table, from fldigi's `rsid_defs.cxx`. It also holds ESCAPE and
/// EOT, because the receiver must find those too.
const TABLE_1: &[(u16, &str)] = &[
    (263, "EOT"),
    (6, "ESCAPE"),
    (1, "BPSK31"),
    (110, "QPSK31"),
    (2, "BPSK63"),
    (3, "QPSK63"),
    (4, "BPSK125"),
    (5, "QPSK125"),
    (126, "BPSK250"),
    (127, "QPSK250"),
    (173, "BPSK500"),
    (183, "PSK125R"),
    (186, "PSK250R"),
    (187, "PSK500R"),
    (7, "PSKFEC31"),
    (8, "PSK10"),
    (9, "MT63_500_LG"),
    (10, "MT63_500_ST"),
    (11, "MT63_500_VST"),
    (12, "MT63_1000_LG"),
    (13, "MT63_1000_ST"),
    (14, "MT63_1000_VST"),
    (15, "MT63_2000_LG"),
    (17, "MT63_2000_ST"),
    (18, "MT63_2000_VST"),
    (19, "PSKAM10"),
    (20, "PSKAM31"),
    (21, "PSKAM50"),
    (22, "PSK63F"),
    (23, "PSK220F"),
    (24, "CHIP64"),
    (25, "CHIP128"),
    (26, "CW"),
    (27, "CCW_OOK_12"),
    (28, "CCW_OOK_24"),
    (29, "CCW_OOK_48"),
    (30, "CCW_FSK_12"),
    (31, "CCW_FSK_24"),
    (33, "CCW_FSK_48"),
    (34, "PACTOR1_FEC"),
    (113, "PACKET_110"),
    (35, "PACKET_300"),
    (36, "PACKET_1200"),
    (37, "RTTY_ASCII_7"),
    (38, "RTTY_ASCII_8"),
    (39, "RTTY_45"),
    (40, "RTTY_50"),
    (41, "RTTY_75"),
    (42, "AMTOR_FEC"),
    (43, "THROB_1"),
    (44, "THROB_2"),
    (45, "THROB_4"),
    (46, "THROBX_1"),
    (47, "THROBX_2"),
    (146, "THROBX_4"),
    (204, "CONTESTIA_4_125"),
    (55, "CONTESTIA_4_250"),
    (54, "CONTESTIA_4_500"),
    (255, "CONTESTIA_4_1000"),
    (254, "CONTESTIA_4_2000"),
    (169, "CONTESTIA_8_125"),
    (49, "CONTESTIA_8_250"),
    (52, "CONTESTIA_8_500"),
    (117, "CONTESTIA_8_1000"),
    (247, "CONTESTIA_8_2000"),
    (275, "CONTESTIA_16_250"),
    (50, "CONTESTIA_16_500"),
    (53, "CONTESTIA_16_1000"),
    (259, "CONTESTIA_16_2000"),
    (51, "CONTESTIA_32_1000"),
    (201, "CONTESTIA_32_2000"),
    (194, "CONTESTIA_64_500"),
    (193, "CONTESTIA_64_1000"),
    (191, "CONTESTIA_64_2000"),
    (56, "VOICE"),
    (60, "MFSK8"),
    (57, "MFSK16"),
    (147, "MFSK32"),
    (148, "MFSK11"),
    (152, "MFSK22"),
    (61, "RTTYM_8_250"),
    (62, "RTTYM_16_500"),
    (63, "RTTYM_32_1000"),
    (65, "RTTYM_8_500"),
    (66, "RTTYM_16_1000"),
    (67, "RTTYM_4_500"),
    (68, "RTTYM_4_250"),
    (119, "RTTYM_8_1000"),
    (170, "RTTYM_8_125"),
    (203, "OLIVIA_4_125"),
    (75, "OLIVIA_4_250"),
    (74, "OLIVIA_4_500"),
    (229, "OLIVIA_4_1000"),
    (238, "OLIVIA_4_2000"),
    (163, "OLIVIA_8_125"),
    (69, "OLIVIA_8_250"),
    (72, "OLIVIA_8_500"),
    (116, "OLIVIA_8_1000"),
    (214, "OLIVIA_8_2000"),
    (70, "OLIVIA_16_500"),
    (73, "OLIVIA_16_1000"),
    (234, "OLIVIA_16_2000"),
    (71, "OLIVIA_32_1000"),
    (221, "OLIVIA_32_2000"),
    (211, "OLIVIA_64_2000"),
    (76, "PAX"),
    (77, "PAX2"),
    (78, "DOMINOF"),
    (79, "FAX"),
    (81, "SSTV"),
    (84, "DOMINOEX_4"),
    (85, "DOMINOEX_5"),
    (86, "DOMINOEX_8"),
    (87, "DOMINOEX_11"),
    (88, "DOMINOEX_16"),
    (90, "DOMINOEX_22"),
    (92, "DOMINOEX_4_FEC"),
    (93, "DOMINOEX_5_FEC"),
    (97, "DOMINOEX_8_FEC"),
    (98, "DOMINOEX_11_FEC"),
    (99, "DOMINOEX_16_FEC"),
    (101, "DOMINOEX_22_FEC"),
    (104, "FELD_HELL"),
    (105, "PSK_HELL"),
    (106, "HELL_80"),
    (107, "FM_HELL_105"),
    (108, "FM_HELL_245"),
    (114, "MODE_141A"),
    (123, "DTMF"),
    (125, "ALE400"),
    (131, "FDMDV"),
    (132, "JT65_A"),
    (134, "JT65_B"),
    (135, "JT65_C"),
    (136, "THOR_4"),
    (137, "THOR_8"),
    (138, "THOR_16"),
    (139, "THOR_5"),
    (143, "THOR_11"),
    (145, "THOR_22"),
    (153, "CALL_ID"),
    (155, "PACKET_PSK1200"),
    (156, "PACKET_PSK250"),
    (159, "PACKET_PSK63"),
    (172, "MODE_188_110A_8N1"),
];

/// The second table, from fldigi's `rsid_defs.cxx`. These codes are sent as
/// a second burst after ESCAPE.
const TABLE_2: &[(u16, &str)] = &[
    (450, "PSK63RX4"),
    (457, "PSK63RX5"),
    (458, "PSK63RX10"),
    (460, "PSK63RX20"),
    (462, "PSK63RX32"),
    (467, "PSK125RX4"),
    (497, "PSK125RX5"),
    (513, "PSK125RX10"),
    (519, "PSK125X12"),
    (522, "PSK125RX12"),
    (527, "PSK125RX16"),
    (529, "PSK250RX2"),
    (533, "PSK250RX3"),
    (539, "PSK250RX5"),
    (541, "PSK250X6"),
    (545, "PSK250RX6"),
    (551, "PSK250RX7"),
    (553, "PSK500RX2"),
    (558, "PSK500RX3"),
    (564, "PSK500RX4"),
    (566, "PSK500X2"),
    (569, "PSK500X4"),
    (570, "PSK1000"),
    (580, "PSK1000R"),
    (587, "PSK1000X2"),
    (595, "PSK1000RX2"),
    (604, "PSK800RX2"),
    (610, "PSK800X2"),
    (620, "MFSK64"),
    (625, "MFSK128"),
    (639, "THOR25x4"),
    (649, "THOR50x1"),
    (653, "THOR50x2"),
    (658, "THOR100"),
    (2119, "THOR32"),
    (2156, "THOR44"),
    (2157, "THOR56"),
    (713, "THOR25"),
    (662, "DOMINOEX_44"),
    (681, "DOMINOEX_88"),
    (687, "MFSK31"),
    (691, "DOMINOEX_MICRO"),
    (693, "THOR_MICRO"),
    (1026, "MFSK64L"),
    (1029, "MFSK128L"),
    (1066, "PSK8P125"),
    (1071, "PSK8P250"),
    (1076, "PSK8P500"),
    (1047, "PSK8P1000"),
    (1037, "PSK8P125F"),
    (1038, "PSK8P250F"),
    (1043, "PSK8P500F"),
    (1078, "PSK8P1000F"),
    (1058, "PSK8P1200F"),
    (1239, "PSK8P125FL"),
    (2052, "PSK8P250FL"),
    (2053, "OFDM500F"),
    (2094, "OFDM7F0F"),
    (1171, "IFKP"),
];

impl RsidId {
    /// Every known code: first the first table, then the second.
    pub fn all() -> impl Iterator<Item = RsidId> {
        let t1 = TABLE_1.iter().map(|&(code, name)| RsidId { code, extended: false, name });
        let t2 = TABLE_2.iter().map(|&(code, name)| RsidId { code, extended: true, name });
        t1.chain(t2)
    }

    /// Find a code by fldigi's name, for example `"MFSK16"`. Case does not matter.
    pub fn by_name(name: &str) -> Option<RsidId> {
        Self::all().find(|id| id.name.eq_ignore_ascii_case(name))
    }

    /// Find a code by its number and table.
    pub fn by_code(code: u16, extended: bool) -> Option<RsidId> {
        Self::all().find(|id| id.code == code && id.extended == extended)
    }
}

// ─────────────────────────────── code ───────────────────────────────

/// Multiplication table of GF(16), from fldigi.
#[rustfmt::skip]
const SQUARES: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9,10,11,12,13,14,15,
    0, 2, 4, 6, 8,10,12,14, 9,11,13,15, 1, 3, 5, 7,
    0, 3, 6, 5,12,15,10, 9, 1, 2, 7, 4,13,14,11, 8,
    0, 4, 8,12, 9,13, 1, 5,11,15, 3, 7, 2, 6,10,14,
    0, 5,10,15,13, 8, 7, 2, 3, 6, 9,12,14,11, 4, 1,
    0, 6,12,10, 1, 7,13,11, 2, 4,14, 8, 3, 5,15, 9,
    0, 7,14, 9, 5, 2,11,12,10,13, 4, 3,15, 8, 1, 6,
    0, 8, 9, 1,11, 3, 2,10,15, 7, 6,14, 4,12,13, 5,
    0, 9,11, 2,15, 6, 4,13, 7,14,12, 5, 8, 1, 3,10,
    0,10,13, 7, 3, 9,14, 4, 6,12,11, 1, 5,15, 8, 2,
    0,11,15, 4, 7,12, 8, 3,14, 5, 1,10, 9, 2, 6,13,
    0,12, 1,13, 2,14, 3,15, 4, 8, 5, 9, 6,10, 7,11,
    0,13, 3,14, 6,11, 5, 8,12, 1,15, 2,10, 7, 9, 4,
    0,14, 5,11,10, 4,15, 1,13, 3, 8, 6, 7, 9, 2,12,
    0,15, 7, 8,14, 1, 9, 6, 5,10, 2,13,11, 4,12, 3,
];

/// Coefficients of the code's generator, from fldigi.
const INDICES: [u8; 12] = [2, 4, 8, 9, 11, 15, 7, 14, 5, 10, 13, 3];

/// Turn a code number into its 15 tone numbers (each 0 to 15).
pub fn rsid_encode(code: u16) -> [u8; NSYMBOLS] {
    let mut s = [0u8; NSYMBOLS];
    s[0] = (code >> 8) as u8;
    s[1] = ((code >> 4) & 0x0f) as u8;
    s[2] = (code & 0x0f) as u8;
    for &ix in &INDICES {
        for j in (1..NSYMBOLS).rev() {
            s[j] = s[j - 1] ^ SQUARES[((s[j] as usize) << 4) + ix as usize];
        }
        s[0] = SQUARES[((s[0] as usize) << 4) + ix as usize];
    }
    s
}

// ─────────────────────────────── transmit ───────────────────────────────

/// Makes the audio of an RSID burst.
///
/// Create it with the mode to announce, then call [`RsidTx::next_block`]
/// until it returns 0. The audio starts and ends with silence, as in fldigi.
pub struct RsidTx {
    rate: f64,
    /// Remaining parts of the burst.
    parts: Vec<Part>,
    part: usize,
    /// Samples already written in the current symbol.
    pos: usize,
    /// Samples per symbol at the output rate.
    sym_len: usize,
    phase: f64,
    amp: f32,
}

#[derive(Clone, Copy)]
enum Part {
    /// One symbol of silence.
    Silence,
    /// One tone, as a frequency in Hz.
    Tone(f64),
    /// Start of a new burst: the phase starts at zero, as in fldigi.
    PhaseReset,
}

impl RsidTx {
    /// Prepare the burst for `id`, centered on `center_hz` in the audio.
    ///
    /// `reverse` flips the tone order. Use it on LSB, so the burst looks the
    /// same on the air as on USB. `amp` is the peak level (0.0 to 1.0).
    pub fn new(rate: f64, center_hz: f64, id: RsidId, reverse: bool, amp: f32) -> Self {
        let base = center_hz - 7.0 * RSID_TONE_SPACING;
        let tone_hz = |t: u8| {
            let t = if reverse { 15 - t } else { t };
            base + t as f64 * RSID_TONE_SPACING
        };
        let mut parts = Vec::new();
        let push_burst = |parts: &mut Vec<Part>, code: u16| {
            parts.push(Part::PhaseReset);
            for t in rsid_encode(code) {
                parts.push(Part::Tone(tone_hz(t)));
            }
        };
        parts.extend(std::iter::repeat_n(Part::Silence, 5));
        if id.extended {
            push_burst(&mut parts, RSID_ESCAPE);
            parts.extend(std::iter::repeat_n(Part::Silence, 10));
        }
        push_burst(&mut parts, id.code);
        parts.extend(std::iter::repeat_n(Part::Silence, 5));
        RsidTx {
            rate,
            parts,
            part: 0,
            pos: 0,
            sym_len: (RSID_SYMBOL_SECS * rate).floor() as usize,
            phase: 0.0,
            amp,
        }
    }

    /// Total length of the burst in samples.
    pub fn len_samples(&self) -> usize {
        let syms = self.parts.iter().filter(|p| !matches!(p, Part::PhaseReset)).count();
        syms * self.sym_len
    }

    /// `true` when all audio has been written.
    pub fn is_done(&self) -> bool {
        self.part >= self.parts.len()
    }

    /// Fill `out` with the next samples. Returns how many were written. Fewer
    /// than `out.len()` means the burst has ended.
    pub fn next_block(&mut self, out: &mut [f32]) -> usize {
        let mut n = 0;
        while n < out.len() && self.part < self.parts.len() {
            match self.parts[self.part] {
                Part::PhaseReset => {
                    self.phase = 0.0;
                    self.part += 1;
                    continue;
                }
                Part::Silence => {
                    let take = (self.sym_len - self.pos).min(out.len() - n);
                    out[n..n + take].fill(0.0);
                    n += take;
                    self.pos += take;
                }
                Part::Tone(hz) => {
                    let inc = std::f64::consts::TAU * hz / self.rate;
                    let take = (self.sym_len - self.pos).min(out.len() - n);
                    for o in &mut out[n..n + take] {
                        self.phase += inc;
                        if self.phase > std::f64::consts::TAU {
                            self.phase -= std::f64::consts::TAU;
                        }
                        *o = self.amp * self.phase.sin() as f32;
                    }
                    n += take;
                    self.pos += take;
                }
            }
            if self.pos >= self.sym_len {
                self.pos = 0;
                self.part += 1;
            }
        }
        n
    }

    /// The whole burst in one buffer.
    pub fn burst(mut self) -> Vec<f32> {
        let mut out = vec![0.0; self.len_samples()];
        let n = self.next_block(&mut out);
        out.truncate(n);
        out
    }
}

// ─────────────────────────────── receive ───────────────────────────────

/// A burst the receiver found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RsidEvent {
    /// The mode it announces.
    pub id: RsidId,
    /// Frequency of the burst's center, in Hz. The signal that follows is
    /// centered here. fldigi computes it the same way; it is accurate to
    /// about ±3 Hz. It is the distance from the center of the IQ window.
    pub freq_hz: f64,
}

/// Finds RSID bursts in complex IQ, in a window as wide as its sample rate.
///
/// This is for a wideband receiver: it finds the bursts of every station in
/// the window, not only in the audio of one receiver. The FFT is as long as
/// needed to keep fldigi's bin width in Hz. The IQ must not be mirrored: a
/// tone higher up on the band must be higher in the IQ.
pub struct RsidIqRx {
    rate: f64,
    /// FFT length, about `rate / 5.4 Hz`.
    n: usize,
    /// How far the FFT moves each time: half a symbol.
    hop: usize,
    input: Vec<Complex<f32>>,
    fft: Arc<dyn Fft<f64>>,
    window: Vec<f64>,
    buf: Vec<Complex<f64>>,
    ampl: Vec<f64>,
    search: Search,
    bin_low: usize,
    bin_high: usize,
    /// Bursts found in the last few hops: the code, bin, strength, hops ago,
    /// and whether it was already reported or dropped. See
    /// [`RsidIqRx::step`] for why.
    recent: Vec<(RsidId, usize, f64, usize, bool)>,
}

/// Hops a found burst waits before it is reported, and is remembered: its
/// mirror image may be found a hop or two before or after it.
const MIRROR_HOPS: usize = 4;
/// A mirror image is found at most this many hops before or after its burst.
const MIRROR_MAX_HOPS_APART: usize = 2;
/// A mirror image is at least this much weaker than its burst (power, 10 dB).
/// Real IQ balance gives 20 dB or more. Two real bursts closer in strength
/// are both kept.
const MIRROR_MIN_RATIO: f64 = 10.0;

impl RsidIqRx {
    /// A receiver for IQ at `rate` samples per second. It searches the whole
    /// window, except a little at both edges.
    pub fn new(rate: f64) -> Self {
        // Bins of FFT_LEN at RSID_RATE: half a tone wide. An FFT length with
        // only small prime factors is much faster, and a bin that is up to
        // 0.5 % off still keeps the 16 tones of a burst on their bins.
        let n = smooth_len(rate * FFT_LEN as f64 / RSID_RATE);
        let hop = (rate * HOP as f64 / RSID_RATE).round() as usize;
        let fft = FftPlanner::new().plan_fft_forward(n);
        let mut rx = RsidIqRx {
            rate,
            n,
            hop,
            input: Vec::with_capacity(n + hop * 2),
            fft,
            window: hamming(n),
            buf: vec![Complex::new(0.0, 0.0); n],
            ampl: vec![0.0; n],
            search: Search::new(n),
            bin_low: 3,
            bin_high: n - 32,
            recent: Vec::new(),
        };
        rx.reset();
        rx
    }

    /// Search only for bursts whose center is between `low_hz` and `high_hz`,
    /// measured from the center of the window.
    pub fn set_band(&mut self, low_hz: f64, high_hz: f64) {
        let per_bin = self.n as f64 / self.rate;
        let half = (self.n / 2) as f64;
        // The search names the bin where the lowest tone is, 15 bins below
        // the center.
        let to_bin = |hz: f64| (hz * per_bin + half - NSYMBOLS as f64).clamp(0.0, self.n as f64);
        self.bin_low = (to_bin(low_hz) as usize).clamp(3, self.n - 32);
        self.bin_high = (to_bin(high_hz) as usize + NTIMES).clamp(3, self.n - 32);
    }

    /// How many symbols may be wrong in a burst that is still accepted. fldigi
    /// offers 0, 1 (its default) or 2. More finds weaker bursts, but also
    /// finds bursts in noise that are not there.
    pub fn set_max_errors(&mut self, n: usize) {
        self.search.max_errors = n.min(2);
    }

    /// Forget all IQ. Call this after the window moved.
    pub fn reset(&mut self) {
        self.input.clear();
        self.search.reset();
        self.recent.clear();
    }

    /// Feed IQ. Returns the bursts found in it.
    pub fn process(&mut self, iq: &[Complex<f32>]) -> Vec<RsidEvent> {
        let mut events = Vec::new();
        self.input.extend_from_slice(iq);
        while self.input.len() >= self.n {
            self.step(&mut events);
            self.input.drain(..self.hop);
        }
        events
    }

    fn step(&mut self, events: &mut Vec<RsidEvent>) {
        for (i, c) in self.buf.iter_mut().enumerate() {
            let s = self.input[i];
            let w = self.window[i];
            *c = Complex::new(s.re as f64 * w, s.im as f64 * w);
        }
        self.fft.process(&mut self.buf);
        // Put the lowest frequency in bin 0.
        let half = self.n / 2;
        for (i, a) in self.ampl.iter_mut().enumerate() {
            *a = self.buf[(i + self.n - half) % self.n].norm_sqr();
        }
        let range = (3, self.n - 32);
        let band = (self.bin_low, self.bin_high);
        let found = self.search.step(&self.ampl, range, band);

        // A receiver with imperfect IQ balance shows a weak mirror image of
        // every signal, on the other side of the center. The mirror of a burst
        // has its tones in the opposite order, and that is often another valid
        // code. So of two bursts that are mirror images of each other, only
        // the stronger one is real. The mirror can be found a hop before or
        // after the burst, so a burst waits a few hops before it is reported.
        // A mirror is much weaker and comes at the same time; two real bursts
        // that only happen to lie mirrored are both kept.
        let ampl = &self.ampl;
        let strength = |b: usize| ampl[b..b + NTIMES + 2].iter().cloned().fold(0.0, f64::max);
        for (id, b) in found {
            self.recent.push((id, b, strength(b), 0, false));
        }
        // A burst from `b` to `b + NTIMES` has its mirror from `2 * half - b -
        // NTIMES` up. A part of the mirror, a few bins off, can also read as a
        // code, so all of the mirror's width counts.
        let mirror = |b: usize| (2 * half).saturating_sub(b + NTIMES);
        let weaker: Vec<bool> = self
            .recent
            .iter()
            .map(|&(_, b, p, age, _)| {
                self.recent.iter().any(|&(_, ob, op, oage, _)| {
                    ob.abs_diff(mirror(b)) <= NTIMES
                        && oage.abs_diff(age) <= MIRROR_MAX_HOPS_APART
                        && op > p * MIRROR_MIN_RATIO
                })
            })
            .collect();
        // Decided once, after the wait: reported, or dropped as a mirror.
        for (r, weaker) in self.recent.iter_mut().zip(weaker) {
            let (id, b, _, age, decided) = r;
            if !*decided && *age >= MIRROR_HOPS {
                *decided = true;
                if !weaker {
                    // The center is tone 7, 14 bins above the lowest tone,
                    // as in fldigi.
                    let bin = *b as f64 + (NSYMBOLS - 1) as f64 - half as f64;
                    events.push(RsidEvent { id: *id, freq_hz: bin * self.rate / self.n as f64 });
                }
            }
            *age += 1;
        }
        self.recent.retain(|r| r.3 <= 2 * MIRROR_HOPS);
    }
}

/// Marks a bucket that holds no tone: cleared after a burst was found there.
const NO_TONE: u8 = u8::MAX;
/// The search splits each code into this many parts. With at most two wrong
/// symbols, at least one part is right. So a place can only match codes that
/// have one part exactly as seen there, and a table finds those quickly.
const PARTS: usize = 3;
/// Symbols in one part.
const PART_LEN: usize = NSYMBOLS / PARTS;
/// Hops to wait for a second burst after ESCAPE: 10 symbols of silence, 15
/// tones and 2 symbols to spare, two hops per symbol.
const ESCAPE_WAIT_HOPS: usize = 27 * 2;

/// The codes of one table, with an index for each part of a code.
struct Codes {
    list: Vec<(RsidId, [u8; NSYMBOLS])>,
    /// For each part: the tones of that part, packed by [`part_key`], and the
    /// codes that have them.
    index: [std::collections::HashMap<u32, Vec<u16>>; PARTS],
    /// For each part: one bit per key, set if some code has it. Almost every
    /// place in the band has no code, and this tells it faster than the map.
    present: [Vec<u64>; PARTS],
}

impl Codes {
    fn new(extended: bool) -> Self {
        let list: Vec<_> = RsidId::all()
            .filter(|id| id.extended == extended)
            .map(|id| (id, rsid_encode(id.code)))
            .collect();
        let mut index: [std::collections::HashMap<u32, Vec<u16>>; PARTS] = Default::default();
        let mut present: [Vec<u64>; PARTS] = Default::default();
        for slot in &mut present {
            *slot = vec![0; (1 << (4 * PART_LEN)) / 64];
        }
        for (n, (_, tones)) in list.iter().enumerate() {
            for p in 0..PARTS {
                let key = part_key(|i| tones[p * PART_LEN + i]).unwrap();
                index[p].entry(key).or_default().push(n as u16);
                present[p][key as usize / 64] |= 1 << (key % 64);
            }
        }
        Codes { list, index, present }
    }
}

/// The tones of one part in one number, or `None` if a bucket holds no tone.
fn part_key(tone: impl Fn(usize) -> u8) -> Option<u32> {
    let mut key = 0u32;
    for i in 0..PART_LEN {
        let t = tone(i);
        if t > 15 {
            return None;
        }
        key = key << 4 | t as u32;
    }
    Some(key)
}

/// The search over the spectra of [`RsidIqRx`]. It can find several bursts
/// at once, at different frequencies.
struct Search {
    /// For each of the last `BEFORE + NTIMES` spectra and each bin: which of
    /// the 16 tones from this bin upward was the strongest.
    buckets: Vec<Vec<u8>>,
    codes1: Codes,
    codes2: Codes,
    /// ESCAPE bursts that wait for their second burst: the bin where ESCAPE
    /// was found, and the hops left to wait. The second burst is sent on the
    /// same frequency, so it is only searched for there.
    pending: Vec<(usize, usize)>,
    max_errors: usize,
}

impl Search {
    fn new(nbins: usize) -> Self {
        Search {
            buckets: vec![vec![NO_TONE; nbins]; BEFORE + NTIMES],
            codes1: Codes::new(false),
            codes2: Codes::new(true),
            pending: Vec::new(),
            max_errors: 1,
        }
    }

    fn reset(&mut self) {
        for row in &mut self.buckets {
            row.fill(NO_TONE);
        }
        self.pending.clear();
    }

    /// Take in one more spectrum and return the bursts that end in it, with
    /// the bin of their lowest tone. `range` is where buckets are computed,
    /// `band` where bursts may start.
    fn step(
        &mut self,
        ampl: &[f64],
        range: (usize, usize),
        band: (usize, usize),
    ) -> Vec<(RsidId, usize)> {
        self.buckets.rotate_left(1);
        let last = &mut self.buckets[BEFORE + NTIMES - 1];
        last.fill(NO_TONE);
        calculate_buckets(ampl, last, range.0, range.1 - NTIMES);
        calculate_buckets(ampl, last, range.0 + 1, range.1 - NTIMES);

        let mut found = Vec::new();

        // Second bursts first. A little room for a drifting signal: two bins
        // are about 11 Hz.
        let mut pending = std::mem::take(&mut self.pending);
        pending.retain_mut(|(bin, hops)| {
            *hops -= 1;
            let near = (bin.saturating_sub(2), *bin + 3 + NTIMES);
            let best = self.matches(true, near).into_iter().min_by_key(|m| m.0);
            if let Some((_, id, b)) = best {
                found.push((id, b));
                return false;
            }
            *hops > 0
        });

        // First bursts, but not where a second burst is awaited or was just
        // found: the codes of the second table are also codes of the first,
        // and a burst seen a few bins off can look like another code.
        let busy: Vec<usize> =
            pending.iter().map(|&(b, _)| b).chain(found.iter().map(|f| f.1)).collect();
        let mut first: Vec<_> = self
            .matches(false, band)
            .into_iter()
            .filter(|&(_, _, b)| busy.iter().all(|&p| b.abs_diff(p) > NTIMES))
            .collect();
        for &(_, b) in &found {
            self.clear(b);
        }
        // One burst matches at a few neighbouring bins. Keep the best of them.
        first.sort_by_key(|&(d, _, b)| (d, b));
        let mut kept: Vec<(RsidId, usize)> = Vec::new();
        for (_, id, b) in first {
            if kept.iter().any(|&(_, k)| b.abs_diff(k) <= NTIMES) {
                continue;
            }
            kept.push((id, b));
        }
        for &(id, b) in &kept {
            self.clear(b);
            if id.code == RSID_ESCAPE {
                pending.push((b, ESCAPE_WAIT_HOPS));
            } else {
                found.push((id, b));
            }
        }
        self.pending = pending;
        found
    }

    /// Every code with at most `max_errors` wrong symbols, starting at a bin
    /// in `band`: wrong symbols, the code, the bin.
    fn matches(&self, extended: bool, band: (usize, usize)) -> Vec<(usize, RsidId, usize)> {
        let codes = if extended { &self.codes2 } else { &self.codes1 };
        let mut out = Vec::new();
        let mut seen: Vec<u16> = Vec::new();
        for bin in band.0..band.1.saturating_sub(NTIMES) {
            seen.clear();
            for (p, map) in codes.index.iter().enumerate() {
                let tone = |i: usize| self.buckets[BEFORE + 2 * (p * PART_LEN + i) + 1][bin];
                let Some(key) = part_key(tone) else { continue };
                if codes.present[p][key as usize / 64] & 1 << (key % 64) == 0 {
                    continue;
                }
                let Some(list) = map.get(&key) else { continue };
                for &n in list {
                    if seen.contains(&n) {
                        continue;
                    }
                    seen.push(n);
                    let (id, tones) = &codes.list[n as usize];
                    let d = self.distance(bin, tones);
                    if d <= self.max_errors && !self.steady(bin, tones) {
                        out.push((d, *id, bin));
                    }
                }
            }
        }
        out
    }

    /// Clear the buckets of a burst found at `bin`, over its whole width, so
    /// it is not found again in the next spectra, at this bin or a few bins
    /// off as another code. Other frequencies keep their history.
    fn clear(&mut self, bin: usize) {
        let lo = bin.saturating_sub(NTIMES);
        for row in &mut self.buckets {
            let hi = (bin + NTIMES + 1).min(row.len());
            row[lo..hi].fill(NO_TONE);
        }
    }

    /// True if `tones` is one tone repeated and that tone was already there
    /// before the burst. That is a steady carrier, not a burst: a real burst
    /// starts after at least five symbols of silence.
    ///
    /// Only THOR25 has such a code (fifteen times tone 9). Without this check
    /// any carrier in the passband reads as THOR25 while the decoder waits for
    /// a second burst.
    fn steady(&self, bin: usize, tones: &[u8; NSYMBOLS]) -> bool {
        let t = tones[0];
        tones.iter().all(|&x| x == t) && self.buckets[..BEFORE].iter().all(|row| row[bin] == t)
    }

    /// Wrong symbols between the code and the tones seen at `bin`. Stops
    /// counting once it is above the limit.
    fn distance(&self, bin: usize, tones: &[u8; NSYMBOLS]) -> usize {
        let mut d = 0;
        for (i, &t) in tones.iter().enumerate() {
            if self.buckets[BEFORE + 2 * i + 1][bin] != t {
                d += 1;
                if d > self.max_errors {
                    break;
                }
            }
        }
        d
    }
}

/// A Hamming window, as fldigi uses.
fn hamming(n: usize) -> Vec<f64> {
    (0..n).map(|i| 0.54 - 0.46 * (std::f64::consts::TAU * i as f64 / n as f64).cos()).collect()
}

/// The length closest to `target` that has no prime factor above 7.
fn smooth_len(target: f64) -> usize {
    let smooth = |mut n: usize| {
        for p in [2, 3, 5, 7] {
            while n.is_multiple_of(p) {
                n /= p;
            }
        }
        n == 1
    };
    let t = target.round() as usize;
    (0..t).flat_map(|d| [t + d, t - d]).find(|&n| n > 0 && smooth(n)).unwrap_or(t)
}

/// For every second bin from `begin` to `end`: which of the 16 tones from
/// this bin upward (every second bin) is the strongest. Same as fldigi's
/// `CalculateBuckets`, including its sliding maximum.
fn calculate_buckets(spec: &[f64], out: &mut [u8], begin: usize, end: usize) {
    let mut amp_max = 0.0;
    let mut i_max = begin as isize - 2;
    let mut i = begin;
    while i < end {
        if i_max == i as isize - 2 {
            // The old maximum left the window: search the whole window again.
            amp_max = spec[i];
            i_max = i as isize;
            let mut j = i + 2;
            while j < i + NTIMES + 2 {
                if spec[j] > amp_max {
                    amp_max = spec[j];
                    i_max = j as isize;
                }
                j += 2;
            }
        } else {
            // Only the new bin at the top of the window can be a new maximum.
            let j = i + NTIMES;
            if spec[j] > amp_max {
                amp_max = spec[j];
                i_max = j as isize;
            }
        }
        out[i] = ((i_max - i as isize) >> 1) as u8;
        i += 2;
    }
}

// ─────────────────────────────── tests ───────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    /// Small random generator, so the tests need no crate.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((self.0 >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
        }
        /// Roughly Gaussian noise with standard deviation 1.
        fn gauss(&mut self) -> f32 {
            (0..12).map(|_| self.next()).sum::<f32>() * 0.5
        }
    }

    /// Real audio as complex IQ with only the upper side of its spectrum: the
    /// audio's 0 Hz is the center of the IQ window. Without the lower side
    /// there is no mirror image of the burst.
    fn analytic(audio: &[f32]) -> Vec<Complex<f32>> {
        let n = audio.len();
        let mut planner = FftPlanner::new();
        let mut buf: Vec<Complex<f64>> =
            audio.iter().map(|&s| Complex::new(s as f64, 0.0)).collect();
        planner.plan_fft_forward(n).process(&mut buf);
        for (k, c) in buf.iter_mut().enumerate() {
            *c *= if k == 0 || 2 * k == n {
                1.0
            } else if 2 * k < n {
                2.0
            } else {
                0.0
            };
        }
        planner.plan_fft_inverse(n).process(&mut buf);
        buf.iter()
            .map(|c| Complex::new((c.re / n as f64) as f32, (c.im / n as f64) as f32))
            .collect()
    }

    /// Run real audio through [`RsidIqRx`], as analytic IQ.
    fn run(rate: f64, audio: &[f32]) -> Vec<RsidEvent> {
        let mut rx = RsidIqRx::new(rate);
        // Feed in odd block sizes, as a sound card would.
        analytic(audio).chunks(777).flat_map(|c| rx.process(c)).collect()
    }

    fn with_padding(rate: f64, burst: Vec<f32>) -> Vec<f32> {
        let pad = vec![0.0; (rate * 0.5) as usize];
        let mut a = pad.clone();
        a.extend(burst);
        a.extend(vec![0.0; (rate * 2.0) as usize]);
        a
    }

    #[test]
    fn encode_matches_known_tones() {
        // The code puts the number in the first three symbols before the
        // check symbols are added, so code 0 gives all zeros.
        assert_eq!(rsid_encode(0), [0; 15]);
        // Every code in the tables must give a different tone pattern.
        let all: Vec<_> = RsidId::all().map(|id| rsid_encode(id.code)).collect();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    #[test]
    fn codes_are_far_apart() {
        // A Reed-Solomon code with 12 check symbols: two codes differ in at
        // least 13 places. That is why one wrong symbol is safe.
        let all: Vec<_> = RsidId::all().map(|id| rsid_encode(id.code)).collect();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                let d = a.iter().zip(b).filter(|(x, y)| x != y).count();
                assert!(d >= 13, "distance {d}");
            }
        }
    }

    #[test]
    fn loopback_every_code() {
        let rate = 8000.0;
        for id in RsidId::all().filter(|id| id.code != RSID_ESCAPE) {
            let audio = with_padding(rate, RsidTx::new(rate, 1500.0, id, false, 0.5).burst());
            let ev = run(rate, &audio);
            assert_eq!(ev.len(), 1, "{}: {ev:?}", id.name);
            assert_eq!(ev[0].id, id);
            assert!((ev[0].freq_hz - 1500.0).abs() < 6.0, "{}: {}", id.name, ev[0].freq_hz);
        }
    }

    #[test]
    fn loopback_at_48k_off_grid_with_noise() {
        let rate = 48000.0;
        let mut rng = Lcg(7);
        for (name, hz) in
            [("MFSK16", 731.3), ("BPSK31", 1234.5), ("OLIVIA_8_500", 2187.0), ("PSK8P250", 1003.0)]
        {
            let id = RsidId::by_name(name).unwrap();
            let mut audio = with_padding(rate, RsidTx::new(rate, hz, id, false, 0.1).burst());
            // Noise of the same power as the tone in a 3 kHz band: SNR about
            // -12 dB in 3 kHz, like a weak signal.
            let sigma = 0.1 / 2f32.sqrt() * (rate as f32 / 2.0 / 3000.0).sqrt() * 4.0;
            for s in &mut audio {
                *s += sigma * rng.gauss();
            }
            let ev = run(rate, &audio);
            assert_eq!(ev.len(), 1, "{name}: {ev:?}");
            assert_eq!(ev[0].id, id);
            assert!((ev[0].freq_hz - hz).abs() < 6.0, "{name}: {}", ev[0].freq_hz);
        }
    }

    /// A burst sent reversed, as on LSB, is found where the mirror puts it.
    #[test]
    fn loopback_reversed() {
        let rate = 12000.0;
        let id = RsidId::by_name("THOR_16").unwrap();
        let audio = with_padding(rate, RsidTx::new(rate, 1800.0, id, true, 0.5).burst());
        // LSB: the band is the mirror of the audio.
        let iq: Vec<_> = analytic(&audio).iter().map(|c| c.conj()).collect();
        let ev = run_iq(&mut RsidIqRx::new(rate), &iq);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].id, id);
        // Reversed, the middle tone is tone 8, not 7: in the mirror the burst
        // sits one tone spacing lower.
        let want = -1800.0 - RSID_TONE_SPACING;
        assert!((ev[0].freq_hz - want).abs() < 6.0, "{}", ev[0].freq_hz);
        // Not mirrored, the reversed burst is not a valid code.
        assert!(run(rate, &audio).iter().all(|e| e.id != id));
    }

    #[test]
    fn a_steady_carrier_is_not_thor25() {
        // ESCAPE starts the wait for a second burst. A carrier that is on the
        // whole time looks like THOR25, whose code is one tone repeated.
        let rate = 8000.0;
        let escape = RsidId::by_code(RSID_ESCAPE, false).unwrap();
        let mut audio = vec![0.0f32; (rate * 0.5) as usize];
        // Only the first burst: ESCAPE, then nothing but the carrier.
        let mut tx = RsidTx::new(rate, 1500.0, escape, false, 0.3);
        let mut first = vec![0.0f32; 20 * (RSID_SYMBOL_SECS * rate) as usize];
        tx.next_block(&mut first);
        audio.extend(first);
        audio.extend(vec![0.0f32; (rate * 4.0) as usize]);
        for (n, s) in audio.iter_mut().enumerate() {
            *s += 0.3 * (std::f32::consts::TAU * 2200.0 * n as f32 / rate as f32).sin();
        }
        let ev = run(rate, &audio);
        assert!(ev.is_empty(), "{ev:?}");
        // A real THOR25 burst is still found, also with the carrier on.
        let id = RsidId::by_name("THOR25").unwrap();
        let mut audio = with_padding(rate, RsidTx::new(rate, 1000.0, id, false, 0.3).burst());
        for (n, s) in audio.iter_mut().enumerate() {
            *s += 0.3 * (std::f32::consts::TAU * 2200.0 * n as f32 / rate as f32).sin();
        }
        let ev = run(rate, &audio);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].id, id);
    }

    #[test]
    fn the_second_burst_must_come_on_the_same_frequency() {
        let rate = 8000.0;
        let sym = (RSID_SYMBOL_SECS * rate) as usize;
        let escape = RsidId::by_code(RSID_ESCAPE, false).unwrap();
        let mfsk64 = RsidId::by_name("MFSK64").unwrap();
        // ESCAPE at 1000 Hz and the second burst's code at 2000 Hz: no match.
        let mut first = vec![0.0f32; 20 * sym];
        RsidTx::new(rate, 1000.0, escape, false, 0.3).next_block(&mut first);
        let mut second = RsidTx::new(rate, 2000.0, mfsk64, false, 0.3).burst();
        // Keep only its second burst: drop 5 + 15 + 10 symbols, as sent.
        second.drain(..30 * sym);
        let mut audio = vec![0.0f32; (rate * 0.5) as usize];
        audio.extend(first);
        audio.extend(vec![0.0f32; 5 * sym]);
        audio.extend(second);
        audio.extend(vec![0.0f32; (rate * 2.0) as usize]);
        assert!(run(rate, &audio).is_empty());
    }

    /// A burst as complex IQ at `rate`, centered `offset_hz` from the middle
    /// of the window, with silence around it.
    fn iq_burst(rate: f64, offset_hz: f64, id: RsidId, amp: f32) -> Vec<Complex<f32>> {
        let sym = rate * RSID_SYMBOL_SECS;
        let tones = rsid_encode(id.code);
        let mut out = vec![Complex::new(0.0f32, 0.0); (rate * 0.5) as usize];
        let mut phase = 0.0f64;
        for k in 0..(NSYMBOLS as f64 * sym) as usize {
            let t = tones[(k as f64 / sym) as usize] as f64;
            // Tone 7 sits on the center, as in the transmitter.
            let hz = offset_hz + (t - 7.0) * RSID_TONE_SPACING;
            phase += std::f64::consts::TAU * hz / rate;
            out.push(Complex::new(amp * phase.cos() as f32, amp * phase.sin() as f32));
        }
        out.extend(vec![Complex::new(0.0, 0.0); (rate * 2.0) as usize]);
        out
    }

    fn run_iq(rx: &mut RsidIqRx, iq: &[Complex<f32>]) -> Vec<RsidEvent> {
        iq.chunks(4096).flat_map(|c| rx.process(c)).collect()
    }

    #[test]
    fn iq_finds_two_bursts_at_once_in_a_wide_window() {
        let rate = 192_000.0;
        let mut rng = Lcg(3);
        let a = RsidId::by_name("MFSK16").unwrap();
        let b = RsidId::by_name("OLIVIA_8_500").unwrap();
        let mut iq = iq_burst(rate, -61_234.0, a, 0.1);
        for (s, t) in iq.iter_mut().zip(iq_burst(rate, 40_321.0, b, 0.1)) {
            *s += t + Complex::new(0.05 * rng.gauss(), 0.05 * rng.gauss());
        }
        let mut rx = RsidIqRx::new(rate);
        let mut ev = run_iq(&mut rx, &iq);
        ev.sort_by(|x, y| x.freq_hz.total_cmp(&y.freq_hz));
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert_eq!(ev[0].id, a);
        assert!((ev[0].freq_hz + 61_234.0).abs() < 6.0, "{}", ev[0].freq_hz);
        assert_eq!(ev[1].id, b);
        assert!((ev[1].freq_hz - 40_321.0).abs() < 6.0, "{}", ev[1].freq_hz);
    }

    #[test]
    fn iq_finds_every_code_and_the_second_burst() {
        let rate = 48_000.0;
        let escape = RsidId::by_code(RSID_ESCAPE, false).unwrap();
        for id in RsidId::all().filter(|id| !id.extended && id.code != RSID_ESCAPE).step_by(7) {
            let mut rx = RsidIqRx::new(rate);
            let ev = run_iq(&mut rx, &iq_burst(rate, 7_000.0, id, 0.3));
            assert_eq!(ev.len(), 1, "{}: {ev:?}", id.name);
            assert_eq!(ev[0].id, id);
        }
        // ESCAPE, 10 symbols of silence, then the code from the second table.
        let mfsk64 = RsidId::by_name("MFSK64").unwrap();
        let mut iq = iq_burst(rate, -5_000.0, escape, 0.3);
        // Keep ESCAPE and 5 symbols of silence; the second part brings 5 more.
        iq.truncate((rate * (0.5 + 20.0 * RSID_SYMBOL_SECS)) as usize);
        let mut second = iq_burst(rate, -5_000.0, mfsk64, 0.3);
        second.drain(..(rate * 0.5) as usize - (rate * 5.0 * RSID_SYMBOL_SECS) as usize);
        iq.extend(second);
        let mut rx = RsidIqRx::new(rate);
        let ev = run_iq(&mut rx, &iq);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].id, mfsk64);
    }

    #[test]
    fn iq_ignores_the_mirror_image() {
        // The mirror image of a burst has its tones in the opposite order. For
        // many codes that order is another valid code. Only the real burst
        // may be reported.
        let rate = 48_000.0;
        for name in ["MFSK16", "THOR_16", "DOMINOEX_11", "OLIVIA_8_500", "BPSK63"] {
            let id = RsidId::by_name(name).unwrap();
            assert!(!id.extended, "{name} needs a second burst");
            // The burst plus a mirror image 20 dB weaker, as from a receiver
            // with poor IQ balance.
            let iq: Vec<_> =
                iq_burst(rate, 1600.0, id, 0.3).iter().map(|&c| c + 0.1 * c.conj()).collect();
            let ev = run_iq(&mut RsidIqRx::new(rate), &iq);
            assert_eq!(ev.len(), 1, "{name}: {ev:?}");
            assert_eq!(ev[0].id, id);
            assert!(ev[0].freq_hz > 0.0);
        }
    }

    /// Two real bursts that happen to lie mirrored around the center, only
    /// 3 dB apart: both are reported. Only a much weaker one is a mirror.
    #[test]
    fn iq_keeps_two_real_bursts_in_mirror_places() {
        let rate = 48_000.0;
        let a = RsidId::by_name("MFSK16").unwrap();
        let b = RsidId::by_name("OLIVIA_8_500").unwrap();
        let mut iq = iq_burst(rate, 1600.0, a, 0.3);
        for (s, t) in iq.iter_mut().zip(iq_burst(rate, -1600.0, b, 0.3 * 0.71)) {
            *s += t;
        }
        let mut ev = run_iq(&mut RsidIqRx::new(rate), &iq);
        ev.sort_by(|x, y| x.freq_hz.total_cmp(&y.freq_hz));
        assert_eq!(ev.len(), 2, "{ev:?}");
        assert_eq!((ev[0].id, ev[1].id), (b, a));
    }

    /// The reported frequency has no bias: over a sweep of one tone spacing,
    /// the errors average out to below 1 Hz. What is left comes from the FFT
    /// length, which is rounded to a fast size. Each error alone is within
    /// about half a bin (5.4 Hz wide).
    #[test]
    fn the_frequency_has_no_bias() {
        let rate = 48_000.0;
        let id = RsidId::by_name("MFSK16").unwrap();
        let mut sum = 0.0;
        let steps = 20;
        for k in 0..steps {
            let hz = 1500.0 + RSID_TONE_SPACING * k as f64 / steps as f64;
            let audio = with_padding(rate, RsidTx::new(rate, hz, id, false, 0.3).burst());
            let ev = run(rate, &audio);
            assert_eq!(ev.len(), 1, "{hz}: {ev:?}");
            let err = ev[0].freq_hz - hz;
            assert!(err.abs() < 4.0, "{hz}: {err}");
            sum += err;
        }
        let mean = sum / steps as f64;
        assert!(mean.abs() < 1.0, "mean error {mean} Hz");
    }

    /// A strong signal elsewhere in the window does not hide a weak burst.
    /// Here the carrier is 70 dB stronger than the burst.
    #[test]
    fn iq_a_strong_signal_does_not_hide_a_weak_burst() {
        let rate = 48_000.0;
        let id = RsidId::by_name("MFSK16").unwrap();
        let mut iq = iq_burst(rate, 7_000.0, id, 0.001);
        for (n, s) in iq.iter_mut().enumerate() {
            let ph = std::f64::consts::TAU * -12_000.0 * n as f64 / rate;
            *s += Complex::new(3.16 * ph.cos() as f32, 3.16 * ph.sin() as f32);
        }
        let ev = run_iq(&mut RsidIqRx::new(rate), &iq);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].id, id);
    }

    #[test]
    fn iq_band_limits_the_search() {
        let rate = 48_000.0;
        let id = RsidId::by_name("MFSK16").unwrap();
        let iq = iq_burst(rate, 10_000.0, id, 0.3);
        let mut rx = RsidIqRx::new(rate);
        rx.set_band(-20_000.0, 5_000.0);
        assert!(run_iq(&mut rx, &iq).is_empty());
        rx.reset();
        rx.set_band(5_000.0, 15_000.0);
        assert_eq!(run_iq(&mut rx, &iq).len(), 1);
    }

    #[test]
    fn iq_noise_alone_finds_nothing() {
        let rate = 192_000.0;
        let mut rng = Lcg(11);
        let iq: Vec<_> =
            (0..(rate as usize * 20)).map(|_| Complex::new(rng.gauss(), rng.gauss())).collect();
        assert!(run_iq(&mut RsidIqRx::new(rate), &iq).is_empty());
    }

    /// How much time the wideband search takes. Run with `--ignored
    /// --nocapture` in a release build.
    #[test]
    #[ignore]
    fn iq_speed() {
        let rate = 192_000.0;
        let mut rng = Lcg(5);
        let secs = 30;
        let iq: Vec<_> =
            (0..(rate as usize * secs)).map(|_| Complex::new(rng.gauss(), rng.gauss())).collect();
        let mut rx = RsidIqRx::new(rate);
        let t = std::time::Instant::now();
        run_iq(&mut rx, &iq);
        let used = t.elapsed().as_secs_f64();
        println!(
            "FFT {} bins: {used:.2} s for {secs} s of IQ, {:.1} % of one core",
            rx.n,
            100.0 * used / secs as f64
        );
    }

    #[test]
    fn burst_length_matches_fldigi() {
        let rate = 8000.0;
        let sym = (RSID_SYMBOL_SECS * rate).floor() as usize;
        let one = RsidTx::new(rate, 1500.0, RsidId::by_name("BPSK31").unwrap(), false, 0.5);
        assert_eq!(one.len_samples(), (5 + 15 + 5) * sym);
        let two = RsidTx::new(rate, 1500.0, RsidId::by_name("MFSK64").unwrap(), false, 0.5);
        assert_eq!(two.len_samples(), (5 + 15 + 10 + 15 + 5) * sym);
    }
}

/// Checks recordings made with fldigi. Not run by default: set
/// `RSID_WAV_DIR` to a folder of 16-bit mono WAV files and run with
/// `--ignored --nocapture`.
#[cfg(test)]
mod fldigi_recordings {
    use super::*;

    fn read_wav(path: &std::path::Path) -> (f64, Vec<f32>) {
        let b = std::fs::read(path).unwrap();
        let rate = u32::from_le_bytes(b[24..28].try_into().unwrap()) as f64;
        let data = b.windows(4).position(|w| w == b"data").unwrap() + 8;
        let s = b[data..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_le_bytes(*c) as f32 / 32768.0)
            .collect();
        (rate, s)
    }

    #[test]
    #[ignore]
    fn decode_recordings() {
        let Ok(dir) = std::env::var("RSID_WAV_DIR") else { return };
        let mut files: Vec<_> =
            std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).collect();
        files.sort();
        for p in files.iter().filter(|p| p.extension().is_some_and(|e| e == "wav")) {
            let (rate, audio) = read_wav(p);
            // The audio as IQ: real audio has its spectrum on both sides.
            // Only the upper side is a valid burst.
            let iq: Vec<_> = audio.iter().map(|&s| Complex::new(s, 0.0)).collect();
            let mut rx = RsidIqRx::new(rate);
            let ev: Vec<_> = iq.chunks(4096).flat_map(|c| rx.process(c)).collect();
            let show: Vec<_> =
                ev.iter().map(|e| format!("{}@{:.1}", e.id.name, e.freq_hz)).collect();
            println!("RESULT {} {show:?}", p.file_name().unwrap().to_string_lossy());
        }
    }
    /// Writes bursts for playing into fldigi. Not run by default: set
    /// `RSID_OUT_DIR` and run with `--ignored`.
    #[test]
    #[ignore]
    fn write_bursts() {
        let Ok(dir) = std::env::var("RSID_OUT_DIR") else { return };
        let rate = 48000.0;
        let cases = [
            ("BPSK31", 1000.0),
            ("QPSK63", 1500.0),
            ("MFSK16", 700.0),
            ("OLIVIA_8_500", 1500.0),
            ("MT63_1000_LG", 1500.0),
            ("THOR_16", 2100.0),
            ("DOMINOEX_11", 1200.0),
            ("CONTESTIA_8_250", 900.0),
            ("RTTY_45", 1700.0),
            ("CW", 800.0),
            ("MFSK64", 1500.0),
            ("PSK8P250", 1300.0),
            ("PSK125RX4", 1600.0),
            ("THOR25x4", 1500.0),
            ("BPSK63", 2803.0),
        ];
        for (name, hz) in cases {
            let id = RsidId::by_name(name).unwrap();
            let mut a = vec![0.0; (rate * 0.5) as usize];
            a.extend(RsidTx::new(rate, hz, id, false, 0.5).burst());
            a.extend(vec![0.0; (rate * 1.0) as usize]);
            let mut b = Vec::new();
            let data = (a.len() * 2) as u32;
            b.extend(b"RIFF");
            b.extend((36 + data).to_le_bytes());
            b.extend(b"WAVEfmt ");
            b.extend(16u32.to_le_bytes());
            b.extend(1u16.to_le_bytes());
            b.extend(1u16.to_le_bytes());
            b.extend((rate as u32).to_le_bytes());
            b.extend((rate as u32 * 2).to_le_bytes());
            b.extend(2u16.to_le_bytes());
            b.extend(16u16.to_le_bytes());
            b.extend(b"data");
            b.extend(data.to_le_bytes());
            for s in a {
                b.extend(((s * 32767.0) as i16).to_le_bytes());
            }
            std::fs::write(format!("{dir}/{name}_{hz}.wav"), b).unwrap();
        }
    }
}
