//! TCI wire format: text command builders, status parsing, the binary stream
//! header, and Rust `Mode` ↔ TCI modulation mapping.
//!
//! Binary layout confirmed against wfview's `tciserver.h` (Expert TCI SDK): a
//! 64-byte header of 16 little-endian u32 then interleaved little-endian f32.

use sdroxide_types::Mode;

/// Binary stream type (`type` header field).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataType {
    Iq,       // 0: server→client, interleaved I,Q f32
    RxAudio,  // 1: server→client, stereo L,R f32 @ 48 kHz
    TxAudio,  // 2: client→server, stereo L,R f32 @ 48 kHz
    TxChrono, // 3: server→client, TX pacing
    Other(u32),
}

impl DataType {
    pub fn from_u32(v: u32) -> DataType {
        match v {
            0 => DataType::Iq,
            1 => DataType::RxAudio,
            2 => DataType::TxAudio,
            3 => DataType::TxChrono,
            other => DataType::Other(other),
        }
    }
    pub fn to_u32(self) -> u32 {
        match self {
            DataType::Iq => 0,
            DataType::RxAudio => 1,
            DataType::TxAudio => 2,
            DataType::TxChrono => 3,
            DataType::Other(v) => v,
        }
    }
}

/// float32 sample format id.
pub const FORMAT_FLOAT32: u32 = 3;
/// Binary header size in bytes (16 × u32).
pub const HEADER_LEN: usize = 64;

/// Parsed binary stream header. `sample_rate`/`format` are parsed for
/// completeness but not currently consulted.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub receiver: u32,
    pub sample_rate: u32,
    pub format: u32,
    /// Number of f32 VALUES in the payload (2 × frames for stereo/complex).
    /// On a `TxChrono` (which carries no payload) this is the sample count the
    /// rig is asking us to send back in the matching `TxAudio` packet.
    pub length: u32,
    pub dtype: DataType,
    /// Channel count (2 = stereo). Zero on servers that leave it unset.
    pub channels: u32,
}

