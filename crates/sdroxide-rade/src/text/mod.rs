//! The RADE V2 text channel: a station's callsign, streamed one BPSK symbol per
//! 40 ms modem frame for as long as the station transmits.
//!
//! This is the *only* way one FreeDV station identifies another on the air, and
//! it is what FreeDV Reporter `rx_report`s are built from — so it has to be
//! bit-exact with FreeDV GUI or it is worthless. Ported from `rade_text.cpp` in
//! freedv-backend v2.0.0, <https://github.com/freedv/freedv-backend>
//! (BSD-2-Clause, Mooneer Salem), which FreeDV GUI 3.0 uses:
//!
//! ```text
//! callsign ─► 38-symbol OTA alphabet (≤32 chars) ─► blocks of 8 characters
//! block    ─► [CRC-8 | last | index:2 | base-38 chars:42 | 0:3] = 56 info bits
//!          ─► LDPC(112,56) ─► ×37 interleaver ─► BPSK, bit 0 = +1, bit 1 = −1
//! ```
//!
//! The transmitter cycles its one to four blocks back to back with no framing
//! between them, so a 112-symbol window aligned to a block boundary appears
//! once every 112 symbols (4.48 s). The receiver ([`TextRx`]) therefore tries
//! to decode on every symbol, sweeps the rotations of its first full window so
//! it need not wait a whole cycle for alignment, combines repeated copies of
//! the cycle to decode below the SNR one copy needs, and follows a symbol the
//! demodulator inserted or dropped without losing sync. A message is
//! delivered once per pass through the transmitter's cycle.

// Bit positions are the subject of the packing loops below, not an incidental
// way of walking an array, and they mirror the reference's arithmetic exactly.
#![allow(clippy::needless_range_loop)]

mod hra;
mod ldpc;

use hra::{K, N};

/// Characters one block carries.
pub const CHARS_PER_BLOCK: usize = 8;
/// Blocks a message can span (the 2-bit block index).
pub const MAX_BLOCKS: usize = 4;
/// Longest text the channel carries; anything beyond is dropped.
pub const MAX_CHARS: usize = CHARS_PER_BLOCK * MAX_BLOCKS;
/// Symbols — modem frames — per block: one LDPC(112,56) codeword.
pub const SYMBOLS_PER_BLOCK: usize = N;

/// 0 = NUL (padding/terminator), 1–10 = '0'–'9', 11–36 = 'A'–'Z', 37 = '/'.
const ALPHABET: u64 = 38;

// 56-bit payload layout.
const CRC_BITS: usize = 8;
const LAST_BLOCK_BIT: usize = CRC_BITS;
const BLOCK_INDEX_BIT: usize = LAST_BLOCK_BIT + 1;
const BLOCK_INDEX_BITS: usize = 2;
const CHARS_BIT: usize = BLOCK_INDEX_BIT + BLOCK_INDEX_BITS;
/// ceil(log2(38^8)).
const PACKED_CHAR_BITS: usize = 42;
const _: () = assert!(CHARS_BIT + PACKED_CHAR_BITS <= K);

/// Interleaver stride. `(37 · i) mod 112` is a bijection because 37 is coprime
/// with 112, and it spreads adjacent codeword bits far apart so a fade takes
/// out scattered bits rather than a run of them.
const INTERLEAVE_STRIDE: usize = 37;

/// A decode is only accepted if belief propagation converges within this many
/// iterations — a second filter, besides the CRC, against the many misaligned
/// windows the receiver tries.
const MAX_CONFIDENT_ITERATIONS: usize = 10;

/// Rotations of the first full window tried per received symbol while a sweep
/// runs: a full sweep takes 14 frames (~560 ms) instead of a whole cycle.
const ROTATIONS_PER_CALL: usize = 8;

// Receive combining: the accumulator for a cycle of b blocks holds every copy
// heard so far, each older one weighted down by DECAY per repetition.
const COMBINE_DECAY: f32 = 0.7;
const COMBINE_MAX_PERIOD: usize = N * MAX_BLOCKS;
const COMBINE_MIN_COPIES: usize = 2;
const COMBINE_CONFIRM_WINDOW: i64 = 2 * COMBINE_MAX_PERIOD as i64;

