//! Wideband PSK31 / RTTY skimmer.
//!
//! Reuses the same streaming STFT as the CW skimmer, but treats the FFT as a
//! *filterbank*: each bin is a down-converted, decimated complex stream at the
//! frame rate (750 Hz over a 192 kHz window), so a per-track BPSK or FSK
//! decoder consumes bins directly — no per-track decimation. Detection finds
//! persistent carriers; decoding is gated to the digimode band segments.
//!
//! A bin is a coarse tap (47 Hz wide, ~24 samples per PSK31 symbol) whose
//! phase also steps with the hop, so a PSK track first takes out the hop's
//! phase advance and the carrier's place within the bin before its Costas
//! loop (in [`BpskCore`]) sees it — see [`PskDemod`]. Good enough to place
//! spots and read call-outs; the operator clicks a spot to decode it cleanly
//! in the PSK/RTTY panel.

use std::sync::Arc;

use rustfft::{Fft, FftPlanner};
use sdroxide_dsp::{BaudotRx, BpskCore, Complex32 as C32};
use sdroxide_types::{SkimmerKind, SkimmerSpot, is_psk_segment, is_rtty_segment};

use crate::callsign::find_callsign;

const FFT_SIZE: usize = 4096;
/// Small hop → a high frame rate (~750 Hz), giving ~24 samples/symbol for PSK
/// and ~16/bit for RTTY — enough for clean symbol timing on the bin filterbank.
const HOP: usize = 256;
/// Hops per transform window: a bin-centred tone's phase advances `k` turns
/// over this many frames, which is what [`PskDemod`]'s hop correction undoes.
const HOPS_PER_FFT: usize = FFT_SIZE / HOP;
const _: () =
    assert!(FFT_SIZE.is_multiple_of(HOP), "hop must divide the window for the phase correction");
const WARMUP: u32 = 80;
/// Detection threshold on the *smoothed* spectrum, above the (per-region) mean
/// noise floor (~7 dB of sustained energy). Smoothing already rejects noise
/// spikes, so a carrier need only stand steadily above the floor.
const SMOOTH_ON: f32 = 5.0;
/// Bins per region for the median noise-floor estimate (~3 kHz at 47 Hz/bin).
/// A per-region floor tracks the *local* noise level, so a locally noisy patch
/// of the band no longer lets noise or faint non-digimode signals cross a floor
/// set by the quieter rest of the window; the median is a noise bin (signals are
/// sparse and narrow) so a carrier can't inflate its own floor either.
const REGION_BINS: usize = 64;
/// Frames between noise-floor updates.
///
/// One full window of fresh samples: at 75%+ overlap, consecutive frames share
/// most of their input, so re-running the region medians every frame re-reads
/// the same noise over and over for an estimate that barely moves. Updating
/// once per `FFT_SIZE / HOP` frames costs a sixteenth as much *and* draws each
/// estimate from independent samples; [`sdroxide_dsp::noisefloor::stride_alpha`] keeps the
/// floor's time constant in seconds unchanged.
const FLOOR_EVERY: u32 = HOPS_PER_FFT as u32;
/// Envelope key-off ratio, for a track's activity/SNR metering.
const OFF_RATIO: f32 = 4.0;
/// Fraction of a carrier's own power a tone `shift` away must reach to count as
/// an RTTY mark/space pair (~-8 dB). Real RTTY tones are comparable; a strong
/// signal's window sidelobes are ~-30 dB, well below this.
const PAIR_FRAC: f32 = 0.15;
const PEAK_SPACING: usize = 6;
const TRACK_TOL: i64 = 2;
/// Guard band around the front end's DC spike, in bins — see
/// [`DigiSkimmer::set_dc_offset_hz`].
const DC_GUARD: i64 = 3;
/// Consecutive frames a peak must persist before it becomes a track — the key
/// noise rejector for continuous carriers (a noise spike lasts 1–2 frames).
const CONFIRM_FRAMES: u32 = 60;
/// Frames a track must sustain the carrier before it may be reported.
const MIN_HITS: u32 = 120;
/// Decoded characters a track needs before it is reported as a spot.
const MIN_CHARS: usize = 4;
/// A track goes this long after its signal stops. Long enough for the UI to
/// fade its box out: the box turns inactive after [`ACTIVE_MS`], then fades
/// over five seconds.
const PRUNE_MS: f64 = 8000.0;
const ACTIVE_MS: f64 = 2500.0;
const MAX_TRACKS: usize = 64;
const TEXT_CAP: usize = 64;

const PSK_BAUD: f64 = 31.25;
const RTTY_BAUD: f64 = 45.45;
const RTTY_SHIFT: f64 = 170.0;

/// Frame-validation lock for [`RttyDemod`], the same idea as in the panel's
/// `RttyRx`. A character whose start bit is still space in its middle and
/// whose stop bit is mark counts up. A framing error counts down harder.
///
/// This is the noise gate. Noise, voice, two carriers, or FSK at another
/// rate pass the start and stop checks only now and then, so the counter
/// stays low. A real RTTY signal passes almost every time.
const RTTY_LOCK_MAX: i32 = 6;
/// Lock needed before text comes out.
const RTTY_LOCK_EMIT: i32 = 3;
/// Characters held back while the lock builds up.
const RTTY_PENDING_CAP: usize = 16;
/// Character attempts the framing success rate looks back over.
const RTTY_RATE_WINDOW: u32 = 10;
/// Share of those attempts that must have good framing. Real RTTY frames
/// almost every character. Noise and FSK without framing pass the stop check
/// about half the time, and a lucky run can still push the lock counter up,
/// so the rate is the second condition. Counted over the last attempts only,
/// so a short contest exchange can pass too.
const RTTY_RATE_MIN: f32 = 0.8;

#[derive(Clone, Copy, PartialEq)]
enum Frame {
    /// Waiting for a mark to space edge.
    Hunt,
    /// Clock runs to the middle of the start bit.
    Start,
    /// Five data bits.
    Data,
    /// The stop bit.
    Stop,
}

/// Per-track RTTY (FSK) demod: slices mark vs space bin power and frames
/// Baudot. Start and stop bits are checked, and text only comes out once
/// the framing has held for a few characters.
struct RttyDemod {
    baudot: BaudotRx,
    bit_len: f32, // frames per bit
    frame: Frame,
    clk: f32,
    nbits: u8,
    value: u8,
    last_mark: bool,
    lock: i32,
    /// The last character attempts, newest in bit 0: 1 for good framing.
    history: u32,
    /// Attempts so far, up to [`RTTY_RATE_WINDOW`].
    attempts: u32,
    /// Characters decoded before the lock was high enough.
    pending: String,
    /// Smoothed power of both tones together, to see when the signal stops.
    level: f32,
}

impl RttyDemod {
    fn new(bit_len: f32) -> Self {
        RttyDemod {
            baudot: BaudotRx::new(),
            bit_len,
            frame: Frame::Hunt,
            clk: 0.0,
            nbits: 0,
            value: 0,
            last_mark: true,
            lock: 0,
            history: 0,
            attempts: 0,
            pending: String::new(),
            level: 0.0,
        }
    }

    /// Whether the framing has held long enough to trust the text.
    fn locked(&self) -> bool {
        let good = (self.history & ((1 << RTTY_RATE_WINDOW) - 1)).count_ones();
        self.lock >= RTTY_LOCK_EMIT && good as f32 >= RTTY_RATE_MIN * self.attempts.max(1) as f32
    }

    /// Remember one character attempt in the history.
    fn note(&mut self, ok: bool) {
        self.history = (self.history << 1) | ok as u32;
        self.attempts = (self.attempts + 1).min(RTTY_RATE_WINDOW);
    }

    fn fail(&mut self, cost: i32) {
        self.note(false);
        self.lock = (self.lock - cost).max(0);
        if self.lock == 0 {
            self.pending.clear();
        }
    }

