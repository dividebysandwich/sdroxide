// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Hans-Dieter Zucht. Redistributions must keep this notice and the NOTICE file (author and sources).
//! Selective scan (Mamba) as a dedicated CubeCL kernel: written once in Rust, CubeCL translates it
//! to MSL (Metal, Mac), SPIR-V (Vulkan, Windows/Linux), WGSL (wgpu) or CUDA.
//!
//! Purpose:  HDZ 2026-11-23: "du müsstest dann die ML-Library auf drei Plattformen selber
//!           portieren" (you would then have to port the ML library to three platforms yourself);
//!           Inworld has one kernel per platform for this (Metal, Triton). Measured in Burn: the
//!           scan as a loop of tensor operations takes ≈ 690 ms per window, and the block form
//!           just as long (fusion does not merge the steps), hence a kernel of our own.
//! Approach: One thread per (batch, channel); it carries its state h[N] (N = 16) through all L
//!           frames: h ← e^{Δ·a}·h + Δ·u·b,  y = Σ_n c·h + D·u,  y ·= silu(z). Neighbouring
//!           threads read neighbouring channels (u, Δ, z, y contiguous); b and c are the same for
//!           all channels of a frame.
//! Means:    `#[backend_extension(Cube, Fusion)]` hooks the operation into Burn's dispatch (the
//!           device picks the runtime), `#[cube(launch)]` generates the kernel. The inputs are made
//!           contiguous first.
//! Ensures:  The same computation as scan.selective_scan_reference (Inworld), with the sums in the
//!           same order.
//! Expects:  u, Δ, z [B, L, C]; a [C, N]; b, c [B, L, N]; D [C]; all f32.
//! State:    For the realtime model, `scan_kern_zustand` is the same kernel with the initial state
//!           h0 as an input and the final state hT as an output (one tensor [B, L + N, C]: rows
//!           0..L = y, L..L+N = hT). The offline kernel `scan_kern` is left unchanged, so the
//!           offline path stays bit-identical (gold tests).
//! Tags:     voice-isolator, cubecl, mamba, kernel

use burn::backend::TensorMetadata;
use burn::backend::{backend_extension, tensor::FloatTensor, Backend, Dispatch};
use burn::Tensor as BTensor; // Pitfall: cubecl::prelude brings its own Tensor
use burn_cubecl::kernel::into_contiguous;
use burn_cubecl::ops::numeric::empty_device_dtype;
use burn_cubecl::CubeBackend;
use cubecl::prelude::*;
use cubecl::{calculate_cube_count_elemwise, CubeDim};

/// Kernel: one thread per (batch, channel), state h[n] in registers, a loop over all frames; n is
/// fixed at compile time (16).
#[cube(launch)]
fn scan_kern(
    u: &Tensor<f32>,
    delta: &Tensor<f32>,
    a: &Tensor<f32>,
    b: &Tensor<f32>,
    c: &Tensor<f32>,
    d: &Tensor<f32>,
    z: &Tensor<f32>,
    y: &mut Tensor<f32>,
    #[comptime] n: usize,
) {
    let bs = u.shape(0);
    let l = u.shape(1);
    let ch = u.shape(2);
    let idx = ABSOLUTE_POS;
    if idx >= bs * ch {
        terminate!();
    }
    let bi = idx / ch;
    let ci = idx % ch;
    let mut h = Array::<f32>::new(n);
    #[unroll]
    for k in 0..n {
        h[k] = 0.0;
    }
    let dk = d[ci];
    for t in 0..l {
        let off = (bi * l + t) * ch + ci;
        let boff = (bi * l + t) * n;
        let dt = delta[off];
        let uu = u[off];
        let du = dt * uu;
        let mut acc = 0.0;
        #[unroll]
        for k in 0..n {
            let hk = f32::exp(dt * a[ci * n + k]) * h[k] + du * b[boff + k];
            h[k] = hk;
            acc += hk * c[boff + k];
        }
        let zz = z[off];
        y[off] = (acc + uu * dk) * (zz / (1.0 + f32::exp(-zz)));
    }
}

