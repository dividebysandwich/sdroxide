use serde::{Deserialize, Serialize};

use crate::{AgcMode, Band, Mode, NrLevel};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Vfo {
    A,
    B,
}

impl Vfo {
    /// 0 for A, 1 for B — for the per-VFO arrays the engine keeps alongside the
    /// two dials (the mode each one was left in, and its filter).
    #[must_use]
    pub fn index(self) -> usize {
        match self {
            Vfo::A => 0,
            Vfo::B => 1,
        }
    }
}

/// Receiver slot: the main receiver or the sub receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RxId {
    Main,
    Sub,
}

impl RxId {
    pub fn index(self) -> usize {
        match self {
            RxId::Main => 0,
            RxId::Sub => 1,
        }
    }
}

/// RIT/XIT style offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct OffsetState {
    pub enabled: bool,
    pub hz: i32,
}

impl OffsetState {
    pub fn effective_hz(self) -> f64 {
        if self.enabled { self.hz as f64 } else { 0.0 }
    }
}

/// Squelch fully open (slider minimum).
pub const SQUELCH_OPEN_DB: f32 = -150.0;

/// Squelch fully closed (slider maximum): the top of the scale the threshold is
/// measured on, which is full scale.
///
/// [`RxState::squelch_db`] is compared against the *post-filter passband power
/// in dBFS*, and that runs all the way to 0 for a signal filling the converter.
/// The rail used to stop at −30, which is more travel than an ordinary SDR
/// needs — its noise floor is far below that — but not a threshold an ordinary
/// SDR is the only kind of front end there is.
///
/// A stream that carries the *radio's* AGC sits an order of magnitude higher:
/// an Icom's 12 kHz IF over the LAN is a levelled IF, so on a quiet band its
/// noise arrives near the top of the scale, above anything the old rail could
/// reach, and the gate never closed at any setting the operator could ask for
/// (issue #394). The extra 30 dB costs the rail a quarter of its resolution
/// and is the difference between a control that works there and one that does
/// not.
pub const SQUELCH_CLOSED_DB: f32 = 0.0;

/// Ceiling for [`RxState::manual_gain_db`], matching the AGC's own maximum.
pub const MAX_MANUAL_GAIN_DB: f32 = 120.0;

/// Per-receiver settings.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RxState {
    pub mode: Mode,
    /// Passband edges in Hz relative to the VFO frequency.
    pub filter_lo: f32,
    pub filter_hi: f32,
    pub agc: AgcMode,
    pub agc_max_gain_db: f32,
    /// Fixed audio gain applied while `agc` is [`AgcMode::Off`]. Without one,
    /// switching the AGC off would leave the demodulator's raw output — for a
    /// weak SSB signal, tens of dB below anything audible.
    pub manual_gain_db: f32,
    /// 0.0..=1.0
    pub volume: f32,
    pub muted: bool,
    /// Audio gates closed below this post-filter power (dBFS).
    /// [`SQUELCH_OPEN_DB`] = always open.
    pub squelch_db: f32,
    /// Spectral noise-reduction intensity on the demodulated audio.
    pub noise_reduction: NrLevel,
    /// Adaptive auto-notch (ANC): cancel constant tone elements in the audio.
    pub auto_notch: bool,
    /// Allow WFM broadcast stereo when the 19 kHz pilot locks. Ignored in every
    /// other mode.
    pub wfm_stereo: bool,
    /// Tone squelch: the CTCSS tone or DCS code that must also be present before
    /// the audio gate opens. `None` (the default) is carrier squelch — the
    /// gate follows [`Self::squelch_db`] alone. NFM only.
    pub tone_sql: Option<crate::SubTone>,
    /// Binaural (pseudo-stereo) audio: spread the passband across the stereo
    /// image, so that pitch becomes direction and tuning a signal floats it
    /// from one ear to the other. CW and SSB ([`crate::Mode::binaural_audio`]),
    /// and read from the main receiver alone — the sub receiver *is* the other
    /// ear, and claims it whenever it is running.
    pub binaural: bool,
    /// Hum filter on the listener audio: a high-pass that takes 50/60 Hz mains
    /// hum and its first harmonics (`sdroxide_dsp::HumFilter`). Appended for
    /// the usual reason — postcard numbers fields by position.
    #[serde(default)]
    pub hum_filter: bool,
    /// SK filter on the listener audio: each FFT bin's gain from its spectral
    /// kurtosis, so steady noise is cut and what comes and goes is kept
    /// (`sdroxide_dsp::SkFilter`). Appended for the same reason.
    #[serde(default)]
    pub sk_filter: bool,
    /// The SK filter's time constant, in seconds: long, a curve that settles
    /// into the channel; short (0.1 s), a gate on the syllables as well.
    #[serde(default = "sk_filter_default_tau")]
    pub sk_filter_tau_s: f32,
    /// How fast an SK bin opens when it becomes active, and how fast it closes
    /// once it is not, in seconds. A long close leaves each syllable a tail in
    /// the bins it used — HDZ: "wie in der Tropfsteinhöhle".
    #[serde(default = "sk_filter_default_open")]
    pub sk_filter_open_s: f32,
    #[serde(default = "sk_filter_default_close")]
    pub sk_filter_close_s: f32,
    /// Bins either side the SK mask is smoothed over (1 to start with).
    #[serde(default = "sk_filter_default_width")]
    pub sk_filter_width: u8,
    /// Run the SK filter behind the NR engine instead of ahead of the AGC:
    /// HDZ heard it as a post-processor that lifts the formants RNN and DFNR
    /// leave ("Variante B, Reihung gedreht"). On to start with: all four
    /// presets were tuned behind NR.
    // Why: HDZ 2026-11-11: "in NR der SK-Filter sollte 'nach NR' als Default
    //      haben".
    #[serde(default = "sk_filter_default_after_nr")]
    pub sk_filter_after_nr: bool,
    /// Gain added right after the SK filter, in dB ([`SK_FILTER_BOOST_RANGE_DB`]).
    /// The filter only takes level away — noise bins down to −20 dB, the rest
    /// at unity — and behind NR it also sits behind the AGC, so nothing puts
    /// the level back: the result can be very quiet. Ahead of the AGC the
    /// AGC restores it, so the boost only applies behind NR. A soft limiter
    /// keeps a boosted peak off full scale. [`SK_FILTER_DEFAULT_BOOST_DB`] to
    /// start with, also for a state stored before the field existed.
    // Why: HDZ 2026-11-13: "beim SK würde ich gerne einen kleinen
    //      Lautstärke-Booster noch dazu haben, weil das Ergebnis sehr leise
    //      sein kann"; "plus 5 dB Defaultwert".
    #[serde(default = "sk_filter_default_boost")]
    pub sk_filter_boost_db: f32,
    /// NFM "FM-Decrackle": the click eliminator that takes out the 2π phase
    /// slips a weak FM signal turns into crackle, ~1 ms look-ahead. Ignored
    /// outside NFM.
    #[serde(default = "fm_decrackle_default_on")]
    pub fm_decrackle: bool,
    /// NFM de-emphasis, 6 dB per octave above 300 Hz. Ignored outside NFM.
    #[serde(default = "fm_decrackle_default_on")]
    pub fm_deemph: bool,
    /// How deep the magnitude must dip, as a share of its mean over ±1 ms, for
    /// a phase jump to count as a slip. Higher repairs more.
    #[serde(default = "fm_decrackle_default_dip")]
    pub fm_decrackle_dip: f32,
    /// What SAM hears after its carrier loop: both sidebands as always, the
    /// two combined frequency by frequency against selective fading (MRC, the
    /// start), or one sideband alone against an interferer on the other side.
    /// Ignored outside SAM.
    #[serde(default)]
    pub sam_sideband: SamSideband,
    /// How long MRC averages each sideband's quality, in seconds: one of
    /// [`SAM_MRC_TAU_CHOICES_S`]. Shorter follows fast fading, longer is
    /// steadier. Ignored by DSB, USB and LSB.
    #[serde(default = "sam_mrc_default_tau")]
    pub sam_mrc_tau_s: f32,
    /// MRC+MEM's strength, 0–1: 0 lets the memory rest (the UI then runs
    /// MRC+NR itself, without the delay), 1 is full. Kept per mode, like the
    /// rest of the SAM row.
    // Why: HDZ 2026-11-27: "ich würde gerne einen regler für noch mehr bumm
    //      haben, um den effekt kennenzulernen".
    // Why kept, and 0 to start: HDZ 2026-11-29: "die default einstellungen
    //      der NR filter sollten sich gemerkt werden und ohne historie auf die
    //      kleinste einheit zurückfallen".
    #[serde(default = "sam_mem_default_boost")]
    pub sam_mem_boost: f32,
    /// The CW peak filter (APF): a narrow audio peak centred on the CW pitch,
    /// lifting the signal being copied above the noise and its neighbours.
    /// CW only, per receiver and per mode like the notch; off until the
    /// operator switches it on.
    #[serde(default)]
    pub cw_peak: CwPeak,
}

