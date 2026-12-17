use serde::{Deserialize, Serialize};

/// Fraction of converter samples at full scale above which the front end is
/// called overloaded — see [`Meters::adc_clip`].
///
/// Not zero, because "at full scale" is measured with a shade of margin: the
/// backends disagree on what the top code converts to (0.9922 on a packed 8-bit
/// front end, 0.99688 on an RTL-SDR, 0.99997 on a 16-bit one), so the test has
/// to sit under all of them and a signal that legitimately fills the converter
/// then grazes it on the odd sample. One in two hundred is well clear of that
/// and far below what any genuinely clipped signal produces — the mildest
/// clipped case measured for issue #173 was already at 43 %.
///
/// Lives here rather than beside the meter that fills it because the UI asks
/// this question too, and the UI builds for wasm32 where the DSP crate does not
/// follow.
pub const OVERLOAD_FRACTION: f32 = 0.005;

/// Standard full-scale ranges offered by the power-meter calibration UI.
pub const POWER_METER_FULL_SCALES_W: [f32; 7] = [10.0, 20.0, 50.0, 100.0, 200.0, 500.0, 1000.0];

/// One measured point in a power-detector calibration curve.
///
/// `reading` is the detector input in a consistent unit for the whole curve:
/// an ADC count, a voltage, or another detector reading. `power_w` is the
/// independently measured RF power corresponding to it. Points are
/// interpolated between; the detector itself need not be linear.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PowerCalibrationPoint {
    pub reading: f32,
    pub power_w: f32,
}

/// A reusable detector-to-watts calibration curve and its display full scale.
///
/// An empty `points` vector means that no calibrated power meter is configured.
/// A populated curve begins with a zero-watt reference point. Its detector
/// reading is the actual baseline measured with no RF output; it need not be
/// zero (for example, an AD8307 has a non-zero output at its noise floor).
/// Subsequent detector readings must increase strictly, while corresponding
/// power values must be non-decreasing: equal adjacent wattage values are
/// permitted, but decreasing values are rejected. Readings below the measured
/// baseline are unavailable; readings above the last point saturate at the
/// greater of the last calibrated power and the selected display full scale.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PowerMeterCalibration {
    pub full_scale_w: f32,
    pub points: Vec<PowerCalibrationPoint>,
}

impl Default for PowerMeterCalibration {
    fn default() -> Self {
        Self { full_scale_w: 10.0, points: Vec::new() }
    }
}

impl PowerMeterCalibration {
    /// Whether the operator has recorded any calibration points.
    pub fn is_configured(&self) -> bool {
        !self.points.is_empty()
    }

