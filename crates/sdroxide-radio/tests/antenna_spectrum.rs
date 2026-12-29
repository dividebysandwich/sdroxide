//! The spectrum in dBm at the antenna.
//!
//! The same property the S-meter is held to in `gain_referred_meter.rs`, for
//! every frame of the panadapter and every row of the waterfall rather than for
//! a settled reading: the front end's gain moving must not move the picture.
//! And a front end that cannot say its gain must draw exactly what it always
//! has.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sdroxide_radio::{
    AudioParams, BlockGain, Complex32, EngineConfig, IqSource, Result, rtrb, start_engine,
};
use sdroxide_types::{Command, DeviceCaps, RadioEvent, SpectrumConfig, SpectrumFrame};

const RATE: f64 = 192_000.0;
const CENTER: f64 = 14_100_000.0;
const CAL_DB: f32 = 7.0;
/// The carrier and the noise under it, at the antenna.
const CARRIER_DBM: f32 = -73.0;
const NOISE_DBM: f32 = -110.0;
/// One step of the picture: 100 dB over 255 levels, and the rounding of it.
const STEP_DB: f32 = 0.8;

/// What the front end's gain does as the samples go by.
type Gain = fn(seconds: f64) -> f32;

struct Rig {
    gain: Gain,
    /// Whether it says what the gain of each block is.
    says: bool,
    /// What the gain was over the block last read.
    now: f32,
    sent: u64,
    started: Instant,
    seed: u32,
}

/// Samples between two gain changes at the most.
const BLOCK: u64 = 960;

impl IqSource for Rig {
    fn sample_rate(&self) -> f64 {
        RATE
    }
    fn center_hz(&self) -> f64 {
        CENTER
    }
    fn set_center_hz(&mut self, _hz: f64) -> Result<()> {
        Ok(())
    }
    fn read(&mut self, buf: &mut [Complex32]) -> Result<usize> {
        // A read ends where the gain can change, as the trait asks.
        let n = buf.len().min((BLOCK - self.sent % BLOCK) as usize);
        let due = Duration::from_secs_f64(self.sent as f64 / RATE);
        std::thread::sleep(due.saturating_sub(self.started.elapsed()));
        self.now = (self.gain)(self.sent as f64 / RATE);
        let amp = |dbm: f32| 10f32.powf((dbm - CAL_DB + self.now) / 20.0);
        let (carrier, noise) = (amp(CARRIER_DBM), amp(NOISE_DBM));
        for x in &mut buf[..n] {
            let turn = (self.sent % 128) as f32 / 128.0 * std::f32::consts::TAU;
            let mut rand = || {
                self.seed = self.seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (self.seed >> 8) as f32 / (1 << 24) as f32 - 0.5
            };
            *x = Complex32::from_polar(carrier, turn) + Complex32::new(rand(), rand()) * noise;
            self.sent += 1;
        }
        Ok(n)
    }
    fn describe(&self) -> String {
        "mock front end with a gain".into()
    }
    fn rx_gain_db(&self) -> Option<f32> {
        self.says.then_some(self.now)
    }
    fn block_gain(&self) -> Option<BlockGain> {
        self.says.then_some(BlockGain { db: self.now, settling: false })
    }
}

/// The strongest level in one line of the picture.
fn peak_db(bins: &[u8], f: &SpectrumFrame) -> f32 {
    let top = f32::from(*bins.iter().max().unwrap());
    f.db_floor + top * (f.db_ceil - f.db_floor) / 255.0
}

struct Seen {
    /// The peak of every frame and every waterfall row, and the S-meter.
    peaks: Vec<f32>,
    s_dbm: Vec<f32>,
    last: Option<SpectrumFrame>,
}

impl Seen {
    fn last(&self) -> &SpectrumFrame {
        self.last.as_ref().unwrap()
    }
    fn spread(v: &[f32]) -> f32 {
        let (lo, hi) = v.iter().fold((f32::MAX, f32::MIN), |(l, h), &x| (l.min(x), h.max(x)));
        hi - lo
    }
}

