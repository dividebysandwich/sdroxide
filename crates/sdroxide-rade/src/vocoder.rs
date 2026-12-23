//! Safe wrappers over rade_c's speech API (`rade_speech.h`).
//!
//! RADE's modem deals in feature vectors, not speech: [`VocoderEnc`] turns
//! 16 kHz PCM into the vectors [`crate::Rade::tx`] wants (LPCNet analysis), and
//! [`VocoderDec`] turns the vectors [`crate::Rade::rx`] returns back into 16 kHz
//! PCM (FARGAN synthesis).

use crate::{RadeError, sys};

/// Speech samples per vocoder frame (10 ms at 16 kHz).
pub fn frame_size() -> usize {
    sys::RADE_SPEECH_FRAME_SAMPLES as usize
}

/// Floats per feature vector.
pub fn n_features() -> usize {
    sys::RADE_SPEECH_NB_FEATURES as usize
}

/// 16 kHz speech -> feature vectors. `Send`, not `Sync`.
pub struct VocoderEnc {
    h: *mut sys::rade_speech_enc,
}

// Safety: the handle owns only its own heap state and has no thread affinity;
// `rade_speech.h` allows one thread at a time per handle.
unsafe impl Send for VocoderEnc {}

impl VocoderEnc {
    pub fn new() -> Result<Self, RadeError> {
        // Safety: allocates and returns an owned handle, or NULL.
        let h = unsafe { sys::rade_speech_enc_open() };
        if h.is_null() {
            return Err(RadeError::VocoderAlloc);
        }
        Ok(VocoderEnc { h })
    }

    /// Samples consumed per [`VocoderEnc::encode`] call.
    pub fn frame_size(&self) -> usize {
        frame_size()
    }

    /// Encode one frame, appending [`n_features`] floats to `features`.
    pub fn encode(&mut self, pcm16: &[i16], features: &mut Vec<f32>) -> Result<(), RadeError> {
        if pcm16.len() != frame_size() {
            return Err(RadeError::BadLength { want: frame_size(), got: pcm16.len() });
        }
        let base = features.len();
        features.resize(base + n_features(), 0.0);
        // Safety: `pcm16` holds exactly one frame and `features` has one
        // vector's worth of writable slots from `base`; neither is retained.
        unsafe {
            sys::rade_speech_enc_frame(self.h, pcm16.as_ptr(), features[base..].as_mut_ptr())
        };
        Ok(())
    }

    /// Return to the state [`VocoderEnc::new`] left it in, for a new over.
    pub fn reset(&mut self) {
        // Safety: `self.h` is a live handle.
        unsafe { sys::rade_speech_enc_reset(self.h) };
    }
}

impl Drop for VocoderEnc {
    fn drop(&mut self) {
        // Safety: `self.h` came from `rade_speech_enc_open` and is freed once.
        unsafe { sys::rade_speech_enc_close(self.h) };
    }
}

/// Feature vectors -> 16 kHz speech. `Send`, not `Sync`.
pub struct VocoderDec {
    h: *mut sys::rade_speech_dec,
    pcm: [f32; sys::RADE_SPEECH_FRAME_SAMPLES as usize],
}

// Safety: as for `VocoderEnc`.
unsafe impl Send for VocoderDec {}

impl VocoderDec {
    pub fn new() -> Result<Self, RadeError> {
        // Safety: allocates and returns an owned handle, or NULL.
        let h = unsafe { sys::rade_speech_dec_open() };
        if h.is_null() {
            return Err(RadeError::VocoderAlloc);
        }
        Ok(VocoderDec { h, pcm: [0.0; sys::RADE_SPEECH_FRAME_SAMPLES as usize] })
    }

    /// Samples produced per synthesized frame.
    pub fn frame_size(&self) -> usize {
        frame_size()
    }

    /// Synthesize one frame, appending [`VocoderDec::frame_size`] samples to
    /// `pcm`.
    ///
    /// The decoder is primed with silence when opened or reset, so every frame
    /// synthesizes — there is no warm-up to wait out.
    pub fn decode(&mut self, features: &[f32], pcm: &mut Vec<i16>) -> Result<(), RadeError> {
        if features.len() != n_features() {
            return Err(RadeError::BadLength { want: n_features(), got: features.len() });
        }
        // Safety: `features` is one full vector and `self.pcm` one frame.
        unsafe { sys::rade_speech_dec_frame(self.h, features.as_ptr(), self.pcm.as_mut_ptr()) };
        // The library leaves scaling to the caller; round and clip as rade_c's
        // own tools (and our encoder input, `crate::f32_to_i16`) do.
        pcm.extend(self.pcm.iter().map(|&s| crate::f32_to_i16(s)));
        Ok(())
    }

    /// Drop synthesis state and prime again — call on loss of sync so the next
    /// over starts clean instead of continuing from stale state.
    pub fn reset(&mut self) {
        // Safety: `self.h` is a live handle.
        unsafe { sys::rade_speech_dec_reset(self.h) };
    }
}

impl Drop for VocoderDec {
    fn drop(&mut self) {
        // Safety: `self.h` came from `rade_speech_dec_open` and is freed once.
        unsafe { sys::rade_speech_dec_close(self.h) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_geometry() {
        assert_eq!(frame_size(), 160); // 10 ms @ 16 kHz
        assert_eq!(n_features(), 36);
    }

    #[test]
    fn encoder_produces_one_vector_per_frame() {
        let mut enc = VocoderEnc::new().expect("enc");
        let mut feats = Vec::new();
        for _ in 0..4 {
            enc.encode(&vec![0i16; enc.frame_size()], &mut feats).expect("encode");
        }
        assert_eq!(feats.len(), 4 * n_features());
        assert!(matches!(enc.encode(&[0i16; 7], &mut feats), Err(RadeError::BadLength { .. })));
    }

    #[test]
    fn decoder_synthesizes_from_the_first_frame() {
        let mut dec = VocoderDec::new().expect("dec");
        let feats = vec![0.0f32; n_features()];
        let mut pcm = Vec::new();
        dec.decode(&feats, &mut pcm).expect("decode");
        assert_eq!(pcm.len(), dec.frame_size());
        dec.reset();
        dec.decode(&feats, &mut pcm).expect("decode after reset");
        assert_eq!(pcm.len(), 2 * dec.frame_size());
        assert!(matches!(dec.decode(&[0.0; 3], &mut pcm), Err(RadeError::BadLength { .. })));
    }
}