/// The CW peak filter's setting — see [`RxState::cw_peak`].
///
/// A peaking bell on the demodulated audio, centred on the middle of the CW
/// passband, which is the sidetone pitch (the engine keeps the passband there),
/// so it follows the pitch without a frequency of its own.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CwPeak {
    pub on: bool,
    /// The bell's width in Hz (its bandwidth, pitch ÷ Q).
    pub width_hz: f32,
    /// How far the bell lifts the pitch, in dB.
    pub gain_db: f32,
}

impl Default for CwPeak {
    fn default() -> Self {
        CwPeak { on: false, width_hz: 100.0, gain_db: 6.0 }
    }
}

impl CwPeak {
    /// The widths offered, in Hz: narrow enough to pick one signal out of a
    /// pile-up, wide enough to keep a drifting one.
    pub const WIDTH_HZ_RANGE: std::ops::RangeInclusive<f32> = 20.0..=200.0;
    /// The lift offered, in dB. Ahead of the AGC, so a large lift is levelled
    /// rather than played louder.
    pub const GAIN_DB_RANGE: std::ops::RangeInclusive<f32> = 1.0..=20.0;

    /// This setting with its width and gain kept inside the ranges offered —
    /// a client's value is stored in `modeprofiles.json` and laid on the
    /// filter again at every mode change.
    pub fn clamped(self) -> Self {
        let clamp = |v: f32, r: std::ops::RangeInclusive<f32>| {
            if v.is_finite() { v.clamp(*r.start(), *r.end()) } else { *r.start() }
        };
        CwPeak {
            on: self.on,
            width_hz: clamp(self.width_hz, Self::WIDTH_HZ_RANGE),
            gain_db: clamp(self.gain_db, Self::GAIN_DB_RANGE),
        }
    }
}

/// MRC's averaging times on offer, and the one to start with.
// Why three steps, not a field: HDZ 2026-11-16, after a τ field from 0.05 to
//      1 s: "der Zeitregler hat kaum Auswirkungen, 0.2 sek wäre universell",
//      then "die Zeiten kannst du mit 0.2 sek und 0.5 und 1 sek togglebar
//      machen". On the bench 0.1 to 0.25 s lay within 0.23 dB of each other.
pub const SAM_MRC_TAU_CHOICES_S: [f32; 3] = [0.2, 0.5, 1.0];
pub const SAM_MRC_DEFAULT_TAU_S: f32 = 0.2;

fn sam_mrc_default_tau() -> f32 {
    SAM_MRC_DEFAULT_TAU_S
}

/// MRC+MEM's strength to start with, and its range.
pub const SAM_MEM_DEFAULT_BOOST: f32 = 0.0;
pub const SAM_MEM_BOOST_RANGE: (f32, f32) = (0.0, 1.0);

fn sam_mem_default_boost() -> f32 {
    SAM_MEM_DEFAULT_BOOST
}

/// The offered averaging time nearest to `tau_s` (the start for NaN).
pub fn sam_mrc_tau_snap(tau_s: f32) -> f32 {
    if !tau_s.is_finite() {
        return SAM_MRC_DEFAULT_TAU_S;
    }
    SAM_MRC_TAU_CHOICES_S
        .into_iter()
        .min_by(|a, b| (a - tau_s).abs().total_cmp(&(b - tau_s).abs()))
        .unwrap_or(SAM_MRC_DEFAULT_TAU_S)
}

