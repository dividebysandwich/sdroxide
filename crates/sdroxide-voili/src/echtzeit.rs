// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Hans-Dieter Zucht. Redistributions must keep this notice and the NOTICE file (author and sources).
// Re-implements the streaming inference of Inworld Voice Isolator v1 (Apache-2.0, Inworld AI) in Rust; weights are Inworld's.
//! Realtime model (the "fast" one): Inworld's causal network `voice-isolator-v1-realtime` as a
//! stream with state; 100 ms of audio in, the finished samples out.
//!
//! Purpose:  HDZ 2026-11-24: "die ohne Verzögerung sollten wir nicht ignorieren" (we should not
//!           ignore the ones without delay), "2 mit einbauen" (build option 2 in as well), then
//!           "jetzt dann los das realtime modell auch noch bauen" (now go and build the realtime
//!           model too). On weak Macs the causal model is the efficient way to a short delay: it
//!           computes every frame once (the offline window needs 1.75 s of input per 1 s of output).
//! Approach: One to one after `inworld/voice_isolation/streaming.py` (`Stream` without windows,
//!           "plain stream"):
//!           - Analysis per frame f: window over the samples [480 f − 1024, 480 f + 1024), zeros
//!             before the start, Hann · rFFT. A frame is computed as soon as its window is full; up
//!             to 10 frames go together (block_frames 10).
//!           - The network runs over the new frames with a state per block: attention along time
//!             with a KV cache (keys rotated in place, RoPE position = slot index, compaction at full
//!             capacity as in `_compact`), attention across bands without state; Mamba along time,
//!             causal, with a convolution tail (3 frames) and the recurrence state h; Mamba across
//!             bands, two-sided, without state.
//!           - Output of frame t = the decoder output of frame t + look-ahead (2) applied to the
//!             spectrum of t (read-ahead), correction → irFFT · Hann → overlap-add; samples go out
//!             as soon as no future frame touches them any more: output = input + OLA / Σ window².
//!           The work is split between CPU and GPU by the fixed cost per step (measured: the fixed
//!           cost of each GPU call is the bottleneck here): STFT, the encoder LayerNorm, the
//!           correction and the OLA run on the CPU (10 frames take microseconds there); the encoder
//!           and the decoder heads are each bundled into one batched matrix multiplication over all
//!           bands (like Inworld's `_PackedBands`), instead of the 46 + 46 single operations of the
//!           offline network.
//! Means:    Burn 0.22 (Device::metal), the scan as a CubeCL kernel with initial and final state
//!           (`scan_kernel_zustand`), weights from `echtzeit.safetensors` (tools/echtzeit_gold.py)
//!           or from Inworld's checkpoint through [`Roh::lade_hf`], realfft.
//! Ensures:  Matches PyTorch per step (checked in the original project) and over a whole file
//!           (`tests/gold.rs`); the states can be read out (`kv`, `mamba`) for the gold test. The KV cache is bounded: at most `cache`
//!           past frames are visible (1200 = the checkpoint's attention window), in a capacity of
//!           cache + max(cache/2, 10) = 1800 slots.
//! Expects:  Blocks of any length; Voili computes 4800 samples (100 ms) per call: the first call
//!           computes 8 frames and puts out 1856 samples, every later one 10 frames and 4800
//!           samples. The delay in the stream is 2944 samples (nominal `latenz()` = n_fft + 480 ·
//!           look-ahead = 3008, "to within one hop of frame rounding").
//! Fails:    Memory: the KV buffers are fixed at [bands, 8, 1800, 64] f32 per attention block, K
//!           and V, 4 blocks ≈ 1.36 GB on the GPU. Why fixed: changing shapes cost CubeCL autotuning
//!           and fusion re-planning while the audio is playing.
//!           Differs from the earlier Python server, which ran Inworld's default with windows of
//!           600/200 (two lanes); this stream has no windows, the way the model was trained
//!           (attention window 1200).
//! Tags:     voice-isolator, burn, realtime, streaming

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

