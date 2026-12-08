//! The AD9361/AD9363 front end, addressed through IIO attributes.
//!
//! Three IIO devices make up a Pluto. `ad9361-phy` is the transceiver itself —
//! local oscillators, sample rate, analog filter, gains, AGC mode, port
//! selection. `cf-ad9361-lpc` and `cf-ad9361-dds-core-lpc` are the receive and
//! transmit DMA buffers, which carry samples and nothing else.
//!
//! # Read the limits, do not assume them
//!
//! Every limit this backend reports to the UI is read off the device through an
//! `_available` attribute. That is not fastidiousness: the same firmware runs on
//! a stock AD9363 board (325 MHz–3.8 GHz) and on one unlocked to AD9364
//! (70 MHz–6 GHz), and the receive gain range moves with frequency. Hardcoding
//! either would mean half the Plutos in circulation refusing frequencies they
//! can reach, or accepting ones they cannot.
//!
//! Where a firmware publishes no `_available`, a fallback is used **and
//! recorded** in [`PlutoLimits::assumed`], which the source adapter surfaces
//! through `IqSource::open_status` — a limit that was guessed should say so
//! rather than look like a measurement.
//!
//! # The two channels called `voltage0`
//!
//! In IIO the AD9361's receive chain is `INPUT voltage0` and its transmit chain
//! `OUTPUT voltage0`. They share a name and several attribute names
//! (`hardwaregain`, `rf_bandwidth`, `sampling_frequency`) and are entirely
//! different things — receive `hardwaregain` is gain in dB, transmit
//! `hardwaregain` is *attenuation* expressed as negative dB.

use sdroxide_types::{PlutoDuplex, PlutoPtt};

use crate::context::{Context, Device, ScanFormat};
use crate::error::{Error, Result};
use crate::iiod::Connection;

/// The transceiver's control device.
pub const PHY: &str = "ad9361-phy";
/// The receive DMA buffer.
pub const RX_BUFFER: &str = "cf-ad9361-lpc";
/// The transmit DMA buffer.
pub const TX_BUFFER: &str = "cf-ad9361-dds-core-lpc";

/// First receive chain: `INPUT voltage0` on the phy.
const RX_CHAN: (bool, &str) = (false, "voltage0");
/// Second receive chain, where the firmware has one: `INPUT voltage1`.
const RX2_CHAN: (bool, &str) = (false, "voltage1");
/// Transmit chain: `OUTPUT voltage0` on the phy.
const TX_CHAN: (bool, &str) = (true, "voltage0");

/// The control channel for receive chain `chain` (0 or 1).
/// `-EOPNOTSUPP`, which is what the AD9361 driver answers to a write of a
/// register the part currently owns — the receive gain of a chain that is not
/// in manual gain control.
const EOPNOTSUPP: i64 = -95;
/// `-EINVAL`, which is what the same driver answers to a carrier frequency
/// outside the range the part it bound as is allowed — see [`reaches`].
const EINVAL: i64 = -22;

/// `hardwaregain` as the driver prints it — `"66.000000 dB"`, a trailing NUL
/// on some firmwares — to a number of decibels.
fn parse_gain_db(raw: &str) -> Option<f64> {
    raw.trim_matches(|c: char| c.is_whitespace() || c == '\0')
        .split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
}

fn rx_chan(chain: u8) -> (bool, &'static str) {
    if chain == 0 { RX_CHAN } else { RX2_CHAN }
}
/// Receive local oscillator.
const RX_LO: (bool, &str) = (true, "altvoltage0");
/// Transmit local oscillator.
const TX_LO: (bool, &str) = (true, "altvoltage1");

/// The device-tree property that picks the duplex: `1` for FDD, `0` for TDD. A
/// debug attribute, and one that does nothing until [`INITIALIZE`] is written.
const FDD_ENABLE: &str = "adi,frequency-division-duplex-mode-enable";
/// Writing `1` here re-runs the driver's whole setup from its (just modified)
/// copy of the device tree. Everything configured before it — sample rate,
/// filter, gains, local oscillators — goes back to the board's own defaults,
/// which is why the transmit-receive switching is set up before any of that
/// rather than after it.
const INITIALIZE: &str = "initialize";
/// The properties that give GPO0 and GPO1 to an external LNA instead. Cleared
/// when the PTT pair *is* GPO0/GPO1, because one pin cannot do both jobs —
/// which is the reason [`PlutoPtt::Gpo23`] exists.
const ELNA_GPO: [&str; 2] =
    ["adi,elna-rx1-gpo0-control-enable", "adi,elna-rx2-gpo1-control-enable"];
/// How many general-purpose output pins an AD9361 has.
const GPO_PINS: u8 = 4;
/// The four slave bits this backend ever sets — one per pin, in the direction
/// [`PlutoPtt`] gives it. Finding one of them set on a board that is not in FDD
/// is how a session's own leftovers are told apart from a board somebody put in
/// TDD for reasons of their own.
const PTT_SLAVE_ATTRS: [&str; 4] = [
    "adi,gpo0-slave-rx-enable",
    "adi,gpo1-slave-tx-enable",
    "adi,gpo2-slave-rx-enable",
    "adi,gpo3-slave-tx-enable",
];
/// The device-tree properties that hand the state machine to the part's
/// ENABLE/TXNRX pins — to whatever is wired to them — instead of SPI. An
/// `ensm_mode` write takes that control back, so a board with either set is
/// never written to by [`Phy::ensure_receiving`].
const ENSM_PIN_ATTRS: [&str; 2] = [
    "adi,ensm-enable-txnrx-control-enable",
    "adi,frequency-division-duplex-independent-mode-enable",
];

/// AD9363 tuning range, the conservative fallback when the device publishes no
/// `frequency_available`.
const AD9363_LO_HZ: (f64, f64) = (325_000_000.0, 3_800_000_000.0);
/// AD9364 tuning range — what an unlocked Pluto reaches.
const AD9364_LO_HZ: (f64, f64) = (70_000_000.0, 6_000_000_000.0);
/// AD9361 sample-rate range. The floor is the internal FIR decimator's output;
/// the ceiling is the part's, not the link's — see `PlutoConfig::SAMPLE_RATES`
/// for what a USB Ethernet gadget can actually carry.
const RATE_HZ: (f64, f64) = (521_000.0, 61_440_000.0);
/// The lowest rate an AD9361 reaches with its FIR bypassed: the ADC's 25 MHz
/// floor over the ×12 of the half-band chain behind it. Anything slower needs
/// the FIR decimating by four, see [`Phy::load_decimating_fir`].
const NO_FIR_FLOOR_HZ: f64 = 25_000_000.0 / 12.0;
/// Taps in the FIR [`Phy::load_decimating_fir`] loads — the most the part takes,
/// and what libad9361 loads for the same job.
const FIR_TAPS: usize = 128;
/// …and its decimation (receive) and interpolation (transmit).
const FIR_DECIMATION: u32 = 4;
/// The FIR's -6 dB point as a fraction of its input rate: just under the
/// Nyquist of its output (1/8), so the band the operator asked for is flat to
/// about 90% of the way to the edge.
const FIR_CUTOFF: f64 = 0.1245;
/// Kaiser window shape: about 65 dB of stopband from 128 taps.
const FIR_KAISER_BETA: f64 = 5.65;
/// Rate parked on while the FIR is swapped: inside what the part takes with or
/// without a FIR, and slow enough for 128 taps (see `load_decimating_fir`).
const FIR_SWAP_RATE_HZ: i64 = 3_000_000;
/// The phy channel holding the switch for both FIRs at once
/// (`in_out_voltage_filter_fir_en`).
const FIR_EN_CHAN: (bool, &str) = (false, "out");
/// AD9361 analog filter range.
const BANDWIDTH_HZ: (f64, f64) = (200_000.0, 56_000_000.0);
/// Receive gain, dB: (min, max, step).
const RX_GAIN_DB: (f64, f64, f64) = (0.0, 71.0, 1.0);
/// Transmit attenuation expressed as gain, dB: (min, max, step).
const TX_GAIN_DB: (f64, f64, f64) = (-89.75, 0.0, 0.25);

/// What the device says it can do.
#[derive(Debug, Clone)]
pub struct PlutoLimits {
    pub rx_lo_hz: (f64, f64),
    pub tx_lo_hz: (f64, f64),
    pub sample_rate_hz: (f64, f64),
    pub rf_bandwidth_hz: (f64, f64),
    /// (min, max, step)
    pub rx_gain_db: (f64, f64, f64),
    /// (min, max, step), as gain — so the numbers are negative.
    pub tx_gain_db: (f64, f64, f64),
    pub rx_ports: Vec<String>,
    pub tx_ports: Vec<String>,
    pub agc_modes: Vec<String>,
    /// Limits that came from the fallback table rather than the device, named
    /// so the operator can be told which figures are guesses.
    pub assumed: Vec<String>,
}

impl PlutoLimits {
    /// The fallback set, before anything has been read.
    fn fallback(ad9364: bool) -> PlutoLimits {
        let lo = if ad9364 { AD9364_LO_HZ } else { AD9363_LO_HZ };
        PlutoLimits {
            rx_lo_hz: lo,
            tx_lo_hz: lo,
            sample_rate_hz: RATE_HZ,
            rf_bandwidth_hz: BANDWIDTH_HZ,
            rx_gain_db: RX_GAIN_DB,
            tx_gain_db: TX_GAIN_DB,
            rx_ports: Vec::new(),
            tx_ports: Vec::new(),
            agc_modes: vec![
                "manual".into(),
                "slow_attack".into(),
                "fast_attack".into(),
                "hybrid".into(),
            ],
            assumed: Vec::new(),
        }
    }