fn watch(gain: Gain, says: bool, cfg: SpectrumConfig) -> Seen {
    watch_after(gain, says, &[], cfg)
}

/// The same, with `before` asked for first, a tenth of a second each.
fn watch_after(gain: Gain, says: bool, before: &[SpectrumConfig], cfg: SpectrumConfig) -> Seen {
    let (producer, mut consumer) = rtrb::RingBuffer::<f32>::new(1 << 16);
    let rig = Rig { gain, says, now: gain(0.0), sent: 0, started: Instant::now(), seed: 1 };
    let caps = DeviceCaps {
        driver: "bench".into(),
        label: "bench front end".into(),
        rx_channels: 1,
        sample_rates: vec![RATE],
        freq_ranges_rx: vec![(0.0, 60_000_000.0)],
        ..DeviceCaps::default()
    };
    let mut h = start_engine(
        Box::new(rig),
        caps,
        EngineConfig {
            audio: Some(AudioParams { producer, out_rate: 48_000.0 }),
            cal_offset_db: CAL_DB,
            ..Default::default()
        },
    );
    let thread = h.thread.take();
    for cfg in before {
        h.cmd_tx.send(Command::SetSpectrumCfg(*cfg)).unwrap();
        std::thread::sleep(Duration::from_millis(100));
    }
    h.cmd_tx.send(Command::SetSpectrumCfg(cfg)).unwrap();

    let mut seen = Seen { peaks: Vec::new(), s_dbm: Vec::new(), last: None };
    let begun = Instant::now();
    while begun.elapsed() < Duration::from_millis(2500) {
        let settled = begun.elapsed() > Duration::from_millis(700);
        while let Ok(ev) = h.event_rx.try_recv() {
            if let (RadioEvent::Meters(m), true) = (ev, settled) {
                seen.s_dbm.push(m.s_dbm);
            }
        }
        if h.spectrum_out.update() {
            let f = h.spectrum_out.output_buffer().clone();
            if settled && !f.bins.is_empty() {
                seen.peaks.push(peak_db(&f.bins, &f));
                seen.peaks.extend(f.rows.chunks_exact(f.bins.len()).map(|r| peak_db(r, &f)));
                seen.last = Some(f);
            }
        }
        while consumer.pop().is_ok() {}
        std::thread::sleep(Duration::from_millis(4));
    }
    drop(h.cmd_tx);
    if let Some(t) = thread {
        let _ = t.join();
    }
    assert!(seen.peaks.len() > 40, "only {} lines of picture", seen.peaks.len());
    seen
}

fn antenna() -> SpectrumConfig {
    SpectrumConfig {
        antenna: true,
        fft_size: 4096,
        db_floor: -140.0,
        db_ceil: -40.0,
        ..Default::default()
    }
}

fn steady(_: f64) -> f32 {
    40.0
}

/// An operator going through the IF gain by hand, 6 dB at a time.
fn by_hand(t: f64) -> f32 {
    [50.0, 44.0, 38.0, 32.0, 26.0, 20.0, 32.0, 44.0][(t / 0.25) as usize % 8]
}

/// An AGC answering a strong signal that comes and goes elsewhere in the IF:
/// 24 dB down in steps 10 ms apart, and more slowly back.
fn agc(t: f64) -> f32 {
    let t = t % 0.6;
    let down = if t < 0.3 {
        (t / 0.01).floor().min(8.0)
    } else {
        8.0 - ((t - 0.3) / 0.03).floor().min(8.0)
    };
    45.0 - 3.0 * down as f32
}

#[test]
fn a_hand_on_the_gain_does_not_move_the_picture() {
    let seen = watch(by_hand, true, antenna());
    assert!(seen.last().antenna);
    let spread = Seen::spread(&seen.peaks);
    assert!(spread < STEP_DB, "30 dB of gain moved the carrier by {spread:.2} dB");
}

