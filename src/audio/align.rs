//! Guitar-band alignment measurement for the cabinet IR and the model
//! resampler.
//!
//! Everything here runs off the real-time thread: the IR measurement runs on the
//! UI thread, and the resampler measurement on the loader thread. The helpers
//! allocate and must never be called from the audio loop.

use std::ops::RangeInclusive;

use neural_amp_modeler_rs::dsp::resampler::NamResampler;

use crate::shared::EngineShared;

/// Noise length used by both measurements, in samples at the host rate.
pub const ALIGN_NOISE_LEN: usize = 16_384;
/// Fixed-seed generator used by both measurements.
pub const ALIGN_SEED: u32 = 0x1234_5678;
/// RMS of the measurement noise, in dBFS.
pub const ALIGN_RMS_DB: f32 = -20.0;
/// First samples skipped by the correlation.
pub const ALIGN_SKIP: usize = 1_024;
/// Longest IR prefix used by the direct convolution.
pub const IR_ALIGN_TAPS: usize = 1_024;
/// Search window for the IR start delay.
pub const IR_ALIGN_WINDOW: RangeInclusive<i32> = 0..=512;
/// Minimum absolute correlation accepted for an IR.
pub const IR_ALIGN_MIN_CORRELATION: f64 = 0.3;
/// Shortest search window for the resampler round trip.  With linear phase, or
/// a model at a low rate, the delay may be longer than that.
pub const RESAMPLER_ALIGN_WINDOW: RangeInclusive<i32> = 0..=64;
/// Room left after the delay that the resampler announces.
const RESAMPLER_ALIGN_MARGIN: i32 = 32;
/// Minimum absolute correlation accepted for the resampler.
pub const RESAMPLER_ALIGN_MIN_CORRELATION: f64 = 0.9;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BandLagError {
    NoClearCorrelationPeak,
    PeakAtEdgeOfWindow,
}

