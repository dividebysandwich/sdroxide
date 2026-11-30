// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Hans-Dieter Zucht. Redistributions must keep this notice and the NOTICE file (author and sources).
// Re-implements the network of Inworld Voice Isolator v1 (Apache-2.0, Inworld AI) in Rust; weights are Inworld's.
//! Voili filter: the offline network of the Inworld Voice Isolator in Burn (Rust), portable across
//! GPU platforms through CubeCL. The code comes from the author's Mac Voili project (called "the
//! original project" in the comments of this crate).
//!
//! Purpose:  HDZ 2026-11-23: "Wir müssen die Inferenz beschleunigen, nicht primär die Portierung
//!           reparieren" (we have to speed up inference, not primarily repair the port). The goal is
//!           a filter SDR Oxide can load on Mac, Windows and Linux. Measured: ONNX Runtime with
//!           CoreML ran at RTF 1.42 (too slow), while Burn's Metal matrix multiplication reaches
//!           ≈ 80 % of PyTorch-MPS, hence a rebuild in Burn.
//! Approach: One to one after `inworld/voice_isolation/model.py` (offline branch: two-sided, no
//!           FiLM, no look-ahead): spectrum re/im → 46 band encoders → 7 blocks (attention along
//!           time with RoPE and "exclusive" attention, attention across bands; bidirectional Mamba
//!           along time, then across bands) → 46 heads → bounded complex correction.
//!           STFT/iSTFT stay with the caller (output = audio + iSTFT(correction)), as in the ONNX
//!           export.
//! Means:    Burn 0.22 (Tensor<D>; the device picks the runtime: Device::metal / ::wgpu, later
//!           ::vulkan, ::cuda). Weights from `offline.safetensors`, written by the original
//!           project's Python export (`tools/gewichte_und_gold.py`), fp32.
//! Ensures:  Checkable against PyTorch stage by stage (`stufen` reports every intermediate result).
//! Fails:    The scan was first written as a loop over the frames built from Burn operations (many
//!           small kernels), which is slow; the fast path is the dedicated CubeCL kernel in
//!           `scan_kernel`, which is the default (see `Mamba::f`).
//! See also: `echtzeit.rs` (the causal realtime model, which carries its state from one 100 ms step
//!           to the next); it reuses the building blocks here (Lin, Ln, BandBlock, Mamba, BiMamba),
//!           hence `pub(crate)`. The offline path is not affected by it.
//! Tags:     voice-isolator, burn, rust

// A one-to-one port of PyTorch numerics: index loops mirror the reference code
// line by line (which keeps it checkable against it), and the stream's block
// functions take the tensors the reference passes.
#![allow(
    clippy::needless_range_loop,
    clippy::too_many_arguments,
    clippy::type_complexity,
    clippy::large_enum_variant
)]

use burn::prelude::*;
use burn::tensor::activation::{gelu, silu, softmax, softplus, tanh};
use burn::tensor::module::conv1d;
use burn::tensor::ops::ConvOptions;
use burn::tensor::TensorData;
use std::collections::HashMap;

pub mod echtzeit;
pub mod scan_kernel;
pub mod stft;
pub mod strom;

/// The GPU device the stream runs on: Metal on macOS, wgpu's own choice
/// (Vulkan, DirectX 12) elsewhere.
pub fn geraet() -> Device {
    #[cfg(target_os = "macos")]
    {
        Device::metal(Default::default())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Device::wgpu(Default::default())
    }
}

/// Raw weights from a safetensors file (fp32 or int32), not yet on the device.
pub struct Roh {
    t: HashMap<String, (Vec<usize>, Vec<f32>)>,
}

