// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Hans-Dieter Zucht. Redistributions must keep this notice and the NOTICE file (author and sources).
//! STFT und iSTFT genau wie `torch.stft` / `torch.istft` im Voice Isolator (n_fft 2048, hop 480, periodisches Hann,
//! center = true mit Spiegelrand, einseitig, unnormiert), damit das Netz dieselben Spektren sieht wie in PyTorch.
//!
//! Ways:  vor(): Rand n_fft/2 gespiegelt (torch „reflect“; bei zu kurzem Signal Nullen wie model.stft), je Rahmen
//!        Fenster · rFFT → re/im in der Lage [bins, frames]. zurueck(): je Rahmen irFFT / n_fft · Fenster, Überlagern,
//!        durch Σ Fenster² teilen, Rand abschneiden, Länge wie verlangt (torch.istft mit length).
//! Means: realfft (rustfft), f32.
//! Pitfall: Imaginärteile von Gleichanteil und Nyquist-Bin vor der irFFT auf 0 setzen (torch ignoriert sie, realfft
//!        lehnt sie ab).
//! Tags:  voice-isolator, dsp

use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

/// Vorbereitete FFTs und Hann-Fenster für eine Fenstergröße.
pub struct Stft {
    /// Fenstergröße n_fft in Samples (2048).
    pub n: usize,
    /// Vorschub in Samples (480 = 10 ms bei 48 kHz).
    pub hop: usize,
    win: Vec<f32>,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
}

/// Vorbereiten, Maße, Hin- und Rückweg.
impl Stft {
    /// Plant rFFT/irFFT und rechnet das periodische Hann-Fenster (in f64, gespeichert f32).
    pub fn neu(n: usize, hop: usize) -> Self {
        let mut p = RealFftPlanner::<f32>::new();
        let win = (0..n)
            .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()) as f32)
            .collect();
        Stft { n, hop, win, fwd: p.plan_fft_forward(n), inv: p.plan_fft_inverse(n) }
    }

    /// Zahl der Bins des einseitigen Spektrums: n/2 + 1 (1025).
    pub fn bins(&self) -> usize {
        self.n / 2 + 1
    }

    /// Zahl der Rahmen für `len` Samples mit Rand (center = true): 1 + len/hop.
    pub fn rahmen(&self, len: usize) -> usize {
        1 + len / self.hop
    }

    /// Signal → (re, im) je [bins, frames], Zeilen = Bins.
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

    /// (re, im) je [bins, frames] → Signal der Länge `len`.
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