impl BandLagError {
    pub fn reason(self) -> &'static str {
        match self {
            Self::NoClearCorrelationPeak => "no clear correlation peak",
            Self::PeakAtEdgeOfWindow => "peak at the edge of the search window",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct BiquadCoefficients {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

fn butterworth(rate: u32, cutoff: f64, high_pass: bool) -> BiquadCoefficients {
    assert!(rate > 0, "the measurement rate must be non-zero");
    let w0 = 2.0 * std::f64::consts::PI * cutoff / f64::from(rate);
    let cos_w0 = w0.cos();
    let sin_w0 = w0.sin();
    let alpha = sin_w0 / (2.0 * std::f64::consts::FRAC_1_SQRT_2);
    let a0 = 1.0 + alpha;
    let a1 = -2.0 * cos_w0 / a0;
    let a2 = (1.0 - alpha) / a0;
    let (b0, b1, b2) = if high_pass {
        (
            (1.0 + cos_w0) / 2.0 / a0,
            -(1.0 + cos_w0) / a0,
            (1.0 + cos_w0) / 2.0 / a0,
        )
    } else {
        (
            (1.0 - cos_w0) / 2.0 / a0,
            (1.0 - cos_w0) / a0,
            (1.0 - cos_w0) / 2.0 / a0,
        )
    };
    BiquadCoefficients {
        b0: b0 as f32,
        b1: b1 as f32,
        b2: b2 as f32,
        a1: a1 as f32,
        a2: a2 as f32,
    }
}

pub(crate) fn guitar_band_coefficients(rate: u32) -> (BiquadCoefficients, BiquadCoefficients) {
    (
        butterworth(rate, 80.0, true),
        butterworth(rate, 5_000.0, false),
    )
}

fn apply_biquad(input: &[f32], coefficients: BiquadCoefficients) -> Vec<f32> {
    let mut output = vec![0.0f32; input.len()];
    let (mut x1, mut x2, mut y1, mut y2) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for (index, &x) in input.iter().enumerate() {
        let y = coefficients.b0 * x + coefficients.b1 * x1 + coefficients.b2 * x2
            - coefficients.a1 * y1
            - coefficients.a2 * y2;
        output[index] = y;
        x2 = x1;
        x1 = x;
        y2 = y1;
        y1 = y;
    }
    output
}

fn white_noise(len: usize, seed: u32) -> Vec<f32> {
    assert_ne!(seed, 0, "xorshift seed must be non-zero");
    let mut state = seed;
    let mut samples = Vec::with_capacity(len);
    for _ in 0..len {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        let unit = (state >> 8) as f32 / 16_777_216.0;
        samples.push(unit * 2.0 - 1.0);
    }
    samples
}

/// Runs on the UI thread for IR loads and on the loader thread for models.
/// Allocates; never call from the audio loop.
pub fn guitar_band_noise(len: usize, rate: u32, seed: u32, rms_db: f32) -> Vec<f32> {
    let noise = white_noise(len, seed);
    let (high_pass, low_pass) = guitar_band_coefficients(rate);
    let high_passed = apply_biquad(&noise, high_pass);
    let mut band = apply_biquad(&high_passed, low_pass);
    let rms = (band
        .iter()
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum::<f64>()
        / band.len() as f64)
        .sqrt();
    let target = 10.0f64.powf(f64::from(rms_db) / 20.0);
    let scale = target / rms;
    for sample in &mut band {
        *sample = (f64::from(*sample) * scale) as f32;
    }
    band
}

/// Runs off the audio thread (UI or loader). Does not allocate.
///
/// Public helper for the test rules and future callers. The production
/// measurements use [`band_lag_detail`] so they can log the failure reason.
#[allow(dead_code)]
pub fn band_lag(
    reference: &[f32],
    delayed: &[f32],
    window: RangeInclusive<i32>,
    skip: usize,
    min_correlation: f64,
) -> Option<(i32, f64)> {
    band_lag_detail(reference, delayed, window, skip, min_correlation).ok()
}

pub(crate) fn band_lag_detail(
    reference: &[f32],
    delayed: &[f32],
    window: RangeInclusive<i32>,
    skip: usize,
    min_correlation: f64,
) -> Result<(i32, f64), BandLagError> {
    assert_eq!(
        reference.len(),
        delayed.len(),
        "lag inputs differ in length"
    );
    let min_lag = *window.start();
    let max_lag = *window.end();
    assert!(min_lag <= max_lag, "empty lag search window");
    let start = skip + (-min_lag).max(0) as usize;
    let end = reference.len().saturating_sub(max_lag.max(0) as usize);
    if start >= end {
        return Err(BandLagError::NoClearCorrelationPeak);
    }
    let count = (end - start) as f64;
    let mut best = (0, 0.0f64);
    let mut best_abs = -1.0f64;
    for lag in min_lag..=max_lag {
        let mut sum_x = 0.0f64;
        let mut sum_y = 0.0f64;
        let mut sum_xx = 0.0f64;
        let mut sum_yy = 0.0f64;
        let mut sum_xy = 0.0f64;
        for index in start..end {
            let x = f64::from(reference[index]);
            let y = f64::from(delayed[(index as i32 + lag) as usize]);
            sum_x += x;
            sum_y += y;
            sum_xx += x * x;
            sum_yy += y * y;
            sum_xy += x * y;
        }
        let covariance = sum_xy - sum_x * sum_y / count;
        let variance_x = sum_xx - sum_x * sum_x / count;
        let variance_y = sum_yy - sum_y * sum_y / count;
        let correlation = if variance_x > 0.0 && variance_y > 0.0 {
            covariance / (variance_x.sqrt() * variance_y.sqrt())
        } else {
            0.0
        };
        let magnitude = correlation.abs();
        if magnitude > best_abs {
            best_abs = magnitude;
            best = (lag, correlation);
        }
    }
    if best.0 == max_lag || (min_lag < 0 && best.0 == min_lag) {
        return Err(BandLagError::PeakAtEdgeOfWindow);
    }
    if best_abs < min_correlation {
        return Err(BandLagError::NoClearCorrelationPeak);
    }
    Ok(best)
}

/// Runs on the UI thread. Allocates; never call from the audio loop.
pub fn measure_ir_delay(ir: &[f32], rate: u32) -> Result<u32, BandLagError> {
    if ir.is_empty() {
        return Err(BandLagError::NoClearCorrelationPeak);
    }
    let reference = guitar_band_noise(ALIGN_NOISE_LEN, rate, ALIGN_SEED, ALIGN_RMS_DB);
    let taps = ir.len().min(IR_ALIGN_TAPS);
    let mut delayed = vec![0.0f32; reference.len()];
    for (index, output) in delayed.iter_mut().enumerate() {
        let last = index.min(taps - 1);
        let mut accumulator = 0.0f32;
        for tap in 0..=last {
            // Negating every tap flips the sign of `delayed`; the correlation
            // uses its absolute value and the same lag maximises it, so `-=`
            // returns the same delay for every IR and machine.
            accumulator += ir[tap] * reference[index - tap];
        }
        *output = accumulator;
    }
    let (lag, _) = band_lag_detail(
        &reference,
        &delayed,
        IR_ALIGN_WINDOW,
        ALIGN_SKIP,
        IR_ALIGN_MIN_CORRELATION,
    )?;
    u32::try_from(lag).map_err(|_| BandLagError::NoClearCorrelationPeak)
}

/// Runs on the loader thread. Allocates; never call from the audio loop.
pub fn measure_resampler_delay(
    resampler: &mut NamResampler,
    host_rate: u32,
) -> Result<u32, BandLagError> {
    let reference = guitar_band_noise(ALIGN_NOISE_LEN, host_rate, ALIGN_SEED, ALIGN_RMS_DB);
    let output = through_resampler(resampler, &reference, |input, output| {
        output.copy_from_slice(input);
    })?;
    let announced = resampler.latency_samples() as i32 + RESAMPLER_ALIGN_MARGIN;
    let longest = announced.max(*RESAMPLER_ALIGN_WINDOW.end());
    let (lag, _) = band_lag_detail(
        &reference,
        &output,
        *RESAMPLER_ALIGN_WINDOW.start()..=longest,
        ALIGN_SKIP,
        RESAMPLER_ALIGN_MIN_CORRELATION,
    )?;
    u32::try_from(lag).map_err(|_| BandLagError::NoClearCorrelationPeak)
}

/// Plays `input` through the resampler and back, with `model` in the middle.
/// Runs on the loader thread and allocates.
pub(crate) fn through_resampler(
    resampler: &mut NamResampler,
    input: &[f32],
    mut model: impl FnMut(&[f32], &mut [f32]),
) -> Result<Vec<f32>, BandLagError> {
    const BLOCK: usize = 128;
    let host_rate = resampler.host_rate();
    let nam_rate = resampler.nam_rate();
    let native_capacity = NamResampler::min_output_samples(BLOCK, host_rate, nam_rate)
        .max(BLOCK)
        .saturating_mul(2);
    // The `*` and `-` mutants are equivalent.  `*` only adds room.  `-` leaves
    // enough: since the engine's 5.0, `min_output_samples` counts one sample
    // more than a block needs, and it is doubled above.
    let carry_capacity = native_capacity + BLOCK;
    let mut native_l = vec![0.0f32; native_capacity];
    let mut native_r = vec![0.0f32; native_capacity];
    let mut stage = vec![0.0f32; carry_capacity];
    let mut carry = vec![0.0f32; carry_capacity];
    let mut host_out_l = vec![0.0f32; BLOCK];
    let mut host_out_r = vec![0.0f32; BLOCK];
    let mut carry_len = 0usize;
    let mut output = Vec::with_capacity(input.len());
    for chunk in input.chunks(BLOCK) {
        let input_progress = resampler.process_input_mono(chunk, &mut native_l, &mut native_r);
        let native_len = input_progress.samples_written.min(native_l.len());
        let total = carry_len + native_len;
        // The input stage writes at most half of `native_capacity`, and the
        // carry stays below `BLOCK` (the largest input consumed per output is
        // `ceil(nam_rate / host_rate)` <= 96 for the supported rates), so this
        // guard never fires and `>`, `>=` and `==` are equivalent here.
        if total > stage.len() {
            return Err(BandLagError::NoClearCorrelationPeak);
        }
        stage[..carry_len].copy_from_slice(&carry[..carry_len]);
        model(&native_l[..native_len], &mut stage[carry_len..total]);
        let output_progress = resampler.process_output_mono(
            &stage[..total],
            &mut host_out_l[..chunk.len()],
            &mut host_out_r[..chunk.len()],
        );
        let written = output_progress.samples_written.min(chunk.len());
        output.extend_from_slice(&host_out_l[..written]);
        output.resize(output.len() + chunk.len() - written, 0.0);
        let consumed = output_progress.samples_read.min(total);
        let leftover = total - consumed;
        carry[..leftover].copy_from_slice(&stage[consumed..total]);
        carry_len = leftover;
    }
    Ok(output)
}

/// Runs on the UI thread. Logs and returns zero when the measurement failed.
pub fn ir_align_or_log(engine: &EngineShared, result: Result<u32, BandLagError>) -> u32 {
    match result {
        Ok(lag) => lag,
        Err(error) => {
            engine.log(format!(
                "IR alignment not measured ({}); the dry signal is not aligned with the IR",
                error.reason()
            ));
            0
        }
    }
}

/// Runs on the loader thread. Logs and returns the NeuralAmpModeler-rs figure when the
/// measurement failed.
pub fn resampler_latency_or_log(
    engine: &EngineShared,
    result: Result<u32, BandLagError>,
    fallback: u32,
) -> u32 {
    match result {
        Ok(lag) => lag,
        Err(error) => {
            engine.log(format!(
                "resampler delay not measured ({}); using NeuralAmpModeler-rs's figure of {} samples",
                error.reason(),
                fallback
            ));
            fallback
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::cab::load_ir;
    use crate::irs::IrNormalize;
    use std::path::PathBuf;
    use std::time::Instant;

    fn fixture_ir(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/irs")
            .join(name)
    }

    fn literals() -> (BiquadCoefficients, BiquadCoefficients) {
        (
            BiquadCoefficients {
                b0: 0.992_622_55,
                b1: -1.985_245_1,
                b2: 0.992_622_55,
                a1: -1.985_190_7,
                a2: 0.985_299_5,
            },
            BiquadCoefficients {
                b0: 0.072_230_88,
                b1: 0.144_461_75,
                b2: 0.072_230_88,
                a1: -1.109_228_8,
                a2: 0.398_152_3,
            },
        )
    }

    #[test]
    fn guitar_band_coefficients_match_the_literal_values_at_48_khz() {
        let (high_pass, low_pass) = guitar_band_coefficients(48_000);
        let (expected_high_pass, expected_low_pass) = literals();
        for (actual, expected) in [
            (high_pass.b0, expected_high_pass.b0),
            (high_pass.b1, expected_high_pass.b1),
            (high_pass.b2, expected_high_pass.b2),
            (high_pass.a1, expected_high_pass.a1),
            (high_pass.a2, expected_high_pass.a2),
            (low_pass.b0, expected_low_pass.b0),
            (low_pass.b1, expected_low_pass.b1),
            (low_pass.b2, expected_low_pass.b2),
            (low_pass.a1, expected_low_pass.a1),
            (low_pass.a2, expected_low_pass.a2),
        ] {
            assert!(
                (actual - expected).abs() < 1.0e-6,
                "coefficient {actual} != {expected}"
            );
        }
    }

    #[test]
    fn guitar_band_noise_sequence_is_pinned() {
        let expected_bits = [
            0x3acb_8760u32,
            0xbc8b_3f7a,
            0xbd94_e116,
            0xbdef_deaf,
            0xbde7_e6a3,
            0xbdce_82c8,
            0xbdce_fd3f,
            0xbd8c_c511,
        ];
        let actual: Vec<u32> = guitar_band_noise(ALIGN_NOISE_LEN, 48_000, ALIGN_SEED, ALIGN_RMS_DB)
            [..8]
            .iter()
            .map(|sample| sample.to_bits())
            .collect();
        assert_eq!(actual, expected_bits);
    }

    #[test]
    fn band_lag_correlation_is_pinned() {
        let reference = guitar_band_noise(4_096, 48_000, 7, -20.0);
        let other = guitar_band_noise(4_096, 48_000, 11, -20.0);
        let mut processed = vec![0.0f32; reference.len()];
        for index in 3..reference.len() {
            processed[index] = 0.5 * reference[index - 3] + 0.1 * other[index];
        }
        let (lag, correlation) =
            band_lag_detail(&reference, &processed, -64..=64, ALIGN_SKIP, 0.3).unwrap();
        assert_eq!(lag, 3);
        assert!(
            (correlation - 0.979_893_702_742_944_5).abs() < 1.0e-12,
            "correlation {correlation:.17}"
        );
    }

    #[test]
    fn white_noise_sequence_is_pinned() {
        let expected_bits = [
            0x3d73_0b40u32,
            0xbf55_49b8,
            0xbedf_7c30,
            0x3c59_d600,
            0xbdfc_5f90,
            0xbf2c_ae3c,
            0x3d9c_a4f0,
            0x3f0a_30dc,
        ];
        let actual: Vec<u32> = white_noise(8, ALIGN_SEED)
            .iter()
            .map(|sample| sample.to_bits())
            .collect();
        assert_eq!(actual, expected_bits);
    }

    #[test]
    fn guitar_band_noise_has_the_requested_length_and_rms() {
        assert_eq!(ALIGN_RMS_DB, -20.0);
        let noise = guitar_band_noise(ALIGN_NOISE_LEN, 48_000, ALIGN_SEED, ALIGN_RMS_DB);
        assert_eq!(noise.len(), ALIGN_NOISE_LEN);
        let rms = (noise
            .iter()
            .map(|sample| f64::from(*sample) * f64::from(*sample))
            .sum::<f64>()
            / noise.len() as f64)
            .sqrt();
        let expected = 0.1f64;
        assert!((rms - expected).abs() < 1.0e-6, "rms {rms} != {expected}");
    }

    #[test]
    fn lag_rules_find_a_three_sample_delay() {
        let mut signal = vec![0.0f32; 4096];
        signal[1500] = 1.0;
        signal[1700] = -0.5;
        signal[2000] = 0.25;
        let mut delayed = vec![0.0f32; signal.len()];
        delayed[3..].copy_from_slice(&signal[..signal.len() - 3]);
        let (lag, correlation) =
            band_lag(&signal, &delayed, -64..=64, ALIGN_SKIP, 0.9).expect("clear peak");
        assert_eq!(lag, 3);
        assert!((correlation - 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn band_lag_is_negative_for_an_inverted_copy() {
        let mut signal = vec![0.0f32; 4096];
        signal[1500] = 1.0;
        signal[1700] = -0.5;
        signal[2000] = 0.25;
        let inverted: Vec<f32> = signal.iter().map(|sample| -sample).collect();
        let (lag, correlation) =
            band_lag(&signal, &inverted, -64..=64, ALIGN_SKIP, 0.9).expect("negative peak");
        assert_eq!(lag, 0);
        assert!((correlation + 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn band_lag_breaks_ties_at_the_first_lag() {
        let mut reference = vec![0.0f32; 4_096];
        for index in (0..reference.len()).step_by(10) {
            reference[index] = 1.0;
        }
        let delayed = reference.clone();
        let (lag, correlation) =
            band_lag(&reference, &delayed, 0..=64, ALIGN_SKIP, 0.9).expect("tie");
        assert_eq!(lag, 0);
        assert!((correlation - 1.0).abs() < 1.0e-12);
    }

    #[test]
    fn band_lag_zero_variance_both_returns_first_lag() {
        let reference = vec![1.0f32; 4_096];
        let delayed = reference.clone();
        assert_eq!(
            band_lag_detail(&reference, &delayed, 1..=64, ALIGN_SKIP, 0.0),
            Ok((1, 0.0))
        );
    }

    #[test]
    fn band_lag_zero_variance_reference_returns_first_lag() {
        let reference = vec![1.0f32; 4_096];
        let delayed = guitar_band_noise(4_096, 48_000, 7, -20.0);
        assert_eq!(
            band_lag_detail(&reference, &delayed, 1..=64, ALIGN_SKIP, 0.0),
            Ok((1, 0.0))
        );
    }

    #[test]
    fn band_lag_zero_variance_delayed_returns_first_lag() {
        let reference = guitar_band_noise(4_096, 48_000, 7, -20.0);
        let delayed = vec![1.0f32; 4_096];
        assert_eq!(
            band_lag_detail(&reference, &delayed, 1..=64, ALIGN_SKIP, 0.0),
            Ok((1, 0.0))
        );
    }

    #[test]
    fn band_lag_rejects_the_negative_edge() {
        let reference = guitar_band_noise(4_096, 48_000, 7, -20.0);
        let mut delayed = vec![0.0f32; reference.len()];
        delayed[..reference.len() - 64].copy_from_slice(&reference[64..]);
        assert_eq!(
            band_lag_detail(&reference, &delayed, -64..=64, ALIGN_SKIP, 0.3),
            Err(BandLagError::PeakAtEdgeOfWindow)
        );
    }

    #[test]
    fn band_lag_threshold_is_inclusive() {
        let reference = guitar_band_noise(4_096, 48_000, 7, -20.0);
        let other = guitar_band_noise(4_096, 48_000, 11, -20.0);
        let mut processed = vec![0.0f32; reference.len()];
        for index in 3..reference.len() {
            processed[index] = 0.5 * reference[index - 3] + 0.1 * other[index];
        }
        let (lag, correlation) =
            band_lag_detail(&reference, &processed, -64..=64, ALIGN_SKIP, 0.0).unwrap();
        assert_eq!(lag, 3);
        assert!(band_lag_detail(
            &reference,
            &processed,
            -64..=64,
            ALIGN_SKIP,
            correlation.abs()
        )
        .is_ok());
    }

    #[test]
    fn band_lag_reports_no_peak_and_edge() {
        let reference = guitar_band_noise(4_096, 48_000, 7, -20.0);
        let other = guitar_band_noise(4_096, 48_000, 11, -20.0);
        assert_eq!(
            band_lag_detail(&reference, &other, -64..=64, ALIGN_SKIP, 0.9),
            Err(BandLagError::NoClearCorrelationPeak)
        );

        let mut edge = vec![0.0f32; reference.len()];
        edge[512..].copy_from_slice(&reference[..reference.len() - 512]);
        assert_eq!(
            band_lag_detail(&reference, &edge, 0..=512, ALIGN_SKIP, 0.3),
            Err(BandLagError::PeakAtEdgeOfWindow)
        );
    }

    #[test]
    fn ir_measurement_returns_the_literal_starts() {
        let dirac_48 = load_ir(&fixture_ir("dirac_48000.wav"), IrNormalize::Off, 48_000)
            .expect("dirac 48 khz");
        assert_eq!(measure_ir_delay(&dirac_48, 48_000).ok(), Some(0));

        let dirac_44 = load_ir(&fixture_ir("dirac_44100.wav"), IrNormalize::Off, 48_000)
            .expect("dirac 44.1 khz");
        assert_eq!(measure_ir_delay(&dirac_44, 48_000).ok(), Some(4));

        let mut delayed = vec![0.0f32; 64];
        delayed[10] = 1.0;
        assert_eq!(measure_ir_delay(&delayed, 48_000).ok(), Some(10));
    }

    #[test]
    fn ir_measurement_rejects_noise_and_edge_peaks() {
        let noise = guitar_band_noise(1_024, 48_000, ALIGN_SEED ^ 0x55, -20.0);
        assert_eq!(measure_ir_delay(&noise, 48_000).ok(), None);

        let mut delayed = vec![0.0f32; 1_024];
        delayed[600] = 1.0;
        assert_eq!(measure_ir_delay(&delayed, 48_000).ok(), None);
    }

    #[test]
    fn resampler_measurement_returns_the_literal_lag() {
        let mut resampler = NamResampler::new(48_000, 44_100).expect("resampler");
        assert_eq!(
            measure_resampler_delay(&mut resampler, 48_000).ok(),
            Some(7)
        );
    }

    /// A linear phase has the delay it announces, even where that is longer than
    /// the shortest window: 32 samples on the way in and as many, at the rate of
    /// the model, on the way out.
    #[test]
    fn a_linear_resampler_measures_what_it_announces() {
        for (rate, expected) in [(22_050, 102), (44_100, 67), (96_000, 48)] {
            let mut resampler = NamResampler::new_linear(48_000, rate).expect("resampler");
            assert_eq!(resampler.latency_samples(), expected, "{rate} Hz");
            let measured = measure_resampler_delay(&mut resampler, 48_000);
            assert_eq!(measured, Ok(expected), "{rate} Hz");
        }
    }

    #[test]
    fn resampler_roundtrip_keeps_a_carry_sample_when_rates_are_close() {
        let mut resampler = NamResampler::new(48_000, 47_999).expect("resampler");
        let input = vec![0.0f32; 256];
        let output = through_resampler(&mut resampler, &input, |input, output| {
            output.copy_from_slice(input);
        })
        .expect("the stage buffer holds the carry");
        assert_eq!(output.len(), 256);
    }

    #[test]
    #[ignore = "reports the alignment cost; run with --release --ignored --nocapture"]
    fn measure_cost() {
        let mut ir = vec![0.0f32; IR_ALIGN_TAPS];
        ir[0] = 1.0;
        let mut ir_times = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let _ = measure_ir_delay(&ir, 48_000);
            ir_times.push(start.elapsed().as_secs_f64() * 1_000.0);
        }
        ir_times.sort_by(f64::total_cmp);
        println!(
            "IR alignment ({} taps): median {:.3} ms (passes {:?})",
            IR_ALIGN_TAPS, ir_times[2], ir_times
        );

        let dirac = load_ir(&fixture_ir("dirac_44100.wav"), IrNormalize::Off, 48_000)
            .expect("dirac 44.1 khz");
        let mut fixture_times = Vec::new();
        for _ in 0..5 {
            let start = Instant::now();
            let _ = measure_ir_delay(&dirac, 48_000);
            fixture_times.push(start.elapsed().as_secs_f64() * 1_000.0);
        }
        fixture_times.sort_by(f64::total_cmp);
        println!(
            "IR alignment (dirac_44100, {} taps): median {:.3} ms (passes {:?})",
            dirac.len(),
            fixture_times[2],
            fixture_times
        );

        let mut resampler_times = Vec::new();
        for _ in 0..5 {
            let mut resampler = NamResampler::new(48_000, 44_100).expect("resampler");
            let start = Instant::now();
            let _ = measure_resampler_delay(&mut resampler, 48_000);
            resampler_times.push(start.elapsed().as_secs_f64() * 1_000.0);
        }
        resampler_times.sort_by(f64::total_cmp);
        println!(
            "resampler alignment (48 kHz -> 44.1 kHz): median {:.3} ms (passes {:?})",
            resampler_times[2], resampler_times
        );
    }

    #[test]
    fn ir_failure_line_is_exact() {
        let engine = EngineShared::new();
        let align = ir_align_or_log(&engine, Err(BandLagError::NoClearCorrelationPeak));
        assert_eq!(align, 0);
        assert_eq!(
            engine.last_log().as_deref(),
            Some(
                "IR alignment not measured (no clear correlation peak); the dry signal is not aligned with the IR"
            )
        );
    }

    #[test]
    fn resampler_failure_line_is_exact() {
        let engine = EngineShared::new();
        let latency = resampler_latency_or_log(&engine, Err(BandLagError::PeakAtEdgeOfWindow), 12);
        assert_eq!(latency, 12);
        assert_eq!(
            engine.last_log().as_deref(),
            Some(
                "resampler delay not measured (peak at the edge of the search window); using NeuralAmpModeler-rs's figure of 12 samples"
            )
        );
    }
}