    /// Validate the selected full scale and recorded calibration curve.
    ///
    /// An empty curve is valid and means "use the backend's native metering".
    pub fn validate(&self) -> Result<(), &'static str> {
        if !POWER_METER_FULL_SCALES_W.contains(&self.full_scale_w) {
            return Err("full-scale power must be one of the supported ranges");
        }
        if self.points.is_empty() {
            return Ok(());
        }
        if self.points.len() < 2 {
            return Err("at least two calibration points are required");
        }
        if self.points[0].power_w != 0.0 {
            return Err("the first calibration point must be the zero-watt detector reference");
        }
        for (index, point) in self.points.iter().enumerate() {
            if !point.reading.is_finite() || point.reading < 0.0 {
                return Err("calibration readings must be finite and non-negative");
            }
            if !point.power_w.is_finite() || point.power_w < 0.0 {
                return Err("calibration power must be finite and non-negative");
            }
            if point.power_w > self.full_scale_w * 1.25 {
                return Err("calibration power must not exceed 125% of the selected full scale");
            }
            if index > 0 {
                let previous = &self.points[index - 1];
                if point.reading <= previous.reading {
                    return Err("calibration readings must be strictly increasing");
                }
                if point.power_w < previous.power_w {
                    return Err("calibration power must not decrease");
                }
            }
        }
        Ok(())
    }

    /// Convert a detector reading to watts by linear interpolation.
    ///
    /// Interpolate within the recorded range. The zero-watt reference maps its
    /// measured detector baseline to zero; values below that baseline are
    /// unavailable. Above the last measured point, return the greater of the
    /// last calibrated power and the selected display full scale. This keeps
    /// the meter pegged at full scale without allowing a 125%-scale calibration
    /// point to make the reading fall when the detector moves beyond it. No
    /// wattage is extrapolated beyond the calibration curve.
    /// Invalid or incomplete curves return `None`.
    pub fn power_w_at(&self, reading: f32) -> Option<f32> {
        if !reading.is_finite() || reading < 0.0 {
            return None;
        }
        self.validate().ok()?;
        if self.points.len() < 2 {
            return None;
        }

        let first = self.points.first()?;
        if reading < first.reading {
            return None;
        }
        if reading == first.reading {
            return Some(first.power_w);
        }
        let last = self.points.last()?;
        if reading > last.reading {
            return Some(last.power_w.max(self.full_scale_w));
        }

        for pair in self.points.windows(2) {
            let lower = pair[0];
            let upper = pair[1];
            if reading <= upper.reading {
                let fraction =
                    (reading - lower.reading) as f32 / (upper.reading - lower.reading) as f32;
                return Some(lower.power_w + fraction * (upper.power_w - lower.power_w));
            }
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TxMeters {
    /// Forward power in watts, if the device exposes a sensor for it.
    pub fwd_w: Option<f32>,
    pub swr: Option<f32>,
    /// 0.0..=1.0 modulation drive level.
    pub alc: f32,
    /// The rig's own power-output meter as a `0.0..=1.0` fraction of full
    /// scale, if it has one. Deliberately not watts: see [`TxTelemetry::po`].
    pub po: Option<f32>,
    /// Reflected power in watts, if the device measures it: see
    /// [`TxTelemetry::rfl_w`].
    #[serde(default)]
    pub rfl_w: Option<f32>,
    /// Raw input from the forward power detector, in that detector's units
    /// (for example an ADC count or voltage). This is not a wattage reading.
    #[serde(default)]
    pub fwd_detector: Option<f32>,
    /// Raw input from the reverse power detector, in that detector's units.
    /// This is not a wattage reading.
    #[serde(default)]
    pub rev_detector: Option<f32>,
}

/// TX-side telemetry a rig reports out-of-band (CAT / TCI): forward power,
/// SWR, the rig's own ALC and its power-output meter. Distinct from
/// [`TxMeters`], which also carries the engine's own ALC — this is only what
/// the *device* measures, merged into `TxMeters` by the engine while
/// transmitting.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct TxTelemetry {
    /// Forward power in watts, if the device exposes a sensor for it.
    pub fwd_w: Option<f32>,
    /// SWR as a ratio (e.g. `1.4` = 1.4:1), if the device measures it.
    pub swr: Option<f32>,
    /// ALC as `0.0..=1.0` of the rig's own meter, if it reports one.
    ///
    /// This is the rig saying how hard its automatic level control is working,
    /// which is the number that says whether the audio being fed to it is too
    /// hot. Nothing on this side can compute it: [`TxMeters::alc`] is what
    /// SDRoxide SENDS, and this is what the rig does about it. On a CAT rig the
    /// two are different measurements and only this one is the operator's
    /// answer to "am I overdriving it".
    pub alc: Option<f32>,
    /// The rig's power-output meter as a `0.0..=1.0` fraction of full scale.
    ///
    /// Kept separate from `fwd_w`, and deliberately not converted into it,
    /// because the two are different claims. `fwd_w` is watts a device has
    /// actually measured; this is a needle position. An Icom answers its PO
    /// meter as a raw `0..255` with published breakpoints for the *scale* but
    /// no calibrated wattage behind them, so turning it into watts would
    /// invent a precision the rig never offered — the same reasoning the ALC
    /// reading is reported as a percentage rather than in dB.
    ///
    /// A device that genuinely measures forward power still fills `fwd_w`, and
    /// the two can be present together on a rig that reports both.
    pub po: Option<f32>,
    /// Reflected power in watts, if the device measures it. The ELAD FDM-DUO
    /// does (`RP`, in milliwatts); most rigs give only the SWR.
    #[serde(default)]
    pub rfl_w: Option<f32>,
}

/// What the adaptive-predistortion loop is doing, for the radios that run one
/// (an HPSDR board correcting itself from its own receiver; a LimeSDR with its
/// second chain given over to the job).
///
/// Reported in receive as well as transmit, because the question an operator
/// asks about PureSignal is mostly asked *between* overs: did it find the
/// feedback, and how much is it correcting. A loop that never locks is the
/// ordinary failure — a coupler not wired, an attenuator too deep, the T/R
/// switch taking the sample away for the length of the over — and until this
/// reached the screen the only place it was ever said was the log, which is
/// why a working installation and a dead one looked exactly alike
/// (issue #441).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PsMeter {
    /// The loop has found the transmission in the feedback and is correcting.
    pub locked: bool,
    /// How much compression the table is taking out, in dB. Zero on an
    /// unlocked loop — and zero on a locked one that has found a transmitter
    /// with nothing to correct, which is a perfectly good answer.
    pub correction_db: f32,
    /// How well the feedback matched the transmission, `0.0..=1.0`. This is
    /// the number that says *why* an unlocked loop is unlocked: near zero is
    /// "nothing came back", partway up is "something came back and it is not
    /// what we sent".
    pub score: f32,
    /// The operator has told the loop to stop adapting and keep what it has.
    pub frozen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Meters {
    /// Signal level in the RX passband, dBm (after `cal_offset_db`).
    pub s_dbm: f32,
    /// ADC headroom indicator: the highest either converter axis reached over
    /// the last meter window, in dBFS. `f32::NEG_INFINITY` before anything has
    /// been measured.
    pub adc_peak_dbfs: f32,
    /// The radio's own temperature in degrees Celsius, where it measures one.
    ///
    /// The board's sensor, not a figure derived on this side, and reported in
    /// receive as well as transmit: what a small PA does is heat up over an
    /// afternoon and cool slowly afterwards, and both halves of that are what
    /// the operator is watching (issue #333). `None` on the great majority of
    /// radios, which have no such sensor — see `IqSource::pa_temp_c`.
    #[serde(default)]
    pub pa_temp_c: Option<f32>,
    /// Fraction of converter samples at full scale over the same window,
    /// `0.0..=1.0`. Above [`OVERLOAD_FRACTION`] — ask [`Meters::adc_overloaded`] —
    /// the front end is
    /// running into its rails and everything downstream is reading a distorted
    /// signal — including the `s_dbm` beside this, which understates a clipped
    /// carrier.
    ///
    /// Beside the peak rather than instead of it because neither answers on its
    /// own: the peak cannot distinguish a signal that fills the converter from
    /// one twice too big for it, and this saturates as soon as a
    /// constant-envelope signal passes √2 of full scale. Together they say both
    /// *whether* and roughly *how far*.
    pub adc_clip: f32,
    /// The *radio's own* converter-overflow flag, where it reports one.
    ///
    /// A different claim from `adc_clip` beside it, and neither replaces the
    /// other. `adc_clip` is measured here, from the samples that arrived; this
    /// is the front end reporting on the converter those samples came out of.
    /// On a direct-sampling radio the two can disagree completely and the
    /// radio's is the one that is right: a Hermes-Lite 2 puts the whole of
    /// 0–38 MHz onto one 12-bit ADC and then hands over 48 kHz of it, so a
    /// broadcaster three bands away can drive the converter into its rails
    /// while every sample that reaches us sits at a tenth of full scale
    /// (issue #362).
    ///
    /// `None` on the great majority of radios, which have no such flag —
    /// see `IqSource::adc_overload`.
    #[serde(default)]
    pub adc_overload: Option<bool>,
    /// Present while transmitting.
    pub tx: Option<TxMeters>,
    /// A WFM stereo pilot is locked on the main receiver. Drives the `ST`
    /// indicator; always `false` in every other mode.
    pub stereo: bool,
    /// The CTCSS tone or DCS code being received on the main receiver. Drives
    /// the sub-audible readout; always `None` outside NFM, and `None` in NFM
    /// until a tone has been present long enough to be sure of.
    pub tone: Option<crate::SubTone>,
    /// The level in the receive passband in **dBFS**, uncalibrated and
    /// ungained — exactly the figure the software squelch compares its
    /// threshold against.
    ///
    /// Not the same number as `s_dbm` beside it, and that is the point.
    /// `s_dbm` is what the *operator* is shown: the front end's own gain
    /// subtracted, `cal_offset_db` added, and on a rig that reports its own
    /// meter it is the rig's reading rather than a measurement made here at
    /// all. None of that scale reaches the squelch, so on such a radio there
    /// was nothing on screen to set the threshold against and the rail had to
    /// be hunted across blind (issue #394).
    ///
    /// `f32::NEG_INFINITY` where there is no chain to measure — a demod-audio
    /// front end, which has no software squelch either.
    #[serde(default = "minus_infinity")]
    pub passband_dbfs: f32,
    /// The adaptive-predistortion loop's state, on a radio running one and
    /// `None` on every other — see [`PsMeter`].
    #[serde(default)]
    pub puresignal: Option<PsMeter>,
    /// What the transmit voice chain did over this meter window — while a
    /// voice over or the TX Audio window's test playback is running through
    /// it, and `None` otherwise.
    #[serde(default)]
    pub voice: Option<crate::TxVoiceMeters>,
}

fn minus_infinity() -> f32 {
    f32::NEG_INFINITY
}

impl Meters {
    /// The front end is running into its rails, so nothing downstream — this
    /// struct's own `s_dbm` included — is reading an undistorted signal.
    pub fn adc_overloaded(&self) -> bool {
        // The radio's own flag wins where there is one: it is watching the
        // converter, and this side is only watching what came out of it.
        self.adc_overload.unwrap_or(false) || self.adc_clip > OVERLOAD_FRACTION
    }

    /// S-units for display: S9 = -73 dBm, 6 dB per unit below, dB-over-9 above.
    pub fn s_units(&self) -> (u8, f32) {
        let over = self.s_dbm + 73.0;
        if over >= 0.0 {
            (9, over)
        } else {
            let units = 9.0 + over / 6.0;
            (units.max(0.0) as u8, 0.0)
        }
    }
}

#[cfg(test)]
mod power_meter_calibration_tests {
    use super::*;

    fn curve() -> PowerMeterCalibration {
        PowerMeterCalibration {
            full_scale_w: 100.0,
            points: vec![
                PowerCalibrationPoint { reading: 100.0, power_w: 0.0 },
                PowerCalibrationPoint { reading: 200.0, power_w: 0.2 },
                PowerCalibrationPoint { reading: 600.0, power_w: 10.0 },
                PowerCalibrationPoint { reading: 1000.0, power_w: 100.0 },
            ],
        }
    }

    #[test]
    fn default_is_an_empty_ten_watt_meter() {
        let calibration = PowerMeterCalibration::default();
        assert_eq!(calibration.full_scale_w, 10.0);
        assert!(calibration.points.is_empty());
        assert!(!calibration.is_configured());
        assert!(calibration.validate().is_ok());
        assert_eq!(calibration.power_w_at(500.0), None);
    }

    #[test]
    fn interpolates_recorded_curve_including_detector_knee() {
        let calibration = curve();
        assert!(calibration.validate().is_ok());
        assert_eq!(calibration.power_w_at(50.0), None);
        assert_eq!(calibration.power_w_at(100.0), Some(0.0));
        assert_eq!(calibration.power_w_at(150.0), Some(0.1));
        assert_eq!(calibration.power_w_at(200.0), Some(0.2));
        assert!((calibration.power_w_at(400.0).unwrap() - 5.1).abs() < 1e-5);
        assert_eq!(calibration.power_w_at(600.0), Some(10.0));
        assert_eq!(calibration.power_w_at(800.0), Some(55.0));
        assert_eq!(calibration.power_w_at(1000.0), Some(100.0));
        assert_eq!(calibration.power_w_at(1001.0), Some(100.0));
    }

    #[test]
    fn over_range_after_an_above_full_scale_calibration_point_does_not_fall_back() {
        let mut calibration = curve();
        calibration.points.push(PowerCalibrationPoint { reading: 1100.0, power_w: 125.0 });
        assert!(calibration.validate().is_ok());
        assert_eq!(calibration.power_w_at(1100.0), Some(125.0));
        assert_eq!(calibration.power_w_at(1101.0), Some(125.0));
    }

    #[test]
    fn accepts_all_supported_full_scale_ranges() {
        for full_scale_w in POWER_METER_FULL_SCALES_W {
            let calibration = PowerMeterCalibration { full_scale_w, points: Vec::new() };
            assert!(calibration.validate().is_ok());
        }
    }

    #[test]
    fn rejects_incomplete_curve() {
        let mut calibration = curve();
        calibration.points.truncate(1);
        assert!(calibration.validate().is_err());
        assert_eq!(calibration.power_w_at(100.0), None);
    }

    #[test]
    fn requires_zero_watt_at_the_measured_detector_baseline() {
        let mut calibration = curve();
        calibration.points[0].power_w = 0.05;
        assert!(calibration.validate().is_err());
        calibration.points[0].power_w = 0.0;
        assert!(calibration.validate().is_ok());
        assert_eq!(calibration.power_w_at(99.0), None);
        assert_eq!(calibration.power_w_at(100.0), Some(0.0));
    }

    #[test]
    fn rejects_non_increasing_readings() {
        let mut calibration = curve();
        calibration.points[2].reading = calibration.points[1].reading;
        assert!(calibration.validate().is_err());
    }

    #[test]
    fn rejects_decreasing_or_non_finite_values() {
        let mut decreasing = curve();
        decreasing.points[2].power_w = 0.1;
        assert!(decreasing.validate().is_err());

        let mut non_finite_reading = curve();
        non_finite_reading.points[2].reading = f32::NAN;
        assert!(non_finite_reading.validate().is_err());

        let mut non_finite = curve();
        non_finite.points[2].power_w = f32::NAN;
        assert!(non_finite.validate().is_err());
    }

    #[test]
    fn allows_equal_adjacent_power_readings_from_a_rounded_reference_meter() {
        let mut calibration = curve();
        calibration.points[2].power_w = calibration.points[1].power_w;
        assert!(calibration.validate().is_ok());
        assert_eq!(calibration.power_w_at(400.0), Some(0.2));
    }

    #[test]
    fn permits_calibration_to_125_percent_of_full_scale() {
        let mut calibration = curve();
        calibration.points[3].power_w = 120.0;
        assert!(calibration.validate().is_ok());

        calibration.points[3].power_w = 125.0;
        assert!(calibration.validate().is_ok());

        calibration.points[3].power_w = 125.1;
        assert!(calibration.validate().is_err());
    }

    #[test]
    fn rejects_power_above_125_percent_and_unknown_range() {
        let mut excessive = curve();
        excessive.points[3].power_w = 126.0;
        assert!(excessive.validate().is_err());

        let mut unknown_range = curve();
        unknown_range.full_scale_w = 75.0;
        assert!(unknown_range.validate().is_err());
    }
}
