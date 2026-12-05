//! The receive ledger: find every burst in the window, then decode each one in a
//! channel of its own.
//!
//! ```text
//! window IQ ─┬─► Finder (spectrogram) ──► Found { when, where, how wide, S/N }
//!            │                                   │
//!            └─► ring (≈2.5 s) ──► cut [start−20 ms, end+20 ms]
//!                                       │
//!                                       ▼
//!                    Ddc to 250 kS/s on the burst, band-pass to its width
//!                                       │
//!                                       ▼
//!                      rtl_433 (reset, feed, flush) ──► decoded | unknown
//! ```
//!
//! # Why per burst
//!
//! rtl_433 fed the whole window measures each burst against the whole window's
//! noise and wants 9 dB above it (`min_snr`, see vendored `r_api.c`), so narrow
//! sensors are lost on a wide window — and the window has to be wide, because
//! the 433 MHz band is 1.74 MHz across and sensors drift. Cut to its own width a
//! burst keeps the S/N it has in its own bins. On a three-minute 433.92 MHz
//! capture this took the decodes from 12 to 16; the four new ones are a Nexus-TH
//! and a Schrader tyre sensor, both narrow, both 19–23 dB in their own bins.
//!
//! # Why still 250 kS/s
//!
//! rtl_433's decoders time pulses in microseconds and its FSK demodulator wants
//! room either side of the tones, so the channel is not *decimated* to the
//! burst's width but *filtered* to it at rtl_433's own rate. The noise outside
//! the burst is gone either way; the samples rtl_433 sees keep its resolution.
//!
//! # Sources
//!
//! Each burst is filed under a source in the [`Book`], which outlives the
//! ledger: see [`crate::book`].

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use sdroxide_dsp::{Complex32 as C32, ComplexFir, Ddc, bandpass_taps};
use sdroxide_types::IsmBurst;

use crate::book::Book;

use crate::finder::{Finder, Found};
use crate::rtl433::{map, sys};

/// Longest burst held whole, seconds. A Bresser 3CH sends for 1.8 s.
const MAX_BURST_S: f64 = 2.0;
/// Margin before and after a burst handed to rtl_433, seconds: its filters and
/// its noise estimate need a little of what is around the burst.
const MARGIN_S: f64 = 0.02;
/// rtl_433's own rate. See the module notes for why the channel is filtered,
/// not decimated, to the burst.
const RTL_RATE_HZ: f64 = 250_000.0;
/// A burst at least this wide is fast FSK and gets [`FAST_FSK_RATE_HZ`].
const FAST_FSK_HZ: f64 = 150_000.0;
/// What rtl_433's wireless M-Bus C/T decoder asks for (`-s 1200k`).
const FAST_FSK_RATE_HZ: f64 = 1_250_000.0;
/// Narrowest channel cut around a burst. Below this a drifting sensor's start
/// and end fall off the edge.
const MIN_CHANNEL_HZ: f64 = 50_000.0;
/// Share of each second the decoder may spend on rtl_433. Past it, bursts are
/// counted as skipped rather than decoded, so a burst storm costs a bounded
/// amount of CPU and never backs the IQ queue up.
const DECODE_BUDGET: f64 = 0.5;
pub struct Ledger {
    rate_hz: f64,
    center_hz: f64,
    finder: Finder,
    ring: VecDeque<C32>,
    ring_cap: usize,
    /// Stream index of `ring.front()`.
    ring_start: u64,
    /// rtl_433 instances by input rate; there are only ever one or three.
    insts: Vec<(f64, sys::Instance)>,
    flex: Vec<String>,
    /// Load accounting: work done in the current second, and the last full one.
    second_start: Instant,
    busy: Duration,
    decode_busy: Duration,
    pub load: f32,
}

/// One decode the ledger produced, for the device table.
pub struct Decode {
    pub mapped: map::Mapped,
}

impl Ledger {
    /// `flex`: the operator's flex specs, already validated.
    pub fn new(rate_hz: f64, center_hz: f64, snr_db: f32, flex: Vec<String>) -> Ledger {
        let ring_cap = ((MAX_BURST_S + 4.0 * MARGIN_S + 0.1) * rate_hz) as usize;
        Ledger {
            rate_hz,
            center_hz,
            finder: Finder::new(rate_hz, snr_db, MAX_BURST_S),
            ring: VecDeque::with_capacity(ring_cap),
            ring_cap,
            ring_start: 0,
            insts: Vec::new(),
            flex,
            second_start: Instant::now(),
            busy: Duration::ZERO,
            decode_busy: Duration::ZERO,
            load: 0.0,
        }
    }

    pub fn set_threshold_db(&mut self, db: f32) {
        self.finder.set_threshold_db(db);
    }

