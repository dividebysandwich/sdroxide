//! NAVTEX: SITOR-B (ITU-R M.625 collective B-mode) at 100 baud, 170 Hz shift.
//!
//! The maritime safety broadcast every coast station in the world sends on
//! 518 kHz in English, on 490 kHz in the national language and on 4209.5 kHz in
//! the tropics. Navigational and meteorological warnings, search-and-rescue
//! bulletins, ice reports and pilot notices — one of the few utility services
//! still worth leaving a receiver on (issue #212).
//!
//! # What the mode is
//!
//! Frequency-shift keying, 170 Hz apart, 100 bits a second, in a **7-bit
//! constant-ratio alphabet**: every valid character has exactly four mark bits
//! and three space bits, so any single bit error makes a code that cannot
//! exist. That is the whole of the error *detection*, and the correction is
//! time diversity — **every character is sent twice, five character times
//! apart**, so the stream alternates between a leading copy and the repeat of a
//! character sent five slots earlier:
//!
//! ```text
//! N  ·  A  ·  U  N  T  A  I  U  C  T  A  I  L  C  _  A  _  L
//! ```
//!
//! ("NAUTICAL", with the odd slots five behind the even ones.) The two copies
//! are added bit by bit before a character is read, so one that is damaged in
//! both can still come through whole.
//!
//! # Why the front end is written out again
//!
//! It is the same shape as [`crate::rtty::RttyRx`]'s — mix, band-limit,
//! integrate two tones over a bit, decide against each tone's own recent level
//! — and it is deliberately not shared with it. RTTY's framing is asynchronous
//! start/stop and this is a continuous synchronous stream with no framing bits
//! at all, so only the front half would be common; and RTTY is a mode that
//! works, on the air, today. Refactoring underneath it to save eighty lines
//! here is a trade nobody asked for.

use std::collections::VecDeque;

use crate::Complex32;
use crate::fir::{ComplexFir, bandpass_taps};
use crate::rtty::Integrator;

/// The audio centre a NAVTEX signal is expected at, in Hz.
///
/// The two tones sit ±85 Hz either side. The channel frequencies are quoted as
/// the *assigned* frequency, which is this centre, so a receiver in USB tunes
/// its dial 1700 Hz below the channel — 516.300 kHz for the 518 kHz service —
/// and [`crate::Mode::Navtex`]'s tone offset is what does that arithmetic.
pub const NAVTEX_CENTER_HZ: f32 = 1700.0;
/// Shift between mark and space, in Hz.
pub const NAVTEX_SHIFT_HZ: f32 = 170.0;
/// Symbol rate.
pub const NAVTEX_BAUD: f64 = 100.0;

/// Bits in one character.
const BITS: usize = 7;
/// Character slots between a character and its repeat.
const FEC_CHARS: usize = 5;
/// Bits between a character and its repeat.
const FEC_BITS: usize = FEC_CHARS * BITS;
/// Bits between one leading character and the next: the stream alternates
/// leading copies and repeats, so a character's own slots are two apart.
const PAIR_BITS: usize = 2 * BITS;
/// Characters the phase search is run over.
const SYNC_SLOTS: usize = 12;
/// Bits held so a character can be decoded once its repeat has arrived, plus
/// the search window, plus as much again of the message in front of it.
const HISTORY_BITS: usize = FEC_BITS + BITS + PAIR_BITS * SYNC_SLOTS * 2;

// ─────────────────────────── CCIR 476 ───────────────────────────

/// Letter shift.
pub const CODE_LTRS: u8 = 0x5a;
/// Figure shift.
pub const CODE_FIGS: u8 = 0x36;
/// Idle "alpha" — one half of the phasing pair, and the filler a transmitter
/// sends between characters.
pub const CODE_ALPHA: u8 = 0x0f;
/// Idle "beta".
pub const CODE_BETA: u8 = 0x33;
/// Idle "rep" — the other half of the phasing pair.
pub const CODE_REP: u8 = 0x66;
/// Signal repetition (character 32).
pub const CODE_CHAR32: u8 = 0x6a;

/// The CCIR 476 alphabet: `(code, letter, figure)`.
///
/// Transcribed from the ITU-R M.476 table as fldigi's `navtex.cxx` carries it,
/// and checked by [`the_alphabet_is_a_constant_ratio_code`]: all thirty-five
/// seven-bit patterns with four mark bits are accounted for — twenty-nine
/// characters here and the six control codes above.
const ALPHABET: [(u8, char, char); 29] = [
    (0x17, 'J', '\''),
    (0x1b, 'F', '!'),
    (0x1d, 'C', ':'),
    (0x1e, 'K', '('),
    (0x27, 'W', '2'),
    (0x2b, 'Y', '6'),
    (0x2d, 'P', '0'),
    (0x2e, 'Q', '1'),
    (0x35, 'G', '&'),
    (0x39, 'M', '.'),
    (0x3a, 'X', '/'),
    (0x3c, 'V', ';'),
    (0x47, 'A', '-'),
    (0x4b, 'S', '\u{7}'),
    (0x4d, 'I', '8'),
    (0x4e, 'U', '7'),
    (0x53, 'D', '$'),
    (0x55, 'R', '4'),
    (0x56, 'E', '3'),
    (0x59, 'N', ','),
    (0x5c, ' ', ' '),
    (0x63, 'Z', '"'),
    (0x65, 'L', ')'),
    (0x69, 'H', '#'),
    (0x6c, '\n', '\n'),
    (0x71, 'O', '9'),
    (0x72, 'B', '?'),
    (0x74, 'T', '5'),
    (0x78, '\r', '\r'),
];

/// Whether a 7-bit pattern is a legal CCIR 476 code: four mark bits, three
/// space. Every single-bit error breaks this, which is what the alphabet is
/// for.
#[must_use]
pub fn is_valid_code(code: u8) -> bool {
    code < 0x80 && code.count_ones() == 4
}

/// The character a code stands for in the current shift, or `None` for a
/// control code (and for anything that is not a character at all).
#[must_use]
pub fn code_to_char(code: u8, figures: bool) -> Option<char> {
    ALPHABET.iter().find(|&&(c, _, _)| c == code).map(|&(_, l, f)| if figures { f } else { l })
}

/// The code for a character in the letter shift — the transmit side, and what
/// the tests synthesise with.
#[must_use]
pub fn char_to_code(ch: char) -> Option<u8> {
    let up = ch.to_ascii_uppercase();
    ALPHABET.iter().find(|&&(_, l, _)| l == up).map(|&(c, _, _)| c)
}

/// The code for a character in the figure shift.
#[must_use]
pub fn figure_to_code(ch: char) -> Option<u8> {
    ALPHABET.iter().find(|&&(_, _, f)| f == ch).map(|&(c, _, _)| c)
}

// ─────────────────────────── the receiver ───────────────────────────

/// The rate the receiver was designed at. Faster input is decimated to about
/// this in the front end; see [`NavtexRx::decim`].
const DESIGN_RATE: f64 = 8_000.0;

