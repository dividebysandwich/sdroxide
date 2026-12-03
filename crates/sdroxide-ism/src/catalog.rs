//! "Could be": published decoders whose timing fits a burst nothing decoded.
//!
//! Two tables, both from rtl_433 itself:
//!
//! * the built-in decoders, read out of the linked rtl_433 (`r_device`:
//!   modulation, short and long width), the switched-off ones included;
//! * the community flex decoders rtl_433 ships in `conf/` — doorbells, remotes,
//!   PIRs on the common encoder chips — embedded at build time.
//!
//! and two encoder tables from other free projects, for the remotes, gate and
//! garage openers rtl_433 covers only in part:
//!
//! * Flipper Zero's sub-GHz protocols (GPL-3.0, `lib/subghz/protocols/*.c`:
//!   `te_short`, `te_long`, `te_delta`). They do not say how a protocol is
//!   keyed, only its two widths, so they match any OOK burst on timing alone.
//! * rc-switch's protocol table (LGPL-2.1+, `RCSwitch.cpp`), the encoder chips
//!   most cheap remotes carry (PT2262, EV1527, HT6P20B, HT12E …); the widths
//!   here are the carrier-on parts, so an inverted protocol's come from its
//!   low phases.
//!
//! * Flipper-ARF's protocols beyond stock Flipper (GPL-3.0, same layout):
//!   car keys and a few gate and blind remotes, flagged AM (OOK) or FM (FSK).
//!
//! Timing constants are facts; each row still names where it comes from.
//!
//! A match is a hint, not an identification. Timing is what a burst shows
//! before anything is decoded, and many devices share it: every EV1527 remote
//! keys the same way. The list narrows the search; it is the decoder that
//! names a device.

use sdroxide_types::IsmCandidate;

use crate::rtl433::sys;

/// Flipper Zero sub-GHz protocols: (name, te_short, te_long, te_delta), µs.
/// flipperdevices/flipperzero-firmware, lib/subghz/protocols, GPL-3.0.
const FLIPPER: &[(&str, f64, f64, f64)] = &[
    ("Alutech AT-4N", 400.0, 800.0, 140.0),
    ("Ansonic", 555.0, 1111.0, 120.0),
    ("BETT", 340.0, 2000.0, 150.0),
    ("CAME", 320.0, 640.0, 150.0),
    ("CAME Atomo", 600.0, 1200.0, 250.0),
    ("CAME TWEE", 500.0, 1000.0, 250.0),
    ("Cham_Code", 1000.0, 3000.0, 200.0),
    ("Clemsa", 385.0, 2695.0, 150.0),
    ("Dickert_MAHS", 400.0, 800.0, 100.0),
    ("Doitrand", 400.0, 1100.0, 150.0),
    ("Dooya", 366.0, 733.0, 120.0),
    ("Elplast", 230.0, 1550.0, 160.0),
    ("Faac SLH", 255.0, 595.0, 100.0),
    ("Feron", 350.0, 750.0, 150.0),
    ("GangQi", 500.0, 1200.0, 200.0),
    ("GateTX", 350.0, 700.0, 100.0),
    ("Hay21", 300.0, 700.0, 150.0),
    ("Hollarm", 200.0, 1000.0, 200.0),
    ("Holtek", 430.0, 870.0, 100.0),
    ("Holtek_HT12X", 320.0, 640.0, 200.0),
    ("Honeywell", 160.0, 320.0, 60.0),
    ("Hormann HSM", 500.0, 1000.0, 200.0),
    ("iDo 117/111", 450.0, 1450.0, 150.0),
    ("Intertechno_V3", 275.0, 1375.0, 150.0),
    ("KeeLoq", 400.0, 800.0, 140.0),
    ("KIA Seed", 250.0, 500.0, 100.0),
    ("KingGates Stylo4k", 400.0, 1100.0, 140.0),
    ("Legrand", 375.0, 1125.0, 150.0),
    ("Linear", 500.0, 1500.0, 350.0),
    ("LinearDelta3", 500.0, 2000.0, 150.0),
    ("Magellan", 200.0, 400.0, 100.0),
    ("Marantec", 1000.0, 2000.0, 200.0),
    ("Marantec24", 800.0, 1600.0, 200.0),
    ("Mastercode", 1072.0, 2145.0, 150.0),
    ("MegaCode", 1000.0, 1000.0, 200.0),
    ("Nero Radio", 200.0, 400.0, 80.0),
    ("Nero Sketch", 330.0, 660.0, 150.0),
    ("Nice FLO", 700.0, 1400.0, 200.0),
    ("Nice FloR-S", 500.0, 1000.0, 300.0),
    ("Phoenix_V2", 427.0, 853.0, 100.0),
    ("Power Smart", 225.0, 450.0, 100.0),
    ("Princeton", 390.0, 1170.0, 300.0),
    ("Revers_RB2", 250.0, 500.0, 160.0),
    ("Roger", 500.0, 1000.0, 270.0),
    ("Scher-Khan", 750.0, 1100.0, 150.0),
    ("Security+ 1.0", 500.0, 1500.0, 100.0),
    ("Security+ 2.0", 250.0, 500.0, 110.0),
    ("SMC5326", 300.0, 900.0, 200.0),
    ("Somfy Keytis", 640.0, 1280.0, 250.0),
    ("Somfy Telis", 640.0, 1280.0, 250.0),
    ("Star Line", 250.0, 500.0, 120.0),
];