/// SAM's sidebands after the carrier loop. All but [`SamSideband::Both`] go
/// through the per-frequency combiner and the level-steered carrier loop
/// (`sdroxide_dsp` `sam_mrc`), about 27 ms of delay; `Both` is plain SAM, the
/// unchanged detector.
//
// Why the four: HDZ 2026-11-16: "neben SAM MRC noch SAM USB und SAM LSB, damit
//      wir da alle SAM-Varianten haben".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum SamSideband {
    /// Both sidebands with equal weight: plain SAM.
    Both,
    /// Both, combined per frequency by how well each came through.
    #[default]
    Mrc,
    /// The upper sideband alone.
    Upper,
    /// The lower sideband alone.
    Lower,
    // Appended, not beside `Mrc`: the wire carries the variant index.
    /// MRC, then a noise filter whose noise is measured per sideband.
    // Why: HDZ 2026-11-27: "rauschen bekämpfen, mach a, repariere mrc".
    MrcNr,
    /// MRC+NR, then fading notches filled from a pattern memory of the last
    /// 2.5 s and the next 0.5 s (0.5 s more delay).
    // Why: HDZ 2026-11-27: "wir bräuchten ein 'musterspeicher' … 0.5 sek
    //      sind gut vertretbar, entwickle was schönes dazu".
    MrcMem,
}

impl SamSideband {
    /// Display order of the picker.
    pub const ALL: [SamSideband; 6] = [
        SamSideband::Both,
        SamSideband::Mrc,
        SamSideband::MrcNr,
        SamSideband::MrcMem,
        SamSideband::Upper,
        SamSideband::Lower,
    ];
}

/// FM-Decrackle sensitivity: the bench optimum, and the range the NR menu
/// offers. The share is a window's minimum magnitude against its mean, so from
/// about 1 the test holds everywhere and only the phase jump is left. On the
/// bench (NFM, 5.4 kHz filter, ±2 kHz deviation) a clean signal is left
/// untouched up to 0.7 and loses 22 → 15 dB SINAD at 0.8 (fast modulation
/// taken for slips); the top sits one step short of that.
//
// Why: HDZ 2026-11-10: "am festen Träger könnte noch ne Schippe mehr drauf"
//      (0.3 → 0.5); 2026-11-11: "0.5 habe ich selber gehört und es war gut",
//      top at 0.6.
pub const FM_DECRACKLE_DEFAULT_DIP: f32 = 0.2;
pub const FM_DECRACKLE_DIP_RANGE: (f32, f32) = (0.1, 0.6);

fn fm_decrackle_default_on() -> bool {
    true
}

fn fm_decrackle_default_dip() -> f32 {
    FM_DECRACKLE_DEFAULT_DIP
}

/// Whether the SK filter runs behind the NR engine to start with.
pub const SK_FILTER_DEFAULT_AFTER_NR: bool = true;

/// The SK boost the NR menu offers, in dB.
pub const SK_FILTER_BOOST_RANGE_DB: (f32, f32) = (0.0, 18.0);
/// The SK boost to start with, in dB.
pub const SK_FILTER_DEFAULT_BOOST_DB: f32 = 6.0;

fn sk_filter_default_boost() -> f32 {
    SK_FILTER_DEFAULT_BOOST_DB
}

fn sk_filter_default_after_nr() -> bool {
    SK_FILTER_DEFAULT_AFTER_NR
}

/// The SK filter's time constant to start with, in seconds (HDZ 2026-11-10:
/// "tau einstellbar, 0.1 ist gut").
pub const SK_FILTER_DEFAULT_TAU_S: f32 = 0.1;
/// The time constants the NR menu offers, in seconds.
pub const SK_FILTER_TAU_RANGE_S: (f32, f32) = (0.05, 10.0);

fn sk_filter_default_tau() -> f32 {
    SK_FILTER_DEFAULT_TAU_S
}

/// The SK filter's open and close times, in seconds, and the ranges the
/// engine clamps them to.
///
/// The SK row is one switch since 2026-11-29, and every `SK_FILTER_DEFAULT_*`
/// is its one recipe: τ 0.10 s, open 0.010 s, close 0.11 s, width ±3, behind
/// NR, +6 dB. The UI sends exactly these when SK goes on.
// Why: HDZ 2026-11-29: "den sk filter vereinfachen, der ist zu kompliziert,
//      ich denke wir kreieren einen preset nur mit diesen parametern" (his row
//      at the time: τ 0.10 s, auf 0.010 s, zu 0.11 s, Breite ±3, nach NR,
//      +6 dB).
pub const SK_FILTER_DEFAULT_OPEN_S: f32 = 0.01;
pub const SK_FILTER_DEFAULT_CLOSE_S: f32 = 0.11;
pub const SK_FILTER_OPEN_RANGE_S: (f32, f32) = (0.005, 1.0);
pub const SK_FILTER_CLOSE_RANGE_S: (f32, f32) = (0.01, 5.0);

fn sk_filter_default_open() -> f32 {
    SK_FILTER_DEFAULT_OPEN_S
}

fn sk_filter_default_close() -> f32 {
    SK_FILTER_DEFAULT_CLOSE_S
}

/// The SK mask's smoothing width to start with, and the most the menu offers.
pub const SK_FILTER_DEFAULT_WIDTH: u8 = 3;
pub const SK_FILTER_MAX_WIDTH: u8 = 16;

fn sk_filter_default_width() -> u8 {
    SK_FILTER_DEFAULT_WIDTH
}