/// Loading and reading the raw weights.
impl Roh {
    /// Reads the whole safetensors file; f32 and i32 (band edges) both become f32. A missing file
    /// panics with its path.
    pub fn lade(pfad: &str) -> Self {
        let bytes = std::fs::read(pfad).unwrap_or_else(|e| panic!("{pfad}: {e}"));
        let st = safetensors::SafeTensors::deserialize(&bytes).expect("safetensors");
        let mut t = HashMap::new();
        for (name, v) in st.tensors() {
            let shape = v.shape().to_vec();
            let d = v.data();
            let werte: Vec<f32> = match v.dtype() {
                safetensors::Dtype::F32 => d
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect(),
                safetensors::Dtype::I32 => d
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32)
                    .collect(),
                other => panic!("{name}: dtype {other:?} not supported"),
            };
            t.insert(name.to_string(), (shape, werte));
        }
        Roh { t }
    }
    /// Loads Inworld's own checkpoint (`denoiser_realtime.safetensors` from
    /// huggingface.co/inworld/voice-isolator) and adds what the Python export
    /// (`tools/echtzeit_gold.py`) used to precompute, so no Python step is needed:
    /// `decoder.scale`/`decoder.shift` = `condition(controls)` with the fixed
    /// controls `[1, 0]` (a Linear 2 → 2·W, so column 0 of the weight plus the bias,
    /// split in halves), `edges` from the config's `band_plan` (`model.band_edges`),
    /// and the three `cfg.*` values. A file that already carries them is left as is.
    pub fn lade_hf(pfad: &str) -> Result<Self, String> {
        let bytes = std::fs::read(pfad).map_err(|e| format!("{pfad}: {e}"))?;
        let (_, meta) =
            safetensors::SafeTensors::read_metadata(&bytes).map_err(|e| format!("{pfad}: {e}"))?;
        let mut r = Roh { t: HashMap::new() };
        let st =
            safetensors::SafeTensors::deserialize(&bytes).map_err(|e| format!("{pfad}: {e}"))?;
        for (name, v) in st.tensors() {
            let d = v.data();
            let werte: Vec<f32> = match v.dtype() {
                safetensors::Dtype::F32 => d
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    .collect(),
                safetensors::Dtype::I32 => d
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32)
                    .collect(),
                other => return Err(format!("{name}: dtype {other:?} not supported")),
            };
            r.t.insert(name.to_string(), (v.shape().to_vec(), werte));
        }
        if r.hat("edges") {
            return Ok(r);
        }
        let cfg: serde_json::Value = meta
            .metadata()
            .as_ref()
            .and_then(|m| m.get("config"))
            .ok_or("checkpoint carries no config")
            .and_then(|s| serde_json::from_str(s).map_err(|_| "config is not JSON"))?;
        let num =
            |k: &str| cfg.get(k).and_then(|v| v.as_f64()).ok_or(format!("config.{k} missing"));
        let (sr, n_fft) = (num("sample_rate")?, num("n_fft")? as usize);
        let plan =
            cfg.get("band_plan").and_then(|v| v.as_array()).ok_or("config.band_plan missing")?;
        let (n_bins, hz_bin) = (n_fft / 2 + 1, sr / n_fft as f64);
        let mut edges: Vec<f32> = Vec::new();
        let mut start = 0usize;
        for pair in plan {
            let pr =
                pair.as_array().filter(|a| a.len() == 2).ok_or("band_plan entry is not a pair")?;
            let (w_hz, upto_hz) = (pr[0].as_f64().unwrap_or(0.0), pr[1].as_f64().unwrap_or(0.0));
            // Python's round() is banker's rounding; every value in the shipped
            // plan is a whole number of bins plus a fraction away from .5, so
            // round-half-away here gives the same edges.
            let width = ((w_hz / hz_bin).round() as usize).max(1);
            let upto = n_bins.min((upto_hz / hz_bin).round() as usize);
            while start < upto {
                let end = (start + width).min(upto);
                edges.extend([start as f32, end as f32]);
                start = end;
            }
        }
        if start < n_bins {
            edges.extend([start as f32, n_bins as f32]);
        }
        let n = edges.len() / 2;
        r.t.insert("edges".into(), (vec![n, 2], edges));
        let (ws, w) = r.werte("denoise_decoder.condition.weight");
        let (ws, w) = (ws.to_vec(), w.to_vec());
        let b = r.werte("denoise_decoder.condition.bias").1.to_vec();
        if ws.len() != 2 || ws[1] != 2 || ws[0] % 2 != 0 {
            return Err(format!("decoder condition weight has shape {ws:?}"));
        }
        let half = ws[0] / 2;
        let out: Vec<f32> = (0..ws[0]).map(|o| w[o * 2] + b[o]).collect();
        r.t.insert("decoder.scale".into(), (vec![half], out[..half].to_vec()));
        r.t.insert("decoder.shift".into(), (vec![half], out[half..].to_vec()));
        let ints = |k: &str| -> Result<Vec<f32>, String> {
            match cfg.get(k) {
                Some(serde_json::Value::Array(a)) => {
                    Ok(a.iter().filter_map(|v| v.as_f64()).map(|v| v as f32).collect())
                }
                Some(v) => {
                    v.as_f64().map(|v| vec![v as f32]).ok_or(format!("config.{k} is not a number"))
                }
                None => Err(format!("config.{k} missing")),
            }
        };
        for (k, name) in [
            ("lookahead_frames_choices", "cfg.vorschau_wahl"),
            ("attention_window_frames", "cfg.attention_fenster"),
            ("num_heads", "cfg.koepfe"),
        ] {
            let v = ints(k)?;
            r.t.insert(name.into(), (vec![v.len()], v));
        }
        Ok(r)
    }
    /// Whether the tensor `name` exists (tells whether block i is attention or Mamba).
    pub fn hat(&self, name: &str) -> bool {
        self.t.contains_key(name)
    }
    /// Shape and values of a tensor; a missing one panics with "missing weight".
    pub fn werte(&self, name: &str) -> (&[usize], &[f32]) {
        let (s, w) = self.t.get(name).unwrap_or_else(|| panic!("missing weight: {name}"));
        (s, w)
    }
    /// Tensor `name` of rank D on the device `dev`; a wrong rank panics.
    pub fn tensor<const D: usize>(&self, name: &str, dev: &Device) -> Tensor<D> {
        let (s, w) = self.werte(name);
        assert_eq!(s.len(), D, "{name}: rank {} instead of {D}", s.len());
        Tensor::<D>::from_data(TensorData::new(w.to_vec(), s.to_vec()), dev)
    }
}

