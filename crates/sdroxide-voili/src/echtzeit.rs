// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Hans-Dieter Zucht. Redistributions must keep this notice and the NOTICE file (author and sources).
// Re-implements the streaming inference of Inworld Voice Isolator v1 (Apache-2.0, Inworld AI) in Rust; weights are Inworld's.
//! Echtzeitmodell („Schnell“, V21): Inworlds kausales Netz `voice-isolator-v1-realtime` als Strom mit Zustand,
//! 100 ms Ton hinein, die fertigen Samples heraus.
//!
//! Ends:   HDZ 2026-11-24: „die ohne Verzögerung sollten wir nicht ignorieren“, „2 mit einbauen“ (V21), dann „jetzt
//!         dann los das realtime modell auch noch bauen“. Für schwache Macs ist das kausale Modell der effiziente Weg zu
//!         wenig Verzögerung: es rechnet jeden Rahmen einmal (Offline-Fenster: 1,75 s Eingang je 1 s Ausgabe).
//! Ways:   Eins zu eins nach `inworld/voice_isolation/streaming.py` (`Stream` ohne Fenster, „plain stream“):
//!         - Analyse je Rahmen f: Fenster der Samples [480 f − 1024, 480 f + 1024), Nullen vor Beginn, Hann · rFFT.
//!           Ein Rahmen wird gerechnet, sobald sein Fenster voll ist; bis zu 10 Rahmen zusammen (block_frames 10).
//!         - Netz über die neuen Rahmen mit Zustand je Block: Attention längs Zeit mit KV-Speicher (Schlüssel rotiert
//!           an ihrem Platz, RoPE-Position = Platzindex, Verdichtung bei voller Kapazität wie `_compact`), Attention
//!           über Bänder ohne Zustand; Mamba längs Zeit kausal mit Faltungsrest (3 Rahmen) und Rekursionszustand h,
//!           Mamba über Bänder zweiseitig ohne Zustand.
//!         - Ausgabe von Rahmen t = Decoder-Ausgang von Rahmen t + Vorschau (2) auf das Spektrum von t (read-ahead),
//!           Korrektur → irFFT · Hann → Überlappungsaddition; Samples gehen hinaus, sobald kein künftiger Rahmen sie
//!           mehr berührt: Ausgang = Eingang + OLA / Σ Fenster².
//!         Aufteilung CPU ↔ GPU nach festen Kosten je Schritt (Daidalos 24.11.: „feste Kosten je Aufruf sind hier der
//!         Engpass“): STFT, LayerNorm der Encoder, Korrektur und OLA auf der CPU (10 Rahmen sind dort Mikrosekunden),
//!         Encoder und Decoder-Köpfe gebündelt als je eine Batch-Matrixmultiplikation über alle Bänder (wie Inworlds
//!         `_PackedBands`), statt 46 + 46 Einzeloperationen wie im Offline-Netz.
//! Means:  Burn 0.22 (Device::metal), Scan als CubeCL-Kernel mit Anfangs-/Endzustand (`scan_kernel_zustand`),
//!         Gewichte `echtzeit.safetensors` (tools/echtzeit_gold.py), realfft.
//! Ensures: Gleichheit zu PyTorch je Schritt und über eine ganze Datei (`voili-burn echtzeit`); Zustände abfragbar
//!         (`kv`, `mamba`) für den Goldtest. Der KV-Speicher ist begrenzt: höchstens `cache` (1200 = Attention-Fenster
//!         des Checkpoints) vergangene Rahmen sind sichtbar, Kapazität cache + max(cache/2, 10) = 1800 Plätze.
//! Expects: Blöcke beliebiger Länge; Voili rechnet 4800 Samples (100 ms) je Aufruf: erster Aufruf 8 Rahmen und 1856
//!         Samples hinaus, danach je 10 Rahmen und 4800 Samples. Verzögerung im Strom 2944 Samples (nominal
//!         `latenz()` = n_fft + 480 · Vorschau = 3008, „to within one hop of frame rounding“).
//! Fails:  Speicher: KV-Puffer fest [Bänder, 8, 1800, 64] f32 je Attention-Block, K und V, 4 Blöcke ≈ 1,36 GB auf der
//!         GPU. Why fest: wechselnde Formen kosten CubeCL-Autotune und Fusion-Neuplanung im laufenden Ton.
//!         Abweichung von Voili Server: dort rechnet Inworlds Vorgabe mit Fenstern 600/200 (zwei Spuren); hier ohne
//!         Fenster, so wie das Modell trainiert ist (Attention-Fenster 1200) und wie V21 notiert.
//! Tags:   voice-isolator, burn, echtzeit, streaming, v21

use crate::scan_kernel::scan_kernel_zustand;
use crate::{
    exclusive, heads_zurueck, teile_qkv, BandBlock, BiMamba, Lin, Ln, Mamba, Roh, ZeitBlock,
};
use burn::prelude::*;
use burn::tensor::activation::{gelu, silu, softmax, softplus};
use burn::tensor::module::conv1d;
use burn::tensor::ops::ConvOptions;
use burn::tensor::TensorData;
use realfft::num_complex::Complex;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::collections::VecDeque;
use std::sync::Arc;

/// Fenstergröße der STFT in Samples.
pub const N_FFT: usize = 2048;
/// Vorschub der STFT in Samples (10 ms bei 48 kHz).
pub const HOP: usize = 480;
/// Halbe Fenstergröße: Mitte des Analysefensters von Rahmen f liegt bei Sample 480 f.
const HALB: usize = N_FFT / 2;
/// Bins des einseitigen Spektrums.
const BINS: usize = N_FFT / 2 + 1;
/// Höchstens so viele Rahmen rechnet ein Netzdurchlauf (block_frames 10 wie voili_server).
pub const BLOCK_RAHMEN: usize = 10;
/// Ein Voili-Schritt: 100 ms Ton.
pub const STUECK: usize = BLOCK_RAHMEN * HOP;
/// Obergrenze der Restkorrektur relativ zum Betrag des Bins (config.correction_bound).
const GRENZE: f32 = 0.5;
/// eps der LayerNorm (torch-Vorgabe).
const EPS: f64 = 1e-5;

