// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Hans-Dieter Zucht. Redistributions must keep this notice and the NOTICE file (author and sources).
//! The realtime model as an audio filter: 48 kHz in, the same number of
//! samples out, at a fixed delay, never blocking the caller.
//!
//! The network runs on a thread of its own, in 100 ms steps
//! ([`crate::echtzeit::STUECK`]). The audio thread hands it whole steps and
//! takes back whatever it has finished; every output sample is the input sample
//! [`Strom::latency`] samples earlier, as isolated voice mixed with a share of
//! the original. A step the GPU has not finished in time is not waited for: that
//! stretch goes out as the delayed original, so the audio never stalls.
//!
//! The model file is Inworld's own checkpoint, fetched once from Hugging Face
//! at a pinned revision and checked by SHA-256, then read from disk. Until it is
//! loaded the filter passes the delayed original, so switching it on changes the
//! delay at once and the voice isolation fades in when ready.
//!
//! Model: Inworld Voice Isolator v1, realtime (Apache-2.0, Inworld AI),
//! https://github.com/inworld-ai/voice-isolator ,
//! https://huggingface.co/inworld/voice-isolator .

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use crate::echtzeit::{Echtzeit, STUECK};

/// Where the weights come from: Inworld's repository, pinned to the revision
/// this port was checked against, and the file's SHA-256 there.
pub const MODEL_FILE: &str = "denoiser_realtime.safetensors";
pub const MODEL_REVISION: &str = "9b0285b3fe8403aa8e2f1dbb2165a80a4294c970";
pub const MODEL_SHA256: &str = "76598f05523c0669e76562a8b2f31c9d395fca316e80c907ee11775e7497ae0f";
pub const MODEL_BYTES: u64 = 232_780_800;

/// The download URL of [`MODEL_FILE`] at [`MODEL_REVISION`].
pub fn model_url() -> String {
    format!("https://huggingface.co/inworld/voice-isolator/resolve/{MODEL_REVISION}/{MODEL_FILE}")
}

/// The band the network is run over, in kHz. Above it the output is silent and
/// the original share is all there is: the network costs about a third less,
/// and with the top bands cut the realtime model no longer mistakes
/// processed amateur speech for noise (measured on an SSB clip).
pub const BAND_KHZ: u32 = 6;

/// Steps after the stream starts that the realtime check leaves alone: the
/// first ones after warming up can be slow on any GPU.
const GPU_CHECK_SKIP: u32 = 30;
/// Steps per realtime check window (10 s).
const GPU_CHECK_WINDOW: u32 = 100;
/// Late steps in one window that make the GPU too slow for this model: a
/// quarter of the window means a quarter of the time the original goes out
/// instead of the voice, and the queue of steps behind it only grows.
const GPU_CHECK_LATE: u32 = 25;

/// The model is fetched in pieces of this size, each a request of its own
/// with [`DOWNLOAD_PIECE_TIMEOUT`], so a stalled connection fails within that
/// time instead of hanging, and a new try goes on from the `.part` file.
const DOWNLOAD_PIECE: u64 = 4 << 20;
/// A piece of [`DOWNLOAD_PIECE`] that takes longer than this (under about
/// 280 kbit/s) counts as a stalled download.
const DOWNLOAD_PIECE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
/// Connecting, and waiting for the response headers, per request.
const DOWNLOAD_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Tries per piece before the download gives up for now.
const DOWNLOAD_TRIES: u32 = 3;

/// Delay through the stream: one step gathered, the model's own look-ahead
/// (2944 samples, measured), and one step of room for the GPU to finish in.
pub const LATENCY: usize = STUECK + 2944 + STUECK;

/// What the filter is doing.
#[derive(Debug, Clone, PartialEq)]
pub enum Zustand {
    /// Fetching the model; the fraction done.
    Herunterladen(f32),
    /// Reading the weights and warming the GPU up.
    Laden,
    Bereit,
    /// It will not run on this machine; the reason.
    Fehler(String),
}

const S_LADEN: u8 = 0;
const S_DOWNLOAD: u8 = 1;
const S_BEREIT: u8 = 2;
const S_FEHLER: u8 = 3;

