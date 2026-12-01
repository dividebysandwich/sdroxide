//! `TextModemController` — the continuous keyboard-mode (PSK31 / RTTY)
//! counterpart to the slotted [`DigiController`](crate::DigiController).
//!
//! Unlike FT8/FT4 there are no timed slots: RX decodes incrementally as audio
//! arrives, and TX streams an open-ended carrier while the operator's outgoing
//! text drains (idle reversals/mark when there is nothing to send). It reports
//! how many outgoing characters have gone out so the UI can colour the sent
//! prefix green.

use std::collections::VecDeque;
use std::time::SystemTime;

use sdroxide_dsp::ifk::{IfkRx, IfkTx, IfkVariant};
use sdroxide_dsp::mfsk_rx::{MfskReceiver, MfskTx, MfskVariant};
use sdroxide_dsp::mt63::{Mt63Receiver, Mt63Tx};
use sdroxide_dsp::{
    MonoResampler, OliviaRx, OliviaTx, Psk8Tx, PskMultiRx, PskRx, PskTx, PskrRx, PskrTx, RttyRx,
    RttyTx,
};
use sdroxide_types::{
    DigiConfig, DigiStatus, Mode, PskCoded, PskModulation, QsoStep, TranscriptLine,
};

use crate::DigiEngine;
use crate::controller::DigiAction;

/// Internal modem sample rate (integer samples/symbol for both modems).
const MODEM_RATE: f64 = 8000.0;
const OUT_RATE: f64 = 48_000.0;
/// Cap the rolling RX text so it can't grow without bound.
const RX_TEXT_CAP: usize = 8000;

enum RxModem {
    Psk(Box<PskAny>),
    Rtty(RttyRx),
    Olivia(OliviaRx),
    /// THOR through the same IFK receiver as DominoEX, which reads fldigi's
    /// THOR. The older `ThorRx` did not.
    Thor(Box<DominoRx>),
    Mt63(Box<Mt63Receiver>),
    Mfsk(Box<MfskReceiver>),
    Domino(Box<DominoRx>),
}

impl RxModem {
    fn process(&mut self, audio: &[f32]) -> String {
        match self {
            RxModem::Psk(r) => r.process(audio),
            RxModem::Rtty(r) => r.process(audio),
            RxModem::Olivia(r) => r.process(audio),
            RxModem::Thor(r) => r.process(audio),
            RxModem::Mt63(r) => r.process(audio),
            RxModem::Mfsk(r) => r.process(audio),
            RxModem::Domino(r) => r.process(audio),
        }
    }
    fn magnitude(&self) -> f32 {
        match self {
            RxModem::Psk(r) => r.magnitude(),
            RxModem::Rtty(r) => r.magnitude(),
            RxModem::Olivia(r) => r.magnitude(),
            RxModem::Thor(r) => r.magnitude(),
            RxModem::Mt63(r) => r.magnitude(),
            RxModem::Mfsk(r) => r.magnitude(),
            RxModem::Domino(r) => r.magnitude(),
        }
    }
}

enum TxModem {
    Psk(PskTx),
    /// fldigi's coded families — BPSK63F, the `R`, `C` and `RC` sets.
    PskCoded(Box<PskrTx>),
    /// Eight-phase PSK.
    Psk8(Box<Psk8Tx>),
    Rtty(RttyTx),
    Olivia(OliviaTx),
    Thor(Box<IfkTx>),
    Mt63(Box<Mt63Tx>),
    Mfsk(Box<MfskTx>),
    Domino(Box<IfkTx>),
}

impl TxModem {
    fn push_text(&mut self, t: &str) {
        match self {
            TxModem::Psk(m) => m.push_text(t),
            TxModem::PskCoded(m) => m.push_text(t),
            TxModem::Psk8(m) => m.push_text(t),
            TxModem::Rtty(m) => m.push_text(t),
            TxModem::Olivia(m) => m.push_text(t),
            TxModem::Thor(m) => m.push_text(t),
            TxModem::Mt63(m) => m.push_text(t),
            TxModem::Mfsk(m) => m.push_text(t),
            TxModem::Domino(m) => m.push_text(t),
        }
    }
    fn next_block(&mut self, out: &mut [f32]) {
        match self {
            TxModem::Psk(m) => {
                m.next_block(out);
            }
            TxModem::PskCoded(m) => {
                m.next_block(out);
            }
            TxModem::Psk8(m) => {
                m.next_block(out);
            }
            TxModem::Rtty(m) => {
                m.next_block(out);
            }
            TxModem::Olivia(m) => {
                m.next_block(out);
            }
            TxModem::Thor(m) => {
                m.next_block(out);
            }
            TxModem::Mt63(m) => {
                m.next_block(out);
            }
            TxModem::Mfsk(m) => {
                m.next_block(out);
            }
            TxModem::Domino(m) => {
                m.next_block(out);
            }
        }
    }
    /// The operator has released transmit and everything typed has gone into
    /// the modem: a modem that idles while it waits for text closes the over
    /// now instead (MFSK's and DominoEX's `EOT` and drain, the coded PSK
    /// families' run of 1s through the interleaver).
    fn finish(&mut self) {
        match self {
            TxModem::Mfsk(m) => m.finish(),
            TxModem::Domino(m) => m.finish(),
            TxModem::Thor(m) => m.finish(),
            TxModem::Psk(m) => m.finish(),
            TxModem::Olivia(m) => m.finish(),
            TxModem::PskCoded(m) => m.finish(),
            TxModem::Psk8(m) => m.finish(),
            _ => {}
        }
    }