// Slip tracking (see `TextRx::track_slip`).
const SLIP_MAX: usize = 2;
const SLIP_ALPHA: f32 = 1.0 / 32.0;
const SLIP_RATIO: f32 = 0.4;
const SLIP_LOCK: f32 = 0.6;
const SLIP_UNLOCK: f32 = 0.1;
const SLIP_HOLDOFF: i32 = 64;

// ─────────────────────────── alphabet and packing ───────────────────────────

/// Map text to OTA values, dropping anything outside the alphabet, up to
/// [`MAX_CHARS`] values. Lower case is folded to upper. Unlike the V1 channel
/// the limit is on what is *written*, so dropped characters do not shorten the
/// result. The reference walks bytes and stops at NUL; a multi-byte character
/// cannot be represented anyway, so skipping it is the same outcome.
fn to_ota(text: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(MAX_CHARS);
    for c in text.chars() {
        if out.len() == MAX_CHARS || c == '\0' {
            break;
        }
        let v = match c.to_ascii_uppercase() {
            c @ '0'..='9' => c as u8 - b'0' + 1,
            c @ 'A'..='Z' => c as u8 - b'A' + 11,
            '/' => 37,
            _ => continue,
        };
        out.push(v);
    }
    out
}

/// Map OTA values back to text, stopping at the first NUL.
fn from_ota(vals: &[u8]) -> String {
    let mut out = String::with_capacity(vals.len());
    for &v in vals {
        match v {
            0 => break,
            1..=10 => out.push((b'0' + v - 1) as char),
            11..=36 => out.push((b'A' + v - 11) as char),
            37 => out.push('/'),
            _ => {}
        }
    }
    out
}

/// Eight OTA values as one base-38 integer: 42 bits instead of 48.
fn pack_base38(chars: &[u8; CHARS_PER_BLOCK]) -> u64 {
    chars.iter().fold(0u64, |acc, &c| acc * ALPHABET + u64::from(c))
}

/// Inverse of [`pack_base38`], well-defined for any value: every digit comes
/// out of a modulo, so a corrupted (but CRC-accepted) value stays in range.
fn unpack_base38(mut acc: u64) -> [u8; CHARS_PER_BLOCK] {
    let mut chars = [0u8; CHARS_PER_BLOCK];
    for c in chars.iter_mut().rev() {
        *c = (acc % ALPHABET) as u8;
        acc /= ALPHABET;
    }
    chars
}

fn set_bits(bits: &mut [u8], start: usize, n: usize, value: u64) {
    for i in 0..n {
        bits[start + i] = ((value >> i) & 1) as u8;
    }
}

fn get_bits(bits: &[u8], start: usize, n: usize) -> u64 {
    (0..n).fold(0u64, |v, i| v | (u64::from(bits[start + i] & 1) << i))
}

/// CRC-8 (polynomial 0x1D, initial 0, MSB first) over the framing byte
/// (`index | last << 2`) and the eight character values. The buffer has a fixed
/// length — block 0 that is not the last is a legitimate all-zero framing byte,
/// so unlike the V1 CRC nothing stops at a zero.
fn block_crc(chars: &[u8; CHARS_PER_BLOCK], index: u8, last: bool) -> u8 {
    let mut crc: u8 = 0;
    let framing = index | if last { 0x4 } else { 0 };
    for &b in std::iter::once(&framing).chain(chars) {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x1D } else { crc << 1 };
        }
    }
    crc
}

/// One decoded, CRC-valid block.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Block {
    index: u8,
    last: bool,
    chars: [u8; CHARS_PER_BLOCK],
}

// ─────────────────────────── transmitter ───────────────────────────

/// The transmit side: the encoded blocks of one message and the cursor that
/// streams them, one symbol per modem frame, round and round.
#[derive(Debug, Clone)]
pub struct TextTx {
    /// Interleaved codeword bits per block.
    blocks: [[u8; N]; MAX_BLOCKS],
    n_blocks: usize,
    block: usize,
    symbol: usize,
}

