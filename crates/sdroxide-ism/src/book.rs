//! The receive ledger's book: every source a burst was filed under, and the
//! counters, for as long as the operator keeps it.
//!
//! # Sources
//!
//! Every burst is filed under a source — the transmitter it came from. A burst
//! that decodes names its source itself (model and ID out of its own frame).
//! One that does not is filed by what stays the same from one transmission of
//! a sender to the next: frequency (±5 kHz), level (within 10 dB of the S/N
//! range heard from it), occupied width (within a factor of 2.5) and keying (line code, short and long within 15 %). A burst too weak
//! for its keying to be read goes by frequency and width alone.
//! Bursts that fit no source open a putative one, `P1`, `P2` … in the order
//! first heard.
//!
//! The two meet: a putative source whose burst later decodes keeps its number
//! and becomes identified, and an identified source keeps the bursts of its
//! own that failed to decode (a repeat masked by a stronger one) rather than
//! leaving them to open a putative source of their own. Sources are kept for
//! the life of the lane — the day's book — not aged out: a remote pressed once
//! an hour is one source, not twenty-four.
//!
//! # Why the book is not the ledger
//!
//! The ledger (finder, ring, rtl_433 instances) is rebuilt whenever the window
//! moves — a retune, a band change, a rate change — and its state is all tied
//! to that window. The book is about the transmitters, whose frequencies are
//! absolute: it is handed from ledger to ledger, from one decoder lane to the
//! next and, through [`crate::IsmController::stop`], across the decoder being
//! switched off and on. Only [`Book::clear`] empties it.

// Without rtl433 nothing files a burst: the book is only carried and cleared.
#![cfg_attr(not(feature = "rtl433"), allow(dead_code))]

use std::collections::{HashMap, VecDeque};

use sdroxide_types::{IsmBurst, IsmSource};

/// Sources kept. Past it, the one heard longest ago is dropped from the
/// matching (the window keeps what it was sent).
const MAX_SOURCES: usize = 2000;
/// Frequency window for one source, Hz either side.
const SOURCE_HZ: f64 = 5_000.0;
/// Inside this much frequency and level, two keyings are one sender read two
/// ways, not two senders.
const SAME_HZ: f64 = 1_500.0;
const SAME_DB: f32 = 4.0;
/// Level window for one source, dB beyond the S/N range heard from it so far.
/// Wide enough for fading and a passing car's tyre sensor, narrow enough that
/// a 42 dB weather station does not swallow a 12 dB neighbour.
const SOURCE_DB: f32 = 10.0;
/// Rows kept for the next status. A status goes out every half second; this is
/// only a ceiling for a burst storm.
const NEW_CAP: usize = 500;

struct Source {
    /// What goes out to the window.
    pub_: IsmSource,
    /// Line code and short/long timing, when the analysis could read one.
    sig: Option<(String, f64, f64)>,
    /// When its transmissions started, Unix ms, oldest first: a burst more
    /// than [`TX_GAP_MS`] after the one before starts a transmission; the
    /// repeats inside one are not counted again.
    tx: VecDeque<i64>,
}

/// Bursts of one source closer than this are one transmission (a sensor
/// repeating its frame three to six times inside a second or two).
const TX_GAP_MS: i64 = 3_000;
/// Transmissions remembered per source, for the cadence.
const TX_KEPT: usize = 64;
/// Two sources' transmissions this close together are one event on the air.
const CO_MS: i64 = 1_500;
/// Co-occurrences before two sources are linked, and the share of the rarer
/// one's transmissions they must account for.
const CO_MIN: u32 = 3;
const CO_SHARE: f64 = 0.7;

