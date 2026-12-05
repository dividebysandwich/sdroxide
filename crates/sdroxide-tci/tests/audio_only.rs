//! A TCI server that streams no IQ — OpenX6X00 on a Xiegu X6100.
//!
//! The real one, probed live: its connect burst names no `iq_samplerate`, it
//! ignores `iq_samplerate` and `iq_start` without an echo or a frame, and it
//! echoes `audio_samplerate`, `rx_enable` and `audio_start` — after which RX
//! audio flows as 48 kHz stereo float32. The client must recognise that from
//! the echoes and run the receiver on that audio, with the rig's own VFO as
//! the frequency control; and a server that does echo `iq_samplerate` must
//! stay on IQ even with no rate in its burst, which is sdroxide's own server.
//!
//! Ports are in the 50101.. range (loopback 50051.., handshake 50081..,
//! multi_rx 50091..); a test whose port is unavailable skips rather than fails.

use std::net::TcpListener;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use sdroxide_tci::protocol as p;
use sdroxide_tci::{TciDevice, TciUpdate};
use sdroxide_types::Mode;
use tungstenite::Message;

/// OpenX6X00's connect burst, as captured from the radio (2026-11-30).
const X6100_BURST: &str = "protocol:ExpertSDR3,1.9;device:OpenX6X00;receive_only:false;\
trx_count:1;channels_count:1;vfo_limits:100000,55000000;if_limits:-48000,48000;\
modulations_list:lsb,usb,digl,digu,cw,cwr,am,nfm;audio_samplerate:48000;\
audio_stream_sample_type:float32;audio_stream_channels:2;audio_stream_samples:2048;\
vfo:0,0,7174000;modulation:0,lsb;rx_filter_band:0,-2900,-100;agc_mode:0,auto;\
rit_enable:0,false;rit_offset:0,0;rx_enable:0,true;tx_enable:0,true;lock:0,false;\
split_enable:0,false;drive:0,0;trx:0,false;cw_macros_speed:15;cw_keyer_speed:15;start;ready;";

/// Left and right of every RX audio frame the scripted rig sends: distinct,
/// so a client reading the wrong channel (or both) shows up.
const LEFT: f32 = 0.25;
const RIGHT: f32 = 0.75;

/// Where the rig's dial is moved "by hand" in the dial-follow check.
const KNOB_HZ: f64 = 7_150_000.0;

fn bind(port: u16) -> Option<TcpListener> {
    match TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => Some(l),
        Err(e) => {
            eprintln!("skip: cannot bind 127.0.0.1:{port} ({e})");
            None
        }
    }
}

/// A scripted rig. Every text command lands on `cmds`. Each is echoed except
/// the IQ ones when `has_iq` is false — OpenX6X00's behaviour. `audio_start`
/// is answered with RX audio, `iq_start` (when `has_iq`) with an IQ frame, and
/// `modulation:0,usb` with the echo followed by an unsolicited dial move, as
/// if the operator turned the rig's knob.
fn serve(listener: TcpListener, burst: &'static str, has_iq: bool, cmds: Sender<String>) {
    let (stream, _) = listener.accept().expect("accept");
    let mut ws = tungstenite::accept(stream).expect("server handshake");
    ws.send(Message::Text(burst.into())).expect("send burst");
    ws.get_ref().set_read_timeout(Some(Duration::from_millis(20))).ok();

    let audio = || {
        let stereo: Vec<f32> = (0..256).flat_map(|_| [LEFT, RIGHT]).collect();
        Message::Binary(p::build_binary(p::DataType::RxAudio, 0, 48_000, 2, &stereo).into())
    };
    loop {
        match ws.read() {
            Ok(Message::Text(t)) => {
                for cmd in t.as_str().split(';').map(str::trim).filter(|c| !c.is_empty()) {
                    let is_iq = cmd.starts_with("iq_");
                    let mut out = Vec::new();
                    if has_iq || !is_iq {
                        out.push(Message::Text(format!("{cmd};").into()));
                    }
                    match cmd {
                        "audio_start:0" => out.extend((0..3).map(|_| audio())),
                        "iq_start:0" if has_iq => {
                            out.push(Message::Binary(p::build_iq(96_000, 0, &[0.5; 128]).into()))
                        }
                        "modulation:0,usb" => {
                            out.push(Message::Text(format!("vfo:0,0,{};", KNOB_HZ as u64).into()))
                        }
                        _ => {}
                    }
                    let _ = cmds.send(cmd.to_string());
                    // A failed send is the client hanging up at teardown.
                    if !out.into_iter().all(|m| ws.send(m).is_ok()) {
                        return;
                    }
                }
            }
            Ok(Message::Close(_)) => return,
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => return,
        }
    }
}

