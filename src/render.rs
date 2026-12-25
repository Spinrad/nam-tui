//! Offline render of one WAV file through the session chain.
//!
//! This is the same `BlockProcessor` the live engine drives, with the model
//! and the cabinet installed before the first block and every time-dependent
//! control frozen.  It never opens ALSA, starts a thread or touches the
//! interface.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
use neural_amp_modeler_rs::dsp::utils::DelayLine;
use neural_amp_modeler_rs::prelude::*;

use crate::alsa::pcm::{SampleFormat, StreamConfig};
use crate::audio::buffers::Buffers;
use crate::audio::cab::{build_cab_adapter, CabSlot};
use crate::audio::engine::BlockProcessor;
use crate::audio::trace::NoTrace;
use crate::audio::{MAX_BLOCK, MAX_MODEL_BLOCK};
use crate::error::{AppError, Result};
use crate::ipc::{ModelPath, SpscQueue};
use crate::nam::loader::load_model_blocking;
use crate::nam::{LoadKind, LoadOutcome, LoadRequest, LoadedNam, ModelManager};
use crate::shared::EngineShared;
use crate::wav;

const RATE: u32 = 48_000;

/// What the offline render mode runs: one model over the selected channel of
/// one WAV file, with the settings of a session.
#[derive(Debug, Clone)]
pub struct RenderOptions {
    pub model: PathBuf,
    pub input: PathBuf,
    pub period: u32,
    pub input_channel: u32,
    pub ir: Option<PathBuf>,
    pub ir_normalize: bool,
    pub oversample: u8,
    pub input_db: f32,
    pub output_db: f32,
    pub quality: f32,
    pub bypass: bool,
    pub gate_enabled: bool,
    pub gate_threshold_db: f32,
    pub gate_hysteresis_db: f32,
    pub gate_hold_ms: u32,
    pub gate_release_ms: u32,
    pub activation_fast: bool,
    pub calibrate_input: bool,
    pub normalise_output: bool,
    pub interface_dbu: f32,
    pub raw_model_gains: bool,
}

/// What one render produced, including the known software latency of the
/// chain the live session would also report.
#[derive(Debug, Clone)]
pub struct RenderReport {
    pub output: Vec<f32>,
    pub frames: usize,
    pub resampler_latency_frames: u32,
    pub oversampling_latency_frames: u32,
    pub cabinet_latency_frames: u32,
    pub peak: f32,
    pub clipped: u64,
    pub input_mult_adj: f32,
    pub output_mult_adj: f32,
    pub calibrate_input: bool,
    pub normalise_output: bool,
}

impl RenderReport {
    /// The known software latency: resampler or oversampling, plus cabinet.
    pub fn latency_frames(&self) -> u32 {
        self.resampler_latency_frames
            .saturating_add(self.oversampling_latency_frames)
            .saturating_add(self.cabinet_latency_frames)
    }
}