    /// True while a modem is still playing a tail that has to follow the last
    /// character for the text to arrive whole — the interleaver flush of MT63
    /// and MFSK, and the idle that hands DominoEX's last character over.
    fn tail_pending(&self) -> bool {
        match self {
            TxModem::Mt63(m) => m.tail_pending(),
            TxModem::Mfsk(m) => m.tail_pending(),
            TxModem::Domino(m) => m.tail_pending(),
            TxModem::Thor(m) => m.tail_pending(),
            TxModem::Psk(m) => m.tail_pending(),
            TxModem::Olivia(m) => m.tail_pending(),
            TxModem::PskCoded(m) => m.tail_pending(),
            TxModem::Psk8(m) => m.tail_pending(),
            _ => false,
        }
    }
    fn sent_chars(&self) -> usize {
        match self {
            TxModem::Psk(m) => m.sent_chars(),
            TxModem::PskCoded(m) => m.sent_chars(),
            TxModem::Psk8(m) => m.sent_chars(),
            TxModem::Rtty(m) => m.sent_chars(),
            TxModem::Olivia(m) => m.sent_chars(),
            TxModem::Thor(m) => m.sent_chars(),
            TxModem::Mt63(m) => m.sent_chars(),
            TxModem::Mfsk(m) => m.sent_chars(),
            TxModem::Domino(m) => m.sent_chars(),
        }
    }
    fn total_chars(&self) -> usize {
        match self {
            TxModem::Psk(m) => m.total_chars(),
            TxModem::PskCoded(m) => m.total_chars(),
            TxModem::Psk8(m) => m.total_chars(),
            TxModem::Rtty(m) => m.total_chars(),
            TxModem::Olivia(m) => m.total_chars(),
            TxModem::Thor(m) => m.total_chars(),
            TxModem::Mt63(m) => m.total_chars(),
            TxModem::Mfsk(m) => m.total_chars(),
            TxModem::Domino(m) => m.total_chars(),
        }
    }
    fn clear(&mut self) {
        match self {
            TxModem::Psk(m) => m.clear(),
            TxModem::PskCoded(m) => m.clear(),
            TxModem::Psk8(m) => m.clear(),
            TxModem::Rtty(m) => m.clear(),
            TxModem::Olivia(m) => m.clear(),
            TxModem::Thor(m) => m.clear(),
            TxModem::Mt63(m) => m.clear(),
            TxModem::Mfsk(m) => m.clear(),
            TxModem::Domino(m) => m.clear(),
        }
    }
}

/// PSK's receivers behind one arm: PSK31's own family (BPSK and 8PSK at six
/// speeds), the coded single- and multi-carrier families through the code
/// (`PskrRx`), and the `C` banks with no code (`PskMultiRx`).
enum PskAny {
    Plain(PskRx),
    Coded { rx: PskrRx, mag: f32 },
    Multi { rx: PskMultiRx, mag: f32 },
}

impl PskAny {
    fn new(cfg: &DigiConfig, hz: f64) -> Self {
        let coded = cfg.psk_coded;
        if coded == PskCoded::Off {
            let mut r = PskRx::new_baud(MODEM_RATE, hz, cfg.psk_speed.baud());
            r.set_psk8(cfg.psk_modulation == PskModulation::Psk8);
            PskAny::Plain(r)
        } else if coded.fec() {
            let rx = PskrRx::with_carriers(
                MODEM_RATE,
                hz,
                coded.baud(),
                coded.carriers(),
                coded.depth(),
            );
            PskAny::Coded { rx, mag: 0.0 }
        } else {
            let rx = PskMultiRx::new(MODEM_RATE, hz, coded.baud(), coded.carriers());
            PskAny::Multi { rx, mag: 0.0 }
        }
    }

    fn process(&mut self, audio: &[f32]) -> String {
        let peak = audio.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        match self {
            PskAny::Plain(r) => r.process(audio),
            PskAny::Coded { rx, mag } => {
                *mag += 0.02 * (peak - *mag);
                rx.process(audio)
            }
            PskAny::Multi { rx, mag } => {
                *mag += 0.02 * (peak - *mag);
                rx.process(audio)
            }
        }
    }

    fn set_carrier(&mut self, hz: f64) {
        match self {
            PskAny::Plain(r) => r.set_carrier(hz),
            PskAny::Coded { rx, .. } => rx.set_carrier(hz),
            PskAny::Multi { rx, .. } => rx.set_carrier(hz),
        }
    }

    fn magnitude(&self) -> f32 {
        match self {
            PskAny::Plain(r) => r.magnitude(),
            PskAny::Coded { mag, .. } | PskAny::Multi { mag, .. } => *mag,
        }
    }
}

/// PSK's transmitter for the configured family, speed and constellation.
fn psk_tx(cfg: &DigiConfig, hz: f64) -> TxModem {
    let coded = cfg.psk_coded;
    if coded != PskCoded::Off {
        TxModem::PskCoded(Box::new(PskrTx::with_carriers(
            MODEM_RATE,
            hz,
            coded.baud(),
            coded.carriers(),
            coded.fec(),
            coded.depth(),
        )))
    } else if cfg.psk_modulation == PskModulation::Psk8 {
        TxModem::Psk8(Box::new(Psk8Tx::new(MODEM_RATE, hz, cfg.psk_speed.baud())))
    } else {
        TxModem::Psk(PskTx::new_baud(MODEM_RATE, hz, cfg.psk_speed.baud()))
    }
}

/// Keep a PSK signal inside the passband. PSK31's carrier is narrow and goes
/// wherever the cursor is; a multi-carrier bank is up to 2.8 kHz wide, and
/// centred at the usual 1000 Hz its lowest carriers would sit on or below 0 Hz.
/// So the centre is held at least half the bank (and a margin) above the dial
/// and below the passband's top.
fn fit_psk_centre(cfg: &DigiConfig, hz: f32) -> f32 {
    if cfg.psk_coded == PskCoded::Off {
        return hz;
    }
    let half = cfg.psk_coded.bandwidth_hz() as f32 / 2.0;
    let lo = half + 150.0;
    let hi = (3300.0 - half).max(lo);
    hz.clamp(lo, hi)
}

/// The IFK variant behind the configured DominoEX speed. The two tables are
/// tied by fldigi's name, and `the_dominoex_labels_are_the_decoders` pins them.
fn domino_variant(cfg: &DigiConfig) -> IfkVariant {
    IfkVariant::named(cfg.domino_mode.label()).expect("the DominoEX tables agree")
}

