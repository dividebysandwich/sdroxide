//! An [`IqSource`] for one DDC of an OpenHPSDR ethernet SDR, Protocol 1
//! (Metis / Hermes-Lite 2) or Protocol 2 — the protocol is detected at open
//! time. The DDC delivers wideband complex I/Q, so this drives the engine's
//! normal DDC/demod path exactly like a SoapySDR device (`audio_mode = false`);
//! transmit I/Q goes to the board's DUC (P2) or the EP2 frame stream (P1).
//!
//! The connection is shared: a Protocol 2 board carries several independently
//! tunable DDCs, so two radio tabs on the same address each take one over a
//! single connection. The [`crate::device_registry`] is what pairs a second
//! source with the first one's connection; the transmitter belongs to the
//! DDC-0 source alone, and Protocol 1 boards have only DDC 0.

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use sdroxide_dsp::{Decimator, PureSignal};
use sdroxide_hpsdr::{HpsdrAtuCommandResult, HpsdrBoard, HpsdrRx, LNA_GAIN_ELEMENT};
use sdroxide_radio::{Complex32, ControlUpdate, IqSource, RadioError, Result};
use sdroxide_types::HpsdrIoRxInput;

use crate::device_registry::{DeviceKey, SharedDevice, registry};

impl SharedDevice for HpsdrBoard {
    fn is_alive(&self) -> bool {
        HpsdrBoard::is_alive(self)
    }
}

/// How long the board may deliver no I/Q at all before this stream counts as
/// dead and the engine starts reconnecting. Comfortably longer than the few
/// milliseconds a healthy board takes to begin streaming after the run
/// command, and longer than the network thread's own starved-DDC nudges.
const SILENCE_BEFORE_REOPEN: Duration = Duration::from_secs(5);

/// How often the predistortion loop says whether it has found the feedback.
///
/// It is one line and it only appears during an over, but it is the only thing
/// that separates "the coupler is doing its job" from "the correction table has
/// been sitting at unity all evening", so it goes out often enough to be seen
/// on a short transmission.
const PS_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// The same freshness limit enforced by the HPSDR I/O board scheduler.
const TUNER_STATUS_MAX_AGE: Duration = Duration::from_millis(200);

/// Maximum time a host-requested tuner operation may hold the transmit interlock.
const TUNER_OPERATION_TIMEOUT: Duration = Duration::from_secs(10);

fn atu_operation_deadline_expired(started_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(started_at) >= TUNER_OPERATION_TIMEOUT
}

fn atu_status_requests_rf(status: u8, operation: Option<AtuOperation>) -> bool {
    status == 0xEE && operation == Some(AtuOperation::Tune)
}

