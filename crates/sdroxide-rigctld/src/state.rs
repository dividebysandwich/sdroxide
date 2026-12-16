//! The slice of radio state rigctld clients can see, plus the Hamlib mode
//! vocabulary it is reported in.

use sdroxide_types::{
    AgcMode, Band, CwPeak, MAX_DECIMATION, Mode, NrEngine, NrLevel, NrStrength, SQUELCH_CLOSED_DB,
    SQUELCH_OPEN_DB, Vfo,
};

/// What the protocol layer needs to answer a query. Refreshed by the engine on
/// every state change; client threads only ever read it.
#[derive(Debug, Clone, PartialEq)]
pub struct RigState {
    pub vfo_a_hz: f64,
    pub vfo_b_hz: f64,
    pub active_vfo: Vfo,
    pub split: bool,
    pub mode: Mode,
    /// Passband edges in Hz relative to the carrier.
    pub filter_lo: f32,
    pub filter_hi: f32,
    pub ptt: bool,
    pub tune: bool,
    pub rit_hz: i32,
    pub xit_hz: i32,
    /// 0.0..=1.0, reported as Hamlib's `RFPOWER`.
    pub drive: f32,
    /// 0.0..=1.0, reported as Hamlib's `AF`.
    pub volume: f32,
    /// 0.0..=1.0, reported as Hamlib's `MICGAIN`.
    pub mic_gain: f32,
    /// Current band, so `vfo_op BAND_UP`/`BAND_DOWN` know where to step from.
    pub band: Band,
    pub muted: bool,
    /// Signal strength in dBm, reported as Hamlib's `STRENGTH` (S9 = −73 dBm).
    pub strength_dbm: i32,
    pub noise_blanker: bool,
    pub noise_reduction: bool,
    /// Which NR engine and how hard, `Off` when off. Its strength is reported
    /// as Hamlib's `NR` level — see [`nr_to_hamlib`].
    pub nr_level: NrLevel,
    pub auto_notch: bool,
    /// Squelch threshold in dBFS, reported as Hamlib's `SQL` (0.0 open ..=
    /// 1.0 closed) — see [`RigState::sql_level`].
    pub squelch_db: f32,
    /// The radio's own squelch, 0..=1, on a radio whose squelch sdroxide sets
    /// (`DeviceCaps::commands_squelch`). `SQL` is that one there: the engine's
    /// gate is not on screen for such a radio, so closing it over rigctl would
    /// mute the audio with no control left to open it.
    pub rig_squelch: Option<f32>,
    /// AGC setting, reported as Hamlib's `AGC` — see [`agc_to_hamlib`].
    pub agc: AgcMode,
    /// The operator's CW sidetone pitch. A CW passband is centred on it by
    /// rule, so a width a client asks for is centred there too — see
    /// [`centred_on`].
    pub cw_pitch_hz: f32,
    /// The receiver's sampled span — the width the panadapter can show, which
    /// is the device rate divided by the decimation. Reported as Hamlib's
    /// `SPECTRUM_SPAN`, and what a client's width is turned back into.
    pub span_hz: f64,
    /// The front end's own rate, which the span is a division of.
    pub device_rate_hz: f64,
    /// Whether this receiver can decimate at all. An audio-mode rig hands over
    /// one channel of already-demodulated audio: there is no span to set, so
    /// the level is not advertised and is refused.
    pub can_decimate: bool,
    /// The receiver's front-end gain — the stage the top bar's Gain slider
    /// moves — reported as Hamlib's `RF` level. `None` on a radio with no RX
    /// gain the software can set, which then has no `RF` level at all.
    pub rf_gain: Option<RfGain>,
    /// The main receiver's CW peak filter, reported as Hamlib's `APF` function
    /// and level — see [`apf_level`]. `None` on a rig that hands over
    /// demodulated audio, where the filter does not run, which then has no
    /// `APF` at all.
    pub cw_peak: Option<CwPeak>,
    /// Whether the scanner (MEM, RANGE or PANO) is running, reported as the
    /// read-only `SCANNING` function. A scan steps the dial; a client that
    /// follows the dial can tell those steps from the operator tuning, and
    /// leave them alone, instead of echoing one back and stopping the scan.
    pub scanning: bool,
    /// Whether this radio can transmit at all. False empties the TX range list
    /// in `\dump_state`, which makes Hamlib itself refuse to key.
    pub can_tx: bool,
    /// Tunable ranges in Hz, from the device capabilities.
    pub rx_ranges: Vec<(f64, f64)>,
    pub tx_ranges: Vec<(f64, f64)>,
}