impl RxState {
    pub fn with_mode(mode: Mode) -> Self {
        let (filter_lo, filter_hi) = mode.default_filter();
        RxState {
            mode,
            filter_lo,
            filter_hi,
            agc: AgcMode::Med,
            agc_max_gain_db: 90.0,
            manual_gain_db: 20.0,
            volume: 0.5,
            muted: false,
            squelch_db: SQUELCH_OPEN_DB,
            noise_reduction: NrLevel::Off,
            auto_notch: false,
            wfm_stereo: true,
            tone_sql: None,
            binaural: false,
            hum_filter: false,
            sk_filter: false,
            sk_filter_tau_s: SK_FILTER_DEFAULT_TAU_S,
            sk_filter_open_s: SK_FILTER_DEFAULT_OPEN_S,
            sk_filter_close_s: SK_FILTER_DEFAULT_CLOSE_S,
            sk_filter_width: SK_FILTER_DEFAULT_WIDTH,
            sk_filter_after_nr: SK_FILTER_DEFAULT_AFTER_NR,
            sk_filter_boost_db: SK_FILTER_DEFAULT_BOOST_DB,
            fm_decrackle: true,
            fm_deemph: true,
            fm_decrackle_dip: FM_DECRACKLE_DEFAULT_DIP,
            sam_sideband: SamSideband::Mrc,
            sam_mrc_tau_s: SAM_MRC_DEFAULT_TAU_S,
            sam_mem_boost: SAM_MEM_DEFAULT_BOOST,
            cw_peak: CwPeak::default(),
        }
    }
}

/// Transmit-side settings and status.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct TxState {
    /// PTT commanded by sdroxide, distinct from the radio's own PTT.
    pub ptt: bool,
    pub tune: bool,
    /// 0.0..=1.0 fraction of maximum drive.
    pub drive: f32,
    /// Drive used while `tune` is active.
    pub tune_drive: f32,
    /// 0.0..=1.0
    pub mic_gain: f32,
    /// The microphone processing chain — gate, EQ, de-esser, compressor,
    /// limiter (voice modes only). See [`crate::TxVoiceState`].
    pub voice: crate::TxVoiceState,
    /// The TX Audio window's test phrase: what it is doing, and how long the
    /// stored phrase is in seconds (`0.0` when there is none).
    pub voice_test: crate::TxVoiceTest,
    pub voice_test_len_s: f32,
    /// Whether the SWR guard is armed, and the ratio it trips at.
    ///
    /// Carried in the broadcast state rather than read from `config.toml` by
    /// each client, because the guard is a property of the RADIO's antenna
    /// system and the config file of a remote client is on the wrong machine
    /// entirely — the same reasoning that keeps the IARU region here.
    ///
    /// ⚠️ `TxState` derives `Default`, so `swr_limit` is `0.0` until the engine
    /// has spoken. The engine sets both at construction and clamps anything it
    /// is sent to a sane range, so a client that edits the field before the
    /// first state arrives cannot arm a zero threshold.
    pub swr_guard: bool,
    pub swr_limit: f32,
    /// Set when the SWR guard has tripped, holding the SWR that tripped it.
    /// While it is `Some`, transmit is refused until the operator acknowledges
    /// it with [`Command::ClearSwrTrip`].
    ///
    /// It lives in the shared state rather than being inferred from the notice
    /// text so that every client, native and remote, can offer the
    /// acknowledgement and can grey out transmit for the right reason. Matching
    /// on a human-readable string would break the moment the wording changed.
    pub swr_tripped: Option<f32>,
    /// Controlled-envelope SSB: how hard the voice is driven into the envelope
    /// processor, in decibels. Zero is off, and off is the default.
    ///
    /// One number rather than a switch and a level, because that is the control
    /// it is: the processor with nothing driven into it cannot do anything, so
    /// "how much" already answers "whether". Voice single sideband only — the
    /// engine applies it to USB and LSB and to nothing else, since every
    /// digital mode carries its information in the envelope this would be
    /// flattening (issue #283).
    ///
    /// Clamped by the engine to `0..=`[`crate::CESSB_MAX_DB`], so a client that
    /// sends a wild figure gets a sane one back.
    #[serde(default)]
    pub cessb_db: f32,
    /// TUNE sends the classic two-tone test signal — 700 Hz and 1900 Hz of
    /// equal amplitude in the sideband the dial is on — instead of a steady
    /// carrier (issue #525).
    ///
    /// The signal amplifier linearity is judged with: its envelope swings from
    /// zero to full every beat, so every point on the amplifier's curve is
    /// visited, and the intermodulation products land at known spacings either
    /// side. It is also what PureSignal needs to learn from — a steady carrier
    /// has one amplitude and so teaches it one point. Keyed and levelled
    /// exactly as TUNE is; this only chooses the waveform.
    #[serde(default)]
    pub two_tone: bool,
    /// Observed local radio PTT; status only, never a request to key.
    #[serde(default)]
    pub external_ptt: bool,
}

impl TxState {
    /// PTT indication, regardless of who owns the transmission.
    pub fn ptt_on(&self) -> bool {
        self.ptt || self.external_ptt
    }
}

/// The most controlled-envelope compression the control offers, in decibels.
///
/// Beyond this the clipper is doing more than controlling an envelope: speech
/// driven fifteen decibels into a limiter sounds like speech driven fifteen
/// decibels into a limiter, whatever is done about its bandwidth afterwards.
///
/// Here rather than in the DSP crate so there is one number: the engine clamps
/// to it, the settings slider offers exactly this range, and the processor
/// itself clamps to it again — none of the three can come to disagree.
pub const CESSB_MAX_DB: f32 = 12.0;

/// The range a configured SWR limit is clamped to, wherever it arrives from.
///
/// Below about 1.1:1 no real antenna ever sits, so a lower figure would refuse
/// every transmission and look like a broken radio. Above 10:1 is off the top of
/// the scale the rigs actually report — the Icom SWR curve saturates exactly
/// there — so a higher one could never trip at all.
///
/// Shared rather than restated by each side: the engine clamps to it, and the
/// settings widget offers exactly this range so it can never show a figure that
/// comes back changed.
pub const SWR_LIMIT_MIN: f32 = 1.1;
pub const SWR_LIMIT_MAX: f32 = 10.0;

/// How much [`swr_tune_limit`] raises the trip limit during a tune.
pub const SWR_TUNE_LIMIT_SCALE: f32 = 2.0;

