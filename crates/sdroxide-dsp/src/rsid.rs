//! RSID: the Reed-Solomon mode identifier used by fldigi.
//!
//! Before a transmission, fldigi can send a short burst of 15 tones. The tones
//! encode a number that names the mode (for example 57 for MFSK16). The
//! receiver finds the burst anywhere in the audio band, so it learns both the
//! mode and the audio frequency of the signal that follows.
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
//! - All work is done at 11025 Hz. The receiver resamples its input to that
//!   rate. The transmitter makes its tones directly at the output rate.
//! - One symbol lasts 1024 samples at 11025 Hz (about 93 ms). The tone
//!   spacing is 11025 / 1024 Hz (about 10.8 Hz). 16 tones fit in 172 Hz.
//! - A burst is 5 symbols of silence, 15 tones and 5 symbols of silence.
//!   With a second burst, 10 symbols of silence and 15 more tones come
//!   before the final silence.
//! - The receiver takes an FFT of 2048 samples every 512 samples. For every
//!   bin it notes which of the 16 tones above it is the strongest. It then
//!   compares the last 15 symbols with every code in the tables and accepts
//!   a code with at most one wrong symbol.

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
/// Rows kept from before the burst, two symbols. See [`RsidRx::steady`].
const BEFORE: usize = 4;
/// FFT length.
const FFT_LEN: usize = 2048;
/// Bins we look at: the lower half of the FFT.
const NBINS: usize = FFT_LEN / 2;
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
    /// Audio frequency of the burst's center, in Hz. The signal that follows
    /// is centered here. fldigi computes it the same way; it is accurate to
    /// about ±3 Hz.
    pub freq_hz: f64,
}

/// Finds RSID bursts in audio.
///
/// Feed audio with [`RsidRx::process`]. It returns the bursts it found.
pub struct RsidRx {
    resampler: Resampler,
    /// Samples at [`RSID_RATE`]; the FFT uses the first `FFT_LEN`.
    input: Vec<f32>,
    fft: Arc<dyn Fft<f64>>,
    window: Vec<f64>,
    buf: Vec<Complex<f64>>,
    ampl: Vec<f64>,
    /// For each of the last `BEFORE + NTIMES` spectra and each bin: which of
    /// the 16 tones from this bin upward was the strongest.
    buckets: Vec<[u8; NBINS]>,
    /// Tone numbers of every code, table 1 and table 2.
    codes1: Vec<(RsidId, [u8; NSYMBOLS])>,
    codes2: Vec<(RsidId, [u8; NSYMBOLS])>,
    /// Hops left to wait for a second burst after ESCAPE. 0 means "not waiting".
    wait_hops: usize,
    /// The bin where ESCAPE was found. The second burst is sent on the same
    /// frequency, so it is only searched for there.
    escape_bin: usize,
    max_errors: usize,
    reverse: bool,
}

/// The bins [`RsidRx`] searches: 0 to about 5 kHz, as in fldigi.
const AUDIO_BIN_LOW: usize = 10;
const AUDIO_BIN_HIGH: usize = NBINS - 32;

impl RsidRx {
    /// A receiver for audio at `rate` Hz. It searches 0 to about 5 kHz.
    pub fn new(rate: f64) -> Self {
        let fft = FftPlanner::new().plan_fft_forward(FFT_LEN);
        let window = (0..FFT_LEN)
            .map(|i| 0.54 - 0.46 * (std::f64::consts::TAU * i as f64 / FFT_LEN as f64).cos())
            .collect();
        let codes = |extended: bool| {
            RsidId::all()
                .filter(|id| id.extended == extended)
                .map(|id| (id, rsid_encode(id.code)))
                .collect::<Vec<_>>()
        };
        let mut rx = RsidRx {
            resampler: Resampler::new(rate, RSID_RATE),
            input: Vec::with_capacity(FFT_LEN * 2),
            fft,
            window,
            buf: vec![Complex::new(0.0, 0.0); FFT_LEN],
            ampl: vec![0.0; NBINS],
            buckets: vec![[0u8; NBINS]; BEFORE + NTIMES],
            codes1: codes(false),
            codes2: codes(true),
            wait_hops: 0,
            escape_bin: 0,
            max_errors: 1,
            reverse: false,
        };
        rx.reset();
        rx
    }

    /// Set to `true` when the audio is mirrored, as on LSB.
    pub fn set_reverse(&mut self, reverse: bool) {
        self.reverse = reverse;
    }

    /// How many symbols may be wrong in a burst that is still accepted. fldigi
    /// offers 0, 1 (its default) or 2. More finds weaker bursts, but also
    /// finds bursts in noise that are not there.
    pub fn set_max_errors(&mut self, n: usize) {
        self.max_errors = n.min(2);
    }

    /// Forget all audio. Call this after tuning to another frequency.
    pub fn reset(&mut self) {
        self.input.clear();
        // fldigi starts with half an FFT of silence.
        self.input.resize(NBINS, 0.0);
        for row in &mut self.buckets {
            row.fill(0);
        }
        self.wait_hops = 0;
    }