fn io_input_antennas(
    input: Option<HpsdrIoRxInput>,
    io_board_present: bool,
) -> Option<&'static [&'static str]> {
    input?;
    const INPUTS: [&str; 3] = [
        HpsdrIoRxInput::Radio.label(),
        HpsdrIoRxInput::IoBoard.label(),
        HpsdrIoRxInput::IoBoardPureSignal.label(),
    ];
    Some(if io_board_present { &INPUTS } else { &[] })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AtuOperation {
    Tune,
    Bypass,
}

pub struct HpsdrSource {
    /// The shared connection and this source's stream on it. `None` after
    /// [`IqSource::release`]: the stream is given back so a rebuilt source
    /// can claim the DDC again, while other radios' streams on the same
    /// connection run on undisturbed.
    board: Option<std::sync::Arc<HpsdrBoard>>,
    rx: Option<HpsdrRx>,
    /// The connection's sample rate, kept here so a released source still
    /// answers `IqSource::sample_rate` — see that method.
    rate: f64,
    /// The rate this board drains transmit I/Q at: 48 kHz on Protocol 1,
    /// 192 kHz on Protocol 2. Kept beside `rate` for the same reason, and
    /// never assumed to equal it or to be a constant (issue #440).
    tx_rate: f64,
    center: f64,
    /// See [`sdroxide_types::HpsdrConfig::ppm`].
    ppm: f64,
    rx_scratch: Vec<f32>,
    tx_scratch: Vec<f32>,
    /// The radio's PTT line as [`IqSource::poll_control`] last reported it, so
    /// only changes are handed on. The board reports a level and the engine
    /// wants an edge.
    ptt: bool,
    /// DDC number: the accessory tuner belongs to DDC 0.
    ddc: u8,

    /// Last host-requested tuner operation, needed to interpret status 0x00.
    atu_operation: Option<AtuOperation>,

    /// When the current tuner operation started, for the overall deadline.
    atu_operation_started_at: Option<Instant>,

    /// Pending result of delivering the command to the Pico over I2C.
    atu_command_reply: Option<std::sync::mpsc::Receiver<HpsdrAtuCommandResult>>,

    /// Whether the Pico requested RF during the current tuning operation.
    atu_saw_rf_request: bool,

    /// Whether a fresh Pico status currently requests an RF carrier.
    atu_rf_requested: bool,

    /// Timestamp of the last status byte already processed.
    atu_last_status_at: Option<Instant>,

    /// Interpreted generic tuner state.
    atu_state: Option<sdroxide_types::AtuState>,
    label: String,
    /// See [`sdroxide_types::HpsdrConfig::tx_latency_ms`].
    tx_latency_ms: f64,
    /// Whether this radio's external bridge uses logarithmic detectors for SWR.
    logarithmic_swr: bool,

    // ── PureSignal ──
    /// The predistortion loop, present exactly when the operator has asked for
    /// it on the radio that owns the transmitter.
    puresignal: Option<PureSignal>,
    /// Brings the board's receive rate down to the rate the transmit stream
    /// runs at, so the two can be compared sample for sample. `None` when the
    /// two already match, or when the receiver is the slower of the two.
    ps_decim: Option<Decimator>,
    /// Where the transmitter is this over, for the offset the feedback has to
    /// be spun back by. Zero while receiving.
    ps_tx_hz: f64,
    ps_fb_raw: Vec<f32>,
    ps_fb_iq: Vec<Complex32>,
    ps_fb_dec: Vec<Complex32>,
    /// The transmit block, predistorted — `IqSource::tx_write` is handed a
    /// shared slice and the predistorter has to own what it bends.
    ps_tx_iq: Vec<Complex32>,
    ps_log_at: Instant,
    /// Whether the "the transmitter is too far outside the receiver's window"
    /// complaint has already been made this session.
    ps_warned_offset: bool,

    /// Where the HL2IOBoard takes its receive signal from, when that is offered
    /// as the receive antenna — see [`HpsdrSource::io_inputs_offered`]. `None`
    /// on every other board and configuration.
    io_rx_input: Option<sdroxide_types::HpsdrIoRxInput>,
    /// Whether the onboard PA is on, on a Hermes-Lite 2 — the one board with
    /// the switch — and `None` on every other board.
    pa: Option<bool>,
}

impl HpsdrSource {
    /// Attach DDC `cfg.ddc` of the board at `ip`, connecting only if no radio
    /// in this process already holds that connection, and start streaming at
    /// `center_hz`. The rate, initial front-end gain and open-collector plan
    /// are connection-level: whoever connects first sets them, and a later
    /// attach runs with the established ones whatever its own config says.
    pub fn open(
        ip: Ipv4Addr,
        cfg: &sdroxide_types::HpsdrConfig,
        center_hz: f64,
    ) -> anyhow::Result<Self> {
        let board = registry()
            .get_or_open(DeviceKey::Hpsdr(ip), || {
                HpsdrBoard::open(
                    ip,
                    cfg.sample_rate_hz,
                    cfg.lna_gain_db,
                    cfg.oc_plan(),
                    cfg.invert_spectrum,
                    cfg.pa_enable,
                    cfg.io_rx_input,
                    {
                        let (lo, hi) = cfg.auto_gain_bounds();
                        sdroxide_hpsdr::AutoGain::new(
                            cfg.auto_gain,
                            cfg.auto_gain_step_db,
                            cfg.auto_gain_attack_ms,
                            cfg.auto_gain_decay_ms,
                            lo,
                            hi,
                        )
                    },
                )
                .map(std::sync::Arc::new)
                .map_err(|e| e.to_string())
            })
            .map_err(anyhow::Error::msg)?;
        let rx = board.rx(cfg.ddc).map_err(|e| anyhow::Error::msg(e.to_string()))?;
        rx.set_rx_freq(sdroxide_types::HpsdrConfig::apply_ppm(center_hz, cfg.ppm));
        let label = if cfg.ddc == 0 {
            format!("HPSDR {} @ {ip} ({:.3} Msps)", board.board(), board.sample_rate_hz() / 1e6)
        } else {
            format!(
                "HPSDR DDC{} {} @ {ip} ({:.3} Msps)",
                cfg.ddc + 1,
                board.board(),
                board.sample_rate_hz() / 1e6
            )
        };
        tracing::info!(
            "HPSDR source ready: {label}, Protocol {}, center {center_hz:.0} Hz",
            board.protocol()
        );
        // The predistortion loop, on the radio that owns the transmitter and
        // nowhere else: a second DDC has no transmitter to linearise.
        let rate = board.sample_rate_hz();
        // The transmit rate is the board's, not a constant: Protocol 1 drains
        // its EP2 frames at 48 kHz and Protocol 2 its DUC at 192 kHz (issue
        // #440). Everything that lines the two streams up has to use this one.
        let tx_rate = board.tx_rate_hz();
        let puresignal = (cfg.puresignal && cfg.ddc == 0)
            .then(|| PureSignal::new(usize::from(cfg.ps_bins), cfg.ps_rate, tx_rate));
        // The loop compares the transmit stream and the feedback sample for
        // sample, so the receiver is brought down to the transmitter's rate
        // first. Every HPSDR receive rate is a power of two times 48 kHz, so
        // where the receiver is the faster of the two a plain decimator does
        // it. On Protocol 2 it often is not: a board receiving at 48, 96 or
        // 192 kHz runs *slower* than its own 192 kHz DUC, and there is nothing
        // to decimate — the loop needs the receiver at or above the transmit
        // rate, so it is refused rather than fed a mismatched stream that
        // would never align.
        let ps_decim = puresignal.as_ref().and_then(|_| {
            let factor = (rate / tx_rate).round() as u32;
            (factor > 1).then(|| Decimator::new(factor))
        });
        let ps_rate_too_low = puresignal.is_some() && rate < tx_rate - 0.5;
        if ps_rate_too_low {
            tracing::warn!(
                "HPSDR: PureSignal is on, but this radio receives at {rate:.0} Hz and transmits \
                 at {tx_rate:.0} Hz — the feedback is slower than the transmission it has to be \
                 compared against, so the loop cannot align and the transmitter is left \
                 uncorrected. Raise the sample rate to {tx_rate:.0} Hz or above."
            );
        }
        if puresignal.is_some() {
            // Where the sample has to arrive depends on the board. Sending the
            // operator of a Hermes, an ANAN or a Red Pitaya after a
            // Hermes-Lite 2's IO board gives them nowhere to look.
            let wiring = if board.has_io_board() {
                "on a Hermes-Lite 2 that is the IO board's PureSignal input, with the IO board's \
                 receive input set to match"
            } else {
                "this board has no IO board to switch it in, so the coupler and its attenuator \
                 have to reach a receive input the T/R switch does not take away on transmit — \
                 an ANAN's RX port, or an external relay that switches the coupler into the \
                 receive input for the length of the over"
            };
            tracing::info!(
                "HPSDR: PureSignal is on — this receiver, the first one, is the feedback path, \
                 so a coupled sample of the transmitter has to reach it during the over \
                 ({wiring}). A second receiver is never read as the feedback: a coupler wired \
                 to RX2/ADC2 cannot lock the loop however the board's own firmware routes it \
                 (issue #510). {} table steps, feedback decimated by {}. Until the loop locks \
                 the transmitter is left exactly as it would have been.",
                cfg.ps_bins,
                ps_decim.as_ref().map_or(1, |d| d.factor())
            );
            // Only on a board that can have an IO board. The setting this
            // names is a Hermes-Lite 2 accessory's, and it is not even offered
            // on a Hermes or an ANAN — telling one of those that its IO board
            // is set wrong sends the operator after a board they do not own
            // (issue #518).
            if board.has_io_board()
                && cfg.io_rx_input != sdroxide_types::HpsdrIoRxInput::IoBoardPureSignal
            {
                tracing::warn!(
                    "HPSDR: PureSignal is on but the IO board's receive input is set to \"{}\" \
                     — unless you have wired the transmit sample in some other way, the T/R \
                     switch takes the coupler away for the length of every over and the loop \
                     will never lock",
                    cfg.io_rx_input.label()
                );
            }
        }
        // Keep the configured input even at its default. The selector is
        // published when the accessory bus probe finds an IO board.
        let io_rx_input = (board.protocol() == 1 && board.has_io_board() && cfg.ddc == 0)
            .then_some(cfg.io_rx_input);
        let pa = (cfg.ddc == 0 && board.has_switchable_pa()).then_some(cfg.pa_enable);
        Ok(HpsdrSource {
            rate,
            center: center_hz,
            ppm: cfg.ppm,
            rx_scratch: Vec::new(),
            tx_scratch: Vec::new(),
            ptt: false,
            ddc: cfg.ddc,
            atu_operation: None,
            atu_operation_started_at: None,
            atu_command_reply: None,
            atu_saw_rf_request: false,
            atu_rf_requested: false,
            atu_last_status_at: None,
            atu_state: None,
            tx_rate,
            label,
            rx: Some(rx),
            board: Some(board),
            logarithmic_swr: cfg.logarithmic_swr,
            // Held to the offered range here rather than trusting the file: a
            // cushion deeper than the host TX ring cannot be delivered, and
            // asking for one only saturates the ring (see
            // `HpsdrConfig::TX_LATENCY_MS_RANGE`). A `radio.json` written by
            // hand, or by the one build whose ceiling was 1000 ms, still opens
            // on something the ring can hold.
            tx_latency_ms: cfg.tx_latency_ms.clamp(
                *sdroxide_types::HpsdrConfig::TX_LATENCY_MS_RANGE.start(),
                *sdroxide_types::HpsdrConfig::TX_LATENCY_MS_RANGE.end(),
            ),
            puresignal: puresignal.map(|mut ps| {
                ps.set_frozen(cfg.ps_frozen);
                ps
            }),
            ps_decim,
            ps_tx_hz: 0.0,
            ps_fb_raw: Vec::new(),
            ps_fb_iq: Vec::new(),
            ps_fb_dec: Vec::new(),
            ps_tx_iq: Vec::new(),
            ps_log_at: Instant::now(),
            ps_warned_offset: false,
            io_rx_input,
            pa,
        })
    }

    /// Whether the HL2IOBoard's receive inputs are offered as receive antennas,
    /// so the band memory keeps one per band (issue #292).
    pub fn io_inputs_offered(&self) -> bool {
        self.learned_antennas().is_some_and(|inputs| !inputs.is_empty())
    }

    /// Whether this source owns a Protocol 1 accessory board that can
    /// provide the generic tuner interface.
    fn generic_atu_available(&self) -> bool {
        self.ddc == 0
            && self
                .board
                .as_ref()
                .is_some_and(|board| board.protocol() == 1 && board.has_io_board())
    }

    /// Interpret a newly received Pico tuner status byte.
    fn observe_atu_status(&mut self, status: u8) {
        let mut diagnostic = self.atu_state.unwrap_or_default();
        diagnostic.reg7_supported = true;
        diagnostic.reg7_status = Some(status);
        diagnostic.reg7_fresh = true;
        self.atu_state = Some(diagnostic);
        let enabled = diagnostic.enabled;

        match status {
            // The Pico is requesting an RF carrier from the host.
            0xEE => {
                self.atu_saw_rf_request = true;
                self.atu_state = Some(sdroxide_types::AtuState {
                    status: sdroxide_types::AtuStatus::Tuning,
                    enabled: true,
                    using_memory: false,
                    ..diagnostic
                });
            }

            // Idle/completion. The preceding host operation determines
            // whether this represents a successful tune or bypass.
            0x00 => {
                let completed = match self.atu_operation {
                    Some(AtuOperation::Tune) => Some(sdroxide_types::AtuState {
                        status: sdroxide_types::AtuStatus::Tuned,
                        enabled: true,
                        using_memory: !self.atu_saw_rf_request,
                        ..diagnostic
                    }),
                    Some(AtuOperation::Bypass) => Some(sdroxide_types::AtuState {
                        status: sdroxide_types::AtuStatus::Bypass,
                        enabled: false,
                        using_memory: false,
                        ..diagnostic
                    }),
                    None if self.atu_saw_rf_request => Some(sdroxide_types::AtuState {
                        status: sdroxide_types::AtuStatus::Aborted,
                        enabled,
                        using_memory: false,
                        ..diagnostic
                    }),
                    None => None,
                };

                if let Some(state) = completed {
                    self.atu_state = Some(state);
                }

                self.atu_operation = None;
                self.atu_operation_started_at = None;
                self.atu_saw_rf_request = false;
            }

            // The Pico supplies the reason for a failed tune directly in Reg7.
            // Preserve that byte; do not infer a more specific cause here.
            0xFA..=0xFD => {
                self.atu_state = Some(sdroxide_types::AtuState {
                    status: sdroxide_types::AtuStatus::Failed,
                    enabled,
                    using_memory: false,
                    ..diagnostic
                });

                self.atu_operation = None;
                self.atu_operation_started_at = None;
                self.atu_saw_rf_request = false;
            }

            // Retain undocumented bytes for display as unknown diagnostics.
            other => {
                tracing::debug!("HPSDR: unrecognised generic tuner status 0x{other:02X}");
            }
        }
    }

    /// Withdraw RF and stop presenting an active operation as Tuning when
    /// the last received status has exceeded the freshness limit. Keep the
    /// operation context until a fresh terminal status arrives, so 0x00 and
    /// failure statuses can still be interpreted correctly.
    fn withdraw_stale_atu_status(&mut self) {
        self.atu_rf_requested = false;

        let stale = self.atu_last_status_at.is_some_and(|updated_at| {
            Instant::now()
                .checked_duration_since(updated_at)
                .is_some_and(|age| age > TUNER_STATUS_MAX_AGE)
        });

        if stale {
            if let Some(state) = self.atu_state.as_mut() {
                state.reg7_fresh = false;
                if self.atu_operation.is_some() || self.atu_saw_rf_request {
                    state.status = sdroxide_types::AtuStatus::Idle;
                    state.using_memory = false;
                }
            }
        }
    }

    /// Process the asynchronous result of delivering the command to the Pico.
    /// An I2C ACK confirms delivery only; Reg7 remains authoritative for completion.
    fn poll_atu_command_reply(&mut self) {
        let result = match self.atu_command_reply.as_ref().map(|reply| reply.try_recv()) {
            Some(Ok(result)) => Some(result),
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                Some(HpsdrAtuCommandResult::Failed)
            }
            Some(Err(std::sync::mpsc::TryRecvError::Empty)) | None => None,
        };

        let Some(result) = result else { return };
        self.atu_command_reply = None;

        match result {
            HpsdrAtuCommandResult::Acknowledged => {
                tracing::debug!("HPSDR: antenna tuner command acknowledged by the Pico");
                if let Some(state) = self.atu_state.as_mut() {
                    state.command_error = None;
                }
            }
            HpsdrAtuCommandResult::Rejected => {
                tracing::warn!("HPSDR: antenna tuner command rejected before the I2C write");
                self.atu_operation = None;
                self.atu_operation_started_at = None;
                self.atu_saw_rf_request = false;
                self.atu_rf_requested = false;
                let previous = self.atu_state.unwrap_or_default();
                self.atu_state = Some(sdroxide_types::AtuState {
                    status: sdroxide_types::AtuStatus::Failed,
                    enabled: previous.enabled,
                    using_memory: false,
                    command_error: Some(sdroxide_types::AtuCommandError::Rejected),
                    ..previous
                });
            }
            HpsdrAtuCommandResult::Failed => {
                tracing::warn!("HPSDR: antenna tuner I2C command failed or was not acknowledged");
                self.atu_operation = None;
                self.atu_operation_started_at = None;
                self.atu_saw_rf_request = false;
                self.atu_rf_requested = false;
                let previous = self.atu_state.unwrap_or_default();
                self.atu_state = Some(sdroxide_types::AtuState {
                    status: sdroxide_types::AtuStatus::Failed,
                    enabled: previous.enabled,
                    using_memory: false,
                    command_error: Some(sdroxide_types::AtuCommandError::DeliveryFailed),
                    ..previous
                });
            }
        }
    }

    /// End a tuner operation that has exceeded its overall wall-clock deadline.
    fn expire_atu_operation(&mut self) {
        let (Some(operation), Some(started_at)) =
            (self.atu_operation, self.atu_operation_started_at)
        else {
            return;
        };

        if !atu_operation_deadline_expired(started_at, Instant::now()) {
            return;
        }

        tracing::warn!(?operation, "HPSDR: antenna tuner operation timed out after 10 seconds");
        self.atu_operation = None;
        self.atu_operation_started_at = None;
        self.atu_command_reply = None;
        self.atu_saw_rf_request = false;
        self.atu_rf_requested = false;
        if let Some(state) = self.atu_state.as_mut() {
            state.status = sdroxide_types::AtuStatus::Aborted;
            state.using_memory = false;
        }
    }

    /// Process the latest tuner snapshot without initiating I2C traffic.
    fn poll_atu_status(&mut self) {
        self.poll_atu_command_reply();
        self.expire_atu_operation();
        if !self.generic_atu_available() {
            self.atu_state = None;
            self.atu_operation = None;
            self.atu_operation_started_at = None;
            self.atu_command_reply = None;
            self.atu_saw_rf_request = false;
            self.atu_rf_requested = false;
            self.atu_last_status_at = None;
            return;
        }

        let Some(rx) = self.rx.as_ref() else {
            self.atu_command_reply = None;
            self.atu_operation = None;
            self.atu_operation_started_at = None;
            self.atu_saw_rf_request = false;
            self.atu_rf_requested = false;
            return;
        };

        let snapshot = rx.tuner_status();

        if snapshot.present != Some(true) {
            self.atu_state = None;
            self.atu_operation = None;
            self.atu_operation_started_at = None;
            self.atu_command_reply = None;
            self.atu_saw_rf_request = false;
            self.atu_rf_requested = false;
            self.atu_last_status_at = None;
            return;
        }

        // Discovery has succeeded. Until the first status byte arrives,
        // report the default idle state.
        if self.atu_state.is_none() {
            self.atu_state =
                Some(sdroxide_types::AtuState { reg7_supported: true, ..Default::default() });
        }

        let (Some(status), Some(updated_at)) = (snapshot.raw_status, snapshot.updated_at) else {
            self.withdraw_stale_atu_status();
            return;
        };

        let fresh = Instant::now()
            .checked_duration_since(updated_at)
            .is_some_and(|age| age <= TUNER_STATUS_MAX_AGE);

        if !fresh {
            self.withdraw_stale_atu_status();
            return;
        }

        // The same snapshot is returned on successive engine-loop passes.
        // Process each received status byte only once.
        if self.atu_last_status_at == Some(updated_at) {
            return;
        }

        self.atu_last_status_at = Some(updated_at);

        // Only a fresh 0xEE status authorises the host to transmit.
        // Every other status withdraws the request.
        self.atu_rf_requested = atu_status_requests_rf(status, self.atu_operation);

        self.observe_atu_status(status);
    }

    /// Queue a tuner operation, requiring a fresh idle status first.
    fn queue_atu_command(&mut self, operation: AtuOperation) -> Result<()> {
        if !self.generic_atu_available() {
            return Err(RadioError::Msg("the generic HPSDR antenna tuner is unavailable".into()));
        }

        if self.atu_operation.is_some() {
            return Err(RadioError::Msg("an antenna tuner operation is already pending".into()));
        }

        let Some(rx) = self.rx.as_ref() else {
            return Err(RadioError::Msg("the HPSDR receive stream is unavailable".into()));
        };

        let snapshot = rx.tuner_status();
        let now = Instant::now();

        let fresh = snapshot.updated_at.is_some_and(|updated_at| {
            now.checked_duration_since(updated_at).is_some_and(|age| age <= TUNER_STATUS_MAX_AGE)
        });

        let status_allows_command = matches!(snapshot.raw_status, Some(0x00 | 0xFA..=0xFD));

        if snapshot.present != Some(true) || !status_allows_command || !fresh {
            return Err(RadioError::Msg(
                "the antenna tuner is not reporting a fresh idle status".into(),
            ));
        }

        let reply = match operation {
            AtuOperation::Tune => rx.request_atu_tune(),
            AtuOperation::Bypass => rx.request_atu_bypass(),
        }
        .ok_or_else(|| {
            RadioError::Msg("the HPSDR network thread did not accept the tuner command".into())
        })?;

        // Do not interpret the idle status that permitted this command
        // as the completion status of the command itself.
        self.atu_last_status_at = snapshot.updated_at;

        self.atu_operation = Some(operation);
        self.atu_operation_started_at = Some(Instant::now());
        self.atu_command_reply = Some(reply);
        self.atu_saw_rf_request = false;

        Ok(())
    }

    /// The connection's rate, remembered rather than asked for: it is fixed
    /// when the board is opened, and [`IqSource::release`] lets the connection
    /// go while the engine is still running on this source.
    pub fn sample_rate_hz(&self) -> f64 {
        self.rate
    }

    pub fn board(&self) -> &str {
        self.board.as_ref().map_or("HPSDR", |b| b.board())
    }

    pub fn protocol(&self) -> u8 {
        self.board.as_ref().map_or(2, |b| b.protocol())
    }

    /// Whether the board has a front-end gain the UI should offer.
    pub fn has_lna_gain(&self) -> bool {
        self.board.as_ref().is_some_and(|b| b.has_lna_gain())
    }

    /// Take what the coupler has put into the receiver and give it to the
    /// predistortion loop.
    ///
    /// Called from `tx_write`, which is the only place that runs during an
    /// over: the engine stops reading a half-duplex source for the length of a
    /// transmission, so this is the only thing draining the ring. The board
    /// itself keeps streaming — Protocol 1 is commanded in duplex — so what is
    /// in the ring while keyed is exactly what the receiver heard of our own
    /// transmitter.
    ///
    /// The ring is drained whether or not the loop can use it. Leaving it to
    /// fill would mean the next over's feedback started with the last one's
    /// samples, and an alignment measured against the wrong transmission is
    /// worse than none.
    fn pump_feedback(&mut self) {
        let (Some(rx), Some(ps)) = (self.rx.as_mut(), self.puresignal.as_mut()) else { return };
        // Enough for a comfortable block at the highest rate, so a long over
        // never leaves the ring standing full between transmit blocks.
        const WANT_PAIRS: usize = 32_768;
        if self.ps_fb_raw.len() < WANT_PAIRS * 2 {
            self.ps_fb_raw.resize(WANT_PAIRS * 2, 0.0);
        }
        let n = rx.rx_read(&mut self.ps_fb_raw);
        let pairs = n / 2;
        if pairs == 0 {
            return;
        }
        self.ps_fb_iq.clear();
        self.ps_fb_iq.extend(
            (0..pairs).map(|p| Complex32::new(self.ps_fb_raw[2 * p], self.ps_fb_raw[2 * p + 1])),
        );
        let fb: &[Complex32] = match self.ps_decim.as_mut() {
            Some(d) => {
                self.ps_fb_dec.clear();
                d.process(&self.ps_fb_iq, &mut self.ps_fb_dec);
                &self.ps_fb_dec
            }
            None => &self.ps_fb_iq,
        };
        if fb.is_empty() {
            return;
        }
        // The transmitter and the receiver are two NCOs on one board and they
        // are commanded separately, so the coupled signal lands wherever the
        // difference puts it in the receiver's span. It is known exactly, so
        // this is arithmetic rather than a search.
        let offset = self.ps_tx_hz - self.center;
        let tx_rate = self.tx_rate;
        if offset.abs() > tx_rate * 0.45 {
            if !self.ps_warned_offset {
                self.ps_warned_offset = true;
                tracing::warn!(
                    "HPSDR: transmitting {:.1} kHz from where the receiver is tuned, which is \
                     outside the {:.0} kHz the feedback is compared over — PureSignal will not \
                     correct this over",
                    offset / 1e3,
                    tx_rate / 1e3
                );
            }
            return;
        }
        ps.feed_back(fb, offset, tx_rate);
        if self.ps_log_at.elapsed() >= PS_LOG_INTERVAL {
            self.ps_log_at = Instant::now();
            if ps.locked() {
                tracing::info!(
                    "HPSDR PureSignal is correcting {:.1} dB of compression (feedback matched \
                     at {:.2}){}",
                    ps.correction_db(),
                    ps.score(),
                    if ps.frozen() { ", table held" } else { "" }
                );
            } else {
                tracing::info!(
                    "HPSDR PureSignal has not found the transmission in the receiver's stream \
                     (best match {:.2}) — the transmitter is uncorrected. Check the coupler and \
                     its attenuator, and that the receive input is the one the transmit sample \
                     is wired to",
                    ps.score()
                );
            }
        }
    }
}