/// The SWR limit in force during a TUNE, given the operator's on-air figure.
///
/// A tune is the deliberate act of transmitting into a load that is known to be
/// mismatched — an external ATU has nothing to work on until the rig keys into
/// the very mismatch the ATU exists to remove — so it is held to a looser limit
/// than an over, and to a much longer grace period (the engine's
/// `SWR_TUNE_SETTLE_SAMPLES`). A dead feeder still reads at the top of the scale
/// and is still caught.
///
/// Derived rather than configured, so there is one number to set; it lives here
/// rather than in the engine because the settings panel shows the operator what
/// it works out to, and two copies of this formula would drift.
pub fn swr_tune_limit(limit: f32) -> f32 {
    (limit * SWR_TUNE_LIMIT_SCALE).min(SWR_LIMIT_MAX)
}

/// Decimation off — the receiver runs at the device's own rate.
fn no_decimation() -> u32 {
    1
}

/// The narrowest span decimation may leave.
///
/// The receiver's DDC takes the span down to a ~48 kHz channel, so this is the
/// point where there is exactly one channel left in it and nothing to tune
/// across. It is also about where a decimated waterfall stops being a band
/// display and becomes a single-signal one.
pub const MIN_DECIMATED_RATE_HZ: f64 = 48_000.0;

/// The deepest decimation offered, whatever the device rate. Past this the
/// operator is asking for a spectrum display of one signal, which is what the
/// digital modes' channel waterfall already is.
pub const MAX_DECIMATION: u32 = 64;

/// The deepest decimation a device streaming `device_rate_hz` can carry without
/// falling through [`MIN_DECIMATED_RATE_HZ`]. `1` means this device has no
/// bandwidth to spare and the control has nothing to offer.
///
/// Both the engine and the RX box work from this, so a rate the operator cannot
/// reach through the UI is also one a remote client cannot ask the engine for.
pub fn max_decimation(device_rate_hz: f64) -> u32 {
    let mut factor = 1;
    while factor < MAX_DECIMATION && device_rate_hz / (factor * 2) as f64 >= MIN_DECIMATED_RATE_HZ {
        factor *= 2;
    }
    factor
}

/// How much wider than the viewport the panadapter's zoom lane runs, so the
/// decimator's transition band stays off the edge of the display.
///
/// Here rather than in the engine because the client has to work out the same
/// answer: see [`panadapter_fft_ceiling`].
pub const ZOOM_LANE_MARGIN: f64 = 1.4;

/// The power-of-two decimation a panadapter zoom lane would run at to cover a
/// `view_span_hz` window out of a `full_span_hz` stream, or `1` when the window
/// is too wide for a lane to be any narrower than the stream itself.
pub fn zoom_lane_decimation(full_span_hz: f64, view_span_hz: f64) -> u32 {
    if !(full_span_hz.is_finite() && view_span_hz.is_finite())
        || full_span_hz <= 0.0
        || view_span_hz <= 0.0
    {
        return 1;
    }
    let want = view_span_hz * ZOOM_LANE_MARGIN;
    let mut decim = 1u32;
    while decim < 1 << 14 && full_span_hz / f64::from(decim * 2) >= want {
        decim *= 2;
    }
    decim
}

/// The largest device-wide FFT worth asking for while looking at a
/// `view_span_hz` window of a `full_span_hz` stream on a `display_bins`-wide
/// panadapter — or `None` where there is no zoom lane to defer to and the
/// device-wide analyser is the only thing that can resolve the window.
///
/// Zooming used to be answered by making the device-wide FFT bigger, and that
/// is a transform over *everything the front end streams*: on a 2 Msps HackRF,
/// going from 4096 points to 32768 costs about two thirds of the whole receive
/// path's throughput, which on a small machine is a receiver that starts
/// dropping samples the moment somebody zooms in (issue #195).
///
/// Since the zoom lane exists there is a much cheaper answer: the window mixed
/// down and decimated to its own width, and analysed there. The engine builds
/// one exactly while the device-wide analyser has fewer than one bin per column
/// inside the window — so growing that analyser past this ceiling does not
/// merely cost more, it *switches the cheap lane off* and pays several times
/// over for a picture the lane had already drawn.
pub fn panadapter_fft_ceiling(
    full_span_hz: f64,
    view_span_hz: f64,
    display_bins: u32,
) -> Option<u32> {
    if zoom_lane_decimation(full_span_hz, view_span_hz) < 2 || display_bins == 0 {
        return None;
    }
    // The engine's own test, rearranged: a lane is wanted while
    // `fft * view / full < display_bins`.
    let limit = f64::from(display_bins) * full_span_hz / view_span_hz;
    if !limit.is_finite() || limit < 2.0 {
        return None;
    }
    // The largest power of two strictly under it.
    let mut fft = 1u32;
    while f64::from(fft * 2) < limit && fft < 1 << 20 {
        fft *= 2;
    }
    Some(fft)
}

