//! An [`IqSource`] that is nothing but the computer's sound card: an antenna
//! (VLF/LF, usually through a preamp) on one channel of the line input,
//! sampled as a **real** signal from 0 Hz to half the card's rate.
//!
//! A real signal has its spectrum twice, mirrored about 0 Hz, and the engine
//! wants complex baseband with one copy of it. So the stream is turned into its
//! analytic half the cheap way: mixed down by a quarter of the card's rate
//! (multiplying by 1, −j, −1, +j in turn, which costs nothing), so the band
//! 0…fs/2 lands on −fs/4…+fs/4 and its mirror on the other half of the circle;
//! then a half-band low-pass keeps the first and drops the second while
//! decimating by two. What comes out is complex at fs/2, centred on fs/4 — a
//! 192 kHz card gives a receiver centred on 48 kHz that sees 0…96 kHz.
//!
//! There is nothing to tune. The centre is fixed at fs/4, published as the
//! only place the "LO" can go, so the engine moves the dial inside the span
//! with its own DDC and refuses a dial outside it.

use sdroxide_dsp::HalfbandDecim;
use sdroxide_radio::rtrb;
use sdroxide_radio::{Complex32, IqSource, Result};
use sdroxide_types::{SoundCardChannel, SoundCardConfig};

use crate::audio_cat_source::DropWatch;

pub struct SoundCardSource {
    /// `None` when the capture device could not be opened — the app still runs
    /// so the operator can pick another card in Settings; RX is silent.
    in_stream: Option<sdroxide_audio::AudioInput>,
    /// Interleaved (L, R) frames: the stereo opener always delivers two
    /// values per frame, duplicating a mono card's only channel.
    in_consumer: rtrb::Consumer<f32>,
    /// The card's own rate. The receiver runs at half of it.
    card_rate: f64,
    /// 0 for the left channel, 1 for the right.
    channel: usize,
    /// Position in the 1, −j, −1, +j cycle of the fs/4 mixer, kept across
    /// blocks so the mix is phase-continuous.
    phase: u8,
    decim: HalfbandDecim,
    /// Mixed card samples waiting for the decimator.
    mixed: Vec<Complex32>,
    /// Decimated samples produced but not yet handed out, from `pending_at` on.
    pending: Vec<Complex32>,
    pending_at: usize,
    drops: DropWatch,
    label: String,
    status: Option<String>,
    released: bool,
}

impl SoundCardSource {
    pub fn open(audio_in: Option<&str>, cfg: &SoundCardConfig) -> anyhow::Result<Self> {
        let dev_label = audio_in.unwrap_or("system default");
        if audio_in.is_none() {
            tracing::warn!(
                "no sound card chosen for the direct-sampling receiver — using the system default \
                 input, which is usually a microphone. Pick the card the antenna is wired to under \
                 Settings → Radio."
            );
        }
        let silent = || {
            let (_p, c) = rtrb::RingBuffer::<f32>::new(1);
            c
        };
        let (in_stream, in_consumer, card_rate, status) =
            match sdroxide_audio::start_input_stereo(audio_in, cfg.rate_hz) {
                Ok((s, c)) => {
                    let rate = s.sample_rate;
                    let mut notes = Vec::new();
                    if let Some(sw) = s.swap.as_ref() {
                        notes.push(format!("Receiver input: {}", sw.sentence()));
                    }
                    if s.channels < 2 && cfg.channel == SoundCardChannel::Right {
                        notes.push(format!(
                            "“{dev_label}” is a mono input — there is no right channel, so the \
                             receiver is listening to its only one."
                        ));
                    }
                    for n in &notes {
                        tracing::warn!("{n}");
                    }
                    let status = (!notes.is_empty()).then(|| notes.join("\n"));
                    (Some(s), c, rate, status)
                }
                Err(e) => {
                    let msg = format!(
                        "Receiver input “{dev_label}” is unavailable ({e}) — nothing to receive. \
                         The device may be in use by another program, unplugged, or held by the \
                         system audio server."
                    );
                    tracing::warn!("{msg}");
                    (None, silent(), f64::from(cfg.rate_hz), Some(msg))
                }
            };
        tracing::info!(
            "sound-card receiver at {card_rate:.0} Hz, {} channel — 0…{:.1} kHz, centred on {:.1} kHz",
            cfg.channel.label().to_lowercase(),
            card_rate / 2000.0,
            card_rate / 4000.0,
        );
        Ok(SoundCardSource {
            in_stream,
            in_consumer,
            card_rate,
            channel: match cfg.channel {
                SoundCardChannel::Left => 0,
                SoundCardChannel::Right => 1,
            },
            phase: 0,
            decim: HalfbandDecim::new(),
            mixed: Vec::new(),
            pending: Vec::new(),
            pending_at: 0,
            drops: DropWatch::started(std::time::Instant::now()),
            label: format!("Sound card receiver on {dev_label} ({:.0} kHz)", card_rate / 1000.0),
            status,
            released: false,
        })
    }

    /// The fixed centre: a quarter of the card's rate.
    pub fn centre_hz(&self) -> f64 {
        self.card_rate / 4.0
    }

    fn check_dropped(&mut self) {
        let Some(total) = self.in_stream.as_ref().map(|s| s.dropped_frames()) else { return };
        let Some((lost, window)) = self.drops.check(std::time::Instant::now(), total) else {
            return;
        };
        tracing::warn!(
            "sound-card receiver: {lost} capture frames dropped in the last {:.1} s ({:.1} ms of \
             signal) — this machine is not emptying a {:.0} Hz card fast enough. Try a lower \
             rate under Settings → Radio.",
            window.as_secs_f64(),
            lost as f64 * 1000.0 / self.card_rate,
            self.card_rate,
        );
    }