/// How far off the expected centre the tones are looked for.
///
/// Wide, and deliberately so. RTTY is tuned by the operator to a station they
/// can hear and adjust; NAVTEX is a published service on assigned frequencies
/// that every published tuning instruction rounds differently — 516.5 kHz,
/// 516.6 kHz, 1700 Hz below the channel — so the dial is routinely a couple of
/// hundred hertz from where the decoder expects the tones (issue #608).
const AFC_LIMIT_HZ: f32 = 350.0;
/// How long a stretch the tones are looked for in, and how often, while there
/// is no signal in phase.
const SEARCH_S: f64 = 1.0;
const SEARCH_EVERY_S: f64 = 0.25;
/// Half-width of the hump each keyed tone makes in the spectrum, in Hz.
const TONE_HUMP_HZ: f32 = 45.0;
/// How far a pair of tones has to stand out of the search range's median
/// before the receiver moves to it. Below this it stays where it last heard a
/// signal: every station on the channel is on the same frequency.
const SEARCH_OUTSTANDS: f32 = 2.0;
/// Once in phase the residual error is followed per sample at this gain, and an
/// error larger than the clamp is taken for noise.
const AFC_GAIN: f32 = 1.0e-4;
const AFC_CLAMP_HZ: f32 = 60.0;
/// The phase advance of a tone means nothing while the integrator straddles a
/// transition, so the loop waits this much of a bit after one.
const AFC_SETTLE: f32 = 0.25;

/// Tone envelopes, in bits: up in a quarter of one, down over sixteen, so a
/// tone that is merely not being keyed keeps its level.
const ENV_ATTACK_BITS: f32 = 0.25;
const ENV_RELEASE_BITS: f32 = 16.0;
/// The noise under them, the other way about.
const FLOOR_RISE_BITS: f32 = 48.0;

/// Bits the symbol timing is averaged over.
const TIMING_BITS: f32 = 60.0;

/// Half-width of the front-end band-pass, in Hz: both tones, the keying
/// sidebands of a 100-baud square wave, and the whole tuning range with a
/// margin.
fn front_end_hz() -> f64 {
    f64::from(NAVTEX_SHIFT_HZ / 2.0 + AFC_LIMIT_HZ + 20.0) + 2.0 * NAVTEX_BAUD
}

/// How alike the two copies have to be, over the search window, before the
/// stream is declared in phase: a correlation coefficient of the soft bits.
///
/// Noise averages zero with a spread of a tenth over the window's eighty-four
/// bits, and a wrong phase of a real signal the same; a signal with one bit in
/// ten wrong still scores 0.6.
const SYNC_CORR: f32 = 0.5;
/// Of the window's twenty-four codes, how many must also be legal. A noise code
/// is legal about one time in four, and one read a bit off its boundary not
/// much more often than one in three.
const SYNC_VALID: usize = 13;
/// The copies' likeness, averaged over [`LOSS_SLOTS`], below which the signal
/// has gone. Low: it only has to tell a bad signal from none.
const LOSS_CORR: f32 = 0.18;
/// Slots that average runs over: from a good signal to nothing it takes about
/// two seconds to fall through [`LOSS_CORR`].
const LOSS_SLOTS: f32 = 8.0;
/// Slots in a row the search may prefer another phase before it gets it.
const OUTVOTED_LIMIT: u32 = 6;
/// A character is lost when its least certain bit is within this fraction of
/// the average bit of having gone the other way. Set where a character printed
/// wrong is about as rare as the mode allows: a wrong figure in a position is
/// worse than a hole.
const MARGIN: f32 = 0.35;

/// The state of one character slot, for the panel's quality readout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CharSource {
    /// The leading copy was a legal code.
    Direct,
    /// It was not, and the character came from the repeat, or from the two
    /// copies put together.
    Repeat,
    /// Neither was enough: the character is lost and stands in the text as `*`.
    Lost,
}

/// A NAVTEX / SITOR-B receiver: audio in, text out.
///
/// # Finding a signal, and losing it
///
/// A NAVTEX channel is ten minutes of one station, then noise, then another
/// station, for as long as the receiver is left on. So nothing in here is a
/// loop that has to find its own way back after an hour of noise:
///
/// * the **tuning** is read off a spectrum of the last second while no signal
///   is in phase, and only followed by a loop once one is;
/// * the **symbol timing** is the phase of the 100 Hz component of the
///   discriminator's magnitude, which has one answer, where a clock nudged by
///   transitions has two, half a bit apart;
/// * the **character phase** is declared on how alike the two copies of the
///   last twelve characters are, and dropped when that stops being so.
///
/// The arrangement before this one tracked the tuning through the noise as
/// well, walked off, and decoded the first station of a session and almost
/// nothing after it until the mode was changed and back (issue #608).
pub struct NavtexRx {
    /// The rate everything after the front end runs at: the input rate
    /// divided by [`NavtexRx::decim`].
    rate: f64,
    /// The rate audio is handed in at.
    rate_in: f64,
    /// Input samples per processed one: the engine feeds 48 kHz and a
    /// 100-baud receiver has no use for it.
    decim: usize,
    /// Where in the current group of `decim` input samples we are.
    decim_pos: usize,
    center_hz: f32,
    reverse: bool,

    // Front end.
    ph: f32,
    ph_inc: f32,
    lpf: ComplexFir,
    /// The tuning correction, applied after the front end.
    afc_ph: f32,
    tone_ph: f32,
    tone_inc: f32,
    mark_int: Integrator,
    space_int: Integrator,
    mark_env: f32,
    space_env: f32,
    mark_floor: f32,
    space_floor: f32,
    mag: f32,

    /// The tuning error found so far, in Hz.
    afc_hz: f32,
    afc_enabled: bool,
    search: ToneSearch,
    /// The winning branch's integrator output last sample, and which branch won.
    /// Their phase difference is the residual frequency, already averaged over
    /// a bit.
    prev_win: Complex32,
    prev_win_mark: bool,
    /// Samples the same branch has gone on winning, for [`AFC_SETTLE`].
    win_run: f32,

    // Symbol timing.
    spb: f32,
    /// Free-running bit phase, 0..1.
    clk: f32,
    /// The 100 Hz component of the discriminator's magnitude against `clk`.
    timing: Complex32,
    /// Samples to the next strobe.
    to_strobe: f32,

    framer: Framer,
}

/// Where in the audio the two tones are, from the spectrum of the last second.
struct ToneSearch {
    ring: Vec<Complex32>,
    pos: usize,
    /// Samples since the last look, and the total seen up to a full ring.
    since: usize,
    filled: usize,
    fft: std::sync::Arc<dyn rustfft::Fft<f32>>,
    /// Length of one transform; the ring is averaged over several.
    n: usize,
}

impl ToneSearch {
    fn new(rate: f64) -> Self {
        let n = ((rate / 8.0) as usize).next_power_of_two();
        ToneSearch {
            ring: vec![Complex32::new(0.0, 0.0); (rate * SEARCH_S) as usize],
            pos: 0,
            since: 0,
            filled: 0,
            fft: rustfft::FftPlanner::new().plan_fft_forward(n),
            n,
        }
    }

    fn clear(&mut self) {
        self.filled = 0;
        self.since = 0;
    }

    fn push(&mut self, z: Complex32) {
        self.ring[self.pos] = z;
        self.pos = (self.pos + 1) % self.ring.len();
        self.filled = (self.filled + 1).min(self.ring.len());
        self.since += 1;
    }