/// Linear layer; the weight is transposed to [in, out] up front, the bias kept as [1, out].
pub(crate) struct Lin {
    pub(crate) wt: Tensor<2>,
    pub(crate) b: Option<Tensor<2>>,
}

/// Building and applying the linear layer.
impl Lin {
    /// Weight `w` [out, in] → transposed [in, out]; bias `b` optional (the Mamba projections have
    /// none).
    pub(crate) fn neu(r: &Roh, w: &str, b: Option<&str>, dev: &Device) -> Self {
        let wt = r.tensor::<2>(w, dev).transpose();
        // Pitfall: in Burn, transpose is a view; copy it once, otherwise every matmul carries the
        // reordering along.
        let wt = Tensor::<2>::from_data(wt.into_data(), dev);
        let b = b.map(|b| r.tensor::<1>(b, dev).unsqueeze::<2>());
        Lin { wt, b }
    }
    /// x [..., in] → [..., out]: fold to 2-D, multiply, add the bias, unfold.
    pub(crate) fn f<const D: usize>(&self, x: Tensor<D>) -> Tensor<D> {
        let dims = x.dims();
        let inn = dims[D - 1];
        let n: usize = dims[..D - 1].iter().product();
        let y = x.reshape([n, inn]).matmul(self.wt.clone());
        let y = match &self.b {
            Some(b) => y + b.clone(),
            None => y,
        };
        let mut od = dims;
        od[D - 1] = self.wt.dims()[1];
        y.reshape(od)
    }
}

/// LayerNorm over the last axis, eps 1e-5 (the torch default), variance without Bessel's
/// correction, as in torch.
pub(crate) struct Ln {
    pub(crate) w: Tensor<1>,
    pub(crate) b: Tensor<1>,
}

/// Building and applying the LayerNorm.
impl Ln {
    /// Weight and bias under `{p}.weight` / `{p}.bias`.
    pub(crate) fn neu(r: &Roh, p: &str, dev: &Device) -> Self {
        Ln {
            w: r.tensor::<1>(&format!("{p}.weight"), dev),
            b: r.tensor::<1>(&format!("{p}.bias"), dev),
        }
    }
    /// Normalises over the last axis: (x − mean) / √(variance + 1e-5) · w + b.
    pub(crate) fn f<const D: usize>(&self, x: Tensor<D>) -> Tensor<D> {
        let m = x.clone().mean_dim(D - 1);
        let d = x - m;
        let v = (d.clone() * d.clone()).mean_dim(D - 1);
        d / v.add_scalar(1e-5).sqrt() * self.w.clone().unsqueeze::<D>()
            + self.b.clone().unsqueeze::<D>()
    }
}

/// Attention as torch's `scaled_dot_product_attention` without a mask: softmax(q·kᵀ/√hd)·v, all
/// [n, H, L, hd].
fn sdpa(q: Tensor<4>, k: Tensor<4>, v: Tensor<4>) -> Tensor<4> {
    let hd = q.dims()[3] as f64;
    let s = q.matmul(k.swap_dims(2, 3)).mul_scalar(1.0 / hd.sqrt());
    softmax(s, 3).matmul(v)
}

/// "Exclusive self attention": removes from each output its component along its own value
/// (model.exclusive).
pub(crate) fn exclusive(o: Tensor<4>, v: Tensor<4>) -> Tensor<4> {
    let num = (o.clone() * v.clone()).sum_dim(3);
    let den = (v.clone() * v.clone()).sum_dim(3).clamp_min(1e-6);
    o - v * (num / den)
}

/// qkv [n, L, 3W] → q, k, v, each [n, H, L, hd] (order as in
/// view(n, L, 3, H, hd).permute(2, 0, 3, 1, 4)).
pub(crate) fn teile_qkv(qkv: Tensor<3>, h: usize) -> (Tensor<4>, Tensor<4>, Tensor<4>) {
    let [n, l, w3] = qkv.dims();
    let hd = w3 / 3 / h;
    let x = qkv.reshape([n, l, 3, h, hd]).permute([2, 0, 3, 1, 4]);
    let teil = |i: usize| x.clone().narrow(0, i, 1).reshape([n, h, l, hd]);
    (teil(0), teil(1), teil(2))
}

/// [n, H, L, hd] → [n, L, H·hd] (the heads side by side again, as transpose(1, 2).reshape).
pub(crate) fn heads_zurueck(o: Tensor<4>) -> Tensor<3> {
    let [n, h, l, hd] = o.dims();
    o.swap_dims(1, 2).reshape([n, l, h * hd])
}