/// Steady and at the right place: the carrier is drawn at its level at the
/// antenna, which is where the S-meter has it. At a steady gain, because the
/// meter averages the converter's levels and is a moment late after a step.
#[test]
fn the_picture_and_the_meter_agree() {
    let seen = watch(steady, true, antenna());
    let (peak, s) = (seen.peaks.last().unwrap(), seen.s_dbm.last().unwrap());
    assert!((peak - CARRIER_DBM).abs() < 1.0, "{CARRIER_DBM} dBm drawn at {peak:.1}");
    assert!((peak - s).abs() < 1.0, "drawn at {peak:.1} dBm, metered at {s:.1}");
}

#[test]
fn an_agc_at_work_does_not_move_the_picture() {
    for (what, seen) in [
        ("peak", antenna()),
        ("welch", SpectrumConfig { smooth: true, ..antenna() }),
        (
            "zoomed",
            SpectrumConfig { viewport: Some((CENTER - 2_000.0, CENTER + 6_000.0)), ..antenna() },
        ),
    ]
    .map(|(what, cfg)| (what, std::thread::spawn(move || watch(agc, true, cfg))))
    {
        let spread = Seen::spread(&seen.join().unwrap().peaks);
        assert!(spread < STEP_DB, "{what}: the AGC moved the carrier by {spread:.2} dB");
    }
}

/// Changing the scale back and forth leaves nothing behind, in the whole span
/// and zoomed.
#[test]
fn back_from_dbfs_the_picture_is_steady_again() {
    let zoomed =
        SpectrumConfig { viewport: Some((CENTER - 2_000.0, CENTER + 6_000.0)), ..antenna() };
    for (what, seen) in [("whole", antenna()), ("zoomed", zoomed)].map(|(what, cfg)| {
        let dbfs = SpectrumConfig { antenna: false, db_floor: -110.0, db_ceil: -10.0, ..cfg };
        let before = [cfg, dbfs, cfg, dbfs];
        (what, std::thread::spawn(move || watch_after(by_hand, true, &before, cfg)))
    }) {
        let seen = seen.join().unwrap();
        let spread = Seen::spread(&seen.peaks);
        assert!(seen.last().antenna && spread < STEP_DB, "{what}: moved by {spread:.2} dB");
        let peak = seen.peaks.last().unwrap();
        assert!((peak - CARRIER_DBM).abs() < 1.0, "{what}: {CARRIER_DBM} dBm drawn at {peak:.1}");
    }
}

/// The measurement above means something: in dBFS the same gain does move it.
#[test]
fn in_dbfs_the_picture_follows_the_gain() {
    let seen = watch(
        by_hand,
        true,
        SpectrumConfig { antenna: false, db_floor: -110.0, db_ceil: -10.0, ..antenna() },
    );
    assert!(!seen.last().antenna);
    assert!(seen.last().antenna_ref_db.is_some(), "dBm is on offer");
    let spread = Seen::spread(&seen.peaks);
    // Not the whole 30: the average is still on its way when the next step comes.
    assert!(spread > 10.0, "30 dB of gain moved the carrier by only {spread:.1} dB");
}

/// A front end that says nothing draws the same picture whether dBm was asked
/// for or not, and says that it is dBFS.
#[test]
fn a_front_end_that_cannot_say_is_drawn_as_before() {
    let frames = Arc::new(Mutex::new(Vec::new()));
    std::thread::scope(|s| {
        for antenna_asked in [false, true] {
            let frames = frames.clone();
            s.spawn(move || {
                let cfg = SpectrumConfig { antenna: antenna_asked, ..antenna() };
                frames.lock().unwrap().push(watch(steady, false, cfg));
            });
        }
    });
    for seen in frames.lock().unwrap().iter() {
        assert!(!seen.last().antenna && seen.last().antenna_ref_db.is_none());
        let want = CARRIER_DBM - CAL_DB + steady(0.0);
        for peak in &seen.peaks {
            assert!((peak - want).abs() < STEP_DB, "{want} dBFS drawn at {peak:.1}");
        }
    }
}