/// Flipper-ARF's protocols that stock Flipper firmware does not carry — mostly
/// car keys and a few gate and blind remotes: (name, "OOK" or "FSK", te_short,
/// te_long, te_delta), µs. D4C1-Labs/Flipper-ARF, lib/subghz/protocols,
/// GPL-3.0. A protocol it flags for both AM and FM is listed under both.
const FLIPPER_ARF: &[(&str, &str, f64, f64, f64)] = &[
    ("Allstar Firefly", "OOK", 600.0, 4000.0, 300.0),
    ("Beninca ARC", "OOK", 300.0, 600.0, 155.0),
    ("Ditec GOL4", "OOK", 400.0, 1100.0, 200.0),
    ("fiat_marelli", "FSK", 260.0, 520.0, 80.0),
    ("FIAT SPA", "OOK", 200.0, 400.0, 100.0),
    ("fiat_v0", "OOK", 200.0, 400.0, 100.0),
    ("FORD V0", "OOK", 250.0, 500.0, 100.0),
    ("ford_v1", "FSK", 65.0, 130.0, 39.0),
    ("honda_v2", "FSK", 250.0, 500.0, 100.0),
    ("Honeywell Sec", "OOK", 143.0, 280.0, 51.0),
    ("Jarolift", "OOK", 400.0, 800.0, 167.0),
    ("KeyFinder", "OOK", 400.0, 1200.0, 150.0),
    ("KIA/HYU V0", "OOK", 250.0, 500.0, 100.0),
    ("KIA/HYU V0", "FSK", 250.0, 500.0, 100.0),
    ("KIA/HYU V1", "OOK", 800.0, 1600.0, 200.0),
    ("KIA/HYU V2", "OOK", 500.0, 1000.0, 150.0),
    ("KIA/HYU V3/V4", "FSK", 400.0, 800.0, 150.0),
    ("KIA/HYU V5", "FSK", 400.0, 800.0, 150.0),
    ("KIA/HYU V6", "FSK", 200.0, 400.0, 100.0),
    ("kia_v7", "FSK", 250.0, 500.0, 100.0),
    ("land_rover_v0", "FSK", 250.0, 500.0, 100.0),
    ("MazdaSiemens", "FSK", 250.0, 500.0, 100.0),
    ("mazda_v0", "FSK", 250.0, 500.0, 100.0),
    ("mitsubishi_v0", "FSK", 250.0, 500.0, 100.0),
    ("Nord ICE", "OOK", 300.0, 800.0, 150.0),
    ("Opel V1", "OOK", 120.0, 240.0, 70.0),
    ("Porsche AG", "OOK", 1680.0, 3370.0, 500.0),
    ("PSA GROUP", "OOK", 250.0, 500.0, 100.0),
    ("PSA GROUP", "FSK", 250.0, 500.0, 100.0),
    ("PSA OLD", "OOK", 250.0, 500.0, 100.0),
    ("PSA OLD", "FSK", 250.0, 500.0, 100.0),
    ("Sheriff CFM", "OOK", 400.0, 800.0, 140.0),
    ("SUBARU", "OOK", 800.0, 1600.0, 250.0),
    ("SUBARU", "FSK", 800.0, 1600.0, 250.0),
    ("SUZUKI", "OOK", 250.0, 500.0, 99.0),
    ("SUZUKI", "FSK", 250.0, 500.0, 99.0),
    ("Telcoma/Cardin EDGE", "OOK", 1270.0, 2540.0, 520.0),
    ("Treadmill37", "OOK", 300.0, 900.0, 150.0),
    ("vag", "OOK", 500.0, 1000.0, 80.0),
];

