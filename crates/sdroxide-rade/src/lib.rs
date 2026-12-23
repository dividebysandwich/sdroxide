//! Safe Rust wrapper around FreeDV **RADE V2** (Radio Autoencoder) — a neural
//! speech codec plus OFDM waveform that carries intelligible voice at SNRs
//! where SSB is not usable. V2 is what FreeDV GUI 3.0 sends; it does not
//! interoperate with RADE V1, which this crate no longer speaks.
//!
//! The C library is vendored at `vendor/rade_c` (upstream
//! <https://github.com/freedv/rade_c>) and built by `build.rs`.
//!
//! Three layers live here:
//!
//! * [`Rade`] — the modem: FARGAN feature vectors <-> 8 kHz complex modem IQ.
//! * [`VocoderEnc`] / [`VocoderDec`] — 16 kHz speech <-> those feature vectors
//!   (LPCNet analysis, FARGAN synthesis), through rade_c's `rade_speech.h`.
//! * [`text`] — the callsign the modem streams alongside the speech.
//! * [`RadeWorker`] — both of the above driven on a dedicated thread with ring
//!   buffers at the edges, which is how the engine uses them.
//!
//! **Never call [`Rade::rx`] from an audio callback.** Neural inference is
//! small but not free, and its cost varies per call; [`RadeWorker`] exists so
//! that cost lands on its own thread.

mod sys;
pub mod text;
pub mod vocoder;
mod worker;

pub use vocoder::{VocoderDec, VocoderEnc};
pub use worker::{RadeStats, RadeTextRx, RadeWorker};

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use num_complex::Complex32;

/// Modem (IQ) sample rate — `RADE_MODEM_SAMPLE_RATE`.
pub const MODEM_RATE: f64 = 8_000.0;
/// Speech sample rate — `RADE_SPEECH_SAMPLE_RATE`.
pub const SPEECH_RATE: f64 = 16_000.0;

/// int16 <-> float scaling the C library documents: nominal unit IQ amplitude
/// maps to 16384, leaving 6 dB of headroom.
pub const INT16_SCALE: f32 = 16_384.0;

/// Multiply full-scale-normalised real audio (`+/-1.0`, i.e. int16/32768) by
/// this before handing it to [`Rade::rx`].
///
/// `rade_api.h` specifies real-valued RX input as `int16 * (2.0 /
/// RADE_INT16_SCALE)`; the factor of two compensates for `Re{}` halving the
/// positive-frequency component. Our audio is `int16 / 32768`, so the
/// combined factor is `32768 * 2 / 16384`.
pub const RX_REAL_SCALE: f32 = 4.0;

/// Multiply `Re{}` of [`Rade::tx`] output by this to get full-scale-normalised
/// real audio: `RADE_INT16_SCALE / 32768`.
pub const TX_REAL_SCALE: f32 = INT16_SCALE / 32_768.0;

/// Full-scale-normalised audio to the int16 the vocoder consumes.
///
/// Matches rade_c's conversion exactly — scale by 32768, clamp to `+/-32767`,
/// round half up. The vocoder's output is sensitive to this: a one-LSB shift
/// early in an over feeds back through the encoder and the two signals diverge
/// completely within a few frames.
#[inline]
pub fn f32_to_i16(s: f32) -> i16 {
    let v = (s * 32_768.0).clamp(-32_767.0, 32_767.0);
    (0.5 + v as f64).floor() as i16
}

/// Errors crossing the C boundary.
#[derive(Debug, thiserror::Error)]
pub enum RadeError {
    /// A [`Rade`] is already live in this process. The C library documents a
    /// single context per process, so a second one is refused rather than
    /// risking shared state.
    #[error("a RADE instance is already open in this process")]
    AlreadyOpen,
    /// `rade_open()` returned NULL.
    #[error("rade_open failed")]
    OpenFailed,
    /// A caller-supplied buffer was not the length the C API requires.
    #[error("expected {want} samples, got {got}")]
    BadLength { want: usize, got: usize },
    /// `rade_rx()` reported failure.
    #[error("rade_rx failed ({0})")]
    Rx(i32),
    /// The vocoder could not be constructed.
    #[error("vocoder allocation failed")]
    VocoderAlloc,
}