    /// A sentence for `IqSource::open_status`, or `None` when everything came
    /// from the device.
    pub fn assumption_notice(&self) -> Option<String> {
        if self.assumed.is_empty() {
            return None;
        }
        Some(format!(
            "PlutoSDR: this firmware does not publish {} — sdroxide is assuming the \
             standard AD936x figures, which may not match your board",
            self.assumed.join(", ")
        ))
    }
}

/// Everything resolved once at open time: the wire ids of the devices and
/// channels, the sample layouts, and the device's own limits.
#[derive(Debug, Clone)]
pub struct Phy {
    pub phy_id: String,
    pub rx_buffer_id: String,
    pub tx_buffer_id: String,
    /// Wire layouts of the receive buffer's usable scan elements, in scan
    /// order — I then Q per chain, so a stock Pluto has two entries and a
    /// 2R2T firmware four. How many are actually enabled is decided per
    /// session ([`Phy::rx_pairs_available`] is the ceiling); the receive
    /// thread opens the buffer with the first `pairs × 2` of these.
    pub rx_scan: Vec<ScanFormat>,
    /// … and the transmit buffer's first I/Q pair. Transmit stays on the
    /// first chain whatever the receive side does.
    pub tx_scan: Vec<ScanFormat>,
    /// Whether the phy exposes the second receive chain's control channel
    /// (`in_voltage1` with a gain register). Streaming the second pair works
    /// without it; per-chain gain/port control does not.
    pub rx2_control: bool,
    /// DDS tone channels on the transmit buffer, which have to be silenced
    /// before DMA transmit will be heard.
    pub dds_channels: Vec<String>,
    /// The phy's debug attributes — the driver's copy of the device tree
    /// (`adi,…`) and the `initialize` trigger. Kept so the transmit-receive
    /// switching in [`Phy::setup_tr_switching`] can look before it writes: a
    /// firmware that publishes none is a board this cannot be done on, which
    /// is worth saying plainly rather than as four rejected writes.
    pub debug_attrs: Vec<String>,
    /// Whether the phy takes a FIR (`filter_fir_config` and the switch that
    /// enables it), which is what rates under [`NO_FIR_FLOOR_HZ`] need.
    pub fir_loadable: bool,
    pub limits: PlutoLimits,
    pub model: String,
    pub firmware: String,
    pub serial: String,
}

/// What [`Phy::setup_tr_switching`] left the board in.
pub struct TrSwitching {
    /// The part is in TDD: it does one direction at a time, and `ensm_mode`
    /// is now this driver's job at every key-up and key-down. False when
    /// nothing was asked for, and false when the board would not take it —
    /// either way nobody should be driving a state machine that is still in
    /// FDD.
    pub tdd: bool,
    /// What the operator should be told, if anything.
    pub warnings: Vec<String>,
}

impl Phy {
    /// Resolve the devices and read the limits. `addr` only decorates errors.
    pub fn probe(conn: &mut Connection, ctx: &Context, addr: &str) -> Result<Phy> {
        let phy = ctx.require(PHY, addr)?;
        let rx = ctx.require(RX_BUFFER, addr)?;
        let tx = ctx.require(TX_BUFFER, addr)?;

        // Receive keeps up to two chains' worth of scan elements; transmit
        // stays on the first pair whatever the firmware carries.
        let (rx_scan, rx_note) = iq_scan(RX_BUFFER, rx, 2)?;
        let (tx_scan, tx_note) = iq_scan(TX_BUFFER, tx, 1)?;
        for note in [&rx_note, &tx_note].into_iter().flatten() {
            tracing::info!("PlutoSDR: {note}");
            conn.note(note);
        }
        let rx2_control =
            phy.channel(RX2_CHAN.1, RX2_CHAN.0).is_some_and(|c| c.has_attr("hardwaregain"));
        let dds_channels: Vec<String> = tx
            .channels
            .iter()
            .filter(|c| c.output && c.scan.is_none() && c.has_attr("raw"))
            .map(|c| c.id.clone())
            .collect();

        let mut limits = PlutoLimits::fallback(ctx.is_ad9364());
        let phy_id = phy.id.clone();
        let fir_loadable = phy.has_attr("filter_fir_config")
            && phy
                .channel(FIR_EN_CHAN.1, FIR_EN_CHAN.0)
                .is_some_and(|c| c.has_attr("voltage_filter_fir_en"));

        // Each of these only issues a READ when the context says the attribute
        // is there — an -ENOENT per missing attribute would fill the trace with
        // noise on exactly the firmwares where the trace matters most.
        let mut missing = Vec::new();
        if let Some(r) = read_range(conn, &phy_id, phy, RX_LO, "frequency_available")? {
            limits.rx_lo_hz = (r.0, r.2);
            limits.tx_lo_hz = (r.0, r.2);
        } else {
            missing.push("a tuning range");
        }
        if let Some(r) = read_range(conn, &phy_id, phy, TX_LO, "frequency_available")? {
            limits.tx_lo_hz = (r.0, r.2);
        }
        // Not counted as an assumption worth telling the operator about: no
        // AD9361 driver publishes this, and the range is a property of the
        // silicon rather than of the board, so the fallback is simply the right
        // answer. Flagging it would put a warning on every Pluto ever made.
        if let Some(r) = read_range(conn, &phy_id, phy, RX_CHAN, "sampling_frequency_available")? {
            limits.sample_rate_hz = (r.0, r.2);
        }
        if let Some(r) = read_range(conn, &phy_id, phy, RX_CHAN, "rf_bandwidth_available")? {
            limits.rf_bandwidth_hz = (r.0, r.2);
        }
        if let Some(r) = read_range(conn, &phy_id, phy, RX_CHAN, "hardwaregain_available")? {
            limits.rx_gain_db = (r.0, r.2, r.1);
        } else {
            missing.push("a receive gain range");
        }
        if let Some(r) = read_range(conn, &phy_id, phy, TX_CHAN, "hardwaregain_available")? {
            limits.tx_gain_db = (r.0, r.2, r.1);
        } else {
            // Not an assumption worth a banner: 0 to −89.75 dB in 0.25 dB steps
            // is the AD936x's transmit attenuator on every board, from the
            // datasheet, not a figure a clone can change. Shown on every
            // connect it only taught the operator to ignore the banner (HDZ
            // 2026-12-04: „diese meldung bitte weg oder nur einmal“).
            tracing::debug!(
                "PlutoSDR: no transmit attenuation range published; using the AD936x's own \
                 0 to -89.75 dB"
            );
        }
        let rx_ports = read_list(conn, &phy_id, phy, RX_CHAN, "rf_port_select_available")?;
        limits.rx_ports = usable_ports(conn, &phy_id, phy, RX_CHAN, rx_ports)?;
        let tx_ports = read_list(conn, &phy_id, phy, TX_CHAN, "rf_port_select_available")?;
        limits.tx_ports = usable_ports(conn, &phy_id, phy, TX_CHAN, tx_ports)?;
        let modes = read_list(conn, &phy_id, phy, RX_CHAN, "gain_control_mode_available")?;
        if !modes.is_empty() {
            limits.agc_modes = modes;
        }
        // The tuning range is the one limit a board can be *modified* to
        // change, so it is settled by asking the synthesiser rather than by
        // reading a claim about it — see [`measure_lo_range`].
        match measure_lo_range(conn, &phy_id, limits.rx_lo_hz) {
            Ok(Some(measured)) => {
                if measured != limits.rx_lo_hz {
                    tracing::info!(
                        "PlutoSDR: the synthesiser tunes {:.3}–{:.3} MHz, not the \
                         {:.3}–{:.3} MHz this firmware advertises",
                        measured.0 / 1e6,
                        measured.1 / 1e6,
                        limits.rx_lo_hz.0 / 1e6,
                        limits.rx_lo_hz.1 / 1e6,
                    );
                }
                // The two synthesisers are halves of one part, and the
                // modification that moves one moves the other.
                limits.rx_lo_hz = measured;
                limits.tx_lo_hz = measured;
                // Measured, so no longer a guess whatever the firmware
                // published.
                missing.retain(|m| *m != "a tuning range");
            }
            Ok(None) => {}
            Err(e) => {
                // Not fatal: the advertised range still works, it is just not
                // confirmed. A board that cannot be talked to at all will fail
                // on the next attribute anyway.
                tracing::debug!("PlutoSDR: the tuning range could not be measured ({e})");
            }
        }
        limits.assumed = missing.into_iter().map(str::to_string).collect();

        tracing::info!(
            "PlutoSDR: {} firmware {} — RX LO {:.3}–{:.3} MHz, rate {:.0}–{:.0} ksps, \
             RX gain {:.1}–{:.1} dB, TX gain {:.2}–{:.2} dB",
            ctx.hw_model(),
            ctx.fw_version(),
            limits.rx_lo_hz.0 / 1e6,
            limits.rx_lo_hz.1 / 1e6,
            limits.sample_rate_hz.0 / 1e3,
            limits.sample_rate_hz.1 / 1e3,
            limits.rx_gain_db.0,
            limits.rx_gain_db.1,
            limits.tx_gain_db.0,
            limits.tx_gain_db.1,
        );
        if let Some(notice) = limits.assumption_notice() {
            tracing::warn!("{notice}");
        }

        Ok(Phy {
            phy_id,
            rx_buffer_id: rx.id.clone(),
            tx_buffer_id: tx.id.clone(),
            rx_scan,
            tx_scan,
            rx2_control,
            dds_channels,
            debug_attrs: phy.debug_attrs.clone(),
            fir_loadable,
            limits,
            model: ctx.hw_model().to_string(),
            firmware: ctx.fw_version().to_string(),
            serial: ctx.hw_serial().to_string(),
        })
    }