    /// The offset of a pair of tones [`NAVTEX_SHIFT_HZ`] apart, if one stands
    /// out.
    fn look(&mut self, rate: f64) -> Option<f32> {
        self.since = 0;
        if self.filled < self.ring.len() {
            return None;
        }
        let (n, len) = (self.n, self.ring.len());
        let mut power = vec![0.0f32; n];
        let mut buf = vec![Complex32::new(0.0, 0.0); n];
        let mut at = 0;
        while at + n <= len {
            for (i, b) in buf.iter_mut().enumerate() {
                let w = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / n as f32).cos();
                *b = self.ring[(self.pos + at + i) % len] * w;
            }
            self.fft.process(&mut buf);
            for (p, b) in power.iter_mut().zip(&buf) {
                *p += b.norm_sqr();
            }
            at += n / 2;
        }
        let bin_hz = rate as f32 / n as f32;
        let hump = (TONE_HUMP_HZ / bin_hz).round() as i32;
        let around = |hz: f32| -> f32 {
            let mid = (hz / bin_hz).round() as i32;
            (-hump..=hump)
                .map(|k| {
                    let w = 1.0 - (k.abs() as f32) / (hump + 1) as f32;
                    w * power[(mid + k).rem_euclid(n as i32) as usize]
                })
                .sum()
        };
        let steps = (AFC_LIMIT_HZ / bin_hz) as i32;
        let half = NAVTEX_SHIFT_HZ / 2.0;
        // The harmonic mean of the two, so both have to be there: a carrier on
        // its own, however strong, is one tone and noise.
        let score: Vec<f32> = (-steps..=steps)
            .map(|k| {
                let hz = k as f32 * bin_hz;
                let (m, s) = (around(hz + half), around(hz - half));
                if m + s > 0.0 { 2.0 * m * s / (m + s) } else { 0.0 }
            })
            .collect();
        let (best, &top) = score.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))?;
        let mut sorted = score.clone();
        sorted.sort_by(f32::total_cmp);
        if top <= sorted[sorted.len() / 2] * SEARCH_OUTSTANDS {
            return None;
        }
        Some((best as i32 - steps) as f32 * bin_hz)
    }
}

impl NavtexRx {
    pub fn new(rate_in: f64) -> Self {
        let decim = ((rate_in / DESIGN_RATE).floor() as usize).max(1);
        let rate = rate_in / decim as f64;
        let spb = (rate / NAVTEX_BAUD) as f32;
        let mut rx = NavtexRx {
            rate,
            rate_in,
            decim,
            decim_pos: 0,
            center_hz: NAVTEX_CENTER_HZ,
            reverse: false,
            ph: 0.0,
            ph_inc: 0.0,
            // Wide enough for the whole tuning range; the matched filters below
            // do the real noise rejection, so all this has to do is keep
            // neighbours out.
            //
            // At the input rate, so it is also the anti-alias filter for the
            // decimation, and with the tap count scaled by it so it is exactly
            // as selective as at the design rate. 129 taps at 48 kHz is six
            // times as wide, and on a real broadcast with a neighbour that
            // was the difference between none lost and most of it (#608).
            lpf: ComplexFir::new(bandpass_taps(
                128 * decim + 1,
                -front_end_hz(),
                front_end_hz(),
                rate_in,
            )),
            afc_ph: 0.0,
            tone_ph: 0.0,
            tone_inc: std::f32::consts::TAU * (NAVTEX_SHIFT_HZ / 2.0) / rate as f32,
            mark_int: Integrator::new(spb as usize),
            space_int: Integrator::new(spb as usize),
            mark_env: 0.0,
            space_env: 0.0,
            mark_floor: 0.0,
            space_floor: 0.0,
            mag: 0.0,
            afc_hz: 0.0,
            afc_enabled: true,
            search: ToneSearch::new(rate),
            prev_win: Complex32::new(0.0, 0.0),
            prev_win_mark: false,
            win_run: 0.0,
            spb,
            clk: 0.0,
            timing: Complex32::new(0.0, 0.0),
            to_strobe: spb,
            framer: Framer::new(),
        };
        rx.retune();
        rx
    }

    /// Swap the sense of the tones, for a signal received on the other
    /// sideband. The same control RTTY calls Reverse, and needed for the same
    /// reason.
    pub fn set_reverse(&mut self, on: bool) {
        self.reverse = on;
    }

    #[must_use]
    pub fn reverse(&self) -> bool {
        self.reverse
    }

    fn retune(&mut self) {
        self.ph_inc = std::f32::consts::TAU * self.center_hz / self.rate_in as f32;
    }

    /// Move the expected audio centre. The shift is fixed by the standard, but
    /// the dial's idea of where that is moves with the cursor, so a retune
    /// drops the tuning correction and the signal is looked for again from
    /// wherever the operator has just put it.
    pub fn set_center_hz(&mut self, hz: f32) {
        self.center_hz = hz;
        self.afc_hz = 0.0;
        self.search.clear();
        self.framer.drop_sync();
        self.retune();
    }

    /// Enable automatic frequency correction. On by default; turning it off
    /// pins the decoder to exactly where the operator put the cursor.
    pub fn set_afc(&mut self, on: bool) {
        self.afc_enabled = on;
        if !on {
            self.afc_hz = 0.0;
        }
    }

    /// Current AFC pull in Hz — how far off the cursor the signal actually is.
    ///
    /// Read this before telling anyone to retune: on this mode the answer is
    /// usually that the dial is right and the expected figure is the thing to
    /// question.
    #[must_use]
    pub fn afc_offset_hz(&self) -> f32 {
        self.afc_hz
    }

    /// Signal level at the two tones, for a squelch or a meter.
    #[must_use]
    pub fn magnitude(&self) -> f32 {
        self.mag
    }

    /// Whether the character phase is latched.
    #[must_use]
    pub fn in_sync(&self) -> bool {
        self.framer.next_at.is_some()
    }

    /// How the last character was obtained.
    #[must_use]
    pub fn last_source(&self) -> CharSource {
        self.framer.last_source
    }

    /// `(taken directly, repaired from the repeat, lost)` since the receiver
    /// started — the only honest quality figure a mode with no CRC has.
    #[must_use]
    pub fn counts(&self) -> (u64, u64, u64) {
        (self.framer.direct, self.framer.repaired, self.framer.lost)
    }

    /// Feed audio; returns whatever text it completed.
    pub fn process(&mut self, audio: &[f32]) -> String {
        let mut out = String::new();
        let mut mixed = Vec::with_capacity(audio.len());
        for &a in audio {
            let z = Complex32::new(a * self.ph.cos(), -a * self.ph.sin());
            self.ph += self.ph_inc;
            if self.ph > std::f32::consts::TAU {
                self.ph -= std::f32::consts::TAU;
            }
            mixed.push(z);
        }
        let mut filtered = Vec::with_capacity(audio.len());
        self.lpf.process(&mixed, &mut filtered);
        for z in filtered {
            if self.decim_pos == 0 {
                self.sample(z, &mut out);
            }
            self.decim_pos = (self.decim_pos + 1) % self.decim;
        }
        out
    }

