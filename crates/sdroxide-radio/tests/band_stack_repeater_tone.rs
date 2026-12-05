//! Issue #1002: a band button recalls the repeater setup its entry was stored
//! with. Before, the tone set for a 2 m repeater stayed on when the next press
//! went to an SSB place, because the band stack kept no repeater setup at all.
//!
//! Its own file: `SDROXIDE_CONFIG_DIR` is process-global, and this one writes
//! a real `bandstacks.json` under it.

use std::time::{Duration, Instant};

use sdroxide_radio::{Complex32, EngineConfig, IqSource, Result, start_engine};
use sdroxide_types::{
    Band, BandStackEntry, Command, DeviceCaps, Mode, RadioEvent, RadioState, RepeaterState, Shift,
    ToneMode,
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

fn entry(freq_hz: f64, mode: Mode, repeater: Option<RepeaterState>) -> BandStackEntry {
    let (filter_lo, filter_hi) = mode.default_filter_at(freq_hz);
    BandStackEntry { freq_hz, mode, filter_lo, filter_hi, repeater }
}

#[test]
fn a_band_button_recalls_its_entrys_tone_and_an_old_entry_sends_none() {
    let root = std::env::temp_dir().join(format!("sdroxide-band-tone-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    unsafe { std::env::set_var("SDROXIDE_CONFIG_DIR", &root) };

    // 2 m: a repeater entry stored with its shift and tone, and an SSB entry
    // written before entries kept a setup.
    let repeater = RepeaterState {
        shift: Shift::Minus,
        tone: ToneMode::Ctcss,
        ctcss_tenths: 1230,
        ..RepeaterState::default()
    };
    let mut stacks = sdroxide_config::BandStacks::default();
    stacks.insert(
        Band::M2,
        vec![
            entry(145_600_000.0, Mode::Nfm, Some(repeater)),
            entry(144_300_000.0, Mode::Usb, None),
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
    let near = |s: &RadioState, hz: f64| s.band == Band::M2 && (s.vfo_a_hz - hz).abs() < 1.0;

    // The repeater entry brings its tone and shift back.
    send(Command::SetMode { rx: sdroxide_types::RxId::Main, mode: Mode::Nfm });
    wait_for(&h.event_rx, "NFM", |s| s.rx[0].mode == Mode::Nfm);
    send(Command::SetBand(Band::M2));
    let s = wait_for(&h.event_rx, "the repeater entry and its tone", |s| {
        near(s, 145_600_000.0) && s.repeater.tone == ToneMode::Ctcss
    });
    assert_eq!(s.repeater.ctcss_tenths, 1230);
    assert_eq!(s.repeater.shift, Shift::Minus);

    // The next press goes to the SSB place, which sends no tone and no shift.
    send(Command::SetBand(Band::M2));
    let s = wait_for(&h.event_rx, "the SSB entry", |s| near(s, 144_300_000.0));
    assert_eq!(s.repeater.tone, ToneMode::Off, "the repeater's tone stayed on in SSB");
    assert_eq!(s.repeater.shift, Shift::Simplex);

    // And back round to the repeater, whose setup was stored as it was left.
    send(Command::SetBand(Band::M2));
    let s = wait_for(&h.event_rx, "back to the repeater", |s| {
        near(s, 145_600_000.0) && s.repeater.tone == ToneMode::Ctcss
    });
    assert_eq!(s.repeater.shift, Shift::Minus);

    drop(h);
    let _ = thread.map(|t| t.join());
    let _ = std::fs::remove_dir_all(&root);
}