    /// How many receive chains this firmware can stream: the I/Q pairs its
    /// buffer carries (a stock Pluto 1, a 2R2T build 2).
    pub fn rx_pairs_available(&self) -> usize {
        self.rx_scan.len() / 2
    }

    /// Bytes one sample *set* occupies on the receive buffer when `pairs`
    /// chains are enabled.
    pub fn rx_sample_bytes(&self, pairs: usize) -> usize {
        self.rx_scan[..pairs * 2].iter().map(|f| f.bytes()).sum()
    }

    /// … and on the transmit buffer.
    pub fn tx_sample_bytes(&self) -> usize {
        self.tx_scan.iter().map(|f| f.bytes()).sum()
    }

    // ---- control --------------------------------------------------------

    /// Set the receive sample rate, returning what the hardware settled on.
    ///
    /// On the AD9361 the receive and transmit paths hang off the same clock
    /// tree, so this moves both; the transmit rate is read back rather than
    /// assumed.
    pub fn set_sample_rate(&self, conn: &mut Connection, hz: f64) -> Result<f64> {
        let (mut min, max) = self.limits.sample_rate_hz;
        // A floor above the rate asked for is a FIR that is off or decimating
        // too little — left that way by whatever used the board last (SDRangel
        // loads its own, non-decimating one and switches it off, which puts
        // the floor at 2.083 Msps). Load one that decimates rather than settle
        // for a rate nobody asked for.
        if hz < min && self.fir_loadable {
            match self.load_decimating_fir(conn) {
                Ok(()) => {
                    let text = conn.read_attr(
                        &self.phy_id,
                        Some(RX_CHAN),
                        "sampling_frequency_available",
                    )?;
                    min = parse_range(&text).map_or(RATE_HZ.0, |r| r.0);
                    tracing::info!(
                        "PlutoSDR: loaded a decimate-by-{FIR_DECIMATION} FIR for {:.3} Msps; the floor is now {:.3} Msps",
                        hz / 1e6,
                        min / 1e6
                    );
                }
                Err(e) => tracing::warn!("PlutoSDR: could not load a decimating FIR ({e})"),
            }
        }
        let want = hz.clamp(min, max).round() as i64;
        self.write_on_a_floor(conn, RX_CHAN, "sampling_frequency", want, min)?;
        self.sample_rate(conn)
    }

    /// Load [`decimating_fir`] into both of the part's FIRs and switch them on,
    /// in the order libad9361's `ad9361_set_bb_rate` uses.
    ///
    /// The driver refuses to change a FIR while it is enabled, and refuses to
    /// enable one whose taps the clock tree is too fast for — the transmit FIR
    /// gets 16 taps per DAC clock of each sample. So the rate is parked on
    /// [`FIR_SWAP_RATE_HZ`] whenever the current one would not survive the
    /// switch, and the caller sets the real rate afterwards.
    fn load_decimating_fir(&self, conn: &mut Connection) -> Result<()> {
        let enabled = conn
            .read_attr(&self.phy_id, Some(FIR_EN_CHAN), "voltage_filter_fir_en")
            .is_ok_and(|v| v.trim() == "1");
        if enabled {
            if self.sample_rate(conn)? <= NO_FIR_FLOOR_HZ {
                conn.write_attr(
                    &self.phy_id,
                    Some(RX_CHAN),
                    "sampling_frequency",
                    &FIR_SWAP_RATE_HZ.to_string(),
                )?;
            }
            conn.write_attr(&self.phy_id, Some(FIR_EN_CHAN), "voltage_filter_fir_en", "0")?;
        }
        conn.write_attr(
            &self.phy_id,
            None,
            "filter_fir_config",
            &fir_config_text(&decimating_fir()),
        )?;
        let rates = conn.read_attr(&self.phy_id, None, "tx_path_rates")?;
        let taps_allowed = parse_tx_path_rates(&rates)
            .map(|(dac, txsamp)| (dac / txsamp).floor() as usize * 16)
            .ok_or_else(|| Error::Msg(format!("tx_path_rates answered {rates:?}")))?;
        if taps_allowed < FIR_TAPS {
            conn.write_attr(
                &self.phy_id,
                Some(RX_CHAN),
                "sampling_frequency",
                &FIR_SWAP_RATE_HZ.to_string(),
            )?;
        }
        conn.write_attr(&self.phy_id, Some(FIR_EN_CHAN), "voltage_filter_fir_en", "1")
    }

    /// Write an integer attribute that may be sitting exactly on the floor the
    /// device published, retrying one step up when the device then rejects its
    /// own stated minimum as out of range.
    ///
    /// IIO prints an `_available` range through integer division, so a floor
    /// that is really a fraction arrives a hair low — and the driver that
    /// printed it still enforces the true value. An AD9361 with its FIR
    /// bypassed publishes `[2083333 1 61440000]` for a real minimum of
    /// 25 MHz / 12 = 2083333.33: its clock-chain solver accepts a rate only if
    /// `rate × 12` clears the ADC's 25 MHz floor, and 2083333 × 12 is four
    /// hertz short. So a stock Pluto refuses the rate it just asked for, and
    /// every sdroxide sample rate at or below 2.083 Msps — which was all three
    /// of the lowest offered, including the default — died here with EINVAL
    /// before a single buffer was opened.
    ///
    /// One retry is enough and no more is justified: truncation cannot lose as
    /// much as a whole unit, so the next integer up is necessarily inside the
    /// real range. It is only ever attempted when the value *is* the published
    /// floor and the device called it invalid.
    fn write_on_a_floor(
        &self,
        conn: &mut Connection,
        chan: (bool, &str),
        attr: &str,
        value: i64,
        floor: f64,
    ) -> Result<()> {
        /// The errno a driver answers when a value is outside what it accepts.
        const EINVAL: i64 = -22;
        let attempt = conn.write_attr(&self.phy_id, Some(chan), attr, &value.to_string());
        // Only the floor itself is a candidate: anywhere else in the range an
        // EINVAL means what it says.
        let on_the_floor = (value as f64 - floor).abs() < 1.0;
        match attempt {
            Err(Error::Remote { code: EINVAL, .. }) if on_the_floor => {
                tracing::info!(
                    "PlutoSDR: {attr} {value} was refused as out of range even though the \
                     device published it as the minimum — its true floor is a fraction above \
                     that, so trying {}",
                    value + 1
                );
                conn.write_attr(&self.phy_id, Some(chan), attr, &(value + 1).to_string())
            }
            other => other,
        }
    }

    pub fn sample_rate(&self, conn: &mut Connection) -> Result<f64> {
        read_f64(conn, &self.phy_id, RX_CHAN, "sampling_frequency")
    }

    /// The transmit chain's rate. Normally identical to the receive one — both
    /// hang off the same clock tree — but read rather than assumed, because the
    /// engine sizes its transmit interpolator from this number and a wrong one
    /// puts the signal on the wrong frequency.
    pub fn tx_sample_rate(&self, conn: &mut Connection) -> Result<f64> {
        read_f64(conn, &self.phy_id, TX_CHAN, "sampling_frequency")
    }

    /// Set the analog filter bandwidth on both chains, returning the receive
    /// side's actual value.
    ///
    /// This is load-bearing for more than selectivity: the engine parks the LO
    /// a quarter of a span away from the VFO to keep the signal off a zero-IF
    /// part's DC spike, and that offset is abandoned if the analog filter is
    /// too narrow to pass it. Leaving the AD9361's default here is what makes
    /// the offset silently do nothing.
    pub fn set_bandwidth(&self, conn: &mut Connection, hz: f64) -> Result<f64> {
        let hz = hz.clamp(self.limits.rf_bandwidth_hz.0, self.limits.rf_bandwidth_hz.1);
        let value = format!("{}", hz.round() as i64);
        conn.write_attr(&self.phy_id, Some(RX_CHAN), "rf_bandwidth", &value)?;
        // The transmit filter is a separate register; a failure there must not
        // stop receive from coming up.
        if let Err(e) = conn.write_attr(&self.phy_id, Some(TX_CHAN), "rf_bandwidth", &value) {
            tracing::warn!("PlutoSDR: could not set the transmit filter bandwidth: {e}");
        }
        read_f64(conn, &self.phy_id, RX_CHAN, "rf_bandwidth")
    }

    pub fn set_rx_lo(&self, conn: &mut Connection, hz: f64) -> Result<()> {
        let hz = hz.clamp(self.limits.rx_lo_hz.0, self.limits.rx_lo_hz.1);
        conn.write_attr(&self.phy_id, Some(RX_LO), "frequency", &format!("{}", hz.round() as i64))
    }

    pub fn set_tx_lo(&self, conn: &mut Connection, hz: f64) -> Result<()> {
        let hz = hz.clamp(self.limits.tx_lo_hz.0, self.limits.tx_lo_hz.1);
        conn.write_attr(&self.phy_id, Some(TX_LO), "frequency", &format!("{}", hz.round() as i64))
    }