fn u32_le(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

/// Parse the 64-byte header from the start of a binary message.
pub fn parse_header(msg: &[u8]) -> Option<Header> {
    if msg.len() < HEADER_LEN {
        return None;
    }
    Some(Header {
        receiver: u32_le(msg, 0),
        sample_rate: u32_le(msg, 4),
        format: u32_le(msg, 8),
        length: u32_le(msg, 20),
        dtype: DataType::from_u32(u32_le(msg, 24)),
        channels: u32_le(msg, 28),
    })
}

/// Decode the little-endian f32 payload of a binary message (after the header),
/// appending to `out`. Honors the header's `length` (float count) when sane.
pub fn decode_f32_payload(msg: &[u8], header: &Header, out: &mut Vec<f32>) {
    let payload = &msg[HEADER_LEN..];
    let max = payload.len() / 4;
    let n = if header.length as usize <= max { header.length as usize } else { max };
    for c in payload[..n * 4].chunks_exact(4) {
        out.push(f32::from_le_bytes([c[0], c[1], c[2], c[3]]));
    }
}

/// Build any binary stream message: the 64-byte header followed by `payload` as
/// little-endian f32.
///
/// `payload` is the already-interleaved float stream (I,Q for IQ; L,R for
/// audio) and `channels` must match that interleave — the peer derives the
/// frame count as `length / channels`, so a zero there makes the packet
/// undecodable. Pass an empty `payload` for a header-only message (a chrono).
pub fn build_binary(
    dtype: DataType,
    receiver: u32,
    sample_rate: u32,
    channels: u32,
    payload: &[f32],
) -> Vec<u8> {
    let mut buf = Vec::with_capacity(HEADER_LEN + payload.len() * 4);
    let mut hdr = [0u32; 16];
    hdr[0] = receiver;
    hdr[1] = sample_rate;
    hdr[2] = FORMAT_FLOAT32;
    hdr[5] = payload.len() as u32; // length = float count
    hdr[6] = dtype.to_u32();
    hdr[7] = channels;
    for w in hdr {
        buf.extend_from_slice(&w.to_le_bytes());
    }
    for &s in payload {
        buf.extend_from_slice(&s.to_le_bytes());
    }
    buf
}

/// Build a `TxAudio` binary message from mono 48 kHz audio, duplicating each
/// sample to both stereo channels.
pub fn build_tx_audio(sample_rate: u32, receiver: u32, mono: &[f32]) -> Vec<u8> {
    build_binary(DataType::TxAudio, receiver, sample_rate, 2, &dup_stereo(mono))
}

/// Build an `Iq` binary message. `iq` is already interleaved I,Q — the two
/// "channels" of an IQ stream.
pub fn build_iq(sample_rate: u32, receiver: u32, iq: &[f32]) -> Vec<u8> {
    build_binary(DataType::Iq, receiver, sample_rate, 2, iq)
}

/// Build an `RxAudio` binary message from mono audio, duplicating each sample
/// to both stereo channels (the mirror of [`build_tx_audio`]).
pub fn build_rx_audio(sample_rate: u32, receiver: u32, mono: &[f32]) -> Vec<u8> {
    build_binary(DataType::RxAudio, receiver, sample_rate, 2, &dup_stereo(mono))
}

/// Build a `TxChrono`: a header-only request for `frames` more stereo frames of
/// TX audio. The count travels in `length`, which is across all channels.
pub fn build_chrono(sample_rate: u32, receiver: u32, frames: u32) -> Vec<u8> {
    let mut msg = build_binary(DataType::TxChrono, receiver, sample_rate, 2, &[]);
    // Header-only: `length` is the request, not a payload size.
    msg[20..24].copy_from_slice(&(frames * 2).to_le_bytes());
    msg
}

/// Duplicate each mono sample into an interleaved L,R pair.
fn dup_stereo(mono: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(mono.len() * 2);
    for &s in mono {
        out.push(s);
        out.push(s);
    }
    out
}

// --- Text commands (lowercase, ';'-terminated) ---

pub fn dds(rx: u32, hz: f64) -> String {
    format!("dds:{rx},{};", hz.round() as i64)
}
pub fn if_offset(rx: u32, channel: u32, hz: f64) -> String {
    format!("if:{rx},{channel},{};", hz.round() as i64)
}
pub fn vfo(rx: u32, channel: u32, hz: f64) -> String {
    format!("vfo:{rx},{channel},{};", hz.round() as i64)
}
pub fn modulation(rx: u32, mode: &str) -> String {
    format!("modulation:{rx},{mode};")
}
pub fn trx(rx: u32, on: bool, tci_source: bool) -> String {
    if on && tci_source { format!("trx:{rx},true,tci;") } else { format!("trx:{rx},{on};") }
}
pub fn iq_samplerate(hz: u32) -> String {
    format!("iq_samplerate:{hz};")
}
pub fn iq_start(rx: u32) -> String {
    format!("iq_start:{rx};")
}
pub fn iq_stop(rx: u32) -> String {
    format!("iq_stop:{rx};")
}
/// Enable the audio stream for `rx`. The TX-audio path rides this stream (it is
/// separate from the wideband IQ stream), so it must be started before keying
/// with the TCI audio source or the rig ignores the `TxAudio` packets.
pub fn audio_start(rx: u32) -> String {
    format!("audio_start:{rx};")
}
pub fn audio_stop(rx: u32) -> String {
    format!("audio_stop:{rx};")
}
/// Sample rate for the audio stream (both RX audio and the TX audio we send).
pub fn audio_samplerate(hz: u32) -> String {
    format!("audio_samplerate:{hz};")
}
/// TX drive / output power, 0..100 %.
pub fn drive(rx: u32, percent: u32) -> String {
    format!("drive:{rx},{};", percent.min(100))
}
/// TUNE drive / output power, 0..100 %.
pub fn tune_drive(rx: u32, percent: u32) -> String {
    format!("tune_drive:{rx},{};", percent.min(100))
}
/// Enable/disable periodic TX telemetry (forward/reverse power + SWR) broadcast
/// during transmit. ExpertSDR2/TCI only pushes `tx_sensors:` (and `tx_swr:` /
/// `tx_power:`) once this is turned on; without it no TX metering arrives.
pub fn tx_sensors_enable(on: bool) -> String {
    format!("tx_sensors_enable:{on};")
}
pub fn rx_enable(rx: u32, on: bool) -> String {
    format!("rx_enable:{rx},{on};")
}
pub fn mute(rx: u32, on: bool) -> String {
    format!("mute:{rx},{on};")
}
/// Master AF level, -60..0 dB (TCI's volume is global, not per receiver).
pub fn volume(db: i32) -> String {
    format!("volume:{};", db.clamp(-60, 0))
}
pub fn split_enable(rx: u32, on: bool) -> String {
    format!("split_enable:{rx},{on};")
}
/// Hand `text` to the rig's own CW keyer. The radio keys itself for the
/// length of the message — no `trx:` around it. TCI reserves `:` `,` `;`, so
/// they travel as `^` `~` `*`, which the rig turns back (the escape ftl/tci
/// and ExpertSDR's own macro tools use).
pub fn cw_macros(rx: u32, text: &str) -> String {
    let text: String = text
        .chars()
        .map(|c| match c {
            ':' => '^',
            ',' => '~',
            ';' => '*',
            c => c,
        })
        .collect();
    format!("cw_macros:{rx},{text};")
}
/// Stop a CW message part way through.
pub fn cw_macros_stop() -> &'static str {
    "cw_macros_stop;"
}
/// The rig keyer's speed, in words per minute.
pub fn cw_macros_speed(wpm: u32) -> String {
    format!("cw_macros_speed:{wpm};")
}
pub fn tune(rx: u32, on: bool) -> String {
    format!("tune:{rx},{on};")
}
/// The receive filter's edges in Hz from the carrier, signed: LSB sits below
/// zero (`rx_filter_band:0,-2900,-100;`), which is also how the engine holds a
/// passband, so the two pass straight through.
pub fn rx_filter_band(rx: u32, lo_hz: f64, hi_hz: f64) -> String {
    format!("rx_filter_band:{rx},{},{};", lo_hz.round() as i64, hi_hz.round() as i64)
}