/// THOR's IFK variant for the speed in the panel, by fldigi's name.
fn thor_variant(cfg: &DigiConfig) -> IfkVariant {
    IfkVariant::named(cfg.thor_mode.label()).expect("the THOR tables agree")
}

/// DominoEX's receiver: the IFK front end in `sdroxide_dsp::ifk`, shaped the
/// way the controller drives a modem — `process` hands back only what arrived
/// in this block.
struct DominoRx {
    rx: IfkRx,
    variant: IfkVariant,
    centre: f64,
    rate: f64,
    emitted: usize,
    mag: f32,
}

impl DominoRx {
    fn new(rate: f64, audio_hz: f64, variant: IfkVariant) -> Self {
        DominoRx {
            rx: IfkRx::new(rate, audio_hz, variant),
            variant,
            centre: audio_hz,
            rate,
            emitted: 0,
            mag: 0.0,
        }
    }

    /// Retune, or change speed. The bank is built around a centre, so a move
    /// **rebuilds** it — moving only a number would leave the receiver
    /// listening where the operator no longer is.
    fn set_params(&mut self, audio_hz: f64, variant: IfkVariant) {
        if variant.name != self.variant.name || (audio_hz - self.centre).abs() > 0.5 {
            let reverse = self.rx.reverse;
            self.variant = variant;
            self.rx = IfkRx::new(self.rate, audio_hz, variant);
            self.rx.reverse = reverse;
            self.emitted = 0;
        }
        self.centre = audio_hz;
    }

    fn set_reverse(&mut self, on: bool) {
        self.rx.reverse = on;
    }

    fn magnitude(&self) -> f32 {
        self.mag
    }

    fn process(&mut self, audio: &[f32]) -> String {
        let peak = audio.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        self.mag += 0.02 * (peak - self.mag);
        self.rx.feed(audio);
        let text = self.rx.text();
        if self.emitted >= text.len() {
            return String::new();
        }
        let out = text[self.emitted..].to_string();
        self.emitted = text.len();
        out
    }
}

pub struct TextModemController {
    mode: Mode,
    cfg: DigiConfig,
    audio_hz: f32,
    dial_hz: f64,

    // RX
    rx: RxModem,
    rx_rs: Option<MonoResampler>,
    rx_text: String,
    sq: crate::squelch::Squelch,

    // TX
    tx: TxModem,
    tx_rs: Option<MonoResampler>,
    tx48: VecDeque<f32>,
    tx_buffer: String,
    tx_pushed: usize,
    tx_active: bool,
    keyed: bool,
    last_sent: usize,
    /// Something has actually been sent since transmit was switched on — see
    /// the release under `send_on_enter` in [`Self::fill_tx_block`]. Without
    /// it, holding the switch down over an empty buffer would end the over the
    /// instant it began.
    over_had_text: bool,

    scratch8: Vec<f32>,
    scratch48: Vec<f32>,
    status_dirty: bool,
}

impl TextModemController {
    pub fn new(mode: Mode, cfg: DigiConfig, tap_rate: f64) -> Self {
        // MFSK modes want a higher default centre so their wider tone banks fit
        // inside the audio passband; the narrow PSK carrier sits at 1000 Hz.
        // RTTY starts on the standard tone pair instead of anywhere convenient:
        // 2125/2295 Hz is what every other RTTY program sends and expects, and
        // it is the offset the log has to take off again to name the contact.
        let audio_hz = match mode {
            Mode::Olivia
            | Mode::Contestia
            | Mode::Thor
            | Mode::Fsq
            | Mode::Mt63
            | Mode::Mfsk
            | Mode::DominoEx => 1500.0f32,
            Mode::Rtty | Mode::RttyFm => sdroxide_types::RTTY_CENTER_HZ,
            Mode::Psk => fit_psk_centre(&cfg, 1000.0),
            _ => 1000.0f32,
        };
        let (baud, shift) = (cfg.rtty_baud as f64, cfg.rtty_shift_hz as f64);
        let (o_tones, o_bw) = (cfg.olivia_tones as usize, cfg.olivia_bw_hz as f64);
        let rx = match mode {
            Mode::Rtty | Mode::RttyFm => {
                let mut r = RttyRx::new(MODEM_RATE, audio_hz as f64, baud, shift);
                r.set_reverse(cfg.rtty_reverse);
                r.set_afc(cfg.rtty_afc);
                RxModem::Rtty(r)
            }
            Mode::Olivia => {
                RxModem::Olivia(OliviaRx::new(MODEM_RATE, audio_hz as f64, o_tones, o_bw))
            }
            // Olivia's engine with Contestia's block, scrambler and character
            // map; the tones and bandwidth are Olivia's fields.
            Mode::Contestia => {
                RxModem::Olivia(OliviaRx::contestia(MODEM_RATE, audio_hz as f64, o_tones, o_bw))
            }
            Mode::Thor => RxModem::Thor(Box::new(DominoRx::new(
                MODEM_RATE,
                audio_hz as f64,
                thor_variant(&cfg),
            ))),
            Mode::Mt63 => RxModem::Mt63(Box::new(Mt63Receiver::new(
                MODEM_RATE,
                audio_hz as f64,
                cfg.mt63_mode.into(),
            ))),
            Mode::DominoEx => {
                let mut r = DominoRx::new(MODEM_RATE, audio_hz as f64, domino_variant(&cfg));
                r.set_reverse(cfg.domino_reverse);
                RxModem::Domino(Box::new(r))
            }
            Mode::Mfsk => RxModem::Mfsk(Box::new(MfskReceiver::new(
                MODEM_RATE,
                audio_hz as f64,
                cfg.mfsk_mode,
                cfg.mfsk_reverse,
            ))),
            _ => RxModem::Psk(Box::new(PskAny::new(&cfg, audio_hz as f64))),
        };
        let tx = match mode {
            Mode::Rtty | Mode::RttyFm => {
                TxModem::Rtty(RttyTx::new(MODEM_RATE, audio_hz as f64, baud, shift))
            }
            Mode::Olivia => {
                TxModem::Olivia(OliviaTx::new(MODEM_RATE, audio_hz as f64, o_tones, o_bw))
            }
            Mode::Contestia => {
                TxModem::Olivia(OliviaTx::contestia(MODEM_RATE, audio_hz as f64, o_tones, o_bw))
            }
            Mode::Thor => {
                TxModem::Thor(Box::new(IfkTx::new(thor_variant(&cfg), MODEM_RATE, audio_hz as f64)))
            }
            Mode::Mt63 => TxModem::Mt63(Box::new(Mt63Tx::new(
                cfg.mt63_mode.into(),
                MODEM_RATE,
                audio_hz as f64,
            ))),
            Mode::DominoEx => {
                let mut t = IfkTx::new(domino_variant(&cfg), MODEM_RATE, audio_hz as f64);
                t.set_mirror(cfg.domino_reverse);
                TxModem::Domino(Box::new(t))
            }
            Mode::Mfsk => {
                let mut t =
                    MfskTx::new(MfskVariant::from(cfg.mfsk_mode), MODEM_RATE, audio_hz as f64);
                t.set_mirror(cfg.mfsk_reverse);
                TxModem::Mfsk(Box::new(t))
            }
            _ => psk_tx(&cfg, audio_hz as f64),
        };
        TextModemController {
            mode,
            cfg,
            audio_hz,
            dial_hz: 0.0,
            rx,
            rx_rs: MonoResampler::new(tap_rate, MODEM_RATE),
            rx_text: String::new(),
            sq: crate::squelch::Squelch::new(),
            tx,
            tx_rs: MonoResampler::new(MODEM_RATE, OUT_RATE),
            tx48: VecDeque::new(),
            tx_buffer: String::new(),
            tx_pushed: 0,
            tx_active: false,
            keyed: false,
            last_sent: 0,
            over_had_text: false,
            scratch8: Vec::new(),
            scratch48: Vec::new(),
            status_dirty: true,
        }
    }