    /// Power the receive synthesiser up or down. Another program may have left
    /// it off — SoapyPlutoSDR powers it down when it closes — and a receiver on
    /// a powered-down LO streams nothing but noise.
    pub fn set_rx_lo_powered(&self, conn: &mut Connection, on: bool) -> Result<()> {
        conn.write_attr(&self.phy_id, Some(RX_LO), "powerdown", if on { "0" } else { "1" })
    }

    /// Power the transmit synthesiser up or down. In FDD the transmit chain is
    /// live between overs, and the LO leaking through it is a carrier on the
    /// transmit frequency — on a QO-100 station, one inside the transponder.
    pub fn set_tx_lo_powered(&self, conn: &mut Connection, on: bool) -> Result<()> {
        conn.write_attr(&self.phy_id, Some(TX_LO), "powerdown", if on { "0" } else { "1" })
    }

    /// Where the transmit synthesiser actually is.
    ///
    /// A read, not a guess, and it costs one round trip: `key_up` uses it to
    /// decide whether this over needs the synthesiser moved at all, and moving
    /// it is the expensive half of keying an AD9361 (see that function). What
    /// the part reports is the frequency it *achieved*, which is quantised to
    /// the RF PLL's own step and so is not always the number that was written.
    pub fn tx_lo(&self, conn: &mut Connection) -> Result<f64> {
        let text = conn.read_attr(&self.phy_id, Some(TX_LO), "frequency")?;
        text.trim()
            .parse::<f64>()
            .map_err(|_| Error::Msg(format!("the transmit oscillator answered {text:?}")))
    }

    /// The one gain-control mode in which the operator, rather than the
    /// AD9361, owns the receive gain register.
    pub const MANUAL_AGC: &'static str = "manual";

    /// `manual`, `slow_attack`, `fast_attack` or `hybrid` for receive chain
    /// `chain`. An unknown mode is refused here rather than on the wire so the
    /// message names the modes the device actually offers; a chain the
    /// firmware has no control channel for is skipped with a note rather than
    /// refused — its stream still works, at whatever the AD9361 does.
    pub fn set_agc_mode(&self, conn: &mut Connection, chain: u8, mode: &str) -> Result<()> {
        if !self.limits.agc_modes.iter().any(|m| m == mode) {
            return Err(Error::Unsupported(format!(
                "this Pluto has no AGC mode {mode:?} — it offers {}",
                self.limits.agc_modes.join(", ")
            )));
        }
        if chain > 0 && !self.rx2_control {
            tracing::debug!("PlutoSDR: no control channel for receive chain {chain}; AGC held");
            return Ok(());
        }
        conn.write_attr(&self.phy_id, Some(rx_chan(chain)), "gain_control_mode", mode)
    }

    /// Receive gain in dB — **only writable while the gain-control mode is
    /// `manual`**, which is why `mode` is a parameter rather than something the
    /// caller is trusted to have checked.
    ///
    /// In any attack mode the AD9361 owns this register and the driver answers
    /// `-EOPNOTSUPP` (-95) rather than ignoring the write. Since the default
    /// AGC here is slow attack, sending it unconditionally aborted the open on
    /// every radio that had not been switched to manual — and the workaround,
    /// pinning the AGC to manual, left the receiver at a fixed 40 dB of an
    /// available 71 and looking deaf.
    ///
    /// Skipping is not the same as losing the value: the caller keeps it and
    /// replays it on the way back into manual (see `control_thread`).
    ///
    /// `mode` is what the *caller* believes the chain is in, and belief can be
    /// wrong: the AD9361 keeps a mode per chain, another program can move one,
    /// and a 2R2T firmware boots the second chain wherever its device tree left
    /// it rather than where the first one was put. So a write the driver
    /// refuses with `-EOPNOTSUPP` is answered by asserting the mode and trying
    /// once more, instead of leaving the operator with a slider that logs an
    /// errno and does nothing (issue #311).
    pub fn set_rx_gain(&self, conn: &mut Connection, chain: u8, mode: &str, db: f64) -> Result<()> {
        if mode != Phy::MANUAL_AGC {
            tracing::debug!(
                "PlutoSDR: holding the {db:.1} dB receive gain — the AGC is in {mode}, where \
                 the AD9361 owns that register"
            );
            return Ok(());
        }
        if chain > 0 && !self.rx2_control {
            tracing::debug!("PlutoSDR: no control channel for receive chain {chain}; gain held");
            return Ok(());
        }
        let db = db.clamp(self.limits.rx_gain_db.0, self.limits.rx_gain_db.1);
        match self.write_rx_gain(conn, chain, db) {
            Err(e) if e.remote_code() == Some(EOPNOTSUPP) => {
                tracing::debug!(
                    "PlutoSDR: receive chain {chain} would not take a gain, so it is not in \
                     {mode} after all — putting it there and trying again"
                );
                self.set_agc_mode(conn, chain, mode)?;
                self.write_rx_gain(conn, chain, db)
            }
            other => other,
        }
    }

    /// The receive gain the AD9361 is applying now, in dB — under an attack
    /// mode the AGC's own choice, which is what a meter has to take off the
    /// level it measures. `hardwaregain` reads back as `"66.000000 dB"`.
    pub fn rx_gain(&self, conn: &mut Connection, chain: u8) -> Result<f64> {
        let raw = conn.read_attr(&self.phy_id, Some(rx_chan(chain)), "hardwaregain")?;
        parse_gain_db(&raw).ok_or_else(|| {
            Error::Unsupported(format!("hardwaregain read back as {raw:?}, not a number"))
        })
    }

    fn write_rx_gain(&self, conn: &mut Connection, chain: u8, db: f64) -> Result<()> {
        conn.write_attr(&self.phy_id, Some(rx_chan(chain)), "hardwaregain", &format!("{db:.6}"))
    }

    /// Transmit gain in dB — negative, because on the AD9361 this is
    /// attenuation. `0` is full output and `-89.75` is as close to off as the
    /// part gets.
    pub fn set_tx_gain(&self, conn: &mut Connection, db: f64) -> Result<()> {
        let db = db.clamp(self.limits.tx_gain_db.0, self.limits.tx_gain_db.1);
        conn.write_attr(&self.phy_id, Some(TX_CHAN), "hardwaregain", &format!("{db:.6}"))
    }

    /// Put the transmitter at its quietest setting.
    ///
    /// Called before the source is handed to the engine, so that whatever the
    /// configuration says, a first key-up cannot emit unexpected power. The
    /// SoapySDR backend does the same thing for the same reason.
    pub fn silence_transmitter(&self, conn: &mut Connection) -> Result<()> {
        self.set_tx_gain(conn, self.limits.tx_gain_db.0)
    }

    pub fn set_rx_port(&self, conn: &mut Connection, chain: u8, port: &str) -> Result<()> {
        if chain > 0 && !self.rx2_control {
            tracing::debug!("PlutoSDR: no control channel for receive chain {chain}; port held");
            return Ok(());
        }
        conn.write_attr(&self.phy_id, Some(rx_chan(chain)), "rf_port_select", port)
    }

    pub fn set_tx_port(&self, conn: &mut Connection, port: &str) -> Result<()> {
        conn.write_attr(&self.phy_id, Some(TX_CHAN), "rf_port_select", port)
    }

    pub fn rx_port(&self, conn: &mut Connection) -> Result<String> {
        conn.read_attr(&self.phy_id, Some(RX_CHAN), "rf_port_select")
    }

    /// The AD9361's enable state machine's current *state* — `fdd`, `rx`,
    /// `tx`, `alert`, `sleep` and a few transient ones. A device-level
    /// attribute rather than a channel one.
    ///
    /// Despite the name, not the mode: the driver reads this back from the
    /// part's state register, and it never says `tdd`. A TDD board idles in
    /// `alert`, and so does an FDD board the driver has parked there — see
    /// [`Phy::ensure_receiving`]. For FDD-or-TDD ask [`Phy::is_fdd`].
    pub fn ensm_mode(&self, conn: &mut Connection) -> Result<String> {
        conn.read_attr(&self.phy_id, None, "ensm_mode")
    }

    /// Whether the part is in FDD (`Some(true)`) or TDD (`Some(false)`), or
    /// `None` when the firmware will not say.
    ///
    /// In FDD the part receives and transmits at once, each direction with its
    /// own synthesiser; in TDD it does one at a time and the receiver is dead
    /// for the length of an over whatever the link can carry.
    ///
    /// Read from `ensm_mode_available`, which the driver prints from the same
    /// flag the FDD device-tree property sets: FDD offers `fdd`, TDD offers
    /// `rx` and `tx` instead. The property itself is the fallback, on a
    /// firmware that publishes the debug attributes but not the list.
    pub fn is_fdd(&self, conn: &mut Connection) -> Option<bool> {
        match conn.read_attr(&self.phy_id, None, "ensm_mode_available") {
            Ok(list) => return Some(list.split_whitespace().any(|s| s == "fdd")),
            Err(e) => tracing::debug!("PlutoSDR: could not read ensm_mode_available: {e}"),
        }
        if !self.has_debug_attr(FDD_ENABLE) {
            return None;
        }
        conn.read_debug_attr(&self.phy_id, FDD_ENABLE).ok().map(|v| v.trim() == "1")
    }