/// What the worker shares with the audio side.
struct Geteilt {
    status: AtomicU8,
    /// Download progress, permille.
    promille: AtomicU32,
    fehler: Mutex<String>,
    /// Steps the GPU did not finish in time, since the last reset.
    unterlaeufe: AtomicU64,
    /// The audio side's current generation: queued steps of an older one are
    /// skipped rather than run.
    gen: AtomicU64,
}

enum Auftrag {
    /// A step of input, with the generation it belongs to.
    Schritt(u64, Vec<f32>),
    /// Forget the stream so far (a new generation starts).
    Neu,
}

pub struct Strom {
    geteilt: Arc<Geteilt>,
    tx: Sender<Auftrag>,
    rx: Receiver<(u64, Vec<f32>)>,
    /// Current generation; outputs of an older one are dropped.
    gen: u64,
    /// Share of the original in the output, 0–1.
    original: f32,
    /// Input gathered towards the next step.
    sammel: Vec<f32>,
    /// The last [`LATENCY`] input samples: the dry signal, delayed.
    trocken: VecDeque<f32>,
    /// Isolated output, and the input index of its first sample.
    nass: VecDeque<f32>,
    nass_ab: u64,
    /// Input index of the first sample of this generation sent to the model.
    basis: u64,
    /// Samples taken in this generation.
    n_ein: u64,
    /// Whether this generation has started sending (the model was ready).
    sendet: bool,
    /// Wait for the model instead of passing the original when it is late.
    /// For tests and offline use only: the audio thread must never wait.
    pub warten: bool,
    /// The realtime check: steps due since the stream started (up to
    /// [`GPU_CHECK_SKIP`] plus the window), and the late ones in the window.
    faellig: u32,
    spaet: u32,
}

impl Strom {
    /// Starts the worker, which fetches the model into `dir` if it is not
    /// there, loads it and warms the GPU up. Returns at once.
    pub fn new(dir: PathBuf) -> Self {
        let (strom, auftrag_rx, ergebnis_tx) = Self::ohne_arbeiter();
        let g = Arc::clone(&strom.geteilt);
        let gestartet = std::thread::Builder::new()
            .name("voili".into())
            .spawn(move || arbeiter(dir, g, auftrag_rx, ergebnis_tx));
        if let Err(e) = gestartet {
            fehler(&strom.geteilt, format!("could not start its thread: {e}"));
        }
        strom
    }

    /// The stream with the worker's ends of its channels, for [`Self::new`]
    /// to hand to the worker (and a test to play it).
    fn ohne_arbeiter() -> (Self, Receiver<Auftrag>, Sender<(u64, Vec<f32>)>) {
        let geteilt = Arc::new(Geteilt {
            status: AtomicU8::new(S_LADEN),
            promille: AtomicU32::new(0),
            fehler: Mutex::new(String::new()),
            unterlaeufe: AtomicU64::new(0),
            gen: AtomicU64::new(0),
        });
        let (tx, auftrag_rx) = channel::<Auftrag>();
        let (ergebnis_tx, rx) = channel::<(u64, Vec<f32>)>();
        let strom = Strom {
            geteilt,
            tx,
            rx,
            gen: 0,
            original: 0.05,
            sammel: Vec::with_capacity(STUECK),
            trocken: VecDeque::with_capacity(LATENCY + 1),
            nass: VecDeque::new(),
            nass_ab: 0,
            basis: 0,
            n_ein: 0,
            sendet: false,
            warten: false,
            faellig: 0,
            spaet: 0,
        };
        (strom, auftrag_rx, ergebnis_tx)
    }

    pub fn zustand(&self) -> Zustand {
        match self.geteilt.status.load(Ordering::Acquire) {
            S_DOWNLOAD => Zustand::Herunterladen(
                self.geteilt.promille.load(Ordering::Relaxed) as f32 / 1000.0,
            ),
            S_BEREIT => Zustand::Bereit,
            S_FEHLER => {
                Zustand::Fehler(self.geteilt.fehler.lock().map(|s| s.clone()).unwrap_or_default())
            }
            _ => Zustand::Laden,
        }
    }