/// The book. See the module notes.
#[derive(Default)]
pub struct Book {
    sources: Vec<Source>,
    next_source: u32,
    /// Ids of sources changed since the last `take_changed`.
    changed: Vec<u32>,
    /// When the book was opened (its first burst), Unix ms. 0 while empty.
    pub started_ms: i64,
    pub(crate) next_id: u64,
    /// Counts the clears, so a window holding a copy knows when to drop it.
    pub epoch: u32,
    pub seen: u64,
    pub decoded: u64,
    pub skipped: u64,
    new: Vec<IsmBurst>,
    /// How often two sources' transmissions fell together, by (lower id,
    /// higher id).
    co: HashMap<(u32, u32), u32>,
    #[cfg(feature = "rtl433")]
    pub(crate) catalog: Option<crate::catalog::Catalog>,
    /// The device table, carried while no decoder holds it (see
    /// [`crate::IsmController::stop`]). The worker owns it while running.
    pub(crate) devices: std::collections::HashMap<u64, sdroxide_types::IsmReport>,
}

impl Book {
    /// Empty it: every source and counter, numbering from 1 again. The
    /// window sees `started_ms` change and drops its copy.
    pub fn clear(&mut self) {
        #[cfg(feature = "rtl433")]
        let catalog = self.catalog.take();
        let epoch = self.epoch.wrapping_add(1);
        *self = Book { epoch, ..Book::default() };
        #[cfg(feature = "rtl433")]
        {
            self.catalog = catalog;
        }
    }

    /// Sources so far, and how many of them a decoder has named.
    pub fn source_counts(&self) -> (u32, u32) {
        let named = self.sources.iter().filter(|s| s.pub_.device_id.is_some()).count();
        (self.next_source, named as u32)
    }

    pub fn take_new(&mut self) -> Vec<IsmBurst> {
        std::mem::take(&mut self.new)
    }

    /// Queue a finished burst for the next status.
    pub fn push_new(&mut self, row: IsmBurst) {
        if self.new.len() < NEW_CAP {
            self.new.push(row);
        }
    }

    /// The sources that changed since the last call, whole.
    pub fn take_changed(&mut self) -> Vec<IsmSource> {
        let ids = std::mem::take(&mut self.changed);
        self.sources.iter().filter(|s| ids.contains(&s.pub_.id)).map(|s| s.pub_.clone()).collect()
    }