    /// Make sure a part nobody here is driving in TDD is actually receiving —
    /// or, where that is not this backend's to fix, say that it is not.
    /// Answers the sentence for the operator, if there is one.
    ///
    /// # Why (issue #470)
    ///
    /// An FDD part receives in exactly one state, `fdd`. The AD9361 driver
    /// parks it in `alert` around its own calibrations — a bandwidth change,
    /// a transmit quadrature calibration — and afterwards restores whatever
    /// state it found. That is `alert` again if the part was already there,
    /// and nothing at all on the error paths of its bandwidth update, which
    /// return before the restore: one failed quadrature calibration leaves the
    /// part parked, and every later calibration faithfully puts it back there,
    /// session after session, until the board is rebooted. The synthesisers
    /// stay locked, every register still reads as configured, and the DMA
    /// keeps delivering: one sample word repeated, faster than the sample
    /// clock could produce it. #470's capture was exactly that — every sample
    /// (31, 1964), 3.57 Msps out of a part set to 2.083, with the part in
    /// `alert` before this client had written a thing. Which path put it there
    /// is not known.
    ///
    /// So an FDD part found in any other state is put back to `fdd`. This runs
    /// last in the open, after every write that calibrates, because any of
    /// them can be the one that parks it.
    ///
    /// # What it will not do
    ///
    /// - Write `fdd` to a part in TDD. The driver refuses it, but not before
    ///   forcing the part through `alert` and writing FORCE_TX_ON — which in
    ///   TDD is the transmit state. So the mode is read first, and a firmware
    ///   that will not say which mode it is in is not written to at all.
    /// - Take over a state machine that follows its enable pins
    ///   ([`ENSM_PIN_ATTRS`]): something wired to the board is driving it.
    /// - Drive somebody else's TDD. That is [`Phy::setup_tr_switching`]'s rule
    ///   and it stands; the operator is told the receiver is off, and why,
    ///   rather than left looking at a flat line.
    pub fn ensure_receiving(&self, conn: &mut Connection) -> Result<Option<String>> {
        let state = match self.ensm_mode(conn) {
            Ok(s) => s.trim().to_ascii_lowercase(),
            Err(e) => {
                tracing::debug!("PlutoSDR: could not read ensm_mode: {e}");
                return Ok(None);
            }
        };
        // `fdd_flush` and `rx_flush` are on their way into the state they name.
        if state.starts_with("fdd") || state.starts_with("rx") {
            return Ok(None);
        }
        let pin_driven = ENSM_PIN_ATTRS.into_iter().find(|attr| {
            self.has_debug_attr(attr)
                && conn.read_debug_attr(&self.phy_id, attr).is_ok_and(|v| v.trim() == "1")
        });
        let why = match (self.is_fdd(conn), pin_driven) {
            (Some(true), None) => {
                tracing::info!(
                    "PlutoSDR: this board is in FDD but its state machine is parked in {state}, \
                     where it receives nothing — putting it back in fdd"
                );
                match self.set_ensm_mode(conn, "fdd") {
                    Ok(()) => {}
                    Err(e @ Error::Remote { .. }) => {
                        tracing::debug!("PlutoSDR: ensm_mode = fdd was refused: {e}")
                    }
                    Err(e) => return Err(e),
                }
                match self.ensm_mode(conn) {
                    Ok(now) if now.trim().eq_ignore_ascii_case("fdd") => return Ok(None),
                    Ok(now) => format!(
                        "it is in FDD and was parked in {state}; it would not go back to fdd and \
                         is in {} — power-cycling the Pluto clears this",
                        now.trim()
                    ),
                    Err(e) => return Err(e),
                }
            }
            (Some(true), Some(attr)) => format!(
                "its state machine follows the part's enable pins ({attr}), so it is left to \
                 whatever is wired to them"
            ),
            (Some(false), _) => "it is in TDD and nothing here drives its state machine, \
                                 because the PlutoSDR settings say FDD. Choose TDD there to have \
                                 sdroxide drive it"
                .to_string(),
            (None, _) => "this firmware does not say whether it is in FDD or TDD, so it is left \
                          alone"
                .to_string(),
        };
        let msg = format!(
            "PlutoSDR: this board is not receiving — its state machine is in {state}: {why}"
        );
        tracing::warn!("{msg}");
        Ok(Some(msg))
    }

    /// Put the enable state machine into `mode` — `rx` or `tx` on a board this
    /// backend has put in TDD, `fdd` on an FDD board found anywhere else.
    ///
    /// In FDD this is written only to undo somebody else's `alert` (see
    /// [`Phy::ensure_receiving`]): `fdd` is the one state an FDD part works
    /// in. In TDD it is the control — the one that decides which direction is
    /// live, and with it which of the slaved GPO pins is high, which is to say
    /// whether the external amplifier is keyed. Never `fdd` to a TDD part: the
    /// driver keys the transmitter on its way to refusing it.
    pub fn set_ensm_mode(&self, conn: &mut Connection, mode: &str) -> Result<()> {
        conn.write_attr(&self.phy_id, None, "ensm_mode", mode)
    }

    pub fn has_debug_attr(&self, attr: &str) -> bool {
        self.debug_attrs.iter().any(|a| a == attr)
    }

    /// Put the part in the duplex `duplex` asks for and slave `ptt`'s pair of
    /// GPO pins to the receive and transmit enable lines, so an external power
    /// amplifier, LNA or transmit-receive switch follows the radio with no host
    /// software in the loop.
    ///
    /// # Why this is not just two attribute writes
    ///
    /// The `adi,…` properties are the driver's copy of the device tree, and
    /// writing one changes nothing until [`INITIALIZE`] re-runs the AD9361's
    /// whole setup from it — which also puts the sample rate, the filter, the
    /// gains and both oscillators back to the board's defaults. So this runs
    /// *first*, before the front end is configured, and everything after it
    /// lands on a part that has already been reinitialised.
    ///
    /// The GPO pins follow the ENSM's enable lines, and in FDD both of those
    /// are asserted for the whole session: a pin slaved to transmit would go
    /// high at open and stay there. That is why choosing a pair implies TDD
    /// rather than being refused alongside FDD — the operator asked for a
    /// keyed amplifier, and TDD is what keys it.
    ///
    /// A device that refuses one of these writes is not a failed open. The
    /// radio still works; its PTT pins do not, and the operator is told which.
    ///
    /// # Putting it back
    ///
    /// These properties live in the radio until it is rebooted, so turning the
    /// pins back off has to undo them — otherwise the board stays in TDD with
    /// nobody driving its state machine, which is a transmitter that does
    /// nothing and no way out but a power cycle. What is undone is exactly what
    /// this writes: a board found in TDD with one of [`PTT_SLAVE_ATTRS`] set is
    /// put back into FDD, and one in TDD with no pin slaved is somebody else's
    /// arrangement and is left alone.
    pub fn setup_tr_switching(
        &self,
        conn: &mut Connection,
        duplex: PlutoDuplex,
        ptt: PlutoPtt,
    ) -> Result<TrSwitching> {
        let mut out = TrSwitching { tdd: false, warnings: Vec::new() };
        let pins = ptt.pins();
        // The pins are what decides the duplex. They follow the enable lines,
        // and in FDD both of those are asserted for the whole session, so a
        // pair chosen alongside FDD would simply never move.
        let want_tdd = duplex == PlutoDuplex::Tdd || pins.is_some();
        if want_tdd && duplex == PlutoDuplex::Fdd {
            let msg = format!(
                "PlutoSDR: {} keys from the enable-state machine, which needs TDD — so \
                 the duplex setting of FDD is being overridden. Set the PTT pins to \
                 Off to run in FDD",
                ptt.label()
            );
            tracing::warn!("{msg}");
            out.warnings.push(msg);
        }
        if !want_tdd {
            // Nothing asked for — usually. Leave a board that is already in
            // FDD exactly as it booted: that is every Pluto that has never had
            // these settings opened, and reinitialising one unasked is not
            // this driver's business.
            //
            // The exception is a board this very feature left in TDD, which
            // an operator turning the PTT pins back off would otherwise be
            // stuck with: nothing here would drive its state machine, so its
            // transmitter would stay disabled and its receiver would run only
            // because the last session happened to leave it in `rx` — a radio
            // that appears broken with nothing on screen to explain it, and
            // no way out but power-cycling the Pluto. So the *specific*
            // configuration this writes is recognised and undone, and a board
            // in TDD for somebody else's reasons is still left alone.
            //
            // The mode, not the state machine's state: an FDD board can be
            // sitting in `alert` too, and reading that as TDD is how issue
            // #470's board was left not receiving. That one is
            // `ensure_receiving`'s, at the end of the open.
            match self.is_fdd(conn) {
                Some(false) => {
                    let mut slaved = Vec::new();
                    for attr in PTT_SLAVE_ATTRS {
                        if self.has_debug_attr(attr)
                            && conn
                                .read_debug_attr(&self.phy_id, attr)
                                .is_ok_and(|v| v.trim() == "1")
                        {
                            slaved.push(attr);
                        }
                    }
                    if slaved.is_empty() {
                        tracing::info!(
                            "PlutoSDR: this board is in TDD and no GPO pin is slaved to it — \
                             somebody put it there for their own reasons, so it is left that way"
                        );
                        return Ok(out);
                    }
                    let msg = format!(
                        "PlutoSDR: this board is in TDD with {} slaved to the radio — \
                         the transmit-receive switching from an earlier session. Putting \
                         it back into FDD and un-slaving the pins, because with the PTT \
                         pins off nothing here drives its state machine. Choose TDD in \
                         the PlutoSDR settings if you meant to keep it",
                        slaved.join(", ")
                    );
                    tracing::warn!("{msg}");
                    out.warnings.push(msg);
                }
                // In FDD, or a firmware that does not say: either way there is
                // nothing to undo and nothing to say.
                Some(true) | None => return Ok(out),
            }
        }
        for attr in [FDD_ENABLE, INITIALIZE] {
            if !self.has_debug_attr(attr) {
                let msg = format!(
                    "PlutoSDR: this firmware publishes no {attr}, so the transmit-receive \
                     switching cannot be set up — the GPO pins are left alone. It is \
                     the AD9361 driver's own device-tree property, so a board without \
                     it is running something other than a stock Pluto image"
                );
                tracing::warn!("{msg}");
                out.warnings.push(msg);
                return Ok(out);
            }
        }

        // The duplex first, then the pins, then the commit — the order the
        // AD9361 driver's own note gives, and the only one where `initialize`
        // sees all of it.
        let fdd_enable = if want_tdd { "0" } else { "1" };
        if !self.write_setup_attr(conn, FDD_ENABLE, fdd_enable, &mut out.warnings)? {
            return Ok(out);
        }
        for pin in 0..GPO_PINS {
            // Every pin is written, not just the chosen pair: a pair selected
            // in an earlier session is still slaved, and leaving it that way
            // would key two amplifiers.
            for (attr, want) in [
                (format!("adi,gpo{pin}-slave-rx-enable"), pins.is_some_and(|(rx, _)| rx == pin)),
                (format!("adi,gpo{pin}-slave-tx-enable"), pins.is_some_and(|(_, tx)| tx == pin)),
            ] {
                if !self.has_debug_attr(&attr) {
                    if want {
                        let msg = format!(
                            "PlutoSDR: this firmware publishes no {attr}, so GPO{pin} cannot \
                             be slaved to the radio — pick the other pair, or a \
                             firmware that offers it"
                        );
                        tracing::warn!("{msg}");
                        out.warnings.push(msg);
                    }
                    continue;
                }
                let value = if want { "1" } else { "0" };
                self.write_setup_attr(conn, &attr, value, &mut out.warnings)?;
            }
        }
        if pins == Some((0, 1)) {
            // Analog Devices' own note puts an external LNA on these two, so a
            // board wired that way has them claimed. PTT wins here because the
            // operator just asked for it; GPO2/GPO3 is the pair that leaves an
            // eLNA alone.
            for attr in ELNA_GPO {
                if self.has_debug_attr(attr) {
                    tracing::info!(
                        "PlutoSDR: clearing {attr} — GPO0/GPO1 are the PTT pair now, and a \
                         pin cannot drive an external LNA and a T/R switch at once"
                    );
                    self.write_setup_attr(conn, attr, "0", &mut out.warnings)?;
                }
            }
        }
        if !self.write_setup_attr(conn, INITIALIZE, "1", &mut out.warnings)? {
            return Ok(out);
        }
        // Read the duplex back rather than trusting the write. An accepted
        // write only means the driver stored the property; whether the part
        // came up in the duplex asked for is the question, and getting it
        // wrong the optimistic way is the worst of the outcomes — a radio
        // driving `ensm_mode` on a board still in FDD, where receive would
        // stop at the first key-up and never come back.
        match conn.read_debug_attr(&self.phy_id, FDD_ENABLE) {
            Ok(v) if v.trim() == fdd_enable => out.tdd = want_tdd,
            Ok(v) => {
                let msg = format!(
                    "PlutoSDR: the radio took {FDD_ENABLE} = {fdd_enable} and then read it \
                     back as {v:?} — so it is in the other duplex, the GPO pins will not \
                     follow the radio, and its state machine is being left alone"
                );
                tracing::warn!("{msg}");
                out.warnings.push(msg);
                return Ok(out);
            }
            // A firmware that will not read back what it just accepted is odd
            // but not a reason to refuse the setting the operator asked for.
            Err(e) => {
                tracing::debug!("PlutoSDR: could not read {FDD_ENABLE} back: {e}");
                out.tdd = want_tdd;
            }
        }
        if !want_tdd {
            // Restoring: `initialize` leaves the state machine wherever the
            // driver's setup puts it, and this backend does not drive it in
            // FDD — so the one write that says "and receive, please" is worth
            // making rather than assuming. Best-effort: a board that refuses
            // it will say so in the full-duplex check on the way past.
            if let Err(e) = self.set_ensm_mode(conn, "fdd") {
                tracing::debug!("PlutoSDR: could not put the state machine back to fdd: {e}");
            }
            return Ok(out);
        }
        match pins {
            Some((rx, tx)) => tracing::info!(
                "PlutoSDR: TDD, with GPO{rx} high on receive and GPO{tx} high on \
                 transmit — those pins are about 1.3 V at a few milliamps, enough \
                 for a transistor or an opto-isolator and not for a relay coil"
            ),
            None => tracing::info!("PlutoSDR: TDD, with no GPO pin slaved to the radio"),
        }
        Ok(out)
    }