/// Kausales Mamba längs der Zeit (model.BidirectionalMamba mit causal = True): nur vorwärts, Projektion W → W.
struct ZeitMamba {
    /// Die Mamba-Schicht (forward_blocks).
    vor: Mamba,
    /// output_proj [W → W].
    out: Lin,
    /// LayerNorm danach.
    norm: Ln,
}

/// Einer der sieben Blöcke des Echtzeitnetzes.
enum EBlock {
    /// Attention längs Zeit (mit KV-Speicher) und über Bänder.
    Attention(ZeitBlock, BandBlock),
    /// Mamba längs Zeit (kausal, mit Zustand) und über Bänder (zweiseitig).
    Mamba(ZeitMamba, BiMamba),
}

/// Zustand eines Blocks zwischen zwei Schritten.
enum Zust {
    /// KV-Speicher: Schlüssel rotiert an ihrem Platz, Werte; [Bänder, H, Kapazität, hd]; `end` = belegte Plätze.
    Kv { k: Option<Tensor<4>>, v: Option<Tensor<4>>, end: usize },
    /// Mamba: Faltungsrest [Bänder, inner, Kern − 1] und Rekursion h [Bänder, N, inner].
    Mamba { tail: Option<Tensor<3>>, h: Option<Tensor<3>> },
}

/// Das Echtzeitmodell als Strom: Gewichte, Zustand auf der GPU, Puffer auf der CPU.
pub struct Echtzeit {
    /// Bandkanten [start, end) in Bins, 46 Bänder.
    edges: Vec<(usize, usize)>,
    /// LayerNorm der Encoder je Band (Gewicht, Bias, je 2·Breite), auf der CPU.
    enc_ln: Vec<(Vec<f32>, Vec<f32>)>,
    /// Encoder-Gewichte gestapelt und mit Nullen auf die breiteste Bandeingabe aufgefüllt: [Bänder, max_ein, W].
    enc_w: Tensor<3>,
    /// Encoder-Bias [Bänder, 1, W].
    enc_b: Tensor<3>,
    /// Band-Einbettung [Bänder, 1, W].
    band_emb: Tensor<3>,
    /// Einbettung der gewählten Vorschau [1, 1, W] (lookahead_embedding[Index]).
    vor_emb: Tensor<3>,
    /// Breiteste Bandeingabe (2 · Bins) = Spalten von enc_w.
    max_ein: usize,
    /// Breiteste Kopfausgabe (4 · Bins) = Spalten von kopf_w2.
    max_aus: usize,
    /// Die sieben Blöcke.
    blocks: Vec<EBlock>,
    /// Decoder: 1 + scale [1, 1, W].
    dec_scale: Tensor<3>,
    /// Decoder: shift [1, 1, W].
    dec_shift: Tensor<3>,
    /// Kopf-LayerNorm gestapelt: Gewicht und Bias [Bänder, 1, W].
    kopf_ln: (Tensor<3>, Tensor<3>),
    /// Kopf-Schicht 1 [Bänder, W, W] und Bias [Bänder, 1, W].
    kopf_1: (Tensor<3>, Tensor<3>),
    /// Kopf-Schicht 2 [Bänder, W, max_aus] (aufgefüllt) und Bias [Bänder, 1, max_aus].
    kopf_2: (Tensor<3>, Tensor<3>),
    /// Rotationstabellen cos, sin [1, 1, Kapazität, hd/2] (Platzindex = RoPE-Position).
    rope: (Tensor<4>, Tensor<4>),
    /// Köpfe der Attention (8).
    h: usize,
    /// Breite der Token (512).
    w: usize,
    /// Vorschau in Rahmen (0, 2 oder 4; Voili: 2).
    vorschau: usize,
    /// Attention-Fenster des Checkpoints (1200): ein Rahmen sieht sich und 1199 davor.
    fenster: usize,
    /// Sichtbare Vergangenheit im KV-Speicher (cache_frames, Vorgabe = fenster).
    cache: usize,
    /// Plätze im KV-Speicher: cache + max(cache/2, BLOCK_RAHMEN) (wie Stream.__init__).
    kap: usize,
    /// Bandgrenze: gerechnete Bänder (alle = voll).
    k: usize,
    /// Zustand je Block.
    zust: Vec<Zust>,
    /// Eingang ab `audio_basis` (absoluter Index).
    audio: Vec<f32>,
    /// Absoluter Index von audio[0].
    audio_basis: usize,
    /// Rahmen gerechnet.
    rahmen: usize,
    /// Rahmen synthetisiert (überlappend addiert).
    ausgegeben: usize,
    /// Samples hinausgegeben.
    freigegeben: usize,
    /// Decoder-Ausgaben ab Rahmen `ausgegeben`: je Rahmen [Bins unter der Grenze][4].
    roh: VecDeque<Vec<[f32; 4]>>,
    /// Spektren (re, im, je BINS) ab Rahmen `ausgegeben`.
    spek: VecDeque<(Vec<f32>, Vec<f32>)>,
    /// Überlappungsaddition; Index i ↔ Lage p = ola_basis + i, Rahmen t schreibt p ∈ [480 t, 480 t + 2048),
    /// Sample s liest p = s + 1024.
    ola: Vec<f32>,
    /// Σ Fenster² in derselben Lage.
    env: Vec<f32>,
    /// Lage von ola[0].
    ola_basis: usize,
    /// Periodisches Hann-Fenster (wie torch.hann_window).
    fen: Vec<f32>,
    /// rFFT 2048.
    fwd: Arc<dyn RealToComplex<f32>>,
    /// irFFT 2048.
    inv: Arc<dyn ComplexToReal<f32>>,
    /// Gerät (Metal).
    dev: Device,
}

