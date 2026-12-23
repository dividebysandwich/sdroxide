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
//! At /2 there is nothing to tune: the centre is fixed at fs/4, published as
//! the only place the "LO" can go, so the engine moves the dial inside the
//! span with its own DDC, and refuses a dial outside it because that dial does
//! not fall inside the span around the centre it was given (the centre itself,
//! moved to the nearest one the card can take, always passes the range check).
//!
//! At /4 and /8 the fs/2 stream is shifted by an NCO so the wanted centre sits
//! at 0 Hz and halved once or twice more. The span is then a half or a quarter
//! of 0…fs/2 and *is* tunable — its centre may go anywhere that keeps the whole
//! span inside 0…fs/2, and the engine retunes it like any LO when the dial
//! walks off the edge.

use sdroxide_dsp::{Decimator, HalfbandDecim, Nco};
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
    /// The overall factor from the card's rate: 2, 4 or 8.
    factor: u32,
    /// Where the span is centred now, in Hz of the real input.
    centre: f64,
    /// Shifts the fs/2 stream so [`Self::centre`] lands on 0 Hz (only
    /// used past /2).
    nco: Nco,
    /// The extra halvings past the first (factor/2; a pass-through at /2).
    post: Decimator,
    /// Mixed card samples waiting for the decimator.
    mixed: Vec<Complex32>,
    /// The first half-band's output, waiting for the NCO and `post`.
    stage1: Vec<Complex32>,
    /// Decimated samples produced but not yet handed out, from `pending_at` on.
    pending: Vec<Complex32>,
    pending_at: usize,
    drops: DropWatch,
    label: String,
    status: Option<String>,
    released: bool,
    /// The dial this receiver was opened for, when its span reaches it.
    start_dial: Option<f64>,
}

impl SoundCardSource {
    /// Open the card for a receiver whose dial is at `dial_hz`: past /2 the
    /// span is centred as near the dial as it can go, and at /2 (or past it)
    /// a dial inside 0…fs/2 is kept, so a restart or a reconnect comes back
    /// on the station rather than on the centre.
    pub fn open(
        audio_in: Option<&str>,
        cfg: &SoundCardConfig,
        dial_hz: f64,
    ) -> anyhow::Result<Self> {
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
        Ok(Self::assemble(in_stream, in_consumer, card_rate, cfg, dial_hz, dev_label, status))
    }

    /// Everything past opening the device: the factor, the span and where it
    /// starts. Separate so it can be checked without a sound card.
    fn assemble(
        in_stream: Option<sdroxide_audio::AudioInput>,
        in_consumer: rtrb::Consumer<f32>,
        card_rate: f64,
        cfg: &SoundCardConfig,
        dial_hz: f64,
        dev_label: &str,
        status: Option<String>,
    ) -> Self {
        // The rate the card really opened at decides which factors are
        // allowed, not the one asked for.
        let factor = cfg.decim_for(card_rate.round() as u32);
        if factor != cfg.decim {
            tracing::warn!(
                "sound-card receiver: /{} would leave less than a {:.0} kHz span at {:.0} Hz — \
                 running at /{factor}",
                cfg.decim,
                sdroxide_types::MIN_DECIMATED_RATE_HZ / 1000.0,
                card_rate,
            );
        }
        let span = card_rate / f64::from(factor);
        let how = if factor == 2 { "fixed, covering" } else { "tunable within" };
        tracing::info!(
            "sound-card receiver at {card_rate:.0} Hz, {} channel, /{factor} — a {:.1} kHz span, \
             {how} 0…{:.1} kHz",
            cfg.channel.label().to_lowercase(),
            span / 1000.0,
            card_rate / 2000.0,
        );
        let mut src = SoundCardSource {
            in_stream,
            in_consumer,
            card_rate,
            channel: match cfg.channel {
                SoundCardChannel::Left => 0,
                SoundCardChannel::Right => 1,
            },
            phase: 0,
            decim: HalfbandDecim::new(),
            factor,
            centre: card_rate / 4.0,
            nco: Nco::new(0.0, card_rate / 2.0),
            post: Decimator::new(factor / 2),
            mixed: Vec::new(),
            stage1: Vec::new(),
            pending: Vec::new(),
            pending_at: 0,
            drops: DropWatch::started(std::time::Instant::now()),
            label: format!(
                "Sound card receiver on {dev_label} ({:.0} kHz, /{factor})",
                card_rate / 1000.0
            ),
            status,
            released: false,
            start_dial: None,
        };
        // Past /2 the span goes as near the dial as it can; a dial outside
        // what the card hears starts at the bottom of the band, where VLF is.
        let reachable = (0.0..=card_rate / 2.0).contains(&dial_hz);
        let (lo, _) = src.centre_range();
        let centre = if reachable { src.nearest_centre(dial_hz) } else { lo };
        src.retune(centre);
        src.start_dial = reachable.then_some(dial_hz);
        src
    }

    /// Where the span is centred now.
    pub fn centre_hz(&self) -> f64 {
        self.centre
    }

    /// The lowest and highest centre that keep the whole span inside
    /// 0…fs/2 of the card. A single point (fs/4) at /2.
    pub fn centre_range(&self) -> (f64, f64) {
        let half_span = self.sample_rate() / 2.0;
        (half_span, self.card_rate / 2.0 - half_span)
    }

    /// The centre nearest `hz` that keeps the span inside 0…fs/2.
    pub fn nearest_centre(&self, hz: f64) -> f64 {
        let (lo, hi) = self.centre_range();
        hz.clamp(lo, hi)
    }

