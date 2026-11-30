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
}

impl Strom {
    /// Starts the worker, which fetches the model into `dir` if it is not
    /// there, loads it and warms the GPU up. Returns at once.
    pub fn new(dir: PathBuf) -> Self {
        let geteilt = Arc::new(Geteilt {
            status: AtomicU8::new(S_LADEN),
            promille: AtomicU32::new(0),
            fehler: Mutex::new(String::new()),
            unterlaeufe: AtomicU64::new(0),
        });
        let (tx, auftrag_rx) = channel::<Auftrag>();
        let (ergebnis_tx, rx) = channel::<(u64, Vec<f32>)>();
        let g = Arc::clone(&geteilt);
        let _ = std::thread::Builder::new()
            .name("voili".into())
            .spawn(move || arbeiter(dir, g, auftrag_rx, ergebnis_tx));
        Strom {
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
        }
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
        let _ = self.tx.send(Auftrag::Neu);
        self.sammel.clear();
        self.trocken.clear();
        self.nass.clear();
        self.n_ein = 0;
        self.nass_ab = 0;
        self.basis = 0;
        self.sendet = false;
        self.geteilt.unterlaeufe.store(0, Ordering::Relaxed);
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
            if self.sendet {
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
                if self.sendet && p >= self.basis && self.nass_ab == p && !self.nass.is_empty() {
                    let nass = self.nass.pop_front().unwrap_or(0.0);
                    self.nass_ab += 1;
                    (1.0 - self.original) * nass + self.original * trocken
                } else {
                    if self.sendet && p >= self.basis && self.nass_ab <= p {
                        // The model owed this sample and has not delivered it.
                        if (p - self.basis).is_multiple_of(STUECK as u64) {
                            self.geteilt.unterlaeufe.fetch_add(1, Ordering::Relaxed);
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
            if let Err(e) = herunterladen(&pfad, &g) {
                let _ = std::fs::remove_file(pfad.with_extension("part"));
                fehler(&g, format!("model download failed: {e}"));
                return;
            }
        }
    }
    setze(&g, S_LADEN);
    let geladen = std::panic::catch_unwind(|| {
        let roh = crate::Roh::lade_hf(&pfad.to_string_lossy())?;
        let dev = crate::geraet();
        let mut rt = Echtzeit::aus_roh(roh, &dev, 2, None);
        rt.setze_khz(BAND_KHZ);
        rt.aufwaermen();
        rt.zuruecksetzen();
        Ok::<_, String>(rt)
    });
    let mut rt = match geladen {
        Ok(Ok(rt)) => rt,
        Ok(Err(e)) => return fehler(&g, e),
        Err(_) => return fehler(&g, "no GPU this model can run on".into()),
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
                if gen_jetzt.is_some_and(|g| g != gen) {
                    rt.zuruecksetzen();
                }
                gen_jetzt = Some(gen);
                let y = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    rt.schritt(&block)
                })) {
                    Ok(y) => y,
                    Err(_) => return fehler(&g, "the GPU step failed".into()),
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
fn herunterladen(pfad: &Path, g: &Geteilt) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    if let Some(d) = pfad.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    let teil = pfad.with_extension("part");
    let mut antwort = ureq::get(&model_url()).call().map_err(|e| e.to_string())?;
    let mut lesen = antwort.body_mut().with_config().limit(MODEL_BYTES + 1).reader();
    let mut datei = std::fs::File::create(&teil).map_err(|e| e.to_string())?;
    let mut hash = Sha256::new();
    let mut puffer = vec![0u8; 1 << 20];
    let mut n: u64 = 0;
    loop {
        let k = lesen.read(&mut puffer).map_err(|e| e.to_string())?;
        if k == 0 {
            break;
        }
        hash.update(&puffer[..k]);
        datei.write_all(&puffer[..k]).map_err(|e| e.to_string())?;
        n += k as u64;
        g.promille.store((n * 1000 / MODEL_BYTES).min(1000) as u32, Ordering::Relaxed);
    }
    datei.flush().map_err(|e| e.to_string())?;
    drop(datei);
    let hex: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if n != MODEL_BYTES || hex != MODEL_SHA256 {
        let _ = std::fs::remove_file(&teil);
        return Err(format!("unexpected file ({n} bytes, sha256 {hex})"));
    }
    std::fs::rename(&teil, pfad).map_err(|e| e.to_string())
}
