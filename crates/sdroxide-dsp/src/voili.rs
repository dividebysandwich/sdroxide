//! Voili — Inworld Voice Isolator v1, realtime model, as the sixth NR engine.
//!
//! The network itself lives in `sdroxide-voili` (Burn on the GPU, a thread of
//! its own, a fixed delay of about a quarter second); this is the same
//! 48 kHz shell around it that RNNoise and DeepFilterNet use, so it runs at
//! whatever rate the demodulator hands over. Strength is the share of the
//! original mixed back in ([`sdroxide_types::NrLevel::voice_original`]).
//!
//! Built only with the `voili` feature: it needs a GPU and pulls in Burn, so
//! the web client (wasm) and a headless build leave it out.
//!
//! Model: Inworld Voice Isolator v1 (Apache-2.0, Inworld AI),
//! https://github.com/inworld-ai/voice-isolator ,
//! https://huggingface.co/inworld/voice-isolator .

use std::path::PathBuf;

use sdroxide_voili::strom::Strom;
pub use sdroxide_voili::strom::Zustand as VoiliState;

use crate::frame48::Frame48;

pub struct VoiliNr {
    strom: Strom,
    shell: Frame48,
}

impl VoiliNr {
    /// Starts fetching (once) and loading the model from `model_dir` on a
    /// thread of its own. Returns at once; until the model is ready the audio
    /// passes delayed and unchanged.
    pub fn new(model_dir: PathBuf) -> Self {
        VoiliNr { strom: Strom::new(model_dir), shell: Frame48::new(480) }
    }

    /// Download, loading, ready, or why it cannot run here.
    pub fn state(&self) -> VoiliState {
        self.strom.zustand()
    }

    /// Share of the original in the output, 0–1.
    pub fn set_original(&mut self, share: f32) {
        self.strom.set_original(share);
    }

    /// Point the shell at a new input rate; the stream starts over if it moved.
    pub fn set_rate(&mut self, in_rate: f64) {
        if self.shell.set_rate(in_rate) {
            self.strom.reset();
        }
    }

    pub fn reset(&mut self) {
        self.shell.reset();
        self.strom.reset();
    }

    /// Filter `audio` in place, same length in and out, delayed by
    /// [`sdroxide_voili::strom::LATENCY`] at 48 kHz plus the shell's own.
    pub fn process(&mut self, audio: &mut [f32]) {
        let Self { strom, shell } = self;
        shell.process(audio, |frame, den| {
            let start = den.len();
            den.extend_from_slice(frame);
            strom.process(&mut den[start..]);
        });
    }
}