impl IqSource for HpsdrSource {
    fn sample_rate(&self) -> f64 {
        self.sample_rate_hz()
    }

    fn center_hz(&self) -> f64 {
        self.center
    }

    fn set_center_hz(&mut self, hz: f64) -> Result<()> {
        self.center = hz;
        if let Some(rx) = self.rx.as_ref() {
            rx.set_rx_freq(sdroxide_types::HpsdrConfig::apply_ppm(hz, self.ppm));
        }
        Ok(())
    }

    /// Where the operator's dial is, which on a station with a transverter is
    /// not where the board is tuned. Only the accessory board's band decoder
    /// reads it — see `HpsdrRx::set_band_dial`.
    fn set_dial_hz(&mut self, hz: f64) {
        if let Some(rx) = self.rx.as_ref() {
            // Equal means nothing is in front of the radio, and the decoder is
            // better off on the frequency it already had.
            rx.set_band_dial((hz - self.center).abs().gt(&0.5).then_some(hz));
        }
    }

    fn read(&mut self, buf: &mut [Complex32]) -> Result<usize> {
        let Some(rx) = self.rx.as_mut() else {
            // Released: nothing will ever arrive; nap so the engine loop
            // doesn't spin while the reopen it asked for is prepared.
            std::thread::sleep(Duration::from_millis(5));
            return Ok(0);
        };
        let need = buf.len() * 2;
        if self.rx_scratch.len() < need {
            self.rx_scratch.resize(need, 0.0);
        }
        let n = rx.rx_read(&mut self.rx_scratch[..need]);
        let pairs = n / 2;
        if pairs == 0 {
            // No samples yet — brief nap so the DSP loop doesn't spin hot.
            std::thread::sleep(Duration::from_millis(2));
            return Ok(0);
        }
        for p in 0..pairs {
            buf[p] = Complex32::new(self.rx_scratch[2 * p], self.rx_scratch[2 * p + 1]);
        }
        Ok(pairs)
    }