    /// File a burst under its source; returns the source's id.
    ///
    /// A decoded burst goes to the source of its device, or adopts a putative
    /// source it fits (which then keeps its number), or opens one. An
    /// undecoded burst goes to the source it fits — identified or putative,
    /// the most recently heard first — or opens a putative one.
    pub(crate) fn file(
        &mut self,
        row: &IsmBurst,
        sig: Option<(String, f64, f64)>,
        a: Option<&crate::pulses::Analysis>,
        named: Option<(u64, String)>,
    ) -> u32 {
        let close = |a: f64, b: f64| (a - b).abs() <= 0.15 * a.max(b);
        // Width within a factor of 2.5 (or 10 kHz): a narrow sensor and a
        // wideband one at the same frequency are two senders, but the width
        // the finder measures swings with S/N.
        let w0 = row.width_hz as f64;
        // How well a burst fits a source, smaller is better; `None` when it
        // cannot be that source at all. Frequency and level decide first; the
        // keying only separates two senders that are not also on one frequency
        // at one level — the same sender's keying is read differently from one
        // burst to the next often enough (three sources of one at 433.9345 MHz
        // when a differing keying alone kept them apart).
        let score = |s: &Source| -> Option<f64> {
            let p = &s.pub_;
            let df = (p.freq_hz - row.freq_hz).abs();
            let ws = p.width_hz as f64;
            // A sender stands still, so it arrives at about the level it did
            // before: a 12 dB burst is not the 42 dB weather station beside it.
            let below = (p.snr_min_db - row.snr_db).max(0.0);
            let above = (row.snr_db - p.snr_max_db).max(0.0);
            let dl = below.max(above);
            if df >= SOURCE_HZ
                || dl > SOURCE_DB
                || !(ws.max(w0) <= 2.5 * ws.min(w0) || (ws - w0).abs() < 10_000.0)
            {
                return None;
            }
            let same_keying = match (&s.sig, &sig) {
                (Some((m1, s1, l1)), Some((m2, s2, l2))) => {
                    Some(m1 == m2 && close(*s1, *s2) && close(*l1, *l2))
                }
                // A burst too weak for its keying to be read: frequency, level
                // and width are all there is. Not its length — the finder cuts
                // one sender's bursts at different lengths as S/N varies.
                _ => None,
            };
            if same_keying == Some(false) && (df > SAME_HZ || dl > SAME_DB) {
                return None;
            }
            let keying = if same_keying == Some(false) { 1.0 } else { 0.0 };
            Some(df / 1_000.0 + f64::from(dl) / 3.0 + keying)
        };
        let best = |pred: &dyn Fn(&Source) -> bool| {
            (0..self.sources.len())
                .filter(|&i| pred(&self.sources[i]))
                .filter_map(|i| score(&self.sources[i]).map(|sc| (i, sc)))
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        };
        let idx = match &named {
            Some((dev, _)) => self
                .sources
                .iter()
                .position(|s| s.pub_.device_id == Some(*dev))
                .or_else(|| best(&|s: &Source| s.pub_.device_id.is_none())),
            None => {
                // An undecoded burst joins a named device only when that is the
                // one named device it could be. Thirty-one smoke detectors on
                // one wireless M-Bus channel at one level all fit any burst
                // there, and "the closest" was a guess: up to 39 bursts filed
                // under a detector that decoded twice.
                let named_fits = self
                    .sources
                    .iter()
                    .filter(|s| s.pub_.device_id.is_some() && score(s).is_some())
                    .count();
                if named_fits > 1 {
                    best(&|s: &Source| s.pub_.device_id.is_none())
                } else {
                    best(&|_: &Source| true)
                }
            }
        };
        let idx = idx.unwrap_or_else(|| {
            if self.sources.len() >= MAX_SOURCES {
                let oldest = (0..self.sources.len())
                    .min_by_key(|&i| self.sources[i].pub_.last_ms)
                    .expect("full, so not empty");
                let gone = self.sources.remove(oldest).pub_.id;
                // Its co-transmission counts go with it, or `co` would grow
                // for the whole session and keep linking to an id no longer
                // in the book.
                self.co.retain(|k, _| k.0 != gone && k.1 != gone);
            }
            self.next_source += 1;
            let id = self.next_source;
            self.sources.push(Source {
                pub_: IsmSource {
                    id,
                    freq_hz: row.freq_hz,
                    freq_min_hz: row.freq_hz,
                    freq_max_hz: row.freq_hz,
                    width_hz: row.width_hz,
                    snr_min_db: row.snr_db,
                    snr_max_db: row.snr_db,
                    first_ms: row.at_ms,
                    ..Default::default()
                },
                sig: None,
                tx: VecDeque::new(),
            });
            self.sources.len() - 1
        });
        // A new transmission, or a repeat inside the current one.
        let new_tx = self.sources[idx].tx.back().is_none_or(|&t| row.at_ms - t > TX_GAP_MS);

        let s = &mut self.sources[idx];
        let p = &mut s.pub_;
        if let Some((dev, label)) = named {
            p.device_id = Some(dev);
            p.label = label;
            p.decoded += 1;
            // Named now: the guesses are answered.
            p.candidates.clear();
        }
        p.count += 1;
        p.last_ms = p.last_ms.max(row.at_ms);
        // Follow a drifting sender.
        p.freq_hz = 0.8 * p.freq_hz + 0.2 * row.freq_hz;
        p.freq_min_hz = p.freq_min_hz.min(row.freq_hz);
        p.freq_max_hz = p.freq_max_hz.max(row.freq_hz);
        p.width_hz = 0.8 * p.width_hz + 0.2 * row.width_hz;
        p.snr_min_db = p.snr_min_db.min(row.snr_db);
        p.snr_max_db = p.snr_max_db.max(row.snr_db);
        if let Some(a) = a.filter(|a| !a.modulation.is_empty()) {
            #[cfg(feature = "rtl433")]
            let new_keying = p.modulation != a.modulation || s.sig.is_none();
            p.keying = a.summary.clone();
            p.modulation = a.modulation.clone();
            p.bits = a.rows.clone();
            p.flex = a.flex.replacen("n=P,", &format!("n=P{},", p.id), 1);
            if s.sig.is_none() {
                s.sig = sig;
            }
            #[cfg(feature = "rtl433")]
            if new_keying
                && p.device_id.is_none()
                && let Some(cat) = &self.catalog
            {
                p.candidates = cat.rank(&a.modulation, a.short_us, a.long_us);
            }
        }
        let id = p.id;
        if !self.changed.contains(&id) {
            self.changed.push(id);
        }
        if new_tx {
            self.on_transmission(idx, row.at_ms);
        }
        id
    }