/// STFT window size in samples.
pub const N_FFT: usize = 2048;
/// STFT hop in samples (10 ms at 48 kHz).
pub const HOP: usize = 480;
/// Half the window size: the centre of frame f's analysis window lies at sample 480 f.
const HALB: usize = N_FFT / 2;
/// Bins of the one-sided spectrum.
const BINS: usize = N_FFT / 2 + 1;
/// The most frames one pass of the network computes (block_frames 10, as in the earlier Python
/// server).
pub const BLOCK_RAHMEN: usize = 10;
/// One Voili step: 100 ms of audio.
pub const STUECK: usize = BLOCK_RAHMEN * HOP;
/// Upper bound of the residual correction relative to the bin's magnitude
/// (config.correction_bound).
const GRENZE: f32 = 0.5;
/// LayerNorm eps (the torch default).
const EPS: f64 = 1e-5;

/// Causal Mamba along time (model.BidirectionalMamba with causal = True): forward only, projection
/// W → W.
struct ZeitMamba {
    /// The Mamba layer (forward_blocks).
    vor: Mamba,
    /// output_proj [W → W].
    out: Lin,
    /// The LayerNorm after it.
    norm: Ln,
}

/// One of the seven blocks of the realtime network.
enum EBlock {
    /// Attention along time (with a KV cache) and across bands.
    Attention(ZeitBlock, BandBlock),
    /// Mamba along time (causal, with state) and across bands (two-sided).
    Mamba(ZeitMamba, BiMamba),
}

/// The state of one block between two steps.
enum Zust {
    /// KV cache: keys rotated in place, values; [bands, H, capacity, hd]; `end` = slots in use.
    Kv { k: Option<Tensor<4>>, v: Option<Tensor<4>>, end: usize },
    /// Mamba: convolution tail [bands, inner, kernel − 1] and recurrence h [bands, N, inner].
    Mamba { tail: Option<Tensor<3>>, h: Option<Tensor<3>> },
}

/// The realtime model as a stream: weights and state on the GPU, buffers on the CPU.
pub struct Echtzeit {
    /// Band edges [start, end) in bins, 46 bands.
    edges: Vec<(usize, usize)>,
    /// Encoder LayerNorm per band (weight, bias, each 2·width), on the CPU.
    enc_ln: Vec<(Vec<f32>, Vec<f32>)>,
    /// Encoder weights, stacked and zero-padded to the widest band input: [bands, max_ein, W].
    enc_w: Tensor<3>,
    /// Encoder bias [bands, 1, W].
    enc_b: Tensor<3>,
    /// Band embedding [bands, 1, W].
    band_emb: Tensor<3>,
    /// Embedding of the chosen look-ahead [1, 1, W] (lookahead_embedding[index]).
    vor_emb: Tensor<3>,
    /// Widest band input (2 · bins) = columns of enc_w.
    max_ein: usize,
    /// Widest head output (4 · bins) = columns of kopf_2.
    max_aus: usize,
    /// The seven blocks.
    blocks: Vec<EBlock>,
    /// Decoder: 1 + scale [1, 1, W].
    dec_scale: Tensor<3>,
    /// Decoder: shift [1, 1, W].
    dec_shift: Tensor<3>,
    /// Head LayerNorm, stacked: weight and bias [bands, 1, W].
    kopf_ln: (Tensor<3>, Tensor<3>),
    /// Head layer 1 [bands, W, W] and bias [bands, 1, W].
    kopf_1: (Tensor<3>, Tensor<3>),
    /// Head layer 2 [bands, W, max_aus] (padded) and bias [bands, 1, max_aus].
    kopf_2: (Tensor<3>, Tensor<3>),
    /// Rotation tables cos, sin [1, 1, capacity, hd/2] (slot index = RoPE position).
    rope: (Tensor<4>, Tensor<4>),
    /// Attention heads (8).
    h: usize,
    /// Token width (512).
    w: usize,
    /// Look-ahead in frames (0, 2 or 4; Voili uses 2).
    vorschau: usize,
    /// The checkpoint's attention window (1200): a frame sees itself and the 1199 before it.
    fenster: usize,
    /// Visible past in the KV cache (cache_frames, default = fenster).
    cache: usize,
    /// Slots in the KV cache: cache + max(cache/2, BLOCK_RAHMEN) (as in Stream.__init__).
    kap: usize,
    /// Band limit: number of bands computed (all = full band).
    k: usize,
    /// State per block.
    zust: Vec<Zust>,
    /// Input from `audio_basis` on (absolute index).
    audio: Vec<f32>,
    /// Absolute index of audio[0].
    audio_basis: usize,
    /// Frames computed.
    rahmen: usize,
    /// Frames synthesised (overlap-added).
    ausgegeben: usize,
    /// Samples released.
    freigegeben: usize,
    /// Decoder outputs from frame `ausgegeben` on: per frame [bins below the limit][4].
    roh: VecDeque<Vec<[f32; 4]>>,
    /// Spectra (re, im, each BINS long) from frame `ausgegeben` on.
    spek: VecDeque<(Vec<f32>, Vec<f32>)>,
    /// Overlap-add buffer; index i ↔ position p = ola_basis + i, frame t writes
    /// p ∈ [480 t, 480 t + 2048), sample s reads p = s + 1024.
    ola: Vec<f32>,
    /// Σ window² at the same positions.
    env: Vec<f32>,
    /// Position of ola[0].
    ola_basis: usize,
    /// Periodic Hann window (as torch.hann_window).
    fen: Vec<f32>,
    /// rFFT 2048.
    fwd: Arc<dyn RealToComplex<f32>>,
    /// irFFT 2048.
    inv: Arc<dyn ComplexToReal<f32>>,
    /// Device (Metal).
    dev: Device,
}

