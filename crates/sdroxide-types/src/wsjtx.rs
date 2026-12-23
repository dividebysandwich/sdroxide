use serde::{Deserialize, Serialize};

/// WSJT-X UDP broadcast configuration (`wsjtx.json`).
///
/// This is sdroxide *being* WSJT-X for the logging ecosystem: GridTracker,
/// JTAlert, N1MM+ and Log4OM all learn about decodes and contacts from the
/// datagrams WSJT-X sends to UDP 2237. It complements [`crate::RigctldConfig`]
/// and [`crate::TciServerConfig`], which offer control surfaces — this one is
/// output only, and nothing on the socket can touch the radio.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WsjtxConfig {
    /// Off by default: broadcasting where the station is and who it works is
    /// the operator's decision, even on the loopback interface.
    pub enabled: bool,
    /// Where to send. `127.0.0.1` reaches clients on this machine; a LAN
    /// address or a multicast group (`224.0.0.1`) reaches others.
    pub host: String,
    /// 2237 is the port every client defaults to.
    pub port: u16,
    /// The name clients see. Some loggers only accept traffic identifying
    /// itself as `WSJT-X`, which is why that — and not `sdroxide` — is the
    /// default.
    pub id: String,
    /// The N1MM+ contactinfo broadcast, which is a second dialect of the same
    /// idea (issue #337). Carried here rather than in a file of its own: it is
    /// the same setting — "tell my loggers what I worked" — and one page, one
    /// file and one command is what that should cost. Appended, as the wire
    /// requires.
    #[serde(default)]
    pub n1mm: N1mmConfig,
    /// The CW panel's decoded text, sent as plain UTF-8 over UDP as it is
    /// copied. A third output of the same kind — "tell my other programs
    /// what I heard" — so it lives on the same page and in the same file.
    /// Appended, as the wire requires.
    #[serde(default)]
    pub cw_text: CwTextConfig,
    /// 96 kHz of I/Q for MAP65 and QMAP (issue #1065). Output only and over
    /// UDP like the rest of this page. Appended, as the wire requires.
    #[serde(default)]
    pub map65: Map65Config,
}

impl Default for WsjtxConfig {
    fn default() -> Self {
        WsjtxConfig {
            enabled: false,
            host: "127.0.0.1".into(),
            port: 2237,
            id: "WSJT-X".into(),
            n1mm: N1mmConfig::default(),
            cw_text: CwTextConfig::default(),
            map65: Map65Config::default(),
        }
    }
}

impl WsjtxConfig {
    pub fn addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// N1MM+ "contactinfo" UDP broadcast configuration, carried inside
/// [`WsjtxConfig`]'s file (issue #337).
///
/// A second dialect for the same purpose: a logger that does not speak WSJT-X's
/// protocol may well speak N1MM's, and the World Radio League's own desktop
/// bridge listens for both. N1MM sends one XML datagram per logged contact —
/// there is no decode stream and no status, so this is the logging half alone.
///
/// Its own destination rather than the WSJT-X one, because they are different
/// programs on different ports: 12060 is what N1MM's documentation recommends,
/// where WSJT-X's clients sit on 2237.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct N1mmConfig {
    /// Off by default, for the reason [`WsjtxConfig::enabled`] gives.
    pub enabled: bool,
    /// Where to send. N1MM's own documentation suggests `127.0.0.1` for this
    /// machine and a subnet broadcast (`192.168.1.255`) for the rest of a
    /// contest network.
    pub host: String,
    /// 12060, the port N1MM's documentation recommends.
    pub port: u16,
    /// What N1MM calls the `StationName`: the name of the computer that sent
    /// the packet. Loggers show it to tell one position of a multi-operator
    /// station from another.
    pub station: String,
}

impl Default for N1mmConfig {
    fn default() -> Self {
        N1mmConfig {
            enabled: false,
            host: "127.0.0.1".into(),
            port: 12_060,
            station: "SDROXIDE".into(),
        }
    }
}

impl N1mmConfig {
    pub fn addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

/// Decoded CW over UDP: the CW panel's copy, as plain UTF-8 datagrams, each
/// holding the text settled since the last one.
///
/// For the programs that want the copy rather than a contact — a station
/// controller showing it beside the rig's own display, a logger's CW window,
/// a script. No framing and no protocol: a listener reads datagrams and
/// appends them, which is what `nc -ul 9999` shows. SDRangel's Morse decoder
/// sends its copy the same way to the same default port, so a listener
/// written for one serves the other.
///
/// Only settled text is sent. The tail the neural decoder has not yet settled
/// on, which the panel shows and then revises, is not, so nothing sent is
/// ever taken back.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CwTextConfig {
    /// Off by default, for the reason [`WsjtxConfig::enabled`] gives.
    pub enabled: bool,
    /// Where to send. `127.0.0.1` reaches programs on this machine.
    pub host: String,
    /// 9999, SDRangel's Morse decoder's default.
    pub port: u16,
}

impl Default for CwTextConfig {
    fn default() -> Self {
        CwTextConfig { enabled: false, host: "127.0.0.1".into(), port: 9999 }
    }
}

impl CwTextConfig {
    /// The destination as the sender spells it — trimmed, and 127.0.0.1 for a
    /// blank host — so the engine rebuilds the socket only on a real change.
    pub fn addr(&self) -> String {
        let host = self.host.trim();
        format!("{}:{}", if host.is_empty() { "127.0.0.1" } else { host }, self.port)
    }
}

/// I/Q for MAP65 and QMAP, the wideband JT65/Q65 decoders used for EME, in the
/// Linrad "timf2" network format both read (issue #1065).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Map65Config {
    /// Off by default, for the reason [`WsjtxConfig::enabled`] gives.
    pub enabled: bool,
    /// Where to send. `127.0.0.1` reaches a decoder on this machine.
    pub host: String,
    /// 50004: MAP65's and QMAP's own default, and the port Linrad sends timf2
    /// on (its base port 50000 plus 4).
    pub port: u16,
    /// Centre of the 96 kHz window, in kHz; 0 follows the dial. Whole kHz
    /// because MAP65 rounds the centre it is told to one, and would report
    /// every signal off by the remainder.
    pub center_khz: u32,
    /// Level trim, dB. At 0 a full-scale signal is 32768, the 16-bit scale
    /// MAP65 thinks in; its manual asks for about 30 dB of receiver noise.
    pub gain_db: f32,
}

impl Default for Map65Config {
    fn default() -> Self {
        Map65Config {
            enabled: false,
            host: "127.0.0.1".into(),
            port: 50_004,
            center_khz: 0,
            gain_db: 0.0,
        }
    }
}

impl Map65Config {
    /// The destination as the sender spells it — see [`CwTextConfig::addr`].
    pub fn addr(&self) -> String {
        let host = self.host.trim();
        format!("{}:{}", if host.is_empty() { "127.0.0.1" } else { host }, self.port)
    }
}