impl Default for RigState {
    fn default() -> Self {
        RigState {
            vfo_a_hz: 14_074_000.0,
            vfo_b_hz: 14_074_000.0,
            active_vfo: Vfo::A,
            split: false,
            mode: Mode::Usb,
            filter_lo: 150.0,
            filter_hi: 2850.0,
            ptt: false,
            tune: false,
            rit_hz: 0,
            xit_hz: 0,
            drive: 0.0,
            volume: 0.5,
            mic_gain: 0.5,
            band: Band::M20,
            muted: false,
            strength_dbm: -73,
            noise_blanker: false,
            noise_reduction: false,
            nr_level: NrLevel::Off,
            auto_notch: false,
            squelch_db: SQUELCH_OPEN_DB,
            rig_squelch: None,
            agc: AgcMode::Med,
            cw_pitch_hz: 700.0,
            span_hz: 0.0,
            device_rate_hz: 0.0,
            can_decimate: false,
            rf_gain: None,
            cw_peak: None,
            scanning: false,
            can_tx: false,
            rx_ranges: Vec::new(),
            tx_ranges: Vec::new(),
        }
    }
}

impl RigState {
    pub fn freq(&self, vfo: Vfo) -> f64 {
        match vfo {
            Vfo::A => self.vfo_a_hz,
            Vfo::B => self.vfo_b_hz,
        }
    }

    /// The VFO transmit uses: the other one when split, otherwise the active one.
    pub fn tx_vfo(&self) -> Vfo {
        if self.split {
            match self.active_vfo {
                Vfo::A => Vfo::B,
                Vfo::B => Vfo::A,
            }
        } else {
            self.active_vfo
        }
    }

    pub fn passband_hz(&self) -> i32 {
        (self.filter_hi - self.filter_lo).abs().round() as i32
    }

    /// The squelch as Hamlib's `SQL` level: 0.0 fully open, 1.0 fully closed,
    /// linear in dB across the slider's own rail.
    pub fn sql_level(&self) -> f32 {
        ((self.squelch_db - SQUELCH_OPEN_DB) / (SQUELCH_CLOSED_DB - SQUELCH_OPEN_DB))
            .clamp(0.0, 1.0)
    }
}

/// The front-end RX gain stage, and where it is set.
///
/// Hamlib's `RF` level is 0.0..=1.0; this spreads it linearly over the stage's
/// own range, in whatever the stage counts in (dB, or a hardware ladder's
/// steps), which is what the Gain slider does too.
#[derive(Debug, Clone, PartialEq)]
pub struct RfGain {
    /// The device's name for the stage, as `Command::SetGain` wants it.
    pub element: String,
    pub min: f64,
    pub max: f64,
    /// The stage's increment; 0 when it has none.
    pub step: f64,
    /// Where it is set now.
    pub value: f64,
}

impl RfGain {
    /// Where the stage is set, as Hamlib's `RF` level.
    pub fn level(&self) -> f64 {
        if self.max <= self.min {
            return 0.0;
        }
        ((self.value - self.min) / (self.max - self.min)).clamp(0.0, 1.0)
    }

    /// A Hamlib `RF` level as a setting of the stage, on its own steps.
    pub fn value_for(&self, level: f64) -> f64 {
        let raw = self.min + level.clamp(0.0, 1.0) * (self.max - self.min);
        let snapped = if self.step > 0.0 {
            self.min + ((raw - self.min) / self.step).round() * self.step
        } else {
            raw
        };
        snapped.clamp(self.min, self.max)
    }
}

/// The decimation that turns a device rate into a requested span.
///
/// Powers of two only, because that is what the decimator is, and clamped to
/// what the front end can carry — so a client asks for a width and reads back
/// the one it got rather than the one it asked for.
pub fn decimation_for_span(device_rate_hz: f64, span_hz: f64) -> u32 {
    if !(device_rate_hz > 0.0) || !(span_hz > 0.0) {
        return 1;
    }
    let want = (device_rate_hz / span_hz).max(1.0);
    let mut factor = 1u32;
    while factor * 2 <= MAX_DECIMATION && (factor * 2) as f64 <= want * 1.5 {
        factor *= 2;
    }
    factor.min(sdroxide_types::max_decimation(device_rate_hz))
}

