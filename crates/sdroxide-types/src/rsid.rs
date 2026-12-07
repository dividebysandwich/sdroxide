//! Which sdroxide mode an RSID code stands for, and back.
//!
//! RSID codes carry fldigi's mode names, like `MFSK16` or `OLIVIA_8_500`. In
//! sdroxide most of those are one [`Mode`] plus a setting in [`DigiConfig`].
//! This table connects the two. Codes for modes sdroxide does not have (QPSK,
//! MT63-1000, PSK-AM …) are not in it: such a burst is still shown, but
//! clicking it cannot switch to the mode.

use crate::{
    DigiConfig, DominoMode, HellVariant, MfskMode, Mode, Mt63Mode, PskCoded, PskModulation,
    PskSpeed, ThorMode,
};

/// What an RSID code sets.
#[derive(Clone, Copy)]
enum Set {
    /// Only the mode.
    Nothing,
    /// Plain PSK at a speed, without a code.
    Psk(PskModulation, PskSpeed),
    /// One of fldigi's coded or multi-carrier PSK families.
    PskCoded(PskCoded),
    Mfsk(MfskMode),
    Mt63(Mt63Mode),
    /// Olivia and Contestia: tones and bandwidth in Hz.
    Olivia(u8, f32),
    Thor(ThorMode),
    Domino(DominoMode),
    Hell(HellVariant),
    /// RTTY: baud rate and shift in Hz.
    Rtty(f32, f32),
}

use PskCoded as C;
use PskModulation::{Bpsk, Psk8};
use PskSpeed as S;

