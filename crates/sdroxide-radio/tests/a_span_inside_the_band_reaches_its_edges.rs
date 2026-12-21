//! A front end whose span sits inside a wider band it receives — the
//! sound-card receiver at /4 and /8, a 48 kHz span inside 0…96 kHz — reaches
//! a dial near either edge of the band with the nearest span it can take,
//! rather than refusing it, and starts on the dial it was opened for even
//! when that is not its centre.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sdroxide_radio::{Complex32, EngineConfig, IqSource, Result, start_engine};
use sdroxide_types::{Command, DeviceCaps, RadioEvent, Vfo};

/// A 192 kHz card at /4: 48 kHz of span, centred anywhere in 24…72 kHz.
const SPAN: f64 = 48_000.0;
const TOP: f64 = 96_000.0;
const LO: f64 = SPAN / 2.0;
const HI: f64 = TOP - SPAN / 2.0;

struct Card {
    center: Arc<AtomicU64>,
    start_dial: Option<f64>,
}

impl IqSource for Card {
    fn sample_rate(&self) -> f64 {
        SPAN
    }
    fn center_hz(&self) -> f64 {
        f64::from_bits(self.center.load(Ordering::Relaxed))
    }
    fn set_center_hz(&mut self, hz: f64) -> Result<()> {
        self.center.store(hz.clamp(LO, HI).to_bits(), Ordering::Relaxed);
        Ok(())
    }
    fn nearest_center_hz(&self, hz: f64) -> f64 {
        hz.clamp(LO, HI)
    }
    fn start_dial_hz(&self) -> Option<f64> {
        self.start_dial
    }
    fn front_end_decimation(&self) -> bool {
        false
    }
    fn read(&mut self, buf: &mut [Complex32]) -> Result<usize> {
        std::thread::sleep(Duration::from_millis(20));
        let n = buf.len().min(960);
        buf[..n].fill(Complex32::new(0.0, 0.0));
        Ok(n)
    }
    fn describe(&self) -> String {
        "mock sound card".into()
    }
}

fn private_store() -> sdroxide_config::Store {
    static ROOT: std::sync::Once = std::sync::Once::new();
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(9100);
    ROOT.call_once(|| {
        let root = std::env::temp_dir().join(format!("sdroxide-span-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // SAFETY: set once, before the first engine of this binary starts.
        unsafe { std::env::set_var("SDROXIDE_CONFIG_DIR", &root) };
    });
    sdroxide_config::Store::radio(NEXT.fetch_add(1, Ordering::Relaxed))
}

fn caps() -> DeviceCaps {
    DeviceCaps {
        driver: "soundcard".into(),
        label: "mock sound card".into(),
        rx_channels: 1,
        freq_ranges_rx: vec![(0.0, TOP)],
        ..DeviceCaps::default()
    }
}

/// Start a card centred at `centre` (with `start_dial`), tune to each of
/// `dials` in turn, and return (dial, centre) as the engine reports them after
/// each — the first entry before any tune.
fn tune(centre: f64, start_dial: Option<f64>, dials: &[f64]) -> Vec<(f64, f64)> {
    let center = Arc::new(AtomicU64::new(centre.to_bits()));
    let src = Card { center: center.clone(), start_dial };
    let mut h = start_engine(
        Box::new(src),
        caps(),
        EngineConfig { remember_session: false, store: private_store(), ..Default::default() },
    );
    let thread = h.thread.take();
    let mut last = None;
    let mut settle = |h: &mut sdroxide_radio::EngineHandles, want: Option<f64>| {
        let until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < until {
            if let Ok(RadioEvent::State(s)) = h.event_rx.recv_timeout(Duration::from_millis(50)) {
                last = Some((s.vfo_a_hz, s.center_hz));
                if want.is_none_or(|w| (s.vfo_a_hz - w).abs() < 1.0) {
                    std::thread::sleep(Duration::from_millis(200));
                    while let Ok(ev) = h.event_rx.try_recv() {
                        if let RadioEvent::State(s) = ev {
                            last = Some((s.vfo_a_hz, s.center_hz));
                        }
                    }
                    break;
                }
            }
            let _ = h.spectrum_out.update();
        }
        let (dial, _) = last.expect("no state from the engine");
        (dial, f64::from_bits(center.load(Ordering::Relaxed)))
    };
    let mut out = vec![settle(&mut h, None)];
    for &d in dials {
        h.cmd_tx.send(Command::SetVfo { vfo: Vfo::A, hz: d }).unwrap();
        out.push(settle(&mut h, Some(d)));
    }
    drop(h.cmd_tx);
    if let Some(t) = thread {
        let _ = t.join();
    }
    out
}

/// Proves: dials below the lowest centre and above the highest are reached
/// by the span at that end, not refused, and the dial stays where it was put.
#[test]
fn a_dial_near_either_edge_is_reached_by_the_nearest_span() {
    let got = tune(60_000.0, None, &[19_800.0, 77_500.0, 3_000.0, 50_000.0]);
    assert_eq!(got[1], (19_800.0, LO), "NWC at 19.8 kHz");
    assert_eq!(got[2], (77_500.0, HI), "DCF77 at 77.5 kHz");
    assert_eq!(got[3], (3_000.0, LO), "3 kHz");
    assert_eq!(got[4].0, 50_000.0);
}

/// Proves: a source opened for a dial it cannot centre on starts on that
/// dial, not on its centre.
#[test]
fn the_engine_starts_on_the_dial_the_source_was_opened_for() {
    let got = tune(LO, Some(19_800.0), &[]);
    assert_eq!(got[0], (19_800.0, LO));
}