/// The spans `SPECTRUM_SPAN` can give, narrowest first: the device rate over
/// each power-of-two decimation the front end can carry.
///
/// Hamlib's own place for a scope's spans is the rig's `spectrum_spans`
/// (narrowest first in the rigs that have them, ending with 0), and
/// `\dump_caps` prints them on a "Spectrum spans:" line (Hamlib's
/// tests/dumpcaps.c, see `dump_caps` in proto.rs); a client that reads
/// them offers exactly the widths it will get, rather than asking and
/// reading back. Every span listed is one
/// [`decimation_for_span`] sets exactly. Empty where there is no rate.
pub fn spectrum_spans(device_rate_hz: f64) -> Vec<f64> {
    if !(device_rate_hz > 0.0) {
        return Vec::new();
    }
    let mut factor = sdroxide_types::max_decimation(device_rate_hz).min(MAX_DECIMATION);
    let mut spans = Vec::new();
    while factor >= 1 {
        spans.push(device_rate_hz / factor as f64);
        factor /= 2;
    }
    spans
}

/// A passband of the same width, centred on `pitch_hz`.
///
/// A CW filter is centred on the sidetone by rule — the BW chip's presets do
/// exactly this, and the mode's default filter is 450–950 for a 700 Hz pitch.
/// A width from a rigctl client has to be centred too: `filter_for` keeps the
/// mode's default low edge, so `M CW 200` left the passband at 450–650 with the
/// tone at 700 Hz sitting outside it (review of #451).
pub fn centred_on(pitch_hz: f32, lo: f32, hi: f32) -> (f32, f32) {
    let half = (hi - lo).abs() / 2.0;
    (pitch_hz - half, pitch_hz + half)
}

/// An NR strength as Hamlib's `NR` level: thirds of 0.0..=1.0.
pub fn nr_to_hamlib(s: NrStrength) -> f32 {
    match s {
        NrStrength::Low => 1.0 / 3.0,
        NrStrength::Med => 2.0 / 3.0,
        NrStrength::High => 1.0,
    }
}

/// A Hamlib `NR` level as the nearest strength we have.
pub fn nr_strength_for(level: f64) -> NrStrength {
    if level < 0.5 {
        NrStrength::Low
    } else if level < 5.0 / 6.0 {
        NrStrength::Med
    } else {
        NrStrength::High
    }
}

/// The NR setting `U NR 1` turns on: the last one seen on for this client,
/// else the spectral NR at medium — what it always turned on before.
pub fn nr_on_level(last: Option<NrLevel>) -> NrLevel {
    last.filter(|l| l.is_on()).unwrap_or(NrLevel::Medium)
}

/// The engine a strength change applies to: the one running, else the last
/// one seen on, else the spectral NR.
pub fn nr_engine_for(st: &RigState, last: Option<NrLevel>) -> NrEngine {
    st.nr_level.engine().or_else(|| last.and_then(|l| l.engine())).unwrap_or(NrEngine::Spectral)
}

/// A Hamlib `SQL` level (0.0 open ..= 1.0 closed) as a threshold in dBFS.
pub fn squelch_db_for(level: f64) -> f32 {
    let l = level.clamp(0.0, 1.0) as f32;
    SQUELCH_OPEN_DB + l * (SQUELCH_CLOSED_DB - SQUELCH_OPEN_DB)
}

/// Our AGC as Hamlib's `RIG_AGC_*` value: OFF 0, FAST 2, SLOW 3, MEDIUM 5.
pub fn agc_to_hamlib(agc: AgcMode) -> i32 {
    match agc {
        AgcMode::Off => 0,
        AgcMode::Fast => 2,
        AgcMode::Slow => 3,
        AgcMode::Med => 5,
    }
}

/// A Hamlib `RIG_AGC_*` value as ours, the nearest where we have no exact
/// match: SUPERFAST is Fast, USER and AUTO are Med. `None` outside 0..=6.
pub fn agc_from_hamlib(v: i32) -> Option<AgcMode> {
    Some(match v {
        0 => AgcMode::Off,
        1 | 2 => AgcMode::Fast,
        // 7 is LONG, Hamlib 4's slowest.
        3 | 7 => AgcMode::Slow,
        // 8 is ON: AGC on at whatever the radio's default is.
        4..=6 | 8 => AgcMode::Med,
        _ => return None,
    })
}

/// The CW peak filter's width as Hamlib's `APF` level, 0.0..=1.0: 0.0 is the
/// widest bell ([`CwPeak::WIDTH_HZ_RANGE`]'s top, 200 Hz), 1.0 the narrowest
/// (its bottom, 20 Hz), linear in Hz between — the level is how hard the filter
/// picks out the pitch. The lift stays the operator's, set in the pop-up.
pub fn apf_level(peak: &CwPeak) -> f32 {
    let (lo, hi) = (*CwPeak::WIDTH_HZ_RANGE.start(), *CwPeak::WIDTH_HZ_RANGE.end());
    ((hi - peak.width_hz) / (hi - lo)).clamp(0.0, 1.0)
}

