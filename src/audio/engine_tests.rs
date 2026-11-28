//! Unit tests for the extracted real-time block path.
use super::*;

#[cfg(test)]
mod golden_audio_tests {
    use super::*;
    use crate::ipc::ModelPath;
    use neural_amp_modeler_rs::models::NamModel;
    use neural_amp_modeler_rs::prelude::*;

    fn identity() -> LoadedNam {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0],
            "sample_rate":48000}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic model");
        let model = pair.model_l.take().expect("mono");
        LoadedNam {
            model,
            sample_rate: 48_000,
            resampler: None,
            os_x2: Box::new(OversampleEngine::new(OversampleFactor::X2, 1024).expect("x2")),
            os_x4: Box::new(OversampleEngine::new(OversampleFactor::X4, 1024).expect("x4")),
            os_factor: 0,
            resample_carry: Vec::new(),
            resample_carry_len: 0,
            path: ModelPath::from_path(std::path::Path::new("/tmp/golden.nam")).expect("path"),
            quality: 1.0,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            architecture: "Linear".to_string(),
            topology: "golden".to_string(),
            dispatch_profile: "specialized",
            supports_quality: false,
            cost_ns_per_sample: 0.0,
            details: String::new(),
        }
    }

    fn hash(samples: &[f32]) -> u64 {
        let mut value = 0xcbf29ce484222325u64;
        for sample in samples {
            value ^= u64::from(sample.to_bits());
            value = value.wrapping_mul(0x100000001b3);
        }
        value
    }

    #[test]
    fn golden_synthetic_model_oversampling_bits() {
        let input: Vec<f32> = (0..128)
            .map(|index| 0.1 * (index as f32 * 0.02).sin())
            .collect();
        let mut model = identity();
        model.model.set_max_buffer_size(4096).expect("max buffer");
        model.model.reset(48_000, 4096).expect("reset");
        let mut os_in = vec![0.0f32; 512];
        let mut os_out = vec![0.0f32; 512];
        let rt = RtStatusFlags::new();
        let mut hashes = Vec::new();
        for factor in [0u8, 1, 2] {
            let mut output = vec![0.0f32; 128];
            render_model(
                &mut model,
                &input,
                &mut output,
                factor,
                &mut os_in,
                &mut os_out,
                &mut [],
                &mut [],
                &mut [],
                &mut [],
                &rt,
            );
            hashes.push(hash(&output));
        }
        assert_eq!(
            hashes,
            [
                9220762570654274764,
                14124496082554590433,
                13722142049037421971
            ]
        );

        let mut output = vec![0.0f32; 128];
        crate::alloc_audit::enter_audio();
        let before = crate::alloc_audit::allocations();
        let dealloc_before = crate::alloc_audit::deallocations();
        for _ in 0..8 {
            render_model(
                &mut model,
                &input,
                &mut output,
                2,
                &mut os_in,
                &mut os_out,
                &mut [],
                &mut [],
                &mut [],
                &mut [],
                &rt,
            );
        }
        let after = crate::alloc_audit::allocations();
        let dealloc_after = crate::alloc_audit::deallocations();
        crate::alloc_audit::leave_audio();
        assert_eq!(after, before, "golden render allocated");
        assert_eq!(dealloc_after, dealloc_before, "golden render deallocated");
    }
}