impl Default for TextTx {
    fn default() -> Self {
        TextTx::new("")
    }
}

impl TextTx {
    pub fn new(text: &str) -> Self {
        let mut tx = TextTx { blocks: [[0; N]; MAX_BLOCKS], n_blocks: 1, block: 0, symbol: 0 };
        tx.set(text);
        tx
    }

    /// Encode `text` and restart the stream at the first symbol of block 0, so
    /// a new message never goes out mixed with the old one.
    pub fn set(&mut self, text: &str) {
        let ota = to_ota(text);
        let n_blocks = ota.len().div_ceil(CHARS_PER_BLOCK).clamp(1, MAX_BLOCKS);
        let mut blocks = [[0u8; N]; MAX_BLOCKS];
        for (b, out) in blocks.iter_mut().enumerate().take(n_blocks) {
            let mut chars = [0u8; CHARS_PER_BLOCK];
            for (i, c) in chars.iter_mut().enumerate() {
                *c = ota.get(b * CHARS_PER_BLOCK + i).copied().unwrap_or(0);
            }
            let last = b == n_blocks - 1;
            // The three reserved bits at the tail stay zero.
            let mut info = [0u8; K];
            set_bits(&mut info, 0, CRC_BITS, u64::from(block_crc(&chars, b as u8, last)));
            info[LAST_BLOCK_BIT] = u8::from(last);
            set_bits(&mut info, BLOCK_INDEX_BIT, BLOCK_INDEX_BITS, b as u64);
            set_bits(&mut info, CHARS_BIT, PACKED_CHAR_BITS, pack_base38(&chars));
            let codeword = ldpc::encode(&info);
            for i in 0..N {
                out[(INTERLEAVE_STRIDE * i) % N] = codeword[i];
            }
        }
        *self = TextTx { blocks, n_blocks, block: 0, symbol: 0 };
    }

    /// Blocks in the current message's cycle.
    pub fn n_blocks(&self) -> usize {
        self.n_blocks
    }

    /// Symbols in one pass through the cycle.
    pub fn cycle_len(&self) -> usize {
        self.n_blocks * N
    }

    /// The BPSK symbol (`+1.0` / `-1.0`) for the next modem frame.
    pub fn next_symbol(&mut self) -> f32 {
        let sym = if self.blocks[self.block][self.symbol] != 0 { -1.0 } else { 1.0 };
        self.symbol += 1;
        if self.symbol >= N {
            self.symbol = 0;
            self.block = (self.block + 1) % self.n_blocks;
        }
        sym
    }
}

// ─────────────────────────── receiver ───────────────────────────

/// Per-accumulator slip tracker: how well incoming symbols agree with what the
/// accumulator holds at the position they are about to be written to, and at
/// the positions up to [`SLIP_MAX`] either side.
#[derive(Debug, Clone, Copy, Default)]
struct Slip {
    agree: [f32; 2 * SLIP_MAX + 1],
    scale: f32,
    holdoff: i32,
    locked: bool,
}

/// The receive side. Feed it one soft symbol per modem frame that produced
/// features, and [`TextRx::reset`] it whenever the modem loses sync.
#[derive(Debug, Clone)]
pub struct TextRx {
    // Sliding window: the last N symbols, in arrival order from `write`.
    circ: [f32; N],
    write: usize,
    filled: usize,

    // Rotation sweep over the first full window; `sweep_next == N` means none.
    sweep_snapshot: [f32; N],
    sweep_next: usize,
    sweep_candidates: usize,
    sweep_winner: Block,

    // Reassembly of the message currently being received.
    asm_chars: [[u8; CHARS_PER_BLOCK]; MAX_BLOCKS],
    asm_received: [bool; MAX_BLOCKS],
    asm_total: Option<usize>,
    asm_delivered: bool,

    // Receive combining, one accumulator per possible cycle length.
    combine: bool,
    acc: Box<[[f32; COMBINE_MAX_PERIOD]; MAX_BLOCKS]>,
    acc_idx: [usize; MAX_BLOCKS],
    total_syms: usize,
    slip: [Slip; MAX_BLOCKS],
    /// The last [`SLIP_MAX`] symbols, newest first.
    recent: [f32; SLIP_MAX],
    /// The transmitter's cycle length in blocks, once a last block decoded.
    cycle_blocks: usize,