/// The width an `APF` level asks for — the inverse of [`apf_level`].
pub fn apf_width_for(level: f64) -> f32 {
    let (lo, hi) = (*CwPeak::WIDTH_HZ_RANGE.start(), *CwPeak::WIDTH_HZ_RANGE.end());
    hi - level.clamp(0.0, 1.0) as f32 * (hi - lo)
}

/// The Hamlib mode string we report for one of ours.
///
/// Every mode driven by the digital engine (FT8/FT4, the keyboard modems,
/// SSTV, RF Paint, RADE) reports `PKTUSB`, because that is what they are on the
/// air: upper sideband with data in the audio. See [`from_hamlib_mode`] for why
/// that matters. RIFP is the exception — its CPFSK profile keys the carrier —
/// so it reports `PKTFM`.
///
/// From the mode alone, so it cannot see the two whose sideband follows the
/// band (`Mode::sideband_follows_band`): SSTV and RADE on 160/80/40 m really
/// are on the lower sideband and are still reported here as `PKTUSB`. What the
/// radio does is unaffected — the sideband is decided in the engine and at the
/// rig's own control layer — and the no-op rule in `set_mode` compares against
/// whatever this says, so a client echoing the mode back still changes nothing.
pub fn to_hamlib_mode(m: Mode) -> &'static str {
    match m {
        Mode::Lsb => "LSB",
        Mode::Usb | Mode::Hfdl => "USB",
        Mode::Cw => "CW",
        // Hamlib has no DRM mode, and the nearest true statement is AM:
        // the carrier is on the dial and the channel is about as wide.
        // It is also how the signal would reach an outboard decoder — off
        // a receiver set to AM.
        Mode::Am | Mode::Drm | Mode::Acars => "AM",
        Mode::Sam => "SAM",
        Mode::Nfm => "FM",
        // RIFP, VHF packet and VHF SSTV are data on an FM carrier, not on a
        // sideband.
        Mode::Rifp | Mode::Packet | Mode::Aprs | Mode::SstvFm | Mode::RttyFm => "PKTFM",
        // No rig has an ADS-B mode; a remote hamlib client asking is told the
        // widest FM there is, which is at least the right kind of receiver.
        Mode::Wfm | Mode::Adsb | Mode::Vdl2 | Mode::Ais | Mode::HdRadio => "WFM",
        Mode::Digu => "PKTUSB",
        Mode::Digl => "PKTLSB",
        Mode::Dsb => "DSB",
        // Hamlib has no independent-sideband mode. AM is the nearest true
        // statement about the signal — carrier on the dial, both sidebands
        // wanted — and it is the setting an outboard decoder would want.
        Mode::Isb => "AM",
        Mode::Spec => "SPEC",
        Mode::Rtty => "RTTY",
        Mode::Ft8
        | Mode::Js8
        | Mode::Wspr
        | Mode::Pi4
        | Mode::Msk144
        | Mode::Jt65
        | Mode::Jt9
        | Mode::Fst4
        | Mode::Q65
        | Mode::Fsk441
        | Mode::Ft4
        | Mode::Ft2
        | Mode::Psk
        | Mode::Sstv
        | Mode::Wefax
        | Mode::Navtex
        | Mode::Olivia
        | Mode::Thor
        | Mode::Contestia
        | Mode::DominoEx
        | Mode::Mfsk
        | Mode::Mt63
        | Mode::Fsq
        | Mode::Hell
        | Mode::RfPaint
        | Mode::PacketHf
        | Mode::Mercury
        | Mode::Data2g
        | Mode::AtChat
        | Mode::Jtty
        | Mode::Rade => "PKTUSB",
    }
}