// --- Server → client only: the status burst sent on connect, plus telemetry.
// A client that never receives these (or receives them malformed) typically
// gives up silently, so they are emitted in full even where sdroxide has no
// meaningful value to report.

/// `protocol:<name>,<version>;` — the first line of the burst.
pub fn protocol_line(name: &str, version: &str) -> String {
    format!("protocol:{name},{version};")
}
pub fn device(name: &str) -> String {
    format!("device:{name};")
}
pub fn receive_only(on: bool) -> String {
    format!("receive_only:{on};")
}
/// Number of independent receivers ("transceivers" in TCI terms).
pub fn trx_count(n: u32) -> String {
    format!("trx_count:{n};")
}
/// VFO channels per receiver (2 = VFO A and B).
pub fn channels_count(n: u32) -> String {
    format!("channels_count:{n};")
}
pub fn vfo_limits(lo_hz: f64, hi_hz: f64) -> String {
    format!("vfo_limits:{},{};", lo_hz.round() as i64, hi_hz.round() as i64)
}
/// Range the VFO may be offset from the IQ stream centre.
pub fn if_limits(lo_hz: f64, hi_hz: f64) -> String {
    format!("if_limits:{},{};", lo_hz.round() as i64, hi_hz.round() as i64)
}
pub fn modulations_list(modes: &[&str]) -> String {
    format!("modulations_list:{};", modes.join(","))
}
/// Every mode sdroxide can be put into over TCI, in the order clients expect.
pub const MODULATIONS: [&str; 10] =
    ["lsb", "usb", "cw", "am", "sam", "nfm", "wfm", "digu", "digl", "dsb"];