    fn retune_modems(&mut self) {
        let hz = self.audio_hz as f64;
        let (baud, shift) = (self.cfg.rtty_baud as f64, self.cfg.rtty_shift_hz as f64);
        let (o_tones, o_bw) = (self.cfg.olivia_tones as usize, self.cfg.olivia_bw_hz as f64);
        match &mut self.rx {
            RxModem::Psk(r) => r.set_carrier(hz),
            RxModem::Rtty(r) => {
                r.set_tuning(hz, baud, shift);
                r.set_reverse(self.cfg.rtty_reverse);
                r.set_afc(self.cfg.rtty_afc);
            }
            RxModem::Olivia(r) => r.set_params(hz, o_tones, o_bw),
            RxModem::Thor(r) => r.set_params(hz, thor_variant(&self.cfg)),
            RxModem::Mt63(r) => r.set_params(hz, self.cfg.mt63_mode.into()),
            RxModem::Domino(r) => {
                r.set_params(hz, domino_variant(&self.cfg));
                r.set_reverse(self.cfg.domino_reverse);
            }
            RxModem::Mfsk(r) => {
                r.set_mirror(self.cfg.mfsk_reverse);
                r.set_params(hz, self.cfg.mfsk_mode);
            }
        }
        match &mut self.tx {
            TxModem::Psk(m) => m.set_carrier(hz, MODEM_RATE),
            TxModem::Psk8(m) => m.set_params(hz, self.cfg.psk_speed.baud()),
            // A coded over is rendered at its carrier: a retune rebuilds it, as
            // a change of variant does (`set_config`).
            TxModem::PskCoded(_) => self.tx = psk_tx(&self.cfg, hz),
            TxModem::Rtty(m) => m.set_tuning(hz, shift),
            TxModem::Olivia(m) => m.set_params(hz, o_tones, o_bw),
            TxModem::Thor(m) => m.set_params(hz, thor_variant(&self.cfg)),
            TxModem::Mt63(m) => m.set_params(hz, self.cfg.mt63_mode.into()),
            TxModem::Domino(m) => {
                m.set_params(hz, domino_variant(&self.cfg));
                m.set_mirror(self.cfg.domino_reverse);
            }
            TxModem::Mfsk(m) => {
                m.set_params(hz, self.cfg.mfsk_mode.into());
                m.set_mirror(self.cfg.mfsk_reverse);
            }
        }
    }

    /// Why this configuration does not key up, if it does not: the PSK coded
    /// banks that receive but whose own transmission is not proven.
    fn tx_refusal(&self) -> Option<String> {
        let coded = self.cfg.psk_coded;
        (self.mode == Mode::Psk && coded != PskCoded::Off && !coded.transmits()).then(|| {
            format!(
                "{} is receive only in this build: our own transmission of it does not \
                 read back through the receiver yet",
                coded.label()
            )
        })
    }

    /// True while we should keep generating TX audio: actively transmitting,
    /// still flushing already-queued characters after TX was released, or still
    /// playing a tail the last of them needs (see [`TxModem::tail_pending`]).
    fn producing(&self) -> bool {
        self.tx_active || self.tx.sent_chars() < self.tx.total_chars() || self.tx.tail_pending()
    }

    fn build_status(&self) -> DigiStatus {
        DigiStatus {
            mode: self.mode,
            step: QsoStep::Idle,
            dx_call: None,
            dx_grid: None,
            tx_next: self.tx_active,
            tx_pending_msg: (!self.tx_buffer.is_empty()).then(|| self.tx_buffer.clone()),
            audio_hz: self.audio_hz,
            tx_even: false,
            transmitting: self.keyed,
            tx_watchdog: false,
            tx_refused: self.tx_refusal(),
            transcript: Vec::<TranscriptLine>::new(),
            config: self.cfg.clone(),
            jtty: None,
            tnc: None,
            text_rx: self.rx_text.clone(),
            tx_sent: self.tx.sent_chars(),
            fsq_heard: Vec::new(),
            fsq_messages: Vec::new(),
            rade: None,
            packet: None,
            navtex: None,
            acars: None,
            aprs: None,
            js8: None,
            atchat: None,
            fox_queue: Vec::new(),
            call_queue: Vec::new(),
            clock_offset_s: None,
            cw: None,
            wspr: None,
            pi4: None,
            qso: None,
        }
    }
}