/// RoPE wie model.apply_rope (halbe Teilung): x [.., F, hd], cos/sin [1, 1, F, hd/2].
fn rotiere(t: Tensor<4>, cos: &Tensor<4>, sin: &Tensor<4>) -> Tensor<4> {
    let half = t.dims()[3] / 2;
    let x1 = t.clone().narrow(3, 0, half);
    let x2 = t.narrow(3, half, half);
    Tensor::cat(
        vec![
            x1.clone() * cos.clone() - x2.clone() * sin.clone(),
            x1 * sin.clone() + x2 * cos.clone(),
        ],
        3,
    )
}

/// LayerNorm über die letzte Achse mit je Band eigenem Gewicht/Bias [Bänder, 1, W] (gebündelte Decoder-Köpfe).
fn ln_gestapelt(x: Tensor<3>, w: &Tensor<3>, b: &Tensor<3>) -> Tensor<3> {
    let m = x.clone().mean_dim(2);
    let d = x - m;
    let v = (d.clone() * d.clone()).mean_dim(2);
    d / v.add_scalar(EPS).sqrt() * w.clone() + b.clone()
}

/// Laden, Bandgrenze, Zustand, Schritt.
impl Echtzeit {
    /// Lädt `echtzeit.safetensors` mit Vorschau 2 und Cache = Attention-Fenster (wie Voili Server).
    pub fn lade(pfad: &str, dev: &Device) -> Self {
        Self::lade_mit(pfad, dev, 2, None)
    }

    /// Lädt mit gewählter Vorschau (0, 2, 4) und Cache in Rahmen (None = Attention-Fenster des Checkpoints).
    pub fn lade_mit(pfad: &str, dev: &Device, vorschau: usize, cache: Option<usize>) -> Self {
        Self::aus_roh(Roh::lade(pfad), dev, vorschau, cache)
    }