/// Streams are live.
pub fn start() -> &'static str {
    "start;"
}
/// End of the status burst — clients block on this, so it must come last.
pub fn ready() -> &'static str {
    "ready;"
}
/// Periodic TX metering: `tx_sensors:<trx>,<mic dB>,<fwd W>,<rev W>,<SWR>;`.
/// Only sent once the client has asked for it with `tx_sensors_enable:true;`.
pub fn tx_sensors(trx: u32, mic_db: f32, fwd_w: f32, rev_w: f32, swr: f32) -> String {
    format!("tx_sensors:{trx},{mic_db:.1},{fwd_w:.1},{rev_w:.1},{swr:.2};")
}

/// Split a text frame into `(command, args)` pairs (command lowercased, args as
/// the raw remainder). Handles multiple `;`-separated commands per frame.
pub fn parse_status(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in text.split(';') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        match part.split_once(':') {
            Some((cmd, args)) => out.push((cmd.trim().to_lowercase(), args.trim().to_string())),
            None => out.push((part.to_lowercase(), String::new())),
        }
    }
    out
}

/// TCI modulation string for a Rust `Mode` (FT8/FT4 → digu).
pub fn mode_to_tci(mode: Mode) -> &'static str {
    match mode {
        Mode::Lsb => "lsb",
        Mode::Usb | Mode::Sstv | Mode::Wefax | Mode::Navtex | Mode::RfPaint => "usb",
        Mode::Cw => "cw",
        // TCI has no DRM modulation; AM is the nearest, for the same
        // reason as the hamlib mapping.
        Mode::Am | Mode::Drm | Mode::Acars => "am",
        Mode::Sam => "sam",
        // RIFP centres on the dial and swings ±4 kHz, and VHF packet and
        // VHF SSTV frequency-modulate it too: FM, not a sideband.
        Mode::Nfm | Mode::Rifp | Mode::Packet | Mode::Aprs | Mode::SstvFm | Mode::RttyFm => "nfm",
        // ExpertSDR has no ADS-B mode either; wide FM is the nearest thing a
        // client can be told without inventing a name it would reject.
        Mode::Wfm | Mode::Adsb | Mode::Vdl2 | Mode::Ais | Mode::HdRadio => "wfm",
        Mode::Digu
        | Mode::Ft8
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
        | Mode::Rtty
        | Mode::Olivia
        | Mode::Thor
        | Mode::Contestia
        | Mode::DominoEx
        | Mode::Mfsk
        | Mode::Mt63
        | Mode::Fsq
        | Mode::Hell
        | Mode::PacketHf
        | Mode::Mercury
        | Mode::Data2g
        | Mode::AtChat
        | Mode::Jtty
        | Mode::Rade => "digu",
        Mode::Digl => "digl",
        Mode::Dsb => "dsb",
        // TCI has no independent-sideband modulation; both sidebands is what
        // DSB asks the radio for, which is the filter this wants.
        Mode::Isb => "dsb",
        Mode::Spec | Mode::Hfdl => "usb",
    }
}