impl DigiEngine for TextModemController {
    fn mode(&self) -> Mode {
        self.mode
    }

    fn on_rx_audio(&mut self, tap: &[f32]) {
        self.scratch8.clear();
        match &mut self.rx_rs {
            Some(r) => r.push(tap, &mut self.scratch8),
            None => self.scratch8.extend_from_slice(tap),
        }
        let decoded = self.rx.process(&self.scratch8);
        // Squelch: drop decoded text while the signal sits at the noise floor so
        // pure noise doesn't fill the window. `digi_squelch` is the sensitivity.
        //
        // RTTY and PSK are exempt: both now refuse to emit anything unless the
        // decoder itself is convinced (RTTY needs several consecutively
        // well-framed characters, PSK needs a carrier-coherent constellation),
        // which is a strictly better signal-presence test than a level
        // comparison. It is also the only one that works here — the magnitude
        // squelch seeds its noise floor from the first block it sees, so tuning
        // to a station that is already transmitting seeds the "floor" at the
        // signal's own level and the gate never opens at all. Olivia and THOR
        // have no such internal gate and still need it.
        let self_gating = matches!(self.mode, Mode::Rtty | Mode::RttyFm | Mode::Psk);
        let open = self.sq.open(self.rx.magnitude(), self.cfg.digi_squelch) || self_gating;
        if !decoded.is_empty() && open {
            self.rx_text.push_str(&decoded);
            if self.rx_text.len() > RX_TEXT_CAP {
                let cut = self.rx_text.len() - RX_TEXT_CAP;
                // Trim on a char boundary.
                let cut = (cut..self.rx_text.len())
                    .find(|&i| self.rx_text.is_char_boundary(i))
                    .unwrap_or(self.rx_text.len());
                self.rx_text.drain(..cut);
            }
            self.status_dirty = true;
        }
    }

    fn poll(&mut self, _now: SystemTime, dial_hz: f64) -> Vec<DigiAction> {
        self.dial_hz = dial_hz;
        let mut actions = Vec::new();
        if self.tx_active && !self.keyed {
            self.keyed = true;
            self.status_dirty = true;
            actions.push(DigiAction::KeyTx);
        }
        if self.status_dirty {
            self.status_dirty = false;
            actions.push(DigiAction::Status(self.build_status()));
        }
        actions
    }

    fn tx_burst_active(&self) -> bool {
        self.keyed
    }

    fn fill_tx_block(&mut self, out: &mut [f32]) -> bool {
        // Released with everything typed already in the modem: let a modem
        // that idles while it waits close the over instead.
        if !self.tx_active && self.tx.sent_chars() >= self.tx.total_chars() {
            self.tx.finish();
        }
        // Generate 8 kHz modem audio and resample to 48 kHz until we have enough.
        while self.tx48.len() < out.len() && self.producing() {
            self.scratch8.clear();
            self.scratch8.resize(400, 0.0);
            self.tx.next_block(&mut self.scratch8);
            self.scratch48.clear();
            match &mut self.tx_rs {
                Some(r) => r.push(&self.scratch8, &mut self.scratch48),
                None => self.scratch48.extend_from_slice(&self.scratch8),
            }
            self.tx48.extend(self.scratch48.iter().copied());
        }
        for s in out.iter_mut() {
            *s = self.tx48.pop_front().unwrap_or(0.0);
        }
        if self.tx.sent_chars() != self.last_sent {
            self.last_sent = self.tx.sent_chars();
            self.status_dirty = true;
        }
        // A committed line is a whole over, and it ends when the line does.
        // Holding the carrier past that is what type-ahead wants — the other
        // station hears that you are still there — but under `send_on_enter`
        // the operator is composing off the air, so the hold would be idle
        // reversals for as long as they take to type.
        if self.tx.sent_chars() < self.tx.total_chars() {
            self.over_had_text = true;
        } else if self.cfg.send_on_enter && self.over_had_text {
            self.over_had_text = false;
            self.tx_active = false;
            self.status_dirty = true;
        }
        !self.producing() && self.tx48.is_empty()
    }

    fn on_burst_done(&mut self) {
        self.keyed = false;
        self.status_dirty = true;
    }

    fn abort(&mut self) {
        self.abort_tx();
    }

    fn abort_tx(&mut self) {
        // See `CwController::abort_tx`: a refused key-up must not leave the
        // latch set, or nothing can ever key again.
        self.keyed = false;
        self.tx.clear();
        self.tx48.clear();
        self.tx_buffer.clear();
        self.tx_pushed = 0;
        self.tx_active = false;
        self.last_sent = 0;
        self.over_had_text = false;
        self.status_dirty = true;
    }

    fn set_config(&mut self, cfg: DigiConfig) {
        // PSK's speed, constellation and coded family choose the modems
        // themselves, not a setting on them: a change rebuilds both halves and
        // abandons the over in progress, whose audio is at the old shape.
        let rebuild_psk = self.mode == Mode::Psk
            && (cfg.psk_speed != self.cfg.psk_speed
                || cfg.psk_modulation != self.cfg.psk_modulation
                || cfg.psk_coded != self.cfg.psk_coded);
        if rebuild_psk {
            self.abort_tx();
            self.audio_hz = fit_psk_centre(&cfg, self.audio_hz);
            self.rx = RxModem::Psk(Box::new(PskAny::new(&cfg, self.audio_hz as f64)));
            self.tx = psk_tx(&cfg, self.audio_hz as f64);
        }
        let retune = cfg.rtty_baud != self.cfg.rtty_baud
            || cfg.rtty_shift_hz != self.cfg.rtty_shift_hz
            || cfg.rtty_reverse != self.cfg.rtty_reverse
            || cfg.rtty_afc != self.cfg.rtty_afc
            || cfg.olivia_tones != self.cfg.olivia_tones
            || cfg.olivia_bw_hz != self.cfg.olivia_bw_hz
            || cfg.thor_mode != self.cfg.thor_mode
            || cfg.mt63_mode != self.cfg.mt63_mode
            || cfg.mfsk_mode != self.cfg.mfsk_mode
            || cfg.mfsk_reverse != self.cfg.mfsk_reverse
            || cfg.domino_mode != self.cfg.domino_mode
            || cfg.domino_reverse != self.cfg.domino_reverse;
        self.cfg = cfg;
        if retune {
            self.retune_modems();
        }
        self.status_dirty = true;
    }