    /// Feed one frame: the power in the mark and space bins, and the noise
    /// floor there.
    fn push(&mut self, mark_pow: f32, space_pow: f32, floor: f32, out: &mut String) {
        // When both tones are gone, the signal has stopped. Deciding mark or
        // space on the noise that is left only makes up characters.
        // `floor` is one bin's noise and the level two bins' worth, so noise
        // alone sits near twice the floor.
        self.level = 0.9 * self.level + 0.1 * (mark_pow + space_pow);
        if self.level < 2.0 * floor * 1.5 {
            self.frame = Frame::Hunt;
            self.last_mark = true;
            return;
        }
        let mark = mark_pow >= space_pow;
        if self.frame == Frame::Hunt {
            if self.last_mark && !mark {
                // A possible start bit. Its middle is half a bit away.
                self.frame = Frame::Start;
                self.clk = self.bit_len * 0.5;
                self.nbits = 0;
                self.value = 0;
            }
            self.last_mark = mark;
            return;
        }
        self.last_mark = mark;
        self.clk -= 1.0;
        if self.clk > 0.0 {
            return;
        }
        self.clk += self.bit_len;
        match self.frame {
            Frame::Hunt => {}
            Frame::Start => {
                // A real start bit is still space in its middle.
                if mark {
                    self.fail(1);
                    self.frame = Frame::Hunt;
                } else {
                    self.frame = Frame::Data;
                }
            }
            Frame::Data => {
                if mark {
                    self.value |= 1 << self.nbits;
                }
                self.nbits += 1;
                if self.nbits >= 5 {
                    self.frame = Frame::Stop;
                }
            }
            Frame::Stop => {
                // No mark stop bit: this was not a character.
                if mark {
                    self.note(true);
                    self.lock = (self.lock + 1).min(RTTY_LOCK_MAX);
                    if let Some(c) = self.baudot.decode(self.value) {
                        if self.locked() {
                            out.push_str(&self.pending);
                            self.pending.clear();
                            out.push(c);
                        } else {
                            if self.pending.chars().count() >= RTTY_PENDING_CAP {
                                self.pending.remove(0);
                            }
                            self.pending.push(c);
                        }
                    }
                } else {
                    self.fail(2);
                }
                self.frame = Frame::Hunt;
            }
        }
    }
}

/// Frames of tone power kept for RTTY: about one second at 192 kHz.
const RTTY_HISTORY_FRAMES: usize = 750;

/// The last second of power in the bins RTTY can use.
///
/// A track starts only after its signal has run for a while, often in the
/// middle of a character. Without the history the first characters are lost
/// or framed wrong, and a short contest exchange can be over before the
/// framing is trusted. A new RTTY track decodes this history first.
struct RttyHistory {
    /// The bins kept. A bin's place in this list is its place in a row.
    bins: Vec<usize>,
    /// Place of each bin in a row, or `None` for a bin not kept.
    slot: Vec<Option<u32>>,
    /// One row per frame, a ring of [`RTTY_HISTORY_FRAMES`] rows.
    data: Vec<f32>,
    /// Next row to write.
    head: usize,
    /// Rows written so far, up to [`RTTY_HISTORY_FRAMES`].
    len: usize,
}

impl RttyHistory {
    fn new() -> Self {
        RttyHistory {
            bins: Vec::new(),
            slot: vec![None; FFT_SIZE],
            data: Vec::new(),
            head: 0,
            len: 0,
        }
    }

    /// Keep the bins for which `keep` is true, and forget the history.
    fn set_bins(&mut self, keep: impl Fn(usize) -> bool) {
        self.bins = (0..FFT_SIZE).filter(|&k| keep(k)).collect();
        self.slot = vec![None; FFT_SIZE];
        for (i, &k) in self.bins.iter().enumerate() {
            self.slot[k] = Some(i as u32);
        }
        self.data = vec![0.0; self.bins.len() * RTTY_HISTORY_FRAMES];
        self.clear();
    }

    fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    fn push(&mut self, power: &[f32]) {
        if self.bins.is_empty() {
            return;
        }
        let w = self.bins.len();
        let row = &mut self.data[self.head * w..(self.head + 1) * w];
        for (d, &k) in row.iter_mut().zip(&self.bins) {
            *d = power[k];
        }
        self.head = (self.head + 1) % RTTY_HISTORY_FRAMES;
        self.len = (self.len + 1).min(RTTY_HISTORY_FRAMES);
    }

    /// The stored power of bins `a` and `b`, oldest frame first, without the
    /// newest frame. Empty if either bin is not kept.
    fn pairs(&self, a: usize, b: usize) -> Vec<(f32, f32)> {
        let (Some(sa), Some(sb)) = (self.slot[a], self.slot[b]) else {
            return Vec::new();
        };
        let w = self.bins.len();
        let n = self.len.saturating_sub(1);
        (0..n)
            .map(|i| {
                let row = (self.head + RTTY_HISTORY_FRAMES - self.len + i) % RTTY_HISTORY_FRAMES;
                (self.data[row * w + sa as usize], self.data[row * w + sb as usize])
            })
            .collect()
    }
}

/// Smoothing of the squared-signal lag product behind [`PskDemod`]'s coarse
/// AFC, per frame (~40 ms at a 750 Hz frame rate — a symbol and a bit).
const AFC_SMOOTH: f32 = 1.0 / 32.0;

/// Per-track PSK31 demod over one filterbank bin.
///
/// Two offsets stand between a bin's output and a carrier [`BpskCore`] can
/// lock:
///
/// * **The hop.** Frame `m` transforms samples from `m·HOP` on, so a tone at
///   bin `k`'s centre comes out advanced by `2π·k·HOP/FFT_SIZE` per frame —
///   `k/16` of a turn here. Left in, that is `(k mod 16)` bin widths of
///   apparent offset (up to ±375 Hz); only carriers on every 16th bin
///   decoded. The skimmer takes it out before the sample gets here — see
///   [`DigiSkimmer::on_frame`].
/// * **Where in the bin the carrier sits.** Up to half a bin (±23 Hz) off the
///   centre, the rest is still several times what the Costas loop pulls in:
///   it derotates *before* its one-symbol matched filter, so a 20 Hz offset
///   turns most of a cycle across each symbol and the filter nulls the very
///   signal the loop needs to see. Squaring BPSK strips the ±1 modulation, so
///   the lag-1 product of the squared stream turns at twice the residual
///   regardless of the data; an NCO removes that, and the loop is left only
///   the last fraction of a hertz.
struct PskDemod {
    core: BpskCore,
    /// Previous frame's squared sample.
    sq_prev: C32,
    /// Smoothed `sq[m]·conj(sq[m-1])`; half its angle is the residual in
    /// radians per frame.
    acf: C32,
    /// Phase of the NCO that removes the residual.
    nco: f32,
}

impl PskDemod {
    fn new(sps: f32) -> Self {
        PskDemod {
            core: BpskCore::new(sps),
            sq_prev: C32::default(),
            acf: C32::default(),
            nco: 0.0,
        }
    }

    /// Residual carrier offset from the bin centre, in radians per frame.
    fn residual(&self) -> f32 {
        if self.acf.norm_sqr() > 0.0 { self.acf.arg() * 0.5 } else { 0.0 }
    }

    /// Feed one hop-corrected bin sample.
    fn push(&mut self, z: C32, out: &mut String) {
        let sq = z * z;
        self.acf += (sq * self.sq_prev.conj() - self.acf) * AFC_SMOOTH;
        self.sq_prev = sq;
        self.nco -= self.residual();
        if self.nco < -std::f32::consts::PI {
            self.nco += std::f32::consts::TAU;
        } else if self.nco > std::f32::consts::PI {
            self.nco -= std::f32::consts::TAU;
        }
        self.core.push(z * C32::from_polar(1.0, self.nco), out);
    }
}

enum Decoder {
    Psk(Box<PskDemod>),
    Rtty(RttyDemod),
}

impl Decoder {
    /// Whether the signal is really this mode just now. Text from a track
    /// that never passed this is noise.
    fn verified(&self) -> bool {
        match self {
            Decoder::Psk(d) => d.core.has_symbol_clock(),
            Decoder::Rtty(d) => d.locked(),
        }
    }
}