    // Confirmation of combined-only decodes (off by default, as upstream).
    confirm: bool,
    confirm_pending: [bool; MAX_BLOCKS],
    confirm_fields: [Block; MAX_BLOCKS],
    confirm_sym: [i64; MAX_BLOCKS],
}

impl Default for TextRx {
    fn default() -> Self {
        TextRx::new()
    }
}

impl TextRx {
    pub fn new() -> Self {
        TextRx {
            circ: [0.0; N],
            write: 0,
            filled: 0,
            sweep_snapshot: [0.0; N],
            sweep_next: N,
            sweep_candidates: 0,
            sweep_winner: Block::default(),
            asm_chars: [[0; CHARS_PER_BLOCK]; MAX_BLOCKS],
            asm_received: [false; MAX_BLOCKS],
            asm_total: None,
            asm_delivered: false,
            combine: true,
            acc: Box::new([[0.0; COMBINE_MAX_PERIOD]; MAX_BLOCKS]),
            acc_idx: [0; MAX_BLOCKS],
            total_syms: 0,
            slip: [Slip::default(); MAX_BLOCKS],
            recent: [0.0; SLIP_MAX],
            cycle_blocks: 0,
            confirm: false,
            confirm_pending: [false; MAX_BLOCKS],
            confirm_fields: [Block::default(); MAX_BLOCKS],
            confirm_sym: [0; MAX_BLOCKS],
        }
    }

    /// Coherently combine repeated copies of the cycle (on by default).
    pub fn set_combining(&mut self, on: bool) {
        self.combine = on;
    }

    /// Hold a decode only combining produced until the same block decodes
    /// again, codeword-aligned (off by default): fewer false decodes, about
    /// 1 dB and up to one cycle of latency near threshold.
    pub fn set_combine_confirm(&mut self, on: bool) {
        self.confirm = on;
    }

    /// Discard everything received: the position within the transmitter's
    /// cycle is unknown after a loss of sync.
    pub fn reset(&mut self) {
        self.circ = [0.0; N];
        self.write = 0;
        self.filled = 0;
        self.sweep_next = N;
        self.sweep_candidates = 0;
        // Zeroed in place: no allocation on the decode thread.
        for a in self.acc.iter_mut() {
            a.fill(0.0);
        }
        self.acc_idx = [0; MAX_BLOCKS];
        self.slip = [Slip::default(); MAX_BLOCKS];
        self.recent = [0.0; SLIP_MAX];
        self.cycle_blocks = 0;
        self.total_syms = 0;
        // As the reference: only `confirm_pending` is cleared, which leaves the
        // held fields and positions inert.
        self.confirm_pending = [false; MAX_BLOCKS];
        self.asm_received = [false; MAX_BLOCKS];
        self.asm_total = None;
        self.asm_delivered = false;
    }