static INIT: Once = Once::new();
static OPEN: AtomicBool = AtomicBool::new(false);

/// One RADE V2 context: one transmitter and one receiver.
///
/// `Send` but deliberately **not** `Sync` — one instance belongs to one
/// thread, which for the engine is [`RadeWorker`]'s thread.
pub struct Rade {
    r: *mut sys::rade,
    n_features: usize,
    n_tx_out: usize,
    n_tx_eoo_out: usize,
    nin_max: usize,
}

// Safety: `struct rade` holds no thread-affine state and the library keeps no
// per-context globals, so the handle can move between threads. It is not Sync: every entry point takes
// `&mut self` conceptually, and the C code is not internally synchronised.
unsafe impl Send for Rade {}

/// What one [`Rade::rx`] call produced.
#[derive(Debug, Clone, Copy, Default)]
pub struct RxOut {
    /// Floats written to the features buffer. Zero means "no output yet".
    pub n_features: usize,
    /// An End-of-Over frame was detected: the far end stopped transmitting.
    pub has_eoo: bool,
    /// The text channel's soft BPSK symbol for this frame (positive = bit 0),
    /// meaningful only when `n_features > 0`. Feed it to [`text::TextRx`].
    pub data_symbol: f32,
}

impl Rade {
    /// Open the single RADE V2 context, using the weights compiled into the
    /// library, with the flags FreeDV GUI 3.0 opens it with (C encoder and
    /// decoder, quiet; the transmit band-pass filter stays on).
    ///
    /// Returns [`RadeError::AlreadyOpen`] if one is already live; drop that one
    /// first.
    pub fn open() -> Result<Self, RadeError> {
        if OPEN.swap(true, Ordering::AcqRel) {
            return Err(RadeError::AlreadyOpen);
        }
        INIT.call_once(|| unsafe { sys::rade_initialize() });

        // Safety: an empty, NUL-terminated model path selects the built-in
        // weights; the C side copies nothing and only reads it for a log line.
        // `c_char` is signed on x86 and unsigned on ARM, so it is spelled out
        // rather than written as `0i8`.
        let mut model = [0 as std::os::raw::c_char; 1];
        let flags = sys::RADE_MODE_V2
            | sys::RADE_USE_C_ENCODER
            | sys::RADE_USE_C_DECODER
            | sys::RADE_VERBOSE_0;
        let r = unsafe { sys::rade_open(model.as_mut_ptr(), flags as i32) };
        if r.is_null() {
            OPEN.store(false, Ordering::Release);
            return Err(RadeError::OpenFailed);
        }

        // Safety: `r` is non-null and freshly opened.
        let (n_features, n_tx_out, n_tx_eoo_out, nin_max) = unsafe {
            (
                sys::rade_n_features_in_out(r) as usize,
                sys::rade_n_tx_out(r) as usize,
                sys::rade_n_tx_eoo_out(r) as usize,
                sys::rade_nin_max(r) as usize,
            )
        };
        Ok(Rade { r, n_features, n_tx_out, n_tx_eoo_out, nin_max })
    }

    /// Floats per feature block — the unit both [`Rade::tx`] and [`Rade::rx`]
    /// work in: a whole number of 36-float, 10 ms vocoder frames per 40 ms
    /// modem frame.
    pub fn n_features(&self) -> usize {
        self.n_features
    }

    /// IQ samples one [`Rade::tx`] call produces (320 = 40 ms).
    pub fn n_tx_out(&self) -> usize {
        self.n_tx_out
    }

    /// IQ samples [`Rade::tx_eoo`] produces.
    pub fn n_tx_eoo_out(&self) -> usize {
        self.n_tx_eoo_out
    }

    /// Upper bound on [`Rade::nin`], for sizing input buffers once.
    pub fn nin_max(&self) -> usize {
        self.nin_max
    }

