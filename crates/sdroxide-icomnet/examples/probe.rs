//! Hold a session open against a real radio, without the GUI, and print what
//! arrives each second. Written to tell a radio that stops sending audio from a
//! client that stops taking it (#904).
//!
//! Run: `cargo run -p sdroxide-icomnet --example probe -- <address> <user> <password>
//!       [--rate 48000|8000|…] [--secs 120] [--scope] [--no-poll] [--reconnect]
//!       [--tx-silence [--tx-ratio 1.0]] [--txbuf 150] [--port 50001] [--out trace.txt]`
//!
//! It polls frequency, mode and the S-meter every 200 ms, as sdroxide does.
//! `--scope` also turns the radio's spectrum scope on, which is the other load
//! a small server carries. `--reconnect` connects again a second after a
//! session ends, as the engine does, and reports every gap in the audio — the
//! cost of recovering from a radio whose audio dies. Every session's trace is
//! written to `--out` (default `icomnet-probe-trace.txt`) when the run ends.

use std::time::{Duration, Instant};

use sdroxide_icomnet::{IcomNetDevice, IcomNetOptions, Trace};

struct Args {
    opts: IcomNetOptions,
    rate: u32,
    secs: u64,
    scope: bool,
    poll: bool,
    reconnect: bool,
    tx_silence: bool,
    tx_ratio: f64,
    out: String,
}

/// What the whole run saw, across however many sessions it took.
struct Run {
    started: Instant,
    samples: u64,
    last_sample: Option<Instant>,
    gaps: Vec<(f64, f64)>,
    traces: String,
}

/// A pause in the samples longer than this is a gap worth reporting.
const GAP: Duration = Duration::from_millis(250);

fn main() {
    let a = parse_args();
    let mut run = Run {
        started: Instant::now(),
        samples: 0,
        last_sample: None,
        gaps: Vec::new(),
        traces: String::new(),
    };
    let deadline = run.started + Duration::from_secs(a.secs);
    let mut sessions = 0u32;
    loop {
        sessions += 1;
        let trace = Trace::new();
        match IcomNetDevice::connect_traced(a.opts.clone(), trace.clone()) {
            Ok(dev) => session(&a, &dev, &trace, deadline, &mut run),
            Err(e) => {
                println!("{:>5.1} s  connect failed: {e}", run.started.elapsed().as_secs_f64())
            }
        }
        run.traces.push_str(&format!("\n##### session {sessions}\n"));
        run.traces.push_str(&trace.dump());
        if !a.reconnect || Instant::now() >= deadline {
            break;
        }
        // The engine's first retry comes a second after it notices.
        std::thread::sleep(Duration::from_secs(1));
    }

    let wall = run.started.elapsed().as_secs_f64();
    let heard = run.samples as f64 / f64::from(a.rate);
    println!(
        "{sessions} session(s); {heard:.1} s of audio in {wall:.1} s ({:.0} %)",
        100.0 * heard / wall
    );
    for (at, len) in &run.gaps {
        println!("  gap of {len:.2} s at {at:.1} s");
    }
    std::fs::write(&a.out, &run.traces).expect("write trace");
    println!("traces written to {}", a.out);
}