    /// Steps the GPU did not finish in time since the last reset.
    pub fn unterlaeufe(&self) -> u64 {
        self.geteilt.unterlaeufe.load(Ordering::Relaxed)
    }

    /// Delay from input to output, in samples at 48 kHz.
    pub fn latency(&self) -> usize {
        LATENCY
    }

    /// Share of the original in the output (0 = voice only, 1 = original).
    pub fn set_original(&mut self, share: f32) {
        self.original = if share.is_finite() { share.clamp(0.0, 1.0) } else { 0.05 };
    }

    /// Forget the stream: the delay line empties and the model starts over.
    pub fn reset(&mut self) {
        self.gen += 1;
        self.geteilt.gen.store(self.gen, Ordering::Relaxed);
        let _ = self.tx.send(Auftrag::Neu);
        self.sammel.clear();
        self.trocken.clear();
        self.nass.clear();
        self.n_ein = 0;
        self.nass_ab = 0;
        self.basis = 0;
        self.sendet = false;
        self.faellig = 0;
        self.spaet = 0;
        self.geteilt.unterlaeufe.store(0, Ordering::Relaxed);
    }

    /// One step came due: on time or `late`. A window with too many late ones
    /// stops the filter for good, and the worker with it.
    fn schritt_faellig(&mut self, late: bool) {
        self.faellig += 1;
        if self.faellig <= GPU_CHECK_SKIP {
            return;
        }
        self.spaet += u32::from(late);
        if self.faellig - GPU_CHECK_SKIP < GPU_CHECK_WINDOW {
            return;
        }
        if self.spaet >= GPU_CHECK_LATE {
            fehler(
                &self.geteilt,
                format!(
                    "the GPU is too slow for this model ({} of {GPU_CHECK_WINDOW} steps late)",
                    self.spaet
                ),
            );
        }
        self.faellig = GPU_CHECK_SKIP;
        self.spaet = 0;
    }

