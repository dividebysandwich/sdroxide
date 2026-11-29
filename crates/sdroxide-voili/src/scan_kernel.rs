// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Hans-Dieter Zucht. Redistributions must keep this notice and the NOTICE file (author and sources).
//! Selektiver Scan (Mamba) als eigener CubeCL-Kernel: einmal in Rust geschrieben, CubeCL übersetzt ihn nach
//! MSL (Metal, Mac), SPIR-V (Vulkan, Windows/Linux), WGSL (wgpu) oder CUDA.
//!
//! Ends:   HDZ 2026-11-23: „du müsstest dann die ML-Library auf drei Plattformen selber portieren“ — Inworld hat dafür
//!         je Plattform einen Kernel (Metal, Triton). Gemessen in Burn: Scan als Schleife aus Tensor-Operationen
//!         ≈ 690 ms je Fenster, als Blockform ebenso (Fusion verschmilzt die Schritte nicht) → eigener Kernel.
//! Ways:   Ein Thread je (Batch, Kanal); er trägt seinen Zustand h[N] (N = 16) durch alle L Rahmen:
//!         h ← e^{Δ·a}·h + Δ·u·b,  y = Σ_n c·h + D·u,  y ·= silu(z). Benachbarte Threads lesen benachbarte Kanäle
//!         (u, Δ, z, y zusammenhängend), b und c sind je Rahmen für alle Kanäle dieselben.
//! Means:  `#[backend_extension(Cube, Fusion)]` hängt die Operation in Burns Dispatch (Gerät wählt die Laufzeit),
//!         `#[cube(launch)]` erzeugt den Kernel. Eingänge werden vorher zusammenhängend gemacht.
//! Ensures: gleiche Rechnung wie scan.selective_scan_reference (Inworld), Reihenfolge der Summen wie dort.
//! Expects: u, Δ, z [B, L, C]; a [C, N]; b, c [B, L, N]; D [C]; alles f32.
//! Zustand (V21, Echtzeitmodell): `scan_kern_zustand` ist derselbe Kernel mit Anfangszustand h0 als Eingang und
//!         Endzustand hT als Ausgang (ein Tensor [B, L + N, C]: Zeilen 0..L = y, L..L+N = hT). Der Offline-Kernel
//!         `scan_kern` bleibt unverändert, damit der Offline-Weg bitgleich bleibt (Goldtests).
//! Tags:   voice-isolator, cubecl, mamba, kernel

use burn::backend::TensorMetadata;
use burn::backend::{backend_extension, tensor::FloatTensor, Backend, Dispatch};
use burn::Tensor as BTensor; // Pitfall: cubecl::prelude bringt ein eigenes Tensor mit
use burn_cubecl::kernel::into_contiguous;
use burn_cubecl::ops::numeric::empty_device_dtype;
use burn_cubecl::CubeBackend;
use cubecl::prelude::*;
use cubecl::{calculate_cube_count_elemwise, CubeDim};

/// Kernel: ein Thread je (Batch, Kanal), Zustand h[n] im Register, Schleife über alle Rahmen; n zur Übersetzungszeit fest (16).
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

/// Kernel mit Zustand (V21): wie `scan_kern`, aber h startet bei h0 [B, N, C] statt 0, und nach dem letzten Rahmen
/// wird h als hT hinter die Ausgabe geschrieben: out [B, L + N, C], Zeilen 0..L = y, Zeilen L..L+N = hT.
/// Why: ein Ausgang statt zwei, weil `#[fusion(dtype, shape)]` genau einen Tensor beschreibt; Lage [N, C] statt
/// Inworlds [C, N], damit benachbarte Threads (Kanäle) benachbart lesen und schreiben.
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
    let lo = l + n; // Zeilen je Batch im Ausgang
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

/// Burn-Erweiterung: der Scan als eine Operation, auf jedem CubeCL-Gerät, auch hinter Burns Fusion.
#[backend_extension(Cube, Fusion)]
pub trait ScanOps: Backend {
    #[fusion(dtype = u, shape = u)]
    /// Scan über alle Rahmen: u, Δ, z [B, L, C]; a [C, N]; b, c [B, L, N]; D [C] → y [B, L, C].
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
    /// Scan mit Zustand (V21): wie `selective_scan`, dazu h0 [B, N, C] → [B, L + N, C] (y, dann hT).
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

/// Umsetzung für jedes CubeCL-Gerät (Metal, Vulkan, CUDA, wgpu).
impl ScanOps for CubeBackend {
    /// Startet den Kernel: Eingänge zusammenhängend machen, Ausgang wie u anlegen, B·C Threads.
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

    /// Startet den Zustands-Kernel: Eingänge zusammenhängend, Ausgang [B, L + N, C], B·C Threads.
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

/// Scan auf Burn-Tensoren: u, Δ, z [B, L, C]; a [C, N]; b, c [B, L, N]; D [C] → y [B, L, C].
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

/// Scan mit Zustand (V21): u, Δ, z [B, L, C]; a [C, N]; b, c [B, L, N]; D [C]; h0 [B, N, C] → (y [B, L, C], hT [B, N, C]).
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
