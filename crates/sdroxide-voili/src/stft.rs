// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Hans-Dieter Zucht. Redistributions must keep this notice and the NOTICE file (author and sources).
//! STFT and iSTFT exactly like `torch.stft` / `torch.istft` in the Voice Isolator (n_fft 2048,
//! hop 480, periodic Hann, center = true with reflected edges, one-sided, unnormalised), so that
//! the network sees the same spectra as in PyTorch.
//!
//! Approach: vor(): edges of n_fft/2 reflected (torch "reflect"; zeros when the signal is too
//!           short, as in model.stft), per frame window · rFFT → re/im in the layout
//!           [bins, frames]. zurueck(): per frame irFFT / n_fft · window, overlap-add, divide by
//!           Σ window², cut off the edges, length as requested (torch.istft with length).
//! Means:    realfft (rustfft), f32.
//! Pitfall:  Set the imaginary parts of the DC and Nyquist bins to 0 before the irFFT (torch
//!           ignores them, realfft rejects them).
//! Tags:     voice-isolator, dsp

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

/// Prepared FFTs and Hann window for one window size.
pub struct Stft {
    /// Window size n_fft in samples (2048).
    pub n: usize,
    /// Hop in samples (480 = 10 ms at 48 kHz).
    pub hop: usize,
    win: Vec<f32>,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
}

/// Preparation, sizes, forward and inverse transform.
impl Stft {
    /// Plans the rFFT/irFFT and computes the periodic Hann window (in f64, stored as f32).
    pub fn neu(n: usize, hop: usize) -> Self {
        let mut p = RealFftPlanner::<f32>::new();
        let win = (0..n)
            .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()) as f32)
            .collect();
        Stft { n, hop, win, fwd: p.plan_fft_forward(n), inv: p.plan_fft_inverse(n) }
    }

    /// Number of bins of the one-sided spectrum: n/2 + 1 (1025).
    pub fn bins(&self) -> usize {
        self.n / 2 + 1
    }

    /// Number of frames for `len` samples with edges (center = true): 1 + len/hop.
    pub fn rahmen(&self, len: usize) -> usize {
        1 + len / self.hop
    }

    /// Signal → (re, im), each [bins, frames], rows = bins.
    pub fn vor(&self, x: &[f32]) -> (Vec<f32>, Vec<f32>) {
        let (n, h) = (self.n, self.n / 2);
        let len = x.len();
        let reflect = len > h;
        let mut pad = vec![0f32; len + 2 * h];
        pad[h..h + len].copy_from_slice(x);
        if reflect {
            for i in 0..h {
                pad[i] = x[h - i];
                pad[h + len + i] = x[len - 2 - i];
            }
        }
        let f = self.rahmen(len);
        let b = self.bins();
        let (mut re, mut im) = (vec![0f32; b * f], vec![0f32; b * f]);
        let mut buf = self.fwd.make_input_vec();
        let mut spec = self.fwd.make_output_vec();
        for t in 0..f {
            let s = t * self.hop;
            for i in 0..n {
                buf[i] = pad[s + i] * self.win[i];
            }
            self.fwd.process(&mut buf, &mut spec).expect("rfft");
            for k in 0..b {
                re[k * f + t] = spec[k].re;
                im[k * f + t] = spec[k].im;
            }
        }
        (re, im)
    }

    /// (re, im), each [bins, frames] → signal of length `len`.
    pub fn zurueck(&self, re: &[f32], im: &[f32], frames: usize, len: usize) -> Vec<f32> {
        let (n, h, b) = (self.n, self.n / 2, self.bins());
        let total = n + self.hop * (frames - 1);
        let (mut ola, mut wsum) = (vec![0f32; total], vec![0f32; total]);
        let mut spec = self.inv.make_input_vec();
        let mut buf = self.inv.make_output_vec();
        let norm = 1.0 / n as f32;
        for t in 0..frames {
            for k in 0..b {
                spec[k] =
                    realfft::num_complex::Complex::new(re[k * frames + t], im[k * frames + t]);
            }
            spec[0].im = 0.0;
            spec[b - 1].im = 0.0;
            self.inv.process(&mut spec, &mut buf).expect("irfft");
            let s = t * self.hop;
            for i in 0..n {
                ola[s + i] += buf[i] * norm * self.win[i];
                wsum[s + i] += self.win[i] * self.win[i];
            }
        }
        (0..len)
            .map(|i| {
                let j = h + i;
                if j < total && wsum[j] > 1e-11 {
                    ola[j] / wsum[j]
                } else {
                    0.0
                }
            })
            .collect()
    }
}