    /// One sample after the front end.
    fn sample(&mut self, z: Complex32, out: &mut String) {
        self.search.push(z);
        if self.afc_enabled
            && !self.in_sync()
            && self.search.since as f64 >= self.rate * SEARCH_EVERY_S
            && let Some(hz) = self.search.look(self.rate)
        {
            self.afc_hz = hz;
        }

        let z = z * Complex32::from_polar(1.0, -self.afc_ph);
        self.afc_ph = (self.afc_ph + std::f32::consts::TAU * self.afc_hz / self.rate as f32)
            .rem_euclid(std::f32::consts::TAU);
        let (s, c) = self.tone_ph.sin_cos();
        self.tone_ph = (self.tone_ph + self.tone_inc).rem_euclid(std::f32::consts::TAU);
        let mark = self.mark_int.push(z * Complex32::new(c, -s));
        let space = self.space_int.push(z * Complex32::new(c, s));
        let (m, sp) = (mark.norm(), space.norm());
        self.mag += 0.02 * (m + sp - self.mag);

        let soft = self.discriminate(m, sp);
        self.track_tuning(if soft > 0.0 { mark } else { space }, soft > 0.0);

        // The magnitude of what the two filters disagree by is highest when a
        // bit has just been integrated whole and dips between two that differ,
        // so its 100 Hz component points at the strobe.
        let turn = Complex32::from_polar(1.0, std::f32::consts::TAU * self.clk);
        self.timing += (turn * (m - sp).abs() - self.timing) / (TIMING_BITS * self.spb);
        self.clk = (self.clk + 1.0 / self.spb).fract();
        self.to_strobe -= 1.0;
        if self.to_strobe <= 0.0 {
            let best = self.timing.arg() / std::f32::consts::TAU;
            let mut early = (best - self.clk).rem_euclid(1.0);
            if early > 0.5 {
                early -= 1.0;
            }
            // In phase, a bit may not be gained or lost, so the strobe only
            // leans towards its place; out of phase it goes there.
            let step = if self.in_sync() { (early * 0.1).clamp(-0.01, 0.01) } else { early };
            self.to_strobe += self.spb * (1.0 + step);
            let soft = if self.reverse { -soft } else { soft };
            self.framer.push(soft, out);
        }
    }

    /// The soft bit: mark against space, each clipped to its own envelope and
    /// weighted by it, about a threshold half-way between the two.
    ///
    /// Selective fading on 518 kHz at night takes one tone at a time, and the
    /// other one alone still carries every bit — provided the threshold is
    /// *its* half-way point. Weighted by the envelope, so that a copy received
    /// in a fade counts for less than the one that was not.
    fn discriminate(&mut self, m: f32, sp: f32) -> f32 {
        let fast = 1.0 / (ENV_ATTACK_BITS * self.spb);
        let env = |e: &mut f32, x: f32| {
            let k = if x > *e { fast } else { 1.0 / (ENV_RELEASE_BITS * self.spb) };
            *e += k * (x - *e);
        };
        env(&mut self.mark_env, m);
        env(&mut self.space_env, sp);
        let floor = |f: &mut f32, x: f32| {
            let k = if x < *f { fast } else { 1.0 / (FLOOR_RISE_BITS * self.spb) };
            *f += k * (x - *f);
        };
        floor(&mut self.mark_floor, m);
        floor(&mut self.space_floor, sp);
        let noise = self.mark_floor.min(self.space_floor);
        let over = |x: f32, e: f32| (x.min(e) - noise).max(0.0);
        let (me, se) = ((self.mark_env - noise).max(0.0), (self.space_env - noise).max(0.0));
        over(m, self.mark_env) * me - over(sp, self.space_env) * se - 0.5 * (me * me - se * se)
    }

    /// Follow what is left of the tuning error, once there is a signal in
    /// phase to follow. `win` is the integrator of the tone being received: a
    /// phasor turning at exactly that error.
    fn track_tuning(&mut self, win: Complex32, mark: bool) {
        self.win_run = if mark == self.prev_win_mark { self.win_run + 1.0 } else { 0.0 };
        if self.afc_enabled && self.in_sync() && self.win_run > AFC_SETTLE * self.spb {
            let d = win * self.prev_win.conj();
            if d.norm_sqr() > 0.0 {
                let err = d.arg() * self.rate as f32 / std::f32::consts::TAU;
                self.afc_hz = (self.afc_hz + AFC_GAIN * err.clamp(-AFC_CLAMP_HZ, AFC_CLAMP_HZ))
                    .clamp(-AFC_LIMIT_HZ, AFC_LIMIT_HZ);
            }
        }
        self.prev_win = win;
        self.prev_win_mark = mark;
    }
}

/// The soft bits, the character phase found in them, and the text that comes
/// out.
struct Framer {
    /// Bit history, newest last: positive is a mark bit, and the size says how
    /// sure.
    bits: VecDeque<f32>,
    /// Bits seen since the start, so a latched character phase can be held as
    /// an absolute position rather than an index into a moving window.
    seen: u64,
    /// Bit index of the next leading copy to decode, once in phase.
    next_at: Option<u64>,
    /// Bit index past the last slot already decoded into text, so a re-sync
    /// cannot read the same bits twice.
    emitted_to: u64,
    /// How alike the two copies have been lately.
    likeness: f32,
    /// Slots in a row at which the search preferred another phase.
    outvoted: u32,

    figures: bool,
    last_source: CharSource,
    direct: u64,
    repaired: u64,
    lost: u64,
}

/// Seven soft bits.
type SoftCode = [f32; BITS];

fn hard(c: &SoftCode) -> u8 {
    c.iter().enumerate().fold(0, |code, (i, &b)| if b > 0.0 { code | 1 << i } else { code })
}

/// How alike two codes are, −1..1.
fn likeness(a: &SoftCode, b: &SoftCode) -> f32 {
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let size = |c: &SoftCode| c.iter().map(|x| x * x).sum::<f32>();
    let n = (size(a) * size(b)).sqrt();
    if n > 0.0 { dot / n } else { 0.0 }
}

/// The phasing pair is the one place a slot and its repeat legitimately differ:
/// a transmitter idling sends alpha and rep on alternating slots. Taken for it
/// when the two are clearly more like that pair than like each other.
fn is_phasing(dx: &SoftCode, rx: &SoftCode) -> bool {
    let sent = |code: u8| -> SoftCode {
        std::array::from_fn(|i| if code & (1 << i) != 0 { 1.0 } else { -1.0 })
    };
    let (alpha, rep) = (sent(CODE_ALPHA), sent(CODE_REP));
    let pair = (likeness(dx, &alpha) + likeness(rx, &rep))
        .max(likeness(dx, &rep) + likeness(rx, &alpha))
        / 2.0;
    pair > 0.7 && pair > likeness(dx, rx) + 0.3
}

impl Framer {
    fn new() -> Self {
        Framer {
            bits: VecDeque::with_capacity(HISTORY_BITS + 1),
            seen: 0,
            next_at: None,
            emitted_to: 0,
            likeness: 0.0,
            outvoted: 0,
            figures: false,
            last_source: CharSource::Direct,
            direct: 0,
            repaired: 0,
            lost: 0,
        }
    }

    /// Forget the character phase, and the bits it was found in.
    fn drop_sync(&mut self) {
        self.next_at = None;
        self.bits.clear();
        self.emitted_to = self.seen;
    }