/// Kernel with state (realtime model): like `scan_kern`, but h starts at h0 [B, N, C] instead of 0,
/// and after the last frame h is written behind the output as hT: out [B, L + N, C], rows
/// 0..L = y, rows L..L+N = hT.
/// Why: one output instead of two, because `#[fusion(dtype, shape)]` describes exactly one tensor;
/// layout [N, C] instead of Inworld's [C, N], so that neighbouring threads (channels) read and write
/// neighbouring addresses.
#[cube(launch)]
fn scan_kern_zustand(
    u: &Tensor<f32>,
    delta: &Tensor<f32>,
    a: &Tensor<f32>,
    b: &Tensor<f32>,
    c: &Tensor<f32>,
    d: &Tensor<f32>,
    z: &Tensor<f32>,
    h0: &Tensor<f32>,
    out: &mut Tensor<f32>,
    #[comptime] n: usize,
) {
    let bs = u.shape(0);
    let l = u.shape(1);
    let ch = u.shape(2);
    let idx = ABSOLUTE_POS;
    if idx >= bs * ch {
        terminate!();
    }
    let bi = idx / ch;
    let ci = idx % ch;
    let lo = l + n; // rows per batch in the output
    let mut h = Array::<f32>::new(n);
    #[unroll]
    for k in 0..n {
        h[k] = h0[(bi * n + k) * ch + ci];
    }
    let dk = d[ci];
    for t in 0..l {
        let off = (bi * l + t) * ch + ci;
        let boff = (bi * l + t) * n;
        let dt = delta[off];
        let uu = u[off];
        let du = dt * uu;
        let mut acc = 0.0;
        #[unroll]
        for k in 0..n {
            let hk = f32::exp(dt * a[ci * n + k]) * h[k] + du * b[boff + k];
            h[k] = hk;
            acc += hk * c[boff + k];
        }
        let zz = z[off];
        out[(bi * lo + t) * ch + ci] = (acc + uu * dk) * (zz / (1.0 + f32::exp(-zz)));
    }
    #[unroll]
    for k in 0..n {
        out[(bi * lo + l + k) * ch + ci] = h[k];
    }
}

/// Burn extension: the scan as one operation, on every CubeCL device, also behind Burn's fusion.
#[backend_extension(Cube, Fusion)]
pub trait ScanOps: Backend {
    #[fusion(dtype = u, shape = u)]
    /// Scan over all frames: u, Δ, z [B, L, C]; a [C, N]; b, c [B, L, N]; D [C] → y [B, L, C].
    fn selective_scan(
        u: FloatTensor<Self>,
        delta: FloatTensor<Self>,
        a: FloatTensor<Self>,
        b: FloatTensor<Self>,
        c: FloatTensor<Self>,
        d: FloatTensor<Self>,
        z: FloatTensor<Self>,
    ) -> FloatTensor<Self>;

    #[fusion(dtype = u, shape = {
        let mut s = u.clone();
        s[1] += h0[1];
        s
    })]
    /// Scan with state (realtime model): like `selective_scan`, plus h0 [B, N, C] →
    /// [B, L + N, C] (y, then hT).
    fn selective_scan_zustand(
        u: FloatTensor<Self>,
        delta: FloatTensor<Self>,
        a: FloatTensor<Self>,
        b: FloatTensor<Self>,
        c: FloatTensor<Self>,
        d: FloatTensor<Self>,
        z: FloatTensor<Self>,
        h0: FloatTensor<Self>,
    ) -> FloatTensor<Self>;
}