    /// Builds the stream from weights already read — from the export or from
    /// Inworld's checkpoint through [`Roh::lade_hf`].
    pub fn aus_roh(r: Roh, dev: &Device, vorschau: usize, cache: Option<usize>) -> Self {
        let edges: Vec<(usize, usize)> =
            r.werte("edges").1.chunks_exact(2).map(|p| (p[0] as usize, p[1] as usize)).collect();
        let h = r.werte("cfg.koepfe").1[0] as usize;
        let fenster = r.werte("cfg.attention_fenster").1[0] as usize;
        let wahl: Vec<usize> = r.werte("cfg.vorschau_wahl").1.iter().map(|&v| v as usize).collect();
        let idx = wahl
            .iter()
            .position(|&v| v == vorschau)
            .unwrap_or_else(|| panic!("Vorschau {vorschau} nicht in {wahl:?}"));
        let (be_s, be) = r.werte("band_embedding");
        let (nb, w) = (be_s[0], be_s[1]);
        let max_ein = edges.iter().map(|(a, e)| 2 * (e - a)).max().unwrap();
        let max_aus = 2 * max_ein;
        let t3 = |v: Vec<f32>, s: [usize; 3]| Tensor::<3>::from_data(TensorData::new(v, s), dev);
        // Encoder: LayerNorm auf der CPU, Linear [W, 2b] transponiert und aufgefüllt
        let mut enc_ln = Vec::new();
        let (mut ew, mut eb) = (vec![0f32; nb * max_ein * w], vec![0f32; nb * w]);
        for (i, &(a, e)) in edges.iter().enumerate() {
            let n = 2 * (e - a);
            enc_ln.push((
                r.werte(&format!("encoders.{i}.0.weight")).1.to_vec(),
                r.werte(&format!("encoders.{i}.0.bias")).1.to_vec(),
            ));
            let lw = r.werte(&format!("encoders.{i}.1.weight")).1; // [W, n]
            for o in 0..w {
                for j in 0..n {
                    ew[(i * max_ein + j) * w + o] = lw[o * n + j];
                }
            }
            eb[i * w..(i + 1) * w].copy_from_slice(r.werte(&format!("encoders.{i}.1.bias")).1);
        }
        let le = r.werte("lookahead_embedding.weight").1;
        // Köpfe: LayerNorm, Linear W→W, GELU, Linear W→4b (aufgefüllt)
        let (mut lw, mut lb, mut w1, mut b1) =
            (vec![0f32; nb * w], vec![0f32; nb * w], vec![0f32; nb * w * w], vec![0f32; nb * w]);
        let (mut w2, mut b2) = (vec![0f32; nb * w * max_aus], vec![0f32; nb * max_aus]);
        for (i, &(a, e)) in edges.iter().enumerate() {
            let p = format!("denoise_decoder.heads.{i}");
            lw[i * w..(i + 1) * w].copy_from_slice(r.werte(&format!("{p}.0.weight")).1);
            lb[i * w..(i + 1) * w].copy_from_slice(r.werte(&format!("{p}.0.bias")).1);
            let m1 = r.werte(&format!("{p}.1.weight")).1; // [W, W] (out, in)
            for o in 0..w {
                for j in 0..w {
                    w1[(i * w + j) * w + o] = m1[o * w + j];
                }
            }
            b1[i * w..(i + 1) * w].copy_from_slice(r.werte(&format!("{p}.1.bias")).1);
            let n = 4 * (e - a);
            let m2 = r.werte(&format!("{p}.3.weight")).1; // [n, W]
            for o in 0..n {
                for j in 0..w {
                    w2[(i * w + j) * max_aus + o] = m2[o * w + j];
                }
            }
            b2[i * max_aus..i * max_aus + n].copy_from_slice(r.werte(&format!("{p}.3.bias")).1);
        }
        let mut blocks = Vec::new();
        let mut i = 0;
        while r.hat(&format!("blocks.{i}.time_transformer.norm1.weight"))
            || r.hat(&format!("blocks.{i}.time_mamba.norm.weight"))
        {
            let p = format!("blocks.{i}");
            if r.hat(&format!("{p}.time_transformer.norm1.weight")) {
                let t = format!("{p}.time_transformer");
                let b = format!("{p}.band_transformer");
                blocks.push(EBlock::Attention(
                    ZeitBlock {
                        norm1: Ln::neu(&r, &format!("{t}.norm1"), dev),
                        qkv: Lin::neu(
                            &r,
                            &format!("{t}.attn.qkv.weight"),
                            Some(&format!("{t}.attn.qkv.bias")),
                            dev,
                        ),
                        proj: Lin::neu(
                            &r,
                            &format!("{t}.attn.proj.weight"),
                            Some(&format!("{t}.attn.proj.bias")),
                            dev,
                        ),
                        norm2: Ln::neu(&r, &format!("{t}.norm2"), dev),
                        ffn1: Lin::neu(
                            &r,
                            &format!("{t}.ffn.0.weight"),
                            Some(&format!("{t}.ffn.0.bias")),
                            dev,
                        ),
                        ffn2: Lin::neu(
                            &r,
                            &format!("{t}.ffn.3.weight"),
                            Some(&format!("{t}.ffn.3.bias")),
                            dev,
                        ),
                        h,
                    },
                    BandBlock {
                        norm1: Ln::neu(&r, &format!("{b}.norm1"), dev),
                        in_proj: Lin::neu(
                            &r,
                            &format!("{b}.self_attn.in_proj_weight"),
                            Some(&format!("{b}.self_attn.in_proj_bias")),
                            dev,
                        ),
                        out_proj: Lin::neu(
                            &r,
                            &format!("{b}.self_attn.out_proj.weight"),
                            Some(&format!("{b}.self_attn.out_proj.bias")),
                            dev,
                        ),
                        norm2: Ln::neu(&r, &format!("{b}.norm2"), dev),
                        lin1: Lin::neu(
                            &r,
                            &format!("{b}.linear1.weight"),
                            Some(&format!("{b}.linear1.bias")),
                            dev,
                        ),
                        lin2: Lin::neu(
                            &r,
                            &format!("{b}.linear2.weight"),
                            Some(&format!("{b}.linear2.bias")),
                            dev,
                        ),
                        h,
                    },
                ));
            } else {
                let t = format!("{p}.time_mamba");
                blocks.push(EBlock::Mamba(
                    ZeitMamba {
                        vor: Mamba::neu(&r, &format!("{t}.forward_blocks"), dev),
                        out: Lin::neu(
                            &r,
                            &format!("{t}.output_proj.weight"),
                            Some(&format!("{t}.output_proj.bias")),
                            dev,
                        ),
                        norm: Ln::neu(&r, &format!("{t}.norm"), dev),
                    },
                    BiMamba::neu(&r, &format!("{p}.freq_mamba"), dev),
                ));
            }
            i += 1;
        }
        let cache = cache.unwrap_or(fenster).max(1);
        let kap = cache + (cache / 2).max(BLOCK_RAHMEN);
        let hd = w / h;
        let half = hd / 2;
        let (mut c, mut s) = (Vec::with_capacity(kap * half), Vec::with_capacity(kap * half));
        for p in 0..kap {
            for i in 0..half {
                // Pitfall: wie torch in f32 (Position als f32 mal inverse Frequenz), nicht in f64 — sonst weichen
                // die Rotationen hinten im Speicher um einige ulp ab.
                let inv = 10000f32.powf(-(i as f32) / half as f32);
                let ang = p as f32 * inv;
                c.push(ang.cos());
                s.push(ang.sin());
            }
        }
        let t4 = |v: Vec<f32>| Tensor::<4>::from_data(TensorData::new(v, [1, 1, kap, half]), dev);
        let mut p = RealFftPlanner::<f32>::new();
        let fen = (0..N_FFT)
            .map(|i| {
                (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / N_FFT as f64).cos()) as f32
            })
            .collect();
        let mut e = Echtzeit {
            enc_ln,
            enc_w: t3(ew, [nb, max_ein, w]),
            enc_b: t3(eb, [nb, 1, w]),
            band_emb: t3(be.to_vec(), [nb, 1, w]),
            vor_emb: t3(le[idx * w..(idx + 1) * w].to_vec(), [1, 1, w]),
            max_ein,
            max_aus,
            blocks,
            dec_scale: t3(r.werte("decoder.scale").1.to_vec(), [1, 1, w]).add_scalar(1.0),
            dec_shift: t3(r.werte("decoder.shift").1.to_vec(), [1, 1, w]),
            kopf_ln: (t3(lw, [nb, 1, w]), t3(lb, [nb, 1, w])),
            kopf_1: (t3(w1, [nb, w, w]), t3(b1, [nb, 1, w])),
            kopf_2: (t3(w2, [nb, w, max_aus]), t3(b2, [nb, 1, max_aus])),
            rope: (t4(c), t4(s)),
            h,
            w,
            vorschau,
            fenster,
            cache,
            kap,
            k: nb,
            zust: Vec::new(),
            audio: Vec::new(),
            audio_basis: 0,
            rahmen: 0,
            ausgegeben: 0,
            freigegeben: 0,
            roh: VecDeque::new(),
            spek: VecDeque::new(),
            ola: Vec::new(),
            env: Vec::new(),
            ola_basis: 0,
            fen,
            fwd: p.plan_fft_forward(N_FFT),
            inv: p.plan_fft_inverse(N_FFT),
            dev: dev.clone(),
            edges,
        };
        e.zuruecksetzen();
        e
    }

    /// Nominale Verzögerung des Stroms in Samples: n_fft + 480 · Vorschau (3008 bei Vorschau 2). Bei Schritten von
    /// 4800 Samples sind es tatsächlich 2944 (Rahmen-Rundung, siehe Modulkopf).
    pub fn latenz(&self) -> usize {
        N_FFT + HOP * self.vorschau
    }

    /// Tatsächliche Verzögerung im Strom in Samples, wenn jeder Aufruf ein Vielfaches von 480 Samples bringt:
    /// T − Freigabe = 1024 + 480 · (⌈1024/480⌉ − 1 + Vorschau) = 2944 bei Vorschau 2. Herleitung: nach T Samples
    /// sind ⌊(T − 1024)/480⌋ + 1 Rahmen gerechnet, davon Vorschau weniger synthetisiert, frei bis 480 · das − 1024.
    pub fn latenz_strom(&self) -> usize {
        HALB + HOP * (HALB.div_ceil(HOP) - 1 + self.vorschau)
    }

    /// Bandgrenze setzen (0 = voll), wie Netz::setze_khz; ändert sich die Bandzahl, beginnt der Strom neu.
    /// Gibt die Zahl der gerechneten Bänder zurück.
    pub fn setze_khz(&mut self, khz: u32) -> usize {
        let hz_bin = 48_000.0 / N_FFT as f64;
        let k = if khz == 0 {
            self.edges.len()
        } else {
            self.edges
                .iter()
                .filter(|&&(a, _)| (a as f64) * hz_bin < khz as f64 * 1000.0)
                .count()
                .max(1)
        };
        if k != self.k {
            self.k = k;
            self.zuruecksetzen();
        }
        k
    }

    /// (gerechnete Bänder, alle Bänder), für die Anzeige.
    pub fn baender(&self) -> (usize, usize) {
        (self.k, self.edges.len())
    }

    /// Strom neu beginnen: KV-Speicher und Mamba-Zustände auf null, Puffer leer (wie ein neuer Inworld-Stream).
    pub fn zuruecksetzen(&mut self) {
        let (k, hd) = (self.k, self.w / self.h);
        let dev = self.dev.clone();
        let alt = std::mem::take(&mut self.zust);
        // Why: die KV-Puffer (≈ 1,36 GB) nicht bei jedem Neubeginn neu anlegen (Mac Voili beginnt nach jeder Stille
        // neu). Alte Plätze bleiben stehen, die Maske blendet alles vor `end` = 0 aus; ihre Werte sind endlich,
        // weil sie gerechnet wurden. Neu angelegt wird nur bei anderer Bandzahl oder beim ersten Mal.
        let mut wieder: Vec<Option<(Tensor<4>, Tensor<4>)>> = alt
            .into_iter()
            .map(|z| match z {
                Zust::Kv { k: Some(kk), v: Some(vv), .. } if kk.dims()[0] == k => Some((kk, vv)),
                _ => None,
            })
            .collect();
        wieder.resize_with(self.blocks.len(), || None);
        self.zust = self
            .blocks
            .iter()
            .zip(wieder)
            .map(|(b, w)| match b {
                EBlock::Attention(..) if w.is_some() => {
                    let (kk, vv) = w.unwrap();
                    Zust::Kv { k: Some(kk), v: Some(vv), end: 0 }
                }
                // Pitfall: mit Nullen, nicht leer anlegen — die Maske setzt unbelegte Plätze auf −∞, aber
                // 0 · NaN aus uninitialisiertem Speicher wäre NaN.
                EBlock::Attention(..) => Zust::Kv {
                    k: Some(Tensor::<4>::zeros([k, self.h, self.kap, hd], &dev)),
                    v: Some(Tensor::<4>::zeros([k, self.h, self.kap, hd], &dev)),
                    end: 0,
                },
                EBlock::Mamba(zm, _) => Zust::Mamba {
                    tail: Some(Tensor::<3>::zeros(
                        [k, zm.vor.inner, zm.vor.conv_w.dims()[2] - 1],
                        &dev,
                    )),
                    h: Some(Tensor::<3>::zeros([k, zm.vor.state, zm.vor.inner], &dev)),
                },
            })
            .collect();
        self.audio.clear();
        self.audio_basis = 0;
        self.rahmen = 0;
        self.ausgegeben = 0;
        self.freigegeben = 0;
        self.roh.clear();
        self.spek.clear();
        self.ola.clear();
        self.env.clear();
        self.ola_basis = 0;
    }

    /// Alle Formen einmal rechnen (CubeCL-Autotune je Form): erster Schritt (8 Rahmen), Folgeschritt (10), eine
    /// Verdichtung des KV-Speichers; danach Neubeginn. Why: sonst stockt der erste Lauf und nach 18 s die erste
    /// Verdichtung im hörbaren Ton.
    pub fn aufwaermen(&mut self) {
        let null = vec![0f32; STUECK];
        for _ in 0..3 {
            let _ = self.schritt(&null);
        }
        for z in &mut self.zust {
            if let Zust::Kv { end, .. } = z {
                *end = self.kap;
            }
        }
        let _ = self.schritt(&null);
        self.zuruecksetzen();
    }

    /// Ein Schritt: Samples hinein (beliebig viele, Voili: 4800), fertige Samples heraus (Voili: erst 1856, dann 4800).
    pub fn schritt(&mut self, block: &[f32]) -> Vec<f32> {
        self.schritt_mit(block, None)
    }

    /// Wie `schritt`; `melde` erhält Zwischenstände des (letzten) Netzdurchlaufs als flache CPU-Vektoren:
    /// spek_re/spek_im [F, bins], encoder und block{i} [Bänder, F, W], raw [bins, F, 4] (Goldtest).
    pub fn schritt_mit(
        &mut self,
        block: &[f32],
        melde: Option<&mut dyn FnMut(&str, Vec<f32>)>,
    ) -> Vec<f32> {
        let mut leer = |_: &str, _: Vec<f32>| {};
        let an = melde.is_some();
        let m: &mut dyn FnMut(&str, Vec<f32>) = match melde {
            Some(m) => m,
            None => &mut leer,
        };
        self.audio.extend_from_slice(block);
        let gesamt = self.audio_basis + self.audio.len();
        let rechenbar = if gesamt >= HALB { (gesamt - HALB) / HOP + 1 } else { 0 };
        while self.rahmen < rechenbar {
            let n = BLOCK_RAHMEN.min(rechenbar - self.rahmen);
            let spek = self.analyse(self.rahmen, n);
            if an {
                let mut re = Vec::with_capacity(n * BINS);
                let mut im = Vec::with_capacity(n * BINS);
                for (r, i) in &spek {
                    re.extend_from_slice(r);
                    im.extend_from_slice(i);
                }
                m("spek_re", re);
                m("spek_im", im);
            }
            let roh = self.netz(&spek, &mut *m, an);
            self.roh.extend(roh);
            self.spek.extend(spek);
            self.rahmen += n;
        }
        self.synthese();
        let bis = (self.ausgegeben * HOP).saturating_sub(HALB);
        let aus = self.freigabe(bis);
        self.kuerze_puffer();
        aus
    }

    /// Spektren der Rahmen [erster, erster + n): Fenster um 480 f, Nullen außerhalb des Gehörten (Stream._analyze).
    fn analyse(&self, erster: usize, n: usize) -> Vec<(Vec<f32>, Vec<f32>)> {
        let mut buf = self.fwd.make_input_vec();
        let mut spec = self.fwd.make_output_vec();
        let ende = self.audio_basis + self.audio.len();
        (erster..erster + n)
            .map(|f| {
                let start = (f * HOP) as i64 - HALB as i64;
                for i in 0..N_FFT {
                    let j = start + i as i64;
                    let x = if j >= self.audio_basis as i64 && (j as usize) < ende {
                        self.audio[j as usize - self.audio_basis]
                    } else {
                        0.0
                    };
                    buf[i] = x * self.fen[i];
                }
                self.fwd.process(&mut buf, &mut spec).expect("rfft");
                (spec.iter().map(|c| c.re).collect(), spec.iter().map(|c| c.im).collect())
            })
            .collect()
    }

    /// Netz über n neue Rahmen: Encoder (LayerNorm CPU, Matmul GPU) → 7 Blöcke mit Zustand → Köpfe → je Rahmen
    /// [Bins unter der Grenze][4] auf der CPU.
    fn netz(
        &mut self,
        spek: &[(Vec<f32>, Vec<f32>)],
        melde: &mut dyn FnMut(&str, Vec<f32>),
        an: bool,
    ) -> Vec<Vec<[f32; 4]>> {
        let (k, f) = (self.k, spek.len());
        // Encoder-Eingang: je Band re/im verschränkt (view_as_real), LayerNorm, auf max_ein aufgefüllt
        let mut ein = vec![0f32; k * f * self.max_ein];
        for (b, &(a, e)) in self.edges[..k].iter().enumerate() {
            let n = 2 * (e - a);
            let (lw, lb) = &self.enc_ln[b];
            for (t, (re, im)) in spek.iter().enumerate() {
                let v: Vec<f64> = (a..e).flat_map(|j| [re[j] as f64, im[j] as f64]).collect();
                let m = v.iter().sum::<f64>() / n as f64;
                let var = v.iter().map(|x| (x - m) * (x - m)).sum::<f64>() / n as f64;
                let s = 1.0 / (var + EPS).sqrt();
                let o = (b * f + t) * self.max_ein;
                for j in 0..n {
                    ein[o + j] = (((v[j] - m) * s) as f32) * lw[j] + lb[j];
                }
            }
        }
        let nb = self.edges.len();
        // Bandgrenze: nur die ersten k Bänder der gestapelten Gewichte (Sicht auf die vorderen Zeilen, zusammenhängend)
        let schnitt =
            move |t: &Tensor<3>| if k < nb { t.clone().narrow(0, 0, k) } else { t.clone() };
        let x = Tensor::<3>::from_data(TensorData::new(ein, [k, f, self.max_ein]), &self.dev);
        let mut x = x.matmul(schnitt(&self.enc_w))
            + schnitt(&self.enc_b)
            + schnitt(&self.band_emb)
            + self.vor_emb.clone();
        let lies = |t: &Tensor<3>| t.clone().into_data().try_into_vec::<f32>().expect("lesen");
        if an {
            melde("encoder", lies(&x));
        }
        for i in 0..self.blocks.len() {
            // Why: zuerst der Zeitteil (braucht &mut self für den Zustand), danach der Bänderteil ohne Zustand.
            x = if matches!(self.blocks[i], EBlock::Attention(..)) {
                let t = self.zeit_attention(i, x).swap_dims(0, 1); // [F, k, W]
                let EBlock::Attention(_, band) = &self.blocks[i] else { unreachable!() };
                band.f(t).swap_dims(0, 1)
            } else {
                let b = (x.clone() + self.zeit_mamba(i, x)).swap_dims(0, 1); // [F, k, W]
                let EBlock::Mamba(_, band) = &self.blocks[i] else { unreachable!() };
                (b.clone() + band.f(b)).swap_dims(0, 1)
            };
            if an {
                melde(&format!("block{i}"), lies(&x));
            }
        }
        // Decoder: FiLM-artige Bedingung (1 + scale, shift), dann je Band LayerNorm → Linear → GELU → Linear
        let x = x * self.dec_scale.clone() + self.dec_shift.clone();
        let x = ln_gestapelt(x, &schnitt(&self.kopf_ln.0), &schnitt(&self.kopf_ln.1));
        let x = gelu(x.matmul(schnitt(&self.kopf_1.0)) + schnitt(&self.kopf_1.1));
        let y = x.matmul(schnitt(&self.kopf_2.0)) + schnitt(&self.kopf_2.1); // [k, F, max_aus]
        let y = lies(&y);
        let cut = self.edges[k - 1].1;
        let mut roh = vec![vec![[0f32; 4]; cut]; f];
        for (b, &(a, e)) in self.edges[..k].iter().enumerate() {
            for (t, r) in roh.iter_mut().enumerate() {
                let o = (b * f + t) * self.max_aus;
                for j in 0..e - a {
                    let q = o + 4 * j;
                    r[a + j] = [y[q], y[q + 1], y[q + 2], y[q + 3]];
                }
            }
        }
        if an {
            let mut v = vec![0f32; cut * f * 4];
            for (t, r) in roh.iter().enumerate() {
                for (j, c) in r.iter().enumerate() {
                    v[(j * f + t) * 4..(j * f + t) * 4 + 4].copy_from_slice(c);
                }
            }
            melde("raw", v);
        }
        roh
    }

    /// Attention längs der Zeit mit KV-Speicher (streaming._attend_lane + _attend ohne Bänder-Teil): x [k, F, W].
    fn zeit_attention(&mut self, i: usize, x: Tensor<3>) -> Tensor<3> {
        let EBlock::Attention(zb, _) = &self.blocks[i] else { unreachable!() };
        let f = x.dims()[1];
        let k = self.k;
        let hd = self.w / self.h;
        let (q, kk, v) = teile_qkv(zb.qkv.f(zb.norm1.f(x.clone())), zb.h); // je [k, H, F, hd]
        let Zust::Kv { k: kc, v: vc, end } = &mut self.zust[i] else { unreachable!() };
        let (mut kc, mut vc) = (kc.take().unwrap(), vc.take().unwrap());
        if *end + f > self.kap {
            // Verdichten wie streaming._compact: die letzten `cache` Schlüssel/Werte nach vorn, Schlüssel um die
            // Verschiebung zurückgedreht (RoPE ist relativ: Abstände bleiben).
            let keep = (*end).min(self.cache);
            let shift = *end - keep;
            if shift > 0 {
                let cos = self.rope.0.clone().narrow(2, shift, 1);
                let sin = self.rope.1.clone().narrow(2, shift, 1).neg();
                let kept = rotiere(kc.clone().narrow(2, shift, keep), &cos, &sin);
                let vkept = vc.clone().narrow(2, shift, keep);
                kc = kc.slice_assign([0..k, 0..self.h, 0..keep, 0..hd], kept);
                vc = vc.slice_assign([0..k, 0..self.h, 0..keep, 0..hd], vkept);
                *end = keep;
            }
        }
        let erster = *end;
        let cos = self.rope.0.clone().narrow(2, erster, f);
        let sin = self.rope.1.clone().narrow(2, erster, f);
        // Why: Schlüssel einmal beim Schreiben an ihrem Platz drehen; die Anfrage mit denselben Tabellen.
        kc = kc.slice_assign([0..k, 0..self.h, erster..erster + f, 0..hd], rotiere(kk, &cos, &sin));
        vc = vc.slice_assign([0..k, 0..self.h, erster..erster + f, 0..hd], v.clone());
        *end = erster + f;
        let vergangen = erster.min(self.cache);
        // Maske über alle Plätze: sichtbar sind [erster − vergangen, end) und davon nur, was das Trainingsfenster
        // erlaubt (sich selbst und fenster − 1 davor, _AttentionCache.mask).
        // Why über alle Plätze statt eines Ausschnitts: feste Form, kein Autotune je Schrittlänge.
        let lo = erster - vergangen;
        let mut m = vec![f32::NEG_INFINITY; f * self.kap];
        for r in 0..f {
            let anfrage = vergangen + r;
            for j in lo..erster + f {
                let pos = j - lo;
                if pos <= anfrage && (self.fenster == 0 || pos + self.fenster > anfrage) {
                    m[r * self.kap + j] = 0.0;
                }
            }
        }
        let maske = Tensor::<4>::from_data(TensorData::new(m, [1, 1, f, self.kap]), &self.dev);
        let qr = rotiere(q, &cos, &sin);
        let s = qr.matmul(kc.clone().swap_dims(2, 3)).mul_scalar(1.0 / (hd as f64).sqrt()) + maske;
        let o = softmax(s, 3).matmul(vc.clone());
        let o = exclusive(o, v);
        let Zust::Kv { k: ks, v: vs, .. } = &mut self.zust[i] else { unreachable!() };
        *ks = Some(kc);
        *vs = Some(vc);
        let EBlock::Attention(zb, _) = &self.blocks[i] else { unreachable!() };
        let x = x + zb.proj.f(heads_zurueck(o));
        x.clone() + zb.ffn2.f(gelu(zb.ffn1.f(zb.norm2.f(x))))
    }

    /// Kausales Mamba längs der Zeit mit Zustand (streaming._time_mamba, model.Mamba.forward mit state):
    /// x [k, F, W] → norm(output_proj(Mamba(x) + x)).
    fn zeit_mamba(&mut self, i: usize, x: Tensor<3>) -> Tensor<3> {
        let EBlock::Mamba(zm, _) = &self.blocks[i] else { unreachable!() };
        let m = &zm.vor;
        let f = x.dims()[1];
        let rest = m.conv_w.dims()[2] - 1;
        let xz = m.in_proj.f(x.clone());
        let u = xz.clone().narrow(2, 0, m.inner);
        let z = xz.narrow(2, m.inner, m.inner);
        let Zust::Mamba { tail, h } = &mut self.zust[i] else { unreachable!() };
        let (tail0, h0) = (tail.take().unwrap(), h.take().unwrap());
        // Why: Faltungsrest vorn anhängen und ohne Rand falten; beim ersten Schritt ist der Rest null, das gleicht
        // Inworlds padding = Kern − 1 (Nullen) ohne Zustand.
        let hist = Tensor::cat(vec![tail0, u.swap_dims(1, 2)], 2); // [k, inner, rest + F]
        let opt = ConvOptions::new_with_padding([1], [(0, 0)], [1], m.inner);
        let conv = conv1d(hist.clone(), m.conv_w.clone(), Some(m.conv_b.clone()), opt); // [k, inner, F]
        *tail = Some(hist.narrow(2, f, rest));
        let u = silu(conv).swap_dims(1, 2);
        let xp = m.x_proj.f(u.clone());
        let dt = xp.clone().narrow(2, 0, m.rank);
        let b = xp.clone().narrow(2, m.rank, m.state);
        let c = xp.narrow(2, m.rank + m.state, m.state);
        let delta = softplus(m.dt_proj.f(dt), 1.0);
        let (y, h1) = scan_kernel_zustand(u, delta, m.a.clone(), b, c, m.d.clone(), z, h0);
        *h = Some(h1);
        let EBlock::Mamba(zm, _) = &self.blocks[i] else { unreachable!() };
        let y = zm.vor.out_proj.f(y);
        zm.norm.f(zm.out.f(y + x))
    }

    /// Synthetisiert jeden Rahmen, dessen Vorschau-Rahmen gerechnet ist (Stream._synthesize_ready): Korrektur aus dem
    /// Decoder-Ausgang von t + Vorschau auf das Spektrum von t, irFFT · Hann, überlappend addieren.
    fn synthese(&mut self) {
        let mut spec = self.inv.make_input_vec();
        let mut buf = self.inv.make_output_vec();
        let norm = 1.0 / N_FFT as f32;
        while self.ausgegeben + self.vorschau < self.rahmen {
            let t = self.ausgegeben;
            let (re, im) = &self.spek[0];
            let roh = &self.roh[self.vorschau];
            let cut = roh.len();
            for j in 0..BINS {
                let (sr, si) = (re[j], im[j]);
                spec[j] = if j < cut {
                    let r = roh[j];
                    let (m0, m1) = (2.0 * r[0].tanh(), 2.0 * r[1].tanh());
                    let (c0, c1) = (r[2].tanh(), r[3].tanh());
                    let n = (c0 * c0 + c1 * c1).sqrt().max(1.0);
                    let betrag = GRENZE * (sr * sr + si * si).sqrt();
                    Complex::new(
                        sr * m0 - si * m1 + c0 / n * betrag,
                        sr * m1 + si * m0 + c1 / n * betrag,
                    )
                } else {
                    // oberhalb der Bandgrenze: Korrektur = −Spektrum, Ausgang dort still (bandgrenze.py)
                    Complex::new(-sr, -si)
                };
            }
            // Pitfall: Imaginärteil von Gleichanteil und Nyquist ignoriert torch; realfft lehnt ihn ab.
            spec[0].im = 0.0;
            spec[BINS - 1].im = 0.0;
            self.inv.process(&mut spec, &mut buf).expect("irfft");
            let start = t * HOP - self.ola_basis;
            if start + N_FFT > self.ola.len() {
                self.ola.resize(start + N_FFT, 0.0);
                self.env.resize(start + N_FFT, 0.0);
            }
            for i in 0..N_FFT {
                self.ola[start + i] += buf[i] * norm * self.fen[i];
                self.env[start + i] += self.fen[i] * self.fen[i];
            }
            self.ausgegeben += 1;
            self.roh.pop_front();
            self.spek.pop_front();
        }
    }

    /// Samples [freigegeben, bis): Eingang + OLA / Σ Fenster² (Stream._release).
    fn freigabe(&mut self, bis: usize) -> Vec<f32> {
        let ende = (self.audio_basis + self.audio.len()).min(bis);
        if ende <= self.freigegeben {
            return Vec::new();
        }
        let aus = (self.freigegeben..ende)
            .map(|s| {
                let p = s + HALB - self.ola_basis;
                self.audio[s - self.audio_basis] + self.ola[p] / self.env[p].max(1e-11)
            })
            .collect();
        self.freigegeben = ende;
        aus
    }

    /// Wirft weg, was kein Rahmen mehr braucht (Stream._trim): OLA vor der nächsten Freigabe, Eingang vor
    /// min(freigegeben, Fensteranfang des nächsten Rahmens).
    fn kuerze_puffer(&mut self) {
        // Pitfall: nie über den Anfang des nächsten noch zu synthetisierenden Rahmens (ausgegeben · HOP) hinaus kürzen;
        // bei Schritten < 100 ms (Vorschau-Rahmen stehen noch aus) lag freigegeben + HALB dahinter → Index unter null
        // (Absturz bei 50 ms, 24.11., Argus).
        let ola_ab = (self.freigegeben + HALB).min(self.ausgegeben * HOP);
        if ola_ab > self.ola_basis {
            let d = (ola_ab - self.ola_basis).min(self.ola.len());
            self.ola.drain(..d);
            self.env.drain(..d);
            self.ola_basis += d;
        }
        let ab = self.freigegeben.min((self.rahmen * HOP).saturating_sub(HALB));
        if ab > self.audio_basis {
            let d = (ab - self.audio_basis).min(self.audio.len());
            self.audio.drain(..d);
            self.audio_basis += d;
        }
    }

    /// Attention-Zustand von Block i für den Goldtest: (Schlüssel, Werte) je [Bänder, H, end, hd] und end.
    pub fn kv(&self, i: usize) -> Option<(Vec<f32>, Vec<f32>, usize)> {
        let Zust::Kv { k, v, end } = &self.zust[i] else { return None };
        let lies = |t: &Option<Tensor<4>>| {
            t.clone().unwrap().narrow(2, 0, *end).into_data().try_into_vec::<f32>().expect("lesen")
        };
        Some((lies(k), lies(v), *end))
    }

    /// Mamba-Zustand von Block i für den Goldtest: Faltungsrest [Bänder, inner, 3] und h [Bänder, inner, N]
    /// (Inworlds Lage; intern [Bänder, N, inner]).
    pub fn mamba(&self, i: usize) -> Option<(Vec<f32>, Vec<f32>)> {
        let Zust::Mamba { tail, h } = &self.zust[i] else { return None };
        let t = tail.clone().unwrap().into_data().try_into_vec::<f32>().expect("lesen");
        let h =
            h.clone().unwrap().swap_dims(1, 2).into_data().try_into_vec::<f32>().expect("lesen");
        Some((t, h))
    }

    /// Zahl der Blöcke (7).
    pub fn bloecke(&self) -> usize {
        self.blocks.len()
    }
}