    /// IQ samples the next [`Rade::rx`] call wants.
    ///
    /// This varies call to call as timing tracking pulls the sample clock, so
    /// it must be re-read before every `rx`.
    pub fn nin(&self) -> usize {
        // Safety: `self.r` is valid for the lifetime of `self`.
        unsafe { sys::rade_nin(self.r) as usize }
    }

    /// Demodulate exactly [`Rade::nin`] IQ samples.
    ///
    /// `features` is cleared and refilled with whatever this call produced;
    /// an empty result is normal and means the modem is still acquiring or
    /// mid-frame.
    pub fn rx(&mut self, rx_in: &[Complex32], features: &mut Vec<f32>) -> Result<RxOut, RadeError> {
        let nin = self.nin();
        if rx_in.len() != nin {
            return Err(RadeError::BadLength { want: nin, got: rx_in.len() });
        }
        features.clear();
        features.resize(self.n_features, 0.0);
        let mut has_eoo: i32 = 0;

        // Safety: `rx_in` holds exactly `nin` samples, `features` is sized from
        // the library's own getter, V2 takes NULL for the (V1-only) EOO bits,
        // and `RADE_COMP` is layout-compatible with `Complex32` (asserted
        // below).
        let n = unsafe {
            sys::rade_rx(
                self.r,
                features.as_mut_ptr(),
                &mut has_eoo,
                std::ptr::null_mut(),
                rx_in.as_ptr() as *mut sys::RADE_COMP,
            )
        };
        if n < 0 {
            features.clear();
            return Err(RadeError::Rx(n));
        }
        features.truncate(n as usize);
        // Safety: `self.r` is valid; the symbol is only defined after a call
        // that produced features, and is reported as zero otherwise.
        let data_symbol = if n > 0 { unsafe { sys::rade_rx_get_data_symbol(self.r) } } else { 0.0 };
        Ok(RxOut { n_features: n as usize, has_eoo: has_eoo != 0, data_symbol })
    }

    /// Set the text channel's BPSK symbol (`+1.0` / `-1.0`) the next
    /// [`Rade::tx`] carries. Call before every `tx`, with
    /// [`text::TextTx::next_symbol`].
    pub fn set_tx_data_symbol(&mut self, symbol: f32) {
        // Safety: `self.r` is valid for the lifetime of `self`.
        unsafe { sys::rade_tx_set_data_symbol(self.r, symbol) };
    }

    /// Modulate one feature block into [`Rade::n_tx_out`] IQ samples, appended
    /// to `out`.
    pub fn tx(&mut self, features: &[f32], out: &mut Vec<Complex32>) -> Result<(), RadeError> {
        if features.len() != self.n_features {
            return Err(RadeError::BadLength { want: self.n_features, got: features.len() });
        }
        let base = out.len();
        out.resize(base + self.n_tx_out, Complex32::default());

        // Safety: `features` is the exact length the library asks for, and
        // `out` has `n_tx_out` writable slots from `base`. The C side does not
        // retain either pointer.
        let n = unsafe {
            sys::rade_tx(
                self.r,
                out[base..].as_mut_ptr() as *mut sys::RADE_COMP,
                features.as_ptr() as *mut f32,
            )
        };
        out.truncate(base + n.max(0) as usize);
        Ok(())
    }

    /// Append the End-of-Over frame that tells the far end this over has
    /// finished. Send it once, after the last [`Rade::tx`].
    pub fn tx_eoo(&mut self, out: &mut Vec<Complex32>) -> Result<(), RadeError> {
        let base = out.len();
        out.resize(base + self.n_tx_eoo_out, Complex32::default());
        // Safety: `out` has `n_tx_eoo_out` writable slots from `base`.
        let n =
            unsafe { sys::rade_tx_eoo(self.r, out[base..].as_mut_ptr() as *mut sys::RADE_COMP) };
        out.truncate(base + n.max(0) as usize);
        Ok(())
    }

    /// True while the receiver is locked to a signal.
    pub fn sync(&self) -> bool {
        // Safety: `self.r` is valid for the lifetime of `self`.
        unsafe { sys::rade_sync(self.r) != 0 }
    }