struct Track {
    id: u64,
    bin: i64,
    dec: Decoder,
    text: String,
    last_on_ms: f64,
    snr_db: i16,
    env: f32,
    /// Frames the carrier has been present (confirms a real, sustained signal).
    hits: u32,
    /// When [`Decoder::verified`] last held, in ms.
    verified_ms: Option<f64>,
}

/// Whether any part of a `rate`-wide window on `center_hz` is in a sub-segment
/// this skimmer's mode is called on.
///
/// The whole window at once, rather than a mask per bin as the CW skimmer
/// keeps: the per-bin test here is already done inside the candidate loop
/// ([`DigiSkimmer::on_frame`]), and what is missing is only the outer question
/// — is there any point running the transform at all.
fn any_segment(kind: SkimmerKind, rate: f64, center_hz: f64) -> bool {
    let bin_hz = rate / FFT_SIZE as f64;
    (0..FFT_SIZE).any(|k| {
        let off = if k <= FFT_SIZE / 2 { k as i64 } else { k as i64 - FFT_SIZE as i64 };
        let hz = center_hz + off as f64 * bin_hz;
        match kind {
            SkimmerKind::Rtty => is_rtty_segment(hz),
            _ => is_psk_segment(hz),
        }
    })
}

pub struct DigiSkimmer {
    kind: SkimmerKind,
    skim_rate: f64,
    skim_center_hz: f64,
    /// The operator's visible waterfall window in absolute Hz, or `None` for
    /// the whole skim window. See [`DigiSkimmer::set_view`].
    view: Option<(f64, f64)>,
    /// Where the front end's own DC spike sits in this window, as an offset in
    /// Hz from its centre. See [`DigiSkimmer::set_dc_offset_hz`].
    dc_off_hz: f64,
    fft: Arc<dyn Fft<f32>>,
    window: Vec<f32>,
    inbuf: Vec<C32>,
    read_pos: usize,
    scratch: Vec<C32>,
    power: Vec<f32>,
    /// Per-bin power smoothed over ~a character time, so a continuous PSK
    /// carrier and an alternating RTTY mark/space pair both read as steady
    /// energy (the raw RTTY tones each drop out at the baud rate).
    smooth_power: Vec<f32>,
    /// Scratch for the per-region median floor estimate (one region's power,
    /// as bit patterns — see [`sdroxide_dsp::noisefloor::update_regions`]).
    pscratch: Vec<u32>,
    /// Per-bin noise floor (each region's median, scaled to a mean), smoothed.
    floor: Vec<f32>,
    cands: Vec<(f32, i64)>,
    centers: Vec<i64>,
    frame_ms: f32,
    frames: u32,
    /// The current frame's index mod [`HOPS_PER_FFT`] — its start sample is
    /// `index·HOP` into the stream, which sets each bin's phase advance.
    hop_index: usize,
    now_ms: f64,
    tracks: Vec<Track>,
    next_id: u64,
    /// Per-candidate consecutive-frame counts; a peak must persist this long
    /// before it becomes a track (rejects transient noise spikes).
    confirm: Vec<(i64, u32)>,
    /// Samples/symbol for the bin filterbank (frame_rate / baud).
    psk_sps: f32,
    rtty_bit_len: f32,
    rtty_shift_bins: i64,
    /// Whether this window holds any of the calling sub-bands this skimmer
    /// reads. False stands it down entirely — no transform, no detection.
    ///
    /// The candidate loop already refuses everything outside them, so off an
    /// amateur band every frame of the transform was work whose every result
    /// was thrown away: two of these run beside the CW skimmer, and on an
    /// RTL-SDR at 2.4 Msps they were the whole of the skimmer thread.
    any_seg: bool,
    /// Recent tone power for new RTTY tracks; empty for PSK.
    rtty_hist: RttyHistory,
}

impl DigiSkimmer {
    pub fn new(kind: SkimmerKind, skim_rate: f64, skim_center_hz: f64) -> Self {
        let fft = FftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
        let window: Vec<f32> = (0..FFT_SIZE)
            .map(|i| {
                let x = std::f32::consts::PI * i as f32 / (FFT_SIZE as f32 - 1.0);
                x.sin().powi(2)
            })
            .collect();
        let frame_rate = skim_rate / HOP as f64;
        let bin_hz = skim_rate / FFT_SIZE as f64;
        let mut sk = DigiSkimmer {
            kind,
            skim_rate,
            skim_center_hz,
            view: None,
            dc_off_hz: 0.0,
            fft,
            window,
            inbuf: Vec::with_capacity(FFT_SIZE * 4),
            read_pos: 0,
            scratch: vec![C32::default(); FFT_SIZE],
            power: vec![0.0; FFT_SIZE],
            smooth_power: vec![0.0; FFT_SIZE],
            pscratch: Vec::with_capacity(REGION_BINS),
            floor: vec![0.0; FFT_SIZE],
            cands: Vec::with_capacity(512),
            centers: Vec::with_capacity(128),
            frame_ms: (HOP as f64 / skim_rate * 1000.0) as f32,
            frames: 0,
            hop_index: 0,
            now_ms: 0.0,
            tracks: Vec::new(),
            next_id: 1,
            confirm: Vec::new(),
            psk_sps: (frame_rate / PSK_BAUD) as f32,
            rtty_bit_len: (frame_rate / RTTY_BAUD) as f32,
            rtty_shift_bins: (RTTY_SHIFT / bin_hz).round() as i64,
            any_seg: any_segment(kind, skim_rate, skim_center_hz),
            rtty_hist: RttyHistory::new(),
        };
        sk.keep_rtty_bins();
        sk
    }

    /// Choose the bins the RTTY history keeps: those in an RTTY sub-band,
    /// and those one shift below one, where a space tone can sit.
    fn keep_rtty_bins(&mut self) {
        if self.kind != SkimmerKind::Rtty {
            return;
        }
        let bin_hz = self.skim_rate / FFT_SIZE as f64;
        let center = self.skim_center_hz;
        let shift_hz = self.rtty_shift_bins as f64 * bin_hz;
        self.rtty_hist.set_bins(|k| {
            let off = if k <= FFT_SIZE / 2 { k as i64 } else { k as i64 - FFT_SIZE as i64 };
            let hz = center + off as f64 * bin_hz;
            is_rtty_segment(hz) || is_rtty_segment(hz + shift_hz)
        });
    }

    pub fn set_center(&mut self, center_hz: f64) {
        if (center_hz - self.skim_center_hz).abs() > 1.0 {
            self.skim_center_hz = center_hz;
            self.any_seg = any_segment(self.kind, self.skim_rate, center_hz);
            self.keep_rtty_bins();
            self.reset();
        }
    }

    /// Limit the skimmer to the operator's visible waterfall window; see
    /// [`crate::cw::CwSkimmer::set_view`], which this mirrors. Carriers outside
    /// it are not confirmed, not tracked and not demodulated, and any track
    /// already outside is dropped along with its decoder.
    pub fn set_view(&mut self, view: Option<(f64, f64)>) {
        if self.view == view {
            return;
        }
        self.view = view;
        let Some((lo, hi)) = view else { return };
        let bin_hz = self.skim_rate / FFT_SIZE as f64;
        let center = self.skim_center_hz;
        let visible = |bin: i64| {
            let hz = center + bin as f64 * bin_hz;
            hz >= lo && hz <= hi
        };
        self.tracks.retain(|t| visible(t.bin));
        self.confirm.retain(|&(bin, _)| visible(bin));
    }

    /// Where the front end's own DC spike falls in this window, as an offset in
    /// Hz from the window centre; see [`crate::cw::CwSkimmer::set_dc_offset_hz`],
    /// which this mirrors.
    pub fn set_dc_offset_hz(&mut self, off_hz: f64) {
        self.dc_off_hz = off_hz;
    }

    /// Whether a bin offset from the skim center is on that spike. One outside
    /// this window never matches.
    fn at_dc(&self, off: i64) -> bool {
        let bin = (self.dc_off_hz / (self.skim_rate / FFT_SIZE as f64)).round() as i64;
        (off - bin).abs() < DC_GUARD
    }