/// rc-switch's protocol table as carrier-on widths: (name, short, long), µs.
/// sui77/rc-switch, RCSwitch.cpp, LGPL-2.1+. Protocol n: base pulse × the
/// high (or, inverted, low) parts of its "0" and "1" waveforms.
const RC_SWITCH: &[(&str, f64, f64)] = &[
    ("rc-switch 1 (PT2262/EV1527)", 350.0, 1050.0),
    ("rc-switch 2", 650.0, 1300.0),
    ("rc-switch 3", 400.0, 900.0),
    ("rc-switch 4", 380.0, 1140.0),
    ("rc-switch 5", 500.0, 1000.0),
    ("rc-switch 6 (HT6P20B)", 450.0, 900.0),
    ("rc-switch 7 (HS2303-PT)", 150.0, 900.0),
    ("rc-switch 8 (Conrad RS-200 RX)", 300.0, 700.0),
    ("rc-switch 9 (Conrad RS-200 TX)", 300.0, 700.0),
    ("rc-switch 10 (1ByOne doorbell)", 365.0, 1095.0),
    ("rc-switch 11 (HT12E)", 270.0, 540.0),
    ("rc-switch 12 (SM5212)", 320.0, 640.0),
];

mod conf {
    include!(concat!(env!("OUT_DIR"), "/conf_catalog.rs"));
}

/// How far a measured width may sit off a published one and still count, as a
/// fraction. rtl_433's own default tolerance is a fixed number of µs; a burst
/// timed off one capture, by a slicer with a 20 µs boxcar, needs a little more
/// room than a decoder does.
const TOL: f64 = 0.25;
/// Candidates shown per source.
const SHOWN: usize = 8;

#[derive(Debug, Clone)]
struct Entry {
    name: String,
    origin: &'static str,
    /// rtl_433's name for the modulation: `OOK_PWM`.
    modulation: String,
    short_us: f64,
    long_us: f64,
    tolerance_us: f64,
    off_by_default: bool,
}

/// The decoders a burst is matched against.
pub struct Catalog {
    entries: Vec<Entry>,
}