/// Pre-norm transformer along time, per band (model._TimeBlock): RoPE, "exclusive" attention, FFN
/// with GELU.
pub(crate) struct ZeitBlock {
    pub(crate) norm1: Ln,
    pub(crate) qkv: Lin,
    pub(crate) proj: Lin,
    pub(crate) norm2: Ln,
    pub(crate) ffn1: Lin,
    pub(crate) ffn2: Lin,
    pub(crate) h: usize,
}

/// Applying the time block.
impl ZeitBlock {
    /// x [bands, F, W] → same shape; cos/sin = rotation tables [1, 1, F, hd/2] (split in halves, as
    /// in apply_rope).
    fn f(&self, x: Tensor<3>, cos: &Tensor<4>, sin: &Tensor<4>) -> Tensor<3> {
        let (q, k, v) = teile_qkv(self.qkv.f(self.norm1.f(x.clone())), self.h);
        let rope = |t: Tensor<4>| {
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
        };
        let o = exclusive(sdpa(rope(q), rope(k), v.clone()), v);
        let x = x + self.proj.f(heads_zurueck(o));
        x.clone() + self.ffn2.f(gelu(self.ffn1.f(self.norm2.f(x))))
    }
}

/// Pre-norm transformer across the bands, per frame (model._BandTransformer, weights from
/// MultiheadAttention), without RoPE, not exclusive.
pub(crate) struct BandBlock {
    pub(crate) norm1: Ln,
    pub(crate) in_proj: Lin,
    pub(crate) out_proj: Lin,
    pub(crate) norm2: Ln,
    pub(crate) lin1: Lin,
    pub(crate) lin2: Lin,
    pub(crate) h: usize,
}

/// Applying the band block.
impl BandBlock {
    /// x [F, bands, W] → same shape.
    pub(crate) fn f(&self, x: Tensor<3>) -> Tensor<3> {
        let (q, k, v) = teile_qkv(self.in_proj.f(self.norm1.f(x.clone())), self.h);
        let x = x + self.out_proj.f(heads_zurueck(sdpa(q, k, v)));
        x.clone() + self.lin2.f(gelu(self.lin1.f(self.norm2.f(x))))
    }
}

/// One Mamba layer (model.Mamba): in_proj → causal convolution + SiLU → x_proj (dt, b, c) →
/// softplus → scan → out_proj.
pub(crate) struct Mamba {
    pub(crate) in_proj: Lin,
    pub(crate) conv_w: Tensor<3>,
    pub(crate) conv_b: Tensor<1>,
    pub(crate) x_proj: Lin,
    pub(crate) dt_proj: Lin,
    pub(crate) a: Tensor<2>,
    pub(crate) d: Tensor<1>,
    pub(crate) out_proj: Lin,
    pub(crate) inner: usize,
    pub(crate) rank: usize,
    pub(crate) state: usize,
}

/// Building and applying the Mamba layer.
impl Mamba {
    /// Weights under the prefix `p`; A = −exp(A_log) computed up front; the widths (inner, state,
    /// dt rank) come from the shapes.
    pub(crate) fn neu(r: &Roh, p: &str, dev: &Device) -> Self {
        let a_log = r.tensor::<2>(&format!("{p}.A_log"), dev);
        let [inner, state] = a_log.dims();
        let rank = r.werte(&format!("{p}.dt_proj.weight")).0[1];
        Mamba {
            in_proj: Lin::neu(r, &format!("{p}.in_proj.weight"), None, dev),
            conv_w: r.tensor::<3>(&format!("{p}.conv1d.weight"), dev),
            conv_b: r.tensor::<1>(&format!("{p}.conv1d.bias"), dev),
            x_proj: Lin::neu(r, &format!("{p}.x_proj.weight"), None, dev),
            dt_proj: Lin::neu(
                r,
                &format!("{p}.dt_proj.weight"),
                Some(&format!("{p}.dt_proj.bias")),
                dev,
            ),
            a: a_log.exp().neg(),
            d: r.tensor::<1>(&format!("{p}.D"), dev),
            out_proj: Lin::neu(r, &format!("{p}.out_proj.weight"), None, dev),
            inner,
            rank,
            state,
        }
    }
    /// x [B, L, W] → [B, L, W]; the scan path is chosen by environment variable (default: the
    /// CubeCL kernel).
    fn f(&self, x: Tensor<3>) -> Tensor<3> {
        let k = self.conv_w.dims()[2];
        let xz = self.in_proj.f(x);
        let u = xz.clone().narrow(2, 0, self.inner);
        let z = xz.narrow(2, self.inner, self.inner);
        // Causal convolution: k−1 zeros on the left, the length stays the same (= padding k−1 and
        // [..., :frames] in model.py).
        let opt = ConvOptions::new_with_padding([1], [(k - 1, 0)], [1], self.inner);
        let u =
            silu(conv1d(u.swap_dims(1, 2), self.conv_w.clone(), Some(self.conv_b.clone()), opt))
                .swap_dims(1, 2);
        let xp = self.x_proj.f(u.clone());
        let dt = xp.clone().narrow(2, 0, self.rank);
        let b = xp.clone().narrow(2, self.rank, self.state);
        let c = xp.narrow(2, self.rank + self.state, self.state);
        let delta = softplus(self.dt_proj.f(dt), 1.0);
        // Measuring aid: VOILI_OHNE_SCAN=1 replaces the scan by its skip term D·u (wrong result,
        // for timing only).
        let y = if std::env::var_os("VOILI_OHNE_SCAN").is_some() {
            let _ = (delta, b, c);
            (u * self.d.clone().unsqueeze::<3>()) * silu(z)
        } else if std::env::var_os("VOILI_SCAN_SCHLEIFE").is_some() {
            scan_schleife(u, delta, self.a.clone(), b, c, self.d.clone(), z)
        } else if std::env::var_os("VOILI_SCAN_BLOECKE").is_some() {
            scan_bloecke(u, delta, self.a.clone(), b, c, self.d.clone(), z)
        } else {
            scan_kernel::scan_kernel(u, delta, self.a.clone(), b, c, self.d.clone(), z)
        };
        self.out_proj.f(y)
    }
}