/// Wait until the rig has seen `wanted`, logging everything into `log`.
fn expect_cmd(cmds: &Receiver<String>, log: &mut Vec<String>, wanted: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        while let Ok(c) = cmds.try_recv() {
            let hit = c == wanted;
            log.push(c);
            if hit {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("rig never received {wanted:?}; it saw {log:?}");
}

/// Everything an audio-only rig needs, in one scripted conversation: the
/// verdict, the audio itself, tuning through the VFO, the passband, an over
/// that borrows the dial for split, and the operator's own knob.
#[test]
fn an_audio_only_server_runs_on_its_rx_audio() {
    let Some(listener) = bind(50101) else { return };
    let (cmd_tx, cmds) = crossbeam_channel::unbounded();
    let server = std::thread::spawn(move || serve(listener, X6100_BURST, false, cmd_tx));
    let mut log = Vec::new();

    let started = Instant::now();
    let dev = TciDevice::connect("127.0.0.1:50101", 192_000.0).expect("connect");
    assert!(dev.audio_only(), "a server that drops the IQ request streams no IQ");
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "the audio_samplerate echo settles it; the probe should not run to its timeout"
    );
    assert_eq!(dev.sample_rate_hz(), 48_000.0, "the stream is the audio, at the audio rate");
    assert_eq!(dev.initial_vfo(0), Some(7_174_000.0), "the dial from the burst");

    let mut r0 = dev.rx(0).expect("attach rx 0");
    expect_cmd(&cmds, &mut log, "rx_enable:0,true");
    expect_cmd(&cmds, &mut log, "audio_start:0");

    // Channel 0 of each frame, as the real half of a sample.
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut got = Vec::new();
    let mut buf = [0.0f32; 512];
    while got.len() < 64 && Instant::now() < deadline {
        let n = r0.rx_read(&mut buf);
        got.extend_from_slice(&buf[..n]);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(got.len() >= 64, "no RX audio reached the ring");
    for pair in got.chunks_exact(2) {
        assert_eq!(pair, [LEFT, 0.0], "each sample is (left, 0)");
    }

    // Tuning moves the rig's VFO; there is no DDC centre to move.
    r0.set_center(7_100_000.0);
    expect_cmd(&cmds, &mut log, "vfo:0,0,7100000");
    r0.set_filter(-2800.0, -200.0);
    expect_cmd(&cmds, &mut log, "rx_filter_band:0,-2800,-200");

    // A split over borrows the dial and gives it back.
    r0.tx_begin(7_101_000.0);
    expect_cmd(&cmds, &mut log, "vfo:0,0,7101000");
    expect_cmd(&cmds, &mut log, "trx:0,true,tci");
    r0.tx_end();
    expect_cmd(&cmds, &mut log, "trx:0,false");
    expect_cmd(&cmds, &mut log, "vfo:0,0,7100000");

    // The operator turns the rig's knob, clear of our own commands' echoes.
    std::thread::sleep(Duration::from_millis(400));
    let _ = r0.poll_updates();
    r0.set_mode(Mode::Usb);
    expect_cmd(&cmds, &mut log, "modulation:0,usb");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut followed = false;
    while !followed && Instant::now() < deadline {
        followed = r0
            .poll_updates()
            .iter()
            .any(|u| matches!(u, TciUpdate::Freq(hz) if (*hz - KNOB_HZ).abs() < 1.0));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(followed, "the rig's own dial move must reach the engine");

    drop(r0);
    drop(dev);
    server.join().expect("server thread");
    log.extend(cmds.try_iter());

    // The audio stream is the receiver: never stopped for an over, never
    // restarted for one, and no IQ or DDC command ever sent after the probe.
    let count = |c: &str| log.iter().filter(|l| l.as_str() == c).count();
    assert_eq!(count("audio_start:0"), 1, "audio started once: {log:?}");
    assert_eq!(count("audio_stop:0"), 1, "audio stopped only at teardown: {log:?}");
    assert_eq!(log.last().map(String::as_str), Some("audio_stop:0"), "{log:?}");
    for bad in ["iq_start", "iq_stop", "dds:", "if:"] {
        assert!(!log.iter().any(|l| l.starts_with(bad)), "sent {bad}…: {log:?}");
    }
}

/// sdroxide's own TCI server names no IQ rate until some client asks for one,
/// but it echoes the request — that, not the burst, is what decides. A server
/// like that must stay on IQ.
#[test]
fn a_server_that_echoes_the_iq_rate_stays_on_iq() {
    let Some(listener) = bind(50102) else { return };
    let (cmd_tx, cmds) = crossbeam_channel::unbounded();
    let burst = "protocol:sdroxide,1.9;device:sdroxide;trx_count:1;ready;";
    let server = std::thread::spawn(move || serve(listener, burst, true, cmd_tx));
    let mut log = Vec::new();

    let dev = TciDevice::connect("127.0.0.1:50102", 96_000.0).expect("connect");
    assert!(!dev.audio_only(), "the iq_samplerate echo marks an IQ server");
    assert_eq!(dev.sample_rate_hz(), 96_000.0);
    let r0 = dev.rx(0).expect("attach rx 0");
    expect_cmd(&cmds, &mut log, "iq_start:0");
    assert!(!log.iter().any(|l| l == "audio_start:0"), "no audio stream on RX: {log:?}");

    drop(r0);
    drop(dev);
    server.join().expect("server thread");
}