    /// One soft bit into the history, and whatever that completes.
    fn push(&mut self, bit: f32, out: &mut String) {
        self.bits.push_back(bit);
        self.seen += 1;
        while self.bits.len() > HISTORY_BITS {
            self.bits.pop_front();
        }
        let mut at = match self.next_at {
            Some(at) => at,
            None => match self.find_phase() {
                Some(at) => {
                    self.likeness = SYNC_CORR;
                    self.outvoted = 0;
                    self.figures = false;
                    at
                }
                None => return,
            },
        };
        // Decodable once the repeat has arrived. More than one is ready only
        // just after the phase was found, which is what recovers the front of
        // a message — its `ZCZC` and serial number.
        while at + (FEC_BITS + BITS) as u64 <= self.seen {
            if let Some(ch) = self.decode_slot(at) {
                out.push(ch);
            }
            at += PAIR_BITS as u64;
            // The phase was settled on the first evidence there was. Later
            // evidence may be better, and a wrong phase looks alive.
            self.outvoted = match self.best_phase() {
                Some(best) if best.abs_diff(at) % PAIR_BITS as u64 != 0 => self.outvoted + 1,
                _ => 0,
            };
        }
        // A signal that has gone takes its character phase with it: the next
        // station shares no bit alignment with this one.
        let holds = self.likeness > LOSS_CORR && self.outvoted < OUTVOTED_LIMIT;
        self.next_at = holds.then_some(at);
    }

    /// The seven bits at absolute index `at`. The caller knows they are held.
    fn code_at(&self, at: u64) -> SoftCode {
        let off = (at + self.bits.len() as u64 - self.seen) as usize;
        // Least significant bit first in time, which is how the standard sends
        // it and how every other decoder reads it.
        std::array::from_fn(|i| self.bits[off + i])
    }

    /// The character at `at` and its repeat.
    fn copies_at(&self, at: u64) -> (SoftCode, SoftCode) {
        (self.code_at(at), self.code_at(at + FEC_BITS as u64))
    }

    /// One character slot, from both its copies.
    ///
    /// The copies are added bit by bit before anything is decided. Exactly four
    /// of the seven are marks, so the four highest are — and how far the fourth
    /// stands above the fifth is how sure that is. Deciding each copy on its
    /// own first throws away the character every time each has lost a
    /// different bit.
    fn decode_slot(&mut self, at: u64) -> Option<char> {
        let (dx, rx) = self.copies_at(at);
        if is_phasing(&dx, &rx) {
            self.note_likeness(1.0);
            return None;
        }
        let alike = likeness(&dx, &rx);
        self.note_likeness(alike);

        let sum: SoftCode = std::array::from_fn(|i| dx[i] + rx[i]);
        let mut order: [usize; BITS] = std::array::from_fn(|i| i);
        order.sort_by(|&a, &b| sum[b].total_cmp(&sum[a]));
        let code = order[..4].iter().fold(0u8, |c, &i| c | 1 << i);
        let average = sum.iter().map(|b| b.abs()).sum::<f32>() / BITS as f32;
        let sure = sum[order[3]] - sum[order[4]] > MARGIN * average;

        self.last_source = if !sure {
            self.lost += 1;
            CharSource::Lost
        } else if hard(&dx) == code {
            self.direct += 1;
            CharSource::Direct
        } else {
            self.repaired += 1;
            CharSource::Repeat
        };
        if !sure {
            // A hole, marked rather than hidden: a warning with a character
            // missing has to look like one.
            return Some('*');
        }
        // Only a slot that read well is spoken for. One of the stars printed
        // while a phase was being given up may turn out, in the next station's
        // phase, to have been its `ZCZC`.
        if alike > SYNC_CORR {
            self.emitted_to = at + PAIR_BITS as u64;
        }
        match code {
            CODE_LTRS => {
                self.figures = false;
                None
            }
            CODE_FIGS => {
                self.figures = true;
                None
            }
            // The idle and phasing codes carry no text. `CHAR32` is the
            // repetition signal and `BETA` the other half of the phasing pair;
            // neither prints.
            CODE_ALPHA | CODE_BETA | CODE_REP | CODE_CHAR32 => None,
            _ => code_to_char(code, self.figures),
        }
    }

    fn note_likeness(&mut self, now: f32) {
        self.likeness += (now - self.likeness) / LOSS_SLOTS;
    }

    /// Find the character phase in the bits held.
    ///
    /// Fourteen candidates, not seven: the phase has to say which slot is a
    /// leading copy and which is a repeat as well as where a character starts.
    /// The first shows in a slot and the one five later being the same
    /// character. The second does not: one bit off the boundary six bits in
    /// seven still agree, and only the codes no longer being legal ones tells.
    /// So all fourteen are weighed on both, and the best has to be good enough.
    ///
    /// Returns the absolute index of the newest leading copy in that phase.
    fn best_phase(&self) -> Option<u64> {
        const SPAN: usize = SYNC_SLOTS * PAIR_BITS + FEC_BITS - BITS;
        if self.bits.len() < SPAN + PAIR_BITS {
            return None;
        }
        // The newest slot whose repeat is complete, in the phase that ends on
        // this bit; the other phases end on the thirteen before it.
        let last = self.seen - (FEC_BITS + BITS) as u64;
        (0..PAIR_BITS as u64)
            .filter_map(|back| {
                let newest = last - back;
                let mut sum = (0.0f32, 0.0f32, 0.0f32);
                let mut valid = 0;
                for k in 0..SYNC_SLOTS as u64 {
                    let (dx, rx) = self.copies_at(newest - k * PAIR_BITS as u64);
                    for (a, b) in dx.iter().zip(&rx) {
                        sum = (sum.0 + a * b, sum.1 + a * a, sum.2 + b * b);
                    }
                    valid += usize::from(is_valid_code(hard(&dx)))
                        + usize::from(is_valid_code(hard(&rx)));
                }
                let size = (sum.1 * sum.2).sqrt();
                let alike = if size > 0.0 { sum.0 / size } else { 0.0 };
                (alike >= SYNC_CORR && valid >= SYNC_VALID)
                    .then_some((alike + valid as f32 / (2 * SYNC_SLOTS) as f32, newest))
            })
            .max_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, newest)| newest)
    }

    /// A phase to start reading in: the absolute index of the first leading
    /// copy to decode.
    fn find_phase(&self) -> Option<u64> {
        let newest = self.best_phase()?;
        let base = self.seen - self.bits.len() as u64;
        // Back from there over whatever of the message came before the window
        // was convinced, as long as it reads like one.
        let mut at = newest - (SYNC_SLOTS as u64 - 1) * PAIR_BITS as u64;
        let mut misses = 0;
        let mut first = at;
        while at >= base + PAIR_BITS as u64 && misses < 2 {
            at -= PAIR_BITS as u64;
            let (dx, rx) = self.copies_at(at);
            if is_phasing(&dx, &rx) {
                break;
            }
            if likeness(&dx, &rx) > SYNC_CORR {
                misses = 0;
                first = at;
            } else {
                misses += 1;
            }
        }
        // …but never back over bits that have already been turned into text.
        while first < self.emitted_to {
            first += PAIR_BITS as u64;
        }
        Some(first)
    }
}