    /// Feed window IQ. Returns what decoded, for the device table; every burst
    /// also lands in the ledger rows, decoded or not.
    pub fn push(
        &mut self,
        book: &mut Book,
        iq: &[C32],
        now_ms: i64,
        id_of: impl Fn(&map::Mapped) -> u64,
    ) -> Vec<Decode> {
        let t0 = Instant::now();
        if book.started_ms == 0 {
            book.started_ms = now_ms;
        }
        // Ring first, so a burst the finder closes in this block is in it.
        self.ring.extend(iq.iter().copied());
        while self.ring.len() > self.ring_cap {
            self.ring.pop_front();
            self.ring_start += 1;
        }
        let found = self.finder.push(iq);
        let stream_end = self.ring_start + self.ring.len() as u64;

        let mut out = Vec::new();
        for f in found {
            book.seen += 1;
            // When it started, from how far before the end of what has arrived.
            let ago_ms = (stream_end.saturating_sub(f.start)) as f64 / self.rate_hz * 1e3;
            let at_ms = now_ms - ago_ms as i64;
            let len_ms = ((f.end - f.start) as f64 / self.rate_hz * 1e3) as f32;
            let freq_hz = self.center_hz + f.offset_hz;
            let mut row = IsmBurst {
                id: book.next_id + 1,
                at_ms,
                freq_hz,
                width_hz: f.width_hz as f32,
                len_ms,
                snr_db: f.snr_db,
                rise_db: f.rise_db,
                truncated: f.truncated,
                weak: f.weak,
                ..Default::default()
            };
            book.next_id += 1;

            let over_budget = self.decode_busy.as_secs_f64()
                > DECODE_BUDGET * self.second_start.elapsed().as_secs_f64().max(0.2);
            let (decodes, chan) = if over_budget {
                book.skipped += 1;
                (Vec::new(), None)
            } else {
                let td = Instant::now();
                let (d, c) = self.decode(&f);
                self.decode_busy += td.elapsed();
                (d, c)
            };

            // What it looks like, decoded or not: how it is keyed says more
            // about which sender it is than its length does, and an identified
            // source's keying is what lets its failed repeats find it.
            let a = chan.as_ref().map(|(c, rate)| crate::pulses::analyse(c, *rate, "P"));
            let sig = a.as_ref().and_then(crate::book::signature);
            if let Some(a) = &a {
                row.analysis = a.summary.clone();
                row.bits = a.rows.clone();
            }
            // Two decoders reading one burst as two devices: rtl_433's Nexus
            // decoder, which checks nothing, also "reads" every Bresser 3CH
            // burst, with the Bresser's own ID and temperature. Where one of
            // the readings passed an integrity check, the unchecked ones are
            // misreadings: dropped from the device table, kept as a note.
            let (decodes, also) = drop_unchecked(decodes);
            let named = decodes.first().map(|first| {
                book.decoded += 1;
                let d = &first.decoded;
                // Wireless M-Bus carries maker and type in the model already
                // (see `map::map_event`).
                let model = d.model.clone().unwrap_or_default();
                let mut label = if d.device.is_empty() || d.device == "—" {
                    model
                } else {
                    format!("{model} #{}", d.device)
                };
                row.decoded = label.clone();
                if decodes.len() > 1 {
                    row.decoded.push_str(&format!(" ×{}", decodes.len()));
                }
                if !also.is_empty() {
                    row.also_read_as = also.join(", ");
                }
                let id = id_of(first);
                row.device_id = Some(id);
                if label.is_empty() {
                    label = "decoded".into();
                }
                (id, label)
            });
            if !over_budget {
                row.source = book.file(&row, sig, a.as_ref(), named);
            }
            // The catalogue is read out of rtl_433 once, from the first
            // instance there is, and kept with the book.
            if book.catalog.is_none()
                && let Some((_, inst)) = self.insts.first()
            {
                book.catalog = Some(crate::catalog::Catalog::new(inst));
            }
            book.push_new(row);
            out.extend(decodes.into_iter().map(|mapped| Decode { mapped }));
        }

        self.busy += t0.elapsed();
        let el = self.second_start.elapsed();
        if el >= Duration::from_secs(1) {
            self.load = (self.busy.as_secs_f64() / el.as_secs_f64()) as f32;
            self.busy = Duration::ZERO;
            self.decode_busy = Duration::ZERO;
            self.second_start = Instant::now();
        }
        out
    }

