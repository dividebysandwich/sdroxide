//! Run the receive ledger over a recorded capture and print every burst.
//!
//! ```text
//! cargo run --release -p sdroxide-ism --features rtl433 --example ism_ledger -- \
//!     capture.cf32 433920000 1000000 [min_snr_db]
//! ```
//!
//! The file is interleaved little-endian `complex64`, as sdroxide records it.
//! One line per burst — id, start, MHz, width, length, S/N, broadband rise,
//! its source and what it was — then the book: one block per source, with its
//! keying, bits and the published decoders its timing fits, and the totals. This is the check that the ledger in the
//! engine finds and decodes what an offline pass over the same capture does.

use std::io::Read;

use sdroxide_dsp::Complex32 as C32;
use sdroxide_ism::Book;
use sdroxide_ism::ledger::Ledger;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("usage: ism_ledger <file.cf32> <center_hz> <rate_hz> [min_snr_db]");
        std::process::exit(2);
    }
    let center: f64 = a[2].parse().expect("center_hz");
    let rate: f64 = a[3].parse().expect("rate_hz");
    let snr: f32 = a.get(4).map(|s| s.parse().expect("min_snr_db")).unwrap_or(10.0);

    let mut f = std::fs::File::open(&a[1]).expect("open capture");
    // ISM_FLEX: flex specs separated by ';', as rtl433_flex.conf would add them.
    let flex: Vec<String> = std::env::var("ISM_FLEX")
        .map(|v| v.split(';').filter(|x| !x.is_empty()).map(str::to_string).collect())
        .unwrap_or_default();
    // ISM_RATE: resample the capture to this rate first, to see what a
    // narrower lane would have read.
    let file_rate = rate;
    let rate: f64 = std::env::var("ISM_RATE").ok().and_then(|v| v.parse().ok()).unwrap_or(rate);
    let mut resample = (rate < file_rate).then(|| sdroxide_dsp::Ddc::new(file_rate, rate));
    let rate = resample.as_ref().map_or(rate, |d| d.out_rate());
    let mut ledger = Ledger::new(rate, center, snr, flex);
    let mut book = Book::default();
    let mut bytes = vec![0u8; 65_536 * 8];
    let mut pos: u64 = 0;
    let t0 = std::time::Instant::now();
    let mut shown = std::collections::BTreeMap::new();
    loop {
        let n = f.read(&mut bytes).expect("read");
        if n < 8 {
            break;
        }
        let (chunks, _) = bytes[..n - n % 8].as_chunks::<8>();
        let iq: Vec<C32> = chunks
            .iter()
            .map(|c| {
                C32::new(
                    f32::from_le_bytes([c[0], c[1], c[2], c[3]]),
                    f32::from_le_bytes([c[4], c[5], c[6], c[7]]),
                )
            })
            .collect();
        let iq = match resample.as_mut() {
            Some(d) => {
                let mut out = Vec::with_capacity(iq.len());
                d.process(&iq, &mut out);
                out
            }
            None => iq,
        };
        pos += iq.len() as u64;
        let now_ms = (pos as f64 / rate * 1e3) as i64;
        ledger.push(&mut book, &iq, now_ms, |m| {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (&m.decoded.model, &m.decoded.device).hash(&mut h);
            h.finish()
        });
        for s in book.take_changed() {
            shown.insert(s.id, s);
        }
        for b in book.take_new() {
            let what = if !b.decoded.is_empty() {
                format!(
                    "S{:<3} {} {}",
                    b.source,
                    b.decoded,
                    if b.also_read_as.is_empty() {
                        String::new()
                    } else {
                        format!("(also {} dropped)", b.also_read_as)
                    }
                )
            } else if b.source > 0 {
                format!("S{:<3} not decoded  {}", b.source, b.analysis)
            } else {
                "not decoded (over budget)".to_string()
            };
            println!(
                "B{:04} {:8.3} s  {:9.4} MHz  {:6.1} kHz  {:7.1} ms  S/N {:5.1}  rise {:4.1}  {}{}",
                b.id,
                b.at_ms as f64 / 1e3,
                b.freq_hz / 1e6,
                b.width_hz / 1e3,
                b.len_ms,
                b.snr_db,
                b.rise_db,
                what,
                if b.truncated {
                    " (start only)"
                } else if b.weak {
                    " (weak)"
                } else {
                    ""
                }
            );
        }
    }
    let secs = pos as f64 / rate;
    println!();
    for s in shown.values() {
        println!(
            "S{:<3} {:<22} {:9.4} MHz ({:+.1}/{:+.1} kHz)  {:5.1} kHz  S/N {:4.1}..{:4.1}  n={} decoded={} tx={} cadence={:.1}s linked={:?}",
            s.id,
            s.name(),
            s.freq_hz / 1e6,
            (s.freq_min_hz - s.freq_hz) / 1e3,
            (s.freq_max_hz - s.freq_hz) / 1e3,
            s.width_hz / 1e3,
            s.snr_min_db,
            s.snr_max_db,
            s.count,
            s.decoded,
            s.transmissions,
            s.cadence_s,
            s.linked
        );
        if !s.keying.is_empty() {
            println!(
                "       {}  bits {}",
                s.keying,
                s.bits.iter().take(4).cloned().collect::<Vec<_>>().join(" ")
            );
        }
        for c in &s.candidates {
            println!(
                "       could be {:<30} {:<13} {:<24} off {:.0} %{}",
                c.name,
                c.origin,
                c.timing,
                c.off_pct,
                if c.off_by_default { "  (off by default)" } else { "" }
            );
        }
    }
    let (sources, identified) = book.source_counts();
    println!(
        "# {:.1} s of capture in {:.1} s: {} bursts, {} decoded, {} sources ({} identified), {} skipped",
        secs,
        t0.elapsed().as_secs_f64(),
        book.seen,
        book.decoded,
        sources,
        identified,
        book.skipped
    );
}
