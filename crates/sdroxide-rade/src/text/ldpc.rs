//! LDPC(112,56) encoder and soft-decision sum-product decoder for the RADE V2
//! text channel.
//!
//! Ported from `ldpc_code.h` (`LDPCCode<56, 56>`) in freedv-backend v2.0.0,
//! <https://github.com/freedv/freedv-backend> (BSD-2-Clause, Mooneer Salem).
//!
//! This is a deliberately *literal* port: the arithmetic is reproduced
//! operation for operation, including the places where the reference relies on
//! C's float/double promotion rules and on `std::max`'s NaN behaviour. Anything
//! that looks like it could be simplified almost certainly changes the decoder's
//! output on some input, so the odd-looking parts carry comments explaining why
//! they are the way they are.

// The index loops here are the reference's, and the index is usually the thing
// being reasoned about — a variable-node number, a bit position — rather than
// incidental. Rewriting them as iterator chains would break the line-by-line
// correspondence that makes this port auditable.
#![allow(clippy::needless_range_loop)]

use std::sync::LazyLock;

use super::hra::{self, K, N};

/// Saturation bound on every log-likelihood ratio.
const LLR_MAX: f32 = 10_000.0;
/// What the decoder made of one codeword.
pub(crate) struct Decoded {
    /// Hard decisions for all [`N`] bits. Only the first [`K`] are information.
    pub bits: [u8; N],
    /// True when every parity check was satisfied.
    pub converged: bool,
}

// ─────────────────────────── encoder ───────────────────────────

/// Systematic LDPC(112,56) encode.
///
/// `H_b` is lower-bidiagonal, so the parity bits fall out by forward
/// substitution: `p[0] = r[0]` and `p[i] = r[i] ^ p[i-1]`, where `r = H_a · s`
/// over GF(2). No matrix inversion, no generator matrix.
pub(crate) fn encode(s: &[u8; K]) -> [u8; N] {
    let mut c = [0u8; N];
    c[..K].copy_from_slice(s);
    for i in 0..K {
        // Row parity over the systematic half.
        let mut parity = 0u8;
        for col in hra::HA_COLS[i] {
            parity ^= c[col as usize] & 1;
        }
        c[K + i] = if i == 0 { parity } else { parity ^ c[K + i - 1] };
    }
    c
}

/// True when `bits` satisfies every parity check.
pub(crate) fn syndrome_ok(bits: &[u8; N]) -> bool {
    (0..K).all(|i| h_row_parity(i, bits) == 0)
}

fn h_row_parity(i: usize, bits: &[u8; N]) -> u8 {
    hra::h_row(i).fold(0u8, |acc, j| acc ^ (bits[j] & 1))
}

// ─────────────────────────── Tanner graph ───────────────────────────

struct Graph {
    /// `(check, var)` per edge, enumerated row-major as the reference does.
    edge_var: Vec<usize>,
    /// Edge indices incident on each check node.
    check_edges: Vec<Vec<usize>>,
    /// Edge indices incident on each variable node.
    var_edges: Vec<Vec<usize>>,
}

/// Built once and shared: only this immutable structure is common to every
/// decode; the per-decode messages live on the stack of [`decode`] (the
/// reference keeps them per instance, which comes to the same thing).
static GRAPH: LazyLock<Graph> = LazyLock::new(|| {
    let mut g = Graph {
        edge_var: Vec::with_capacity(279),
        check_edges: vec![Vec::new(); K],
        var_edges: vec![Vec::new(); N],
    };
    for i in 0..K {
        for j in hra::h_row(i) {
            let e = g.edge_var.len();
            g.edge_var.push(j);
            g.check_edges[i].push(e);
            g.var_edges[j].push(e);
        }
    }
    g
});

// ─────────────────────────── decoder ───────────────────────────

/// `phi(x) = ln((e^x + 1) / (e^x - 1))`, the sum-product check-node kernel,
/// written in terms of `e^-x` so it stays finite for the saturated LLRs a
/// strong signal produces. Computed in `f64` and narrowed, as the reference
/// does.
fn phi(x: f32) -> f32 {
    if x < 1e-10 {
        return LLR_MAX;
    }
    let e = (-(x as f64)).exp();
    ((1.0 + e) / (1.0 - e)).ln().min(LLR_MAX as f64) as f32
}

/// Channel LLRs for BPSK (`+a` → bit 0, `-a` → bit 1): `2·a²·s / σ²`, with each
/// symbol's amplitude taken relative to the window's mean, so a faded symbol
/// counts for less.
///
/// No signal at all (mean amplitude 0) or no usable noise estimate gives no
/// information — all zeros — rather than the NaN dividing by them would. A
/// NaN from a single symbol is likewise zeroed.
fn channel_llrs(syms: &[f32; N], amps: &[f32; N], noise_var: f32) -> [f32; N] {
    let mut out = [0.0f32; N];
    let mut mean_amp = 0.0f32;
    for k in 0..N {
        mean_amp += amps[k];
    }
    mean_amp /= N as f32;
    // `is_nan` as well as `<= 0`, so NaN lands here too.
    if mean_amp.is_nan() || mean_amp <= 0.0 || noise_var.is_nan() || noise_var <= 0.0 {
        return out;
    }
    for k in 0..N {
        let rel_amp = amps[k] / mean_amp;
        let llr = 2.0 * rel_amp * rel_amp * syms[k] / noise_var;
        out[k] = if llr.is_nan() { 0.0 } else { llr.clamp(-LLR_MAX, LLR_MAX) };
    }
    out
}