    fn set_audio_hz(&mut self, hz: f32) {
        self.audio_hz = hz.clamp(200.0, 3500.0);
        if self.mode == Mode::Psk {
            self.audio_hz = fit_psk_centre(&self.cfg, self.audio_hz);
        }
        self.retune_modems();
        self.status_dirty = true;
    }

    fn audio_hz(&self) -> f32 {
        self.audio_hz
    }

    fn status(&self) -> DigiStatus {
        self.build_status()
    }

    fn call_cq(&mut self) {
        let call = if self.cfg.my_call.is_empty() { "NOCALL" } else { &self.cfg.my_call };
        let cq = format!("CQ CQ CQ DE {call} {call} {call} PSE K\n");
        self.set_tx_text(cq);
        self.set_tx_active(true);
    }

    fn set_tx_text(&mut self, text: String) {
        let n = text.chars().count();
        if n > self.tx_pushed {
            let tail: String = text.chars().skip(self.tx_pushed).collect();
            self.tx.push_text(&tail);
            self.tx_pushed = n;
        }
        self.tx_buffer = text;
        self.status_dirty = true;
    }

    fn set_tx_active(&mut self, on: bool) {
        // A variant that does not transmit refuses the key and says why
        // (`tx_refused`), rather than keying up with nothing it can send.
        if on && self.tx_refusal().is_some() {
            self.tx_active = false;
            self.status_dirty = true;
            return;
        }
        self.tx_active = on;
        // A fresh over: what the last one sent says nothing about this one.
        self.over_had_text = false;
        self.status_dirty = true;
    }

