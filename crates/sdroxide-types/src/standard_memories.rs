//! The ready-made memory set for the HF amateur bands (issue #1016): where each
//! mode is found on each band, for an operator who starts with an empty list.
//!
//! The digital frequencies come from the tables the mode pickers use
//! ([`crate::digi_channels_for`]), so the two never disagree. CW and SSB have
//! no such table — a conversation in either is wherever it is — and get the
//! one thing the band plans do name on every band, the QRP centre of activity.

use crate::region::{Region, mask};
use crate::{Band, MemoryChannel, Mode, RepeaterState};

/// The HF bands, in the order the list shows them. Not 60 m: what may be used
/// there differs from country to country, and none of the tables names a
/// frequency on it.
const BANDS: [Band; 9] = [
    Band::M160,
    Band::M80,
    Band::M40,
    Band::M30,
    Band::M20,
    Band::M17,
    Band::M15,
    Band::M12,
    Band::M10,
];

/// The QRP centres of activity for CW: the IARU Region 1 band plan's, and the
/// calling frequencies used in the Americas where those differ.
const CW_QRP: &[(f64, u8)] = &[
    (1_836_000.0, mask::R1),
    (1_810_000.0, mask::R23),
    (3_560_000.0, mask::ALL),
    (7_030_000.0, mask::ALL),
    (10_116_000.0, mask::R1),
    (10_106_000.0, mask::R23),
    (14_060_000.0, mask::ALL),
    (18_086_000.0, mask::R1),
    (18_096_000.0, mask::R23),
    (21_060_000.0, mask::ALL),
    (24_906_000.0, mask::ALL),
    (28_060_000.0, mask::ALL),
];

/// The same for SSB. There is none on 30 m, which carries no phone.
const SSB_QRP: &[(f64, u8)] = &[
    (3_690_000.0, mask::R1),
    (3_985_000.0, mask::R2),
    (3_690_000.0, mask::R3),
    (7_090_000.0, mask::R1),
    (7_285_000.0, mask::R2),
    (7_090_000.0, mask::R3),
    (14_285_000.0, mask::ALL),
    (18_130_000.0, mask::ALL),
    (21_285_000.0, mask::R1),
    (21_385_000.0, mask::R23),
    (24_950_000.0, mask::ALL),
    (28_360_000.0, mask::R1),
    (28_385_000.0, mask::R23),
];

/// The digital modes the set covers, in the order they are listed on a band.
const DIGITAL: [Mode; 7] =
    [Mode::Ft8, Mode::Ft4, Mode::Js8, Mode::Wspr, Mode::Psk, Mode::Rtty, Mode::Sstv];

/// The set for `region`, band by band. The channels carry no id and no folder:
/// whoever stores them gives them both.
pub fn hf_memories(region: Region) -> Vec<(Band, Vec<MemoryChannel>)> {
    BANDS
        .into_iter()
        .map(|band| {
            let on_band = |hz: f64| Band::containing_in(hz, region) == band;
            let qrp = |t: &[(f64, u8)]| {
                t.iter().find(|&&(hz, m)| region.in_mask(m) && on_band(hz)).map(|&(hz, _)| hz)
            };
            let mut v = Vec::new();
            if let Some(hz) = qrp(CW_QRP) {
                v.push(channel(band, region, "CW QRP", hz, Mode::Cw));
            }
            if let Some(hz) = qrp(SSB_QRP) {
                // Phone runs lower sideband below 10 MHz.
                let mode = if hz < 10e6 { Mode::Lsb } else { Mode::Usb };
                v.push(channel(band, region, "SSB QRP", hz, mode));
            }
            for mode in DIGITAL {
                // The band's main frequency: the entry without a remark, and
                // not one the operator added.
                let dial = crate::digi_channels_for(mode, region)
                    .into_iter()
                    .find(|c| !c.mine && c.note.is_empty() && on_band(c.dial_hz));
                if let Some(c) = dial {
                    v.push(channel(band, region, mode.label(), c.dial_hz, mode));
                }
            }
            (band, v)
        })
        .collect()
}

fn channel(band: Band, region: Region, what: &str, freq_hz: f64, mode: Mode) -> MemoryChannel {
    let (filter_lo, filter_hi) = mode.default_filter_at(freq_hz);
    MemoryChannel {
        id: 0,
        name: format!("{} {what}", band.label_in(region)),
        freq_hz,
        mode,
        filter_lo,
        filter_hi,
        folder: None,
        rtty: None,
        repeater: Some(RepeaterState::default()),
        antenna: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every region gets every band, each with CW and FT8, and nothing twice or off
    /// its band.
    #[test]
    fn every_hf_band_has_its_channels() {
        for region in Region::ALL {
            let set = hf_memories(region);
            assert_eq!(set.len(), BANDS.len());
            for (band, chans) in &set {
                assert!(chans.iter().any(|m| m.mode == Mode::Ft8), "{region:?} {band:?}: no FT8");
                for (i, m) in chans.iter().enumerate() {
                    assert_eq!(
                        Band::containing_in(m.freq_hz, region),
                        *band,
                        "{region:?} {}",
                        m.name
                    );
                    assert!(m.filter_lo < m.filter_hi, "{}", m.name);
                    assert!(
                        !chans[..i].iter().any(|o| o.name == m.name),
                        "{region:?}: {} twice",
                        m.name
                    );
                }
                assert!(chans.iter().any(|m| m.mode == Mode::Cw), "{region:?} {band:?}: no CW");
                let ssb = chans.iter().any(|m| matches!(m.mode, Mode::Lsb | Mode::Usb));
                let none = matches!(band, Band::M160 | Band::M30);
                assert_eq!(ssb, !none, "{region:?} {band:?}: SSB");
            }
        }
    }

    #[test]
    fn twenty_metres_is_where_everyone_expects_it() {
        let set = hf_memories(Region::R1);
        let m20 = &set.iter().find(|(b, _)| *b == Band::M20).unwrap().1;
        let at = |name: &str| m20.iter().find(|m| m.name == name).map(|m| m.freq_hz);
        assert_eq!(at("20M CW QRP"), Some(14_060_000.0));
        assert_eq!(at("20M SSB QRP"), Some(14_285_000.0));
        assert_eq!(at("20M FT8"), Some(14_074_000.0));
        assert_eq!(at("20M FT4"), Some(14_080_000.0));
    }
}