    /// Feed one soft-decision symbol (`rade_rx_get_data_symbol()` after a
    /// `rade_rx()` that returned features). Returns the whole message when this
    /// symbol completes it — at most once per pass through the transmitter's
    /// cycle. The text may be empty: a station with no callsign set sends one
    /// block of padding.
    pub fn push(&mut self, sym: f32) -> Option<String> {
        self.circ[self.write] = sym;
        self.write = (self.write + 1) % N;

        for b in 0..MAX_BLOCKS {
            self.track_slip(b, sym);
            let period = (b + 1) * N;
            let a = &mut self.acc[b][self.acc_idx[b]];
            *a = COMBINE_DECAY * *a + sym;
            self.acc_idx[b] = (self.acc_idx[b] + 1) % period;
        }
        for d in (1..SLIP_MAX).rev() {
            self.recent[d] = self.recent[d - 1];
        }
        self.recent[0] = sym;
        if self.total_syms < i32::MAX as usize {
            self.total_syms += 1;
        }

        let mut just_filled = false;
        if self.filled < N {
            self.filled += 1;
            just_filled = self.filled == N;
        }
        if self.filled < N {
            return None;
        }

        let mut window = [0.0f32; N];
        for i in 0..N {
            window[i] = self.circ[(self.write + i) % N];
        }
        if just_filled {
            // First chance to decode. For a one-block message this window is
            // already a rotation of the whole codeword; sweep the rotations a
            // few per symbol rather than waiting for alignment.
            self.sweep_snapshot = window;
            self.sweep_next = 0;
            self.sweep_candidates = 0;
        }

        // The live window is tried on every symbol, sweep or not. A block it
        // finds ends the sweep, which could only find the same block again.
        let (live, mut msg) = self.try_sliding_window(&window);
        if live {
            self.sweep_next = N;
        }

        if self.sweep_next < N {
            let end = (self.sweep_next + ROTATIONS_PER_CALL).min(N);
            let mut rotated = [0.0f32; N];
            while self.sweep_next < end {
                let rot = self.sweep_next;
                for i in 0..N {
                    rotated[i] = self.sweep_snapshot[(i + rot) % N];
                }
                if let Some(c) = try_decode_block(&rotated) {
                    self.sweep_candidates += 1;
                    self.sweep_winner = c;
                }
                self.sweep_next += 1;
            }
            // So many hypotheses against one sample set raise the odds of a
            // false CRC pass: accept only a unique winner over the whole sweep.
            if self.sweep_next == N && self.sweep_candidates == 1 {
                msg = self.ingest(self.sweep_winner);
            }
        }
        msg
    }

    /// Try the live window, then — if that fails — the same position in each
    /// combining accumulator that holds enough copies. At most one block is
    /// ingested per symbol.
    fn try_sliding_window(&mut self, window: &[f32; N]) -> (bool, Option<String>) {
        let mut fields = try_decode_block(window);
        let mut combined_only = false;
        let mut b = 0;
        while fields.is_none() && self.combine && b < MAX_BLOCKS {
            let period = (b + 1) * N;
            if self.total_syms < COMBINE_MIN_COPIES * period {
                break; // longer periods have even fewer copies
            }
            // Not a whole number of the transmitter's cycles: no coherent
            // signal in it.
            if self.cycle_blocks > 0 && !(b + 1).is_multiple_of(self.cycle_blocks) {
                b += 1;
                continue;
            }
            let start = self.acc_idx[b] + period - N;
            let mut combined = [0.0f32; N];
            for i in 0..N {
                combined[i] = self.acc[b][(start + i) % period];
            }
            fields = try_decode_block(&combined);
            combined_only = fields.is_some();
            b += 1;
        }

        if let Some(f) = fields.filter(|_| combined_only && self.confirm) {
            let bi = f.index as usize;
            let now = self.total_syms as i64;
            let elapsed = now - self.confirm_sym[bi];
            let prev = self.confirm_fields[bi];
            let confirmed = self.confirm_pending[bi]
                && elapsed > 0
                && elapsed <= COMBINE_CONFIRM_WINDOW
                && (elapsed as u64).is_multiple_of(N as u64)
                && prev.last == f.last
                && prev.chars == f.chars;
            self.confirm_pending[bi] = !confirmed;
            self.confirm_fields[bi] = f;
            self.confirm_sym[bi] = now;
            if !confirmed {
                fields = None;
            }
        }

        match fields {
            Some(f) => (true, self.ingest(f)),
            None => (false, None),
        }
    }

    /// Fold a decoded block into the message being reassembled; return the
    /// message once every block up to the last has been seen. Block 0 always
    /// starts a fresh pass — the only sign a new cycle has begun.
    fn ingest(&mut self, f: Block) -> Option<String> {
        let bi = f.index as usize;
        if bi >= MAX_BLOCKS {
            return None;
        }
        if bi == 0 {
            self.asm_received = [false; MAX_BLOCKS];
            self.asm_total = None;
            self.asm_delivered = false;
        }
        self.asm_chars[bi] = f.chars;
        self.asm_received[bi] = true;
        if f.last {
            self.asm_total = Some(bi + 1);
            self.cycle_blocks = bi + 1;
        }
        let total = self.asm_total?;
        if self.asm_delivered || !self.asm_received[..total].iter().all(|&r| r) {
            return None;
        }
        let all: Vec<u8> = self.asm_chars[..total].iter().flatten().copied().collect();
        self.asm_delivered = true;
        Some(from_ota(&all))
    }