    /// Whether an absolute frequency is on screen.
    fn in_view(&self, abs_hz: f64) -> bool {
        match self.view {
            Some((lo, hi)) => abs_hz >= lo && abs_hz <= hi,
            None => true,
        }
    }

    /// Forget every track and re-prime the noise floor (band moved, or the
    /// skimmer was switched off and its state is now stale).
    pub fn reset(&mut self) {
        self.tracks.clear();
        self.confirm.clear();
        self.inbuf.clear();
        self.read_pos = 0;
        self.frames = 0;
        self.rtty_hist.clear();
        self.hop_index = 0;
        for p in self.floor.iter_mut() {
            *p = 0.0;
        }
        for p in self.smooth_power.iter_mut() {
            *p = 0.0;
        }
    }

    pub fn process(&mut self, iq: &[C32]) {
        // Nowhere in this window is a sub-band this skimmer reads, so there is
        // nothing for the transform to find — see [`DigiSkimmer::any_seg`].
        // Ahead of the buffering, so a stand-down does not hand the band back
        // as a backlog when the operator tunes onto one.
        if !self.any_seg {
            return;
        }
        self.inbuf.extend_from_slice(iq);
        while self.read_pos + FFT_SIZE <= self.inbuf.len() {
            let base = self.read_pos;
            for i in 0..FFT_SIZE {
                self.scratch[i] = self.inbuf[base + i] * self.window[i];
            }
            self.fft.process(&mut self.scratch);
            self.on_frame();
            self.read_pos += HOP;
            self.frames = self.frames.saturating_add(1);
            self.hop_index = (self.hop_index + 1) % HOPS_PER_FFT;
            self.now_ms += self.frame_ms as f64;
        }
        if self.read_pos >= FFT_SIZE {
            self.inbuf.drain(..self.read_pos);
            self.read_pos = 0;
        }
    }

    fn new_decoder(&self) -> Decoder {
        match self.kind {
            SkimmerKind::Rtty => Decoder::Rtty(RttyDemod::new(self.rtty_bit_len)),
            _ => Decoder::Psk(Box::new(PskDemod::new(self.psk_sps))),
        }
    }

    fn on_frame(&mut self) {
        let n = FFT_SIZE;
        for k in 0..n {
            self.power[k] = self.scratch[k].norm_sqr();
        }
        self.rtty_hist.push(&self.power);
        // Robust *per-region* noise floor: the median of each ~64-bin region
        // (scaled to a mean), smoothed over time. A continuous carrier occupies a
        // tiny fraction of bins so it can't move its region's median and hide
        // itself; and because the floor is local, a noisy patch of the band no
        // longer inherits a too-low floor from the quieter rest of the window
        // (which let noise / faint non-digimode signals decode).
        if self.frames % FLOOR_EVERY == 0 {
            let smooth = if self.frames < WARMUP { 0.3 } else { 0.1 };
            sdroxide_dsp::noisefloor::update_regions(
                &mut self.floor,
                &self.power,
                &mut self.pscratch,
                REGION_BINS,
                sdroxide_dsp::noisefloor::stride_alpha(smooth, FLOOR_EVERY),
                self.frames == 0,
            );
        }
        if self.frames < WARMUP {
            return;
        }
        // Smooth per-bin power over ~a character time so RTTY's alternating
        // mark/space and PSK's continuous carrier both read as steady energy.
        for k in 0..n {
            self.smooth_power[k] = 0.992 * self.smooth_power[k] + 0.008 * self.power[k];
        }

        // Candidate carriers from the smoothed spectrum, gated to digimode
        // segments and away from the automatic modes (FT8/FT4/WSPR) that would
        // only decode to garbage.
        let bin_hz = self.skim_rate / FFT_SIZE as f64;
        let shift = self.rtty_shift_bins;
        let mut cands = std::mem::take(&mut self.cands);
        cands.clear();
        for k in 0..n {
            let off = self.offset_bin(k);
            if self.at_dc(off) {
                continue;
            }
            if self.smooth_power[k] > self.floor[k] * SMOOTH_ON {
                let abs_hz = self.skim_center_hz + off as f64 * bin_hz;
                // Restrict each skimmer to its mode's well-known calling sub-bands
                // (PSK31 / RTTY areas per band) — not the whole digi segment —
                // and to what the operator can actually see.
                let in_band = match self.kind {
                    SkimmerKind::Rtty => is_rtty_segment(abs_hz),
                    _ => is_psk_segment(abs_hz),
                };
                if in_band && self.in_view(abs_hz) {
                    cands.push((self.smooth_power[k], off));
                }
            }
        }
        cands.sort_unstable_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let spacing = PEAK_SPACING as i64;
        let mut centers = std::mem::take(&mut self.centers);
        centers.clear();
        for &(_, off) in cands.iter() {
            if centers.iter().all(|&c| (c - off).abs() > spacing) {
                centers.push(off);
            }
        }
        // Confirmation: count consecutive frames each candidate persists.
        let mut nextc: Vec<(i64, u32)> = Vec::with_capacity(centers.len());
        for &off in &centers {
            let prev = self
                .confirm
                .iter()
                .find(|(b, _)| (b - off).abs() <= TRACK_TOL)
                .map(|&(_, c)| c)
                .unwrap_or(0);
            nextc.push((off, prev + 1));
        }
        self.confirm = nextc;
        for &(off, count) in &self.confirm {
            // Retry every frame once confirmed until the modulation gate passes;
            // the `near` check below stops a second spawn once a track exists.
            if count < CONFIRM_FRAMES {
                continue;
            }
            let near = self.tracks.iter().any(|t| (t.bin - off).abs() <= spacing);
            if near || self.tracks.len() >= MAX_TRACKS {
                continue;
            }
            // Modulation gate, relative to this carrier's own power (so a strong
            // signal's window sidelobes don't read as a second tone): RTTY needs a
            // comparable tone `shift` below (this bin is the mark); PSK needs a
            // lone carrier (both ±shift bins much weaker than the main).
            let main = self.smooth_power[off.rem_euclid(n as i64) as usize];
            let sp_lo = self.smooth_power[(off - shift).rem_euclid(n as i64) as usize];
            let sp_hi = self.smooth_power[(off + shift).rem_euclid(n as i64) as usize];
            let pair = main * PAIR_FRAC;
            let ok = match self.kind {
                SkimmerKind::Rtty => sp_lo > pair,
                _ => sp_lo < pair && sp_hi < pair,
            };
            if !ok {
                continue;
            }
            let id = self.next_id;
            self.next_id += 1;
            let mut dec = self.new_decoder();
            let mut text = String::new();
            if let Decoder::Rtty(d) = &mut dec {
                // Decode what the signal sent before the track existed.
                let mk = off.rem_euclid(n as i64) as usize;
                let sp = (off - shift).rem_euclid(n as i64) as usize;
                let floor = self.floor[mk].max(1e-12);
                let mut s = String::new();
                for (m, p) in self.rtty_hist.pairs(mk, sp) {
                    d.push(m, p, floor, &mut s);
                }
                append_capped(&mut text, &s);
            }
            self.tracks.push(Track {
                id,
                bin: off,
                dec,
                text,
                last_on_ms: self.now_ms,
                snr_db: 0,
                env: 0.0,
                hits: 0,
                verified_ms: None,
            });
        }
        self.centers = centers;
        self.cands = cands;

        // Advance every track by feeding it this frame's bin(s).
        let now = self.now_ms;
        for t in self.tracks.iter_mut() {
            let k = t.bin.rem_euclid(n as i64) as usize;
            let floor = self.floor[k].max(1e-12);
            t.env = 0.9 * t.env + 0.1 * self.power[k];
            if t.env > floor * OFF_RATIO {
                t.last_on_ms = now;
                t.hits = t.hits.saturating_add(1);
                t.snr_db = (10.0 * (t.env / floor).log10()).round().clamp(-30.0, 60.0) as i16;
            }
            match &mut t.dec {
                Decoder::Psk(demod) => {
                    // Undo the hop's phase advance, 2π·k·m·HOP/FFT_SIZE — see
                    // [`PskDemod`]. `k·m` taken mod the hops per window, so it
                    // stays exact however long the skimmer runs.
                    let turn = (k * self.hop_index) % HOPS_PER_FFT;
                    let ang = -std::f32::consts::TAU * turn as f32 / HOPS_PER_FFT as f32;
                    let mut s = String::new();
                    demod.push(self.scratch[k] * C32::from_polar(1.0, ang), &mut s);
                    append_capped(&mut t.text, &s);
                }
                Decoder::Rtty(demod) => {
                    let mk = k;
                    let sp = (t.bin - self.rtty_shift_bins).rem_euclid(n as i64) as usize;
                    let mut s = String::new();
                    demod.push(self.power[mk], self.power[sp], floor, &mut s);
                    append_capped(&mut t.text, &s);
                }
            }
            // Confirmed only while the signal keys: after it stops, the
            // decoder's measures fade slowly on the noise that is left.
            if t.last_on_ms == now && t.dec.verified() {
                t.verified_ms = Some(now);
            }
        }

        self.tracks.retain(|t| now - t.last_on_ms < PRUNE_MS);
    }