    /// Cut the burst out of the ring, filter it to its width, and let rtl_433
    /// read it alone.
    ///
    /// Also hands back the channel it cut and its rate, for the pulse analysis
    /// of a burst nothing decoded.
    fn decode(&mut self, f: &Found) -> (Vec<map::Mapped>, Option<(Vec<C32>, f64)>) {
        let margin = (MARGIN_S * self.rate_hz) as u64;
        let s0 = f.start.saturating_sub(margin).max(self.ring_start);
        let s1 = (f.end + margin).min(self.ring_start + self.ring.len() as u64);
        if s1 <= s0 + 16 {
            return (Vec::new(), None);
        }
        let seg: Vec<C32> = self
            .ring
            .range((s0 - self.ring_start) as usize..(s1 - self.ring_start) as usize)
            .copied()
            .collect();

        // Wide enough for the burst and its drift; at rtl_433's own rate unless
        // the burst itself is wider than that leaves room for.
        let need = (f.width_hz * 1.5).max(MIN_CHANNEL_HZ);
        let target = if f.width_hz >= FAST_FSK_HZ {
            // Fast FSK (wireless M-Bus modes C and T at 100 kchip/s, ±50 kHz):
            // rtl_433's decoder for it wants 12 samples a chip, 1.2 MS/s, and
            // reads nothing at the 500 kS/s the width alone would ask for.
            FAST_FSK_RATE_HZ
        } else if need <= RTL_RATE_HZ * 0.8 {
            RTL_RATE_HZ
        } else if need <= 500_000.0 * 0.8 {
            500_000.0
        } else {
            1_000_000.0
        }
        .min(self.rate_hz);
        let mut ddc = Ddc::new(self.rate_hz, target);
        ddc.set_offset_hz(f.offset_hz);
        let rate = ddc.out_rate();
        let mut chan = Vec::with_capacity(seg.len());
        ddc.process(&seg, &mut chan);
        if need < rate * 0.8 {
            let mut fir = ComplexFir::new(bandpass_taps(127, -need / 2.0, need / 2.0, rate));
            let mut filtered = Vec::with_capacity(chan.len());
            fir.process(&chan, &mut filtered);
            chan = filtered;
        }

        // Near full scale, as an RTL-SDR with its own gain would deliver: the
        // window's level says nothing about a burst cut out of it.
        let peak = chan.iter().map(|s| s.norm()).fold(0.0f32, f32::max);
        if peak <= 0.0 {
            return (Vec::new(), None);
        }
        let k = 0.7 * 32767.0 / peak;
        let mut cs16 = Vec::with_capacity(chan.len() * 2);
        for s in &chan {
            cs16.push((s.re * k) as i16);
            cs16.push((s.im * k) as i16);
        }

        let freq = self.center_hz + f.offset_hz;
        let Some(inst) = self.inst_for(rate) else { return (Vec::new(), None) };
        inst.reset();
        inst.set_center_hz(freq as u32);
        let mut events = inst.feed(&cs16);
        events.extend(inst.flush());
        let mapped: Vec<map::Mapped> =
            events.iter().filter_map(|kvs| map::map_event(kvs, freq)).collect();
        (mapped, Some((chan, rate)))
    }

    fn inst_for(&mut self, rate: f64) -> Option<&mut sys::Instance> {
        if let Some(i) = self.insts.iter().position(|(r, _)| (r - rate).abs() < 1.0) {
            return Some(&mut self.insts[i].1);
        }
        sys::install_log_handler();
        let mut inst = sys::Instance::new(rate as u32, self.center_hz as u32)?;
        for spec in &self.flex {
            let _ = inst.register_flex(spec);
        }
        self.insts.push((rate, inst));
        self.insts.last_mut().map(|(_, i)| i)
    }
}

/// Where one decoder that verified an integrity check read a burst, drop the
/// readings of the ones that did not: the models dropped come back as a note.
///
/// rtl_433's Nexus decoder checks nothing and "reads" every Bresser 3CH burst
/// too, with the Bresser's own ID and temperature — one sensor, two devices in
/// the table, until this.
fn drop_unchecked(decodes: Vec<map::Mapped>) -> (Vec<map::Mapped>, Vec<String>) {
    if !decodes.iter().any(|d| d.checked) {
        return (decodes, Vec::new());
    }
    let mut also: Vec<String> = Vec::new();
    let kept = decodes
        .into_iter()
        .filter(|d| {
            if !d.checked {
                let model = d.decoded.model.clone().unwrap_or_default();
                if !also.contains(&model) {
                    also.push(model);
                }
            }
            d.checked
        })
        .collect();
    (kept, also)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::Decoded;
    use sdroxide_types::IsmProtocol;

    fn mapped(model: &str, checked: bool) -> map::Mapped {
        map::Mapped {
            decoded: Decoded {
                protocol: IsmProtocol::Rtl433,
                model: Some(model.into()),
                device: "179/1".into(),
                readings: Vec::new(),
                extra: Vec::new(),
                encrypted: false,
                raw_hex: String::new(),
            },
            freq_hz: 433.93e6,
            snr_db: None,
            checked,
        }
    }

    #[test]
    fn an_unchecked_misreading_beside_a_checked_decode_is_dropped() {
        let (kept, also) =
            drop_unchecked(vec![mapped("Nexus-TH", false), mapped("Bresser-3CH", true)]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].decoded.model.as_deref(), Some("Bresser-3CH"));
        assert_eq!(also, vec!["Nexus-TH".to_string()]);
    }

    #[test]
    fn an_unchecked_decode_alone_stays() {
        let (kept, also) = drop_unchecked(vec![mapped("Nexus-TH", false)]);
        assert_eq!(kept.len(), 1);
        assert!(also.is_empty());
    }
}