/// Implementation for every CubeCL device (Metal, Vulkan, CUDA, wgpu).
impl ScanOps for CubeBackend {
    /// Launches the kernel: make the inputs contiguous, allocate the output like u, B·C threads.
    fn selective_scan(
        u: FloatTensor<Self>,
        delta: FloatTensor<Self>,
        a: FloatTensor<Self>,
        b: FloatTensor<Self>,
        c: FloatTensor<Self>,
        d: FloatTensor<Self>,
        z: FloatTensor<Self>,
    ) -> FloatTensor<Self> {
        let [u, delta, a, b, c, d, z] = [u, delta, a, b, c, d, z].map(into_contiguous);
        let shape = u.shape();
        let (bs, ch) = (shape[0], shape[2]);
        let n = a.shape()[1];
        let out = empty_device_dtype(u.client.clone(), u.device.clone(), shape, u.dtype);
        let units = bs * ch;
        let cube_dim = CubeDim::new(&u.client, units);
        let cube_count = calculate_cube_count_elemwise(&u.client, units, cube_dim);
        scan_kern::launch(
            &out.client,
            cube_count,
            cube_dim,
            u.into_tensor_arg(),
            delta.into_tensor_arg(),
            a.into_tensor_arg(),
            b.into_tensor_arg(),
            c.into_tensor_arg(),
            d.into_tensor_arg(),
            z.into_tensor_arg(),
            out.clone().into_tensor_arg(),
            n,
        );
        out
    }

    /// Launches the kernel with state: inputs contiguous, output [B, L + N, C], B·C threads.
    fn selective_scan_zustand(
        u: FloatTensor<Self>,
        delta: FloatTensor<Self>,
        a: FloatTensor<Self>,
        b: FloatTensor<Self>,
        c: FloatTensor<Self>,
        d: FloatTensor<Self>,
        z: FloatTensor<Self>,
        h0: FloatTensor<Self>,
    ) -> FloatTensor<Self> {
        let [u, delta, a, b, c, d, z, h0] = [u, delta, a, b, c, d, z, h0].map(into_contiguous);
        let mut shape = u.shape();
        let (bs, ch) = (shape[0], shape[2]);
        let n = a.shape()[1];
        shape[1] += n;
        let out = empty_device_dtype(u.client.clone(), u.device.clone(), shape, u.dtype);
        let units = bs * ch;
        let cube_dim = CubeDim::new(&u.client, units);
        let cube_count = calculate_cube_count_elemwise(&u.client, units, cube_dim);
        scan_kern_zustand::launch(
            &out.client,
            cube_count,
            cube_dim,
            u.into_tensor_arg(),
            delta.into_tensor_arg(),
            a.into_tensor_arg(),
            b.into_tensor_arg(),
            c.into_tensor_arg(),
            d.into_tensor_arg(),
            z.into_tensor_arg(),
            h0.into_tensor_arg(),
            out.clone().into_tensor_arg(),
            n,
        );
        out
    }
}

/// Scan on Burn tensors: u, Δ, z [B, L, C]; a [C, N]; b, c [B, L, N]; D [C] → y [B, L, C].
pub fn scan_kernel(
    u: BTensor<3>,
    delta: BTensor<3>,
    a: BTensor<2>,
    b: BTensor<3>,
    c: BTensor<3>,
    d: BTensor<1>,
    z: BTensor<3>,
) -> BTensor<3> {
    BTensor::from_dispatch(<Dispatch as ScanOps>::selective_scan(
        u.into_dispatch(),
        delta.into_dispatch(),
        a.into_dispatch(),
        b.into_dispatch(),
        c.into_dispatch(),
        d.into_dispatch(),
        z.into_dispatch(),
    ))
}

/// Scan with state (realtime model): u, Δ, z [B, L, C]; a [C, N]; b, c [B, L, N]; D [C];
/// h0 [B, N, C] → (y [B, L, C], hT [B, N, C]).
pub fn scan_kernel_zustand(
    u: BTensor<3>,
    delta: BTensor<3>,
    a: BTensor<2>,
    b: BTensor<3>,
    c: BTensor<3>,
    d: BTensor<1>,
    z: BTensor<3>,
    h0: BTensor<3>,
) -> (BTensor<3>, BTensor<3>) {
    let [_, l, _] = u.dims();
    let n = h0.dims()[1];
    let out: BTensor<3> = BTensor::from_dispatch(<Dispatch as ScanOps>::selective_scan_zustand(
        u.into_dispatch(),
        delta.into_dispatch(),
        a.into_dispatch(),
        b.into_dispatch(),
        c.into_dispatch(),
        d.into_dispatch(),
        z.into_dispatch(),
        h0.into_dispatch(),
    ));
    (out.clone().narrow(1, 0, l), out.narrow(1, l, n))
}