/// Complete radio state snapshot. Kept small (~300 bytes serialized) so full
/// snapshots — never deltas — travel on every change, latest-wins.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RadioState {
    pub vfo_a_hz: f64,
    pub vfo_b_hz: f64,
    pub active_vfo: Vfo,
    pub split: bool,

    /// SDR hardware center frequency.
    pub center_hz: f64,
    /// The rate the receiver chain actually runs at: the device's own sample
    /// rate divided by [`Self::decimation`]. This — not the hardware figure —
    /// is what the span on screen, the DDCs and everything else derived from
    /// "how much bandwidth is there" are built from.
    pub sample_rate: f64,
    /// How far the raw IQ is decimated before anything downstream sees it, as
    /// a power of two. 1 is off, which is what a device streaming a rate the
    /// operator wants to see all of runs at.
    ///
    /// Defaulted for peers that predate it, which is also what a device with no
    /// IQ to decimate (a CAT rig on a sound card) always reports.
    #[serde(default = "no_decimation")]
    pub decimation: u32,

    /// Indexed by [`RxId::index`]: main, sub.
    pub rx: [RxState; 2],
    pub sub_rx_enabled: bool,
    /// Where the sub receiver listens. Independent of A/B: the sub is a second
    /// receiver, not a second view of a VFO, so swapping VFOs or retuning the
    /// dial leaves it where the operator parked it — including across switching
    /// the sub off and back on.
    ///
    /// Zero means "never placed". The engine parks it on the inactive VFO then,
    /// and again whenever a band change moves the hardware out from under it:
    /// the sub is a DDC on the same IQ as the main receiver, so a frequency
    /// outside the device passband is one it cannot hear.
    #[serde(default)]
    pub sub_rx_hz: f64,

    pub rit: OffsetState,
    pub xit: OffsetState,

    /// Working a repeater: the transmit shift, the sub-audible tone that goes
    /// out under the voice, and the 1750 Hz burst. Off in every field by
    /// default, so a station that never touches it transmits exactly where it
    /// listens with nothing under the voice.
    #[serde(default)]
    pub repeater: crate::RepeaterState,

    pub tx: TxState,
    pub band: Band,
    /// What the scanner is doing. The settings behind it travel separately —
    /// see [`crate::ScannerConfig`] — because this struct is sent whole on
    /// every change and a skip list does not belong in that.
    pub scan: crate::ScanState,
    /// Impulse noise blanker on the raw IQ stream.
    pub noise_blanker: bool,
    /// Which wideband skimmers (CW / PSK / RTTY) run, and the squelch each
    /// applies to its spots.
    pub skimmer: crate::SkimmerSettings,
    /// Which ISM-band device decoders run, and how hard they squelch.
    pub ism: crate::IsmSettings,

    /// SoapySDR RX gain elements: (name, dB).
    pub gains: Vec<(String, f64)>,
    /// SoapySDR TX gain elements: (name, dB). Default all-minimum (safety).
    pub tx_gains: Vec<(String, f64)>,
    pub antenna_rx: String,
    pub antenna_tx: String,

    /// Whether the receiver audio is being recorded to an MP3 file.
    #[serde(default)]
    pub recording: bool,
    /// Filename of the active recording (basename only), for display. `None`
    /// when not recording.
    #[serde(default)]
    pub recording_file: Option<String>,
    /// Mix both sides down to a single channel instead of RX left / TX right —
    /// for RX-only listening, or anyone who doesn't want split-ear audio.
    /// Takes effect on the next `SetRecording(true)`, not on an already-running
    /// recording.
    #[serde(default)]
    pub recording_mono: bool,
    /// Whether the raw I/Q capture is running — see
    /// [`crate::Command::SetIqRecording`]. Separate from
    /// [`Self::recording`]: the two record different things and either may run
    /// without the other.
    pub iq_recording: bool,
    /// Filename of the active I/Q capture (basename only), for display, and the
    /// megabytes written so far. `None` when nothing is being captured.
    pub iq_recording_file: Option<String>,
    pub iq_recording_mb: u32,
    /// The engine will key outside the amateur bands.
    ///
    /// Set by the `--oob-tx` command-line flag, never by anything in the UI:
    /// it is a deliberate act at launch, not a setting to be toggled by
    /// accident. Published here rather than kept in the binary so a *remote*
    /// client is warned too — the operator sitting at the UI is the one whose
    /// licence is on the line, and they may not be the one who started the
    /// engine.
    #[serde(default)]
    pub oob_tx: bool,
    /// The *radio's own* squelch threshold, as a `0..1` fraction of its scale —
    /// `0` open, `1` closed, the way the knob on the front panel reads.
    ///
    /// Kept apart from [`RxState::squelch_db`], which is sdroxide's own gate on
    /// a passband it demodulated itself. This one is a setting in the rig, and
    /// on a transceiver that hands us audio it has already gated it is the only
    /// squelch there is: the software one can close further on what got
    /// through, never open what was shut out (issue #192). Which of the two the
    /// operator is given is [`crate::DeviceCaps::commands_squelch`]'s answer.
    ///
    /// *Adopted* from the radio when the control link opens, so this starts
    /// where the operator left the rig rather than imposing a remembered level
    /// on it. Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub rig_squelch: f32,
    /// How the ADS-B decoder behaves, and whether it can run at all.
    ///
    /// Here rather than only in `adsb.json` for the reason every other
    /// decoder's settings are: a remote client edits it, and the engine's reply
    /// is this field coming back changed. It is also where the engine says no —
    /// a front end that hands over demodulated audio cannot feed a 2 Msps
    /// demodulator, and [`crate::AdsbSettings::OFF`] arriving back is how the
    /// panel learns that. Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub adsb: crate::AdsbSettings,
    /// The QO-100 beacon decoder: whether it runs, and how wide a search it
    /// makes around [`crate::QO100_BEACON_HZ`]. Live status (lock, offset,
    /// decoded text) is [`crate::Qo100Status`], sent separately like
    /// [`crate::IsmStatus`] — this struct is settings, sent whole on every
    /// change like [`Self::ism`].
    #[serde(default)]
    pub qo100: crate::Qo100Settings,
    /// How the VDL Mode 2 decoder behaves, and whether it can run at all.
    ///
    /// Here rather than only in `vdl2.json` for the reason [`Self::adsb`] is:
    /// a remote client edits it, and the engine's reply is this field coming
    /// back changed. It is also where the engine says no — a front end handing
    /// over demodulated audio cannot feed a D8PSK demodulator, and
    /// [`crate::Vdl2Settings::OFF`] arriving back is how the panel learns that.
    /// Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub vdl2: crate::Vdl2Settings,
    /// How the AIS decoder behaves, and whether it can run at all.
    ///
    /// Here rather than only in `ais.json` for the reason [`Self::adsb`] is: a
    /// remote client edits it, and the engine's reply is this field coming back
    /// changed. It is also where the engine says no — a front end handing over
    /// demodulated audio cannot feed a GMSK demodulator, and
    /// [`crate::AisSettings::OFF`] arriving back is how the panel learns that.
    /// Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub ais: crate::AisSettings,
    /// Whether the radio's separate receiving antenna is switched into the
    /// receive path.
    ///
    /// Meaningful only where [`crate::DeviceCaps::has_rx_antenna`]. Adopted
    /// from the radio and re-read whenever the radio may have moved it — it
    /// recalls the setting per band on its own — rather than asserted: writing
    /// a receive-only input nobody asked about takes an aerial out of use with
    /// nothing on screen to say so. Appended last: postcard numbers fields by
    /// position.
    #[serde(default)]
    pub rx_antenna: bool,
    /// Why HD Radio cannot be decoded at this station, or `None` when it can.
    ///
    /// The decoder is `libnrsc5`, loaded at run time from the machine the
    /// engine runs on rather than built in (issue #488), so whether the mode
    /// works is that machine's answer — which is why it travels here, for a
    /// remote client to grey the mode out and say why, rather than being
    /// worked out wherever the UI happens to be. The sentence is written to be
    /// shown as it is. Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub hd_radio_unavailable: Option<String>,
    /// The HFDL ground-network decoder: whether it runs, and which channel it
    /// listens on. Live status (level, decode log) is [`crate::HfdlStatus`],
    /// sent separately like [`crate::Qo100Status`] — this field is settings,
    /// sent whole on every change like [`Self::qo100`]. Appended last:
    /// postcard numbers fields by position.
    #[serde(default)]
    pub hfdl: crate::HfdlSettings,
    /// What the radio's built-in antenna tuner is doing.
    ///
    /// Meaningful only where [`crate::DeviceCaps::has_atu`]. Only ever read
    /// from the radio: the tuner decides for itself when a tune has finished
    /// and whether it worked, and sdroxide's part is the button that starts
    /// one. Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub atu: AtuState,
    /// A recording being played back into the decoders, and where it is — or
    /// `None` when the radio is live. Here rather than in an event of its own
    /// because it changes what every other field means: while it is `Some`,
    /// the dial is the one the recording was made on and nothing is being
    /// received. Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub playback: Option<crate::PlaybackStatus>,
    /// The weather-satellite (NOAA APT / Meteor LRPT) decoder: whether it runs,
    /// which signal and which channel. The picture is [`crate::WxsatStatus`],
    /// sent separately. Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub wxsat: crate::WxsatSettings,
    /// The radiosonde decoder: whether it runs, which channel it listens on,
    /// and whether it scans the window instead. Live status (level, sondes
    /// heard) is [`crate::SondeStatus`], sent separately. Appended last:
    /// postcard numbers fields by position.
    #[serde(default)]
    pub sonde: crate::SondeSettings,
    /// Where decoded HFDL is fed besides the panel (Airframes, …). Kept in
    /// `hfdl_outputs.json`. Appended last: postcard numbers fields by position.
    #[serde(default)]
    pub hfdl_outputs: crate::HfdlOutputs,
    /// Whether the radio's onboard power amplifier is on, for the band the dial
    /// is on — remembered per band. `None` on a radio with no such switch (only
    /// the Hermes-Lite 2 has one). Appended last: postcard numbers fields by
    /// position.
    #[serde(default)]
    pub pa_enable: Option<bool>,
}

