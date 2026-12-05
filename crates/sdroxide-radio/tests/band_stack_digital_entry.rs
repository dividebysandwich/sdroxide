//! Issue #954: a band stack holding an entry left in a digital mode (FT8) gave
//! SSB and CW two places to cycle through, not three. The digital entry took
//! one of the three, and as it sat on top, the entry in use was second and the
//! first press came straight back to it.
//!
//! Its own file: `SDROXIDE_CONFIG_DIR` is process-global, and this one writes
//! a real `bandstacks.json` under it.

use std::time::{Duration, Instant};

use sdroxide_radio::{Complex32, EngineConfig, IqSource, Result, start_engine};
use sdroxide_types::{
    Band, BandStackEntry, Command, DeviceCaps, Mode, RadioEvent, RadioState, Vfo,
};

const RATE: f64 = 192_000.0;

struct Rx {
    center: f64,
}

impl IqSource for Rx {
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
        let n = buf.len().min(1024);
        buf[..n].fill(Complex32::new(0.0, 0.0));
        Ok(n)
    }
    fn describe(&self) -> String {
        "mock rx source".into()
    }
}

fn caps() -> DeviceCaps {
    DeviceCaps {
        driver: "mock".into(),
        label: "mock".into(),
        rx_channels: 1,
        sample_rates: vec![RATE],
        freq_ranges_rx: vec![(1_000_000.0, 1_000_000_000.0)],
        ..DeviceCaps::default()
    }
}

/// Drain states until one satisfies `pred`; each predicate below can only be
/// met by the command just sent, so no stale state stands in for it.
fn wait_for(
    rx: &crossbeam_channel::Receiver<RadioEvent>,
    what: &str,
    pred: impl Fn(&RadioState) -> bool,
) -> RadioState {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(RadioEvent::State(s)) = rx.recv_timeout(Duration::from_millis(100))
            && pred(&s)
        {
            return s;
        }
    }
    panic!("never saw: {what}");
}

fn entry(freq_hz: f64, mode: Mode) -> BandStackEntry {
    let (filter_lo, filter_hi) = mode.default_filter_at(freq_hz);
    BandStackEntry { freq_hz, mode, filter_lo, filter_hi, repeater: None }
}

#[test]
fn a_digital_entry_leaves_ssb_three_places_to_cycle() {
    let root = std::env::temp_dir().join(format!("sdroxide-band-digi-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    unsafe { std::env::set_var("SDROXIDE_CONFIG_DIR", &root) };

    // 20 m as a stack written before this fix leaves it: left last in FT8,
    // with two SSB places under that.
    let mut stacks = sdroxide_config::BandStacks::default();
    stacks.insert(
        Band::M20,
        vec![
            entry(14_074_000.0, Mode::Ft8),
            entry(14_150_000.0, Mode::Usb),
            entry(14_250_000.0, Mode::Usb),
        ],
    );
    sdroxide_config::save_bandstacks(&stacks).unwrap();

    let mut h = start_engine(
        Box::new(Rx { center: 7_100_000.0 }),
        caps(),
        EngineConfig { remember_session: false, ..Default::default() },
    );
    let thread = h.thread.take();
    let send = |c: Command| h.cmd_tx.send(c).unwrap();
    let near = |s: &RadioState, hz: f64| s.band == Band::M20 && (s.vfo_a_hz - hz).abs() < 1.0;

    // In SSB, 20 m opens on its first SSB place; the FT8 one is skipped.
    send(Command::SetBand(Band::M20));
    let s = wait_for(&h.event_rx, "20 m recalls 14.150", |s| near(s, 14_150_000.0));
    assert_eq!(s.rx[0].mode, Mode::Usb);

    // The first press moves on, rather than coming back to 14.150.
    send(Command::SetBand(Band::M20));
    let s = wait_for(&h.event_rx, "first press", |s| {
        s.band == Band::M20 && (s.vfo_a_hz - 14_150_000.0).abs() > 1.0
    });
    assert!(near(&s, 14_250_000.0), "the first press went to {} Hz, not 14.250", s.vfo_a_hz);

    // A third SSB place, worked and stored by the next press.
    send(Command::SetVfo { vfo: Vfo::A, hz: 14_300_000.0 });
    wait_for(&h.event_rx, "14.300", |s| near(s, 14_300_000.0));
    let mut seen = Vec::new();
    for _ in 0..3 {
        let last = seen.last().map_or(14_300_000.0, |khz: &f64| khz * 1000.0);
        send(Command::SetBand(Band::M20));
        let s = wait_for(&h.event_rx, "cycle", |s| {
            s.band == Band::M20 && (s.vfo_a_hz - last).abs() > 1.0
        });
        assert_eq!(s.rx[0].mode, Mode::Usb, "the cycle went into {:?}", s.rx[0].mode);
        seen.push((s.vfo_a_hz / 1000.0).round());
    }
    assert_eq!(seen, vec![14_150.0, 14_250.0, 14_300.0], "SSB should cycle through three places");

    drop(h);
    let _ = thread.map(|t| t.join());
    let _ = std::fs::remove_dir_all(&root);
}