/// Parse a Hamlib mode string.
///
/// The reverse-sideband variants (`CWR`, `RTTYR`) fold onto their base mode:
/// sdroxide has no separate reverse mode, and refusing them would break
/// clients that only offer that spelling. `DIGU`/`DIGL`/`DATA-U`/`DATA-L` are
/// accepted because operators type them, but they are never emitted — Hamlib
/// has no such names and would not parse them back.
pub fn from_hamlib_mode(s: &str) -> Option<Mode> {
    Some(match s.to_ascii_uppercase().as_str() {
        "USB" => Mode::Usb,
        "LSB" => Mode::Lsb,
        "CW" | "CWR" => Mode::Cw,
        "AM" | "AMN" => Mode::Am,
        "AMS" | "SAM" => Mode::Sam,
        "FM" | "FMN" | "PKTFM" => Mode::Nfm,
        "WFM" => Mode::Wfm,
        "DSB" => Mode::Dsb,
        "RTTY" | "RTTYR" => Mode::Rtty,
        "PKTUSB" | "DIGU" | "DATA-U" | "DATA_U" => Mode::Digu,
        "PKTLSB" | "DIGL" | "DATA-L" | "DATA_L" => Mode::Digl,
        "PSK" | "PSKR" => Mode::Psk,
        "SPEC" => Mode::Spec,
        _ => return None,
    })
}

/// Passband edges for a mode at a requested Hamlib width, keeping the mode's
/// own sideband placement.
pub fn filter_for(mode: Mode, width_hz: i32) -> (f32, f32) {
    let w = (width_hz as f32).clamp(50.0, mode.max_filter_hz());
    let (dlo, dhi) = mode.default_filter();
    if dlo >= 0.0 {
        // Upper-sideband style: keep the low edge, move the high one.
        (dlo, dlo + w)
    } else if dhi <= 0.0 {
        // Lower sideband: keep the high edge, move the low one.
        (dhi - w, dhi)
    } else {
        // Symmetric about the carrier (AM/FM/DSB).
        (-w / 2.0, w / 2.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The interop rule that keeps FT8 working: WSJT-X polls the mode every
    /// few seconds and re-sends what it read. Whatever we report for a digital
    /// mode must therefore parse back to something we treat as unchanged.
    #[test]
    fn digital_modes_report_pktusb() {
        for m in [
            Mode::Ft8,
            Mode::Ft4,
            Mode::Ft2,
            Mode::Psk,
            Mode::Sstv,
            Mode::Fsq,
            Mode::Hell,
            Mode::Rade,
        ] {
            assert_eq!(to_hamlib_mode(m), "PKTUSB", "{m:?}");
        }
    }

    #[test]
    fn every_mode_reports_a_name_hamlib_can_parse_back() {
        for m in Mode::ALL {
            let s = to_hamlib_mode(m);
            assert!(from_hamlib_mode(s).is_some(), "{m:?} reports unparseable {s}");
        }
    }

    #[test]
    fn reverse_sideband_variants_fold_onto_the_base_mode() {
        assert_eq!(from_hamlib_mode("CWR"), Some(Mode::Cw));
        assert_eq!(from_hamlib_mode("RTTYR"), Some(Mode::Rtty));
        assert_eq!(from_hamlib_mode("pktusb"), Some(Mode::Digu));
        assert_eq!(from_hamlib_mode("NOPE"), None);
    }

    #[test]
    fn filter_keeps_the_mode_sideband() {
        let (lo, hi) = filter_for(Mode::Usb, 2400);
        assert!(lo > 0.0 && hi > lo);
        assert_eq!((hi - lo).round(), 2400.0);

        let (lo, hi) = filter_for(Mode::Lsb, 2400);
        assert!(hi < 0.0 && lo < hi);
        assert_eq!((hi - lo).round(), 2400.0);

        let (lo, hi) = filter_for(Mode::Am, 6000);
        assert_eq!(lo, -3000.0);
        assert_eq!(hi, 3000.0);
    }

    /// `APF` 0.0 is the widest bell and 1.0 the narrowest, and a level read
    /// back is the one that was set.
    #[test]
    fn the_apf_level_is_the_bell_width() {
        let at = |w: f32| CwPeak { width_hz: w, ..CwPeak::default() };
        assert_eq!(apf_level(&at(200.0)), 0.0);
        assert_eq!(apf_level(&at(20.0)), 1.0);
        assert_eq!(apf_width_for(0.0), 200.0);
        assert_eq!(apf_width_for(1.0), 20.0);
        assert_eq!(apf_width_for(7.0), 20.0, "clamped");
        for level in [0.0, 0.25, 0.5, 0.9] {
            let back = apf_level(&at(apf_width_for(level)));
            assert!((f64::from(back) - level).abs() < 1e-5, "{level} came back {back}");
        }
    }

    #[test]
    fn tx_vfo_follows_split() {
        let mut s = RigState { active_vfo: Vfo::A, ..RigState::default() };
        assert_eq!(s.tx_vfo(), Vfo::A);
        s.split = true;
        assert_eq!(s.tx_vfo(), Vfo::B);
    }
}