/// Soft-decision decode of one codeword, at most `max_iter` iterations.
///
/// `syms` are the received BPSK symbols in codeword order, normalised to unit
/// magnitude, with their magnitudes passed separately in `amps`; `noise_var` is
/// the AWGN variance per symbol.
pub(crate) fn decode(syms: &[f32; N], amps: &[f32; N], noise_var: f32, max_iter: usize) -> Decoded {
    let noise_var = if noise_var < 1e-10 { 1e-10 } else { noise_var };
    let llr_ch = channel_llrs(syms, amps, noise_var);

    let mut out = Decoded { bits: [0u8; N], converged: false };
    // A window with no information at all would decide every bit 0 — the
    // all-zero codeword, which passes every parity check. Not a decode.
    if llr_ch.iter().all(|&l| l == 0.0) {
        return out;
    }

    let g = &*GRAPH;
    let n_edges = g.edge_var.len();
    // Variable-to-check and check-to-variable messages, one per edge.
    let mut m_vc: Vec<f32> = g.edge_var.iter().map(|&j| llr_ch[j]).collect();
    let mut m_cv: Vec<f32> = vec![0.0; n_edges];
    let mut phi_v = [0.0f32; N];

    for _ in 0..max_iter {
        // Check → variable: r(i→j) = ∏sign(q) · phi(Σ phi(|q|)), both excluding
        // the edge being written. phi(|q|) is cached per edge, as the
        // reference does, so the sum and the exclusion use the same values.
        for i in 0..K {
            let ce = &g.check_edges[i];
            let mut sign = 1.0f32;
            let mut sum = 0.0f32;
            for (k, &e) in ce.iter().enumerate() {
                let v = m_vc[e];
                sign *= if v >= 0.0 { 1.0 } else { -1.0 };
                phi_v[k] = phi(v.abs()).max(0.0);
                sum += phi_v[k];
            }
            for (k, &e) in ce.iter().enumerate() {
                let v = m_vc[e];
                // Dividing this edge out of the product: its own sign multiplied
                // back in cancels it, since every sign is ±1.
                let inv_sign = if v >= 0.0 { 1.0 } else { -1.0 };
                m_cv[e] = (inv_sign * sign * phi(sum - phi_v[k]).max(0.0)).clamp(-LLR_MAX, LLR_MAX);
            }
        }

        // Variable → check: q(j→i) = λ_j + Σ r, excluding the edge written.
        for j in 0..N {
            let ve = &g.var_edges[j];
            let mut total = llr_ch[j];
            for &e in ve {
                total += m_cv[e];
            }
            for &e in ve {
                m_vc[e] = (total - m_cv[e]).clamp(-LLR_MAX, LLR_MAX);
            }
        }

        // Posterior, hard decision, syndrome check.
        for j in 0..N {
            let mut l = llr_ch[j];
            for &e in &g.var_edges[j] {
                l += m_cv[e];
            }
            out.bits[j] = u8::from(l < 0.0);
        }
        if syndrome_ok(&out.bits) {
            out.converged = true;
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift64* — deterministic, so a failure is always reproducible.
    struct Rng(u64);
    impl Rng {
        fn next_u64(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x >> 12;
            x ^= x << 25;
            x ^= x >> 27;
            self.0 = x;
            x.wrapping_mul(0x2545_F491_4F6C_DD1D)
        }
        fn bit(&mut self) -> u8 {
            (self.next_u64() >> 33) as u8 & 1
        }
    }

    fn random_info(rng: &mut Rng) -> [u8; K] {
        let mut s = [0u8; K];
        for b in &mut s {
            *b = rng.bit();
        }
        s
    }

    #[test]
    fn encode_gives_a_zero_syndrome() {
        let mut rng = Rng(0x1234_5678_9abc_def0);
        for _ in 0..1000 {
            let s = random_info(&mut rng);
            let c = encode(&s);
            assert!(syndrome_ok(&c), "H · c != 0 for {s:?}");
        }
    }

    #[test]
    fn encode_is_systematic() {
        let mut rng = Rng(99);
        for _ in 0..50 {
            let s = random_info(&mut rng);
            assert_eq!(encode(&s)[..K], s[..]);
        }
    }

    /// Ideal (noiseless) BPSK symbols for a codeword: bit 0 → +1, bit 1 → −1.
    fn modulate(c: &[u8; N]) -> [f32; N] {
        let mut syms = [0.0f32; N];
        for (s, &b) in syms.iter_mut().zip(c) {
            *s = if b == 0 { 1.0 } else { -1.0 };
        }
        syms
    }

    #[test]
    fn noiseless_decode_is_exact() {
        let mut rng = Rng(0xdead_beef);
        for _ in 0..100 {
            let s = random_info(&mut rng);
            let c = encode(&s);
            let d = decode(&modulate(&c), &[1.0; N], 1e-6, 10);
            assert!(d.converged, "clean symbols must converge");
            assert_eq!(d.bits, c, "clean symbols must decode exactly");
        }
    }

    #[test]
    fn a_single_bit_error_is_corrected() {
        let mut rng = Rng(4242);
        for k in 0..N {
            let s = random_info(&mut rng);
            let c = encode(&s);
            let mut syms = modulate(&c);
            syms[k] = -syms[k];
            let d = decode(&syms, &[1.0; N], 0.25, 10);
            assert!(d.converged && d.bits == c, "bit {k} not recovered");
        }
    }

    #[test]
    fn no_information_is_not_a_decode() {
        let d = decode(&[0.0; N], &[0.0; N], 1.0, 10);
        assert!(!d.converged, "an empty window must not decode as the all-zero codeword");
    }

    #[test]
    fn phi_stays_finite_on_saturated_llrs() {
        assert_eq!(phi(LLR_MAX), 0.0);
        assert_eq!(phi(0.0), LLR_MAX, "phi(0) saturates");
        assert!(phi(1.0).is_finite() && phi(1.0) > 0.0);
    }
}