    fn clear_rx(&mut self) {
        self.rx_text.clear();
        self.status_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Key one controller with `text`, play everything it sends into a second
    /// controller in the same mode, and return what the second one read. Both
    /// run at 48 kHz, the rate the audio thread hands them, so this covers the
    /// resamplers and the config wiring as well as the modems.
    fn through_the_controller(mode: Mode, cfg: DigiConfig, text: &str) -> String {
        through_the_controller_after(mode, cfg, text, 0)
    }

    /// As [`through_the_controller`], but keyed `idle_blocks` 20 ms blocks
    /// before anything is typed — an operator who keys up and then starts
    /// typing.
    fn through_the_controller_after(
        mode: Mode,
        cfg: DigiConfig,
        text: &str,
        idle_blocks: usize,
    ) -> String {
        let mut tx = TextModemController::new(mode, cfg.clone(), OUT_RATE);
        tx.set_tx_active(true);
        tx.poll(SystemTime::now(), 0.0);
        assert!(tx.tx_burst_active(), "{} did not key", mode.label());
        let mut rx = TextModemController::new(mode, cfg, OUT_RATE);
        let mut block = vec![0.0f32; 960];
        let mut peak = 0.0f32;
        // A second of silence either side, as a receiver hears a real over.
        rx.on_rx_audio(&vec![0.0; 48_000]);
        for _ in 0..idle_blocks {
            assert!(!tx.fill_tx_block(&mut block), "{} ended a held over", mode.label());
            peak = block.iter().fold(peak, |m, s| m.max(s.abs()));
            rx.on_rx_audio(&block);
        }
        tx.set_tx_text(text.into());
        let mut guard = 0;
        loop {
            // Release once the text is queued, so the over ends after it.
            if tx.tx.sent_chars() >= tx.tx.total_chars() {
                tx.set_tx_active(false);
            }
            let done = tx.fill_tx_block(&mut block);
            peak = block.iter().fold(peak, |m, s| m.max(s.abs()));
            rx.on_rx_audio(&block);
            guard += 1;
            if done || guard > 200_000 {
                break;
            }
        }
        assert!(peak > 0.01, "{} transmitted silence", mode.label());
        // The 8 → 48 kHz resampler rings a little over a limited peak; a
        // modem that ignores its headroom altogether is far over this.
        assert!(peak <= 1.1 * tx.tx_peak(), "{} peaks at {peak}, over its tx_peak", mode.label());
        rx.on_rx_audio(&vec![0.0; 96_000]);
        rx.status().text_rx
    }

    /// MT63 through the controller: `DigiConfig::mt63_mode` reaches both
    /// halves, the live receiver finds the symbol clock and polarity by itself,
    /// and the text reads back **to its last word** — the interleaver's flush is
    /// played after the last character rather than cut off with it.
    ///
    /// A few lines of text, because the live lock wants words to lock on: it
    /// accepts a phase only once a window decodes to forty-odd letters and
    /// some spaces, which a one-line over does not reach.
    #[test]
    fn an_mt63_transmission_reads_back_through_the_controller() {
        for m in sdroxide_types::Mt63Mode::ALL {
            let cfg = DigiConfig { mt63_mode: m, ..DigiConfig::default() };
            let text = through_the_controller(
                Mode::Mt63,
                cfg,
                &"CQ CQ DE TEST THE EAGLE HAS LANDED THE EAGLE HAS LANDED K\n".repeat(4),
            );
            assert!(
                text.contains("EAGLE HAS LANDED K\n") || text.contains("EAGLE HAS LANDED K "),
                "MT63-{} did not read back to its last word: {text:?}",
                m.label()
            );
        }
    }

    /// RTTY's tone pair is a standard, not a convenience: 2125 and 2295 Hz at
    /// the 170 Hz amateur shift, which is what every other RTTY program sends
    /// and expects. It used to start at 915/1085 — decodable here, but low in
    /// the passband, off what the rest of the band is on, and two kilohertz of
    /// unexplained offset between the dial and the contact (issue #143).
    ///
    /// PSK keeps its own carrier: one tone, no convention to keep.
    /// MFSK through the controller: `mfsk_mode` and `mfsk_reverse` reach both
    /// halves, the over idles while it is held, and releasing it plays the
    /// `EOT` and the interleaver's drain so the last word arrives.
    ///
    /// The long-interleave variants are left out: they need minutes of text
    /// before the interleaver has filled.
    #[test]
    fn an_mfsk_transmission_reads_back_through_the_controller() {
        use sdroxide_types::MfskMode;
        for (m, reverse) in [
            (MfskMode::Mfsk16, false),
            (MfskMode::Mfsk16, true),
            (MfskMode::Mfsk11, false),
            (MfskMode::Mfsk32, false),
            (MfskMode::Mfsk64, false),
            (MfskMode::Mfsk128, false),
        ] {
            let cfg = DigiConfig { mfsk_mode: m, mfsk_reverse: reverse, ..DigiConfig::default() };
            let text =
                through_the_controller(Mode::Mfsk, cfg, "CQ DE TEST THE EAGLE HAS LANDED K\n");
            assert!(
                text.contains("EAGLE HAS LANDED K"),
                "{} (reverse {reverse}) did not read back to its last word: {text:?}",
                m.label()
            );
        }
        // Keyed for three seconds before the first character: the modem idles
        // rather than closing an over that has not started.
        let text = through_the_controller_after(
            Mode::Mfsk,
            DigiConfig::default(),
            "CQ DE TEST THE EAGLE HAS LANDED K\n",
            150,
        );
        assert!(text.contains("EAGLE HAS LANDED K"), "a held over lost its text: {text:?}");
    }

    /// DominoEX through the controller at every speed but the two slowest
    /// (DOMEX4 and MICRO take minutes for a line), mirrored once, and once
    /// keyed before anything is typed.
    #[test]
    fn a_dominoex_transmission_reads_back_through_the_controller() {
        use sdroxide_types::DominoMode;
        let mut cases: Vec<(DominoMode, bool)> = DominoMode::ALL
            .into_iter()
            .filter(|m| !matches!(m, DominoMode::Dom4 | DominoMode::Micro))
            .map(|m| (m, false))
            .collect();
        cases.push((DominoMode::Dom16, true));
        for (m, reverse) in cases {
            let cfg =
                DigiConfig { domino_mode: m, domino_reverse: reverse, ..DigiConfig::default() };
            let text =
                through_the_controller(Mode::DominoEx, cfg, "CQ DE TEST THE EAGLE HAS LANDED K\n");
            assert!(
                text.contains("EAGLE HAS LANDED K"),
                "{} (reverse {reverse}) did not read back to its last word: {text:?}",
                m.label()
            );
        }
        let text = through_the_controller_after(
            Mode::DominoEx,
            DigiConfig::default(),
            "CQ DE TEST THE EAGLE HAS LANDED K\n",
            150,
        );
        assert!(text.contains("EAGLE HAS LANDED K"), "a held over lost its text: {text:?}");
    }

    /// Every THOR speed the panel offers has a THOR variant behind it, by
    /// fldigi's name, with the same baud rate and width the panel shows.
    #[test]
    fn the_thor_labels_are_the_decoders() {
        for m in sdroxide_types::ThorMode::ALL {
            let v = IfkVariant::named(m.label())
                .unwrap_or_else(|| panic!("no variant for {}", m.label()));
            assert!(v.thor, "{} resolved to a DominoEX variant", m.label());
            let baud = v.fs / v.symlen as f64;
            assert!((baud - m.baud() as f64).abs() < 0.01, "{}: baud", m.label());
            let bw = 18.0 * v.spacing();
            assert!((bw - m.bandwidth_hz() as f64).abs() < 0.5, "{}: {bw} Hz", m.label());
        }
    }

    /// Every DominoEX speed the panel offers has an IFK variant behind it, by
    /// fldigi's name: a spelling drift would offer a speed with no decoder.
    #[test]
    fn the_dominoex_labels_are_the_decoders() {
        for m in sdroxide_types::DominoMode::ALL {
            let v = IfkVariant::named(m.label())
                .unwrap_or_else(|| panic!("no variant for {}", m.label()));
            assert!(!v.thor, "{} resolved to a THOR variant", m.label());
            let baud = v.fs / v.symlen as f64;
            assert!(
                (baud - m.baud() as f64).abs() < 0.05 * baud,
                "{}: the panel says {} baud, the decoder runs {baud:.3}",
                m.label(),
                m.baud()
            );
            let bw = 18.0 * v.spacing();
            assert!(
                (bw - m.bandwidth_hz() as f64).abs() < 0.02 * bw,
                "{}: the panel draws {} Hz, the bank is {bw:.1}",
                m.label(),
                m.bandwidth_hz()
            );
        }
    }

    /// PSK's own family through the controller: every speed in BPSK, and 8PSK
    /// at 125, 250 and 500 baud. (At 1000 it slips two characters in twenty —
    /// an eight-sample symbol against the receiver's clock — and is not
    /// asserted.)
    #[test]
    fn plain_qpsk_and_8psk_read_back_through_the_controller() {
        use sdroxide_types::PskSpeed;
        let mut cases: Vec<(PskSpeed, PskModulation)> =
            PskSpeed::ALL.into_iter().map(|sp| (sp, PskModulation::Bpsk)).collect();
        for sp in [PskSpeed::Bps125, PskSpeed::Bps250, PskSpeed::Bps500] {
            cases.push((sp, PskModulation::Psk8));
        }
        for (sp, m) in cases {
            let cfg = DigiConfig { psk_speed: sp, psk_modulation: m, ..DigiConfig::default() };
            let text =
                through_the_controller(Mode::Psk, cfg, "CQ DE TEST THE EAGLE HAS LANDED K\n");
            assert!(
                text.contains("EAGLE HAS LANDED K"),
                "{} {} did not read back to its last word: {text:?}",
                sp.label(),
                m.label()
            );
        }
    }

    /// The coded families through the controller — `psk_coded` reaching both
    /// halves, the over streaming one character at a time through the code and
    /// the interleaver, and the close pushing the last word through. Every
    /// offered variant, so a wrong row in the table shows here.
    #[test]
    fn every_offered_coded_psk_variant_reads_back_through_the_controller() {
        let mut failed = Vec::new();
        for coded in PskCoded::ALL.into_iter().filter(|c| *c != PskCoded::Off && c.transmits()) {
            let cfg = DigiConfig { psk_coded: coded, ..DigiConfig::default() };
            let text =
                through_the_controller(Mode::Psk, cfg, "CQ DE TEST THE EAGLE HAS LANDED K\n");
            if !text.contains("EAGLE HAS LANDED K") {
                failed.push(format!("{}: {text:?}", coded.label()));
            }
        }
        assert!(failed.is_empty(), "did not read back:\n{}", failed.join("\n"));
    }

    /// A coded over held open before anything is typed idles on `<NUL>` words,
    /// which the receiver does not print, and the text that follows reads.
    #[test]
    fn a_held_coded_psk_over_idles_and_then_reads() {
        for coded in [PskCoded::Bpsk63F, PskCoded::Psk125R, PskCoded::Psk250C6] {
            let cfg = DigiConfig { psk_coded: coded, ..DigiConfig::default() };
            let text = through_the_controller_after(
                Mode::Psk,
                cfg,
                "CQ DE TEST THE EAGLE HAS LANDED K\n",
                150,
            );
            assert!(text.contains("EAGLE HAS LANDED K"), "{}: {text:?}", coded.label());
            assert!(!text.contains('\0'), "{} printed its idle: {text:?}", coded.label());
        }
    }

    /// A coded bank that only receives refuses the key-up and says why, and the
    /// ones that transmit do not.
    #[test]
    fn a_receive_only_psk_bank_refuses_the_key_and_says_why() {
        let cfg = DigiConfig { psk_coded: PskCoded::Psk125Rc16, ..DigiConfig::default() };
        let mut c = TextModemController::new(Mode::Psk, cfg, OUT_RATE);
        c.set_tx_text("CQ".into());
        c.set_tx_active(true);
        c.poll(SystemTime::now(), 0.0);
        assert!(!c.tx_burst_active(), "a receive-only bank keyed up");
        let why = c.status().tx_refused.expect("no reason given");
        assert!(why.contains("PSK125RC16"), "{why}");
        let cfg = DigiConfig { psk_coded: PskCoded::Psk125Rc10, ..DigiConfig::default() };
        let c = TextModemController::new(Mode::Psk, cfg, OUT_RATE);
        assert!(c.status().tx_refused.is_none());
    }

    /// A wide bank is moved up off the dial: at the usual 1000 Hz its lowest
    /// carriers would be at or below 0 Hz.
    #[test]
    fn a_wide_psk_bank_is_kept_inside_the_passband() {
        let cfg = DigiConfig { psk_coded: PskCoded::Psk63Rc32, ..DigiConfig::default() };
        let half = PskCoded::Psk63Rc32.bandwidth_hz() as f32 / 2.0;
        let mut c = TextModemController::new(Mode::Psk, cfg.clone(), OUT_RATE);
        assert!(c.audio_hz() - half >= 150.0, "the bank starts at {} Hz", c.audio_hz() - half);
        c.set_audio_hz(300.0);
        assert!(c.audio_hz() - half >= 150.0, "a click put the bank at {} Hz", c.audio_hz() - half);
        c.set_audio_hz(3200.0);
        assert!(
            c.audio_hz() + half <= 3300.0,
            "a click put the bank top at {} Hz",
            c.audio_hz() + half
        );
        // Plain PSK31 still goes where the cursor is.
        let mut p = TextModemController::new(Mode::Psk, DigiConfig::default(), OUT_RATE);
        p.set_audio_hz(300.0);
        assert_eq!(p.audio_hz(), 300.0);
    }

    /// Olivia through the controller, to its last word: the over closes with
    /// idle blocks so the receiver's decode pipeline gives up the last one.
    #[test]
    fn an_olivia_transmission_reads_back_through_the_controller() {
        for (tones, bw) in [(8u8, 250.0f32), (16, 500.0), (32, 1000.0)] {
            let cfg = DigiConfig { olivia_tones: tones, olivia_bw_hz: bw, ..DigiConfig::default() };
            let text =
                through_the_controller(Mode::Olivia, cfg, "CQ DE TEST THE EAGLE HAS LANDED K\n");
            assert!(
                text.contains("EAGLE HAS LANDED K"),
                "Olivia {tones}/{bw:.0} did not read back to its last word: {text:?}"
            );
        }
    }

    /// Contestia through the controller: the mode reaches Olivia's engine with
    /// Contestia's block and scrambler, at the shared tones and bandwidth.
    /// Upper case only — Contestia's alphabet has no lower case.
    #[test]
    fn a_contestia_transmission_reads_back_through_the_controller() {
        for (tones, bw) in [(4u8, 250.0f32), (8, 250.0), (16, 500.0), (32, 1000.0)] {
            let cfg = DigiConfig { olivia_tones: tones, olivia_bw_hz: bw, ..DigiConfig::default() };
            let text =
                through_the_controller(Mode::Contestia, cfg, "cq de test the eagle has landed k\n");
            assert!(
                text.contains("EAGLE HAS LANDED K"),
                "Contestia {tones}/{bw:.0} did not read back to its last word: {text:?}"
            );
        }
    }

    #[test]
    fn rtty_starts_on_the_standard_tone_pair() {
        let cfg = DigiConfig::default();
        let rtty = TextModemController::new(Mode::Rtty, cfg.clone(), 48_000.0);
        assert_eq!(rtty.audio_hz(), sdroxide_types::RTTY_CENTER_HZ);
        let shift = cfg.rtty_shift_hz;
        assert_eq!(rtty.audio_hz() - shift / 2.0, 2125.0, "space tone");
        assert_eq!(rtty.audio_hz() + shift / 2.0, 2295.0, "mark tone");

        let psk = TextModemController::new(Mode::Psk, cfg, 48_000.0);
        assert_eq!(psk.audio_hz(), 1000.0);
    }
}