/// Selective scan in blocks, without 5-D intermediate tensors (the counterpart of the original
/// project's `onnx/scan_bloecke.py`).
///
/// Approach: split the window into nch blocks of K frames (K ≈ √L). (1) In all blocks at once, K
///       steps from state 0 → the local output; (2) nch steps carry the final state from block to
///       block (decay across a block = e^{A·ΣΔ}); (3) K more steps: carried state × decay since the
///       block start e^{A·cumsum Δ}, read out with c. K + nch + K steps instead of L (time
///       176 → 16 + 11 + 16, bands 46 → 7 + 7 + 7); each step works on [B, nch, 1, C, N], peak
///       memory ≈ 33 MB instead of 530 MB per 5-D tensor.
/// Ensures: the same computation as scan_schleife up to rounding (e^{a·Σ} instead of Π e^{a·Δ};
///       the exponent is ≤ 0, so it cannot overflow).
fn scan_bloecke(
    u: Tensor<3>,
    delta: Tensor<3>,
    a: Tensor<2>,
    b: Tensor<3>,
    c: Tensor<3>,
    d: Tensor<1>,
    z: Tensor<3>,
) -> Tensor<3> {
    let [bs, l, ch] = u.dims();
    let n = a.dims()[1];
    let k = ((l as f64).sqrt().ceil() as usize).max(1);
    let nch = l.div_ceil(k);
    let pad = nch * k - l;
    let dev = u.device();
    let auffuellen = |x: Tensor<3>| -> Tensor<3> {
        if pad == 0 {
            return x;
        }
        // Pitfall: pad at the end with Δ = 0 (decay 1, no input drive); the output there is cut off.
        let [b0, _, c0] = x.dims();
        Tensor::cat(vec![x, Tensor::<3>::zeros([b0, pad, c0], &dev)], 1)
    };
    let v = auffuellen(delta.clone() * u.clone()).reshape([bs, nch, k, ch, 1]);
    let dl = auffuellen(delta).reshape([bs, nch, k, ch, 1]);
    let bb = auffuellen(b).reshape([bs, nch, k, 1, n]);
    let cc = auffuellen(c).reshape([bs, nch, k, 1, n]);
    let a5 = a.reshape([1, 1, 1, ch, n]);
    let schritt = |x: &Tensor<5>, j: usize| x.clone().narrow(2, j, 1);
    // (1) local; starting from state 0, the first state is just the first input drive
    let mut h = schritt(&v, 0) * schritt(&bb, 0); // [bs, nch, 1, ch, n]
    let mut ys = vec![(h.clone() * schritt(&cc, 0)).sum_dim(4)]; // [bs, nch, 1, ch, 1]
    for j in 1..k {
        h = (schritt(&dl, j) * a5.clone()).exp() * h + schritt(&v, j) * schritt(&bb, j);
        ys.push((h.clone() * schritt(&cc, j)).sum_dim(4));
    }
    // (2) carry the final state from block to block
    let p_end = (dl.clone().sum_dim(2) * a5.clone()).exp(); // [bs, nch, 1, ch, n]
    let blk = |x: &Tensor<5>, j: usize| x.clone().narrow(1, j, 1);
    let mut trag = blk(&h, 0);
    let mut ein = vec![trag.clone().mul_scalar(0.0)];
    for j in 1..nch {
        ein.push(trag.clone());
        trag = blk(&p_end, j) * trag + blk(&h, j);
    }
    let ein = Tensor::cat(ein, 1); // [bs, nch, 1, ch, n]
                                   // (3) add the carried state to every frame
    let mut cum = schritt(&dl, 0);
    for j in 0..k {
        if j > 0 {
            cum = cum + schritt(&dl, j);
        }
        let zusatz = ((cum.clone() * a5.clone()).exp() * ein.clone() * schritt(&cc, j)).sum_dim(4);
        ys[j] = ys[j].clone() + zusatz;
    }
    let y = Tensor::cat(ys, 2).reshape([bs, nch * k, ch]).narrow(1, 0, l);
    (y + u * d.unsqueeze::<3>()) * silu(z)
}