    /// Slip tracking for accumulator `b`, given the symbol about to be written
    /// at its write position.
    ///
    /// The demodulator can insert or drop a data symbol without losing sync,
    /// after which every symbol lands one position off in the accumulators. In
    /// step, only the centre agrees with what is held (neighbouring positions
    /// carry independent bits); when a neighbour agrees clearly and the centre
    /// no longer does, the write position moves to match — keeping the copies
    /// held instead of waiting for them to decay. When everything stops
    /// agreeing at once the sender changed message, and the tracker unlocks
    /// until the new one has built up.
    fn track_slip(&mut self, b: usize, sym: f32) {
        let period = (b + 1) * N;
        if !self.combine || self.total_syms < COMBINE_MIN_COPIES * period {
            return;
        }
        if self.cycle_blocks > 0 && !(b + 1).is_multiple_of(self.cycle_blocks) {
            return;
        }
        let idx = self.acc_idx[b];
        let t = &mut self.slip[b];
        if self.total_syms == COMBINE_MIN_COPIES * period {
            // First look: let the averages settle before acting on them.
            t.holdoff = SLIP_HOLDOFF;
        }
        let acc = &self.acc[b];
        for d in -(SLIP_MAX as isize)..=SLIP_MAX as isize {
            let mut held = acc[(idx as isize + d + period as isize) as usize % period];
            if d < 0 {
                // Already rewritten this pass, with the symbol received -d ago.
                held = (held - self.recent[(-d - 1) as usize]) * (1.0 / COMBINE_DECAY);
            }
            let a = &mut t.agree[(d + SLIP_MAX as isize) as usize];
            *a += SLIP_ALPHA * (sym * held - *a);
            if d == 0 {
                t.scale += SLIP_ALPHA * ((sym * held).abs() - t.scale);
            }
        }

        if t.holdoff > 0 {
            t.holdoff -= 1;
            return;
        }
        let centre = t.agree[SLIP_MAX];
        if centre >= SLIP_LOCK * t.scale {
            t.locked = true;
        }
        if !t.locked {
            return;
        }

        let mut best: isize = 0;
        for d in -(SLIP_MAX as isize)..=SLIP_MAX as isize {
            if t.agree[(d + SLIP_MAX as isize) as usize]
                > t.agree[(best + SLIP_MAX as isize) as usize]
            {
                best = d;
            }
        }
        let best_agree = t.agree[(best + SLIP_MAX as isize) as usize];
        if centre < SLIP_UNLOCK * t.scale && best_agree < SLIP_RATIO * t.scale {
            t.locked = false;
            return;
        }
        if best == 0 || best_agree < SLIP_RATIO * t.scale || centre > 0.5 * best_agree {
            return;
        }

        // This symbol belongs `best` positions from where it was about to go.
        self.acc_idx[b] = (idx as isize + best + period as isize) as usize % period;
        let mut moved = [0.0f32; 2 * SLIP_MAX + 1];
        for d in -(SLIP_MAX as isize)..=SLIP_MAX as isize {
            let from = d + best;
            if (-(SLIP_MAX as isize)..=SLIP_MAX as isize).contains(&from) {
                moved[(d + SLIP_MAX as isize) as usize] =
                    t.agree[(from + SLIP_MAX as isize) as usize];
            }
        }
        t.agree = moved;
        t.holdoff = SLIP_HOLDOFF;
    }
}

/// Noise variance from the spread of symbol magnitudes around their mean. The
/// stream has no pilots, so this is an approximation; belief propagation is
/// tolerant of imprecise LLR scaling.
fn estimate_noise_var(window: &[f32; N]) -> f32 {
    let mut mean = 0.0f32;
    for &w in window {
        mean += w.abs();
    }
    mean /= N as f32;
    let mut var = 0.0f32;
    for &w in window {
        let d = w.abs() - mean;
        var += d * d;
    }
    var / (N - 1) as f32
}