impl Catalog {
    /// The built-ins of `inst` plus the shipped `conf/` decoders.
    pub fn new(inst: &sys::Instance) -> Catalog {
        let mut entries: Vec<Entry> = inst
            .device_table()
            .into_iter()
            .filter(|d| d.disabled < 3 && d.short_us > 0.0)
            .filter_map(|d| {
                Some(Entry {
                    name: d.name,
                    origin: "rtl_433",
                    modulation: modulation_name(d.modulation)?.to_string(),
                    short_us: d.short_us as f64,
                    long_us: d.long_us as f64,
                    tolerance_us: d.tolerance_us as f64,
                    off_by_default: d.disabled > 0,
                })
            })
            .collect();
        for (file, text) in conf::CONF {
            for block in conf_blocks(text) {
                if let Some(e) = conf_entry(&block, file) {
                    entries.push(e);
                }
            }
        }
        for &(name, s, l, delta) in FLIPPER {
            entries.push(Entry {
                name: name.to_string(),
                origin: "Flipper Zero",
                modulation: "OOK".to_string(),
                short_us: s,
                long_us: l,
                tolerance_us: delta,
                off_by_default: false,
            });
        }
        for &(name, m, s, l, delta) in FLIPPER_ARF {
            entries.push(Entry {
                name: name.to_string(),
                origin: "Flipper-ARF",
                modulation: m.to_string(),
                short_us: s,
                long_us: l,
                tolerance_us: delta,
                off_by_default: false,
            });
        }
        for &(name, s, l) in RC_SWITCH {
            entries.push(Entry {
                name: name.to_string(),
                origin: "rc-switch",
                modulation: "OOK_PWM".to_string(),
                short_us: s,
                long_us: l,
                tolerance_us: 0.0,
                off_by_default: false,
            });
        }
        Catalog { entries }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The entries whose modulation family and widths fit, closest first.
    ///
    /// `modulation`, `short_us` and `long_us` as [`crate::pulses::Analysis`]
    /// gives them. A PCM or Manchester burst has one base width; it is matched
    /// against the decoder's short width, and PCM, Manchester and their
    /// relatives are let match each other at a penalty, because one burst does
    /// not always tell them apart.
    pub fn rank(&self, modulation: &str, short_us: f64, long_us: f64) -> Vec<IsmCandidate> {
        if modulation.is_empty() || short_us <= 0.0 {
            return Vec::new();
        }
        let fsk = modulation.starts_with("FSK");
        let fam = family(modulation);
        let mut out: Vec<(f64, IsmCandidate)> = Vec::new();
        for e in &self.entries {
            if e.modulation.starts_with("FSK") != fsk {
                continue;
            }
            let efam = family(&e.modulation);
            // Keying unpublished, only OOK or FSK and two widths.
            let any = e.modulation == "OOK" || e.modulation == "FSK";
            let penalty = if e.modulation == modulation {
                0.0
            } else if any {
                // Keying unpublished: a timing match is all there is to go on.
                0.03
            } else if efam == fam && fam == Family::Base {
                0.10
            } else {
                continue;
            };
            // A protocol known only by its two widths, seen as one base: it
            // fits when it is keyed in T and 2T, as Manchester is.
            if any && fam == Family::Base && (e.long_us / e.short_us - 2.0).abs() > 0.2 {
                continue;
            }
            let tol = |w: f64| TOL.max(if w > 0.0 { e.tolerance_us / w } else { 0.0 });
            let off_s = (short_us - e.short_us).abs() / e.short_us;
            if off_s > tol(e.short_us) {
                continue;
            }
            let off = if fam == Family::TwoWidths && e.long_us != e.short_us {
                if e.long_us <= 0.0 {
                    continue;
                }
                let off_l = (long_us - e.long_us).abs() / e.long_us;
                if off_l > tol(e.long_us) {
                    continue;
                }
                off_s.max(off_l)
            } else {
                off_s
            };
            let timing = if fam == Family::TwoWidths || (e.long_us > 0.0 && e.long_us != e.short_us)
            {
                format!("{} {:.0}/{:.0} µs", e.modulation, e.short_us, e.long_us)
            } else {
                format!("{} {:.0} µs", e.modulation, e.short_us)
            };
            out.push((
                off + penalty,
                IsmCandidate {
                    name: e.name.clone(),
                    origin: e.origin.to_string(),
                    timing,
                    off_pct: (off * 100.0) as f32,
                    off_by_default: e.off_by_default,
                },
            ));
        }
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        // One line per name: several built-ins register variants under one.
        let mut seen = std::collections::HashSet::new();
        out.into_iter()
            .map(|(_, c)| c)
            .filter(|c| seen.insert(c.name.clone()))
            .take(SHOWN)
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    /// The bit is in which of two widths a symbol has (PWM, PPM).
    TwoWidths,
    /// Everything a multiple of one base width (PCM, Manchester, NRZS …).
    Base,
}

fn family(m: &str) -> Family {
    if m.ends_with("_PWM") || m.ends_with("_PPM") || m.ends_with("_OSV1") {
        Family::TwoWidths
    } else {
        Family::Base
    }
}

/// rtl_433's modulation codes (`r_device.h`) by the names its flex decoder
/// takes. `None` for the few the matcher has no measurement to compare with.
fn modulation_name(code: i32) -> Option<&'static str> {
    Some(match code {
        3 => "OOK_MC_ZEROBIT",
        4 => "OOK_PCM",
        5 => "OOK_PPM",
        6 => "OOK_PWM",
        8 => "OOK_PIWM_RAW",
        9 => "OOK_DMC",
        10 => "OOK_PWM_OSV1",
        11 => "OOK_PIWM_DC",
        12 => "OOK_NRZS",
        13 => "OOK_RZI",
        16 => "FSK_PCM",
        17 => "FSK_PWM",
        18 => "FSK_MC_ZEROBIT",
        _ => return None,
    })
}

/// The `decoder` blocks of a conf file as comma-separated key lists.
///
/// Lenient on purpose, and not [`flex::parse_conf`]: that one guards what is
/// handed to rtl_433 and refuses a block it could not register, where all this
/// needs is the name and the widths. (A `get=@0:{25}:…` field also holds a
/// brace, which a block reader that stops at the first `}` cuts short.)
fn conf_blocks(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if let Some(rest) = line.strip_prefix("decoder") {
            out.push(rest.trim().trim_start_matches('{').to_string());
        } else if let Some(cur) = out.last_mut() {
            cur.push(',');
            cur.push_str(line);
        }
    }
    out
}

