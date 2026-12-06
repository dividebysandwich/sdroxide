//! Passwords and API keys never leave the station.
//!
//! The engine announces its whole configuration — the logbook and callbook
//! logins, the LoTW and Winlink passwords, the Club Log, QRZ, World Radio
//! League and Wavelog keys, the picture-upload FTP password, an Icom's and a
//! KiwiSDR's passwords — so that a client's settings dialog can show it and
//! write it back. A remote client needs to *edit* those settings, but it never
//! needs to *read* a secret back out: what it needs to know is whether one is
//! set.
//!
//! So on the way out every secret that is set is replaced by
//! [`KEPT_SECRET`], which a password field shows as a row of dots, and on the
//! way in a field that still holds it is put back to the value the station
//! already has. A field the operator typed into carries what they typed; one
//! they emptied carries nothing, and clears it. No wire format changes, and an
//! older client works unchanged — it simply sends the marker back.

use sdroxide_types::{
    DeviceProbe, IcomNetConfig, KiwiConfig, NetworkConfig, PictureUploadConfig, ProbeTest,
    RadioConfig, StationConfig,
};

/// What a set secret is shown as. Eight bullets: in a password field it looks
/// like any other password, and nobody's real password is exactly this.
pub(crate) const KEPT_SECRET: &str =
    "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

/// Every secret in the network settings, always in the same order, so an
/// incoming copy and the station's own can be walked side by side.
fn network(n: &mut NetworkConfig) -> [&mut String; 10] {
    [
        &mut n.qrz.password,
        &mut n.hamqth.password,
        &mut n.eqsl.password,
        &mut n.clublog.password,
        &mut n.lotw.password,
        &mut n.qrz_logbook_key,
        &mut n.clublog_api_key,
        &mut n.wrl_api_key,
        &mut n.winlink.password,
        &mut n.wavelog.api_key,
    ]
}

fn picture_upload(p: &mut PictureUploadConfig) -> [&mut String; 1] {
    [&mut p.password]
}

fn icom(i: &mut IcomNetConfig) -> [&mut String; 1] {
    [&mut i.password]
}

fn kiwi(k: &mut KiwiConfig) -> [&mut String; 1] {
    [&mut k.password]
}

fn hide<const N: usize>(fields: [&mut String; N]) {
    for f in fields {
        if !f.is_empty() {
            *f = KEPT_SECRET.to_string();
        }
    }
}

/// Put back each field the client left as the marker. With nothing to put
/// back — the station has not announced its settings yet — the marker is not
/// a password either, so the field is cleared rather than saved as bullets.
fn restore<const N: usize>(incoming: [&mut String; N], current: Option<[&mut String; N]>) {
    match current {
        Some(current) => {
            for (i, c) in incoming.into_iter().zip(current) {
                if i == KEPT_SECRET {
                    *i = c.clone();
                }
            }
        }
        None => {
            for i in incoming {
                if i == KEPT_SECRET {
                    i.clear();
                }
            }
        }
    }
}

/// The station's settings as a client may see them.
pub(crate) fn hide_station(mut s: Box<StationConfig>) -> Box<StationConfig> {
    hide(network(&mut s.net));
    hide(picture_upload(&mut s.picture_upload));
    s
}

/// The radio's settings as a client may see them.
pub(crate) fn hide_radio(mut r: Box<RadioConfig>) -> Box<RadioConfig> {
    hide(icom(&mut r.icomnet));
    hide(kiwi(&mut r.kiwi));
    r
}

pub(crate) fn restore_network(n: &mut NetworkConfig, station: Option<&StationConfig>) {
    let mut held = station.map(|s| s.net.clone());
    restore(network(n), held.as_mut().map(network));
}

pub(crate) fn restore_picture_upload(p: &mut PictureUploadConfig, station: Option<&StationConfig>) {
    let mut held = station.map(|s| s.picture_upload.clone());
    restore(picture_upload(p), held.as_mut().map(picture_upload));
}

pub(crate) fn restore_radio(r: &mut RadioConfig, radio: Option<&RadioConfig>) {
    let mut held = radio.cloned();
    restore(icom(&mut r.icomnet), held.as_mut().map(|h| icom(&mut h.icomnet)));
    restore(kiwi(&mut r.kiwi), held.as_mut().map(|h| kiwi(&mut h.kiwi)));
}