    /// Feed audio. Returns the bursts found in it.
    pub fn process(&mut self, audio: &[f32]) -> Vec<RsidEvent> {
        let mut events = Vec::new();
        let input = &mut self.input;
        self.resampler.process(audio, |s| input.push(s));
        while self.input.len() >= FFT_LEN {
            if let Some(ev) = self.search() {
                events.push(ev);
            }
            if self.input.len() >= FFT_LEN {
                self.input.drain(..HOP);
            }
        }
        events
    }

    /// One FFT and one search, as fldigi's `cRsId::search`.
    fn search(&mut self) -> Option<RsidEvent> {
        for (i, c) in self.buf.iter_mut().enumerate() {
            *c = Complex::new(self.input[i] as f64 * self.window[i], 0.0);
        }
        self.fft.process(&mut self.buf);
        for i in 0..NBINS {
            let p = self.buf[i].norm_sqr();
            if self.reverse {
                self.ampl[NBINS - 1 - i] = p;
            } else {
                self.ampl[i] = p;
            }
        }

        self.buckets.rotate_left(1);
        let (low, high) = (3usize, NBINS - 32);
        let (low, high) = if self.reverse { (NBINS - high, NBINS - low) } else { (low, high) };
        let last = &mut self.buckets[BEFORE + NTIMES - 1];
        last.fill(0);
        calculate_buckets(&self.ampl, last, low, high - NTIMES);
        calculate_buckets(&self.ampl, last, low + 1, high - NTIMES);

        let (bin_low, bin_high) = if self.reverse {
            (NBINS - AUDIO_BIN_HIGH, NBINS - AUDIO_BIN_LOW)
        } else {
            (AUDIO_BIN_LOW, AUDIO_BIN_HIGH)
        };

        if self.wait_hops == 0 {
            let (id, bin) = self.best_match(false, bin_low, bin_high)?;
            if id.code == RSID_ESCAPE {
                // Wait for the second burst: 10 symbols of silence, 15 tones
                // and 2 symbols to spare, two hops per symbol.
                self.wait_hops = 27 * 2;
                self.escape_bin = bin;
                return None;
            }
            let ev = self.event(id, bin);
            self.reset();
            return Some(ev);
        }

        self.wait_hops -= 1;
        // The second burst comes on the same frequency as ESCAPE. A little
        // room for a drifting signal: two bins are about 11 Hz.
        let near_low = self.escape_bin.saturating_sub(2);
        let near_high = self.escape_bin + 3 + NTIMES;
        if let Some((id, bin)) = self.best_match(true, near_low, near_high) {
            let ev = self.event(id, bin);
            self.reset();
            return Some(ev);
        }
        if self.wait_hops == 0 {
            // No second burst came.
            self.reset();
        }
        None
    }

    fn event(&self, id: RsidId, bin: usize) -> RsidEvent {
        let bin = if self.reverse { NBINS as f64 - bin as f64 - 31.0 } else { bin as f64 };
        let freq_hz = (bin + NSYMBOLS as f64 - 0.5) * RSID_RATE / FFT_LEN as f64;
        RsidEvent { id, freq_hz }
    }

