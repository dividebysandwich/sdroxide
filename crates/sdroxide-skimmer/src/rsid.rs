//! Wideband RSID skimmer: finds fldigi's mode ID bursts anywhere in the skim
//! window, with [`RsidIqRx`]. Each burst becomes a spot that stays for two
//! minutes, so the operator has time to click it.

use std::time::{Duration, Instant};

use sdroxide_dsp::Complex32 as C32;
use sdroxide_dsp::rsid::{RSID_EOT, RsidEvent, RsidIqRx};
use sdroxide_types::{SkimmerKind, SkimmerSpot};

/// How long an RSID spot stays on the panadapter.
const RSID_SPOT_LIFE: Duration = Duration::from_secs(120);

/// The spot for a burst at `hz` (absolute). `None` for EOT, which names no
/// mode.
fn rsid_spot(ev: &RsidEvent, hz: f64) -> Option<SkimmerSpot> {
    if ev.id.code == RSID_EOT {
        return None;
    }
    Some(SkimmerSpot {
        // The code plus the frequency to 10 Hz: the same burst keeps its box.
        id: 0x5253_4944_0000_0000 ^ ((ev.id.code as u64) << 40) ^ ((hz / 10.0).round() as u64),
        kind: SkimmerKind::Rsid,
        freq_hz: hz,
        callsign: None,
        text: ev.id.name.to_string(),
        snr_db: 0,
        wpm: 0,
        // Active until it expires: the UI fades out an inactive box within
        // seconds.
        active: true,
    })
}

/// Add `spot` to `spots`. It replaces any older spot close by, also of
/// another mode: a station that changed its mode is in the new one now.
/// Spots older than [`RSID_SPOT_LIFE`] go.
fn add_rsid_spot(spots: &mut Vec<(Instant, SkimmerSpot)>, spot: SkimmerSpot, now: Instant) {
    spots.retain(|(t, s)| {
        now.duration_since(*t) < RSID_SPOT_LIFE && (s.freq_hz - spot.freq_hz).abs() >= 50.0
    });
    spots.push((now, spot));
}

pub struct RsidSkimmer {
    rx: RsidIqRx,
    center_hz: f64,
    view: Option<(f64, f64)>,
    spots: Vec<(Instant, SkimmerSpot)>,
}

impl RsidSkimmer {
    pub fn new(rate: f64, center_hz: f64) -> Self {
        RsidSkimmer { rx: RsidIqRx::new(rate), center_hz, view: None, spots: Vec::new() }
    }

    /// The window moved. The spots stay: they are in absolute Hz.
    pub fn set_center(&mut self, center_hz: f64) {
        if center_hz != self.center_hz {
            self.center_hz = center_hz;
            self.rx.reset();
            self.apply_view();
        }
    }

    /// Search only the part of the window the operator can see. `None`
    /// searches the whole window.
    pub fn set_view(&mut self, view: Option<(f64, f64)>) {
        self.view = view;
        self.apply_view();
    }

    fn apply_view(&mut self) {
        match self.view {
            Some((lo, hi)) => self.rx.set_band(lo - self.center_hz, hi - self.center_hz),
            None => self.rx.set_band(f64::NEG_INFINITY, f64::INFINITY),
        }
    }

    /// Forget everything, the spots too. For when RSID is switched off.
    pub fn reset(&mut self) {
        self.rx.reset();
        self.spots.clear();
    }

    pub fn process(&mut self, iq: &[C32]) {
        let now = Instant::now();
        for ev in self.rx.process(iq) {
            let hz = self.center_hz + ev.freq_hz;
            if let Some(spot) = rsid_spot(&ev, hz) {
                tracing::info!(mode = ev.id.name, hz, "RSID found");
                add_rsid_spot(&mut self.spots, spot, now);
            }
        }
    }

    /// The current spots, without the ones that have expired.
    pub fn spots(&mut self) -> Vec<SkimmerSpot> {
        let now = Instant::now();
        self.spots.retain(|(t, _)| now.duration_since(*t) < RSID_SPOT_LIFE);
        self.spots.iter().map(|(_, s)| s.clone()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spot(text: &str, hz: f64) -> SkimmerSpot {
        SkimmerSpot {
            id: 0,
            kind: SkimmerKind::Rsid,
            freq_hz: hz,
            callsign: None,
            text: text.to_string(),
            snr_db: 0,
            wpm: 0,
            active: true,
        }
    }

    /// A station that changes its mode on the same frequency leaves one box,
    /// for the new mode. A station further away keeps its own.
    #[test]
    fn a_new_burst_replaces_the_old_box_close_by() {
        let now = Instant::now();
        let mut spots = Vec::new();
        add_rsid_spot(&mut spots, spot("OLIVIA_8_500", 14_072_000.0), now);
        add_rsid_spot(&mut spots, spot("BPSK31", 14_070_500.0), now);
        add_rsid_spot(&mut spots, spot("MFSK16", 14_072_020.0), now);
        let mut texts: Vec<_> = spots.iter().map(|(_, s)| s.text.as_str()).collect();
        texts.sort();
        assert_eq!(texts, ["BPSK31", "MFSK16"]);
    }
}