    /// Filters `audio` (48 kHz) in place: each sample out is the sample
    /// [`LATENCY`] earlier, isolated and mixed.
    pub fn process(&mut self, audio: &mut [f32]) {
        let bereit = self.geteilt.status.load(Ordering::Acquire) == S_BEREIT;
        // Collect what the worker has finished.
        while let Ok((gen, y)) = self.rx.try_recv() {
            if gen == self.gen {
                self.nass.extend(y);
            }
        }
        for s in audio.iter_mut() {
            let x = *s;
            // Start sending on a step boundary of this generation once ready.
            if !self.sendet && bereit && self.sammel.is_empty() {
                self.sendet = true;
                self.basis = self.n_ein;
                self.nass_ab = self.basis;
            }
            if self.sendet && bereit {
                self.sammel.push(x);
                if self.sammel.len() == STUECK {
                    let block = std::mem::replace(&mut self.sammel, Vec::with_capacity(STUECK));
                    let _ = self.tx.send(Auftrag::Schritt(self.gen, block));
                }
            }
            self.trocken.push_back(x);
            self.n_ein += 1;
            let aus = if self.trocken.len() > LATENCY {
                let trocken = self.trocken.pop_front().unwrap_or(0.0);
                let p = self.n_ein - 1 - LATENCY as u64;
                if self.warten && self.sendet && p >= self.basis {
                    while self.nass_ab + self.nass.len() as u64 <= p {
                        match self.rx.recv() {
                            Ok((gen, y)) if gen == self.gen => self.nass.extend(y),
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                }
                // Isolated samples older than p are of no use any more.
                while self.nass_ab < p && !self.nass.is_empty() {
                    self.nass.pop_front();
                    self.nass_ab += 1;
                }
                // The first sample of a step: the step came due.
                let faellig = self.sendet
                    && p >= self.basis
                    && (p - self.basis).is_multiple_of(STUECK as u64);
                if self.sendet && p >= self.basis && self.nass_ab == p && !self.nass.is_empty() {
                    let nass = self.nass.pop_front().unwrap_or(0.0);
                    self.nass_ab += 1;
                    if faellig {
                        self.schritt_faellig(false);
                    }
                    (1.0 - self.original) * nass + self.original * trocken
                } else {
                    if self.sendet && p >= self.basis && self.nass_ab <= p {
                        // The model owed this sample and has not delivered it.
                        if faellig {
                            self.geteilt.unterlaeufe.fetch_add(1, Ordering::Relaxed);
                            self.schritt_faellig(true);
                        }
                        self.nass_ab = self.nass_ab.max(p + 1);
                    }
                    trocken
                }
            } else {
                0.0
            };
            *s = aus;
        }
    }
}

fn setze(g: &Geteilt, status: u8) {
    g.status.store(status, Ordering::Release);
}

fn fehler(g: &Geteilt, msg: String) {
    if let Ok(mut f) = g.fehler.lock() {
        *f = msg;
    }
    setze(g, S_FEHLER);
}

/// What a caught panic said. Burn and CubeCL report every GPU failure by
/// panicking, so this text is the only account of what went wrong (#1045).
fn panik_text(p: &(dyn std::any::Any + Send)) -> String {
    let text = p
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| p.downcast_ref::<&str>().copied())
        .unwrap_or("no reason given");
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The first part of `text`, short enough for a notice on screen; the log has
/// all of it.
fn kurz(text: &str) -> String {
    const MAX: usize = 160;
    match text.char_indices().nth(MAX) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    }
}

/// The worker: fetch, load, warm up, then one network step per input step.
fn arbeiter(dir: PathBuf, g: Arc<Geteilt>, rx: Receiver<Auftrag>, tx: Sender<(u64, Vec<f32>)>) {
    let pfad = dir.join(MODEL_FILE);
    {
        // One download at a time: every receive chain has a stream of its
        // own, and two writing the same `.part` file both lose.
        static DOWNLOAD: Mutex<()> = Mutex::new(());
        let _one = DOWNLOAD.lock().unwrap_or_else(|e| e.into_inner());
        if !pfad.exists() {
            setze(&g, S_DOWNLOAD);
            // A failed download keeps its `.part`: the next try goes on from it.
            if let Err(e) = herunterladen(&pfad, &g) {
                fehler(&g, format!("model download failed: {e}"));
                return;
            }
        }
    }
    setze(&g, S_LADEN);
    // Which GPU it is, once that is known, for the messages below.
    let gpu = Mutex::new(None::<String>);
    let geladen = std::panic::catch_unwind(|| {
        let roh = crate::Roh::lade_hf(&pfad.to_string_lossy())?;
        let dev = crate::geraet();
        // Opens the device, so a machine without a usable one fails here.
        if let Some(id) = dev.as_dispatch().identity() {
            tracing::info!(gpu = %id.name, target = %id.fingerprint, card = ?id.physical, "Voice NR: GPU opened");
            *gpu.lock().unwrap_or_else(|e| e.into_inner()) = Some(id.name);
        }
        let mut rt = Echtzeit::aus_roh(roh, &dev, 2, None);
        rt.setze_khz(BAND_KHZ);
        rt.aufwaermen();
        rt.zuruecksetzen();
        Ok::<_, String>(rt)
    });
    let mut rt = match geladen {
        Ok(Ok(rt)) => rt,
        Ok(Err(e)) => return fehler(&g, e),
        Err(p) => {
            let why = panik_text(p.as_ref());
            let gpu = gpu.into_inner().unwrap_or_else(|e| e.into_inner());
            tracing::warn!(?gpu, "Voice NR: loading the model failed: {why}");
            return fehler(
                &g,
                match gpu {
                    Some(gpu) => format!("the model could not be set up on {gpu}: {}", kurz(&why)),
                    None => format!("no GPU could be opened: {}", kurz(&why)),
                },
            );
        }
    };
    setze(&g, S_BEREIT);
    // The generation the model's state belongs to; None right after a reset.
    let mut gen_jetzt: Option<u64> = None;
    while let Ok(a) = rx.recv() {
        match a {
            Auftrag::Neu => {
                rt.zuruecksetzen();
                gen_jetzt = None;
            }
            Auftrag::Schritt(gen, block) => {
                // The audio side gave up on it (too slow): free the GPU.
                if g.status.load(Ordering::Acquire) == S_FEHLER {
                    return;
                }
                // Queued before a reset: nobody waits for it any more.
                if gen < g.gen.load(Ordering::Relaxed) {
                    continue;
                }
                if gen_jetzt.is_some_and(|g| g != gen) {
                    rt.zuruecksetzen();
                }
                gen_jetzt = Some(gen);
                let y = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    rt.schritt(&block)
                })) {
                    Ok(y) => y,
                    Err(p) => {
                        let why = panik_text(p.as_ref());
                        tracing::warn!("Voice NR: a GPU step failed: {why}");
                        return fehler(&g, format!("the GPU step failed: {}", kurz(&why)));
                    }
                };
                if tx.send((gen, y)).is_err() {
                    return;
                }
            }
        }
    }
}

