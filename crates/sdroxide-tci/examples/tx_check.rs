//! Key a TCI rig briefly with a 1 kHz tone, end to end through the real client:
//! the frequency and mode the rig is already on, the power it is already set
//! to. **This transmits.** It checks a rig's transmit path — that it keys on
//! `trx:0,true,tci`, takes our audio (and whether it paces it with
//! `TxChrono`s), and unkeys — on a server nothing else has been tried against.
//!
//! `cargo run -p sdroxide-tci --example tx_check -- host:port [seconds] --yes`
//!
//! Refuses without `--yes`, outside the HF and 6 m amateur bands, or for more
//! than 5 s. Never sends `drive:`. The wire log is on by default
//! (`RUST_LOG` overrides it).

use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use sdroxide_tci::TciDevice;

/// HF and 6 m amateur allocations, widest across the regions (Hz).
const BANDS: [(f64, f64); 11] = [
    (1_810_000.0, 2_000_000.0),
    (3_500_000.0, 4_000_000.0),
    (5_351_500.0, 5_366_500.0),
    (7_000_000.0, 7_300_000.0),
    (10_100_000.0, 10_150_000.0),
    (14_000_000.0, 14_350_000.0),
    (18_068_000.0, 18_168_000.0),
    (21_000_000.0, 21_450_000.0),
    (24_890_000.0, 24_990_000.0),
    (28_000_000.0, 29_700_000.0),
    (50_000_000.0, 54_000_000.0),
];
const TONE_HZ: f32 = 1000.0;
/// Half scale, the engine's digital-mode level: headroom for the rig's ALC.
const LEVEL: f32 = 0.5;
const BLOCK: usize = 480;

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sdroxide_tci=debug".into()),
        )
        .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let addr = args.first().cloned().unwrap_or_else(|| "127.0.0.1:50001".into());
    let secs: f64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(3.0);
    if !args.iter().any(|a| a == "--yes") {
        eprintln!("this keys the transmitter: add --yes");
        return;
    }
    if !(0.5..=5.0).contains(&secs) {
        eprintln!("0.5 to 5 seconds only");
        return;
    }

    let dev = TciDevice::connect(&addr, 48_000.0).expect("connect");
    println!(
        "device {} — {} at {} Hz",
        dev.device(),
        if dev.audio_only() { "audio-only" } else { "IQ" },
        dev.sample_rate_hz()
    );
    let Some(vfo) = dev.initial_vfo(0) else {
        eprintln!("the rig never reported its VFO; not keying blind");
        return;
    };
    let ok = BANDS.iter().any(|&(lo, hi)| vfo - 3000.0 >= lo && vfo + 3000.0 <= hi);
    println!("VFO A {:.3} kHz", vfo / 1e3);
    if !ok {
        eprintln!("not inside an amateur band (with 3 kHz margin); not keying");
        return;
    }
    let mut rx = dev.rx(0).expect("attach rx 0");

    // Let the stream settle and pick up the rig's mode and power report.
    let settle = Instant::now() + Duration::from_secs(1);
    let mut scratch = vec![0.0f32; 8192];
    while Instant::now() < settle {
        rx.rx_read(&mut scratch);
        for u in rx.poll_updates() {
            println!("  rig: {u:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }

    println!("=== KEY DOWN for {secs:.1} s ===");
    let start = Instant::now();
    rx.tx_begin(vfo);
    let mut phase = 0.0f32;
    let step = TAU * TONE_HZ / 48_000.0;
    let mut block = [0.0f32; BLOCK];
    let mut next = Instant::now();
    let mut written = 0usize;
    while start.elapsed().as_secs_f64() < secs {
        for s in block.iter_mut() {
            *s = LEVEL * phase.sin();
            phase = (phase + step) % TAU;
        }
        rx.tx_write(&block);
        written += BLOCK;
        rx.rx_read(&mut scratch);
        if let Some(t) = rx.poll_telemetry() {
            println!("  {:5.2}s telemetry {t:?}", start.elapsed().as_secs_f64());
        }
        next += Duration::from_millis(10);
        if let Some(d) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(d);
        }
    }
    // Let what is queued reach the rig, as TciSource::tx_drain does.
    let drain_by = Instant::now() + Duration::from_secs(2);
    while rx.tx_pending() > 0 && Instant::now() < drain_by {
        std::thread::sleep(Duration::from_millis(2));
    }
    std::thread::sleep(Duration::from_millis(40));
    rx.tx_end();
    println!(
        "=== KEY UP after {:.2} s; {written} samples ({:.2} s of tone) written ===",
        start.elapsed().as_secs_f64(),
        written as f64 / 48_000.0
    );
    std::thread::sleep(Duration::from_millis(500));
    for u in rx.poll_updates() {
        println!("  rig: {u:?}");
    }
    drop(rx);
    drop(dev);
}