/// RoPE as model.apply_rope (split in halves): x [.., F, hd], cos/sin [1, 1, F, hd/2].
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

/// LayerNorm over the last axis with its own weight/bias per band [bands, 1, W] (the bundled
/// decoder heads).
fn ln_gestapelt(x: Tensor<3>, w: &Tensor<3>, b: &Tensor<3>) -> Tensor<3> {
    let m = x.clone().mean_dim(2);
    let d = x - m;
    let v = (d.clone() * d.clone()).mean_dim(2);
    d / v.add_scalar(EPS).sqrt() * w.clone() + b.clone()
}

/// Loading, band limit, state, step.
impl Echtzeit {
    /// Loads `echtzeit.safetensors` with look-ahead 2 and cache = attention window (as the earlier
    /// Python server did).
    pub fn lade(pfad: &str, dev: &Device) -> Self {
        Self::lade_mit(pfad, dev, 2, None)
    }

    /// Loads with the chosen look-ahead (0, 2, 4) and cache in frames (None = the checkpoint's
    /// attention window).
    pub fn lade_mit(pfad: &str, dev: &Device, vorschau: usize, cache: Option<usize>) -> Self {
        Self::aus_roh(Roh::lade(pfad), dev, vorschau, cache)
    }

    /// Builds the stream from weights already read — from the export or from
    /// Inworld's checkpoint through [`Roh::lade_hf`].
    pub fn aus_roh(r: Roh, dev: &Device, vorschau: usize, cache: Option<usize>) -> Self {
        let edges: Vec<(usize, usize)> = r
            .werte("edges")
            .1
            .as_chunks::<2>()
            .0
            .iter()
            .map(|p| (p[0] as usize, p[1] as usize))
            .collect();
        let h = r.werte("cfg.koepfe").1[0] as usize;
        let fenster = r.werte("cfg.attention_fenster").1[0] as usize;
        let wahl: Vec<usize> = r.werte("cfg.vorschau_wahl").1.iter().map(|&v| v as usize).collect();
        let idx = wahl
            .iter()
            .position(|&v| v == vorschau)
            .unwrap_or_else(|| panic!("look-ahead {vorschau} not in {wahl:?}"));
        let (be_s, be) = r.werte("band_embedding");
        let (nb, w) = (be_s[0], be_s[1]);
        let max_ein = edges.iter().map(|(a, e)| 2 * (e - a)).max().unwrap();
        let max_aus = 2 * max_ein;
        let t3 = |v: Vec<f32>, s: [usize; 3]| Tensor::<3>::from_data(TensorData::new(v, s), dev);
        // Encoder: LayerNorm on the CPU, Linear [W, 2b] transposed and padded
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
        // Heads: LayerNorm, Linear W→W, GELU, Linear W→4b (padded)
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
                // Pitfall: in f32 like torch (position as f32 times inverse frequency), not in f64;
                // otherwise the rotations towards the end of the cache drift by a few ulp.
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

    /// Nominal delay of the stream in samples: n_fft + 480 · look-ahead (3008 at look-ahead 2).
    /// With steps of 4800 samples it is actually 2944 (frame rounding, see the module header).
    pub fn latenz(&self) -> usize {
        N_FFT + HOP * self.vorschau
    }

    /// Actual delay in the stream in samples, when every call brings a multiple of 480 samples:
    /// T − released = 1024 + 480 · (⌈1024/480⌉ − 1 + look-ahead) = 2944 at look-ahead 2.
    /// Derivation: after T samples, ⌊(T − 1024)/480⌋ + 1 frames are computed, look-ahead fewer of
    /// them synthesised, and samples are released up to 480 · that − 1024.
    pub fn latenz_strom(&self) -> usize {
        HALB + HOP * (HALB.div_ceil(HOP) - 1 + self.vorschau)
    }

    /// Sets the band limit (0 = full band), as Netz::setze_khz; if the number of bands changes, the
    /// stream starts over. Returns the number of bands computed.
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

    /// (bands computed, all bands), for display.
    pub fn baender(&self) -> (usize, usize) {
        (self.k, self.edges.len())
    }

    /// Starts the stream over: KV cache and Mamba states to zero, buffers empty (like a new Inworld
    /// `Stream`).
    pub fn zuruecksetzen(&mut self) {
        let (k, hd) = (self.k, self.w / self.h);
        let dev = self.dev.clone();
        let alt = std::mem::take(&mut self.zust);
        // Why: do not allocate the KV buffers (≈ 1.36 GB) again on every restart (a caller may restart
        // the stream after every silence). Old slots stay where they are and the mask hides
        // everything before `end` = 0; their values are finite because they were computed. New
        // buffers are allocated only for a different number of bands, or the first time.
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
                // Pitfall: allocate with zeros, not empty: the mask sets unused slots to −∞, but
                // 0 · NaN from uninitialised memory would still be NaN.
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

    /// Runs every shape once (CubeCL autotunes per shape): the first step (8 frames), a following
    /// step (10), one compaction of the KV cache; then starts over. Why: otherwise the first run
    /// stutters, and so does the first compaction after 18 s, audibly.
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

    /// One step: samples in (any number; Voili sends 4800), finished samples out (Voili: 1856
    /// first, then 4800).
    pub fn schritt(&mut self, block: &[f32]) -> Vec<f32> {
        self.schritt_mit(block, None)
    }

    /// Like `schritt`; `melde` receives the intermediate results of the (last) network pass as flat
    /// CPU vectors: spek_re/spek_im [F, bins], encoder and block{i} [bands, F, W], raw [bins, F, 4]
    /// (for the gold test).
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

    /// Spectra of the frames [erster, erster + n): window around 480 f, zeros outside the audio
    /// received so far (Stream._analyze).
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

    /// The network over n new frames: encoder (LayerNorm on the CPU, matmul on the GPU) → 7 blocks
    /// with state → heads → per frame [bins below the limit][4] on the CPU.
    fn netz(
        &mut self,
        spek: &[(Vec<f32>, Vec<f32>)],
        melde: &mut dyn FnMut(&str, Vec<f32>),
        an: bool,
    ) -> Vec<Vec<[f32; 4]>> {
        let (k, f) = (self.k, spek.len());
        // Encoder input: re/im interleaved per band (view_as_real), LayerNorm, padded to max_ein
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
        // Band limit: only the first k bands of the stacked weights (a view of the leading rows,
        // contiguous)
        let schnitt =
            move |t: &Tensor<3>| if k < nb { t.clone().narrow(0, 0, k) } else { t.clone() };
        let x = Tensor::<3>::from_data(TensorData::new(ein, [k, f, self.max_ein]), &self.dev);
        let mut x = x.matmul(schnitt(&self.enc_w))
            + schnitt(&self.enc_b)
            + schnitt(&self.band_emb)
            + self.vor_emb.clone();
        let lies = |t: &Tensor<3>| t.clone().into_data().try_into_vec::<f32>().expect("read");
        if an {
            melde("encoder", lies(&x));
        }
        for i in 0..self.blocks.len() {
            // Why: the time part first (it needs &mut self for the state), then the band part, which
            // has no state.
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
        // Decoder: FiLM-like conditioning (1 + scale, shift), then per band LayerNorm → Linear →
        // GELU → Linear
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

    /// Attention along time with the KV cache (streaming._attend_lane + _attend without the band
    /// part): x [k, F, W].
    fn zeit_attention(&mut self, i: usize, x: Tensor<3>) -> Tensor<3> {
        let EBlock::Attention(zb, _) = &self.blocks[i] else { unreachable!() };
        let f = x.dims()[1];
        let k = self.k;
        let hd = self.w / self.h;
        let (q, kk, v) = teile_qkv(zb.qkv.f(zb.norm1.f(x.clone())), zb.h); // each [k, H, F, hd]
        let Zust::Kv { k: kc, v: vc, end } = &mut self.zust[i] else { unreachable!() };
        let (mut kc, mut vc) = (kc.take().unwrap(), vc.take().unwrap());
        if *end + f > self.kap {
            // Compact as streaming._compact does: the last `cache` keys/values move to the front,
            // the keys rotated back by the shift (RoPE is relative, so the distances stay the same).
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
        // Why: rotate the keys once, when they are written to their slot; the queries use the same
        // tables.
        kc = kc.slice_assign([0..k, 0..self.h, erster..erster + f, 0..hd], rotiere(kk, &cos, &sin));
        vc = vc.slice_assign([0..k, 0..self.h, erster..erster + f, 0..hd], v.clone());
        *end = erster + f;
        let vergangen = erster.min(self.cache);
        // Mask over all slots: visible are [erster − vergangen, end), and of those only what the
        // training window allows (the frame itself and fenster − 1 before it, _AttentionCache.mask).
        // Why all slots rather than a slice: a fixed shape, so no autotuning per step length.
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

    /// Causal Mamba along time with state (streaming._time_mamba, model.Mamba.forward with state):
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
        // Why: prepend the convolution tail and convolve without padding; on the first step the tail
        // is zero, which equals Inworld's padding = kernel − 1 (zeros) without state.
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

    /// Synthesises every frame whose look-ahead frame has been computed (Stream._synthesize_ready):
    /// the correction from the decoder output of t + look-ahead applied to the spectrum of t,
    /// irFFT · Hann, overlap-add.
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
                    // Above the band limit: correction = −spectrum, so the output is silent there
                    // (as in the band limit of the offline network, `Netz::stufen`).
                    Complex::new(-sr, -si)
                };
            }
            // Pitfall: torch ignores the imaginary part of the DC and Nyquist bins; realfft rejects it.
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

    /// Samples [freigegeben, bis): input + OLA / Σ window² (Stream._release).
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

    /// Drops what no frame needs any more (Stream._trim): OLA before the next release, input before
    /// min(freigegeben, window start of the next frame).
    fn kuerze_puffer(&mut self) {
        // Pitfall: never trim past the start of the next frame still to be synthesised
        // (ausgegeben · HOP); with steps < 100 ms (look-ahead frames still pending)
        // freigegeben + HALB lay beyond it → an index below zero (crashed with 50 ms steps).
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

    /// Attention state of block i for the gold test: (keys, values), each [bands, H, end, hd], and
    /// end.
    pub fn kv(&self, i: usize) -> Option<(Vec<f32>, Vec<f32>, usize)> {
        let Zust::Kv { k, v, end } = &self.zust[i] else { return None };
        let lies = |t: &Option<Tensor<4>>| {
            t.clone().unwrap().narrow(2, 0, *end).into_data().try_into_vec::<f32>().expect("read")
        };
        Some((lies(k), lies(v), *end))
    }

    /// Mamba state of block i for the gold test: convolution tail [bands, inner, 3] and
    /// h [bands, inner, N] (Inworld's layout; internally [bands, N, inner]).
    pub fn mamba(&self, i: usize) -> Option<(Vec<f32>, Vec<f32>)> {
        let Zust::Mamba { tail, h } = &self.zust[i] else { return None };
        let t = tail.clone().unwrap().into_data().try_into_vec::<f32>().expect("read");
        let h = h.clone().unwrap().swap_dims(1, 2).into_data().try_into_vec::<f32>().expect("read");
        Some((t, h))
    }

    /// Number of blocks (7).
    pub fn bloecke(&self) -> usize {
        self.blocks.len()
    }
}
