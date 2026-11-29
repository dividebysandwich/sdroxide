//! HFDL auto-follow belongs to HFDL mode. The lane keeps decoding in any mode,
//! but a hop moves the active dial, so leaving HFDL for USB, AM or DRM with
//! AUTO still on used to let it carry the new mode's dial off to the next HFDL
//! band every 100 s dwell — with the panel that holds the AUTO chip out of
//! sight. On the RSPdx a DRM station on VFO B went 4 654 → 3 007 → 2 941 →
//! 21 928 kHz with nobody touching it.
//!
//! The hop itself waits out a 100 s dwell, too long for a test, so this checks
//! the state that leads to it: the engine reports auto-follow on the status
//! while in HFDL, and stops — no follow, and the dial left where it is — once
//! the mode is something else.

use std::time::{Duration, Instant};

use sdroxide_radio::{AudioParams, Complex32, EngineConfig, IqSource, Result, rtrb, start_engine};
use sdroxide_types::{Command, DeviceCaps, HfdlSettings, Mode, RadioEvent, RxId, Vfo};

const RATE: f64 = 2_000_000.0;

/// An HF front end: 2 Msps, tunes anywhere below 30 MHz, a little DC only.
struct Rig {
    center: f64,
}

impl IqSource for Rig {
    fn sample_rate(&self) -> f64 {
        RATE
    }
    fn center_hz(&self) -> f64 {
        self.center
    }
    fn set_center_hz(&mut self, hz: f64) -> Result<()> {
        self.center = hz;
        Ok(())
    }
    fn read(&mut self, buf: &mut [Complex32]) -> Result<usize> {
        std::thread::sleep(Duration::from_millis(5));
        let n = buf.len().min(8192);
        buf[..n].fill(Complex32::new(0.01, 0.0));
        Ok(n)
    }
    fn describe(&self) -> String {
        "mock HF receiver".into()
    }
}

fn caps() -> DeviceCaps {
    DeviceCaps {
        driver: "bench".into(),
        label: "bench front end".into(),
        rx_channels: 1,
        sample_rates: vec![RATE],
        freq_ranges_rx: vec![(10_000.0, 30_000_000.0)],
        ..DeviceCaps::default()
    }
}

/// `SetHfdlConfig` and the decoder's system table write to the config
/// directory; keep them out of the operator's real one.
fn isolate_config() {
    let root = std::env::temp_dir().join(format!("sdroxide-hfdl-follow-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    unsafe { std::env::set_var("SDROXIDE_CONFIG_DIR", &root) };
}

/// What the engine said over `ms`: whether any HFDL status carried a follow
/// report and whether any carried none. The state is published only when it
/// changes, so the active dial is carried in `dial` from one watch to the next.
struct Seen {
    follow: bool,
    no_follow: bool,
    statuses: u32,
}

fn watch(
    h: &sdroxide_radio::EngineHandles,
    audio: &mut rtrb::Consumer<f32>,
    dial: &mut f64,
    ms: u64,
) -> Seen {
    let mut seen = Seen { follow: false, no_follow: false, statuses: 0 };
    let deadline = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < deadline {
        while let Ok(ev) = h.event_rx.try_recv() {
            match ev {
                RadioEvent::HfdlStatus(s) => {
                    seen.statuses += 1;
                    if s.follow.is_some() {
                        seen.follow = true;
                    } else {
                        seen.no_follow = true;
                    }
                }
                RadioEvent::State(s) => *dial = s.active_freq_hz(),
                _ => {}
            }
        }
        while audio.pop().is_ok() {}
        std::thread::sleep(Duration::from_millis(20));
    }
    seen
}

#[test]
fn auto_follow_stops_when_the_mode_leaves_hfdl() {
    isolate_config();
    let (producer, mut audio) = rtrb::RingBuffer::<f32>::new(1 << 16);
    let mut h = start_engine(
        Box::new(Rig { center: 21_931_000.0 }),
        caps(),
        EngineConfig {
            remember_session: false,
            audio: Some(AudioParams { producer, out_rate: 48_000.0 }),
            ..Default::default()
        },
    );
    let send = |c| h.cmd_tx.send(c).unwrap();
    let mut dial_now = 0.0;

    send(Command::SetMode { rx: RxId::Main, mode: Mode::Hfdl });
    send(Command::SetHfdlConfig(HfdlSettings {
        enabled: true,
        auto_follow: true,
        ..HfdlSettings::default()
    }));
    let in_hfdl = watch(&h, &mut audio, &mut dial_now, 2_500);
    assert!(in_hfdl.statuses > 0, "the HFDL lane never reported");
    assert!(in_hfdl.follow, "in HFDL with AUTO on, auto-follow should be running");

    // Off to a broadcast station, AUTO still on and the lane still decoding.
    let dial = 9_570_000.0;
    send(Command::SetMode { rx: RxId::Main, mode: Mode::Am });
    send(Command::SetVfo { vfo: Vfo::A, hz: dial });
    watch(&h, &mut audio, &mut dial_now, 500); // let the switch land
    let in_am = watch(&h, &mut audio, &mut dial_now, 2_500);
    assert!(in_am.statuses > 0, "the lane should keep decoding outside HFDL");
    assert!(!in_am.follow, "auto-follow kept running in AM, free to move the dial");
    assert!(in_am.no_follow);
    assert!((dial_now - dial).abs() < 1.0, "the AM dial moved to {dial_now}");

    // Back in HFDL it picks up again.
    send(Command::SetMode { rx: RxId::Main, mode: Mode::Hfdl });
    watch(&h, &mut audio, &mut dial_now, 500);
    assert!(
        watch(&h, &mut audio, &mut dial_now, 2_500).follow,
        "auto-follow did not resume in HFDL"
    );

    let thread = h.thread.take();
    drop(h.cmd_tx);
    if let Some(t) = thread {
        t.join().expect("the engine thread panicked");
    }
}