fn session(a: &Args, dev: &IcomNetDevice, trace: &Trace, deadline: Instant, run: &mut Run) {
    let civ = dev.info().civ_address;
    println!(
        "{:>5.1} s  connected: {} CI-V {civ:02X}h at {} Hz",
        run.started.elapsed().as_secs_f64(),
        dev.info().radio_name,
        a.rate
    );
    let frame = |body: &[u8]| {
        let mut f = vec![0xfe, 0xfe, civ, 0xe0];
        f.extend_from_slice(body);
        f.push(0xfd);
        f
    };
    // Sweeps streamed to us, or explicitly not. Without `--scope` the radio's
    // own scope display is left as it was; only the output to the LAN stops.
    if a.scope {
        dev.send_civ(frame(&[0x27, 0x10, 0x01]));
    }
    dev.send_civ(frame(&[0x27, 0x11, u8::from(a.scope)]));

    let mut audio = dev.take_audio_rx().expect("audio ring");
    // Silence on the transmit stream at the session rate, the way wfview's own
    // client streams its microphone whether or not it is transmitting. Nothing
    // keys the radio: PTT is a CI-V command, and none is sent.
    let mut tx = if a.tx_silence { dev.take_audio_tx() } else { None };
    let mut tx_sent: u64 = 0;
    let started = Instant::now();
    let mut next_poll = Instant::now();
    let mut next_print = Instant::now() + Duration::from_secs(1);
    let mut last = trace.counters();
    while Instant::now() < deadline && dev.is_alive() {
        let mut got = 0u64;
        while audio.pop().is_ok() {
            got += 1;
        }
        if got > 0 {
            let now = Instant::now();
            if let Some(t) = run.last_sample
                && now.duration_since(t) > GAP
            {
                run.gaps.push((
                    t.duration_since(run.started).as_secs_f64(),
                    now.duration_since(t).as_secs_f64(),
                ));
            }
            run.last_sample = Some(now);
            run.samples += got;
        }
        while dev.civ_frames().try_recv().is_ok() {}
        if let Some(tx) = tx.as_mut() {
            // Whole 20 ms blocks, as a sound card delivers them: the session
            // sends what is queued each turn, so this is also the packet size.
            let block = u64::from(a.rate / 50);
            let due = (started.elapsed().as_secs_f64() * f64::from(a.rate) * a.tx_ratio) as u64;
            while tx_sent + block <= due && tx.slots() >= block as usize {
                for _ in 0..block {
                    let _ = tx.push(0.0);
                }
                tx_sent += block;
            }
        }
        if a.poll && Instant::now() >= next_poll {
            next_poll += Duration::from_millis(200);
            dev.send_civ(frame(&[0x03]));
            dev.send_civ(frame(&[0x04]));
            dev.send_civ(frame(&[0x15, 0x02]));
        }
        if Instant::now() >= next_print {
            next_print += Duration::from_secs(1);
            let c = trace.counters();
            println!(
                "{:>5.0} s  audio {:>4} pkts  {:>6} samples/s  dup {:>3}  bad {:>2}  CI-V {:>3}  sweeps {:>2}  resend asked {:>2}",
                run.started.elapsed().as_secs_f64(),
                c.audio_packets - last.audio_packets,
                dev.measured_rx_rate(),
                c.audio_duplicates - last.audio_duplicates,
                c.audio_unparsed - last.audio_unparsed,
                c.civ_frames - last.civ_frames,
                c.scope_sweeps - last.scope_sweeps,
                c.missing - last.missing,
            );
            last = c;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if !dev.is_alive() {
        println!("{:>5.1} s  session ended by the link", run.started.elapsed().as_secs_f64());
    }
    dev.shutdown();
    std::thread::sleep(Duration::from_millis(300));
}

fn parse_args() -> Args {
    let mut args = std::env::args().skip(1);
    let (Some(address), Some(username), Some(password)) = (args.next(), args.next(), args.next())
    else {
        eprintln!(
            "usage: probe <address> <user> <password> [--rate N] [--secs N] [--scope] \
             [--no-poll] [--reconnect] [--tx-silence [--tx-ratio R]] [--txbuf MS] \
             [--port P] [--out F]"
        );
        std::process::exit(2);
    };
    let mut a = Args {
        opts: IcomNetOptions { address, username, password, ..Default::default() },
        rate: 48_000,
        secs: 120,
        scope: false,
        poll: true,
        reconnect: false,
        tx_silence: false,
        tx_ratio: 1.0,
        out: String::from("icomnet-probe-trace.txt"),
    };
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_default();
        match arg.as_str() {
            "--rate" => a.rate = value().parse().unwrap_or(a.rate),
            "--secs" => a.secs = value().parse().unwrap_or(a.secs),
            "--scope" => a.scope = true,
            "--no-poll" => a.poll = false,
            "--reconnect" => a.reconnect = true,
            "--tx-silence" => a.tx_silence = true,
            // Send the silence this much faster (>1) or slower (<1) than real time.
            "--tx-ratio" => a.tx_ratio = value().parse().unwrap_or(a.tx_ratio),
            "--txbuf" => a.opts.tx_buffer_ms = value().parse().unwrap_or(a.opts.tx_buffer_ms),
            "--port" => a.opts.control_port = value().parse().unwrap_or(a.opts.control_port),
            "--out" => a.out = value(),
            other => eprintln!("ignoring {other}"),
        }
    }
    a.opts.rx_sample_rate = a.rate;
    a.opts.tx_sample_rate = a.rate;
    a
}