    /// Hand out as many decimated samples as are ready, up to `buf.len()`.
    fn fill(&mut self, buf: &mut [Complex32]) -> usize {
        let mut n = self.take_pending(buf);
        if n == buf.len() {
            return n;
        }
        // Two card frames per output sample, plus a little so a block that
        // ends mid-pair still produces what it can.
        let want_frames = 2 * (buf.len() - n) + 2;
        let frames = (self.in_consumer.slots() / 2).min(want_frames);
        self.mixed.clear();
        self.mixed.reserve(frames);
        for _ in 0..frames {
            let l = self.in_consumer.pop().unwrap_or(0.0);
            let r = self.in_consumer.pop().unwrap_or(0.0);
            let x = if self.channel == 0 { l } else { r };
            self.mixed.push(quarter_mix(x, self.phase));
            self.phase = (self.phase + 1) & 3;
        }
        self.pending.clear();
        self.pending_at = 0;
        self.decim.process(&self.mixed, &mut self.pending);
        n += self.take_pending(&mut buf[n..]);
        n
    }

    fn take_pending(&mut self, buf: &mut [Complex32]) -> usize {
        let ready = &self.pending[self.pending_at..];
        let k = ready.len().min(buf.len());
        buf[..k].copy_from_slice(&ready[..k]);
        self.pending_at += k;
        k
    }
}

/// `x` times e^(−jπn/2) for `n ≡ phase (mod 4)`: the fs/4 down-mix of one real
/// sample, which needs no multiplications at all.
fn quarter_mix(x: f32, phase: u8) -> Complex32 {
    match phase & 3 {
        0 => Complex32::new(x, 0.0),
        1 => Complex32::new(0.0, -x),
        2 => Complex32::new(-x, 0.0),
        _ => Complex32::new(0.0, x),
    }
}

impl IqSource for SoundCardSource {
    fn sample_rate(&self) -> f64 {
        self.card_rate / 2.0
    }
    fn center_hz(&self) -> f64 {
        self.centre_hz()
    }
    /// The centre is where the sampling put it and cannot move. The engine is
    /// told so through the published range (a single point at fs/4), so it
    /// asks for nothing else; anything that still does is refused.
    fn set_center_hz(&mut self, hz: f64) -> Result<()> {
        if (hz - self.centre_hz()).abs() < 1.0 {
            return Ok(());
        }
        Err(sdroxide_radio::RadioError::Msg(format!(
            "a sound-card receiver is fixed at 0…{:.1} kHz and cannot be tuned to {:.3} kHz",
            self.card_rate / 2000.0,
            hz / 1000.0
        )))
    }

    fn center_is_dial(&self) -> bool {
        false
    }

    fn read(&mut self, buf: &mut [Complex32]) -> Result<usize> {
        self.check_dropped();
        let n = self.fill(buf);
        if n == 0 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        Ok(n)
    }

    fn read_available(&mut self, buf: &mut [Complex32]) -> Result<usize> {
        self.check_dropped();
        Ok(self.fill(buf))
    }

    fn describe(&self) -> String {
        self.label.clone()
    }

    fn open_status(&self) -> Option<String> {
        self.status.clone()
    }

    fn needs_reopen(&self) -> bool {
        self.released
    }

    fn release(&mut self) {
        if self.released {
            return;
        }
        self.in_stream = None;
        self.released = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Push a real tone through the mixer and half-band and look for it at
    /// the right place in the complex output: `f0 − fs/4` from the centre,
    /// with its mirror image (which would sit at `fs/4 − f0`) suppressed.
    #[test]
    fn a_real_tone_comes_out_once_at_its_own_frequency() {
        let fs = 192_000.0f64;
        let f0 = 20_900.0f64; // a VLF MSK station's frequency
        let n = 1 << 14;
        let mut decim = HalfbandDecim::new();
        let mixed: Vec<Complex32> = (0..n)
            .map(|k| {
                let x = (2.0 * std::f64::consts::PI * f0 * k as f64 / fs).cos() as f32;
                quarter_mix(x, (k & 3) as u8)
            })
            .collect();
        let mut out = Vec::new();
        decim.process(&mixed, &mut out);
        let out = &out[64..]; // past the filter's start-up
        let rate = fs / 2.0;
        let power_at = |f: f64| {
            let mut acc = Complex32::new(0.0, 0.0);
            for (k, s) in out.iter().enumerate() {
                let ph = -2.0 * std::f64::consts::PI * f * k as f64 / rate;
                acc += *s * Complex32::new(ph.cos() as f32, ph.sin() as f32);
            }
            (acc.norm() / out.len() as f32).powi(2)
        };
        let wanted = power_at(f0 - fs / 4.0);
        let image = power_at(fs / 4.0 - f0);
        assert!(wanted > 0.2, "tone missing: {wanted}");
        assert!(
            wanted / image > 1000.0,
            "image only {:.1} dB down",
            10.0 * (wanted / image).log10()
        );
    }

    #[test]
    fn the_mixer_cycles_through_the_four_quarter_turns() {
        assert_eq!(quarter_mix(1.0, 0), Complex32::new(1.0, 0.0));
        assert_eq!(quarter_mix(1.0, 1), Complex32::new(0.0, -1.0));
        assert_eq!(quarter_mix(1.0, 2), Complex32::new(-1.0, 0.0));
        assert_eq!(quarter_mix(1.0, 3), Complex32::new(0.0, 1.0));
    }
}