/// A connection test carries the dialog's own copy of the Icom's settings,
/// password included — the marker, unless the operator typed a new one.
pub(crate) fn restore_probe(p: &mut DeviceProbe, radio: Option<&RadioConfig>) {
    if let DeviceProbe::Test(ProbeTest::IcomNet(cfg)) = p {
        let mut held = radio.map(|r| r.icomnet.clone());
        restore(icom(cfg), held.as_mut().map(icom));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn station() -> StationConfig {
        let mut s = StationConfig::default();
        s.net.qrz.user = "oe1abc".into();
        s.net.qrz.password = "qrz-secret".into();
        s.net.lotw.password = "lotw-secret".into();
        s.net.clublog_api_key = "cl-key".into();
        s.net.winlink.password = "wl-secret".into();
        s.net.wavelog.api_key = "wavelog-key".into();
        s.picture_upload.password = "ftp-secret".into();
        s
    }

    /// Nothing secret in what goes out, and a field that was never set is not
    /// dressed up as one that was.
    #[test]
    fn no_secret_leaves_the_station() {
        let out = hide_station(Box::new(station()));
        let text = format!("{out:?}");
        for secret in
            ["qrz-secret", "lotw-secret", "cl-key", "wl-secret", "wavelog-key", "ftp-secret"]
        {
            assert!(!text.contains(secret), "{secret} leaked");
        }
        assert_eq!(out.net.qrz.password, KEPT_SECRET);
        assert_eq!(out.net.qrz.user, "oe1abc", "only secrets are hidden");
        assert_eq!(out.net.hamqth.password, "", "an unset one stays unset");

        let mut radio = RadioConfig::default();
        radio.icomnet.password = "icom-secret".into();
        radio.kiwi.password = "kiwi-secret".into();
        let out = hide_radio(Box::new(radio));
        assert_eq!(
            (out.icomnet.password.as_str(), out.kiwi.password.as_str()),
            (KEPT_SECRET, KEPT_SECRET)
        );
    }

    /// What a client sends back after editing something else entirely: the
    /// markers become the station's own values again.
    #[test]
    fn an_untouched_secret_is_put_back() {
        let held = station();
        let mut edit = hide_station(Box::new(held.clone()));
        edit.net.spot_max_age_secs = 60;
        restore_network(&mut edit.net, Some(&held));
        restore_picture_upload(&mut edit.picture_upload, Some(&held));
        assert_eq!(edit.net.qrz.password, "qrz-secret");
        assert_eq!(edit.net.wavelog.api_key, "wavelog-key");
        assert_eq!(edit.picture_upload.password, "ftp-secret");
        assert_eq!(edit.net.spot_max_age_secs, 60);
    }

    #[test]
    fn a_typed_or_cleared_secret_is_taken_as_given() {
        let held = station();
        let mut edit = hide_station(Box::new(held.clone()));
        edit.net.qrz.password = "new-password".into();
        edit.net.lotw.password.clear();
        restore_network(&mut edit.net, Some(&held));
        assert_eq!(edit.net.qrz.password, "new-password");
        assert_eq!(edit.net.lotw.password, "");
        assert_eq!(edit.net.winlink.password, "wl-secret");
    }

    /// Before the station has said what it has, a marker is cleared, never
    /// saved as eight bullets.
    #[test]
    fn a_marker_with_nothing_to_restore_is_not_saved() {
        let mut n = NetworkConfig::default();
        n.qrz.password = KEPT_SECRET.into();
        restore_network(&mut n, None);
        assert_eq!(n.qrz.password, "");
    }

    #[test]
    fn radio_passwords_and_the_icom_test_are_put_back() {
        let mut held = RadioConfig::default();
        held.icomnet.password = "icom-secret".into();
        held.kiwi.password = "kiwi-secret".into();

        let mut edit = *hide_radio(Box::new(held.clone()));
        restore_radio(&mut edit, Some(&held));
        assert_eq!(edit.icomnet.password, "icom-secret");
        assert_eq!(edit.kiwi.password, "kiwi-secret");

        let mut probe = DeviceProbe::Test(ProbeTest::IcomNet(Box::new(
            hide_radio(Box::new(held.clone())).icomnet,
        )));
        restore_probe(&mut probe, Some(&held));
        let DeviceProbe::Test(ProbeTest::IcomNet(cfg)) = probe else { unreachable!() };
        assert_eq!(cfg.password, "icom-secret");
    }
}