/// Fetches [`model_url`] into `pfad` through a `.part` file, checking size and
/// SHA-256 before it is put in place.
///
/// In ranged pieces of [`DOWNLOAD_PIECE`], each with its own deadline: ureq
/// has no idle timeout, so one request for the whole 233 MB could only be
/// given a deadline long enough for the slowest link, and a stalled one would
/// hang until then. A `.part` left by an earlier try is carried on from.
fn herunterladen(pfad: &Path, g: &Geteilt) -> Result<(), String> {
    if let Some(d) = pfad.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let teil = pfad.with_extension("part");
    let mut datei = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&teil)
        .map_err(|e| e.to_string())?;
    let mut n = datei.metadata().map_err(|e| e.to_string())?.len();
    if n > MODEL_BYTES {
        datei.set_len(0).map_err(|e| e.to_string())?;
        n = 0;
    }
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(DOWNLOAD_CONNECT_TIMEOUT))
        .timeout_recv_response(Some(DOWNLOAD_CONNECT_TIMEOUT))
        .timeout_per_call(Some(DOWNLOAD_PIECE_TIMEOUT))
        .build()
        .into();
    let url = model_url();
    let mut puffer = vec![0u8; 1 << 16];
    while n < MODEL_BYTES {
        let bis = (n + DOWNLOAD_PIECE).min(MODEL_BYTES) - 1;
        let mut versuch = 0;
        loop {
            versuch += 1;
            match stueck_holen(&agent, &url, n, bis, &mut datei, &mut puffer, g) {
                Ok(k) => {
                    n += k;
                    break;
                }
                Err(e) if versuch >= DOWNLOAD_TRIES => {
                    return Err(format!("{e} (at {} of {} MB)", n >> 20, MODEL_BYTES >> 20));
                }
                Err(_) => {
                    // What did arrive of this piece is on disk; go on after it.
                    datei.flush().map_err(|e| e.to_string())?;
                    n = datei.metadata().map_err(|e| e.to_string())?.len();
                    // All of it did, despite the error: on to the next piece.
                    // Asking again from `n` would be the range `n-bis` with
                    // `n` past `bis`, which the CDN answers with a 400 (#1009).
                    if n > bis {
                        break;
                    }
                }
            }
        }
    }
    datei.flush().map_err(|e| e.to_string())?;
    drop(datei);
    let hex = sha256_hex(&teil)?;
    if n != MODEL_BYTES || hex != MODEL_SHA256 {
        let _ = std::fs::remove_file(&teil);
        return Err(format!("unexpected file ({n} bytes, sha256 {hex})"));
    }
    std::fs::rename(&teil, pfad).map_err(|e| e.to_string())
}