    pub fn spots(&self) -> Vec<SkimmerSpot> {
        let bin_hz = self.skim_rate / FFT_SIZE as f64;
        self.tracks
            .iter()
            .filter_map(|t| {
                if t.hits < MIN_HITS {
                    return None; // not a sustained, confirmed carrier
                }
                let meaty = t.text.chars().filter(|c| c.is_ascii_alphanumeric()).count();
                if meaty < MIN_CHARS {
                    return None;
                }
                // Only a track its decoder has confirmed is spotted: a PSK
                // signal has a symbol clock in its envelope, and an RTTY track
                // must hold its framing. Without that the track is a carrier,
                // noise or another mode. The confirmation holds for a while
                // after the signal stops, so the box can fade out instead of
                // vanishing.
                let verified = t.verified_ms.is_some_and(|v| self.now_ms - v < PRUNE_MS);
                if !verified {
                    return None;
                }
                let callsign = find_callsign(&t.text);
                // The track sits on the carrier the detector locked, which for
                // RTTY is the MARK tone — half a shift above the middle of the
                // signal. Reported at that middle instead: it is where the box
                // belongs over a two-tone signal, and it is the frequency a
                // click has to put the receiver's own tone pair on. PSK has one
                // carrier and the two are the same thing.
                let pair_offset = match self.kind {
                    SkimmerKind::Rtty => RTTY_SHIFT / 2.0,
                    _ => 0.0,
                };
                // PSK knows where in its bin the carrier sits (the AFC's
                // residual), so the spot lands on the carrier, not the bin.
                let fine_hz = match &t.dec {
                    Decoder::Psk(d) => {
                        d.residual() as f64 / std::f64::consts::TAU * (self.skim_rate / HOP as f64)
                    }
                    Decoder::Rtty(_) => 0.0,
                };
                Some(SkimmerSpot {
                    id: t.id,
                    kind: self.kind,
                    freq_hz: self.skim_center_hz + t.bin as f64 * bin_hz + fine_hz - pair_offset,
                    callsign,
                    text: t.text.clone(),
                    snr_db: t.snr_db,
                    wpm: 0,
                    // Active while the signal keys and is still confirmed.
                    // After that the UI fades the box out.
                    active: self.now_ms - t.last_on_ms < ACTIVE_MS
                        && t.verified_ms.is_some_and(|v| self.now_ms - v < ACTIVE_MS),
                })
            })
            .collect()
    }

    fn offset_bin(&self, k: usize) -> i64 {
        let n = FFT_SIZE as i64;
        let k = k as i64;
        if k <= n / 2 { k } else { k - n }
    }

    #[cfg(test)]
    fn debug_dump(&self) {
        let mx = self.smooth_power.iter().cloned().fold(0.0f32, f32::max);
        let floor_avg = self.floor.iter().sum::<f32>() / self.floor.len().max(1) as f32;
        eprintln!(
            "floor(avg)={:.2e} maxsmooth/floor={:.1} tracks={} confirm={:?}",
            floor_avg,
            mx / floor_avg.max(1e-12),
            self.tracks.len(),
            self.confirm
        );
        for t in &self.tracks {
            eprintln!("  track bin{} hits{} text={:?}", t.bin, t.hits, t.text);
        }
    }
}