    /// Frequency offset of the received signal, valid while [`Rade::sync`].
    pub fn freq_offset_hz(&self) -> f32 {
        // Safety: as above.
        unsafe { sys::rade_freq_offset(self.r) }
    }

    /// SNR estimate in a 3 kHz noise bandwidth, valid while [`Rade::sync`].
    pub fn snr_3k_db(&self) -> f32 {
        // Safety: as above.
        unsafe { sys::rade_snrdB_3k_est(self.r) }
    }

    /// Tuning indicator. V2 corrects only ±31.25 Hz of offset; a signal up to
    /// about ±94 Hz off is detected but will not sync. `+1` while it is too
    /// high in audio frequency, `-1` too low, `0` otherwise (no signal, in
    /// sync, or not enough evidence yet).
    pub fn mistune(&self) -> i8 {
        // Safety: as above.
        unsafe { sys::rade_mistune(self.r) }.signum() as i8
    }

    /// Combined Tx/Rx sample-clock offset in ppm, positive when our clock is
    /// fast. Settles ~30 s after acquisition and is held after sync is lost;
    /// beyond ±125 ppm the hardware at one end is out of spec.
    pub fn clock_offset_ppm(&self) -> f32 {
        // Safety: as above.
        unsafe { sys::rade_clock_offset_ppm(self.r) }
    }
}

impl Drop for Rade {
    fn drop(&mut self) {
        // Safety: `self.r` came from `rade_open` and is closed exactly once.
        unsafe { sys::rade_close(self.r) };
        // `rade_finalize()` is deliberately not called: it is process-global
        // teardown, and a later `open()` would have no way to undo it.
        OPEN.store(false, Ordering::Release);
    }
}

const _: () = {
    assert!(size_of::<sys::RADE_COMP>() == size_of::<Complex32>());
    assert!(align_of::<sys::RADE_COMP>() == align_of::<Complex32>());
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// The library allows one context per process, so tests that open one must
    /// not overlap — cargo runs them on threads within a single process.
    static LOCK: Mutex<()> = Mutex::new(());
    fn exclusive() -> MutexGuard<'static, ()> {
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[test]
    fn geometry_matches_rade_v2() {
        let _g = exclusive();
        let r = Rade::open().expect("open");
        // What the library prints at open: V2 Nmf=320 (40 ms), Neoo=960, and
        // four 10 ms vocoder frames per modem frame.
        assert_eq!(r.n_features(), 4 * vocoder::n_features());
        assert_eq!(r.n_tx_out(), 320);
        assert_eq!(r.n_tx_eoo_out(), 960);
        assert!(r.nin() > 0 && r.nin() <= r.nin_max());
    }

    #[test]
    fn second_open_is_refused_then_allowed_after_drop() {
        let _g = exclusive();
        let first = Rade::open().expect("open");
        assert!(matches!(Rade::open(), Err(RadeError::AlreadyOpen)));
        drop(first);
        let _second = Rade::open().expect("reopen after drop");
    }

    #[test]
    fn wrong_input_length_is_an_error_not_a_crash() {
        let _g = exclusive();
        let mut r = Rade::open().expect("open");
        let mut feats = Vec::new();
        let short = vec![Complex32::default(); r.nin() - 1];
        assert!(matches!(r.rx(&short, &mut feats), Err(RadeError::BadLength { .. })));
        let long = vec![Complex32::default(); r.nin() + 1];
        assert!(matches!(r.rx(&long, &mut feats), Err(RadeError::BadLength { .. })));
        assert!(matches!(r.tx(&[0.0; 8], &mut Vec::new()), Err(RadeError::BadLength { .. })));
    }

    #[test]
    fn silence_decodes_without_sync() {
        let _g = exclusive();
        let mut r = Rade::open().expect("open");
        let mut feats = Vec::new();
        for _ in 0..150 {
            let block = vec![Complex32::default(); r.nin()];
            let out = r.rx(&block, &mut feats).expect("rx");
            assert_eq!(out.n_features, 0);
            assert!(!out.has_eoo);
        }
        assert!(!r.sync());
        assert_eq!(r.mistune(), 0);
    }
}