/// Render text as a SITOR-B bit stream, for tests and for anyone building a
/// signal to check a receiver against.
///
/// The arrangement is the one the receiver's phase search is looking for: a
/// leading copy in every even slot and, five slots later, its repeat. Slots
/// with nothing to repeat carry the alternating phasing pair, which is what a
/// transmitter idles with.
#[must_use]
pub fn encode_bits(text: &str) -> Vec<bool> {
    // The character stream, with shifts inserted where the register changes.
    let mut codes: Vec<u8> = Vec::new();
    let mut figures = false;
    for ch in text.chars() {
        let shared = matches!(ch, ' ' | '\r' | '\n');
        if let Some(c) = figure_to_code(ch).filter(|_| !shared && char_to_code(ch).is_none()) {
            if !figures {
                codes.push(CODE_FIGS);
                figures = true;
            }
            codes.push(c);
        } else if let Some(c) = char_to_code(ch) {
            if figures && !shared {
                codes.push(CODE_LTRS);
                figures = false;
            }
            codes.push(c);
        }
    }
    // Idle in front so a receiver has something to run its clock on, and
    // behind so the last characters' repeats are actually sent.
    let lead = 20usize;
    let total = lead + 2 * codes.len() + FEC_CHARS + 8;
    let mut slots: Vec<Option<u8>> = vec![None; total];
    for (k, &code) in codes.iter().enumerate() {
        slots[lead + 2 * k] = Some(code);
        slots[lead + 2 * k + FEC_CHARS] = Some(code);
    }
    let mut bits = Vec::with_capacity(total * BITS);
    for (i, slot) in slots.iter().enumerate() {
        // The phasing pair on anything unfilled: alpha and rep alternating,
        // which is what makes the idle stream *not* look like a message to the
        // phase search — no slot agrees with the one five later.
        let code = slot.unwrap_or(if i % 2 == 0 { CODE_REP } else { CODE_ALPHA });
        for b in 0..BITS {
            bits.push(code & (1 << b) != 0);
        }
    }
    bits
}