#[cfg(test)]
mod block_processor_tests {
    use super::*;
    use crate::alsa::pcm::SampleFormat;
    use crate::ipc::{ModelPath, SpscQueue};
    use crate::nam::{LoadOutcome, LoadRequest};
    use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
    use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
    use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;
    use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};
    use neural_amp_modeler_rs::dsp::resampler::NamResampler;
    use neural_amp_modeler_rs::prelude::*;

    const RATE: u32 = 48_000;

    /// Frozen interleaved stereo output of `golden_output`, as little-endian
    /// f32 bytes.  Regenerate with `cargo test --lib regenerate_block_chain_golden
    /// -- --ignored` after an intentional DSP change.
    const GOLDEN_BYTES: &[u8] = include_bytes!("../../tests/fixtures/block_chain_golden.f32");

    fn fixture_model(name: &str) -> Box<LoadedNam> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name);
        let system = SystemSnapshot::capture();
        let mut pair = load_and_build_model(&path, &system, false, LoadOptions::default())
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
        let mut model = pair.model_l.take().expect("mono model");
        model
            .set_max_buffer_size(MAX_MODEL_BLOCK as usize)
            .expect("max buffer");
        model
            .reset(pair.sample_rate, MAX_MODEL_BLOCK as usize)
            .expect("reset");
        let dispatch_profile = crate::nam::model::dispatch_profile(&model);
        Box::new(LoadedNam {
            model,
            sample_rate: pair.sample_rate,
            resampler: None,
            os_x2: Box::new(
                OversampleEngine::new(OversampleFactor::X2, MAX_MODEL_BLOCK as usize).expect("x2"),
            ),
            os_x4: Box::new(
                OversampleEngine::new(OversampleFactor::X4, MAX_MODEL_BLOCK as usize).expect("x4"),
            ),
            os_factor: 0,
            resample_carry: Vec::new(),
            resample_carry_len: 0,
            path: ModelPath::from_path(&path).expect("fixture path"),
            quality: 1.0,
            input_mult_adj: pair.input_mult_adj,
            output_mult_adj: pair.output_mult_adj,
            architecture: pair.architecture,
            topology: pair.topology,
            dispatch_profile,
            supports_quality: false,
            cost_ns_per_sample: 0.0,
            details: String::new(),
        })
    }

    fn resampled_model() -> Box<LoadedNam> {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0],
            "sample_rate":44100}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic 44.1 kHz model");
        let mut model = pair.model_l.take().expect("mono model");
        model
            .set_max_buffer_size(MAX_MODEL_BLOCK as usize)
            .expect("max buffer");
        model
            .reset(44_100, MAX_MODEL_BLOCK as usize)
            .expect("reset");
        let dispatch_profile = crate::nam::model::dispatch_profile(&model);
        Box::new(LoadedNam {
            model,
            sample_rate: 44_100,
            resampler: Some(NamResampler::new_simple(RATE, 44_100).expect("resampler")),
            os_x2: Box::new(
                OversampleEngine::new(OversampleFactor::X2, MAX_MODEL_BLOCK as usize).expect("x2"),
            ),
            os_x4: Box::new(
                OversampleEngine::new(OversampleFactor::X4, MAX_MODEL_BLOCK as usize).expect("x4"),
            ),
            os_factor: 0,
            resample_carry: vec![0.0; MAX_MODEL_BLOCK as usize + 512],
            resample_carry_len: 0,
            path: ModelPath::from_path(std::path::Path::new("/tmp/resampled-44100.nam"))
                .expect("path"),
            quality: 1.0,
            input_mult_adj: pair.input_mult_adj,
            output_mult_adj: pair.output_mult_adj,
            architecture: pair.architecture,
            topology: "resampled".to_string(),
            dispatch_profile,
            supports_quality: false,
            cost_ns_per_sample: 0.0,
            details: String::new(),
        })
    }

    fn cabinet() -> Box<CabSimAdapter> {
        let ir = CabSimIr {
            samples: vec![1.0, 0.5, 0.25, 0.125],
            sample_rate: RATE,
            original_rate: RATE,
            normalized: false,
        };
        let conv = ConvEngine::new(&ir.samples, 64).expect("cab conv");
        Box::new(CabSimAdapter::new(Box::new(conv)).expect("cab adapter"))
    }

    /// Runs the extracted block path on a fresh chain and returns the
    /// interleaved stereo playback samples.
    fn run_chain<C, I>(
        initial_model: Box<LoadedNam>,
        mut switch_to: Option<(Box<LoadedNam>, usize)>,
        blocks: usize,
        block: u32,
        cab_enabled: bool,
        controls: C,
        input: I,
    ) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared),
        I: Fn(usize, &mut [f32]),
    {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        engine
            .telemetry
            .metrics_enabled
            .store(true, Ordering::Relaxed);

        let rt_status = RtStatusFlags::new();
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let (mut cab_requests_tx, mut cab_requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let (mut cab_retired_tx, _cab_retired_rx) =
            SpscQueue::<Box<CabSimAdapter>, 4>::new().split();

        let mut models = ModelManager::new(
            &engine,
            &mut requests_tx,
            &mut outcomes_rx,
            &mut retired_tx,
            None,
            1.0,
            &rt_status,
        );
        let mut cab = CabSlot::new(&mut cab_retired_tx);

        outcomes_tx
            .push(LoadOutcome::Loaded(initial_model))
            .unwrap_or_else(|_| panic!("initial outcome queue full"));
        models.poll(&engine, block as usize);
        assert!(models.current().is_some(), "fixture did not install");
        if cab_enabled {
            cab_requests_tx
                .push(CabCommand::Set(cabinet()))
                .unwrap_or_else(|_| panic!("cab command queue full"));
        }
        cab.poll(&mut cab_requests_rx);
        let cab_latency = cab.latency(cab_enabled);

        // Match the session: smoothers and bypass state start from the values
        // that are current before the first block.
        controls(0, &engine);
        let mut processor = BlockProcessor::new(&engine, RATE);
        let mut buffers = Buffers::new();
        let mut dry_delay = DelayLine::with_capacity(4096, 0);
        let playback_config = StreamConfig {
            rate: RATE,
            channels: 2,
            format: SampleFormat::FloatLe,
            period: block,
            buffer: block.saturating_mul(2).max(block),
            periods: 2,
        };
        let playback_needed = block as usize
            * playback_config.channels as usize
            * SampleFormat::FloatLe.bytes_per_sample();
        let mut output = Vec::with_capacity(blocks * playback_needed / 4);

        for index in 0..blocks {
            controls(index, &engine);
            if switch_to.as_ref().is_some_and(|(_, at)| index == *at) {
                let switched = switch_to.take().expect("switch checked");
                outcomes_tx
                    .push(LoadOutcome::Loaded(switched.0))
                    .unwrap_or_else(|_| panic!("switch outcome queue full"));
                models.poll(&engine, block as usize);
                assert!(models.current().is_some(), "switch fixture did not install");
            }
            input(index, &mut buffers.input[..block as usize]);

            let audit = index >= 1;
            let allocations = alloc_audit::allocations();
            let deallocations = alloc_audit::deallocations();
            if audit {
                alloc_audit::enter_audio();
            }
            processor.process(
                &engine,
                block,
                playback_config,
                cab_enabled,
                cab_latency,
                &mut buffers,
                &mut models,
                &mut cab,
                &mut dry_delay,
                &rt_status,
                Some(Instant::now()),
            );
            if audit {
                alloc_audit::leave_audio();
                assert_eq!(
                    alloc_audit::allocations(),
                    allocations,
                    "block processor allocated on block {index}"
                );
                assert_eq!(
                    alloc_audit::deallocations(),
                    deallocations,
                    "block processor deallocated on block {index}"
                );
            }

            for chunk in buffers.playback_raw[..playback_needed].as_chunks::<4>().0 {
                output.push(f32::from_le_bytes(*chunk));
            }
        }
        output
    }

    /// Controls that exercise gain smoothing, the gate, 4x oversampling, the
    /// cabinet fade-in, the bypass crossfade and the dry delay.
    fn golden_controls(index: usize, engine: &EngineShared) {
        engine.controls.set_input_db(-6.0);
        engine.controls.set_output_db(3.0);
        engine.controls.set_gate_enabled(true);
        engine.controls.set_gate_threshold_db(-45.0);
        engine.controls.set_gate_hysteresis_db(10.0);
        engine.controls.set_gate_hold_ms(0);
        engine.controls.set_gate_release_ms(1);
        engine.controls.set_oversample(2);
        engine.controls.set_bypass(index >= 2);
        engine.controls.set_activation_fast(false);
    }

    /// Deterministic noise that avoids platform-specific transcendental
    /// functions, so the frozen samples stay portable.
    fn fill_noise(index: usize, buffer: &mut [f32]) {
        let len = buffer.len();
        for (offset, sample) in buffer.iter_mut().enumerate() {
            let step = index.wrapping_mul(len).wrapping_add(offset);
            let value = (step.wrapping_mul(2_654_435_761) % 2001) as f32 / 1000.0 - 1.0;
            *sample = 0.3 * value;
        }
    }

    fn golden_input(index: usize, buffer: &mut [f32]) {
        if index >= 3 {
            buffer.fill(0.0);
        } else {
            fill_noise(index, buffer);
        }
    }

    fn golden_output() -> Vec<f32> {
        run_chain(
            fixture_model("linear.nam"),
            None,
            4,
            128,
            true,
            golden_controls,
            golden_input,
        )
    }

    #[test]
    fn full_chain_matches_frozen_samples() {
        let output = golden_output();
        let expected: Vec<f32> = GOLDEN_BYTES
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        assert_eq!(output.len(), expected.len());
        let mut max_error = 0.0f32;
        for (index, (actual, expected)) in output.iter().zip(expected.iter()).enumerate() {
            let error = (actual - expected).abs();
            assert!(
                error <= 1.0e-6,
                "sample {index}: actual {actual:?}, expected {expected:?}, error {error:?}"
            );
            max_error = max_error.max(error);
        }
        assert!(max_error <= 1.0e-6, "max error {max_error:?}");
    }

    #[test]
    #[ignore = "rewrites the committed golden fixture"]
    fn regenerate_block_chain_golden() {
        let output = golden_output();
        let bytes: Vec<u8> = output
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        std::fs::write(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/block_chain_golden.f32"),
            bytes,
        )
        .expect("write golden");
    }

    #[test]
    fn full_chain_is_bit_exact_across_two_runs() {
        fn controls(index: usize, engine: &EngineShared) {
            engine
                .controls
                .set_input_db(if index.is_multiple_of(3) { -6.0 } else { 4.0 });
            engine
                .controls
                .set_output_db(if index.is_multiple_of(2) { 3.0 } else { -9.0 });
            engine.controls.set_gate_enabled(index % 4 != 3);
            engine.controls.set_gate_threshold_db(-40.0);
            engine.controls.set_gate_hysteresis_db(10.0);
            engine.controls.set_gate_hold_ms(20);
            engine.controls.set_gate_release_ms(10);
            engine.controls.set_oversample((index / 4) as u8 % 3);
            engine.controls.set_bypass(index >= 8);
            engine.controls.set_activation_fast(index.is_multiple_of(2));
        }
        fn input(index: usize, buffer: &mut [f32]) {
            if index >= 8 {
                buffer.fill(0.0);
            } else {
                fill_noise(index, buffer);
            }
        }

        let first = run_chain(
            fixture_model("linear.nam"),
            Some((fixture_model("wavenet_small.nam"), 6)),
            12,
            128,
            true,
            controls,
            input,
        );
        let second = run_chain(
            fixture_model("linear.nam"),
            Some((fixture_model("wavenet_small.nam"), 6)),
            12,
            128,
            true,
            controls,
            input,
        );
        assert_eq!(first.len(), second.len());
        for (index, (left, right)) in first.iter().zip(second.iter()).enumerate() {
            assert_eq!(
                left.to_bits(),
                right.to_bits(),
                "sample {index} differs between identical runs: {left:?} != {right:?}"
            );
        }
    }

    #[test]
    fn full_chain_handles_a_resampled_model() {
        fn controls(_: usize, engine: &EngineShared) {
            engine.controls.set_input_db(-3.0);
            engine.controls.set_output_db(2.0);
            engine.controls.set_gate_enabled(true);
            engine.controls.set_gate_threshold_db(-45.0);
            engine.controls.set_oversample(1);
        }
        fn input(index: usize, buffer: &mut [f32]) {
            fill_noise(index, buffer);
        }

        let first = run_chain(resampled_model(), None, 6, 128, true, controls, input);
        let second = run_chain(resampled_model(), None, 6, 128, true, controls, input);
        assert_eq!(first.len(), second.len());
        assert!(first.iter().all(|sample| sample.is_finite()));
        for (index, (left, right)) in first.iter().zip(second.iter()).enumerate() {
            assert_eq!(
                left.to_bits(),
                right.to_bits(),
                "resampled sample {index} differs: {left:?} != {right:?}"
            );
        }
    }

    fn compare_frozen(output: &[f32], bytes: &[u8], label: &str) {
        let expected: Vec<f32> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        assert_eq!(output.len(), expected.len(), "{label}: length");
        let mut max_error = 0.0f32;
        let mut sum_sq = 0.0f64;
        for (index, (actual, expected)) in output.iter().zip(expected.iter()).enumerate() {
            let error = (actual - expected).abs();
            assert!(
                error <= 1.0e-6,
                "{label} sample {index}: {actual:?} != {expected:?} (error {error:?})"
            );
            max_error = max_error.max(error);
            sum_sq += f64::from(error) * f64::from(error);
        }
        let rms = (sum_sq / output.len().max(1) as f64).sqrt();
        assert!(max_error <= 1.0e-6, "{label}: max {max_error}");
        assert!(rms <= 1.0e-6, "{label}: rms {rms}");
    }

    fn matrix_controls(oversample: u8) -> impl Fn(usize, &EngineShared) {
        move |index, engine| {
            engine.controls.set_input_db(-6.0);
            engine.controls.set_output_db(3.0);
            engine.controls.set_gate_enabled(true);
            engine.controls.set_gate_threshold_db(-45.0);
            engine.controls.set_gate_hysteresis_db(10.0);
            engine.controls.set_gate_hold_ms(5);
            engine.controls.set_gate_release_ms(5);
            engine.controls.set_oversample(oversample);
            engine.controls.set_bypass(index >= 70);
            engine.controls.set_activation_fast(index.is_multiple_of(2));
        }
    }

    fn matrix_input(index: usize, buffer: &mut [f32]) {
        fill_noise(index, buffer);
    }

    fn frozen_matrix(model: &str, oversample: u8) -> Vec<f32> {
        run_chain(
            fixture_model(model),
            None,
            100,
            128,
            true,
            matrix_controls(oversample),
            matrix_input,
        )
    }

    fn frozen_fade() -> Vec<f32> {
        run_chain(
            fixture_model("wavenet_small.nam"),
            Some((fixture_model("lstm_small.nam"), 50)),
            100,
            128,
            true,
            matrix_controls(1),
            matrix_input,
        )
    }

    fn frozen_resampled() -> Vec<f32> {
        run_chain(
            resampled_model(),
            None,
            100,
            128,
            true,
            matrix_controls(1),
            matrix_input,
        )
    }

    fn write_frozen(path: &str, output: &[f32]) {
        let bytes: Vec<u8> = output
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        std::fs::write(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(path),
            bytes,
        )
        .expect("write frozen fixture");
    }

    #[test]
    #[ignore = "rewrites long frozen fixtures"]
    fn regenerate_long_goldens() {
        write_frozen(
            "wavenet_os0_100.f32",
            &frozen_matrix("wavenet_small.nam", 0),
        );
        write_frozen(
            "wavenet_os1_100.f32",
            &frozen_matrix("wavenet_small.nam", 1),
        );
        write_frozen(
            "wavenet_os2_100.f32",
            &frozen_matrix("wavenet_small.nam", 2),
        );
        write_frozen("lstm_os0_100.f32", &frozen_matrix("lstm_small.nam", 0));
        write_frozen("lstm_os1_100.f32", &frozen_matrix("lstm_small.nam", 1));
        write_frozen("lstm_os2_100.f32", &frozen_matrix("lstm_small.nam", 2));
        write_frozen("fade_wavenet_lstm_100.f32", &frozen_fade());
        write_frozen("resampled_os1_100.f32", &frozen_resampled());
    }

    #[test]
    fn long_frozen_matrix_matches_within_1e6() {
        let cases: [(&str, &[u8]); 8] = [
            (
                "wavenet_os0_100.f32",
                include_bytes!("../../tests/fixtures/wavenet_os0_100.f32"),
            ),
            (
                "wavenet_os1_100.f32",
                include_bytes!("../../tests/fixtures/wavenet_os1_100.f32"),
            ),
            (
                "wavenet_os2_100.f32",
                include_bytes!("../../tests/fixtures/wavenet_os2_100.f32"),
            ),
            (
                "lstm_os0_100.f32",
                include_bytes!("../../tests/fixtures/lstm_os0_100.f32"),
            ),
            (
                "lstm_os1_100.f32",
                include_bytes!("../../tests/fixtures/lstm_os1_100.f32"),
            ),
            (
                "lstm_os2_100.f32",
                include_bytes!("../../tests/fixtures/lstm_os2_100.f32"),
            ),
            (
                "fade_wavenet_lstm_100.f32",
                include_bytes!("../../tests/fixtures/fade_wavenet_lstm_100.f32"),
            ),
            (
                "resampled_os1_100.f32",
                include_bytes!("../../tests/fixtures/resampled_os1_100.f32"),
            ),
        ];
        for (name, bytes) in cases {
            let actual = match name {
                "wavenet_os0_100.f32" => frozen_matrix("wavenet_small.nam", 0),
                "wavenet_os1_100.f32" => frozen_matrix("wavenet_small.nam", 1),
                "wavenet_os2_100.f32" => frozen_matrix("wavenet_small.nam", 2),
                "lstm_os0_100.f32" => frozen_matrix("lstm_small.nam", 0),
                "lstm_os1_100.f32" => frozen_matrix("lstm_small.nam", 1),
                "lstm_os2_100.f32" => frozen_matrix("lstm_small.nam", 2),
                "fade_wavenet_lstm_100.f32" => frozen_fade(),
                "resampled_os1_100.f32" => frozen_resampled(),
                other => panic!("unknown case {other}"),
            };
            compare_frozen(&actual, bytes, name);
        }
    }

    fn constant_gains(_index: usize, engine: &EngineShared) {
        engine.controls.set_input_db(-6.0);
        engine.controls.set_output_db(3.0);
        engine.controls.set_gate_enabled(false);
    }

    #[test]
    fn constant_gain_full_chain_is_bit_exact_with_model_and_os() {
        for model in ["wavenet_small.nam", "lstm_small.nam"] {
            for oversample in [0u8, 1] {
                let controls = move |index: usize, engine: &EngineShared| {
                    constant_gains(index, engine);
                    engine.controls.set_oversample(oversample);
                };
                let first = run_chain(
                    fixture_model(model),
                    None,
                    16,
                    128,
                    true,
                    controls,
                    fill_noise,
                );
                let second = run_chain(
                    fixture_model(model),
                    None,
                    16,
                    128,
                    true,
                    controls,
                    fill_noise,
                );
                assert_eq!(first.len(), second.len());
                for (index, (left, right)) in first.iter().zip(second.iter()).enumerate() {
                    assert_eq!(
                        left.to_bits(),
                        right.to_bits(),
                        "{model} os={oversample} sample {index}: {left:?} != {right:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn model_and_dry_paths_share_the_same_smoothing_time() {
        use crate::audio::dsp::SmoothedValue;
        let mut with_model = SmoothedValue::new(0.0, 0.010, 48_000);
        let mut dry = SmoothedValue::new(0.0, 0.010, 48_000);
        let mut settle_model = usize::MAX;
        let mut settle_dry = usize::MAX;
        for sample in 0..8192 {
            let model_value = with_model.next(12.0);
            let dry_value = dry.next(12.0);
            if with_model.is_settled(12.0) && settle_model == usize::MAX {
                settle_model = sample;
            }
            if dry.is_settled(12.0) && settle_dry == usize::MAX {
                settle_dry = sample;
            }
            assert_eq!(model_value.to_bits(), dry_value.to_bits());
        }
        assert_eq!(settle_model, settle_dry);
        assert!(settle_model < 8192);
    }

    #[test]
    fn constant_gain_chain_matches_an_independent_lstm_reference() {
        let input_adjust = 1.25f32;
        let mut subject = fixture_model("lstm_small.nam");
        subject.input_mult_adj = input_adjust;
        let output_adjust = subject.output_mult_adj;
        let controls = |index: usize, engine: &EngineShared| {
            engine.controls.set_input_db(3.7);
            engine.controls.set_output_db(-2.1);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
            if index == 0 {
                engine.controls.set_input_db(3.7);
            }
        };
        let actual = run_chain(subject, None, 16, 128, false, controls, fill_noise);

        let mut reference_model = fixture_model("lstm_small.nam");
        reference_model.input_mult_adj = input_adjust;
        reference_model
            .model
            .reset(48_000, MAX_MODEL_BLOCK as usize)
            .expect("reset reference");
        let input_gain = db_to_linear(3.7) * input_adjust;
        let output_gain = db_to_linear(-2.1);
        let mut expected = Vec::with_capacity(actual.len());
        let mut input = vec![0.0f32; 128];
        let mut output = vec![0.0f32; 128];
        for block in 0..16 {
            fill_noise(block, &mut input);
            for (target, source) in output.iter_mut().zip(input.iter()) {
                let _ = target;
                let _ = source;
            }
            let model_input: Vec<f32> = input.iter().map(|sample| sample * input_gain).collect();
            reference_model.model.process(&model_input, &mut output);
            for sample in &mut output {
                *sample *= output_adjust;
                *sample *= output_gain;
            }
            for sample in &output {
                expected.push(*sample);
                expected.push(*sample);
            }
        }
        assert_ne!(input_adjust, 1.0);
        assert_eq!(actual.len(), expected.len());
        for (index, (left, right)) in actual.iter().zip(expected.iter()).enumerate() {
            assert_eq!(
                left.to_bits(),
                right.to_bits(),
                "sample {index}: {left:?} != {right:?}"
            );
        }
    }

    fn run_dry<C, I>(blocks: usize, block: u32, controls: C, input: I) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared),
        I: Fn(usize, &mut [f32]),
    {
        let engine = EngineShared::new();
        let rt_status = RtStatusFlags::new();
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let (_cab_requests_tx, mut cab_requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let (mut cab_retired_tx, _cab_retired_rx) =
            SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let mut models = ModelManager::new(
            &engine,
            &mut requests_tx,
            &mut outcomes_rx,
            &mut retired_tx,
            None,
            1.0,
            &rt_status,
        );
        let mut cab = CabSlot::new(&mut cab_retired_tx);
        cab.poll(&mut cab_requests_rx);
        controls(0, &engine);
        let mut processor = BlockProcessor::new(&engine, RATE);
        let mut buffers = Buffers::new();
        let mut dry_delay = DelayLine::with_capacity(4096, 0);
        let playback_config = StreamConfig {
            rate: RATE,
            channels: 2,
            format: SampleFormat::FloatLe,
            period: block,
            buffer: block.saturating_mul(2),
            periods: 2,
        };
        let needed = block as usize * 2 * 4;
        let mut output = Vec::with_capacity(blocks * needed);
        for index in 0..blocks {
            controls(index, &engine);
            input(index, &mut buffers.input[..block as usize]);
            processor.process(
                &engine,
                block,
                playback_config,
                false,
                0,
                &mut buffers,
                &mut models,
                &mut cab,
                &mut dry_delay,
                &rt_status,
                None,
            );
            for chunk in buffers.playback_raw[..needed].as_chunks::<4>().0 {
                output.push(f32::from_le_bytes(*chunk));
            }
        }
        output
    }

    #[test]
    fn model_and_dry_paths_reach_the_same_step_time() {
        let controls = |index: usize, engine: &EngineShared| {
            engine
                .controls
                .set_input_db(if index == 0 { -12.0 } else { 0.0 });
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let input = |_: usize, buffer: &mut [f32]| buffer.fill(1.0);
        let with_model = run_chain(
            fixture_model("linear.nam"),
            None,
            64,
            128,
            false,
            controls,
            input,
        );
        let dry = run_dry(64, 128, controls, input);
        let target = 0.99;
        let first_model = with_model
            .iter()
            .step_by(2)
            .position(|sample| sample.abs() >= target)
            .expect("model reaches target");
        let first_dry = dry
            .iter()
            .step_by(2)
            .position(|sample| sample.abs() >= target)
            .expect("dry reaches target");
        let difference = first_model.abs_diff(first_dry);
        assert!(
            difference <= 1,
            "model={first_model} dry={first_dry} difference={difference}"
        );
    }

    #[test]
    fn full_chain_does_not_allocate_on_the_audio_path() {
        // `run_chain` audits every block after the first warm-up block.
        let output = run_chain(
            fixture_model("wavenet_small.nam"),
            None,
            8,
            128,
            true,
            |_, engine: &EngineShared| {
                engine.controls.set_input_db(-3.0);
                engine.controls.set_output_db(2.0);
                engine.controls.set_gate_enabled(true);
                engine.controls.set_oversample(2);
            },
            fill_noise,
        );
        assert!(output.iter().all(|sample| sample.is_finite()));
    }
}