/// fldigi name, sdroxide mode and setting. If two names set the same thing,
/// the first one is what [`rsid_name`] sends.
#[rustfmt::skip]
const TABLE: &[(&str, Mode, Set)] = &[
    ("CW", Mode::Cw, Set::Nothing),
    ("BPSK31", Mode::Psk, Set::Psk(Bpsk, S::Bps31)),
    ("BPSK63", Mode::Psk, Set::Psk(Bpsk, S::Bps63)),
    ("BPSK125", Mode::Psk, Set::Psk(Bpsk, S::Bps125)),
    ("BPSK250", Mode::Psk, Set::Psk(Bpsk, S::Bps250)),
    ("BPSK500", Mode::Psk, Set::Psk(Bpsk, S::Bps500)),
    ("PSK1000", Mode::Psk, Set::Psk(Bpsk, S::Bps1000)),
    ("PSK8P125", Mode::Psk, Set::Psk(Psk8, S::Bps125)),
    ("PSK8P250", Mode::Psk, Set::Psk(Psk8, S::Bps250)),
    ("PSK8P500", Mode::Psk, Set::Psk(Psk8, S::Bps500)),
    ("PSK8P1000", Mode::Psk, Set::Psk(Psk8, S::Bps1000)),
    ("PSK63F", Mode::Psk, Set::PskCoded(C::Bpsk63F)),
    ("PSK125R", Mode::Psk, Set::PskCoded(C::Psk125R)),
    ("PSK250R", Mode::Psk, Set::PskCoded(C::Psk250R)),
    ("PSK500R", Mode::Psk, Set::PskCoded(C::Psk500R)),
    ("PSK1000R", Mode::Psk, Set::PskCoded(C::Psk1000R)),
    ("PSK125X12", Mode::Psk, Set::PskCoded(C::Psk125C12)),
    ("PSK250X6", Mode::Psk, Set::PskCoded(C::Psk250C6)),
    ("PSK500X2", Mode::Psk, Set::PskCoded(C::Psk500C2)),
    ("PSK500X4", Mode::Psk, Set::PskCoded(C::Psk500C4)),
    ("PSK800X2", Mode::Psk, Set::PskCoded(C::Psk800C2)),
    ("PSK1000X2", Mode::Psk, Set::PskCoded(C::Psk1000C2)),
    ("PSK63RX4", Mode::Psk, Set::PskCoded(C::Psk63Rc4)),
    ("PSK63RX5", Mode::Psk, Set::PskCoded(C::Psk63Rc5)),
    ("PSK63RX10", Mode::Psk, Set::PskCoded(C::Psk63Rc10)),
    ("PSK63RX20", Mode::Psk, Set::PskCoded(C::Psk63Rc20)),
    ("PSK63RX32", Mode::Psk, Set::PskCoded(C::Psk63Rc32)),
    ("PSK125RX4", Mode::Psk, Set::PskCoded(C::Psk125Rc4)),
    ("PSK125RX5", Mode::Psk, Set::PskCoded(C::Psk125Rc5)),
    ("PSK125RX10", Mode::Psk, Set::PskCoded(C::Psk125Rc10)),
    ("PSK125RX12", Mode::Psk, Set::PskCoded(C::Psk125Rc12)),
    ("PSK125RX16", Mode::Psk, Set::PskCoded(C::Psk125Rc16)),
    ("PSK250RX2", Mode::Psk, Set::PskCoded(C::Psk250Rc2)),
    ("PSK250RX3", Mode::Psk, Set::PskCoded(C::Psk250Rc3)),
    ("PSK250RX5", Mode::Psk, Set::PskCoded(C::Psk250Rc5)),
    ("PSK250RX6", Mode::Psk, Set::PskCoded(C::Psk250Rc6)),
    ("PSK250RX7", Mode::Psk, Set::PskCoded(C::Psk250Rc7)),
    ("PSK500RX2", Mode::Psk, Set::PskCoded(C::Psk500Rc2)),
    ("PSK500RX3", Mode::Psk, Set::PskCoded(C::Psk500Rc3)),
    ("PSK500RX4", Mode::Psk, Set::PskCoded(C::Psk500Rc4)),
    ("PSK800RX2", Mode::Psk, Set::PskCoded(C::Psk800Rc2)),
    ("PSK1000RX2", Mode::Psk, Set::PskCoded(C::Psk1000Rc2)),
    ("MFSK8", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk8)),
    ("MFSK11", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk11)),
    ("MFSK16", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk16)),
    ("MFSK22", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk22)),
    ("MFSK31", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk31)),
    ("MFSK32", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk32)),
    ("MFSK64", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk64)),
    ("MFSK64L", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk64L)),
    ("MFSK128", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk128)),
    ("MFSK128L", Mode::Mfsk, Set::Mfsk(MfskMode::Mfsk128L)),
    ("MT63_500_ST", Mode::Mt63, Set::Mt63(Mt63Mode::Mt6500S)),
    ("MT63_2000_ST", Mode::Mt63, Set::Mt63(Mt63Mode::Mt632KS)),
    ("MT63_2000_LG", Mode::Mt63, Set::Mt63(Mt63Mode::Mt632KL)),
    ("OLIVIA_4_125", Mode::Olivia, Set::Olivia(4, 125.0)),
    ("OLIVIA_4_250", Mode::Olivia, Set::Olivia(4, 250.0)),
    ("OLIVIA_4_500", Mode::Olivia, Set::Olivia(4, 500.0)),
    ("OLIVIA_4_1000", Mode::Olivia, Set::Olivia(4, 1000.0)),
    ("OLIVIA_4_2000", Mode::Olivia, Set::Olivia(4, 2000.0)),
    ("OLIVIA_8_125", Mode::Olivia, Set::Olivia(8, 125.0)),
    ("OLIVIA_8_250", Mode::Olivia, Set::Olivia(8, 250.0)),
    ("OLIVIA_8_500", Mode::Olivia, Set::Olivia(8, 500.0)),
    ("OLIVIA_8_1000", Mode::Olivia, Set::Olivia(8, 1000.0)),
    ("OLIVIA_8_2000", Mode::Olivia, Set::Olivia(8, 2000.0)),
    ("OLIVIA_16_500", Mode::Olivia, Set::Olivia(16, 500.0)),
    ("OLIVIA_16_1000", Mode::Olivia, Set::Olivia(16, 1000.0)),
    ("OLIVIA_16_2000", Mode::Olivia, Set::Olivia(16, 2000.0)),
    ("OLIVIA_32_1000", Mode::Olivia, Set::Olivia(32, 1000.0)),
    ("OLIVIA_32_2000", Mode::Olivia, Set::Olivia(32, 2000.0)),
    ("OLIVIA_64_2000", Mode::Olivia, Set::Olivia(64, 2000.0)),
    ("CONTESTIA_4_125", Mode::Contestia, Set::Olivia(4, 125.0)),
    ("CONTESTIA_4_250", Mode::Contestia, Set::Olivia(4, 250.0)),
    ("CONTESTIA_4_500", Mode::Contestia, Set::Olivia(4, 500.0)),
    ("CONTESTIA_4_1000", Mode::Contestia, Set::Olivia(4, 1000.0)),
    ("CONTESTIA_4_2000", Mode::Contestia, Set::Olivia(4, 2000.0)),
    ("CONTESTIA_8_125", Mode::Contestia, Set::Olivia(8, 125.0)),
    ("CONTESTIA_8_250", Mode::Contestia, Set::Olivia(8, 250.0)),
    ("CONTESTIA_8_500", Mode::Contestia, Set::Olivia(8, 500.0)),
    ("CONTESTIA_8_1000", Mode::Contestia, Set::Olivia(8, 1000.0)),
    ("CONTESTIA_8_2000", Mode::Contestia, Set::Olivia(8, 2000.0)),
    ("CONTESTIA_16_250", Mode::Contestia, Set::Olivia(16, 250.0)),
    ("CONTESTIA_16_500", Mode::Contestia, Set::Olivia(16, 500.0)),
    ("CONTESTIA_16_1000", Mode::Contestia, Set::Olivia(16, 1000.0)),
    ("CONTESTIA_16_2000", Mode::Contestia, Set::Olivia(16, 2000.0)),
    ("CONTESTIA_32_1000", Mode::Contestia, Set::Olivia(32, 1000.0)),
    ("CONTESTIA_32_2000", Mode::Contestia, Set::Olivia(32, 2000.0)),
    ("CONTESTIA_64_500", Mode::Contestia, Set::Olivia(64, 500.0)),
    ("CONTESTIA_64_1000", Mode::Contestia, Set::Olivia(64, 1000.0)),
    ("CONTESTIA_64_2000", Mode::Contestia, Set::Olivia(64, 2000.0)),
    ("THOR_4", Mode::Thor, Set::Thor(ThorMode::Thor4)),
    ("THOR_8", Mode::Thor, Set::Thor(ThorMode::Thor8)),
    ("THOR_11", Mode::Thor, Set::Thor(ThorMode::Thor11)),
    ("THOR_16", Mode::Thor, Set::Thor(ThorMode::Thor16)),
    ("THOR_22", Mode::Thor, Set::Thor(ThorMode::Thor22)),
    ("THOR32", Mode::Thor, Set::Thor(ThorMode::Thor32)),
    ("THOR_5", Mode::Thor, Set::Thor(ThorMode::Thor5)),
    ("THOR_MICRO", Mode::Thor, Set::Thor(ThorMode::ThorMicro)),
    ("THOR25", Mode::Thor, Set::Thor(ThorMode::Thor25)),
    ("THOR44", Mode::Thor, Set::Thor(ThorMode::Thor44)),
    ("THOR56", Mode::Thor, Set::Thor(ThorMode::Thor56)),
    ("THOR25x4", Mode::Thor, Set::Thor(ThorMode::Thor25x4)),
    ("THOR50x1", Mode::Thor, Set::Thor(ThorMode::Thor50x1)),
    ("THOR50x2", Mode::Thor, Set::Thor(ThorMode::Thor50x2)),
    ("THOR100", Mode::Thor, Set::Thor(ThorMode::Thor100)),
    ("DOMINOEX_4", Mode::DominoEx, Set::Domino(DominoMode::Dom4)),
    ("DOMINOEX_5", Mode::DominoEx, Set::Domino(DominoMode::Dom5)),
    ("DOMINOEX_8", Mode::DominoEx, Set::Domino(DominoMode::Dom8)),
    ("DOMINOEX_11", Mode::DominoEx, Set::Domino(DominoMode::Dom11)),
    ("DOMINOEX_16", Mode::DominoEx, Set::Domino(DominoMode::Dom16)),
    ("DOMINOEX_22", Mode::DominoEx, Set::Domino(DominoMode::Dom22)),
    ("DOMINOEX_44", Mode::DominoEx, Set::Domino(DominoMode::Dom44)),
    ("DOMINOEX_88", Mode::DominoEx, Set::Domino(DominoMode::Dom88)),
    ("DOMINOEX_MICRO", Mode::DominoEx, Set::Domino(DominoMode::Micro)),
    // DominoEX with FEC: sdroxide reads the same tones without the FEC.
    ("DOMINOEX_4_FEC", Mode::DominoEx, Set::Domino(DominoMode::Dom4)),
    ("DOMINOEX_5_FEC", Mode::DominoEx, Set::Domino(DominoMode::Dom5)),
    ("DOMINOEX_8_FEC", Mode::DominoEx, Set::Domino(DominoMode::Dom8)),
    ("DOMINOEX_11_FEC", Mode::DominoEx, Set::Domino(DominoMode::Dom11)),
    ("DOMINOEX_16_FEC", Mode::DominoEx, Set::Domino(DominoMode::Dom16)),
    ("DOMINOEX_22_FEC", Mode::DominoEx, Set::Domino(DominoMode::Dom22)),
    ("FELD_HELL", Mode::Hell, Set::Hell(HellVariant::Feld)),
    ("HELL_80", Mode::Hell, Set::Hell(HellVariant::Hell80)),
    ("FM_HELL_105", Mode::Hell, Set::Hell(HellVariant::Fsk105)),
    ("FM_HELL_245", Mode::Hell, Set::Hell(HellVariant::Fsk245)),
    ("RTTY_45", Mode::Rtty, Set::Rtty(45.45, 170.0)),
    ("RTTY_50", Mode::Rtty, Set::Rtty(50.0, 170.0)),
    ("RTTY_75", Mode::Rtty, Set::Rtty(75.0, 850.0)),
];