/// Where a radio's built-in antenna tuner stands, as the radio reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AtuStatus {
    /// Nothing has been tried since the radio started, or it is not saying.
    #[default]
    Idle,
    /// A tune is running: the radio is transmitting a carrier into the tuner.
    Tuning,
    /// The last tune found a match, and that network is in circuit.
    Tuned,
    /// The tuner is out of circuit — on request, or because it was never
    /// asked to tune on this band.
    Bypass,
    /// The last tune found no match.
    Failed,
    /// The last tuner operation was cut short before it finished.
    Aborted,
}

/// A radio's built-in antenna tuner: what it is doing, and whether it is in
/// circuit at all. See [`RadioState::atu`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AtuState {
    pub status: AtuStatus,
    /// Whether the tuner is in the transmit path. Off is a bypass.
    pub enabled: bool,
    /// Whether the radio recalled a stored match for this frequency rather
    /// than tuning for it — the tuner's memories, kept and applied by the
    /// radio itself.
    pub using_memory: bool,
    /// Whether this tuner exposes the HPSDR Pico Reg7 diagnostic register.
    /// Other tuner backends leave this false.
    #[serde(default)]
    pub reg7_supported: bool,
    /// Raw Reg7 byte from the HPSDR Pico tuner, retained for diagnostics.
    #[serde(default)]
    pub reg7_status: Option<u8>,
    /// Whether the last Reg7 byte is within the source's freshness window.
    /// The byte itself is retained when stale so the last diagnostic remains
    /// visible without presenting it as current.
    #[serde(default)]
    pub reg7_fresh: bool,
    /// Host-side failure to deliver the command, distinct from a Pico Reg7 fault.
    #[serde(default)]
    pub command_error: Option<AtuCommandError>,
}

/// A failure reported by the host command-delivery path, not by the tuner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AtuCommandError {
    /// The command was rejected before the I2C write was queued.
    Rejected,
    /// The I2C write failed or was not acknowledged.
    DeliveryFailed,
}

impl Default for RadioState {
    fn default() -> Self {
        let (freq, mode) = Band::M20.default_entry();
        RadioState {
            vfo_a_hz: freq,
            vfo_b_hz: freq,
            active_vfo: Vfo::A,
            split: false,
            center_hz: freq,
            sample_rate: 1_536_000.0,
            decimation: no_decimation(),
            rx: [RxState::with_mode(mode), RxState::with_mode(mode)],
            sub_rx_enabled: false,
            sub_rx_hz: 0.0, // never placed; the engine parks it on first use
            rit: OffsetState::default(),
            xit: OffsetState::default(),
            repeater: crate::RepeaterState::default(),
            // Low drive defaults: digital amplitude stays far from full
            // scale until the operator raises it deliberately.
            tx: TxState { drive: 0.1, tune_drive: 0.05, mic_gain: 0.5, ..TxState::default() },
            band: Band::M20,
            scan: crate::ScanState::default(),
            noise_blanker: false,
            skimmer: crate::SkimmerSettings::default(),
            ism: crate::IsmSettings::default(),
            adsb: crate::AdsbSettings::default(),
            gains: Vec::new(),
            tx_gains: Vec::new(),
            antenna_rx: String::new(),
            antenna_tx: String::new(),
            recording: false,
            recording_file: None,
            recording_mono: false,
            iq_recording: false,
            iq_recording_file: None,
            iq_recording_mb: 0,
            oob_tx: false,
            // Open, until the radio says otherwise: the level is adopted from
            // the rig, and until one has answered there is nothing to claim.
            rig_squelch: 0.0,
            qo100: crate::Qo100Settings::default(),
            vdl2: crate::Vdl2Settings::default(),
            ais: crate::AisSettings::default(),
            rx_antenna: false,
            // Available until the engine says otherwise: it is the one that
            // knows, and it says so in the first state it sends.
            hd_radio_unavailable: None,
            hfdl: crate::HfdlSettings::default(),
            atu: AtuState::default(),
            playback: None,
            wxsat: crate::WxsatSettings::default(),
            sonde: crate::SondeSettings::default(),
            hfdl_outputs: crate::HfdlOutputs::default(),
            pa_enable: None,
        }
    }
}

