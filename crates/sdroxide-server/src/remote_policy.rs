//! What a remote client may not change on the machine the radio runs on.
//!
//! A remote client operates the radio: it tunes, transmits and edits the
//! station's settings, and every one of those is a [`Command`] the engine
//! takes from it exactly as from the local GUI. A handful of settings are not
//! about the radio at all but about the computer it is attached to — a program
//! it runs, a file it reads, a directory it writes into — and those are kept
//! to whoever sits at that computer. Handing them to the network would make a
//! remote-access password a login to the operating system: the T/R switch's
//! "external command" runs whatever it names.
//!
//! The rule is applied here, on the way in, rather than in the engine: the
//! engine does not know which of its commands came over the network, and the
//! local GUI must keep every one of them.

use sdroxide_types::Command;

use crate::Latest;

/// Why a command was refused, for the client to show.
pub(crate) type Refusal = String;

/// The command as it may reach the engine, or why it may not.
///
/// A settings block that carries one host setting among many is let through
/// with that one setting put back to what the station already has, so editing
/// the rest of the block from afar still works. The refusal, when there is one
/// alongside, says the host setting was not taken.
pub(crate) fn admit(cmd: Command, latest: &Latest) -> (Option<Command>, Option<Refusal>) {
    match cmd {
        // Runs a program on key-down and another on key-up. The commands stay
        // whatever the station has; the rest of the switch is the remote
        // operator's to set, including choosing the command link, which then
        // runs the station's own commands.
        Command::SetRelayConfig(mut cfg) => {
            let (tx, rx) = latest
                .station
                .as_ref()
                .map(|s| (s.relay.tx_cmd.clone(), s.relay.rx_cmd.clone()))
                .unwrap_or_default();
            let changed = cfg.tx_cmd != tx || cfg.rx_cmd != rx;
            (cfg.tx_cmd, cfg.rx_cmd) = (tx, rx);
            let why = changed.then(|| {
                "The T/R switch's transmit and receive commands run programs on the radio's \
                 computer, so they can only be set there. The rest of the switch was applied."
                    .to_string()
            });
            (Some(Command::SetRelayConfig(cfg)), why)
        }
        // Reads a file on the radio's computer by the name the client gave and
        // sends it — the client's own files are on another machine.
        Command::AtChatSendFile { .. } => (
            None,
            Some(
                "A file can only be sent from the radio's own computer: a remote client names \
                 a path on that machine, not on this one."
                    .to_string(),
            ),
        ),
        // Points the picture stores at any directory: received pictures are
        // written there, and the gallery reads and deletes in it.
        Command::SetPictureFolders(_) => (
            None,
            Some(
                "The picture folders are on the radio's computer and can only be set there.".into(),
            ),
        ),
        // A firmware image read off the radio's disk and loaded into the
        // receiver. Everything else in the radio's configuration is the remote
        // operator's.
        Command::SetRadioConfig { mut cfg, reopen } => {
            let kept =
                latest.radio.as_ref().map(|r| r.rx888.firmware_path.clone()).unwrap_or_default();
            let changed = cfg.rx888.firmware_path != kept;
            cfg.rx888.firmware_path = kept;
            let why = changed.then(|| {
                "The RX-888 firmware file is on the radio's computer and can only be set there. \
                 The rest of the radio's settings were applied."
                    .to_string()
            });
            (Some(Command::SetRadioConfig { cfg, reopen }), why)
        }
        other => (Some(other), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sdroxide_types::{PictureFolders, RadioConfig, RelayConfig, RelayLink, StationConfig};

    fn latest_with(tx: &str, rx: &str, firmware: &str) -> Latest {
        let mut station = StationConfig::default();
        station.relay.tx_cmd = tx.into();
        station.relay.rx_cmd = rx.into();
        let mut radio = RadioConfig::default();
        radio.rx888.firmware_path = firmware.into();
        Latest {
            station: Some(Box::new(station)),
            radio: Some(Box::new(radio)),
            ..Latest::default()
        }
    }

    #[test]
    fn a_remote_client_cannot_set_the_relay_commands() {
        let latest = latest_with("usbrelay 1_1=1", "usbrelay 1_1=0", "");
        let cfg = RelayConfig {
            link: RelayLink::Command,
            tx_cmd: "sh -c touch${IFS}/tmp/owned".into(),
            rx_cmd: "true".into(),
            ..RelayConfig::default()
        };
        let (cmd, why) = admit(Command::SetRelayConfig(Box::new(cfg)), &latest);
        let Some(Command::SetRelayConfig(got)) = cmd else { panic!("{cmd:?}") };
        assert_eq!(
            (got.tx_cmd.as_str(), got.rx_cmd.as_str()),
            ("usbrelay 1_1=1", "usbrelay 1_1=0")
        );
        assert_eq!(got.link, RelayLink::Command, "the rest of the block is applied");
        assert!(why.is_some());

        // Nothing announced yet: no commands at all, rather than the client's.
        let (cmd, _) = admit(
            Command::SetRelayConfig(Box::new(RelayConfig {
                tx_cmd: "evil".into(),
                ..RelayConfig::default()
            })),
            &Latest::default(),
        );
        let Some(Command::SetRelayConfig(got)) = cmd else { panic!() };
        assert!(got.tx_cmd.is_empty());
    }

    /// An edit that leaves the commands as the station has them is the
    /// ordinary case — the client was sent them — and is not complained about.
    #[test]
    fn an_edit_that_keeps_the_commands_passes_quietly() {
        let latest = latest_with("key", "unkey", "");
        let cfg =
            RelayConfig { tx_cmd: "key".into(), rx_cmd: "unkey".into(), ..RelayConfig::default() };
        let (cmd, why) = admit(Command::SetRelayConfig(Box::new(cfg)), &latest);
        assert!(matches!(cmd, Some(Command::SetRelayConfig(_))));
        assert!(why.is_none());
    }

    #[test]
    fn host_only_commands_are_refused() {
        let latest = Latest::default();
        for cmd in [
            Command::AtChatSendFile { to: "ALL".into(), path: "/home/op/.ssh/id_ed25519".into() },
            Command::SetPictureFolders(Box::new(PictureFolders {
                sstv: "/home/op/.config/autostart".into(),
                wefax: String::new(),
            })),
        ] {
            let (cmd, why) = admit(cmd, &latest);
            assert!(cmd.is_none());
            assert!(why.is_some());
        }
    }

    #[test]
    fn the_firmware_file_stays_the_stations() {
        let latest = latest_with("", "", "/opt/rx888/SDDC_FX3.img");
        let mut cfg = RadioConfig::default();
        cfg.rx888.firmware_path = "/etc/shadow".into();
        cfg.rx_audio_gain_db = 6.0;
        let (cmd, why) =
            admit(Command::SetRadioConfig { cfg: Box::new(cfg), reopen: true }, &latest);
        let Some(Command::SetRadioConfig { cfg, reopen }) = cmd else { panic!() };
        assert_eq!(cfg.rx888.firmware_path, "/opt/rx888/SDDC_FX3.img");
        assert_eq!(cfg.rx_audio_gain_db, 6.0);
        assert!(reopen);
        assert!(why.is_some());
    }

    #[test]
    fn everything_else_passes_untouched() {
        let (cmd, why) = admit(Command::SetPtt(true), &Latest::default());
        assert!(matches!(cmd, Some(Command::SetPtt(true))));
        assert!(why.is_none());
    }
}