/// Append decoded text to a spot's text, keeping only its last characters.
/// A box shows one line, so a line break or a tab becomes a space, and a
/// space is not added after another one.
fn append_capped(buf: &mut String, s: &str) {
    if s.is_empty() {
        return;
    }
    for c in s.chars() {
        let c = if c.is_control() { ' ' } else { c };
        if c == ' ' && (buf.is_empty() || buf.ends_with(' ')) {
            continue;
        }
        buf.push(c);
    }
    if buf.chars().count() > TEXT_CAP {
        let drop = buf.chars().count() - TEXT_CAP;
        let cut = buf.char_indices().nth(drop).map(|(i, _)| i).unwrap_or(0);
        buf.drain(..cut);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdroxide_dsp::PskTx;

    #[test]
    fn line_breaks_become_one_space() {
        let mut t = String::from("CQ");
        append_capped(&mut t, "\r\n");
        append_capped(&mut t, "DE AB1CD\r\n\r\n\tK");
        assert_eq!(t, "CQ DE AB1CD K");
    }

    /// Build skim IQ carrying a PSK31 signal at `off_hz` plus light noise.
    fn synth_psk(text: &str, off_hz: f64, rate: f64) -> Vec<C32> {
        // PskTx at carrier 0 yields the real BPSK baseband; shift it to off_hz.
        let mut tx = PskTx::new(rate, 0.0);
        let mut base = Vec::new();
        let mut pre = vec![0.0f32; (rate * 0.6) as usize];
        tx.next_block(&mut pre);
        base.extend_from_slice(&pre);
        tx.push_text(text);
        // Bounded loop (never rely on block/symbol alignment): render until the
        // message is sent, capped so a bug can never exhaust memory.
        let mut guard = 0;
        while tx.sent_chars() < tx.total_chars() && guard < 4000 {
            let mut b = vec![0.0f32; 4096];
            tx.next_block(&mut b);
            base.extend_from_slice(&b);
            guard += 1;
        }
        let mut tail = vec![0.0f32; 8192];
        tx.next_block(&mut tail);
        base.extend_from_slice(&tail);

        let mut seed = 0x2468_1357u32;
        let mut rng = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let dphi = 2.0 * std::f64::consts::PI * off_hz / rate;
        base.iter()
            .enumerate()
            .map(|(i, &a)| {
                let ph = dphi * i as f64;
                let n = 0.03;
                C32::new(a * ph.cos() as f32 + n * rng(), a * ph.sin() as f32 + n * rng())
            })
            .collect()
    }

    /// Small random numbers in [-0.5, 0.5) from a fixed seed.
    fn lcg(mut seed: u32) -> impl FnMut() -> f32 {
        move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        }
    }

    #[test]
    /// The PSK/RTTY skimmer is gated to the visible window too — and clearing
    /// the view puts the whole skim window back.
    #[test]
    fn only_signals_inside_the_view_are_tracked() {
        let rate = 192_000.0;
        let center = 14_070_000.0;
        let off = 2_000.0;
        let iq = synth_psk("CQ CQ DE AB1CD K ", off, rate);

        let mut hidden = DigiSkimmer::new(SkimmerKind::Psk, rate, center);
        hidden.set_view(Some((center + 20_000.0, center + 60_000.0)));
        for chunk in iq.chunks(8192) {
            hidden.process(chunk);
        }
        assert!(hidden.spots().is_empty(), "spotted a carrier outside the view");

        let mut shown = DigiSkimmer::new(SkimmerKind::Psk, rate, center);
        shown.set_view(Some((center + 20_000.0, center + 60_000.0)));
        shown.set_view(None);
        for chunk in iq.chunks(8192) {
            shown.process(chunk);
        }
        assert!(!shown.spots().is_empty(), "no spots with the view cleared");
    }

    /// A window with none of the mode's calling sub-bands in it does no work at
    /// all — the candidate loop would refuse everything the transform found, so
    /// the transform itself is what has to stop.
    #[test]
    fn a_window_with_no_calling_sub_band_skims_nothing() {
        let rate = 192_000.0;
        let off = 2_000.0;
        let iq = synth_psk("CQ CQ DE AB1CD K ", off, rate);

        // The control: the same signal in the 20 m PSK area.
        let mut ham = DigiSkimmer::new(SkimmerKind::Psk, rate, 14_070_000.0);
        for chunk in iq.chunks(8192) {
            ham.process(chunk);
        }
        assert!(!ham.spots().is_empty(), "the control case decoded nothing");

        let mut fm = DigiSkimmer::new(SkimmerKind::Psk, rate, 96_300_000.0);
        for chunk in iq.chunks(8192) {
            fm.process(chunk);
        }
        assert!(fm.spots().is_empty(), "spotted a carrier on the broadcast FM band");

        // And the stand-down travels with the window.
        fm.set_center(14_070_000.0);
        for chunk in iq.chunks(8192) {
            fm.process(chunk);
        }
        assert!(!fm.spots().is_empty(), "nothing decoded after moving onto 20 m");
    }

    /// A PSK31 signal, a weaker one and several kinds of carrier in one
    /// window. Only the two PSK tracks may have the symbol clock. Run with
    /// `--nocapture` to see the line of every track.
    #[test]
    fn symbol_clock_tells_psk_from_carriers() {
        let rate = 192_000.0;
        let center = 14_070_000.0;
        let text = "CQ CQ DE AB1CD AB1CD PSE K THE QUICK BROWN FOX 73 ".repeat(3);
        let strong = synth_psk(&text, 2_000.0, rate);
        let weak = synth_psk(&text, 1_000.0, rate);
        let n = strong.len();
        let mut seed = 0x1357_2468u32;
        let mut rng = move || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let mut wander = 0.0f32;
        let iq: Vec<C32> = (0..n)
            .map(|i| {
                let t = i as f64 / rate;
                let tone = |hz: f64| (std::f64::consts::TAU * hz * t) as f32;
                // A clean carrier.
                let carrier = C32::from_polar(0.5, tone(3_000.0));
                // A carrier with 50 Hz hum on it.
                let hum = 1.0 + 0.3 * (std::f64::consts::TAU * 50.0 * t).sin() as f32;
                let am = C32::from_polar(0.3 * hum, tone(500.0));
                // A weak carrier, a little above the noise.
                let faint = C32::from_polar(0.012, tone(3_500.0));
                // A carrier from a poor oscillator: its phase wanders.
                wander += 0.02 * rng();
                let jitter = C32::from_polar(0.2, tone(-1_500.0) + wander);
                strong[i] + weak[i] * 0.15 + carrier + am + faint + jitter
            })
            .collect();
        let mut sk = DigiSkimmer::new(SkimmerKind::Psk, rate, center);
        for chunk in iq.chunks(8192) {
            sk.process(chunk);
        }
        let bin_hz = rate / FFT_SIZE as f64;
        let mut with_clock = Vec::new();
        for t in &sk.tracks {
            if let Decoder::Psk(d) = &t.dec {
                if d.core.has_symbol_clock() {
                    with_clock.push(t.bin as f64 * bin_hz);
                }
                println!(
                    "track {:7.0} Hz hits {:4} line {:.3} clock {} text {:?}",
                    t.bin as f64 * bin_hz,
                    t.hits,
                    d.core.baud_line(),
                    d.core.has_symbol_clock(),
                    &t.text[t.text.len().saturating_sub(40)..]
                );
            }
        }
        with_clock.sort_by(f64::total_cmp);
        assert_eq!(with_clock.len(), 2, "tracks with clock: {with_clock:?}");
        assert!((with_clock[0] - 1_000.0).abs() < 50.0, "{with_clock:?}");
        assert!((with_clock[1] - 2_000.0).abs() < 50.0, "{with_clock:?}");
    }

    /// Runs a real IQ recording through the PSK skimmer and prints every
    /// track. Set `SKIM_WAV` (stereo float WAV, I right, Q left),
    /// `SKIM_CENTER` (Hz) and `SKIM_CONJ=1` for a mirrored recording, and run
    /// with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn recording_probe() {
        let Ok(path) = std::env::var("SKIM_WAV") else { return };
        let center: f64 = std::env::var("SKIM_CENTER").unwrap().parse().unwrap();
        let conj = std::env::var("SKIM_CONJ").is_ok_and(|v| v == "1");
        let b = std::fs::read(path).unwrap();
        let rate = u32::from_le_bytes(b[24..28].try_into().unwrap()) as f64;
        let data = b.windows(4).position(|w| w == b"data").unwrap() + 8;
        let iq: Vec<C32> = b[data..]
            .chunks_exact(8)
            .map(|c| {
                let l = f32::from_le_bytes(c[0..4].try_into().unwrap());
                let r = f32::from_le_bytes(c[4..8].try_into().unwrap());
                if conj { C32::new(r, -l) } else { C32::new(r, l) }
            })
            .collect();
        let mut sk = DigiSkimmer::new(SkimmerKind::Psk, rate, center);
        for chunk in iq.chunks(8192) {
            sk.process(chunk);
        }
        let bin_hz = rate / FFT_SIZE as f64;
        let spotted: Vec<f64> = sk.spots().iter().map(|s| s.freq_hz).collect();
        for t in &sk.tracks {
            if let Decoder::Psk(d) = &t.dec {
                let hz = center + t.bin as f64 * bin_hz;
                let spot = spotted.iter().any(|&f| (f - hz).abs() < 2.0 * bin_hz);
                println!(
                    "{:10.0} Hz hits {:5} snr {:3} line {:.3} clock {:5} spot {:5} text {:?}",
                    hz,
                    t.hits,
                    t.snr_db,
                    d.core.baud_line(),
                    d.core.has_symbol_clock(),
                    spot,
                    &t.text[t.text.len().saturating_sub(40)..]
                );
            }
        }
    }

    /// When the signal stops, its box stays for a few seconds, marked
    /// inactive, so the UI can fade it out instead of it vanishing.
    #[test]
    fn a_psk_box_stays_to_fade_after_the_signal_stops() {
        let rate = 192_000.0;
        let center = 14_070_000.0;
        let mut iq = synth_psk("CQ CQ DE AB1CD AB1CD K ", 2_000.0, rate);
        let mut rng = lcg(3);
        // The transmitter ends with a plain carrier for a while; the box goes
        // inactive 2.5 s after that.
        iq.extend((0..(rate * 5.0) as usize).map(|_| C32::new(0.03 * rng(), 0.03 * rng())));
        let mut sk = DigiSkimmer::new(SkimmerKind::Psk, rate, center);
        for chunk in iq.chunks(8192) {
            sk.process(chunk);
        }
        let spots = sk.spots();
        let s = spots.iter().find(|s| s.text.contains("AB1CD"));
        assert!(s.is_some_and(|s| !s.active), "no inactive box 5 s after the end: {spots:?}");
    }

    #[test]
    fn decodes_a_psk_signal() {
        let rate = 192_000.0;
        // Signal at 14.072 MHz: in the PSK area, clear of FT8 (14.074)/FT4/WSPR.
        let center = 14_070_000.0;
        let off = 2_000.0;
        let iq = synth_psk("CQ CQ DE AB1CD K ", off, rate);
        let mut sk = DigiSkimmer::new(SkimmerKind::Psk, rate, center);
        for chunk in iq.chunks(8192) {
            sk.process(chunk);
        }
        let spots = sk.spots();
        assert!(!spots.is_empty(), "no PSK spots decoded");
        let s = spots
            .iter()
            .min_by(|a, b| {
                (a.freq_hz - (center + off))
                    .abs()
                    .partial_cmp(&(b.freq_hz - (center + off)).abs())
                    .unwrap()
            })
            .unwrap();
        // The coarse filterbank resolves the carrier to ~a couple of bins; the
        // operator clicks and fine-tunes in the panel.
        assert!(
            (s.freq_hz - (center + off)).abs() < 4.0 * bin_tol(rate),
            "freq {} vs {}",
            s.freq_hz,
            center + off
        );
        // The confirmation gate must reject noise: a lone carrier yields a small
        // number of spots (ideally one), not a spray of false tracks.
        assert!(spots.len() <= 3, "too many spots (noise not rejected): {}", spots.len());
        // Real copy, not just *some* text: varicode prints letters off noise, so
        // a non-empty check passed while this decoded garbage (#822).
        assert!(s.text.contains("AB1CD"), "garbled copy: {:?}", s.text);
    }

    /// A carrier anywhere decodes: on bins whose index is and isn't a multiple
    /// of the hops per window (the hop's phase advance, #822), and anywhere
    /// within a bin (the residual the AFC takes out) — not just on every 16th
    /// bin centre. The spot also lands on the carrier, not its bin centre.
    #[test]
    fn decodes_psk_at_any_offset() {
        let rate = 192_000.0;
        let center = 14_070_000.0;
        let bin_hz = rate / FFT_SIZE as f64;
        let mut bad = Vec::new();
        // 1.37 bins apart: walks through every k mod 16 and spread of in-bin
        // fractions, from a bin centre to half a bin off.
        for j in 0..13 {
            let off = 1500.0 + j as f64 * 1.37 * bin_hz;
            let iq = synth_psk("CQ CQ DE AB1CD AB1CD K ", off, rate);
            let mut sk = DigiSkimmer::new(SkimmerKind::Psk, rate, center);
            for chunk in iq.chunks(8192) {
                sk.process(chunk);
            }
            let hit = sk.spots().into_iter().find(|s| s.text.contains("AB1CD"));
            // Within a few Hz rather than exact: idling PSK31 is two tones
            // ±15.6 Hz, and a carrier near a bin's edge has them weighted
            // unequally, pulling the estimate a little toward the bin centre.
            // Well inside what the panel's own AFC takes up on a click.
            match hit {
                Some(s) if (s.freq_hz - (center + off)).abs() < 6.0 => {}
                other => bad.push((off, other.map(|s| (s.freq_hz - center, s.text)))),
            }
        }
        assert!(bad.is_empty(), "offsets without clean copy at the carrier: {bad:?}");
    }

    #[test]
    fn floor_tracks_the_local_noise_level() {
        // Regression for "decodes noise / faint signals": the per-region floor
        // must follow the *local* noise level, so a noisy patch of the band gets
        // its own high floor instead of inheriting a too-low one from the quiet
        // rest of the window. Build band-limited noise that's loud only in
        // +30..+50 kHz and quiet elsewhere, and confirm the floor reflects it.
        let rate = 192_000.0;
        let center = 14_070_000.0;
        let bin_hz = rate / FFT_SIZE as f64;

        let mut seed = 0x1357_9bdfu32;
        let mut rng = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        // Construct one block's spectrum (low white noise everywhere, elevated in
        // the sub-band), IFFT to a band-limited-noise time block, then tile it.
        let mut spec = vec![C32::default(); FFT_SIZE];
        for (k, s) in spec.iter_mut().enumerate() {
            let off = if k <= FFT_SIZE / 2 { k as i64 } else { k as i64 - FFT_SIZE as i64 };
            let hz = off as f64 * bin_hz;
            let amp = if (30_000.0..50_000.0).contains(&hz) { 0.30 } else { 0.02 };
            *s = C32::new(amp * rng(), amp * rng());
        }
        rustfft::FftPlanner::<f32>::new().plan_fft_inverse(FFT_SIZE).process(&mut spec);
        let block = spec;
        let mut sk = DigiSkimmer::new(SkimmerKind::Psk, rate, center);
        for _ in 0..80 {
            sk.process(&block);
        }
        let loud = (40_000.0 / bin_hz) as usize; // +40 kHz (loud sub-band)
        let quiet = FFT_SIZE - (40_000.0 / bin_hz) as usize; // -40 kHz (quiet)
        assert!(
            sk.floor[loud] > 5.0 * sk.floor[quiet],
            "floor not local: loud {:.2e} vs quiet {:.2e}",
            sk.floor[loud],
            sk.floor[quiet]
        );
    }

    fn bin_tol(rate: f64) -> f64 {
        rate / FFT_SIZE as f64 // ±1 bin
    }

    /// Real RTTY audio with its middle at `tone_hz`, `secs` long. The text
    /// repeats until the time is full.
    fn rtty_audio(text: &str, tone_hz: f64, rate: f64, secs: f64) -> Vec<f32> {
        let n = (rate * secs) as usize;
        let mut tx = sdroxide_dsp::RttyTx::new(rate, tone_hz, RTTY_BAUD, RTTY_SHIFT);
        let mut out = Vec::with_capacity(n + 4096);
        while out.len() < n {
            if tx.drained() {
                tx.push_text(text);
            }
            let mut b = vec![0.0f32; 4096];
            tx.next_block(&mut b);
            out.extend_from_slice(&b);
        }
        out.truncate(n);
        out
    }

    /// Real FSK at `tone_hz` with random bits at `baud`: the tones and the
    /// rate of RTTY, but no start and stop bits.
    fn random_fsk(tone_hz: f64, baud: f64, rate: f64, n: usize, seed: u32) -> Vec<f32> {
        let mut rng = lcg(seed);
        let spb = rate / baud;
        let mut ph = 0.0f64;
        let mut mark = true;
        (0..n)
            .map(|i| {
                if (i as f64 / spb).fract() < 1.0 / spb {
                    mark = rng() > 0.0;
                }
                let f = tone_hz + if mark { RTTY_SHIFT / 2.0 } else { -RTTY_SHIFT / 2.0 };
                ph = (ph + std::f64::consts::TAU * f / rate) % std::f64::consts::TAU;
                ph.cos() as f32
            })
            .collect()
    }

    /// Turns real audio into IQ: keeps only the positive frequencies.
    fn analytic(real: &[f32]) -> Vec<C32> {
        let n = real.len();
        let mut buf: Vec<C32> = real.iter().map(|&x| C32::new(x, 0.0)).collect();
        let mut planner = rustfft::FftPlanner::<f32>::new();
        planner.plan_fft_forward(n).process(&mut buf);
        for (k, z) in buf.iter_mut().enumerate() {
            *z *= if k == 0 || 2 * k == n {
                1.0 / n as f32
            } else if 2 * k < n {
                2.0 / n as f32
            } else {
                0.0
            };
        }
        planner.plan_fft_inverse(n).process(&mut buf);
        buf
    }

    /// One window with real RTTY and the kinds of signal that should not be
    /// read as RTTY: random FSK without framing, FSK at 75 baud, a wide noise
    /// band like a voice signal, and two plain carriers one shift apart.
    fn rtty_test_window(rate: f64, secs: f64) -> Vec<C32> {
        let text = "CQ CQ DE AB1CD AB1CD PSE K RYRYRY THE QUICK BROWN FOX 73 ";
        let n = (rate * secs) as usize;
        let strong = rtty_audio(text, 3_000.0, rate, secs);
        let weak = rtty_audio(text, 4_500.0, rate, secs);
        let fsk = random_fsk(6_000.0, RTTY_BAUD, rate, n, 7);
        let fast = random_fsk(7_500.0, 75.0, rate, n, 11);
        let mut rng = lcg(0x5eed_1234);
        // Wide noise band: white noise through a two-pole resonator, about
        // 400 Hz wide, at 12 kHz.
        let (r, w) = (0.987f64, std::f64::consts::TAU * 12_000.0 / rate);
        let (mut y1, mut y2) = (0.0f64, 0.0f64);
        let mut real = Vec::with_capacity(n);
        for i in 0..n {
            let t = i as f64 / rate;
            let y = rng() as f64 + 2.0 * r * w.cos() * y1 - r * r * y2;
            y2 = y1;
            y1 = y;
            let carriers = 0.5
                * ((std::f64::consts::TAU * 14_585.0 * t).cos()
                    + (std::f64::consts::TAU * 14_415.0 * t).cos());
            real.push(
                strong[i]
                    + 0.15 * weak[i]
                    + fsk[i]
                    + fast[i]
                    + (0.02 * y) as f32
                    + carriers as f32
                    + 0.05 * rng(),
            );
        }
        analytic(&real)
    }

    /// RTTY in white noise at falling levels. Prints how often the spot shows
    /// and how much of the text is right. Run with `--ignored --nocapture`.
    #[test]
    #[ignore]
    fn rtty_sensitivity_probe() {
        let rate = 192_000.0;
        let center = 28_085_000.0;
        let text = "CQ CQ DE AB1CD AB1CD PSE K RYRYRY THE QUICK BROWN FOX 73 ";
        let clean = rtty_audio(text, 5_000.0, rate, 20.0);
        for noise in [8.0f32, 10.0, 12.0, 14.0, 16.0, 20.0, 24.0] {
            let mut rng = lcg(99);
            let real: Vec<f32> = clean.iter().map(|&x| x + noise * rng()).collect();
            let iq = analytic(&real);
            let mut sk = DigiSkimmer::new(SkimmerKind::Rtty, rate, center);
            let (mut polls, mut shown) = (0, 0);
            let mut last = String::new();
            for chunk in iq.chunks(8192) {
                sk.process(chunk);
                polls += 1;
                if let Some(s) =
                    sk.spots().into_iter().find(|s| (s.freq_hz - center - 5_000.0).abs() < 150.0)
                {
                    shown += 1;
                    last = s.text;
                }
            }
            let track = sk
                .tracks
                .iter()
                .any(|t| ((t.bin as f64) * rate / FFT_SIZE as f64 - 5_085.0).abs() < 150.0);
            let raw: String = sk
                .tracks
                .iter()
                .filter(|t| ((t.bin as f64) * rate / FFT_SIZE as f64 - 5_085.0).abs() < 150.0)
                .map(|t| t.text.clone())
                .collect();
            println!("  track {track} raw {raw:?}");
            let words = ["CQ", "AB1CD", "PSE", "RYRYRY", "QUICK", "BROWN", "FOX", "73"];
            let good = words.iter().filter(|w| last.contains(*w)).count();
            // SNR in 300 Hz: tone power 0.5, noise power noise^2/12 over rate/2.
            let snr = 10.0 * (0.5 / ((noise * noise / 12.0) as f64 * 300.0 / (rate / 2.0))).log10();
            println!(
                "noise {noise:.1} snr(300 Hz) {snr:5.1} dB shown {shown:3}/{polls} words {good}/8 {last:?}"
            );
        }
    }

    /// IQ with one short RTTY transmission at +5 kHz: a second of nothing,
    /// half a second of idle mark, `msg`, then three seconds of nothing. All
    /// in white noise of peak `noise`.
    fn rtty_burst(msg: &str, noise: f32, rate: f64) -> Vec<C32> {
        let mut tx = sdroxide_dsp::RttyTx::new(rate, 5_000.0, RTTY_BAUD, RTTY_SHIFT);
        let mut real = vec![0.0f32; rate as usize];
        let mut idle = vec![0.0f32; (rate * 0.5) as usize];
        tx.next_block(&mut idle);
        real.extend_from_slice(&idle);
        tx.push_text(msg);
        while !tx.drained() {
            let mut b = vec![0.0f32; 4096];
            tx.next_block(&mut b);
            real.extend_from_slice(&b);
        }
        real.extend(std::iter::repeat_n(0.0, (rate * 3.0) as usize));
        let mut rng = lcg(5);
        for x in real.iter_mut() {
            *x += noise * rng();
        }
        analytic(&real)
    }

    /// An RTTY signal in the FT2 window on 20 m (14.084 to 14.087 MHz) is
    /// spotted. This window is busy in RTTY contests.
    #[test]
    fn rtty_in_the_ft2_window_is_spotted() {
        let rate = 192_000.0;
        let center = 14_081_000.0;
        let iq = rtty_burst("CQ TEST DL1ABC DL1ABC ", 4.0, rate);
        let mut sk = DigiSkimmer::new(SkimmerKind::Rtty, rate, center);
        let mut last = None;
        for chunk in iq.chunks(8192) {
            sk.process(chunk);
            if let Some(s) =
                sk.spots().into_iter().find(|s| (s.freq_hz - center - 5_000.0).abs() < 150.0)
            {
                last = Some(s.text);
            }
        }
        let text = last.expect("no spot in the FT2 window");
        assert!(text.contains("DL1ABC"), "read {text:?}");
    }

    /// A short contest exchange is spotted, with its text from the first
    /// character. The track only starts after the signal has run for a
    /// while, so this needs the history ([`RttyHistory`]). And nothing is
    /// made up from the noise after the signal ends.
    #[test]
    fn a_short_rtty_exchange_is_spotted_in_full() {
        let rate = 192_000.0;
        let center = 28_085_000.0;
        for (msg, noise) in [("TU DL1ABC ", 4.0), ("DL1ABC 599 15 15 DL1ABC ", 4.0)] {
            let iq = rtty_burst(msg, noise, rate);
            let mut sk = DigiSkimmer::new(SkimmerKind::Rtty, rate, center);
            let mut last = None;
            for chunk in iq.chunks(8192) {
                sk.process(chunk);
                if let Some(s) =
                    sk.spots().into_iter().find(|s| (s.freq_hz - center - 5_000.0).abs() < 150.0)
                {
                    last = Some(s.text);
                }
            }
            assert_eq!(last.as_deref(), Some(msg), "noise {noise}");
        }
    }

    /// When the signal stops, its box stays for a few seconds, marked
    /// inactive, so the UI can fade it out instead of it vanishing.
    #[test]
    fn an_rtty_box_stays_to_fade_after_the_signal_stops() {
        let rate = 192_000.0;
        let center = 28_085_000.0;
        // Three seconds of noise follow the text; the box goes inactive
        // 2.5 s after the signal.
        let iq = rtty_burst("CQ TEST DL1ABC DL1ABC TEST ", 4.0, rate);
        let mut sk = DigiSkimmer::new(SkimmerKind::Rtty, rate, center);
        for chunk in iq.chunks(8192) {
            sk.process(chunk);
        }
        let spots = sk.spots();
        let s = spots.iter().find(|s| s.text.contains("DL1ABC"));
        assert!(s.is_some_and(|s| !s.active), "no inactive box after the end: {spots:?}");
    }

    /// Real RTTY is spotted, and nothing else in [`rtty_test_window`] is:
    /// not random FSK without framing, not FSK at 75 baud, not a wide noise
    /// band, not two carriers one shift apart. The spots are read after every
    /// chunk, as the UI does, so a spot that shows only for a moment counts
    /// too.
    #[test]
    fn only_real_rtty_is_spotted() {
        let rate = 192_000.0;
        let center = 28_085_000.0;
        let iq = rtty_test_window(rate, 20.0);
        let mut sk = DigiSkimmer::new(SkimmerKind::Rtty, rate, center);
        let mut seen: std::collections::BTreeMap<i64, usize> = Default::default();
        for chunk in iq.chunks(8192) {
            sk.process(chunk);
            for s in sk.spots() {
                *seen.entry((s.freq_hz - center).round() as i64).or_default() += 1;
            }
        }
        for s in sk.spots() {
            assert!(s.text.contains("AB1CD"), "garbled copy: {:?}", s.text);
        }
        let places: Vec<i64> = seen.keys().copied().collect();
        assert_eq!(places.len(), 2, "spots at {seen:?}");
        assert!((places[0] - 3_000).abs() < 150 && (places[1] - 4_500).abs() < 150, "{seen:?}");
    }
}
