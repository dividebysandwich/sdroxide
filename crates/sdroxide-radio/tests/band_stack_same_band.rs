//! Issue #954: pressing the band button of the band already in use cycles its
//! stack, and has to store the dial and mode the operator moved to first. It
//! did not, so a cycle round the stack came back to the entry as it was
//! recalled, and the tuning and the mode change done on it were gone.
//!
//! One test function on purpose: `SDROXIDE_CONFIG_DIR` is process-global, and
//! this one writes a real `bandstacks.json` under it.

use std::time::{Duration, Instant};

use sdroxide_radio::{Complex32, EngineConfig, IqSource, Result, start_engine};
use sdroxide_types::{Band, Command, DeviceCaps, Mode, RadioEvent, RadioState, RxId, Vfo};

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

#[test]
fn pressing_the_band_in_use_stores_its_dial_and_mode_before_cycling() {
    let root = std::env::temp_dir().join(format!("sdroxide-band-same-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    unsafe { std::env::set_var("SDROXIDE_CONFIG_DIR", &root) };

    let mut h = start_engine(
        Box::new(Rx { center: 7_100_000.0 }),
        caps(),
        EngineConfig { remember_session: false, ..Default::default() },
    );
    let thread = h.thread.take();
    let send = |c: Command| h.cmd_tx.send(c).unwrap();
    let near = |s: &RadioState, hz: f64| s.band == Band::M20 && (s.vfo_a_hz - hz).abs() < 1.0;

    // Two entries on the 20 m stack: 14.180 on top, 14.100 under it.
    send(Command::SetBand(Band::M40));
    wait_for(&h.event_rx, "on 40 m", |s| s.band == Band::M40);
    send(Command::SetBand(Band::M20));
    wait_for(&h.event_rx, "on 20 m", |s| s.band == Band::M20);
    send(Command::SetVfo { vfo: Vfo::A, hz: 14_100_000.0 });
    wait_for(&h.event_rx, "14.100", |s| near(s, 14_100_000.0));
    send(Command::SetBand(Band::M40));
    wait_for(&h.event_rx, "back on 40 m", |s| s.band == Band::M40);
    send(Command::SetBand(Band::M20));
    wait_for(&h.event_rx, "20 m recalls 14.100", |s| near(s, 14_100_000.0));
    send(Command::SetVfo { vfo: Vfo::A, hz: 14_180_000.0 });
    wait_for(&h.event_rx, "14.180", |s| near(s, 14_180_000.0));
    send(Command::SetBand(Band::M40));
    wait_for(&h.event_rx, "40 m again", |s| s.band == Band::M40);
    send(Command::SetBand(Band::M20));
    wait_for(&h.event_rx, "20 m recalls 14.180", |s| near(s, 14_180_000.0));

    // Work the top entry somewhere else, in another mode.
    send(Command::SetVfo { vfo: Vfo::A, hz: 14_250_000.0 });
    send(Command::SetMode { rx: RxId::Main, mode: Mode::Cw });
    wait_for(&h.event_rx, "14.250 CW", |s| near(s, 14_250_000.0) && s.rx[0].mode == Mode::Cw);

    // Round the stack: the next entry; then 14.180 as it was recalled, kept
    // as a third place since the stack had room for one; then the one just
    // left, as it was left.
    send(Command::SetBand(Band::M20));
    wait_for(&h.event_rx, "cycle to 14.100", |s| near(s, 14_100_000.0));
    send(Command::SetBand(Band::M20));
    let s = wait_for(&h.event_rx, "cycle on", |s| {
        s.band == Band::M20 && (s.vfo_a_hz - 14_100_000.0).abs() > 1.0
    });
    assert!(near(&s, 14_180_000.0), "the third place is {} Hz, not 14.180 MHz", s.vfo_a_hz);
    send(Command::SetBand(Band::M20));
    let s = wait_for(&h.event_rx, "cycle back", |s| {
        s.band == Band::M20 && (s.vfo_a_hz - 14_180_000.0).abs() > 1.0
    });
    assert!(
        near(&s, 14_250_000.0) && s.rx[0].mode == Mode::Cw,
        "the cycle came back to {} Hz {:?}, not 14.250 MHz CW",
        s.vfo_a_hz,
        s.rx[0].mode
    );

    drop(h);
    let _ = thread.map(|t| t.join());
    let _ = std::fs::remove_dir_all(&root);
}