    /// A centre of its own — a DDC's NCO, moved by a command over the network — so
    /// the engine may centre the I/Q on a resting dial
    /// (`Engine::recentre_after_dwell`).
    fn recentre_on_dwell(&self) -> bool {
        true
    }

    fn describe(&self) -> String {
        self.label.clone()
    }

    /// The HL2IOBoard's receive input, where it is offered — the radio's own
    /// jack or the board's J9 — so it follows the per-band antenna memory like
    /// any other receiving antenna rather than being one setting for every band.
    fn set_antenna(&mut self, name: &str) -> Result<()> {
        let Some(current) = self.io_rx_input.as_mut() else { return Ok(()) };
        let Some(input) =
            sdroxide_types::HpsdrIoRxInput::ALL.into_iter().find(|i| i.label() == name)
        else {
            return Ok(());
        };
        if *current != input {
            *current = input;
            if let Some(rx) = self.rx.as_ref() {
                rx.set_io_rx_input(input);
            }
        }
        Ok(())
    }

    fn current_antenna(&self) -> String {
        // Only once the IO board has answered: `io_rx_input` is set on every
        // Protocol 1 Hermes-Lite, and an HL2 without the board would otherwise
        // report, and the per-band memory store, an input it does not have.
        if !self.rx.as_ref().is_some_and(|rx| rx.tuner_status().io_board_present) {
            return String::new();
        }
        self.io_rx_input.map_or_else(String::new, |i| i.label().to_string())
    }