/// Set `cfg` to the mode an RSID code names, and return that mode. `None` if
/// sdroxide does not have the mode.
pub fn rsid_apply(name: &str, cfg: &mut DigiConfig) -> Option<Mode> {
    let &(_, mode, set) = TABLE.iter().find(|(n, _, _)| n.eq_ignore_ascii_case(name))?;
    match set {
        Set::Nothing => {}
        Set::Psk(m, s) => {
            cfg.psk_modulation = m;
            cfg.psk_speed = s;
            cfg.psk_coded = PskCoded::Off;
        }
        Set::PskCoded(c) => {
            cfg.psk_modulation = PskModulation::Bpsk;
            cfg.psk_coded = c;
        }
        Set::Mfsk(m) => cfg.mfsk_mode = m,
        Set::Mt63(m) => cfg.mt63_mode = m,
        Set::Olivia(t, bw) => {
            cfg.olivia_tones = t;
            cfg.olivia_bw_hz = bw;
        }
        Set::Thor(m) => cfg.thor_mode = m,
        Set::Domino(m) => cfg.domino_mode = m,
        Set::Hell(v) => cfg.hell_variant = v,
        Set::Rtty(baud, shift) => {
            cfg.rtty_baud = baud;
            cfg.rtty_shift_hz = shift;
        }
    }
    Some(mode)
}