/// Rust `Mode` for a TCI modulation string (used to follow rig mode changes).
pub fn tci_to_mode(s: &str) -> Option<Mode> {
    Some(match s.trim().to_lowercase().as_str() {
        "lsb" => Mode::Lsb,
        "usb" => Mode::Usb,
        "cw" => Mode::Cw,
        "am" => Mode::Am,
        "sam" => Mode::Sam,
        "nfm" | "fm" => Mode::Nfm,
        "wfm" => Mode::Wfm,
        "digu" => Mode::Digu,
        "digl" => Mode::Digl,
        "dsb" => Mode::Dsb,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CW goes to the rig's keyer with TCI's reserved characters escaped
    /// (#1054).
    #[test]
    fn cw_commands() {
        assert_eq!(cw_macros(0, "CQ TEST DL1ABC"), "cw_macros:0,CQ TEST DL1ABC;");
        assert_eq!(cw_macros(0, "5NN, 73; DE:K"), "cw_macros:0,5NN~ 73* DE^K;");
        assert_eq!(cw_macros_stop(), "cw_macros_stop;");
        assert_eq!(cw_macros_speed(24), "cw_macros_speed:24;");
    }

    #[test]
    fn commands() {
        assert_eq!(dds(0, 14_074_000.0), "dds:0,14074000;");
        assert_eq!(if_offset(0, 0, -1500.0), "if:0,0,-1500;");
        assert_eq!(vfo(0, 1, 7_100_000.0), "vfo:0,1,7100000;");
        assert_eq!(modulation(0, "usb"), "modulation:0,usb;");
        assert_eq!(trx(0, true, true), "trx:0,true,tci;");
        assert_eq!(trx(0, false, true), "trx:0,false;");
        assert_eq!(iq_samplerate(192000), "iq_samplerate:192000;");
        assert_eq!(iq_start(0), "iq_start:0;");
        assert_eq!(audio_samplerate(48_000), "audio_samplerate:48000;");
        assert_eq!(audio_start(0), "audio_start:0;");
        assert_eq!(audio_stop(0), "audio_stop:0;");
        assert_eq!(drive(0, 40), "drive:0,40;");
        assert_eq!(drive(0, 250), "drive:0,100;"); // clamped to 100 %
        assert_eq!(tune_drive(0, 10), "tune_drive:0,10;");
        assert_eq!(tx_sensors_enable(true), "tx_sensors_enable:true;");
        assert_eq!(tx_sensors_enable(false), "tx_sensors_enable:false;");
    }

    #[test]
    fn server_burst_commands() {
        assert_eq!(protocol_line("sdroxide", "1.9"), "protocol:sdroxide,1.9;");
        assert_eq!(device("sdroxide"), "device:sdroxide;");
        assert_eq!(receive_only(false), "receive_only:false;");
        assert_eq!(trx_count(2), "trx_count:2;");
        assert_eq!(channels_count(2), "channels_count:2;");
        assert_eq!(vfo_limits(0.0, 600_000_000.0), "vfo_limits:0,600000000;");
        assert_eq!(if_limits(-96_000.0, 96_000.0), "if_limits:-96000,96000;");
        assert_eq!(
            modulations_list(&MODULATIONS),
            "modulations_list:lsb,usb,cw,am,sam,nfm,wfm,digu,digl,dsb;"
        );
        assert_eq!(start(), "start;");
        assert_eq!(ready(), "ready;");
        assert_eq!(mute(0, true), "mute:0,true;");
        assert_eq!(volume(-20), "volume:-20;");
        assert_eq!(volume(-99), "volume:-60;"); // clamped to the TCI range
        assert_eq!(volume(12), "volume:0;");
        assert_eq!(split_enable(0, true), "split_enable:0,true;");
        assert_eq!(tune(0, false), "tune:0,false;");
        assert_eq!(tx_sensors(0, -12.0, 55.0, 1.5, 1.25), "tx_sensors:0,-12.0,55.0,1.5,1.25;");
    }

    #[test]
    fn server_binary_builders() {
        // IQ: the payload is already interleaved, so it is copied verbatim.
        let iq = [1.0f32, -1.0, 0.5, -0.5];
        let pkt = build_iq(96_000, 0, &iq);
        let h = parse_header(&pkt).expect("header");
        assert_eq!(h.dtype, DataType::Iq);
        assert_eq!(h.sample_rate, 96_000);
        assert_eq!(h.length, 4);
        assert_eq!(h.channels, 2);
        let mut out = Vec::new();
        decode_f32_payload(&pkt, &h, &mut out);
        assert_eq!(out, iq);

        // RX audio: mono in, stereo-duplicated out.
        let pkt = build_rx_audio(48_000, 0, &[0.25, -0.5]);
        let h = parse_header(&pkt).expect("header");
        assert_eq!(h.dtype, DataType::RxAudio);
        assert_eq!(h.length, 4);
        assert_eq!(h.channels, 2);
        let mut out = Vec::new();
        decode_f32_payload(&pkt, &h, &mut out);
        assert_eq!(out, [0.25, 0.25, -0.5, -0.5]);

        // Chrono: header only, `length` = frames across both channels.
        let pkt = build_chrono(48_000, 0, 1024);
        assert_eq!(pkt.len(), HEADER_LEN);
        let h = parse_header(&pkt).expect("header");
        assert_eq!(h.dtype, DataType::TxChrono);
        assert_eq!(h.length, 2048);
        assert_eq!(h.channels, 2);
    }

    #[test]
    fn status_parsing() {
        let s = parse_status("protocol:ExpertSDR3,1.8;device:SunSDR2PRO;ready;");
        assert_eq!(s.len(), 3);
        assert_eq!(s[0], ("protocol".into(), "ExpertSDR3,1.8".into()));
        assert_eq!(s[1], ("device".into(), "SunSDR2PRO".into()));
        assert_eq!(s[2], ("ready".into(), "".into()));
    }

    #[test]
    fn header_and_payload_roundtrip() {
        // Build a TxAudio packet from mono, then parse it back as a stream.
        let mono = [0.25f32, -0.5, 0.75];
        let pkt = build_tx_audio(48_000, 0, &mono);
        let h = parse_header(&pkt).expect("header");
        assert_eq!(h.dtype, DataType::TxAudio);
        assert_eq!(h.sample_rate, 48_000);
        assert_eq!(h.format, FORMAT_FLOAT32);
        assert_eq!(h.length, 6); // 3 mono → 6 stereo floats
        // The rig divides length by channels to get the frame count, so this
        // must be 2 — a zero here makes the packet undecodable.
        assert_eq!(h.channels, 2);
        let mut out = Vec::new();
        decode_f32_payload(&pkt, &h, &mut out);
        assert_eq!(out.len(), 6);
        // stereo-duplicated
        assert!((out[0] - 0.25).abs() < 1e-6 && (out[1] - 0.25).abs() < 1e-6);
        assert!((out[2] + 0.5).abs() < 1e-6 && (out[3] + 0.5).abs() < 1e-6);
    }

    #[test]
    fn chrono_header_parses() {
        // A chrono is header-only: it asks for `length` samples across all
        // channels, i.e. length / channels frames (2048/2 = 1024 @ 48 kHz).
        let mut hdr = [0u32; 16];
        hdr[1] = 48_000;
        hdr[2] = FORMAT_FLOAT32;
        hdr[5] = 2048;
        hdr[6] = DataType::TxChrono.to_u32();
        hdr[7] = 2;
        let msg: Vec<u8> = hdr.iter().flat_map(|w| w.to_le_bytes()).collect();
        let h = parse_header(&msg).expect("header");
        assert_eq!(h.dtype, DataType::TxChrono);
        assert_eq!(h.length, 2048);
        assert_eq!(h.channels, 2);
    }

    #[test]
    fn datatype_roundtrip() {
        for v in 0..4u32 {
            assert_eq!(DataType::from_u32(v).to_u32(), v);
        }
    }

    #[test]
    fn mode_mapping() {
        assert_eq!(mode_to_tci(Mode::Usb), "usb");
        assert_eq!(mode_to_tci(Mode::Ft8), "digu");
        assert_eq!(tci_to_mode("LSB"), Some(Mode::Lsb));
        assert_eq!(tci_to_mode("digu"), Some(Mode::Digu));
        assert_eq!(tci_to_mode("bogus"), None);
    }
}