    fn learned_antennas(&self) -> Option<&'static [&'static str]> {
        io_input_antennas(
            self.io_rx_input,
            self.rx.as_ref().is_some_and(|rx| rx.tuner_status().io_board_present),
        )
    }

    fn set_pa_enable(&mut self, on: bool) -> bool {
        if self.pa.is_none() {
            return false;
        }
        let applied = self.rx.as_ref().is_some_and(|rx| rx.set_pa_enable(on));
        if applied {
            self.pa = Some(on);
        }
        applied
    }

    fn pa_enable(&self) -> Option<bool> {
        self.pa
    }

    /// The board's own temperature sensor, which on this family means a
    /// Hermes-Lite 2 and nothing else (issue #333). Every other HPSDR board
    /// answers `None` and the meter says nothing.
    fn pa_temp_c(&mut self) -> Option<f32> {
        self.rx.as_ref()?.pa_temp_c()
    }

    fn tx_telemetry(&mut self) -> Option<sdroxide_types::TxTelemetry> {
        let rx = self.rx.as_ref()?;
        let swr = if self.logarithmic_swr { rx.swr_log_detector()? } else { rx.swr()? };
        Some(sdroxide_types::TxTelemetry {
            fwd_w: None,
            swr: Some(swr),
            alc: None,
            po: None,
            rfl_w: None,
        })
    }

    fn power_detector_readings(&self) -> Option<(f32, f32)> {
        let (fwd, rev) = self.rx.as_ref()?.power_detector_readings()?;
        Some((f32::from(fwd), f32::from(rev)))
    }

    fn power_detector_peak_reading(&self) -> Option<f32> {
        self.rx.as_ref()?.take_power_detector_peak_reading().map(f32::from)
    }

    /// The board's own ADC-overflow flag — see [`IqSource::adc_overload`]. It
    /// is the one thing that can tell an operator a direct-sampling front end
    /// is in trouble, because a narrow DDC out of a converter being hammered by
    /// something outside it looks perfectly clean.
    fn adc_overload(&mut self) -> Option<bool> {
        self.rx.as_ref()?.adc_overload()
    }

    /// What the predistortion loop is doing, for the operator rather than for
    /// the log (issue #441). Only the radio that owns the transmitter runs one,
    /// so every other DDC's tab answers `None` and shows nothing.
    fn puresignal(&mut self) -> Option<sdroxide_types::PsMeter> {
        let ps = self.puresignal.as_ref()?;
        Some(sdroxide_types::PsMeter {
            locked: ps.locked(),
            correction_db: ps.correction_db(),
            score: ps.score(),
            frozen: ps.frozen(),
        })
    }

    /// The board's front-end LNA gain. On a Hermes-Lite 2 this is the only
    /// analogue gain there is, and leaving it at whatever the gateware came up
    /// with is the difference between a deaf receiver and a clipping one.
    fn set_gain_element(&mut self, name: &str, db: f64) -> Result<()> {
        if name == LNA_GAIN_ELEMENT {
            if let Some(rx) = self.rx.as_mut() {
                rx.set_lna_gain_db(db);
            }
        } else if name == sdroxide_types::HpsdrConfig::PPM_ELEMENT {
            self.ppm = db;
            if let Some(rx) = self.rx.as_ref() {
                rx.set_rx_freq(sdroxide_types::HpsdrConfig::apply_ppm(self.center, self.ppm));
            }
        }
        Ok(())
    }

    fn current_gains(&self) -> Vec<(String, f64)> {
        match self.rx.as_ref() {
            Some(rx) if rx.has_lna_gain() => {
                vec![(LNA_GAIN_ELEMENT.to_string(), rx.lna_gain_db())]
            }
            _ => Vec::new(),
        }
    }

    /// A stream that has stopped delivering I/Q — the board unplugged,
    /// rebooted, taken over by another program, or opened with the wrong
    /// protocol because a probe was lost — is reported as needing a reopen so
    /// the engine reconnects on its own. Without this the operator has to
    /// press Apply again by hand. A released source likewise.
    fn needs_reopen(&self) -> bool {
        self.rx.as_ref().is_none_or(|rx| rx.silent_for() >= SILENCE_BEFORE_REOPEN)
    }

    /// Give this DDC's stream back ahead of a rebuild — **and the connection
    /// with it, unless another radio is still streaming its own DDC over it.**
    ///
    /// The connection used to be kept deliberately, so that an Apply with the
    /// address unchanged re-attached over the live link rather than re-opening
    /// the board. That saved a moment and cost the operator every setting they
    /// had just changed: the sample rate, the front-end gain the board starts
    /// at, the J16 filter board, the spectrum inversion, the PA switch and the
    /// IO board's receive input are all connection-level — chosen in
    /// `HpsdrBoard::open` and never revisited — so a live connection outliving
    /// its last radio made an Apply that changed any of them do nothing at
    /// all. That is the half of issue #135 the reporter saw on a Hermes-Lite 2:
    /// a new sample rate only took effect after restarting sdroxide.
    ///
    /// Dropping the last `Arc` runs the connection's teardown before this
    /// returns, so the replacement opens against a board that has already been
    /// let go. A second radio holding its own `Arc` keeps the link up, and the
    /// registry hands the replacement straight back to it — at the settings
    /// that radio established, which is the documented rule for a shared
    /// board.
    fn release(&mut self) {
        self.rx = None;
        self.board = None;
        self.atu_command_reply = None;
        self.atu_operation = None;
        self.atu_operation_started_at = None;
        self.atu_saw_rf_request = false;
        self.atu_rf_requested = false;
    }

    fn reports_atu_operation_state(&self) -> bool {
        true
    }

    fn atu(&self) -> Option<sdroxide_types::AtuState> {
        self.atu_state
    }

    fn atu_tune(&mut self) -> Result<()> {
        self.queue_atu_command(AtuOperation::Tune)
    }

    fn atu_bypass(&mut self) -> Result<()> {
        self.queue_atu_command(AtuOperation::Bypass)
    }

    /// Hand on the radio's own PTT line — a foot switch, a mic button, or
    /// whatever is wired to the board's PTT input — so the engine keys on it
    /// exactly as it does on the on-screen button.
    ///
    /// Only changes are reported. A released stream answers `false`, which
    /// unkeys rather than leaving an over hanging on a line nobody is reading.
    fn poll_control(&mut self) -> Vec<ControlUpdate> {
        let previous_atu_request = self.atu_rf_requested;
        let previous_atu_operation = self.atu_operation.is_some();

        // ATU status must be polled even when the PTT line has not changed.
        self.poll_atu_status();

        let ptt = self.rx.as_ref().is_some_and(|rx| rx.radio_ptt());

        let mut updates = Vec::new();

        // Send RF permission and operation ownership together. A non-0xEE
        // status withdraws RF immediately, but only a terminal status releases
        // the operation interlock.
        let atu_operation_active = self.atu_operation.is_some();
        if previous_atu_request != self.atu_rf_requested
            || previous_atu_operation != atu_operation_active
        {
            updates.push(ControlUpdate::AtuState {
                rf_requested: self.atu_rf_requested,
                operation_active: atu_operation_active,
            });
        }

        if ptt != self.ptt {
            self.ptt = ptt;
            updates.push(ControlUpdate::Ptt(ptt));
        }

        updates
    }

    /// Load the transmit frequency while receiving, so an HL2IOBoard on the
    /// accessory bus can switch an amplifier, transverter or loop antenna to
    /// the right band before the operator keys.
    fn set_tx_freq_hz(&mut self, hz: f64) {
        if let Some(rx) = self.rx.as_ref() {
            rx.set_tx_freq(sdroxide_types::HpsdrConfig::apply_ppm(hz, self.ppm));
        }
    }

    fn tx_begin(&mut self, center_hz: f64, _rate: f64) -> Result<f64> {
        // Where the feedback will be, relative to the receiver — see
        // `pump_feedback`. The un-trimmed frequency on both sides: the ppm
        // correction is the same multiplier on each, so the difference the
        // loop needs is the same either way, and mixing the two would put a
        // few hertz of error into it.
        self.ps_tx_hz = center_hz;
        // A new over is a new alignment: the delay through the transmit FIFO,
        // the converters and the amplifier is constant *within* an over and
        // has no reason to be the same across a gap. The table itself is kept,
        // which is the point of having learned it.
        if let Some(ps) = self.puresignal.as_mut() {
            ps.unlock();
        }
        match self.rx.as_ref() {
            Some(rx) => {
                Ok(rx.tx_begin(sdroxide_types::HpsdrConfig::apply_ppm(center_hz, self.ppm)))
            }
            None => Ok(self.tx_rate),
        }
    }

    fn tx_write(&mut self, samples: &[Complex32]) -> Result<()> {
        if self.rx.is_none() {
            return Ok(());
        }
        // What the coupler heard of the *previous* blocks, before this one is
        // bent: the loop's own reference history is written by `predistort`
        // below, and feeding back against a reference that has not been
        // recorded yet would find nothing to align to.
        self.pump_feedback();
        // The predistorter needs to own the samples — it multiplies each by a
        // gain looked up from its table — and this one arrives as a shared
        // slice.
        let tx: &[Complex32] = match self.puresignal.as_mut() {
            Some(ps) => {
                self.ps_tx_iq.clear();
                self.ps_tx_iq.extend_from_slice(samples);
                ps.predistort(&mut self.ps_tx_iq);
                &self.ps_tx_iq
            }
            None => samples,
        };
        self.tx_scratch.clear();
        self.tx_scratch.reserve(tx.len() * 2);
        for s in tx {
            self.tx_scratch.push(s.re);
            self.tx_scratch.push(s.im);
        }
        let Some(rx) = self.rx.as_mut() else { return Ok(()) };
        rx.tx_write(&self.tx_scratch);
        Ok(())
    }

    fn tx_end(&mut self) -> Result<()> {
        if let Some(rx) = self.rx.as_ref() {
            rx.tx_end();
        }
        self.ps_tx_hz = 0.0;
        Ok(())
    }

    fn discard_pending_rx(&mut self) {
        if let Some(rx) = self.rx.as_mut() {
            rx.discard_pending_rx();
        }
    }

    /// The board's own MOX already covers this radio transmitting on its own
    /// DDC — the protocol threads watch it directly. This covers the other
    /// case: an HPSDR receiver lent to a different rig as a panadapter, where
    /// nothing on this connection is keyed and the ring still goes unread for
    /// somebody else's over. See [`IqSource::set_rx_paused`].
    fn set_rx_paused(&mut self, paused: bool) {
        if let Some(rx) = self.rx.as_ref() {
            rx.set_rx_paused(paused);
        }
    }

    /// See [`sdroxide_types::HpsdrConfig::tx_latency_ms`]: this board holds no
    /// transmit buffer of its own to widen, so raising this only widens the
    /// cushion the engine leaves before the board's TX ring on this side of
    /// the network.
    fn tx_pace_cushion_ms(&self) -> f64 {
        self.tx_latency_ms
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detected_io_board_offers_all_inputs_even_with_radio_selected() {
        for input in HpsdrIoRxInput::ALL {
            assert_eq!(io_input_antennas(Some(input), false), Some(&[][..]));
            assert_eq!(
                io_input_antennas(Some(input), true),
                Some(&HpsdrIoRxInput::ALL.map(|i| i.label())[..]),
            );
        }
        for present in [false, true] {
            assert_eq!(io_input_antennas(None, present), None);
        }
    }

    #[test]
    fn only_a_fresh_ee_status_during_tune_requests_rf() {
        assert!(atu_status_requests_rf(0xEE, Some(AtuOperation::Tune)));
        assert!(!atu_status_requests_rf(0xEE, Some(AtuOperation::Bypass)));
        assert!(!atu_status_requests_rf(0xEE, None));
        assert!(!atu_status_requests_rf(0x00, Some(AtuOperation::Tune)));
    }

    #[test]
    fn tuner_operation_deadline_expires_at_ten_seconds() {
        let started_at = Instant::now();
        assert!(!atu_operation_deadline_expired(
            started_at,
            started_at + Duration::from_millis(9_999),
        ));
        assert!(atu_operation_deadline_expired(started_at, started_at + TUNER_OPERATION_TIMEOUT,));
    }
}