/// One ranged request, bytes `von..=bis`, appended to `datei`; returns how
/// many arrived.
fn stueck_holen(
    agent: &ureq::Agent,
    url: &str,
    von: u64,
    bis: u64,
    datei: &mut std::fs::File,
    puffer: &mut [u8],
    g: &Geteilt,
) -> Result<u64, String> {
    let mut antwort = agent
        .get(url)
        .header("Range", format!("bytes={von}-{bis}"))
        .call()
        .map_err(|e| e.to_string())?;
    // A server that ignores the range sends the whole file from the start,
    // which cannot be appended to what is already there.
    if antwort.status() != 206 {
        return Err(format!("the server answered a ranged request with {}", antwort.status()));
    }
    let laenge = bis - von + 1;
    let mut lesen = antwort.body_mut().with_config().limit(laenge).reader();
    let mut k: u64 = 0;
    // Stop at the piece's length rather than reading on to the end of the
    // body: ureq's limit reader answers that last read with "body exceeds
    // limit" once exactly `laenge` bytes have come, not with end-of-file.
    while k < laenge {
        let m = match lesen.read(puffer) {
            Ok(0) => break,
            Ok(m) => m,
            Err(e) => {
                // Keep what came: the caller carries on after it.
                let _ = datei.flush();
                return Err(e.to_string());
            }
        };
        datei.write_all(&puffer[..m]).map_err(|e| e.to_string())?;
        k += m as u64;
        g.promille.store(((von + k) * 1000 / MODEL_BYTES).min(1000) as u32, Ordering::Relaxed);
    }
    if k != laenge {
        return Err(format!("a piece came short ({k} of {laenge} bytes)"));
    }
    Ok(k)
}

/// The SHA-256 of a file, as lowercase hex.
fn sha256_hex(pfad: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let mut datei = std::fs::File::open(pfad).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut puffer = vec![0u8; 1 << 20];
    loop {
        let k = datei.read(&mut puffer).map_err(|e| e.to_string())?;
        if k == 0 {
            break;
        }
        hash.update(&puffer[..k]);
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A GPU that never keeps up: once the warm-up steps are past, one window
    /// of late steps stops the filter, and it says why.
    #[test]
    fn a_caught_panic_keeps_its_text() {
        let p =
            std::panic::catch_unwind(|| panic!("buffer of {} bytes\n  refused", 7)).unwrap_err();
        assert_eq!(panik_text(p.as_ref()), "buffer of 7 bytes refused");
        let p = std::panic::catch_unwind(|| panic!("plain")).unwrap_err();
        assert_eq!(panik_text(p.as_ref()), "plain");
        assert_eq!(kurz("short"), "short");
        assert_eq!(kurz(&"ä".repeat(400)).chars().count(), 161);
    }

    #[test]
    fn a_gpu_slower_than_realtime_is_given_up_on() {
        let (mut s, _auftraege, _ergebnisse) = Strom::ohne_arbeiter();
        setze(&s.geteilt, S_BEREIT);
        let mut block = vec![0.0f32; STUECK];
        // Up to the end of the warm-up, plus most of a window: still running.
        let schritte = |n: u32| (n as usize * STUECK + LATENCY) / STUECK;
        for _ in 0..schritte(GPU_CHECK_SKIP + GPU_CHECK_WINDOW - 2) {
            s.process(&mut block);
        }
        assert_eq!(s.zustand(), Zustand::Bereit);
        for _ in 0..4 {
            s.process(&mut block);
        }
        match s.zustand() {
            Zustand::Fehler(e) => assert!(e.contains("too slow"), "{e}"),
            z => panic!("still {z:?}"),
        }
    }

    /// A GPU that answers every step in time is left alone.
    #[test]
    fn a_gpu_that_keeps_up_is_left_running() {
        let (mut s, auftraege, ergebnisse) = Strom::ohne_arbeiter();
        setze(&s.geteilt, S_BEREIT);
        let mut block = vec![0.0f32; STUECK];
        for _ in 0..(GPU_CHECK_SKIP + 3 * GPU_CHECK_WINDOW) {
            s.process(&mut block);
            // The worker's part: every step back at once.
            while let Ok(Auftrag::Schritt(gen, x)) = auftraege.try_recv() {
                ergebnisse.send((gen, x)).unwrap();
            }
        }
        assert_eq!(s.zustand(), Zustand::Bereit);
    }
}