    /// The code with the fewest wrong symbols, and the bin where it starts.
    fn best_match(
        &self,
        extended: bool,
        bin_low: usize,
        bin_high: usize,
    ) -> Option<(RsidId, usize)> {
        let codes = if extended { &self.codes2 } else { &self.codes1 };
        // Ignore places more than 50 dB below the strongest signal. In clean
        // audio the resampler leaves a faint copy of a burst at another
        // frequency, and fldigi's search would find that copy too.
        let floor = self.ampl.iter().cloned().fold(0.0, f64::max) * 1e-5;
        let loud = |bin: usize| self.ampl[bin..bin + NTIMES + 2].iter().any(|&a| a >= floor);
        let mut best: Option<(usize, RsidId, usize)> = None;
        'codes: for (id, tones) in codes {
            for bin in bin_low..bin_high.saturating_sub(NTIMES) {
                let d = self.distance(bin, tones);
                if best.is_none_or(|(bd, _, _)| d < bd) && loud(bin) && !self.steady(bin, tones) {
                    best = Some((d, *id, bin));
                    if d == 0 {
                        continue 'codes;
                    }
                }
            }
        }
        match best {
            Some((d, id, bin)) if d <= self.max_errors => Some((id, bin)),
            _ => None,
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

/// For every second bin from `begin` to `end`: which of the 16 tones from
/// this bin upward (every second bin) is the strongest. Same as fldigi's
/// `CalculateBuckets`, including its sliding maximum.
fn calculate_buckets(spec: &[f64], out: &mut [u8; NBINS], begin: usize, end: usize) {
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

// ─────────────────────────────── resampler ───────────────────────────────

/// A simple resampler with a windowed sinc filter. Good enough for finding
/// tones; it keeps this file free of other dependencies.
struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Position of the next output sample, relative to `hist[0]`.
    t: f64,
    hist: Vec<f32>,
    /// Filter taps for `PHASES` fractional positions.
    table: Vec<[f32; TAPS]>,
    passthrough: bool,
}

const TAPS: usize = 32;
const PHASES: usize = 256;

impl Resampler {
    fn new(in_rate: f64, out_rate: f64) -> Self {
        let step = in_rate / out_rate;
        let passthrough = (step - 1.0).abs() < 1e-9;
        // Cut off a little below the lower of the two Nyquist frequencies.
        let fc = 0.45 / step.max(1.0);
        let half = TAPS as f64 / 2.0;
        let table = (0..PHASES)
            .map(|p| {
                let frac = p as f64 / PHASES as f64;
                let mut taps = [0f32; TAPS];
                let mut sum = 0.0;
                for (k, tap) in taps.iter_mut().enumerate() {
                    // Distance of this input sample from the output position.
                    let x = k as f64 - (half - 1.0) - frac;
                    let sinc = if x.abs() < 1e-12 {
                        2.0 * fc
                    } else {
                        (std::f64::consts::TAU * fc * x).sin() / (std::f64::consts::PI * x)
                    };
                    let w = 0.42
                        + 0.5 * (std::f64::consts::PI * x / half).cos()
                        + 0.08 * (std::f64::consts::TAU * x / half).cos();
                    let v = sinc * w.max(0.0);
                    *tap = v as f32;
                    sum += v;
                }
                for tap in &mut taps {
                    *tap /= sum as f32;
                }
                taps
            })
            .collect();
        Resampler { step, t: 0.0, hist: vec![0.0; TAPS], table, passthrough }
    }

    fn process(&mut self, input: &[f32], mut out: impl FnMut(f32)) {
        if self.passthrough {
            input.iter().for_each(|&s| out(s));
            return;
        }
        self.hist.extend_from_slice(input);
        // An output at position t needs input samples up to t + TAPS/2.
        while self.t + (TAPS as f64) < self.hist.len() as f64 {
            let base = self.t.floor() as usize;
            let frac = self.t - base as f64;
            let taps = &self.table[((frac * PHASES as f64) as usize).min(PHASES - 1)];
            let mut acc = 0.0f32;
            for (k, &h) in taps.iter().enumerate() {
                acc += self.hist[base + k] * h;
            }
            out(acc);
            self.t += self.step;
        }
        let used = self.t.floor() as usize;
        self.hist.drain(..used);
        self.t -= used as f64;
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

    fn run(rate: f64, audio: &[f32], reverse: bool) -> Vec<RsidEvent> {
        let mut rx = RsidRx::new(rate);
        rx.set_reverse(reverse);
        let mut ev = Vec::new();
        // Feed in odd block sizes, as a sound card would.
        for chunk in audio.chunks(777) {
            ev.extend(rx.process(chunk));
        }
        ev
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
            let ev = run(rate, &audio, false);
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
            let ev = run(rate, &audio, false);
            assert_eq!(ev.len(), 1, "{name}: {ev:?}");
            assert_eq!(ev[0].id, id);
            assert!((ev[0].freq_hz - hz).abs() < 6.0, "{name}: {}", ev[0].freq_hz);
        }
    }

    #[test]
    fn loopback_reversed() {
        let rate = 12000.0;
        let id = RsidId::by_name("THOR_16").unwrap();
        let audio = with_padding(rate, RsidTx::new(rate, 1800.0, id, true, 0.5).burst());
        let ev = run(rate, &audio, true);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].id, id);
        assert!((ev[0].freq_hz - 1800.0).abs() < 8.0, "{}", ev[0].freq_hz);
        // Without the flag the mirrored burst is not a valid code.
        assert!(run(rate, &audio, false).iter().all(|e| e.id != id));
    }

    #[test]
    fn noise_alone_finds_nothing() {
        let rate = 8000.0;
        let mut rng = Lcg(42);
        let audio: Vec<f32> = (0..(rate as usize * 60)).map(|_| 0.3 * rng.gauss()).collect();
        assert!(run(rate, &audio, false).is_empty());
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
        let ev = run(rate, &audio, false);
        assert!(ev.is_empty(), "{ev:?}");
        // A real THOR25 burst is still found, also with the carrier on.
        let id = RsidId::by_name("THOR25").unwrap();
        let mut audio = with_padding(rate, RsidTx::new(rate, 1000.0, id, false, 0.3).burst());
        for (n, s) in audio.iter_mut().enumerate() {
            *s += 0.3 * (std::f32::consts::TAU * 2200.0 * n as f32 / rate as f32).sin();
        }
        let ev = run(rate, &audio, false);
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
        assert!(run(rate, &audio, false).is_empty());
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
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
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
            let mut rx = RsidRx::new(rate);
            let ev: Vec<_> = audio.chunks(1000).flat_map(|c| rx.process(c)).collect();
            println!(
                "RESULT {} {:?}",
                p.file_name().unwrap().to_string_lossy(),
                ev.iter().map(|e| format!("{}@{:.1}", e.id.name, e.freq_hz)).collect::<Vec<_>>()
            );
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