/// Renders the selected channel of `options.input` and returns the processed
/// mono samples.  The caller writes them; this function never opens a device
/// and never writes settings.
#[expect(
    clippy::too_many_lines,
    reason = "the offline chain in order: read, freeze controls, load, install, then process every block"
)]
pub fn render_wav(options: &RenderOptions) -> Result<RenderReport> {
    if options.period < 8 {
        return Err(AppError::config("the period must be at least 8 frames"));
    }
    if options.period > MAX_BLOCK {
        return Err(AppError::config(format!(
            "the period exceeds the maximum block size ({MAX_BLOCK} frames)"
        )));
    }

    let input = wav::read_wav(&options.input, options.input_channel)
        .map_err(|error| AppError::cli(error.to_string()))?;
    if input.sample_rate != RATE {
        return Err(AppError::cli(format!(
            "{}: is {} Hz; nam-tui runs at 48000 Hz and does not resample",
            options.input.display(),
            input.sample_rate
        )));
    }
    crate::models::validate_model_path(&options.model)?;
    let model_path = ModelPath::from_path(&options.model)
        .expect("the validated model path fits the request limit");

    let engine = EngineShared::new();
    engine.loader_running.store(true, Ordering::Release);
    engine.loader_alive.store(true, Ordering::Release);
    engine.telemetry.sample_rate.store(RATE, Ordering::Relaxed);

    // Everything that would change with time is frozen: adaptive compute is
    // off, the slim override is automatic and the requested quality is
    // applied once by the blocking load below.
    let controls = &engine.controls;
    controls.set_input_db(options.input_db);
    controls.set_output_db(options.output_db);
    controls.set_quality(options.quality);
    controls.set_bypass(options.bypass);
    controls.set_gate_enabled(options.gate_enabled);
    controls.set_gate_threshold_db(options.gate_threshold_db);
    controls.set_gate_hysteresis_db(options.gate_hysteresis_db);
    controls.set_gate_hold_ms(options.gate_hold_ms);
    controls.set_gate_release_ms(options.gate_release_ms);
    controls.set_activation_fast(options.activation_fast);
    controls.set_oversample(options.oversample);
    controls.set_adaptive_mode(AdaptiveComputeMode::Off);
    controls.set_slim_override(SlimOverride::Auto);
    controls.set_cab_enabled(options.ir.is_some());
    let quality = controls.quality();
    let oversample = controls.oversample();

    // The live loader and audio threads set DAZ/FTZ before prewarming and
    // processing.  This render runs both on the calling thread, so it sets
    // them here through the same safe entry point the engine uses.
    neural_amp_modeler_rs::rt_hardening::set_ftz_daz();
    let precision = if controls.activation_fast() {
        neural_amp_modeler_rs::ActivationPrecision::Fast
    } else {
        neural_amp_modeler_rs::ActivationPrecision::Standard
    };
    neural_amp_modeler_rs::math::activations::set_activation_tls(precision);

    let system = SystemSnapshot::capture();
    let calibrate_input = options.calibrate_input && !options.raw_model_gains;
    let normalise_output = options.normalise_output && !options.raw_model_gains;
    let request = LoadRequest {
        path: model_path,
        quality,
        kind: LoadKind::User,
        calibrate_input,
        normalise_output,
        interface_dbu: options.interface_dbu,
    };
    let loaded = match load_model_blocking(&system, &engine, request, RATE, MAX_MODEL_BLOCK) {
        LoadOutcome::Loaded(loaded) => loaded,
        LoadOutcome::Failed { message, .. } => return Err(AppError::cli(message.display())),
    };
    let input_mult_adj = loaded.input_mult_adj;
    let output_mult_adj = loaded.output_mult_adj;
    let calibrate_input = loaded.calibrate_input;
    let normalise_output = loaded.normalise_output;
    let resampler_latency_frames = if loaded.resampler.is_some() {
        loaded.resampler_latency_frames
    } else {
        0
    };
    let oversampling_latency_frames = if loaded.resampler.is_some() {
        0
    } else {
        loaded.oversample_latency(oversample)
    };

    let rt_status = RtStatusFlags::new();
    let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
    let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
    let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
    let (mut cab_retired_tx, _cab_retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
    let mut models = ModelManager::new(
        &engine,
        &mut requests_tx,
        &mut outcomes_rx,
        &mut retired_tx,
        None,
        quality,
        &rt_status,
    );
    let mut cab = CabSlot::new(&mut cab_retired_tx);

    // Install the model before the first block: nothing was rendered dry, so
    // the manager starts without the first-model fade.
    assert!(
        outcomes_tx.push(LoadOutcome::Loaded(loaded)).is_ok(),
        "the model outcome queue has room"
    );
    models.poll(&engine, options.period as usize);
    assert!(
        models.current().is_some(),
        "the loaded model is installed before the first block"
    );

    if let Some(path) = &options.ir {
        let (adapter, ir_len, ir_align_samples) =
            build_cab_adapter(path, options.ir_normalize, RATE, &engine).map_err(AppError::cli)?;
        cab.install_active_for_render(adapter, ir_len, ir_align_samples);
    }
    let cab_enabled = controls.cab_enabled();
    let cabinet_latency_frames = cab.latency(cab_enabled);

    let mut processor = BlockProcessor::new(&engine, RATE);
    let mut buffers = Buffers::new();
    let mut dry_delay = DelayLine::with_capacity(4096, 0);
    let playback_config = StreamConfig {
        rate: RATE,
        channels: 1,
        format: SampleFormat::FloatLe,
        period: options.period,
        buffer: options.period.saturating_mul(2),
        periods: 2,
    };

    let frames = input.samples.len();
    let period = options.period as usize;
    let mut output = Vec::with_capacity(frames);
    for chunk in input.samples.chunks(period) {
        let block_frames = chunk.len() as u32;
        buffers.input[..block_frames as usize].copy_from_slice(chunk);
        processor.process(
            &engine,
            block_frames,
            playback_config,
            cab_enabled,
            cabinet_latency_frames,
            &mut buffers,
            &mut models,
            &mut cab,
            &mut dry_delay,
            &rt_status,
            &mut NoTrace,
        );
        let needed = block_frames as usize * 4;
        for bytes in buffers.playback_raw[..needed].as_chunks::<4>().0 {
            output.push(f32::from_le_bytes(*bytes));
        }
    }
    let peak = output
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
    let clipped = engine.telemetry.output_clips.load(Ordering::Relaxed);

    Ok(RenderReport {
        output,
        frames,
        resampler_latency_frames,
        oversampling_latency_frames,
        cabinet_latency_frames,
        peak,
        clipped,
        input_mult_adj,
        output_mult_adj,
        calibrate_input,
        normalise_output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::{Path, PathBuf};

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name)
    }

    fn temp_directory(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "nam-tui-render-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("create temp directory");
        path
    }

    fn synthetic_input(frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|step| {
                let value = (step.wrapping_mul(2_654_435_761) % 2001) as f32 / 1000.0 - 1.0;
                0.3 * value
            })
            .collect()
    }

    fn options(model: PathBuf, input: &Path) -> RenderOptions {
        RenderOptions {
            model,
            input: input.to_path_buf(),
            period: 128,
            input_channel: 0,
            ir: None,
            ir_normalize: false,
            oversample: 0,
            input_db: 0.0,
            output_db: 0.0,
            quality: 1.0,
            bypass: false,
            gate_enabled: false,
            gate_threshold_db: -60.0,
            gate_hysteresis_db: 10.0,
            gate_hold_ms: 100,
            gate_release_ms: 30,
            activation_fast: false,
            calibrate_input: true,
            normalise_output: true,
            interface_dbu: 12.0,
            raw_model_gains: false,
        }
    }

    fn write_input(path: &Path, samples: &[f32], rate: u32) {
        crate::wav::write_float32_mono(path, samples, rate).expect("write input");
    }

    fn assert_same_bits(actual: &[f32], expected: &[f32], context: &str) {
        assert_eq!(actual.len(), expected.len(), "{context}: length");
        for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "{context}: sample {index}: {actual:?} != {expected:?}"
            );
        }
    }

    #[test]
    fn two_renders_are_identical_to_the_bit() {
        let root = temp_directory("determinism");
        let input = root.join("input.wav");
        write_input(&input, &synthetic_input(2048), 48_000);
        let options = options(fixture("wavenet_small.nam"), &input);
        let first = render_wav(&options).expect("first render");
        let second = render_wav(&options).expect("second render");
        assert_eq!(first.frames, 2048);
        assert_eq!(first.frames, first.output.len());
        assert_same_bits(&first.output, &second.output, "determinism");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn period_64_and_128_give_the_same_output_without_cabinet_or_gate() {
        let root = temp_directory("period");
        let input = root.join("input.wav");
        write_input(&input, &synthetic_input(2048), 48_000);
        for name in ["linear.nam", "wavenet_small.nam", "lstm_small.nam"] {
            let model = fixture(name);
            let mut fast = options(model.clone(), &input);
            fast.period = 64;
            let mut slow = options(model, &input);
            slow.period = 128;
            let first = render_wav(&fast).unwrap_or_else(|error| panic!("{name}: {error}"));
            let second = render_wav(&slow).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_same_bits(&first.output, &second.output, name);
        }
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn period_64_and_128_give_the_same_output_with_cabinet_and_oversampling() {
        let root = temp_directory("period-cabinet-oversampling");
        let input = root.join("input.wav");
        let ir = root.join("ir.wav");
        write_input(&input, &synthetic_input(2048), 48_000);
        write_input(&ir, &[0.5, 0.25, -0.125, 0.0625], 48_000);
        let model = fixture("slimmable_container.nam");
        let mut fast = options(model.clone(), &input);
        fast.period = 64;
        fast.ir = Some(ir.clone());
        fast.oversample = 1;
        let mut slow = options(model, &input);
        slow.period = 128;
        slow.ir = Some(ir);
        slow.oversample = 1;
        let first = render_wav(&fast).expect("period 64 render");
        let second = render_wav(&slow).expect("period 128 render");
        assert_same_bits(&first.output, &second.output, "cabinet and oversampling");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    /// The render starts at the beginning of the file with no convolution
    /// history, so the cabinet must be at weight one from the first sample:
    /// the output is the bare model scaled by the IR (0.5 * delta), delayed
    /// only by the cabinet latency.  The convolution runs through an FFT, so
    /// the comparison uses the project's 1e-6 floating-point tolerance.
    #[test]
    fn the_cabinet_plays_from_the_first_sample() {
        let root = temp_directory("cabinet-first-sample");
        let input = root.join("input.wav");
        let ir = root.join("ir.wav");
        write_input(&input, &synthetic_input(512), 48_000);
        let mut ir_samples = vec![0.0f32; 4096];
        ir_samples[0] = 0.5;
        write_input(&ir, &ir_samples, 48_000);

        let mut with_ir = options(fixture("linear.nam"), &input);
        with_ir.ir = Some(ir);
        let mut without_ir = options(fixture("linear.nam"), &input);
        without_ir.ir = None;
        let with_report = render_wav(&with_ir).expect("render with IR");
        let without_report = render_wav(&without_ir).expect("render without IR");

        let latency = with_report.cabinet_latency_frames as usize;
        assert!(latency > 0, "the cabinet reports its partition latency");
        assert_ne!(without_report.output[0], 0.0);
        assert_eq!(with_report.output.len(), without_report.output.len());
        for (index, actual) in with_report.output.iter().enumerate() {
            let expected = if index < latency {
                0.0
            } else {
                without_report.output[index - latency] * 0.5
            };
            assert!(
                (actual - expected).abs() <= 1.0e-6,
                "sample {index}: {actual} != {expected}"
            );
        }
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn raw_model_gains_leave_out_the_loaded_calibration_literals() {
        let root = temp_directory("raw-gains");
        let input = root.join("input.wav");
        let source: Vec<f32> = [0.1f32, -0.2, 0.3, -0.4, 0.25, -0.05, 0.15, -0.35]
            .into_iter()
            .cycle()
            .take(64)
            .collect();
        write_input(&input, &source, 48_000);
        let calibrated = options(fixture("metadata_control.nam"), &input);
        let mut raw = calibrated.clone();
        raw.raw_model_gains = true;
        let calibrated_report = render_wav(&calibrated).expect("calibrated render");
        let raw_report = render_wav(&raw).expect("raw render");
        assert_same_bits(&raw_report.output, &source, "raw output is the input");

        // metadata_control.nam declares input_level_dbu 12 and loudness
        // -18.5, so the loader's table gives these two f32 multipliers.
        const INPUT_ADJ: f32 = f32::from_bits(0x3f80_000c); // 1.0000014
        const OUTPUT_ADJ: f32 = f32::from_bits(0x3f87_95a1); // 1.0592538
        let expected: Vec<f32> = source
            .iter()
            .map(|sample| (sample * INPUT_ADJ) * OUTPUT_ADJ)
            .collect();
        assert_same_bits(&calibrated_report.output, &expected, "calibrated output");
        for (sample, uncalibrated) in source.iter().zip(&calibrated_report.output) {
            assert_ne!(
                sample.to_bits(),
                uncalibrated.to_bits(),
                "the calibration factor is not 1"
            );
        }
        assert_eq!(
            calibrated_report.input_mult_adj.to_bits(),
            INPUT_ADJ.to_bits()
        );
        assert_eq!(
            calibrated_report.output_mult_adj.to_bits(),
            OUTPUT_ADJ.to_bits()
        );
        assert_eq!(raw_report.input_mult_adj, 1.0);
        assert_eq!(raw_report.output_mult_adj, 1.0);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn both_gain_switches_off_match_raw_model_gains_to_the_bit() {
        let root = temp_directory("gain-switches");
        let input = root.join("input.wav");
        let source: Vec<f32> = [0.1f32, -0.2, 0.3, -0.4, 0.25, -0.05, 0.15, -0.35]
            .into_iter()
            .cycle()
            .take(64)
            .collect();
        write_input(&input, &source, 48_000);
        let mut raw = options(fixture("metadata_control.nam"), &input);
        raw.raw_model_gains = true;
        let mut off = options(fixture("metadata_control.nam"), &input);
        off.calibrate_input = false;
        off.normalise_output = false;
        let raw_report = render_wav(&raw).expect("raw render");
        let off_report = render_wav(&off).expect("switches off render");
        assert_same_bits(&off_report.output, &raw_report.output, "off against raw");
        assert_eq!(off_report.input_mult_adj, 1.0);
        assert_eq!(off_report.output_mult_adj, 1.0);
        assert!(!off_report.calibrate_input);
        assert!(!off_report.normalise_output);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn refuses_a_file_that_is_not_48000_hz_with_the_exact_message() {
        let root = temp_directory("rate");
        let input = root.join("input.wav");
        write_input(&input, &synthetic_input(128), 44_100);
        let error = render_wav(&options(fixture("linear.nam"), &input)).expect_err("44.1 kHz");
        assert_eq!(
            error.to_string(),
            format!(
                "{}: is 44100 Hz; nam-tui runs at 48000 Hz and does not resample",
                input.display()
            )
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn report_returns_peak_and_clipped_samples() {
        let root = temp_directory("clips");
        let input = root.join("input.wav");
        let source: Vec<f32> = std::iter::repeat_n(0.5, 128).collect();
        write_input(&input, &source, 48_000);
        let mut clipped_options = options(fixture("linear.nam"), &input);
        clipped_options.input_db = 20.0;
        let report = render_wav(&clipped_options).expect("clipped render");
        assert_eq!(report.frames, 128);
        assert_eq!(report.peak, 1.0);
        assert_eq!(report.clipped, 128);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn period_outside_the_block_range_is_refused_and_the_bounds_are_accepted() {
        let root = temp_directory("period-bounds");
        let input = root.join("input.wav");
        write_input(&input, &synthetic_input(128), 48_000);
        let model = fixture("linear.nam");
        for (period, expected) in [
            (
                7,
                "Invalid configuration: the period must be at least 8 frames",
            ),
            (
                1025,
                "Invalid configuration: the period exceeds the maximum block size (1024 frames)",
            ),
        ] {
            let mut invalid = options(model.clone(), &input);
            invalid.period = period;
            assert_eq!(
                render_wav(&invalid)
                    .expect_err("period out of range")
                    .to_string(),
                expected
            );
        }
        for period in [8u32, 1024] {
            let mut valid = options(model.clone(), &input);
            valid.period = period;
            let report =
                render_wav(&valid).unwrap_or_else(|error| panic!("period {period}: {error}"));
            assert_eq!(report.frames, 128);
            assert_eq!(report.output.len(), 128);
        }
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn report_keeps_the_known_resampler_oversampling_and_cabinet_latency() {
        let root = temp_directory("latency");
        let input = root.join("input.wav");
        let ir = root.join("ir.wav");
        write_input(&input, &synthetic_input(256), 48_000);
        write_input(&ir, &[1.0, 0.5], 48_000);
        for (model, oversample, ir, check) in [
            ("linear.nam", 1u8, None, "oversampling"),
            ("linear.nam", 0, Some(ir.clone()), "cabinet"),
            ("linear_delay_0_pos_44100.nam", 0, None, "resampler"),
        ] {
            let mut options = options(fixture(model), &input);
            options.oversample = oversample;
            options.ir = ir.clone();
            let report = render_wav(&options).unwrap_or_else(|error| panic!("{check}: {error}"));
            let expected_latency = report
                .resampler_latency_frames
                .saturating_add(report.oversampling_latency_frames)
                .saturating_add(report.cabinet_latency_frames);
            assert_eq!(report.latency_frames(), expected_latency, "{check}");
            match check {
                "oversampling" => assert!(report.oversampling_latency_frames > 0),
                "cabinet" => assert!(report.cabinet_latency_frames > 0),
                "resampler" => assert!(report.resampler_latency_frames > 0),
                _ => unreachable!(),
            }
        }
        std::fs::remove_dir_all(root).expect("cleanup");
    }
}