/// The RSID name for the mode the operator is in, with its current settings.
/// `None` if there is no RSID code for it.
pub fn rsid_name(mode: Mode, cfg: &DigiConfig) -> Option<&'static str> {
    let near = |a: f32, b: f32| (a - b).abs() < 0.5;
    TABLE
        .iter()
        .find(|(_, m, set)| {
            *m == mode
                && match *set {
                    Set::Nothing => true,
                    Set::Psk(m, s) => {
                        cfg.psk_coded == PskCoded::Off
                            && cfg.psk_modulation == m
                            && cfg.psk_speed == s
                    }
                    Set::PskCoded(c) => cfg.psk_coded == c,
                    Set::Mfsk(m) => cfg.mfsk_mode == m,
                    Set::Mt63(m) => cfg.mt63_mode == m,
                    Set::Olivia(t, bw) => cfg.olivia_tones == t && near(cfg.olivia_bw_hz, bw),
                    Set::Thor(m) => cfg.thor_mode == m,
                    Set::Domino(m) => cfg.domino_mode == m,
                    Set::Hell(v) => cfg.hell_variant == v,
                    Set::Rtty(baud, shift) => {
                        near(cfg.rtty_baud, baud) && near(cfg.rtty_shift_hz, shift)
                    }
                }
        })
        .map(|(n, _, _)| *n)
}

/// Every fldigi name in the table. For tests in crates that know the codes.
pub fn rsid_names() -> impl Iterator<Item = &'static str> {
    TABLE.iter().map(|(n, _, _)| *n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_then_name_gives_the_same_name() {
        for name in rsid_names() {
            let mut cfg = DigiConfig::default();
            let mode = rsid_apply(name, &mut cfg).unwrap();
            let back = rsid_name(mode, &cfg).unwrap();
            // The FEC variants of DominoEX come back without FEC.
            assert_eq!(back, name.trim_end_matches("_FEC"), "{name}");
        }
    }

    #[test]
    fn modes_without_a_code_have_no_name() {
        let cfg = DigiConfig::default();
        assert_eq!(rsid_name(Mode::Ft8, &cfg), None);
        assert_eq!(rsid_name(Mode::Usb, &cfg), None);
        assert_eq!(rsid_apply("QPSK31", &mut DigiConfig::default()), None);
    }

    #[test]
    fn default_psk_is_bpsk31() {
        assert_eq!(rsid_name(Mode::Psk, &DigiConfig::default()), Some("BPSK31"));
    }
}
