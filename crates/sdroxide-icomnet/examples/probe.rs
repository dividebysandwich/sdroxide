//! Hold one session open against a real radio, without the GUI, and print what
//! arrives each second. Written to tell a radio that stops sending audio from a
//! client that stops taking it (#904).
//!
//! Run: `cargo run -p sdroxide-icomnet --example probe -- <address> <user> <password>
//!       [--rate 48000|8000|…] [--secs 120] [--scope] [--tx-silence [--tx-ratio 1.0]] [--port 50001] [--out trace.txt]`
//!
//! It polls frequency, mode and the S-meter every 200 ms, as sdroxide does.
//! `--scope` also turns the radio's spectrum scope on, which is the other load
//! a small server carries; leaving it off is the "is the radio short of CPU"
//! experiment from the issue. The session trace is written to `--out` (default
//! `icomnet-probe-trace.txt`) when the run ends.

use std::time::{Duration, Instant};

use sdroxide_icomnet::{IcomNetDevice, IcomNetOptions, Trace};

fn main() {
    let mut args = std::env::args().skip(1);
    let (Some(address), Some(username), Some(password)) = (args.next(), args.next(), args.next())
    else {
        eprintln!(
            "usage: probe <address> <user> <password> [--rate N] [--secs N] [--scope] [--out F]"
        );
        std::process::exit(2);
    };
    let mut rate = 48_000u32;
    let mut secs = 120u64;
    let mut scope = false;
    let mut out = String::from("icomnet-probe-trace.txt");
    let mut port = 50_001u16;
    let mut tx_silence = false;
    let mut tx_ratio = 1.0f64;
    let mut tx_buffer_ms = 150u32;
    let mut poll = true;
    while let Some(a) = args.next() {
        match a.as_str() {
            "--rate" => rate = args.next().and_then(|v| v.parse().ok()).unwrap_or(rate),
            "--secs" => secs = args.next().and_then(|v| v.parse().ok()).unwrap_or(secs),
            "--scope" => scope = true,
            "--no-poll" => poll = false,
            "--tx-silence" => tx_silence = true,
            "--txbuf" => {
                tx_buffer_ms = args.next().and_then(|v| v.parse().ok()).unwrap_or(tx_buffer_ms)
            }
            // Send the silence this much faster (>1) or slower (<1) than real time.
            "--tx-ratio" => tx_ratio = args.next().and_then(|v| v.parse().ok()).unwrap_or(tx_ratio),
            "--out" => out = args.next().unwrap_or(out),
            "--port" => port = args.next().and_then(|v| v.parse().ok()).unwrap_or(port),
            other => eprintln!("ignoring {other}"),
        }
    }

    let trace = Trace::new();
    let opts = IcomNetOptions {
        address,
        control_port: port,
        username,
        password,
        rx_sample_rate: rate,
        tx_sample_rate: rate,
        tx_buffer_ms,
        ..Default::default()
    };
    let dev = match IcomNetDevice::connect_traced(opts, trace.clone()) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("connect failed: {e}");
            std::fs::write(&out, trace.dump()).ok();
            eprintln!("trace written to {out}");
            std::process::exit(1);
        }
    };
    let civ = dev.info().civ_address;
    println!("connected: {} CI-V {civ:02X}h at {rate} Hz", dev.info().radio_name);

    let frame = |body: &[u8]| {
        let mut f = vec![0xfe, 0xfe, civ, 0xe0];
        f.extend_from_slice(body);
        f.push(0xfd);
        f
    };
    // Sweeps streamed to us, or explicitly not. Without `--scope` the radio's
    // own scope display is left as it was; only the output to the LAN stops.
    if scope {
        dev.send_civ(frame(&[0x27, 0x10, 0x01]));
    }
    dev.send_civ(frame(&[0x27, 0x11, u8::from(scope)]));

    let mut audio = dev.take_audio_rx().expect("audio ring");
    // Silence on the transmit stream at the session rate, the way wfview's own
    // client streams its microphone whether or not it is transmitting. Nothing
    // keys the radio: PTT is a CI-V command, and none is sent.
    let mut tx = if tx_silence { dev.take_audio_tx() } else { None };
    let mut tx_sent: u64 = 0;
    let started = Instant::now();
    let mut next_poll = Instant::now();
    let mut next_print = Instant::now() + Duration::from_secs(1);
    let mut samples: u64 = 0;
    let mut last = trace.counters();
    while started.elapsed() < Duration::from_secs(secs) && dev.is_alive() {
        while audio.pop().is_ok() {
            samples += 1;
        }
        while dev.civ_frames().try_recv().is_ok() {}
        if let Some(tx) = tx.as_mut() {
            // Whole 20 ms blocks, as a sound card delivers them: the session
            // sends what is queued each turn, so this is also the packet size.
            let block = u64::from(rate / 50);
            let due = (started.elapsed().as_secs_f64() * f64::from(rate) * tx_ratio) as u64;
            while tx_sent + block <= due && tx.slots() >= block as usize {
                for _ in 0..block {
                    let _ = tx.push(0.0);
                }
                tx_sent += block;
            }
        }
        if poll && Instant::now() >= next_poll {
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
                started.elapsed().as_secs_f64(),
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
        println!("session ended by the link");
    }
    println!("{samples} samples in {:.1} s", started.elapsed().as_secs_f64());
    dev.shutdown();
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(&out, trace.dump()).expect("write trace");
    println!("trace written to {out}");
}