/// Decode one candidate window, assumed codeword-aligned: de-interleave, LDPC,
/// then the CRC over framing and characters.
fn try_decode_block(window: &[f32; N]) -> Option<Block> {
    let mut syms = [0.0f32; N];
    let mut amps = [0.0f32; N];
    for i in 0..N {
        let s = window[(INTERLEAVE_STRIDE * i) % N];
        let amp = s.abs();
        // A zero symbol carries no information: an LLR of 0, not 0/0 = NaN.
        syms[i] = if amp == 0.0 { 0.0 } else { s / amp };
        amps[i] = amp;
    }
    let sigma2 = estimate_noise_var(window).max(1e-6);
    let d = ldpc::decode(&syms, &amps, sigma2, MAX_CONFIDENT_ITERATIONS);
    if !d.converged {
        return None;
    }
    let crc = get_bits(&d.bits, 0, CRC_BITS) as u8;
    let last = d.bits[LAST_BLOCK_BIT] != 0;
    let index = get_bits(&d.bits, BLOCK_INDEX_BIT, BLOCK_INDEX_BITS) as u8;
    let chars = unpack_base38(get_bits(&d.bits, CHARS_BIT, PACKED_CHAR_BITS));
    (crc == block_crc(&chars, index, last)).then_some(Block { index, last, chars })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// xorshift64* plus Box–Muller — deterministic, so a failure reproduces.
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
        fn uniform(&mut self) -> f64 {
            ((self.next_u64() >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }
        fn gauss(&mut self) -> f32 {
            let (u1, u2) = (self.uniform(), self.uniform());
            ((-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()) as f32
        }
    }

    /// Run `n` symbols of `tx` through AWGN of standard deviation `sigma` into
    /// `rx`, after skipping `skip` symbols (joining mid-cycle). Returns what
    /// was delivered.
    fn run(
        tx: &mut TextTx,
        rx: &mut TextRx,
        skip: usize,
        n: usize,
        sigma: f32,
        seed: u64,
    ) -> Vec<String> {
        let mut rng = Rng(seed);
        for _ in 0..skip {
            tx.next_symbol();
        }
        (0..n).filter_map(|_| rx.push(tx.next_symbol() + sigma * rng.gauss())).collect()
    }

    #[test]
    fn alphabet_round_trips_and_folds_case() {
        assert_eq!(from_ota(&to_ota("ve3/kg6aov/mm")), "VE3/KG6AOV/MM");
        assert_eq!(from_ota(&to_ota("DL1-ABC é.")), "DL1ABC", "outside the alphabet is dropped");
        let long = "A".repeat(40);
        assert_eq!(to_ota(&long).len(), MAX_CHARS);
        assert_eq!(to_ota("0"), [1]);
        assert_eq!(to_ota("Z/"), [36, 37]);
    }

    #[test]
    fn base38_round_trips() {
        let c = [1, 37, 0, 11, 36, 10, 5, 0];
        assert_eq!(unpack_base38(pack_base38(&c)), c);
        assert!(pack_base38(&[37; 8]) < 1 << PACKED_CHAR_BITS);
    }

    #[test]
    fn crc_covers_the_framing() {
        let c = [11, 12, 13, 0, 0, 0, 0, 0];
        assert_ne!(block_crc(&c, 0, true), block_crc(&c, 1, true));
        assert_ne!(block_crc(&c, 0, true), block_crc(&c, 0, false));
        assert_eq!(block_crc(&[0; 8], 0, false), 0, "all-zero buffer, zero CRC");
    }

    #[test]
    fn block_count_follows_the_length() {
        assert_eq!(TextTx::new("").n_blocks(), 1);
        assert_eq!(TextTx::new("DL1ABCDE").n_blocks(), 1);
        assert_eq!(TextTx::new("VE3/KG6AOV/MM").n_blocks(), 2);
        assert_eq!(TextTx::new(&"A".repeat(40)).n_blocks(), 4);
        assert_eq!(TextTx::new("VE3/KG6AOV/MM").cycle_len(), 224);
    }

    #[test]
    fn a_clean_stream_decodes_from_any_starting_point() {
        for skip in [0, 1, 37, 111] {
            let mut tx = TextTx::new("OE3JJS");
            let mut rx = TextRx::new();
            let got = run(&mut tx, &mut rx, skip, 3 * N, 0.0, 1);
            assert_eq!(got.first().map(String::as_str), Some("OE3JJS"), "join at {skip}");
        }
    }

    #[test]
    fn a_message_is_delivered_once_per_cycle() {
        let mut tx = TextTx::new("K1ABC");
        let mut rx = TextRx::new();
        let got = run(&mut tx, &mut rx, 0, 5 * N, 0.0, 2);
        // The sweep or the first aligned window finds it, then once per pass.
        assert!((4..=6).contains(&got.len()), "{got:?}");
        assert!(got.iter().all(|g| g == "K1ABC"));
    }

    #[test]
    fn a_compound_call_spans_blocks() {
        for skip in [0, 50, 150] {
            let mut tx = TextTx::new("VE3/KG6AOV/MM");
            let mut rx = TextRx::new();
            let got = run(&mut tx, &mut rx, skip, 4 * 224, 0.3, 3);
            assert_eq!(got.first().map(String::as_str), Some("VE3/KG6AOV/MM"), "join at {skip}");
        }
    }

    #[test]
    fn combining_decodes_below_single_copy_snr() {
        // At this noise (about −1.6 dB per symbol) one copy rarely decodes;
        // several combined do.
        let sigma = 1.2;
        let mut single = 0;
        for seed in 0..5 {
            let mut tx = TextTx::new("W1AW");
            let mut rx = TextRx::new();
            rx.set_combining(false);
            single += run(&mut tx, &mut rx, 0, 10 * N, sigma, 100 + seed).len();
        }
        let mut combined = 0;
        for seed in 0..5 {
            let mut tx = TextTx::new("W1AW");
            let mut rx = TextRx::new();
            let got = run(&mut tx, &mut rx, 0, 10 * N, sigma, 100 + seed);
            assert!(got.iter().all(|g| g == "W1AW"), "{got:?}");
            combined += got.len();
        }
        eprintln!("combining {combined} vs single {single}");
        assert!(combined > single, "combining {combined} vs single {single}");
        assert!(combined >= 5, "combining should decode in every run, got {combined}");
    }

    #[test]
    fn a_dropped_symbol_is_followed() {
        let sigma = 1.4;
        let mut tx = TextTx::new("G4ABC");
        let mut rx = TextRx::new();
        let mut rng = Rng(7);
        let mut got = Vec::new();
        for i in 0..14 * N {
            let s = tx.next_symbol();
            if i == 6 * N + 17 {
                continue; // the demodulator dropped one
            }
            got.extend(rx.push(s + sigma * rng.gauss()));
        }
        assert!(got.iter().all(|g| g == "G4ABC"), "{got:?}");
        assert!(!got.is_empty());
    }

    #[test]
    fn noise_alone_decodes_nothing() {
        let mut rng = Rng(99);
        let mut rx = TextRx::new();
        let got: Vec<_> = (0..20 * N).filter_map(|_| rx.push(rng.gauss())).collect();
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn a_reset_starts_over() {
        let mut tx = TextTx::new("PA0XYZ");
        let mut rx = TextRx::new();
        assert!(!run(&mut tx, &mut rx, 0, 2 * N, 0.0, 4).is_empty());
        rx.reset();
        assert_eq!(rx.filled, 0);
        assert!(rx.acc.iter().flatten().all(|&a| a == 0.0));
        let mut tx = TextTx::new("PA1NEW");
        assert_eq!(
            run(&mut tx, &mut rx, 10, 2 * N, 0.0, 5).first().map(String::as_str),
            Some("PA1NEW")
        );
    }

    #[test]
    fn an_empty_call_is_one_block_of_padding() {
        let mut tx = TextTx::new("");
        let mut rx = TextRx::new();
        let got = run(&mut tx, &mut rx, 3, 2 * N, 0.0, 6);
        assert_eq!(got.first().map(String::as_str), Some(""));
    }
}