    /// Write one setup attribute, answering whether it landed. A device that
    /// refuses the value becomes a warning for the operator; a socket that has
    /// gone is still an error, because nothing after it would work either.
    fn write_setup_attr(
        &self,
        conn: &mut Connection,
        attr: &str,
        value: &str,
        warnings: &mut Vec<String>,
    ) -> Result<bool> {
        match conn.write_debug_attr(&self.phy_id, attr, value) {
            Ok(()) => Ok(true),
            Err(e @ (Error::Remote { .. } | Error::Unsupported(_))) => {
                let msg = format!("PlutoSDR: the radio refused {attr} = {value} ({e})");
                tracing::warn!("{msg}");
                warnings.push(msg);
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    pub fn tx_port(&self, conn: &mut Connection) -> Result<String> {
        conn.read_attr(&self.phy_id, Some(TX_CHAN), "rf_port_select")
    }

    /// Silence the transmit DDS.
    ///
    /// The transmit path can be fed either by a DMA buffer or by four on-chip
    /// tone generators, and the tone generators win by default. Skip this and
    /// the Pluto transmits a carrier pair instead of the modulated signal —
    /// on frequency, at full power, and completely wrong.
    pub fn silence_dds(&self, conn: &mut Connection) -> Result<()> {
        for chan in &self.dds_channels {
            conn.write_attr(&self.tx_buffer_id, Some((true, chan)), "raw", "0")?;
        }
        if self.dds_channels.is_empty() {
            tracing::warn!(
                "PlutoSDR: {TX_BUFFER} published no DDS tone channels to silence — if \
                 transmit puts out a steady carrier instead of the modulation, this is why"
            );
        }
        Ok(())
    }
}

/// The scan elements a buffer may be opened with: up to `max_pairs` I/Q pairs
/// at contiguous scan indices from 0.
///
/// A stock Pluto's buffers carry exactly one pair. A 2R2T firmware — a
/// Pluto+, or any AD936x build with both chains compiled in — publishes four
/// elements, two chains' worth of I and Q; the receive side keeps both pairs
/// (each can serve a radio of its own) while transmit keeps only the first.
/// `OPEN`'s channel mask enables the first `pairs × 2` of what is returned
/// here, so every kept element must sit at the scan index its position says,
/// or the mask would enable something other than what is decoded. The second
/// value is a sentence for the session trace when elements beyond `max_pairs`
/// were left aside.
///
/// What cannot be accepted is a device with fewer than two elements — that
/// cannot carry complex baseband at all.
fn iq_scan(
    name: &str,
    dev: &Device,
    max_pairs: usize,
) -> Result<(Vec<ScanFormat>, Option<String>)> {
    let scans = dev.scan_channels();
    if scans.len() < 2 {
        return Err(Error::Unsupported(format!(
            "{name} has {} scan element(s), not the I and Q an I/Q stream needs",
            scans.len()
        )));
    }
    // Whole pairs only: a buffer with three elements keeps one pair.
    let keep = (scans.len() / 2 * 2).min(max_pairs * 2);
    for (pos, c) in scans[..keep].iter().enumerate() {
        let idx = c.scan.expect("scan_channels keeps only scan elements").0;
        if idx != pos as u32 {
            return Err(Error::Unsupported(format!(
                "{name}'s scan element {} sits at index {idx}, not {pos} — the channel \
                 mask this driver opens buffers with would not select it",
                c.id
            )));
        }
    }
    let note = (scans.len() > keep).then(|| {
        let kept: Vec<&str> = scans[..keep].iter().map(|c| c.id.as_str()).collect();
        let aside: Vec<&str> = scans[keep..].iter().map(|c| c.id.as_str()).collect();
        format!(
            "{name} has {} scan elements — a dual-channel (2R2T) firmware such as a \
             Pluto+. Keeping {} for this side and leaving {} aside",
            scans.len(),
            kept.join(", "),
            aside.join(", ")
        )
    });
    Ok((scans[..keep].iter().map(|c| c.scan.expect("checked above").1).collect(), note))
}

// ---- attribute helpers --------------------------------------------------

fn read_f64(conn: &mut Connection, dev: &str, chan: (bool, &str), attr: &str) -> Result<f64> {
    let text = conn.read_attr(dev, Some(chan), attr)?;
    // Values arrive as bare numbers, sometimes with a unit ("71.000000 dB").
    let head = text.split_whitespace().next().unwrap_or("");
    head.parse()
        .map_err(|_| Error::Msg(format!("{dev} {} {attr} answered {text:?}, not a number", chan.1)))
}

/// How close a synthesiser has to land to a frequency for the write to count as
/// accepted.
///
/// The RF PLL quantises, and a driver that dislikes a frequency may clamp it to
/// the nearest one it likes rather than refusing outright — so "did it move
/// there?" is the question, not "did the write return success?". One part in a
/// thousand is far wider than the PLL's own step and far narrower than the gap
/// between the two candidate limits.
const LO_TOLERANCE: f64 = 1e-3;

/// Settle what this board's synthesiser actually tunes, by asking it to go to
/// each end of the AD9364's range and seeing whether it arrives.
///
/// A stock Pluto carries an AD9363 held to 325 MHz–3.8 GHz, and the popular
/// "frequency expansion" modification does not touch the hardware at all: it
/// rewrites a u-boot variable so the kernel binds the part as an AD9364 and
/// lifts the check. The board's EEPROM still says AD9363A afterwards, and on a
/// good many firmwares so does `frequency_available` — so every claim this
/// backend could read is the *unmodified* answer, and an operator who paid for
/// 70 MHz–6 GHz gets 325 MHz–3.8 GHz with no explanation.
///
/// Trying it settles the question in two writes. The synthesiser is put back
/// where it was on the way out, and this runs before the buffers are opened, so
/// nothing is listening to the excursion.
///
/// Returns `None` when the current frequency could not be read — without it
/// there is nothing to restore, and moving an operator's LO without being able
/// to put it back is worse than not knowing. `Err` is reserved for the link
/// itself failing.
fn measure_lo_range(
    conn: &mut Connection,
    phy_id: &str,
    advertised: (f64, f64),
) -> Result<Option<(f64, f64)>> {
    // A firmware claiming to reach past the wider of the two parts knows
    // about something this table does not. Believe it, and leave its
    // synthesiser where it is.
    if advertised.0 < AD9364_LO_HZ.0 || advertised.1 > AD9364_LO_HZ.1 {
        return Ok(None);
    }
    let Ok(was) = read_f64(conn, phy_id, RX_LO, "frequency") else {
        return Ok(None);
    };
    let low = reaches(conn, phy_id, AD9364_LO_HZ.0)?;
    let high = reaches(conn, phy_id, AD9364_LO_HZ.1)?;
    // Put it back. Best-effort on purpose: the caller sets the dial as its
    // next act, so a synthesiser left on 6 GHz for a few milliseconds costs
    // nothing — and where it *cannot* go back (a board booted with its LO
    // outside the range just measured) that says nothing about the
    // measurement, which is already in hand.
    let restore = format!("{}", was.round() as i64);
    if let Err(e) = conn.write_attr(phy_id, Some(RX_LO), "frequency", &restore) {
        tracing::debug!("PlutoSDR: the receive LO could not be put back on {restore} Hz ({e})");
    }
    // Either end that could not be settled leaves that end as it was found.
    match (low, high) {
        (None, None) => Ok(None),
        (low, high) => Ok(Some((
            match low {
                Some(true) => AD9364_LO_HZ.0,
                Some(false) => AD9363_LO_HZ.0,
                None => advertised.0,
            },
            match high {
                Some(true) => AD9364_LO_HZ.1,
                Some(false) => AD9363_LO_HZ.1,
                None => advertised.1,
            },
        ))),
    }
}

/// Whether the receive synthesiser can be put on `hz`: `Some(true)` it went
/// there, `Some(false)` it would not, `None` the board said something that does
/// not answer the question.
///
/// The write is allowed to fail — a refusal *is* the answer — but only where
/// the refusal is about the frequency. `-EINVAL` is what the AD9361 driver
/// answers to a carrier outside the part's range and `-EOPNOTSUPP` what a
/// driver that does not take the write at all answers; anything else is a
/// synthesiser that is busy or wedged, and narrowing an operator's tuning range
/// on that evidence would be worse than admitting we do not know.
///
/// A driver may also clamp rather than refuse, so the frequency is read back:
/// "did it arrive?" is the question, never "did the write return success?".
fn reaches(conn: &mut Connection, phy_id: &str, hz: f64) -> Result<Option<bool>> {
    let value = format!("{}", hz.round() as i64);
    if let Err(e) = conn.write_attr(phy_id, Some(RX_LO), "frequency", &value) {
        return match e.remote_code() {
            Some(EINVAL) | Some(EOPNOTSUPP) => Ok(Some(false)),
            Some(_) => Ok(None),
            None => Err(e),
        };
    }
    let got = read_f64(conn, phy_id, RX_LO, "frequency")?;
    Ok(Some((got - hz).abs() <= hz * LO_TOLERANCE))
}

/// Read an IIO `[min step max]` range, or `None` when the device does not
/// publish that attribute at all.
fn read_range(
    conn: &mut Connection,
    dev_id: &str,
    dev: &crate::context::Device,
    chan: (bool, &str),
    attr: &str,
) -> Result<Option<(f64, f64, f64)>> {
    if !dev.channel(chan.1, chan.0).is_some_and(|c| c.has_attr(attr)) {
        return Ok(None);
    }
    let text = conn.read_attr(dev_id, Some(chan), attr)?;
    Ok(parse_range(&text))
}

/// A space-separated list attribute (`gain_control_mode_available`,
/// `rf_port_select_available`), or empty when absent.
fn read_list(
    conn: &mut Connection,
    dev_id: &str,
    dev: &crate::context::Device,
    chan: (bool, &str),
    attr: &str,
) -> Result<Vec<String>> {
    if !dev.channel(chan.1, chan.0).is_some_and(|c| c.has_attr(attr)) {
        return Ok(Vec::new());
    }
    let text = conn.read_attr(dev_id, Some(chan), attr)?;
    Ok(text.split_whitespace().map(str::to_string).collect())
}

/// The ports of `available` this board will actually switch to.
///
/// `rf_port_select_available` is the AD9361's whole multiplexer — nine
/// receive inputs and three transmit-monitor loopbacks — but a board wires one
/// or two of them, and a Pluto's device tree *locks* the selection
/// (`adi,rx-rf-port-input-select-lock-enable`), after which the driver answers
/// `-EINVAL` to every port but the one it booted on. Offering the whole list
/// put an ANT button on the panel that logged a refusal per click and moved
/// nothing (issue #314). So each candidate is tried once, here, before any
/// buffer is open, and the port the board was on is put back afterwards.
///
/// The transmit-monitor inputs are calibration loopbacks from the part's own
/// transmitter, not antennas, and are never offered.
fn usable_ports(
    conn: &mut Connection,
    dev_id: &str,
    dev: &crate::context::Device,
    chan: (bool, &str),
    available: Vec<String>,
) -> Result<Vec<String>> {
    let mut candidates: Vec<String> =
        available.into_iter().filter(|p| !p.starts_with("TX_MONITOR")).collect();
    if candidates.len() <= 1
        || !dev.channel(chan.1, chan.0).is_some_and(|c| c.has_attr("rf_port_select"))
    {
        return Ok(candidates);
    }
    let current = conn.read_attr(dev_id, Some(chan), "rf_port_select")?.trim().to_string();
    let mut refused = Vec::new();
    let mut moved = false;
    candidates.retain(|port| {
        if *port == current {
            return true;
        }
        match conn.write_attr(dev_id, Some(chan), "rf_port_select", port) {
            Ok(()) => {
                moved = true;
                true
            }
            Err(e) if e.remote_code() == Some(-22) => {
                refused.push(port.clone());
                false
            }
            // Anything else is not the board saying no to this port, so the
            // port stays on offer rather than being judged on a lost write.
            Err(e) => {
                tracing::debug!("PlutoSDR: could not try port {port} ({e}); still offering it");
                true
            }
        }
    });
    if moved && !current.is_empty() {
        conn.write_attr(dev_id, Some(chan), "rf_port_select", &current)?;
    }
    if !refused.is_empty() {
        tracing::info!(
            "PlutoSDR: the {} port is fixed by this board's device tree — it refused {}; \
             offering {}",
            if chan.0 { "transmit" } else { "receive" },
            refused.join(", "),
            candidates.join(", ")
        );
    }
    Ok(candidates)
}

/// A low-pass for the AD9361's FIRs decimating (receive) and interpolating
/// (transmit) by [`FIR_DECIMATION`]: a Kaiser-windowed sinc, symmetric, with
/// its taps summing to 2 × 32768.
///
/// That sum is libad9361's convention, and the gains in [`fir_config_text`]
/// are set for it: unity through the receive FIR with its -6 dB stage on, and
/// the same level out of the transmit one as the filter libad9361 loads, so a
/// Drive setting means the same power whichever program loaded the FIR.
fn decimating_fir() -> [i16; FIR_TAPS] {
    let mid = (FIR_TAPS - 1) as f64 / 2.0;
    let window_norm = bessel_i0(FIR_KAISER_BETA);
    let h: Vec<f64> = (0..FIR_TAPS)
        .map(|i| {
            let n = i as f64 - mid;
            let x = 2.0 * FIR_CUTOFF * n;
            let sinc = if x == 0.0 {
                1.0
            } else {
                (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
            };
            let r = n / mid;
            let window = bessel_i0(FIR_KAISER_BETA * (1.0 - r * r).max(0.0).sqrt()) / window_norm;
            2.0 * FIR_CUTOFF * sinc * window
        })
        .collect();
    let scale = 65536.0 / h.iter().sum::<f64>();
    std::array::from_fn(|i| (h[i] * scale).round() as i16)
}

/// The zeroth-order modified Bessel function of the first kind, which the
/// Kaiser window is made of. The series converges long before 50 terms for
/// any argument a window uses.
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    for k in 1..50 {
        term *= (x / (2.0 * k as f64)).powi(2);
        sum += term;
        if term < sum * 1e-17 {
            break;
        }
    }
    sum
}

/// The text `filter_fir_config` takes: a header per direction, then one
/// `rx,tx` line per tap.
fn fir_config_text(taps: &[i16]) -> String {
    let mut text = format!("RX 3 GAIN -6 DEC {FIR_DECIMATION}\nTX 3 GAIN 0 INT {FIR_DECIMATION}\n");
    for t in taps {
        text.push_str(&format!("{t},{t}\n"));
    }
    text.push('\n');
    text
}

/// The DAC clock and transmit sample rate out of `tx_path_rates`
/// (`BBPLL:… DAC:32000000 T2:… T1:… TF:… TXSAMP:1000000`).
fn parse_tx_path_rates(text: &str) -> Option<(f64, f64)> {
    let field = |name: &str| {
        text.split_whitespace()
            .find_map(|f| f.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|v| v.parse::<f64>().ok())
    };
    let (dac, txsamp) = (field("DAC")?, field("TXSAMP")?);
    (txsamp > 0.0).then_some((dac, txsamp))
}

/// Parse IIO's `[min step max]` range spelling into `(min, step, max)`.
///
/// The brackets are part of the value, and the fields are in that order — not
/// min/max/step, which is the natural reading and the wrong one.
fn parse_range(text: &str) -> Option<(f64, f64, f64)> {
    let inner = text.trim().trim_start_matches('[').trim_end_matches(']');
    let mut it = inner.split_whitespace();
    let min: f64 = it.next()?.parse().ok()?;
    let step: f64 = it.next()?.parse().ok()?;
    let max: f64 = it.next()?.parse().ok()?;
    if !min.is_finite() || !step.is_finite() || !max.is_finite() || max < min {
        return None;
    }
    Some((min, step, max))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `hardwaregain` as firmwares print it, with and without the NUL some
    /// leave on, and the gibberish a reading must not turn into a gain.
    #[test]
    fn hardwaregain_reads_back_as_decibels() {
        assert_eq!(parse_gain_db("66.000000 dB"), Some(66.0));
        assert_eq!(parse_gain_db("71.000000 dB\0"), Some(71.0));
        assert_eq!(parse_gain_db(" -1.000000 dB\n"), Some(-1.0));
        assert_eq!(parse_gain_db("dB"), None);
        assert_eq!(parse_gain_db(""), None);
        assert_eq!(parse_gain_db("NaN dB"), None);
    }

    /// |H(f)| of `taps` relative to DC, `f` in cycles per input sample.
    fn response_db(taps: &[i16], f: f64) -> f64 {
        let (mut re, mut im) = (0.0, 0.0);
        for (n, t) in taps.iter().enumerate() {
            let w = -2.0 * std::f64::consts::PI * f * n as f64;
            re += *t as f64 * w.cos();
            im += *t as f64 * w.sin();
        }
        let dc: f64 = taps.iter().map(|t| *t as f64).sum();
        20.0 * ((re * re + im * im).sqrt() / dc).log10()
    }

    #[test]
    fn the_decimating_fir_passes_the_band_and_stops_its_aliases() {
        let taps = decimating_fir();
        let sum: i64 = taps.iter().map(|t| *t as i64).sum();
        assert!((sum - 65536).abs() <= FIR_TAPS as i64 / 2, "taps sum to {sum}");
        assert!(taps.iter().eq(taps.iter().rev()), "linear phase needs symmetric taps");
        // Flat across 90% of the output band…
        for i in 0..=90 {
            let f = 0.125 * i as f64 / 100.0;
            assert!(response_db(&taps, f).abs() < 0.2, "{f}: {} dB", response_db(&taps, f));
        }
        // …and everything that folds back onto it after decimating by four
        // is at least 60 dB down.
        for i in 0..=350 {
            let f = 0.15 + 0.35 * i as f64 / 350.0;
            assert!(response_db(&taps, f) < -60.0, "{f}: {} dB", response_db(&taps, f));
        }
    }

    #[test]
    fn the_fir_config_text_has_a_header_and_a_line_per_tap() {
        let text = fir_config_text(&[1, -2, 3]);
        assert_eq!(text, "RX 3 GAIN -6 DEC 4\nTX 3 GAIN 0 INT 4\n1,1\n-2,-2\n3,3\n\n");
    }

    #[test]
    fn tx_path_rates_give_the_dac_clock_and_the_sample_rate() {
        let text = "BBPLL:1024000004 DAC:32000000 T2:16000000 T1:8000000 TF:4000000 TXSAMP:1000000";
        assert_eq!(parse_tx_path_rates(text), Some((32e6, 1e6)));
        assert_eq!(parse_tx_path_rates("BBPLL:1 DAC:2 TXSAMP:0"), None);
        assert_eq!(parse_tx_path_rates(""), None);
    }
    use crate::context::Channel;

    /// A capture/DMA buffer device whose scan elements sit at `indices`.
    fn buffer(indices: &[u32]) -> Device {
        Device {
            id: "iio:device4".into(),
            name: "cf-ad9361-lpc".into(),
            attrs: Vec::new(),
            debug_attrs: Vec::new(),
            channels: indices
                .iter()
                .map(|&i| Channel {
                    id: format!("voltage{i}"),
                    name: None,
                    output: false,
                    attrs: Vec::new(),
                    scan: Some((i, ScanFormat::parse("le:s12/16>>0").expect("format"))),
                })
                .collect(),
        }
    }

    #[test]
    fn a_stock_pluto_buffer_is_its_own_iq_pair() {
        let (scan, note) = iq_scan("cf-ad9361-lpc", &buffer(&[0, 1]), 2).expect("pair");
        assert_eq!(scan.len(), 2);
        assert!(note.is_none(), "a stock buffer needs no explaining: {note:?}");
    }

    /// A Pluto+ runs 2R2T firmware: four scan elements, two chains' worth of
    /// I/Q. The receive side keeps both pairs — each can serve a radio of its
    /// own — so nothing is left aside and nothing needs explaining.
    #[test]
    fn a_2r2t_receive_buffer_keeps_both_pairs() {
        let (scan, note) = iq_scan("cf-ad9361-lpc", &buffer(&[0, 1, 2, 3]), 2).expect("pairs");
        assert_eq!(scan.len(), 4);
        assert!(note.is_none(), "both pairs kept, nothing to note: {note:?}");
    }

    /// The transmit side stays on the first chain, so a 2R2T transmit buffer
    /// keeps one pair and says what it left aside.
    #[test]
    fn a_2r2t_transmit_buffer_keeps_the_first_pair_and_notes_the_rest() {
        let (scan, note) =
            iq_scan("cf-ad9361-dds-core-lpc", &buffer(&[0, 1, 2, 3]), 1).expect("pair");
        assert_eq!(scan.len(), 2);
        let note = note.expect("a pair left aside is worth a line in the report");
        assert!(note.contains("4 scan elements"), "{note}");
        assert!(note.contains("voltage0, voltage1"), "{note}");
        assert!(note.contains("voltage2, voltage3"), "{note}");
    }

    #[test]
    fn too_few_scan_elements_are_refused() {
        let err = iq_scan("cf-ad9361-lpc", &buffer(&[0]), 2).expect_err("one element");
        assert!(err.to_string().contains("1 scan element"), "{err}");
    }

    /// The mask `open_buffer` sends is literally the low bits; a device whose
    /// pairs sit elsewhere would stream elements we would mis-decode.
    #[test]
    fn a_pair_off_indices_zero_and_one_is_refused() {
        let err = iq_scan("cf-ad9361-lpc", &buffer(&[2, 3]), 2).expect_err("wrong indices");
        assert!(err.to_string().contains("index 2"), "{err}");
    }

    #[test]
    fn ranges_are_min_step_max_in_that_order() {
        // An AD9364-unlocked Pluto's tuning range.
        assert_eq!(parse_range("[70000000 1 6000000000]"), Some((70e6, 1.0, 6e9)));
        // Transmit attenuation, as gain.
        let (min, step, max) = parse_range("[-89.750000 0.250000 0.000000]").expect("tx range");
        assert_eq!((min, step, max), (-89.75, 0.25, 0.0));
        // Whitespace and missing brackets are both survivable.
        assert_eq!(parse_range(" 0 1 71 "), Some((0.0, 1.0, 71.0)));
        assert_eq!(parse_range("[0 1 71]"), Some((0.0, 1.0, 71.0)));
        // Anything else is "the device did not say", not a panic.
        assert_eq!(parse_range(""), None);
        assert_eq!(parse_range("[0 1]"), None);
        assert_eq!(parse_range("slow_attack fast_attack"), None);
        // A backwards range is a firmware bug, not a limit to obey.
        assert_eq!(parse_range("[100 1 10]"), None);
    }

    #[test]
    fn the_fallback_follows_the_part_the_model_string_names() {
        assert_eq!(PlutoLimits::fallback(false).rx_lo_hz, AD9363_LO_HZ);
        assert_eq!(PlutoLimits::fallback(true).rx_lo_hz, AD9364_LO_HZ);
    }

    /// A guessed limit has to announce itself: the operator otherwise reads
    /// "325–3800 MHz" as something the radio said about itself.
    #[test]
    fn assumed_limits_produce_a_notice_and_known_ones_do_not() {
        let mut l = PlutoLimits::fallback(false);
        assert!(l.assumption_notice().is_none());
        l.assumed = vec!["a tuning range".into()];
        let notice = l.assumption_notice().expect("notice");
        assert!(notice.contains("a tuning range"), "{notice}");
        assert!(notice.contains("assuming"), "{notice}");
    }
}