impl RadioState {
    /// Why `mode` cannot be used at this station, or `None` when it can — the
    /// sentence a greyed-out mode shows. Only HD Radio can be missing today:
    /// see [`Self::hd_radio_unavailable`].
    pub fn mode_unavailable(&self, mode: Mode) -> Option<&str> {
        match mode {
            Mode::HdRadio => self.hd_radio_unavailable.as_deref(),
            _ => None,
        }
    }

    /// Frequency of the currently active VFO.
    pub fn active_freq_hz(&self) -> f64 {
        match self.active_vfo {
            Vfo::A => self.vfo_a_hz,
            Vfo::B => self.vfo_b_hz,
        }
    }

    /// Receive frequency including RIT.
    pub fn rx_freq_hz(&self) -> f64 {
        self.active_freq_hz() + self.rit.effective_hz()
    }

    /// Transmit frequency including the repeater shift, XIT and split.
    pub fn tx_freq_hz(&self) -> f64 {
        let base = if self.split {
            match self.active_vfo {
                Vfo::A => self.vfo_b_hz,
                Vfo::B => self.vfo_a_hz,
            }
        } else {
            self.active_freq_hz()
        };
        // The repeater shift rides on top of split rather than instead of it:
        // both are "transmit somewhere other than the dial", they are set from
        // different places for different reasons, and a radio that silently
        // dropped one of them would transmit where neither control says.
        base + self.repeater.shift_hz() + self.xit.effective_hz()
    }
}

#[cfg(test)]
mod zoom_lane_tests {
    use super::{panadapter_fft_ceiling, zoom_lane_decimation};

    /// The ladder the engine's zoom lane walks: the narrowest output that still
    /// spans the window with room for the decimator's skirt.
    #[test]
    fn the_ladder_keeps_the_decimators_skirt_off_the_display() {
        // A window a shade under half the stream: halving it once would leave
        // the skirt inside the picture, so there is no lane to build.
        assert_eq!(zoom_lane_decimation(2_000_000.0, 800_000.0), 1);
        // A quarter of the stream: one step down still covers it with margin.
        assert_eq!(zoom_lane_decimation(2_000_000.0, 500_000.0), 2);
        assert_eq!(zoom_lane_decimation(2_000_000.0, 250_000.0), 4);
        assert_eq!(zoom_lane_decimation(2_000_000.0, 31_250.0), 32);
        // Nonsense in, no lane out.
        assert_eq!(zoom_lane_decimation(0.0, 1.0), 1);
        assert_eq!(zoom_lane_decimation(f64::NAN, 1.0), 1);
    }

    /// The ceiling a client must not ask past, and the reason it exists: the
    /// engine builds its zoom lane exactly while the device-wide analyser has
    /// fewer than one bin per column inside the window.
    #[test]
    fn the_ceiling_is_the_largest_fft_that_still_leaves_the_lane_in_charge() {
        // 2 Msps, a 500 kHz window on a 2048-column panadapter: the analyser
        // has one bin per column at 8192 points, so 4096 is the most that still
        // leaves the lane to draw it.
        assert_eq!(panadapter_fft_ceiling(2_000_000.0, 500_000.0, 2048), Some(4096));
        // Deeper in, the ceiling rises with the zoom — the analyser needs more
        // points to reach the same one-bin-per-column there.
        assert_eq!(panadapter_fft_ceiling(2_000_000.0, 62_500.0, 2048), Some(32_768));
        // A window too wide for a lane has no ceiling: the device-wide analyser
        // is the only thing that can resolve it, so let the client have it.
        assert_eq!(panadapter_fft_ceiling(2_000_000.0, 800_000.0, 2048), None);
        assert_eq!(panadapter_fft_ceiling(2_000_000.0, 500_000.0, 0), None);
    }
}

#[cfg(test)]
mod sk_filter_tests {
    use super::{Mode, RxState};

    /// The SK filter runs behind the NR engine to start with — for a fresh
    /// receiver and for one stored before the switch existed, so an upgraded
    /// station starts where the four presets were tuned.
    #[test]
    fn the_sk_filter_runs_after_nr_to_start_with() {
        let fresh = RxState::with_mode(Mode::Usb);
        assert!(fresh.sk_filter_after_nr);
        let mut stored = serde_json::to_value(fresh).unwrap();
        stored.as_object_mut().unwrap().remove("sk_filter_after_nr");
        let read: RxState = serde_json::from_value(stored).unwrap();
        assert!(read.sk_filter_after_nr, "a stored state without the field");
    }

    /// The SK boost starts at the recipe's +6 dB, for a fresh receiver and
    /// for one stored before the boost existed.
    #[test]
    fn the_sk_boost_starts_at_the_recipe() {
        let fresh = RxState::with_mode(Mode::Usb);
        assert_eq!(fresh.sk_filter_boost_db, 6.0);
        let mut stored = serde_json::to_value(fresh).unwrap();
        stored.as_object_mut().unwrap().remove("sk_filter_boost_db");
        let read: RxState = serde_json::from_value(stored).unwrap();
        assert_eq!(read.sk_filter_boost_db, 6.0, "a stored state without the field");
    }
}