/// A flex spec's name, modulation and widths, under either key spelling.
fn conf_entry(spec: &str, file: &str) -> Option<Entry> {
    let mut name = None;
    let mut m = None;
    let (mut s, mut l, mut t) = (0.0, 0.0, 0.0);
    for kv in spec.split(',') {
        let Some((k, v)) = kv.split_once('=') else { continue };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "n" | "name" => name = Some(v.to_string()),
            "m" | "modulation" => m = Some(v.to_string()),
            "s" | "short" => s = v.parse().unwrap_or(0.0),
            "l" | "long" => l = v.parse().unwrap_or(0.0),
            "t" | "tolerance" => t = v.parse().unwrap_or(0.0),
            _ => {}
        }
    }
    let m = m?;
    if s <= 0.0 {
        return None;
    }
    // Flex accepts the short forms of the PCM family; one spelling here.
    let m = match m.as_str() {
        "OOK_MC" | "OOK_MANCHESTER" => "OOK_MC_ZEROBIT".to_string(),
        "FSK_MC" | "FSK_MANCHESTER" => "FSK_MC_ZEROBIT".to_string(),
        "OOK_RZ" => "OOK_PCM".to_string(),
        _ => m,
    };
    Some(Entry {
        name: name.unwrap_or_else(|| file.trim_end_matches(".conf").to_string()),
        origin: "rtl_433 conf",
        modulation: m,
        short_us: s,
        long_us: if l > 0.0 { l } else { s },
        tolerance_us: t,
        off_by_default: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cat() -> Catalog {
        let inst = sys::Instance::new(250_000, 433_920_000).expect("rtl_433 instance");
        Catalog::new(&inst)
    }

    #[test]
    fn the_catalogue_holds_builtins_and_conf() {
        let c = cat();
        assert!(c.entries.iter().filter(|e| e.origin == "rtl_433").count() > 200, "{}", c.len());
        assert!(
            c.entries.iter().filter(|e| e.origin == "rtl_433 conf").count() > 50,
            "{}",
            c.len()
        );
    }

    #[test]
    fn a_nexus_like_ppm_finds_nexus() {
        // Nexus-TH: OOK_PPM, gaps 1000/2000 µs.
        let r = cat().rank("OOK_PPM", 1010.0, 2020.0);
        assert!(r.iter().any(|c| c.name.contains("Nexus")), "{r:?}");
        assert!(r.iter().all(|c| c.timing.starts_with("OOK_PPM")), "{r:?}");
    }

    #[test]
    fn an_ev1527_pwm_finds_a_conf_decoder() {
        let r = cat().rank("OOK_PWM", 400.0, 1200.0);
        assert!(r.iter().any(|c| c.origin == "rtl_433 conf"), "{r:?}");
    }

    #[test]
    fn a_pt2262_remote_finds_its_encoder() {
        let r = cat().rank("OOK_PWM", 385.0, 1160.0);
        assert!(r.iter().any(|c| c.origin == "rc-switch"), "{r:?}");
        assert!(r.iter().any(|c| c.name == "Princeton"), "{r:?}");
    }

    #[test]
    fn fsk_never_matches_ook() {
        let r = cat().rank("FSK_PCM", 52.0, 52.0);
        assert!(r.iter().all(|c| c.timing.starts_with("FSK")), "{r:?}");
    }
}