/// Selective scan as a loop over the frames (reference, slow): h_t = e^{Δ_t A}·h + Δ_t u_t b_t,
/// y_t = Σ_n c_t h_t + D u_t, y ·= silu(z). The same computation as scan.selective_scan_reference.
fn scan_schleife(
    u: Tensor<3>,
    delta: Tensor<3>,
    a: Tensor<2>,
    b: Tensor<3>,
    c: Tensor<3>,
    d: Tensor<1>,
    z: Tensor<3>,
) -> Tensor<3> {
    let [bs, l, ch] = u.dims();
    let n = a.dims()[1];
    let da = (delta.clone().unsqueeze_dim::<4>(3) * a.unsqueeze::<4>()).exp(); // [B, L, C, N]
    let du = (delta * u.clone()).unsqueeze_dim::<4>(3) * b.unsqueeze_dim::<4>(2); // [B, L, C, N]
    let mut h = Tensor::<3>::zeros([bs, ch, n], &u.device());
    let mut ys = Vec::with_capacity(l);
    for t in 0..l {
        h = da.clone().narrow(1, t, 1).reshape([bs, ch, n]) * h
            + du.clone().narrow(1, t, 1).reshape([bs, ch, n]);
        ys.push((h.clone() * c.clone().narrow(1, t, 1).reshape([bs, 1, n])).sum_dim(2));
        // [B, C, 1]
    }
    let y = Tensor::cat(ys, 2).swap_dims(1, 2); // [B, L, C]
    (y + u * d.unsqueeze::<3>()) * silu(z)
}

/// Bidirectional Mamba (model.BidirectionalMamba, non-causal): forward and backward (through
/// flip), each plus x, concatenated, projected, normalised.
pub(crate) struct BiMamba {
    vor: Mamba,
    rueck: Mamba,
    out: Lin,
    norm: Ln,
}

/// Building and applying the bidirectional Mamba.
impl BiMamba {
    /// Weights under `{p}.forward_blocks`, `{p}.backward_blocks`, `{p}.output_proj`, `{p}.norm`.
    pub(crate) fn neu(r: &Roh, p: &str, dev: &Device) -> Self {
        BiMamba {
            vor: Mamba::neu(r, &format!("{p}.forward_blocks"), dev),
            rueck: Mamba::neu(r, &format!("{p}.backward_blocks"), dev),
            out: Lin::neu(
                r,
                &format!("{p}.output_proj.weight"),
                Some(&format!("{p}.output_proj.bias")),
                dev,
            ),
            norm: Ln::neu(r, &format!("{p}.norm"), dev),
        }
    }
    /// x [B, L, W] → [B, L, W]; the backward path is flip, Mamba, flip back.
    pub(crate) fn f(&self, x: Tensor<3>) -> Tensor<3> {
        let vor = self.vor.f(x.clone()) + x.clone();
        let rueck = self.rueck.f(x.clone().flip([1])).flip([1]) + x;
        self.norm.f(self.out.f(Tensor::cat(vec![vor, rueck], 2)))
    }
}

/// One of the seven blocks: attention (time, then bands) or Mamba (time, then bands), in the order
/// T M T M T M T.
enum Block {
    Attention(ZeitBlock, BandBlock),
    Mamba(BiMamba, BiMamba),
}

/// The whole offline network: band edges, 46 encoders, band embedding, 7 blocks, decoder
/// scale/shift, 46 heads, correction bound 0.5.
pub struct Netz {
    edges: Vec<(usize, usize)>,
    enc: Vec<(Ln, Lin)>,
    band_emb: Tensor<4>,
    blocks: Vec<Block>,
    dec_scale: Tensor<4>,
    dec_shift: Tensor<4>,
    heads: Vec<(Ln, Lin, Lin)>,
    bound: f32,
    h: usize,
    dev: Device,
    /// Band limit: only the first k bands are computed (all of them = full band), as in the
    /// original project's `bandgrenze.py`.
    k: usize,
}