    /// A source started a transmission: update its cadence, and count it
    /// against every other source that transmitted at the same moment.
    fn on_transmission(&mut self, idx: usize, at_ms: i64) {
        {
            let s = &mut self.sources[idx];
            s.tx.push_back(at_ms);
            if s.tx.len() > TX_KEPT {
                s.tx.pop_front();
            }
            let (c, n) = cadence(&s.tx).unwrap_or((0.0, 0));
            s.pub_.cadence_s = c;
            s.pub_.cadence_n = n;
            s.pub_.transmissions = s.tx.len() as u32;
        }
        let me = self.sources[idx].pub_.id;
        let partners: Vec<u32> = self
            .sources
            .iter()
            .filter(|o| o.pub_.id != me)
            .filter(|o| o.tx.iter().rev().take(4).any(|&t| (t - at_ms).abs() <= CO_MS))
            .map(|o| o.pub_.id)
            .collect();
        for other in partners {
            let key = (me.min(other), me.max(other));
            *self.co.entry(key).or_insert(0) += 1;
        }
        self.relink(me);
    }

    /// Recompute which sources `id` is linked with, and theirs.
    ///
    /// Two sources are one device when their transmissions fall together at
    /// least [`CO_MIN`] times and for at least [`CO_SHARE`] of the rarer one's
    /// transmissions: a sender keying two frequencies, a sensor whose two frame
    /// types read as two keyings, the two tones of a wide FSK burst the finder
    /// split. Two independent sensors on similar cadences drift apart and drop
    /// under the share.
    fn relink(&mut self, id: u32) {
        let tx_of = |s: &Self, id: u32| {
            s.sources.iter().find(|o| o.pub_.id == id).map(|o| o.tx.len()).unwrap_or(0)
        };
        let mut touched = vec![id];
        let pairs: Vec<((u32, u32), u32)> =
            self.co.iter().filter(|(k, _)| k.0 == id || k.1 == id).map(|(k, v)| (*k, *v)).collect();
        let mut linked: Vec<u32> = Vec::new();
        for ((a, b), n) in pairs {
            let other = if a == id { b } else { a };
            let rarer = tx_of(self, a).min(tx_of(self, b)).max(1);
            if n >= CO_MIN && f64::from(n) >= CO_SHARE * rarer as f64 {
                linked.push(other);
            }
            touched.push(other);
        }
        for t in touched {
            let Some(i) = self.sources.iter().position(|o| o.pub_.id == t) else { continue };
            let before = self.sources[i].pub_.linked.clone();
            let mut l: Vec<u32> =
                self.sources[i].pub_.linked.iter().copied().filter(|&x| x != id).collect();
            if t == id {
                l = linked.clone();
            } else if linked.contains(&t) {
                l.push(id);
            }
            l.sort_unstable();
            l.dedup();
            if l != before {
                self.sources[i].pub_.linked = l;
                if !self.changed.contains(&t) {
                    self.changed.push(t);
                }
            }
        }
    }
}