    fn retune(&mut self, hz: f64) {
        self.centre = hz;
        self.nco.set_freq(self.card_rate / 4.0 - hz, self.card_rate / 2.0);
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
        // `factor` card frames per output sample, plus a little so a block
        // that ends mid-group still produces what it can.
        let f = self.factor as usize;
        let want_frames = f * (buf.len() - n) + f;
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
        if self.factor == 2 {
            self.decim.process(&self.mixed, &mut self.pending);
        } else {
            self.stage1.clear();
            self.decim.process(&self.mixed, &mut self.stage1);
            self.nco.mix_in_place(&mut self.stage1);
            self.post.process(&self.stage1, &mut self.pending);
        }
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
    /// The card decimates itself by the /2, /4 or /8 chosen in Settings →
    /// Radio; the engine's DEC chip would be a second factor on top of that.
    fn front_end_decimation(&self) -> bool {
        false
    }

    fn sample_rate(&self) -> f64 {
        self.card_rate / f64::from(self.factor)
    }
    fn center_hz(&self) -> f64 {
        self.centre_hz()
    }
    /// At /2 the centre is where the sampling put it and cannot move; past
    /// /2 it moves anywhere in [`SoundCardSource::centre_range`].
    fn nearest_center_hz(&self, hz: f64) -> f64 {
        self.nearest_centre(hz)
    }

    fn start_dial_hz(&self) -> Option<f64> {
        self.start_dial
    }

    /// The engine asks only for centres from [`Self::nearest_center_hz`], so
    /// this is exact; anything else is moved to the nearest one rather than
    /// refused.
    fn set_center_hz(&mut self, hz: f64) -> Result<()> {
        let hz = self.nearest_centre(hz);
        if self.factor > 2 {
            self.retune(hz);
        }
        Ok(())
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

    /// /8 at 192 kHz: a 24 kHz span. Centred on 18 kHz, a 20.9 kHz tone must
    /// come out at +2.9 kHz and nowhere near its mirror.
    #[test]
    fn past_two_the_span_is_shifted_to_the_chosen_centre() {
        let fs = 192_000.0f64;
        let f0 = 20_900.0f64;
        let centre = 18_000.0f64;
        let n = 1 << 16;
        let mut decim = HalfbandDecim::new();
        let mut nco = Nco::new(fs / 4.0 - centre, fs / 2.0);
        let mut post = Decimator::new(4);
        let mixed: Vec<Complex32> = (0..n)
            .map(|k| {
                let x = (2.0 * std::f64::consts::PI * f0 * k as f64 / fs).cos() as f32;
                quarter_mix(x, (k & 3) as u8)
            })
            .collect();
        let mut s1 = Vec::new();
        decim.process(&mixed, &mut s1);
        nco.mix_in_place(&mut s1);
        let mut out = Vec::new();
        post.process(&s1, &mut out);
        let out = &out[64..];
        let rate = fs / 8.0;
        let power_at = |f: f64| {
            let mut acc = Complex32::new(0.0, 0.0);
            for (k, s) in out.iter().enumerate() {
                let ph = -2.0 * std::f64::consts::PI * f * k as f64 / rate;
                acc += *s * Complex32::new(ph.cos() as f32, ph.sin() as f32);
            }
            (acc.norm() / out.len() as f32).powi(2)
        };
        let wanted = power_at(f0 - centre);
        let image = power_at(centre - f0);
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

    /// A card with no device behind it, at the rate asked for — enough to see
    /// where it puts its span.
    fn card(rate_hz: u32, decim: u32, dial_hz: f64) -> SoundCardSource {
        let cfg = SoundCardConfig { rate_hz, decim, ..SoundCardConfig::default() };
        let (_p, c) = rtrb::RingBuffer::<f32>::new(1);
        SoundCardSource::assemble(None, c, f64::from(rate_hz), &cfg, dial_hz, "test", None)
    }

    /// Proves: past /2 the span opens as near the dial as it can and keeps the
    /// dial; a dial outside what the card hears starts at the bottom; and a
    /// request past either end goes to the nearest centre instead of failing.
    #[test]
    fn the_span_opens_on_the_dial_and_moves_to_the_nearest_centre() {
        let mut s = card(192_000, 4, 19_800.0);
        assert_eq!((s.center_hz(), s.start_dial_hz()), (24_000.0, Some(19_800.0)));
        let s2 = card(192_000, 4, 50_000.0);
        assert_eq!(s2.center_hz(), 50_000.0);
        let s3 = card(192_000, 4, 14_074_000.0);
        assert_eq!((s3.center_hz(), s3.start_dial_hz()), (24_000.0, None));
        assert_eq!(s.nearest_center_hz(77_500.0), 72_000.0);
        s.set_center_hz(90_000.0).unwrap();
        assert_eq!(s.center_hz(), 72_000.0);
    }

    /// Proves: at /2 the centre stays at fs/4 whatever is asked, and the dial
    /// the card was opened for is kept.
    #[test]
    fn at_half_rate_the_centre_is_fixed_and_the_dial_kept() {
        let mut s = card(192_000, 2, 77_500.0);
        assert_eq!((s.center_hz(), s.start_dial_hz()), (48_000.0, Some(77_500.0)));
        assert_eq!(s.nearest_center_hz(10_000.0), 48_000.0);
        s.set_center_hz(10_000.0).unwrap();
        assert_eq!(s.center_hz(), 48_000.0);
    }

    /// Proves: a factor the rate does not allow is not used.
    #[test]
    fn a_slow_card_is_not_divided_below_one_channel() {
        let s = card(48_000, 4, 20_000.0);
        assert_eq!(s.sample_rate(), 24_000.0);
    }
}