/// Loading, band limit, forward pass.
impl Netz {
    /// Builds the network from `offline.safetensors` (see the module header); recognises the blocks
    /// by their weight names. The band limit is then unset (all bands) until `setze_khz`.
    pub fn lade(pfad: &str, dev: &Device) -> Self {
        let r = Roh::lade(pfad);
        let (_, e) = r.werte("edges");
        let edges: Vec<(usize, usize)> =
            e.as_chunks::<2>().0.iter().map(|p| (p[0] as usize, p[1] as usize)).collect();
        let h = 8; // num_heads of the checkpoint (config), head_dim 64 at width 512
        let enc = (0..edges.len())
            .map(|i| {
                (
                    Ln::neu(&r, &format!("encoders.{i}.0"), dev),
                    Lin::neu(
                        &r,
                        &format!("encoders.{i}.1.weight"),
                        Some(&format!("encoders.{i}.1.bias")),
                        dev,
                    ),
                )
            })
            .collect();
        let be = r.tensor::<2>("band_embedding", dev);
        let [nb, w] = be.dims();
        let band_emb = be.reshape([1, nb, 1, w]);
        let mut blocks = Vec::new();
        let mut i = 0;
        while r.hat(&format!("blocks.{i}.time_transformer.norm1.weight"))
            || r.hat(&format!("blocks.{i}.time_mamba.norm.weight"))
        {
            let p = format!("blocks.{i}");
            if r.hat(&format!("{p}.time_transformer.norm1.weight")) {
                let t = format!("{p}.time_transformer");
                let b = format!("{p}.band_transformer");
                blocks.push(Block::Attention(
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
                blocks.push(Block::Mamba(
                    BiMamba::neu(&r, &format!("{p}.time_mamba"), dev),
                    BiMamba::neu(&r, &format!("{p}.freq_mamba"), dev),
                ));
            }
            i += 1;
        }
        let heads = (0..edges.len())
            .map(|i| {
                let p = format!("denoise_decoder.heads.{i}");
                (
                    Ln::neu(&r, &format!("{p}.0"), dev),
                    Lin::neu(&r, &format!("{p}.1.weight"), Some(&format!("{p}.1.bias")), dev),
                    Lin::neu(&r, &format!("{p}.3.weight"), Some(&format!("{p}.3.bias")), dev),
                )
            })
            .collect();
        Netz {
            edges,
            enc,
            band_emb,
            blocks,
            dec_scale: r.tensor::<1>("decoder.scale", dev).add_scalar(1.0).unsqueeze::<4>(),
            dec_shift: r.tensor::<1>("decoder.shift", dev).unsqueeze::<4>(),
            heads,
            bound: 0.5,
            h,
            dev: dev.clone(),
            k: usize::MAX,
        }
    }

    /// Rotation tables [1, 1, F, hd/2] as model.rope_tables (computed in f32, like torch).
    fn rope(&self, f: usize, hd: usize) -> (Tensor<4>, Tensor<4>) {
        let half = hd / 2;
        let mut c = Vec::with_capacity(f * half);
        let mut s = Vec::with_capacity(f * half);
        for p in 0..f {
            for i in 0..half {
                let inv = 10000f32.powf(-(i as f32) / half as f32);
                let ang = p as f32 * inv;
                c.push(ang.cos());
                s.push(ang.sin());
            }
        }
        (
            Tensor::<4>::from_data(TensorData::new(c, [1, 1, f, half]), &self.dev),
            Tensor::<4>::from_data(TensorData::new(s, [1, 1, f, half]), &self.dev),
        )
    }

    /// Sets the band limit (0 = full band): only bands that start below `khz` are computed (as
    /// `Bandgrenze.baender` in `bandgrenze.py`). Returns the number of bands computed.
    pub fn setze_khz(&mut self, khz: u32) -> usize {
        let hz_bin = 48_000.0 / 2048.0;
        self.k = if khz == 0 {
            self.edges.len()
        } else {
            self.edges
                .iter()
                .filter(|&&(a, _)| (a as f64) * hz_bin < khz as f64 * 1000.0)
                .count()
                .max(1)
        };
        self.k
    }

    /// (bands computed, all bands), for display.
    pub fn baender(&self) -> (usize, usize) {
        (self.k.min(self.edges.len()), self.edges.len())
    }

    /// Spectrum re/im [1, bins, F] → correction re/im [1, bins, F]; `melde` receives every
    /// intermediate result. Above the band limit the correction is −spectrum, so the output is
    /// silent there; the original comes back through the mix.
    pub fn stufen(
        &self,
        s_re_voll: Tensor<3>,
        s_im_voll: Tensor<3>,
        mut melde: impl FnMut(&str, &Tensor<4>),
    ) -> (Tensor<3>, Tensor<3>) {
        let k = self.k.min(self.edges.len());
        let edges = &self.edges[..k];
        let [_, bins_voll, f] = s_re_voll.dims();
        let cut = edges[k - 1].1;
        let (s_re, s_im) =
            (s_re_voll.clone().narrow(1, 0, cut), s_im_voll.clone().narrow(1, 0, cut));
        let bins = cut;
        let comps = Tensor::stack::<4>(vec![s_re.clone(), s_im.clone()], 3).swap_dims(1, 2); // [1, F, bins, 2]
        let toks: Vec<Tensor<3>> = edges
            .iter()
            .zip(&self.enc)
            .map(|(&(a, e), (ln, lin))| {
                lin.f(ln.f(comps.clone().narrow(2, a, e - a).reshape([1, f, 2 * (e - a)])))
            })
            .collect();
        let mut x = Tensor::stack::<4>(toks, 1) + self.band_emb.clone().narrow(1, 0, k); // [1, bands, F, W]
        melde("encoder", &x);
        let [_, nb, _, w] = x.dims();
        let (cos, sin) = self.rope(f, w / self.h);
        for (i, blk) in self.blocks.iter().enumerate() {
            x = match blk {
                Block::Attention(zeit, band) => {
                    let t = zeit.f(x.reshape([nb, f, w]), &cos, &sin);
                    let b = band.f(t.reshape([1, nb, f, w]).swap_dims(1, 2).reshape([f, nb, w]));
                    b.reshape([1, f, nb, w]).swap_dims(1, 2)
                }
                Block::Mamba(zeit, band) => {
                    let t = x.reshape([nb, f, w]);
                    let t = t.clone() + zeit.f(t);
                    let b = t.reshape([1, nb, f, w]).swap_dims(1, 2).reshape([f, nb, w]);
                    let b = b.clone() + band.f(b);
                    b.reshape([1, f, nb, w]).swap_dims(1, 2)
                }
            };
            melde(&format!("block{i}"), &x);
        }
        let x = x * self.dec_scale.clone() + self.dec_shift.clone();
        let roh: Vec<Tensor<4>> = edges
            .iter()
            .zip(&self.heads)
            .enumerate()
            .map(|(i, (&(a, e), (ln, l1, l2)))| {
                let t = x.clone().narrow(1, i, 1).reshape([1, f, w]);
                l2.f(gelu(l1.f(ln.f(t)))).reshape([1, f, e - a, 4])
            })
            .collect();
        let raw = Tensor::cat(roh, 2).swap_dims(1, 2); // [1, bins, F, 4]
        melde("decoder_raw", &raw);
        let kanal = |i: usize| raw.clone().narrow(3, i, 1).reshape([1, bins, f]);
        let (md_re, md_im) = (tanh(kanal(0)).mul_scalar(2.0), tanh(kanal(1)).mul_scalar(2.0));
        let (c_re, c_im) = (tanh(kanal(2)), tanh(kanal(3)));
        let norm =
            (c_re.clone() * c_re.clone() + c_im.clone() * c_im.clone()).sqrt().clamp_min(1.0);
        let skal = (s_re.clone() * s_re.clone() + s_im.clone() * s_im.clone())
            .sqrt()
            .mul_scalar(self.bound)
            / norm;
        let re = s_re.clone() * md_re.clone() - s_im.clone() * md_im.clone() + c_re * skal.clone();
        let im = s_re * md_im + s_im * md_re + c_im * skal;
        if cut < bins_voll {
            let rest = bins_voll - cut;
            let re = Tensor::cat(vec![re, s_re_voll.narrow(1, cut, rest).neg()], 1);
            let im = Tensor::cat(vec![im, s_im_voll.narrow(1, cut, rest).neg()], 1);
            return (re, im);
        }
        (re, im)
    }

    /// Like `stufen`, without the intermediate results.
    pub fn vorwaerts(&self, s_re: Tensor<3>, s_im: Tensor<3>) -> (Tensor<3>, Tensor<3>) {
        self.stufen(s_re, s_im, |_, _| {})
    }
}

/// One window of audio → isolated audio: STFT → network → audio + iSTFT(correction), as in
/// VoiceIsolatorNetwork.forward.
pub struct Isolator {
    /// The network (band limit through `netz.setze_khz`).
    pub netz: Netz,
    /// STFT/iSTFT as in torch (n_fft 2048, hop 480).
    pub stft: stft::Stft,
    dev: Device,
}

/// Loading and isolating.
impl Isolator {
    /// Loads the network, with the full band.
    pub fn lade(gewichte: &str, dev: &Device) -> Self {
        let mut netz = Netz::lade(gewichte, dev);
        netz.setze_khz(0);
        Isolator { netz, stft: stft::Stft::neu(2048, 480), dev: dev.clone() }
    }

    /// x: mono audio at 48 kHz (one window, e.g. 84 000 samples) → isolated audio of the same
    /// length.
    pub fn isoliere(&self, x: &[f32]) -> Vec<f32> {
        let (re, im) = self.stft.vor(x);
        let (b, f) = (self.stft.bins(), self.stft.rahmen(x.len()));
        let t = |v: Vec<f32>| Tensor::<3>::from_data(TensorData::new(v, [1, b, f]), &self.dev);
        let (k_re, k_im) = self.netz.vorwaerts(t(re), t(im));
        // Pitfall: read both parts in one piece (a single flush of the fusion stream).
        let k = Tensor::cat(vec![k_re, k_im], 0)
            .into_data()
            .try_into_vec::<f32>()
            .expect("read correction");
        let (kr, ki) = k.split_at(b * f);
        let d = self.stft.zurueck(kr, ki, f, x.len());
        x.iter().zip(d).map(|(a, b)| a + b).collect()
    }
}