/// Line code and timing of an analysis, for grouping — `None` when it read none.
/// The period a source transmits at, seconds, and how many intervals agree
/// with it — `None` until at least three do.
///
/// Gaps that are two to four periods long (a transmission missed: too weak,
/// masked by a stronger one) count for the period they are a multiple of.
fn cadence(tx: &VecDeque<i64>) -> Option<(f32, u32)> {
    if tx.len() < 4 {
        return None;
    }
    let iv: Vec<f64> = tx.iter().zip(tx.iter().skip(1)).map(|(a, b)| (b - a) as f64).collect();
    let mut sorted = iv.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    // The shortest common interval is the period; a missed transmission only
    // ever makes an interval longer.
    let t0 = sorted[sorted.len() / 4];
    if t0 < TX_GAP_MS as f64 {
        return None;
    }
    let mut per: Vec<f64> = iv
        .iter()
        .filter_map(|&x| {
            let k = (x / t0).round();
            (1.0..=4.0).contains(&k).then_some(x / k).filter(|p| (p - t0).abs() <= 0.08 * t0)
        })
        .collect();
    if per.len() < 3 || (per.len() as f64) < 0.7 * iv.len() as f64 {
        return None;
    }
    per.sort_by(|a, b| a.total_cmp(b));
    Some(((per[per.len() / 2] / 1000.0) as f32, per.len() as u32))
}

pub(crate) fn signature(a: &crate::pulses::Analysis) -> Option<(String, f64, f64)> {
    if a.modulation.is_empty() {
        return None;
    }
    let num = |key: &str| {
        a.flex.split(',').find_map(|kv| kv.strip_prefix(key)).and_then(|v| v.parse::<f64>().ok())
    };
    Some((a.modulation.clone(), num("s=")?, num("l=")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx(times_s: &[f64]) -> VecDeque<i64> {
        times_s.iter().map(|t| (t * 1000.0) as i64).collect()
    }

    #[test]
    fn a_steady_sensor_has_a_cadence() {
        let (c, n) = cadence(&tx(&[0.0, 57.0, 114.1, 170.9, 228.0])).expect("cadence");
        assert!((c - 57.0).abs() < 0.5, "{c}");
        assert_eq!(n, 4);
    }

    #[test]
    fn a_missed_transmission_does_not_break_it() {
        // 171 s gap: two periods of 57, plus one missed.
        let (c, _) = cadence(&tx(&[0.0, 57.0, 114.0, 228.0, 285.0, 342.0])).expect("cadence");
        assert!((c - 57.0).abs() < 0.5, "{c}");
    }

    #[test]
    fn random_presses_have_none() {
        assert!(cadence(&tx(&[0.0, 13.0, 70.0, 81.0, 200.0, 207.0])).is_none());
    }

    fn burst(at_s: f64, mhz: f64) -> IsmBurst {
        IsmBurst {
            at_ms: (at_s * 1000.0) as i64,
            freq_hz: mhz * 1e6,
            width_hz: 5_000.0,
            len_ms: 50.0,
            snr_db: 15.0,
            ..Default::default()
        }
    }

    #[test]
    fn two_frequencies_that_always_send_together_are_one_device() {
        let mut b = Book::default();
        let mut a_id = 0;
        let mut c_id = 0;
        for k in 0..5 {
            let t = k as f64 * 60.0;
            a_id = b.file(&burst(t, 433.90), None, None, None);
            c_id = b.file(&burst(t + 0.4, 434.10), None, None, None);
            // An unrelated sender on its own rhythm.
            b.file(&burst(t * 0.77 + 20.0, 433.70), None, None, None);
        }
        let a = b.sources.iter().find(|s| s.pub_.id == a_id).unwrap();
        assert_eq!(a.pub_.linked, vec![c_id], "{:?}", a.pub_);
        let lone = b.sources.iter().find(|s| (s.pub_.freq_hz - 433.70e6).abs() < 1.0).unwrap();
        assert!(lone.pub_.linked.is_empty(), "{:?}", lone.pub_);
        assert!((a.pub_.cadence_s - 60.0).abs() < 0.5, "{}", a.pub_.cadence_s);
    }
}