/// An FSK audio signal carrying `bits` at the NAVTEX rate and shift.
///
/// A mark bit is the **upper** tone. ITU-R M.625 sends the code's B elements —
/// the ones — on the higher frequency, and a receiver in upper sideband keeps
/// that order, so a signal built here decodes with Reverse off. That is also
/// the reasoning behind the default; it has not been checked against a real
/// coast station.
#[must_use]
pub fn synth(bits: &[bool], rate: f64, center_hz: f32, amplitude: f32) -> Vec<f32> {
    let spb = (rate / NAVTEX_BAUD) as usize;
    let mut out = Vec::with_capacity(bits.len() * spb);
    let mut ph = 0.0f32;
    for &b in bits {
        let hz = center_hz + if b { NAVTEX_SHIFT_HZ / 2.0 } else { -NAVTEX_SHIFT_HZ / 2.0 };
        let inc = std::f32::consts::TAU * hz / rate as f32;
        for _ in 0..spb {
            out.push(ph.cos() * amplitude);
            ph += inc;
            if ph > std::f32::consts::TAU {
                ph -= std::f32::consts::TAU;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    /// A real broadcast, as USB audio (mono WAV, any rate, tones on
    /// 1615/1785 Hz): `NAVTEX_WAV=/path/a.wav cargo test -p sdroxide-dsp --lib
    /// navtex::tests::real_recording -- --ignored --nocapture`. Prints what
    /// both tone senses read and the decoder's own counts (#608).
    #[test]
    #[ignore = "needs a recording in NAVTEX_WAV"]
    fn real_recording() {
        let Ok(path) = std::env::var("NAVTEX_WAV") else { return };
        let mut r = hound::WavReader::open(&path).expect("open");
        let rate = f64::from(r.spec().sample_rate);
        let audio: Vec<f32> = r.samples::<i16>().map(|s| f32::from(s.unwrap()) / 32768.0).collect();
        for reverse in [false, true] {
            let mut rx = NavtexRx::new(rate);
            rx.set_reverse(reverse);
            let mut text = String::new();
            for block in audio.chunks((rate / 50.0) as usize) {
                text.push_str(&rx.process(block));
            }
            let (direct, repaired, lost) = rx.counts();
            println!(
                "reverse={reverse} afc={:+.1} Hz direct={direct} repaired={repaired} lost={lost}\n{text}\n",
                rx.afc_offset_hz()
            );
        }
    }

    use super::*;

    /// The alphabet is what makes the mode self-checking: every legal code has
    /// four mark bits of seven, all thirty-five such patterns are accounted
    /// for, and none is claimed twice.
    #[test]
    fn the_alphabet_is_a_constant_ratio_code() {
        let controls = [CODE_LTRS, CODE_FIGS, CODE_ALPHA, CODE_BETA, CODE_REP, CODE_CHAR32];
        let mut seen: Vec<u8> = ALPHABET.iter().map(|&(c, _, _)| c).collect();
        seen.extend_from_slice(&controls);
        for &c in &seen {
            assert!(is_valid_code(c), "0x{c:02x} is not a four-of-seven code");
        }
        seen.sort_unstable();
        let before = seen.len();
        seen.dedup();
        assert_eq!(before, seen.len(), "a code is used twice");
        // C(7,4) = 35: the alphabet uses the whole space, which is why an
        // unlisted valid code cannot exist.
        assert_eq!(seen.len(), 35);
        assert_eq!((0u8..128).filter(|&c| is_valid_code(c)).count(), 35);
    }

    /// A transmission that starts after a spell of silence decodes: a real slot
    /// is ten minutes of nothing and then a station, and a receiver that only
    /// worked from the first sample would never decode anything at all.
    #[test]
    fn a_signal_that_starts_after_silence_decodes() {
        let rate = 8000.0;
        let msg = "ZCZC FA12 GALE WARNING NNNN";
        let mut audio = vec![0.0f32; 8000];
        audio.extend(synth(&encode_bits(msg), rate, NAVTEX_CENTER_HZ, 0.4));
        let mut rx = NavtexRx::new(rate);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(
            got.contains("GALE WARNING"),
            "decoded {got:?} sync={} counts={:?}",
            rx.in_sync(),
            rx.counts()
        );
    }

    /// Two slots with silence between them: a coast station transmits for ten
    /// minutes every four hours and its neighbours fill the gaps, so a receiver
    /// left on hears exactly this. The second must decode as well as the first.
    #[test]
    fn a_second_transmission_after_a_gap_decodes_too() {
        let rate = 8000.0;
        let mut audio = vec![0.0f32; 8000];
        audio.extend(synth(&encode_bits("ZCZC PA01 ONE NNNN"), rate, NAVTEX_CENTER_HZ, 0.4));
        audio.extend(std::iter::repeat_n(0.0f32, 8000));
        audio.extend(synth(&encode_bits("ZCZC PA02 TWO NNNN"), rate, NAVTEX_CENTER_HZ, 0.4));
        let mut rx = NavtexRx::new(rate);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(got.contains("ZCZC PA01 ONE NNNN"), "first: {got:?}");
        assert!(got.contains("ZCZC PA02 TWO NNNN"), "second: {got:?}");
    }

    /// Gaussian enough for a test: twelve uniforms.
    fn add_noise(audio: &mut [f32], sigma: f32, seed: u64) {
        let mut x = 0x2545_f491_4f6c_dd1du64 ^ (seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15);
        for a in audio {
            let mut sum = -6.0f32;
            for _ in 0..12 {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                sum += (x >> 40) as f32 / 16_777_216.0;
            }
            *a += sum * sigma;
        }
    }

    /// What a receiver left on the channel hears: minutes of noise, a station,
    /// noise again, another station — here off the dial figure as well. The
    /// receiver before this one read the first of these now and then and
    /// almost never the second, until the mode was changed and back (#608).
    #[test]
    fn stations_with_noise_between_them_all_decode_from_their_first_character() {
        const SENT: [&str; 2] =
            ["ZCZC LE58 261400 UTC WARNING NONE NNNN", "ZCZC PA02 GULF OF GENOA 1005 NNNN"];
        let rate = 8000.0;
        for (seed, off) in [0.0f32, 150.0, -250.0, 60.0].into_iter().enumerate() {
            let mut audio = Vec::new();
            for msg in SENT {
                audio.extend(std::iter::repeat_n(0.0f32, 8000 * 20));
                audio.extend(synth(&encode_bits(msg), rate, NAVTEX_CENTER_HZ + off, 0.2));
            }
            audio.extend([0.0f32; 24_000]);
            // Six decibels in 500 Hz.
            add_noise(&mut audio, 0.2, seed as u64);
            let mut rx = NavtexRx::new(rate);
            let mut got = String::new();
            for chunk in audio.chunks(512) {
                got.push_str(&rx.process(chunk));
            }
            for msg in SENT {
                assert!(got.contains(msg), "{off:+} Hz: {msg:?} not in {got:?}");
            }
            assert!(!rx.in_sync(), "still in phase with a station that has gone");
            // Forty seconds of noise print next to nothing.
            assert!(got.len() < SENT[0].len() + SENT[1].len() + 60, "noise printed: {got:?}");
        }
    }

    /// The signal vanishes for three seconds in the middle of a message and
    /// comes back: what follows is read, without a hand on the mode switch.
    #[test]
    fn a_message_is_picked_up_again_after_a_fade() {
        let rate = 8000.0;
        let msg = "ZCZC LE58 HIGH PRESSURES 1026 OVER TURKEY AND 1028 OVER EAST BLACK SEA \
                   SAMOS SEA SOUTH 3 OR 4 SOON OVER NORTH 4 OR 5 NNNN";
        let mut audio = synth(&encode_bits(msg), rate, NAVTEX_CENTER_HZ, 0.2);
        let mid = audio.len() / 2;
        audio[mid..mid + 24_000].fill(0.0);
        add_noise(&mut audio, 0.1, 3);
        let mut rx = NavtexRx::new(rate);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(got.starts_with("ZCZC LE58 HIGH PRESSURES 1026"), "{got:?}");
        assert!(got.contains("SOON OVER NORTH 4 OR 5 NNNN"), "{got:?}");
    }

    /// A clean signal decodes to the text that was sent.
    #[test]
    fn a_clean_broadcast_decodes() {
        let rate = 8000.0;
        let msg = "ZCZC FA12\r\nGALE WARNING\r\nNNNN";
        let bits = encode_bits(msg);
        let audio = synth(&bits, rate, NAVTEX_CENTER_HZ, 0.4);
        let mut rx = NavtexRx::new(rate);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(rx.in_sync(), "the phase was never found");
        assert!(got.contains("ZCZC FA12"), "decoded {got:?}");
        assert!(got.contains("GALE WARNING"), "decoded {got:?}");
        assert!(got.contains("NNNN"), "decoded {got:?}");
        let (_, _, lost) = rx.counts();
        assert_eq!(lost, 0, "a clean signal lost {lost} characters");
    }

    /// The engine feeds 48 kHz, not the 8 kHz the loops were tuned at. Noisy
    /// enough that a receiver whose per-sample loops ran six times too fast
    /// loses characters, as it did on a real broadcast (#608).
    #[test]
    fn noisy_audio_at_48k_decodes_as_it_does_at_8k() {
        let msg = "ZCZC PB07 NAVAREA ONE GALE WARNING NNNN";
        let bits = encode_bits(msg);
        for rate in [8000.0, 48_000.0] {
            let mut audio = synth(&bits, rate, NAVTEX_CENTER_HZ, 0.4);
            let mut x = 0x2545_f491_4f6c_dd1du64;
            // White noise has the same power per sample at either rate, so
            // its density per hertz drops with the rate; scale it to keep the
            // signal-to-noise ratio in the passband the same.
            let amp = 0.08 * (rate as f32 / 8000.0).sqrt();
            for a in &mut audio {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *a += ((x >> 40) as f32 / 8_388_608.0 - 1.0) * amp;
            }
            let mut rx = NavtexRx::new(rate);
            let mut got = String::new();
            for chunk in audio.chunks((rate / 50.0) as usize) {
                got.push_str(&rx.process(chunk));
            }
            let (_, _, lost) = rx.counts();
            assert!(got.contains("NAVAREA ONE GALE WARNING"), "{rate} Hz decoded {got:?}");
            assert!(lost <= 1, "{rate} Hz lost {lost} characters");
        }
    }

    /// …and it still decodes with the noise a 518 kHz signal actually arrives
    /// under. Not a sensitivity claim — a synthetic signal cannot make one
    /// (see the DSP notes in `validate-dsp-against-real-signals`) — but a
    /// decoder that only works on a noiseless tone is not one.
    #[test]
    fn noise_does_not_stop_it() {
        let rate = 8000.0;
        let msg = "ZCZC PB07 NAVAREA ONE";
        let bits = encode_bits(msg);
        let mut audio = synth(&bits, rate, NAVTEX_CENTER_HZ, 0.4);
        // A deterministic pseudo-noise at a third of the signal's amplitude.
        let mut x = 0x2545_f491_4f6c_dd1du64;
        for a in &mut audio {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *a += ((x >> 40) as f32 / 8_388_608.0 - 1.0) * 0.13;
        }
        let mut rx = NavtexRx::new(rate);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(got.contains("NAVAREA ONE"), "decoded {got:?}");
    }

    /// The time diversity is the whole point: a burst that destroys the
    /// leading copy of a run of characters still comes back readable, because
    /// each of them is sent again five slots later.
    #[test]
    fn a_burst_over_the_leading_copies_is_repaired_from_the_repeats() {
        let rate = 8000.0;
        let msg = "ZCZC GB34 SECURITE";
        let mut bits = encode_bits(msg);
        // Corrupt one bit in every other character slot — the leading copies —
        // right through the message. A constant-ratio code cannot absorb a
        // single bit error, so every one of these is a hole the repeat has to
        // fill.
        let mut hit = 0;
        let mut slot = 0;
        while (slot + 1) * BITS <= bits.len() {
            if slot % 2 == 0 && slot > 40 && slot < 70 {
                let at = slot * BITS + 3;
                bits[at] = !bits[at];
                hit += 1;
            }
            slot += 1;
        }
        assert!(hit > 5, "the test corrupted nothing");
        let audio = synth(&bits, rate, NAVTEX_CENTER_HZ, 0.4);
        let mut rx = NavtexRx::new(rate);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(got.contains("SECURITE"), "decoded {got:?}");
        let (_, repaired, lost) = rx.counts();
        assert!(repaired > 0, "nothing came from the repeats, so nothing was being tested");
        assert_eq!(lost, 0, "{lost} characters were lost that the repeat should have covered");
    }

    /// A receiver on the other sideband hears the tones swapped, and Reverse
    /// is what puts them back — the same control, and the same failure, as
    /// RTTY.
    #[test]
    fn the_reverse_control_recovers_an_inverted_signal() {
        let rate = 8000.0;
        let msg = "ZCZC ZZ01 TEST";
        let bits: Vec<bool> = encode_bits(msg).into_iter().map(|b| !b).collect();
        let audio = synth(&bits, rate, NAVTEX_CENTER_HZ, 0.4);

        let mut plain = NavtexRx::new(rate);
        let mut wrong = String::new();
        for chunk in audio.chunks(512) {
            wrong.push_str(&plain.process(chunk));
        }
        assert!(!wrong.contains("TEST"), "an inverted signal decoded anyway: {wrong:?}");

        let mut rx = NavtexRx::new(rate);
        rx.set_reverse(true);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(got.contains("ZCZC ZZ01 TEST"), "decoded {got:?}");
    }

    /// Figures come back as figures: a warning is mostly positions and times,
    /// and a shift missed turns 51-03N into QA-ZDN.
    #[test]
    fn the_figure_shift_survives_the_round_trip() {
        let rate = 8000.0;
        let msg = "ZCZC OA01 5103N 00109E AT 1200 UTC";
        let bits = encode_bits(msg);
        let audio = synth(&bits, rate, NAVTEX_CENTER_HZ, 0.4);
        let mut rx = NavtexRx::new(rate);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(got.contains("5103N 00109E AT 1200 UTC"), "decoded {got:?}");
    }

    /// The dial is a couple of hundred hertz off the tones and the message
    /// still arrives whole. This is the whole of issue #608, reported as a
    /// strong steady signal decoding to mostly asterisks while fldigi read the
    /// same signal cleanly: every published NAVTEX tuning figure rounds
    /// differently, and a matched-filter detector with no frequency tracking
    /// decodes the rounding error rather than the message.
    #[test]
    fn a_mistuned_dial_is_tracked_rather_than_decoded() {
        let rate = 8000.0;
        let msg = "ZCZC FA12 GALE WARNING NNNN WIND SPEED 55 KTS";
        let bits = encode_bits(msg);
        // Both directions, and inside the pull-in range at each end.
        for off in [-300.0f32, -150.0, 150.0, 300.0] {
            let audio = synth(&bits, rate, NAVTEX_CENTER_HZ + off, 0.4);
            let mut rx = NavtexRx::new(rate);
            let mut got = String::new();
            for chunk in audio.chunks(512) {
                got.push_str(&rx.process(chunk));
            }
            assert!(
                got.contains("GALE WARNING") && got.contains("WIND SPEED 55 KTS"),
                "off by {off} Hz the message was lost: {got:?}"
            );
            assert!(
                (rx.afc_offset_hz() - off).abs() < 30.0,
                "AFC found {:?} Hz for a signal {off} Hz off",
                rx.afc_offset_hz()
            );
        }
    }

    /// The loop reads the signal, not the clock: with it off the same mistuned
    /// signal is unreadable, which is what makes the test above a measurement
    /// of the AFC rather than of the widened filter.
    #[test]
    fn without_the_loop_the_same_mistuned_signal_is_lost() {
        let rate = 8000.0;
        let bits = encode_bits("ZCZC FA12 GALE WARNING NNNN");
        let audio = synth(&bits, rate, NAVTEX_CENTER_HZ + 300.0, 0.4);
        let mut rx = NavtexRx::new(rate);
        rx.set_afc(false);
        let mut got = String::new();
        for chunk in audio.chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(
            !got.contains("GALE WARNING"),
            "a signal 300 Hz off decoded with no frequency tracking: {got:?}"
        );
        assert_eq!(rx.afc_offset_hz(), 0.0, "the loop moved with AFC off");
    }

    /// The wider front end is a price paid for the pull-in range, and a wider
    /// filter is more noise in principle. Measured against the pre-fix front
    /// end on the same noisy signals — 60 decodes each at 15, 12, 9 and 6 dB —
    /// it costs nothing: the message count is 60/48/35/29 against 59/55/37/30,
    /// so the wide one is ahead at every step but one and never behind by more
    /// than a single decode. Pinned as a floor rather than as the A/B it was
    /// measured from, because sixteen noisy decodes will not tie and the
    /// margin this leaves is wider than the difference it guards.
    #[test]
    fn the_wider_front_end_has_not_cost_the_tuned_case_its_sensitivity() {
        let rate = 8000.0;
        let bits = encode_bits("ZCZC PB07 NAVAREA ONE WIND 55 KTS");
        // Twelve decibels in band-to-band ratio, above the point where the mode
        // is used in anger.
        let noise = 0.4 * 10.0f32.powf(-12.0 / 20.0);
        let mut decoded = 0;
        for seed in 0..24u64 {
            let mut audio = synth(&bits, rate, NAVTEX_CENTER_HZ, 0.4);
            let mut x =
                0x2545_f491_4f6c_dd1du64.wrapping_add(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
            for a in &mut audio {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                *a += ((x >> 40) as f32 / 8_388_608.0 - 1.0) * noise;
            }
            let mut rx = NavtexRx::new(rate);
            let mut got = String::new();
            for chunk in audio.chunks(512) {
                got.push_str(&rx.process(chunk));
            }
            if got.contains("NAVAREA ONE") {
                decoded += 1;
            }
        }
        assert!(
            decoded >= 21,
            "only {decoded} of 24 decodes at 12 dB — the wider front end cost the tuned case"
        );
    }

    /// Moving the cursor drops the pull, so a retune cannot leave the loop
    /// holding a correction for a frequency the operator has just changed. The
    /// loop then re-finds the signal from where the cursor now is.
    #[test]
    fn a_retune_drops_the_pull_and_the_loop_re_finds_the_signal() {
        let rate = 8000.0;
        let bits = encode_bits("ZCZC FA12 GALE WARNING NNNN WIND SPEED 55 KTS");
        let audio = synth(&bits, rate, NAVTEX_CENTER_HZ + 250.0, 0.4);
        let mut rx = NavtexRx::new(rate);
        let split = (audio.len() * 3 / 4) / 512 * 512;
        let mut got = String::new();
        for chunk in audio[..split].chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(rx.afc_offset_hz() > 200.0, "the loop had not pulled in yet");

        rx.set_center_hz(NAVTEX_CENTER_HZ);
        assert_eq!(rx.afc_offset_hz(), 0.0, "a retune kept the old pull");
        for chunk in audio[split..].chunks(512) {
            got.push_str(&rx.process(chunk));
        }
        assert!(got.contains("GALE WARNING"), "lost across a retune: {got:?}");
        // The signal is 250 Hz off the new centre, so it must have found it again.
        assert!(
            rx.afc_offset_hz() > 200.0,
            "the loop did not re-lock after the retune: {:?}",
            rx.afc_offset_hz()
        );
    }

    /// The pull-in range is bounded, and the front-end filter is wide enough to
    /// hold a signal at the edge of it — those two numbers are the same design
    /// decision, so pin them together rather than letting one drift.
    #[test]
    fn the_front_end_covers_the_pull_in_range() {
        assert!(front_end_hz() > f64::from(AFC_LIMIT_HZ + NAVTEX_SHIFT_HZ));
    }
}
