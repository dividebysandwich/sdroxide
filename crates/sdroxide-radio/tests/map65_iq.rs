//! The I/Q stream for MAP65 and QMAP (issue #1065), from the front end to the
//! socket: a carrier on the band has to arrive in the 96 kHz window at the
//! frequency those programs will report it on.

use std::f64::consts::TAU;
use std::net::UdpSocket;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sdroxide_radio::{AudioParams, Complex32, EngineConfig, IqSource, Result, rtrb, start_engine};
use sdroxide_types::{Command, DeviceCaps, Map65Config, WsjtxConfig};

/// Not a multiple of 96 kHz, as an RTL-SDR's is not.
const RATE: f64 = 250_000.0;
const DEV_CENTER: f64 = 144_150_000.0;
const WINDOW_KHZ: u32 = 144_125;
const CARRIER: f64 = 144_137_000.0;

/// One carrier, wherever the front end happens to be parked.
struct Carrier {
    center: Arc<Mutex<f64>>,
    phase: f64,
    started: Instant,
    sent: u64,
}

impl IqSource for Carrier {
    fn sample_rate(&self) -> f64 {
        RATE
    }
    fn center_hz(&self) -> f64 {
        *self.center.lock().unwrap()
    }
    fn set_center_hz(&mut self, hz: f64) -> Result<()> {
        *self.center.lock().unwrap() = hz;
        Ok(())
    }
    fn read(&mut self, buf: &mut [Complex32]) -> Result<usize> {
        let due = (self.started.elapsed().as_secs_f64() * RATE) as u64;
        if due <= self.sent {
            std::thread::sleep(Duration::from_millis(5));
            return Ok(0);
        }
        let n = buf.len().min((due - self.sent) as usize).min(4096);
        let step = TAU * (CARRIER - self.center_hz()) / RATE;
        for z in &mut buf[..n] {
            *z = Complex32::new(self.phase.cos() as f32, self.phase.sin() as f32) * 0.1;
            self.phase = (self.phase + step) % TAU;
        }
        self.sent += n as u64;
        Ok(n)
    }
    fn describe(&self) -> String {
        "one carrier".into()
    }
}

#[test]
fn a_carrier_reaches_map65_on_its_own_frequency() {
    let root = std::env::temp_dir().join(format!("sdroxide-map65-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    unsafe { std::env::set_var("SDROXIDE_CONFIG_DIR", &root) };

    let listener = UdpSocket::bind("127.0.0.1:0").unwrap();
    listener.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let port = listener.local_addr().unwrap().port();

    let (producer, _consumer) = rtrb::RingBuffer::<f32>::new(48_000);
    let mut h = start_engine(
        Box::new(Carrier {
            center: Arc::new(Mutex::new(DEV_CENTER)),
            phase: 0.0,
            started: Instant::now(),
            sent: 0,
        }),
        DeviceCaps {
            driver: "mock".into(),
            label: "mock".into(),
            rx_channels: 1,
            sample_rates: vec![RATE],
            freq_ranges_rx: vec![(1_000_000.0, 500_000_000.0)],
            ..DeviceCaps::default()
        },
        EngineConfig {
            remember_session: false,
            audio: Some(AudioParams { producer, out_rate: 48_000.0 }),
            ..Default::default()
        },
    );
    let thread = h.thread.take();
    let map65 = Map65Config { enabled: true, port, center_khz: WINDOW_KHZ, ..Default::default() };
    h.cmd_tx
        .send(Command::SetWsjtxConfig(WsjtxConfig { map65, ..WsjtxConfig::default() }))
        .unwrap();

    // Past the filters' run-in, then a tenth of a second and a bit.
    let mut iq: Vec<(f64, f64)> = Vec::new();
    let mut b = [0u8; 2048];
    let mut first = None;
    for i in 0..120 {
        assert_eq!(listener.recv(&mut b).expect("I/Q arrives"), 1416);
        assert_eq!(f64::from_le_bytes(b[..8].try_into().unwrap()), WINDOW_KHZ as f64 / 1e3);
        let block = u16::from_le_bytes(b[20..22].try_into().unwrap());
        assert_eq!(*first.get_or_insert(block) as usize + i, block as usize, "none lost");
        if i >= 40 {
            for s in b[24..1416].chunks_exact(8) {
                let f = |r: std::ops::Range<usize>| f32::from_le_bytes(s[r].try_into().unwrap());
                iq.push((f(0..4) as f64, f(4..8) as f64));
            }
        }
    }
    drop(h.cmd_tx);
    if let Some(t) = thread {
        let _ = t.join();
    }
    unsafe { std::env::remove_var("SDROXIDE_CONFIG_DIR") };
    let _ = std::fs::remove_dir_all(&root);

    // MAP65's own transform: e^(+j), and 0 Hz of it the bottom of the window.
    let level = |rf: f64| {
        let w = TAU * (rf - (WINDOW_KHZ as f64 * 1e3 - 48_000.0)) / 96_000.0;
        let (mut re, mut im) = (0.0, 0.0);
        for (n, (x, y)) in iq.iter().enumerate() {
            let (s, c) = (w * n as f64).sin_cos();
            re += x * c - y * s;
            im += x * s + y * c;
        }
        re.hypot(im) / iq.len() as f64
    };
    let on = level(CARRIER);
    assert!((on / 3276.8 - 1.0).abs() < 0.1, "a tenth of full scale came out at {on}");
    let mirror = 2.0 * WINDOW_KHZ as f64 * 1e3 - CARRIER;
    for elsewhere in [mirror, CARRIER - 48_000.0, CARRIER + 1000.0] {
        assert!(level(elsewhere) < on * 0.01, "{elsewhere}: {}", level(elsewhere));
    }
}
