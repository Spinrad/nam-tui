//! Unit tests for the extracted real-time block path.
use super::*;
use crate::audio::trace::TraceStateCell;

#[cfg(test)]
mod golden_audio_tests {
    use super::*;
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
        LoadedNam::for_test(model, 48_000, None, std::path::Path::new("/tmp/golden.nam"))
            .with_topology("golden")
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
    use crate::alsa::pcm::{SampleFormat, Transfer};
    use crate::audio::cab::CabConvolver;
    use crate::audio::gate::{GateKind, GateSettings};
    use crate::audio::trace::NoTrace;
    use crate::ipc::SpscQueue;
    use crate::nam::{LoadOutcome, LoadRequest};
    use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;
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
        Box::new(
            LoadedNam::for_test(
                model,
                pair.sample_rate,
                Some(MAX_MODEL_BLOCK as usize),
                &path,
            )
            .with_os_window(MAX_MODEL_BLOCK as usize)
            .with_architecture(pair.architecture)
            .with_topology(&pair.topology)
            .with_dispatch_profile(dispatch_profile)
            .with_calibration(pair.input_mult_adj, pair.output_mult_adj),
        )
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
        Box::new(
            LoadedNam::for_test(
                model,
                44_100,
                Some(MAX_MODEL_BLOCK as usize),
                std::path::Path::new("/tmp/resampled-44100.nam"),
            )
            .with_os_window(MAX_MODEL_BLOCK as usize)
            .with_resampler(
                NamResampler::new_simple(RATE, 44_100).expect("resampler"),
                12,
            )
            .with_resample_carry(MAX_MODEL_BLOCK as usize + 512)
            .with_architecture(pair.architecture)
            .with_topology("resampled")
            .with_dispatch_profile(dispatch_profile)
            .with_calibration(pair.input_mult_adj, pair.output_mult_adj),
        )
    }

    fn cabinet() -> Box<CabConvolver> {
        let ir = CabSimIr {
            samples: vec![1.0, 0.5, 0.25, 0.125],
            sample_rate: RATE,
            original_rate: RATE,
            normalized: false,
        };
        Box::new(CabConvolver::new(&ir.samples).expect("cab adapter"))
    }

    fn linear_model(path: &str, input_mult_adj: f32, output_mult_adj: f32) -> Box<LoadedNam> {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0],
            "sample_rate":48000}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic linear model");
        let mut model = pair.model_l.take().expect("mono model");
        model
            .set_max_buffer_size(MAX_MODEL_BLOCK as usize)
            .expect("max buffer");
        model.reset(RATE, MAX_MODEL_BLOCK as usize).expect("reset");
        Box::new(
            LoadedNam::for_test(
                model,
                RATE,
                Some(MAX_MODEL_BLOCK as usize),
                std::path::Path::new(path),
            )
            .with_calibration(input_mult_adj, output_mult_adj),
        )
    }

    /// Runs the extracted block path on a fresh chain and returns the
    /// interleaved stereo playback samples.
    fn run_chain<C, I>(
        initial_model: Box<LoadedNam>,
        switch_to: Option<(Box<LoadedNam>, usize)>,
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
        run_chain_inner(
            Some(initial_model),
            switch_to,
            blocks,
            block,
            cab_enabled,
            controls,
            input,
            |_, _| {},
        )
    }

    /// Same as [`run_chain`] with the cabinet installed already active, the
    /// way the offline render installs it.
    fn run_chain_with_active_cab<C, I>(
        initial_model: Box<LoadedNam>,
        switch_to: Option<(Box<LoadedNam>, usize)>,
        blocks: usize,
        block: u32,
        controls: C,
        input: I,
    ) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared),
        I: Fn(usize, &mut [f32]),
    {
        run_chain_inner_mode(
            Some(initial_model),
            switch_to,
            blocks,
            block,
            true,
            true,
            controls,
            input,
            |_, _| {},
        )
    }

    /// Same as [`run_chain`], starting without a model when `initial_model` is
    /// `None`, and passing every block's buffers to `observe` after it ran.
    #[expect(
        clippy::too_many_arguments,
        reason = "test helper mirrors the session inputs; grouping them would hide which control each test sets"
    )]
    fn run_chain_inner<C, I, O>(
        initial_model: Option<Box<LoadedNam>>,
        switch_to: Option<(Box<LoadedNam>, usize)>,
        blocks: usize,
        block: u32,
        cab_enabled: bool,
        controls: C,
        input: I,
        observe: O,
    ) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared),
        I: Fn(usize, &mut [f32]),
        O: FnMut(usize, &Buffers),
    {
        run_chain_inner_mode(
            initial_model,
            switch_to,
            blocks,
            block,
            cab_enabled,
            false,
            controls,
            input,
            observe,
        )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "test helper mirrors the session inputs; grouping them would hide which control each test sets"
    )]
    fn run_chain_inner_mode<C, I, O>(
        initial_model: Option<Box<LoadedNam>>,
        mut switch_to: Option<(Box<LoadedNam>, usize)>,
        blocks: usize,
        block: u32,
        cab_enabled: bool,
        cab_active: bool,
        controls: C,
        input: I,
        mut observe: O,
    ) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared),
        I: Fn(usize, &mut [f32]),
        O: FnMut(usize, &Buffers),
    {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);

        let rt_status = RtStatusFlags::new();
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let (mut cab_requests_tx, mut cab_requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let (mut cab_retired_tx, _cab_retired_rx) =
            SpscQueue::<Box<CabConvolver>, 4>::new().split();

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

        if let Some(initial_model) = initial_model {
            outcomes_tx
                .push(LoadOutcome::Loaded(initial_model))
                .unwrap_or_else(|_| panic!("initial outcome queue full"));
            models.poll(&engine, block as usize);
            assert!(models.current().is_some(), "fixture did not install");
        } else {
            assert!(
                models.current().is_none(),
                "fixture did not start without a model"
            );
        }
        if cab_enabled {
            if cab_active {
                cab.install_active_for_render(cabinet(), 0);
            } else {
                cab_requests_tx
                    .push(CabCommand::Set {
                        ir_align_samples: 0,
                        convolver: cabinet(),
                    })
                    .unwrap_or_else(|_| panic!("cab command queue full"));
            }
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
            transfer: Transfer::Rw,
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
                &mut NoTrace,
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
            observe(index, &buffers);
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
        engine.controls.set_gate_kind(GateKind::NamTui);
        engine.controls.set_gate_hysteresis_db(10.0);
        engine.controls.set_gate_release_auto(false);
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
    fn muted_output_is_exact_silence_while_the_model_keeps_processing() {
        fn controls(_: usize, engine: &EngineShared) {
            engine.controls.set_input_db(0.0);
            engine.controls.set_output_muted();
            engine.controls.set_gate_enabled(false);
            engine.controls.set_bypass(false);
            engine.controls.set_oversample(0);
        }
        let output = run_chain(
            fixture_model("wavenet_small.nam"),
            None,
            4,
            128,
            false,
            controls,
            fill_noise,
        );
        assert!(
            output.iter().all(|sample| *sample == 0.0),
            "muted output is not silence: {output:?}"
        );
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
            engine.controls.set_gate_kind(GateKind::NamTui);
            engine.controls.set_gate_hysteresis_db(10.0);
            engine.controls.set_gate_release_auto(false);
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
            engine.controls.set_gate_kind(GateKind::NamTui);
            engine.controls.set_gate_hysteresis_db(10.0);
            engine.controls.set_gate_release_auto(false);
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

    #[test]
    fn settled_input_and_output_gains_scale_a_calibrated_linear_model_by_the_literal_product() {
        let mut model = fixture_model("linear.nam");
        model.input_mult_adj = 1.5;
        let controls = |index: usize, engine: &EngineShared| {
            engine
                .controls
                .set_input_db(if index == 0 { 0.0 } else { 6.0 });
            engine
                .controls
                .set_output_db(if index == 0 { 0.0 } else { -6.0 });
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let output = run_chain(model, None, 64, 128, false, controls, |_, buffer| {
            buffer.fill(0.5);
        });
        // Block 1 is still smoothing: the symmetric +6/-6 dB ramps cancel,
        // and only the 1.5 input calibration remains in the product.
        let first = 128 * 2;
        assert!(
            (output[first] - 0.75).abs() <= 1.0e-5,
            "smoothing sample: {}",
            output[first]
        );
        assert!(
            (output[first + 1] - 0.75).abs() <= 1.0e-5,
            "smoothing right sample: {}",
            output[first + 1]
        );
        // The huge tail is settled at the gain targets.
        for (index, sample) in output[output.len() - 256..].iter().enumerate() {
            assert!(
                (sample - 0.75).abs() <= 1.0e-5,
                "settled sample {index}: {sample}"
            );
        }
    }

    #[test]
    fn settled_input_and_output_gains_scale_the_dry_path_by_the_literal_product() {
        let controls = |index: usize, engine: &EngineShared| {
            engine
                .controls
                .set_input_db(if index == 0 { 0.0 } else { 6.0 });
            engine
                .controls
                .set_output_db(if index == 0 { 0.0 } else { -6.0 });
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let output = run_dry(64, 128, controls, |_, buffer| buffer.fill(0.5));
        let first = 128 * 2;
        assert!(
            (output[first] - 0.5).abs() <= 1.0e-5,
            "smoothing sample: {}",
            output[first]
        );
        for (index, sample) in output[output.len() - 256..].iter().enumerate() {
            assert!(
                (sample - 0.5).abs() <= 1.0e-5,
                "settled sample {index}: {sample}"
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
            SpscQueue::<Box<CabConvolver>, 4>::new().split();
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
            transfer: Transfer::Rw,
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
                &mut NoTrace,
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
    fn outgoing_model_follows_the_same_smoothed_input_gain_during_a_crossfade() {
        let old = linear_model("/tmp/old.nam", 1.5, 1.0);
        let new = linear_model("/tmp/new.nam", 0.5, 1.0);
        let controls = |index: usize, engine: &EngineShared| {
            engine
                .controls
                .set_input_db(if index < 2 { 0.0 } else { 6.0 });
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let mut new_inputs = Vec::new();
        let mut old_inputs = Vec::new();
        let _ = run_chain_inner(
            Some(old),
            Some((new, 2)),
            3,
            128,
            false,
            controls,
            |_, buffer| buffer.fill(1.0),
            |index, buffers| {
                if index == 2 {
                    new_inputs.extend_from_slice(&buffers.model_input[..128]);
                    old_inputs.extend_from_slice(&buffers.fade_input[..128]);
                }
            },
        );

        // The gain starts moving to +6 dB during the fade.  The incoming
        // model sees the smoothed gain times its input calibration of 0.5.
        let new_expected = [
            (0usize, 0.500_719_3f32),
            (1, 0.501_438_1),
            (63, 0.545_025_5),
            (127, 0.587_745_7),
        ];
        for (index, expected) in new_expected {
            let actual = new_inputs[index];
            assert!(
                (actual - expected).abs() <= 1.0e-5,
                "incoming sample {index}: {actual} != {expected}"
            );
        }

        // The outgoing model follows the same ramp times its calibration of
        // 1.5, instead of jumping to the target gain.
        let old_expected = [
            (0usize, 1.502_157_9f32),
            (1, 1.504_314_4),
            (63, 1.635_076_4),
            (127, 1.763_237),
        ];
        for (index, expected) in old_expected {
            let actual = old_inputs[index];
            assert!(
                (actual - expected).abs() <= 1.0e-5,
                "outgoing sample {index}: {actual} != {expected}"
            );
        }
    }

    #[test]
    fn first_model_fade_continues_the_ramp_with_a_resampler() {
        assert_first_model_fade_continues_the_ramp(resampled_fixture_model(), 0);
    }

    #[test]
    fn first_model_fade_continues_the_ramp_with_oversampling() {
        let model = linear_model("/tmp/first-fade-os.nam", 1.0, 2.0);
        assert_first_model_fade_continues_the_ramp(model, 1);
    }

    #[test]
    fn first_model_fade_continues_the_ramp_without_latency() {
        let model = linear_model("/tmp/first-fade-zero.nam", 1.0, 2.0);
        assert_first_model_fade_continues_the_ramp(model, 0);
    }

    fn assert_first_model_fade_continues_the_ramp(model: Box<LoadedNam>, oversample: u8) {
        // The model scales the ramp by input_mult_adj * output_mult_adj, so
        // its output advances by at most that slope per frame.  A mix of the
        // dry ramp and the model cannot fall back by more than that slope; a
        // latency jump is a multiple of the chain latency, far above it.
        let model_slope = model.input_mult_adj * model.output_mult_adj;
        let controls = move |_: usize, engine: &EngineShared| {
            engine.controls.set_input_db(0.0);
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(oversample);
        };
        let output = run_chain_inner(
            None,
            Some((model, 2)),
            6,
            128,
            false,
            controls,
            |index, buffer| {
                let start = index * buffer.len();
                for (offset, sample) in buffer.iter_mut().enumerate() {
                    *sample = (start + offset) as f32 * 1.0e-4;
                }
            },
            |_, _| {},
        );
        let fade_start = 2 * 128;
        let slope = 1.0e-4f32;
        let expected = fade_start as f32 * slope;
        let first = output[2 * fade_start];
        assert_eq!(
            first.to_bits(),
            expected.to_bits(),
            "the first fade sample is {first}, not the undelayed input {expected}"
        );
        let mut previous = output[2 * (fade_start - 1)] / slope;
        for frame in fade_start..fade_start + 480 {
            let current = output[2 * frame] / slope;
            assert!(
                current >= previous - model_slope,
                "the fade rewinds at frame {frame}: {current} < {previous} - {model_slope}"
            );
            previous = current;
        }
    }

    #[test]
    fn first_model_fade_dry_lines_up_with_the_model_input_before_an_active_cabinet() {
        let model = linear_model("/tmp/first-fade-cab.nam", 1.0, 1.0);
        let controls = |_: usize, engine: &EngineShared| {
            engine.controls.set_input_db(0.0);
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let mut fade = Vec::new();
        let mut model_input = Vec::new();
        let _ = run_chain_inner(
            None,
            Some((model, 2)),
            4,
            128,
            true,
            controls,
            |index, buffer| {
                buffer.fill(0.0);
                if index == 2 {
                    buffer[10] = 1.0;
                }
            },
            |index, buffers| {
                if index == 2 {
                    fade.extend_from_slice(&buffers.fade_output[..128]);
                    model_input.extend_from_slice(&buffers.model_input[..128]);
                }
            },
        );
        let peak_index = |samples: &[f32]| -> usize {
            samples
                .iter()
                .enumerate()
                .max_by(|left, right| {
                    left.1
                        .abs()
                        .partial_cmp(&right.1.abs())
                        .expect("finite samples")
                })
                .map(|(index, _)| index)
                .expect("non-empty samples")
        };
        assert_eq!(peak_index(&fade), 10, "fade dry peak");
        assert_eq!(peak_index(&model_input), 10, "model input peak");
        assert_eq!(fade[10], 1.0);
        assert_eq!(model_input[10], 1.0);
    }

    #[test]
    fn first_model_fade_without_latency_keeps_its_bits() {
        let model = linear_model("/tmp/first-bits.nam", 1.0, 2.0);
        let controls = |_: usize, engine: &EngineShared| {
            engine.controls.set_input_db(0.0);
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let output = run_chain_inner(
            None,
            Some((model, 2)),
            8,
            128,
            false,
            controls,
            |_, buffer| buffer.fill(0.25),
            |_, _| {},
        );
        let mut hash = 0xcbf29ce484222325u64;
        for sample in &output {
            hash ^= u64::from(sample.to_bits());
            hash = hash.wrapping_mul(0x100000001b3);
        }
        assert_eq!(
            hash, 13_731_899_925_238_082_811,
            "the zero-latency fade changed its bits"
        );
    }

    fn resampled_fixture_model() -> Box<LoadedNam> {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models/linear_delay_0_pos_44100.nam");
        let system = SystemSnapshot::capture();
        let mut pair = load_and_build_model(&path, &system, false, LoadOptions::default())
            .unwrap_or_else(|error| panic!("44.1 kHz fixture: {error:#}"));
        let max_block = crate::audio::MAX_MODEL_BLOCK as usize;
        let mut model = pair.model_l.take().expect("mono model");
        model.set_max_buffer_size(max_block).expect("max buffer");
        model.reset(pair.sample_rate, max_block).expect("reset");
        let dispatch_profile = crate::nam::model::dispatch_profile(&model);
        let mut resampler = NamResampler::new_simple(RATE, pair.sample_rate).expect("resampler");
        let latency = crate::audio::align::measure_resampler_delay(&mut resampler, RATE)
            .unwrap_or_else(|_| resampler.latency_samples(RATE));
        resampler.reset();
        Box::new(
            LoadedNam::for_test(model, pair.sample_rate, Some(max_block), &path)
                .with_os_window(max_block)
                .with_resampler(resampler, latency)
                .with_resample_carry(max_block + 512)
                .with_architecture(pair.architecture)
                .with_topology(&pair.topology)
                .with_dispatch_profile(dispatch_profile)
                .with_calibration(1.0, 1.0),
        )
    }

    #[test]
    fn first_model_fades_in_from_the_dry_signal_when_the_sound_is_playing() {
        let model = linear_model("/tmp/first.nam", 1.0, 2.0);
        let controls = |_: usize, engine: &EngineShared| {
            engine.controls.set_input_db(0.0);
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let output = run_chain_inner(
            None,
            Some((model, 2)),
            8,
            128,
            false,
            controls,
            |_, buffer| buffer.fill(0.25),
            |_, _| {},
        );
        // Two dry blocks pass the input at unity gain before the model
        // installs at block 2; the fade then runs over 480 samples.
        assert_eq!(output[0], 0.25);
        assert_eq!(output[2 * 255], 0.25);
        let fade_start = 2 * 128;
        let expected = [
            (0usize, 0.25f32),
            (1, 0.250_520_83),
            (240, 0.375),
            (479, 0.499_479_17),
            (480, 0.5),
        ];
        for (sample, expected) in expected {
            let actual = output[2 * (fade_start + sample)];
            assert!(
                (actual - expected).abs() <= 1.0e-5,
                "fade sample {sample}: {actual} != {expected}"
            );
        }
    }

    #[test]
    fn first_model_fade_follows_a_moving_input_gain() {
        let model = linear_model("/tmp/first-gain.nam", 1.0, 2.0);
        let controls = |index: usize, engine: &EngineShared| {
            engine
                .controls
                .set_input_db(if index < 2 { 0.0 } else { 6.0 });
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let output = run_chain_inner(
            None,
            Some((model, 2)),
            8,
            128,
            false,
            controls,
            |_, buffer| buffer.fill(0.25),
            |_, _| {},
        );
        let fade_start = 2 * 128;
        // The input gain moves to +6 dB during the fade, so both the dry
        // source and the model see the same per-sample smoothed gain.
        let expected = [
            (0usize, 0.250_359_65f32),
            (1, 0.251_241_4),
            (64, 0.309_236_6),
            (240, 0.492_546_96),
            (479, 0.772_947_25),
            (480, 0.774_162_53),
        ];
        for (sample, expected) in expected {
            let actual = output[2 * (fade_start + sample)];
            assert!(
                (actual - expected).abs() <= 1.0e-5,
                "fade sample {sample}: {actual} != {expected}"
            );
        }
    }

    #[test]
    fn first_model_fade_at_a_settled_non_unity_input_gain() {
        let model = linear_model("/tmp/first-settled.nam", 1.0, 2.0);
        let controls = |_: usize, engine: &EngineShared| {
            engine.controls.set_input_db(6.0);
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let output = run_chain_inner(
            None,
            Some((model, 2)),
            8,
            128,
            false,
            controls,
            |_, buffer| buffer.fill(0.25),
            |_, _| {},
        );
        let fade_start = 2 * 128;
        assert!(
            (output[0] - 0.498_815_6).abs() <= 1.0e-5,
            "dry block: {}",
            output[0]
        );
        let expected = [
            (0usize, 0.498_815_6f32),
            (1, 0.499_854_77),
            (240, 0.748_223_4),
            (479, 0.996_592_04),
            (480, 0.997_631_2),
        ];
        for (sample, expected) in expected {
            let actual = output[2 * (fade_start + sample)];
            assert!(
                (actual - expected).abs() <= 1.0e-5,
                "fade sample {sample}: {actual} != {expected}"
            );
        }
    }

    #[test]
    fn first_model_installed_before_the_first_block_starts_without_a_fade() {
        let model = linear_model("/tmp/early.nam", 1.0, 2.0);
        assert_eq!(model.output_mult_adj, 2.0);
        let controls = |_: usize, engine: &EngineShared| {
            engine.controls.set_input_db(0.0);
            engine.controls.set_output_db(0.0);
            engine.controls.set_gate_enabled(false);
            engine.controls.set_oversample(0);
        };
        let output = run_chain_inner(
            Some(model),
            None,
            2,
            128,
            false,
            controls,
            |_, buffer| buffer.fill(0.25),
            |_, _| {},
        );
        for sample in 0..128 {
            let actual = output[2 * sample];
            assert!(
                (actual - 0.5).abs() <= 1.0e-6,
                "first block sample {sample}: {actual} != 0.5"
            );
        }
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

    /// The offline WAV path must produce exactly the same samples as
    /// `run_chain` for the same input, model, cabinet and controls.
    #[test]
    fn offline_wav_path_matches_run_chain() {
        use crate::render::{render_wav, RenderOptions};
        use crate::wav::write_float32_mono;

        let root = std::env::temp_dir().join(format!("nam-tui-ww1-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("temp dir");
        let input_path = root.join("input.wav");
        let ir_path = root.join("ir.wav");
        let block = 128u32;
        let blocks = 16usize;

        let mut samples = Vec::with_capacity(blocks * block as usize);
        let mut buffer = vec![0.0f32; block as usize];
        for index in 0..blocks {
            fill_noise(index, &mut buffer);
            samples.extend_from_slice(&buffer);
        }
        write_float32_mono(&input_path, &samples, 48_000).expect("write input");
        write_float32_mono(&ir_path, &[1.0, 0.5, 0.25, 0.125], 48_000).expect("write ir");

        let cases = [
            ("linear.nam", 0u8, false),
            ("linear.nam", 0, true),
            ("linear.nam", 1, false),
            ("linear.nam", 1, true),
            ("wavenet_small.nam", 0, false),
            ("wavenet_small.nam", 0, true),
            ("wavenet_small.nam", 1, false),
            ("wavenet_small.nam", 1, true),
            ("lstm_small.nam", 0, false),
            ("lstm_small.nam", 0, true),
            ("lstm_small.nam", 1, false),
            ("lstm_small.nam", 1, true),
        ];
        for (model, oversample, cab) in cases {
            let controls = move |_: usize, engine: &EngineShared| {
                engine.controls.set_input_db(-6.0);
                engine.controls.set_output_db(3.0);
                engine.controls.set_gate_enabled(true);
                engine.controls.set_gate_threshold_db(-45.0);
                engine.controls.set_gate_kind(GateKind::NamTui);
                engine.controls.set_gate_hysteresis_db(10.0);
                engine.controls.set_gate_release_auto(false);
                engine.controls.set_gate_hold_ms(5);
                engine.controls.set_gate_release_ms(5);
                engine.controls.set_oversample(oversample);
                engine.controls.set_bypass(false);
                engine.controls.set_activation_fast(false);
            };
            let expected = if cab {
                run_chain_with_active_cab(
                    fixture_model(model),
                    None,
                    blocks,
                    block,
                    controls,
                    fill_noise,
                )
            } else {
                run_chain(
                    fixture_model(model),
                    None,
                    blocks,
                    block,
                    false,
                    controls,
                    fill_noise,
                )
            };
            let expected_left: Vec<f32> = expected.iter().step_by(2).copied().collect();
            let model_path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/models")
                .join(model);
            let options = RenderOptions {
                model: model_path,
                input: input_path.clone(),
                period: block,
                input_channel: 0,
                ir: cab.then(|| ir_path.clone()),
                ir_normalize: crate::irs::IrNormalize::Off,
                oversample,
                input_db: -6.0,
                output_db: 3.0,
                quality: 1.0,
                bypass: false,
                gate: GateSettings {
                    enabled: true,
                    kind: GateKind::NamTui,
                    threshold_db: -45.0,
                    hysteresis_db: 10.0,
                    hold_ms: 5,
                    release_ms: 5,
                    release_auto: false,
                    ..GateSettings::default()
                },
                activation_fast: false,
                calibrate_input: true,
                output_mode: OutputMode::Normalized,
                interface_dbu: 12.0,
                raw_model_gains: false,
            };
            let report = render_wav(&options).expect("offline render");
            assert_eq!(report.frames, blocks * block as usize);
            let actual = report.output;
            assert_eq!(actual.len(), expected_left.len());
            let mut differing = 0usize;
            for (index, (left, right)) in actual.iter().zip(&expected_left).enumerate() {
                if left.to_bits() != right.to_bits() {
                    differing += 1;
                    if differing <= 5 {
                        eprintln!(
                            "{model} os={oversample} cab={cab} diff at {index}: offline {left:?} ({:#010x}) run_chain {right:?} ({:#010x})",
                            left.to_bits(),
                            right.to_bits()
                        );
                    }
                }
            }
            assert_eq!(
                differing, 0,
                "{model} os={oversample} cab={cab}: {differing} samples differ"
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod transitions_tests {
    use super::*;
    use crate::alloc_audit;
    use crate::alsa::pcm::{SampleFormat, Transfer};
    use crate::audio::cab::CabConvolver;
    use crate::audio::gate::{GateKind, GatePosition, GateSettings, GateState};
    use crate::audio::trace::{FakeClock, NoTrace, RingTrace, StopReason, Tracer};
    use crate::ipc::{Producer, SpscQueue};
    use crate::nam::{LoadOutcome, LoadRequest};
    use neural_amp_modeler_rs::dsp::resampler::NamResampler;
    use neural_amp_modeler_rs::prelude::*;

    const RATE: u32 = 48_000;
    const BLOCK: u32 = 128;

    fn identity() -> Box<LoadedNam> {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0],
            "sample_rate":48000}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic model");
        let mut model = pair.model_l.take().expect("mono");
        model.set_max_buffer_size(4096).expect("max");
        model.reset(RATE, 4096).expect("reset");
        Box::new(
            LoadedNam::for_test(
                model,
                RATE,
                Some(4096),
                std::path::Path::new("/tmp/audit.nam"),
            )
            .with_topology("audit"),
        )
    }

    /// A cabinet whose IR starts after `start` samples of silence.
    fn cabinet_starting_at(start: usize) -> Box<CabConvolver> {
        let mut ir = vec![0.0f32; (start + 1).max(128)];
        ir[start] = 1.0;
        Box::new(CabConvolver::new(&ir).expect("convolver"))
    }

    fn cabinet() -> Box<CabConvolver> {
        cabinet_starting_at(64)
    }

    /// Same order as `run_loop`: polls and latency, then `process`.
    /// Returns the left playback channel.
    fn run<C, I>(blocks: usize, controls: C, input: I) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared, &mut Producer<CabCommand, 2>),
        I: Fn(usize, &mut [f32]),
    {
        run_with_model(identity(), blocks, controls, input)
    }

    /// Same as [`run`] with an explicit model.
    fn run_with_model<C, I>(model: Box<LoadedNam>, blocks: usize, controls: C, input: I) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared, &mut Producer<CabCommand, 2>),
        I: Fn(usize, &mut [f32]),
    {
        run_with_model_inner(
            model,
            blocks,
            controls,
            input,
            false,
            |_, _, _| {},
            &mut NoTrace,
        )
    }

    /// Same as [`run_with_model`], calling `observe` after each block.
    fn run_with_model_observed<C, I, O>(
        model: Box<LoadedNam>,
        blocks: usize,
        controls: C,
        input: I,
        observe: O,
    ) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared, &mut Producer<CabCommand, 2>),
        I: Fn(usize, &mut [f32]),
        O: FnMut(usize, &EngineShared, &[f32]),
    {
        run_with_model_inner(model, blocks, controls, input, false, observe, &mut NoTrace)
    }

    /// Runs the identity model with the audio allocation detector armed.
    fn run_without_allocating<C, I>(blocks: usize, controls: C, input: I) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared, &mut Producer<CabCommand, 2>),
        I: Fn(usize, &mut [f32]),
    {
        run_without_allocating_with(blocks, controls, input, &mut NoTrace)
    }

    /// Same as [`run_without_allocating`] with an explicit tracer.
    fn run_without_allocating_with<C, I, T: Tracer>(
        blocks: usize,
        controls: C,
        input: I,
        trace: &mut T,
    ) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared, &mut Producer<CabCommand, 2>),
        I: Fn(usize, &mut [f32]),
    {
        run_with_model_inner(
            identity(),
            blocks,
            controls,
            input,
            true,
            |_, _, _| {},
            trace,
        )
    }

    fn run_with_model_inner<C, I, O, T: Tracer>(
        model: Box<LoadedNam>,
        blocks: usize,
        controls: C,
        input: I,
        audit: bool,
        mut observe: O,
        trace: &mut T,
    ) -> Vec<f32>
    where
        C: Fn(usize, &EngineShared, &mut Producer<CabCommand, 2>),
        I: Fn(usize, &mut [f32]),
        O: FnMut(usize, &EngineShared, &[f32]),
    {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let rt_status = RtStatusFlags::new();
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let (mut cab_tx, mut cab_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let (mut cab_retired_tx, _cab_retired_rx) =
            SpscQueue::<Box<CabConvolver>, 4>::new().split();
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
        assert!(outcomes_tx.push(LoadOutcome::Loaded(model)).is_ok());
        models.poll(&engine, BLOCK as usize);
        controls(0, &engine, &mut cab_tx);
        let mut processor = BlockProcessor::new(&engine, RATE);
        let mut buffers = Buffers::new();
        let mut dry_delay = DelayLine::with_capacity(4096, 0);
        let playback = StreamConfig {
            rate: RATE,
            channels: 2,
            format: SampleFormat::FloatLe,
            period: BLOCK,
            buffer: BLOCK * 2,
            periods: 2,
            transfer: Transfer::Rw,
        };
        let needed = BLOCK as usize * 8;
        let mut left = Vec::with_capacity(blocks * BLOCK as usize);
        if audit {
            alloc_audit::enter_audio();
        }
        for index in 0..blocks {
            controls(index, &engine, &mut cab_tx);
            let cab_enabled =
                poll_model_and_cab(&engine, &mut models, &mut cab, &mut cab_rx, BLOCK);
            let cab_latency = cab.latency(cab_enabled);
            input(index, &mut buffers.input[..BLOCK as usize]);
            processor.process(
                &engine,
                BLOCK,
                playback,
                cab_enabled,
                cab_latency,
                &mut buffers,
                &mut models,
                &mut cab,
                &mut dry_delay,
                &rt_status,
                trace,
            );
            let start = left.len();
            for chunk in buffers.playback_raw[..needed].as_chunks::<8>().0 {
                left.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
            }
            observe(index, &engine, &left[start..]);
        }
        if audit {
            alloc_audit::leave_audio();
        }
        left
    }

    fn sine(index: usize, buffer: &mut [f32]) {
        for (offset, sample) in buffer.iter_mut().enumerate() {
            let n = (index * BLOCK as usize + offset) as f32;
            *sample = 0.5 * (2.0 * std::f32::consts::PI * 200.0 * n / RATE as f32).sin();
        }
    }

    fn gain_model(gain: f32) -> Box<LoadedNam> {
        let mut model = identity();
        model.output_mult_adj = gain;
        model
    }

    fn gain_cabinet(gain: f32) -> CabCommand {
        let mut ir = vec![0.0f32; 1000];
        ir[0] = gain;
        CabCommand::Set {
            convolver: Box::new(CabConvolver::new(&ir).expect("convolver")),
            ir_align_samples: 0,
        }
    }

    /// Plays a constant 1.0 through `first`, with the cabinet of `before`.  At
    /// block 40, `change` acts on the cabinet and `second` is asked for; the
    /// loader delivers it `load_blocks` later.  Returns the output from block 40.
    fn change_model_and_cabinet(
        first: f32,
        before: Option<f32>,
        second: f32,
        load_blocks: usize,
        change: impl Fn(&EngineShared, &mut Producer<CabCommand, 2>),
    ) -> Vec<f32> {
        const CHANGE: usize = 40;
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let rt_status = RtStatusFlags::new();
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let (mut cab_tx, mut cab_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let (mut cab_retired_tx, _cab_retired_rx) =
            SpscQueue::<Box<CabConvolver>, 4>::new().split();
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
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(gain_model(first)))
            .is_ok());
        engine.controls.set_cab_enabled(before.is_some());
        if let Some(gain) = before {
            assert!(cab_tx.push(gain_cabinet(gain)).is_ok());
        }
        let mut processor = BlockProcessor::new(&engine, RATE);
        let mut buffers = Buffers::new();
        let mut dry_delay = DelayLine::with_capacity(4096, 0);
        let playback = StreamConfig {
            rate: RATE,
            channels: 1,
            format: SampleFormat::FloatLe,
            period: BLOCK,
            buffer: BLOCK * 2,
            periods: 2,
            transfer: Transfer::Rw,
        };
        let mut out = Vec::new();
        for index in 0..CHANGE + 120 {
            if index == CHANGE {
                let path = crate::ipc::ModelPath::from_path(std::path::Path::new("/tmp/b.nam"))
                    .expect("path");
                models.request_user_load(&engine, path);
                change(&engine, &mut cab_tx);
            }
            if index == CHANGE + load_blocks {
                assert!(outcomes_tx
                    .push(LoadOutcome::Loaded(gain_model(second)))
                    .is_ok());
            }
            let cab_enabled =
                poll_model_and_cab(&engine, &mut models, &mut cab, &mut cab_rx, BLOCK);
            let cab_latency = cab.latency(cab_enabled);
            buffers.input[..BLOCK as usize].fill(1.0);
            processor.process(
                &engine,
                BLOCK,
                playback,
                cab_enabled,
                cab_latency,
                &mut buffers,
                &mut models,
                &mut cab,
                &mut dry_delay,
                &rt_status,
                &mut NoTrace,
            );
            if index >= CHANGE {
                for chunk in buffers.playback_raw[..BLOCK as usize * 4]
                    .as_chunks::<4>()
                    .0
                {
                    out.push(f32::from_le_bytes(*chunk));
                }
            }
        }
        out
    }

    fn peak_and_last(out: &[f32]) -> (f32, f32) {
        (
            out.iter().fold(0.0, |peak: f32, sample| peak.max(*sample)),
            *out.last().expect("samples"),
        )
    }

    /// From an amp with a cabinet (0.8 × 0.5) to a full rig without one (0.2):
    /// the amp alone (0.8) is never heard, however long the load takes.
    #[test]
    fn a_cabinet_leaves_after_the_amp_it_was_for() {
        type Change = fn(&EngineShared, &mut Producer<CabCommand, 2>);
        let changes: [Change; 2] = [
            |_, cab| assert!(cab.push(CabCommand::Clear).is_ok()),
            |engine, _| engine.controls.set_cab_enabled(false),
        ];
        for change in changes {
            for load_blocks in [0, 1, 30] {
                let out = change_model_and_cabinet(0.8, Some(0.5), 0.2, load_blocks, change);
                let (peak, last) = peak_and_last(&out);
                assert!(peak <= 0.4 + 1.0e-4, "load {load_blocks}: {peak}");
                assert!((last - 0.2).abs() < 1.0e-4, "load {load_blocks}: {last}");
            }
        }
    }

    /// The other way: the amp (0.8) comes in once its cabinet (0.5) is there.
    #[test]
    fn a_cabinet_arrives_before_the_amp_it_is_for() {
        for load_blocks in [0, 1, 30] {
            let out = change_model_and_cabinet(0.2, None, 0.8, load_blocks, |engine, cab| {
                assert!(cab.push(gain_cabinet(0.5)).is_ok());
                engine.controls.set_cab_enabled(true);
            });
            let (peak, last) = peak_and_last(&out);
            assert!(peak <= 0.4 + 1.0e-4, "load {load_blocks}: {peak}");
            assert!((last - 0.4).abs() < 1.0e-4, "load {load_blocks}: {last}");
        }
    }

    /// A cabinet that stays off holds nothing back.
    #[test]
    fn a_cabinet_that_is_off_does_not_delay_the_model() {
        let out = change_model_and_cabinet(0.2, None, 0.8, 0, |engine, cab| {
            assert!(cab.push(gain_cabinet(0.5)).is_ok());
            engine.controls.set_cab_enabled(false);
        });
        // The 10 ms fade of the model, and nothing before it.
        assert!((out[500] - 0.8).abs() < 1.0e-4, "{}", out[500]);
    }

    /// An IR chosen while the removal waits takes its place.
    #[test]
    fn an_ir_chosen_during_a_held_removal_replaces_it() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut cab_tx, mut cab_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut cab = CabSlot::new(&mut retired_tx);
        assert!(cab_tx.push(gain_cabinet(0.5)).is_ok());
        cab.poll(&mut cab_rx);
        for _ in 0..40 {
            cab.process(&mut [1.0; 128], true);
        }
        cab.hold_removal(true);
        assert!(cab_tx.push(CabCommand::Clear).is_ok());
        cab.poll(&mut cab_rx);
        assert!(cab_tx.push(gain_cabinet(0.25)).is_ok());
        cab.poll(&mut cab_rx);
        cab.hold_removal(false);
        let mut block = [1.0; 128];
        for _ in 0..40 {
            cab.poll(&mut cab_rx);
            block = [1.0; 128];
            cab.process(&mut block, true);
        }
        assert!((block[127] - 0.25).abs() < 1.0e-5, "{}", block[127]);
    }

    /// An amp that puts out 0.25 of its own, whatever it is given.
    fn offset_amp() -> Box<LoadedNam> {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":true},"weights":[1.0,0.25],
            "sample_rate":48000}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic model");
        let mut model = pair.model_l.take().expect("mono");
        model.set_max_buffer_size(4096).expect("max");
        model.reset(RATE, 4096).expect("reset");
        let path = std::path::Path::new("/tmp/offset.nam");
        Box::new(LoadedNam::for_test(model, RATE, Some(4096), path).with_topology("offset"))
    }

    fn gate_places() -> [(GateSettings, bool); 3] {
        let ours = GateSettings {
            enabled: true,
            kind: GateKind::NamTui,
            threshold_db: -40.0,
            nam_threshold_db: -40.0,
            ..GateSettings::default()
        };
        let after = GateSettings {
            position: GatePosition::AfterAmp,
            ..ours
        };
        let engine = GateSettings {
            kind: GateKind::NamRs,
            ..ours
        };
        [(ours, true), (after, false), (engine, false)]
    }

    /// In front of the amp, a closed gate silences the guitar; behind it, the
    /// amp too.  The bypass is what comes before the amp.
    #[test]
    fn the_gate_applies_before_or_after_the_amp() {
        for (gate, before) in gate_places() {
            for bypass in [false, true] {
                let mut states = Vec::new();
                let out = run_with_model_observed(
                    offset_amp(),
                    40,
                    |_, engine, _| {
                        engine.controls.set_gate(&gate);
                        engine.controls.set_bypass(bypass);
                    },
                    |_, buffer| buffer.fill(0.001),
                    |_, engine, _| states.push(engine.telemetry.gate_state()),
                );
                let expected = match (bypass, before) {
                    (false, true) => 0.25,
                    (false, false) | (true, true) => 0.0,
                    (true, false) => 0.001,
                };
                let last = out[out.len() - 1];
                assert!(
                    (last - expected).abs() < 5.0e-5,
                    "{gate:?}, bypass {bypass}: {last}"
                );
                assert!(states.iter().all(|state| *state == GateState::Closed));
            }
        }
    }

    #[test]
    fn the_gate_state_reaches_the_telemetry() {
        for (gate, _) in gate_places() {
            let mut states = Vec::new();
            run_with_model_observed(
                identity(),
                120,
                |index, engine, _| {
                    engine.controls.set_gate(&GateSettings {
                        enabled: index < 100,
                        ..gate
                    });
                },
                |index, buffer| {
                    if index < 20 {
                        sine(index, buffer);
                    } else {
                        buffer.fill(0.0);
                    }
                },
                |_, engine, _| states.push(engine.telemetry.gate_state()),
            );
            assert_eq!(states[19], GateState::Open);
            assert_eq!(states[99], GateState::Closed);
            assert_eq!(states[100..], [GateState::Off; 20]);
        }
    }

    /// The noise is measured on the raw guitar, whatever the gate and the gains.
    #[test]
    fn the_noise_is_measured_on_request_before_the_gate() {
        for (gate, _) in gate_places() {
            let mut readings = Vec::new();
            run_with_model_observed(
                identity(),
                600,
                |index, engine, _| {
                    engine.controls.set_gate(&gate);
                    engine.controls.set_input_db(12.0);
                    if index == 5 {
                        assert_eq!(engine.controls.request_noise(), 1);
                    }
                },
                |_, buffer| buffer.fill(0.001),
                |_, engine, _| readings.push(engine.telemetry.noise(1)),
            );
            // 1.5 s from block 5 on, in blocks of 128 frames.
            assert_eq!(readings.iter().position(Option::is_some), Some(567));
            let reading = readings[567].expect("reading");
            assert!(reading.steady);
            assert!((reading.mean - 1.0e-6).abs() < 1.0e-9, "{reading:?}");
        }
    }

    /// The cabinet hears the gate, and its own tail is left alone: a cabinet
    /// that only delays gives the same sound, later.
    #[test]
    fn the_cabinet_rings_out_after_the_gate() {
        const DELAY: usize = 1_000;
        for (gate, _) in gate_places() {
            let render = |with_cab: bool| {
                run(
                    120,
                    |index, engine, cab_tx| {
                        engine.controls.set_gate(&gate);
                        if with_cab && index == 0 {
                            engine.controls.set_cab_enabled(true);
                            let _ = cab_tx.push(CabCommand::Set {
                                ir_align_samples: 0,
                                convolver: cabinet_starting_at(DELAY),
                            });
                        }
                    },
                    |index, buffer| {
                        if (30..60).contains(&index) {
                            sine(index, buffer);
                        } else {
                            buffer.fill(0.001);
                        }
                    },
                )
            };
            let (bare, delayed) = (render(false), render(true));
            let from = 25 * BLOCK as usize;
            for index in from..bare.len() - DELAY {
                let error = (delayed[index + DELAY] - bare[index]).abs();
                assert!(error < 1.0e-5, "sample {index}: {error}, {gate:?}");
            }
        }
    }

    /// Every gate, and every switch between them, without an allocation.
    #[test]
    fn switching_gates_does_not_allocate() {
        let places = gate_places();
        let out = run_without_allocating(
            120,
            |index, engine, _| {
                engine.controls.set_gate(&GateSettings {
                    enabled: index % 40 < 30,
                    low_cut_hz: if index < 60 { 0 } else { 80 },
                    depth_db: (index >= 80).then_some(-20.0),
                    threshold_db: -40.0 - (index % 5) as f32,
                    nam_threshold_db: -40.0 - (index % 5) as f32,
                    ..places[index / 10 % 3].0
                });
            },
            sine,
        );
        assert!(out.iter().all(|sample| sample.is_finite()));
    }

    /// The guitar peak is the one of the interface: neither the gate nor the
    /// gains change it, and it outlives the note.
    #[test]
    fn the_guitar_peak_is_read_before_the_gate_and_the_gains() {
        let mut peaks = Vec::new();
        run_with_model_observed(
            identity(),
            20,
            |_, engine, _| {
                engine.controls.set_gate_enabled(true);
                engine.controls.set_gate_threshold_db(0.0);
                engine.controls.set_input_db(-20.0);
            },
            |index, buffer| {
                buffer.fill(0.0);
                if index == 3 {
                    buffer[7] = -0.75;
                }
            },
            |_, engine, _| peaks.push(engine.telemetry.guitar_peak()),
        );
        assert_eq!(peaks[..3], [0.0; 3]);
        assert_eq!(peaks[3..], [0.75; 17]);
    }

    /// In bypass, silence in must give silence out, even after the
    /// cabinet latency (dry delay) goes 64 -> 0 -> 64.
    #[test]
    fn bypass_dry_delay_does_not_replay_stale_audio() {
        let out = run(
            60,
            |index, engine, cab_tx| {
                engine.controls.set_bypass(true);
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 64,
                        convolver: cabinet(),
                    });
                }
                engine.controls.set_cab_enabled(!(10..50).contains(&index));
            },
            |index, buffer| {
                if index < 10 {
                    sine(index, buffer);
                } else {
                    buffer.fill(0.0);
                }
            },
        );
        let block = BLOCK as usize;
        let peak = out[50 * block..]
            .iter()
            .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
        assert!(
            peak < 1.0e-6,
            "bypassed silence replays {peak:.3} of audio from 40 blocks earlier"
        );
    }

    /// Cutting the cabinet while bypassed must not step the audible dry
    /// signal.  The IR starts after 2048 frames, so a retarget of the dry
    /// delay would move the read point by 42 ms in one sample.
    #[test]
    fn cabinet_cut_while_bypassed_keeps_the_dry_signal_continuous() {
        let out = run(
            60,
            |index, engine, cab_tx| {
                engine.controls.set_bypass(true);
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 2048,
                        convolver: cabinet_starting_at(2048),
                    });
                }
                if index == 30 {
                    engine.controls.set_cab_enabled(false);
                }
            },
            sine,
        );
        let step = max_step(&out);
        assert!(
            step <= 0.02,
            "cabinet cut while bypassed: step {step:.4} exceeds 0.02"
        );
    }

    /// Enabling the cabinet while bypassed must not step the dry signal
    /// either; this replays the previous 2048 frames when the read point moves
    /// backwards.
    #[test]
    fn cabinet_enable_while_bypassed_keeps_the_dry_signal_continuous() {
        let out = run(
            60,
            |index, engine, cab_tx| {
                engine.controls.set_bypass(true);
                engine.controls.set_cab_enabled(false);
                if index == 30 {
                    engine.controls.set_cab_enabled(true);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 2048,
                        convolver: cabinet_starting_at(2048),
                    });
                }
            },
            sine,
        );
        let step = max_step(&out);
        assert!(
            step <= 0.02,
            "cabinet enabled while bypassed: step {step:.4} exceeds 0.02"
        );
    }

    /// The pending dry delay must be applied while the dry signal is
    /// inaudible, so that engaging bypass plays the input delayed by the
    /// current chain latency (2x oversampling, 12 frames, no cabinet).
    #[test]
    fn bypass_plays_the_input_at_the_current_dry_delay() {
        let out = run(
            40,
            |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    engine.controls.set_oversample(1);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 2048,
                        convolver: cabinet_starting_at(2048),
                    });
                }
                if index == 8 {
                    engine.controls.set_cab_enabled(false);
                }
                if index == 16 {
                    engine.controls.set_bypass(true);
                }
            },
            sine,
        );
        let delay = 12usize;
        for (n, sample) in out
            .iter()
            .enumerate()
            .take(40 * BLOCK as usize)
            .skip(24 * BLOCK as usize)
        {
            let expected =
                0.5 * (2.0 * std::f32::consts::PI * 200.0 * (n - delay) as f32 / RATE as f32).sin();
            assert!(
                (sample - expected).abs() <= 1.0e-6,
                "bypassed sample {n}: {sample} != {expected} (delay {delay})"
            );
        }
    }

    /// When a chain change is held during bypass, the release crossfade
    /// mixes two different alignments.  The step must stay bounded by the
    /// steady slopes it mixes, not by the size of the delay change.
    #[test]
    fn release_after_a_held_dry_delay_keeps_the_step_bounded() {
        let out = run(
            48,
            |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    engine.controls.set_oversample(1);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 2048,
                        convolver: cabinet_starting_at(2048),
                    });
                }
                if index == 8 {
                    engine.controls.set_bypass(true);
                }
                if index == 12 {
                    engine.controls.set_cab_enabled(false);
                }
                if index == 20 {
                    engine.controls.set_bypass(false);
                }
            },
            sine,
        );
        let block = BLOCK as usize;
        let dry_steady = max_step(&out[12 * block..16 * block]);
        let processed_steady = max_step(&out[30 * block..48 * block]);
        let release = max_step(&out[19 * block..24 * block]);
        let bound = 1.5 * dry_steady.max(processed_steady);
        assert!(
            release <= bound,
            "release step {release:.4} exceeds {bound:.4} (dry {dry_steady:.4}, processed {processed_steady:.4})"
        );
    }

    /// A chain change in the same block as the bypass engagement must use
    /// the new delay.  The dry weight is zero at the start of that block, and
    /// the first dry sample enters the mix at 1/480, so the change is faded in.
    #[test]
    fn chain_change_on_bypass_engagement_uses_the_new_dry_delay() {
        let out = run(
            40,
            |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    engine.controls.set_oversample(1);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 2048,
                        convolver: cabinet_starting_at(2048),
                    });
                }
                if index == 8 {
                    engine.controls.set_cab_enabled(false);
                    engine.controls.set_bypass(true);
                }
            },
            sine,
        );
        let delay = 12usize;
        for (n, sample) in out
            .iter()
            .enumerate()
            .take(40 * BLOCK as usize)
            .skip(16 * BLOCK as usize)
        {
            let expected =
                0.5 * (2.0 * std::f32::consts::PI * 200.0 * (n - delay) as f32 / RATE as f32).sin();
            assert!(
                (sample - expected).abs() <= 1.0e-6,
                "engagement block sample {n}: {sample} != {expected} (delay {delay})"
            );
        }
    }

    /// A session that starts in bypass must use the full chain delay from
    /// its first block.  The delay line is zero-primed, so there is no audible
    /// history to jump.  The cabinet latency is the start of its IR and is
    /// known as soon as the cab is installed, before the level warm-up
    /// finishes.
    #[test]
    fn bypassed_session_start_uses_the_full_chain_delay() {
        let out = run(
            40,
            |index, engine, cab_tx| {
                engine.controls.set_bypass(true);
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 2048,
                        convolver: cabinet_starting_at(2048),
                    });
                }
            },
            sine,
        );
        let delay = 2048usize;
        for (n, sample) in out
            .iter()
            .enumerate()
            .take(40 * BLOCK as usize)
            .skip(delay + BLOCK as usize)
        {
            let expected =
                0.5 * (2.0 * std::f32::consts::PI * 200.0 * (n - delay) as f32 / RATE as f32).sin();
            assert!(
                (sample - expected).abs() <= 1.0e-6,
                "bypassed start sample {n}: {sample} != {expected} (delay {delay})"
            );
        }
    }

    /// Releasing bypass after a bypassed session start must not step more
    /// than the steady signals it crossfades.
    #[test]
    fn release_after_a_bypassed_session_start_keeps_the_step_bounded() {
        let out = run(
            48,
            |index, engine, cab_tx| {
                engine.controls.set_bypass(index < 20);
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 2048,
                        convolver: cabinet_starting_at(2048),
                    });
                }
            },
            sine,
        );
        let block = BLOCK as usize;
        let dry_steady = max_step(&out[8 * block..20 * block]);
        let processed_steady = max_step(&out[30 * block..48 * block]);
        let release = max_step(&out[19 * block..24 * block]);
        let bound = 1.5 * dry_steady.max(processed_steady);
        assert!(
            release <= bound,
            "release step {release:.4} exceeds {bound:.4} (dry {dry_steady:.4}, processed {processed_steady:.4})"
        );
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
        let max_block = crate::audio::MAX_MODEL_BLOCK as usize;
        model.set_max_buffer_size(max_block).expect("max buffer");
        model.reset(44_100, max_block).expect("reset");
        let dispatch_profile = crate::nam::model::dispatch_profile(&model);
        Box::new(
            LoadedNam::for_test(
                model,
                44_100,
                Some(max_block),
                std::path::Path::new("/tmp/resampled-44100.nam"),
            )
            .with_os_window(max_block)
            .with_resampler(
                NamResampler::new_simple(RATE, 44_100).expect("resampler"),
                12,
            )
            .with_resample_carry(max_block + 512)
            .with_architecture(pair.architecture)
            .with_topology("resampled")
            .with_dispatch_profile(dispatch_profile)
            .with_calibration(pair.input_mult_adj, pair.output_mult_adj),
        )
    }

    /// A resampled model ignores oversampling, so changing the factor
    /// with bypass active (the dry path is the output) must not alter a bit.
    #[test]
    fn oversampling_change_is_silent_for_a_resampled_model() {
        fn controls(changed: bool) -> impl Fn(usize, &EngineShared, &mut Producer<CabCommand, 2>) {
            move |index, engine, _| {
                engine.controls.set_bypass(true);
                engine
                    .controls
                    .set_oversample(u8::from(changed && index >= 5));
            }
        }
        let reference = run_with_model(resampled_model(), 20, controls(false), sine);
        let changed = run_with_model(resampled_model(), 20, controls(true), sine);
        assert_eq!(reference.len(), changed.len());
        for (index, (left, right)) in reference.iter().zip(&changed).enumerate() {
            assert_eq!(
                left.to_bits(),
                right.to_bits(),
                "resampled oversampling change altered sample {index}: {left:?} != {right:?}"
            );
        }
    }

    fn max_step(samples: &[f32]) -> f32 {
        samples
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f32::max)
    }

    fn min_window_rms(samples: &[f32], window: usize) -> f32 {
        samples
            .chunks_exact(window)
            .map(|chunk| {
                (chunk.iter().map(|sample| sample * sample).sum::<f32>() / window as f32).sqrt()
            })
            .fold(f32::INFINITY, f32::min)
    }

    /// Switching oversampling while playing a 200 Hz sine must not
    /// produce a step larger than the sine's own largest step.
    #[test]
    fn audit_oversampling_switch_is_click_free() {
        let out = run(
            40,
            |index, engine, _| engine.controls.set_oversample(u8::from(index >= 20)),
            sine,
        );
        let block = BLOCK as usize;
        // Steady 2x region, after the filter has settled.
        let steady = max_step(&out[24 * block..40 * block]);
        let seam = max_step(&out[19 * block..23 * block]);
        assert!(
            seam <= steady * 1.5,
            "oversampling switch: step {seam:.4} vs steady {steady:.4}"
        );
    }

    /// The three factor changes must stay below 1.5x the steady step.
    #[test]
    fn oversampling_switch_is_click_free() {
        for (from, to) in [(0u8, 1u8), (1, 2), (2, 0)] {
            let out = run(
                48,
                move |index, engine, _| {
                    engine
                        .controls
                        .set_oversample(if index >= 20 { to } else { from });
                },
                sine,
            );
            let block = BLOCK as usize;
            let steady = max_step(&out[36 * block..48 * block]);
            let seam = max_step(&out[19 * block..36 * block]);
            assert!(
                steady <= 0.0135,
                "{from}->{to}: steady step {steady:.6} exceeds 0.0135"
            );
            assert!(
                seam <= 1.5 * steady,
                "{from}->{to}: seam step {seam:.6} vs steady {steady:.6}"
            );
        }
    }

    fn run_oversampling_switch_with_cabinet(
        factor: u8,
        cabinet: fn() -> Box<CabConvolver>,
        ir_align_samples: u32,
        switch_at: usize,
        blocks: usize,
    ) -> Vec<f32> {
        run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples,
                        convolver: cabinet(),
                    });
                }
                if index == switch_at {
                    engine.controls.set_oversample(factor);
                }
            },
            sine,
        )
    }

    /// A deterministic, exponentially decaying noise IR of 4096 samples.
    fn realistic_cabinet() -> Box<CabConvolver> {
        let mut ir = vec![0.0f32; 4096];
        let length = ir.len();
        let mut state: u32 = 0x1234_5678;
        for (index, sample) in ir.iter_mut().enumerate() {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = (state >> 8) as f32 / 16_777_215.0 * 2.0 - 1.0;
            let decay = (-5.0 * index as f32 / length as f32).exp();
            *sample = noise * decay;
        }
        let energy = ir.iter().map(|sample| sample * sample).sum::<f32>().sqrt();
        for sample in &mut ir {
            *sample /= energy;
        }
        Box::new(CabConvolver::new(&ir).expect("convolver"))
    }

    /// A 2x switch with an IR that starts after 2048 frames must not step the
    /// output.  The new oversampling filters start from silence; if that
    /// start-up reaches the cabinet, its impulse response carries it past the
    /// end of the fade.
    #[test]
    fn oversampling_switch_2x_with_a_late_cabinet_is_smooth() {
        let out =
            run_oversampling_switch_with_cabinet(1, || cabinet_starting_at(2048), 2048, 30, 60);
        let block = BLOCK as usize;
        let steady = max_step(&out[8 * block..16 * block]);
        let seam = max_step(&out[8 * block..]);
        assert!(
            seam <= 1.5 * steady,
            "2x switch with a cabinet 2048 frames late: step {seam:.6} vs steady {steady:.6}"
        );
    }

    /// The same scenario at 4x.
    #[test]
    fn oversampling_switch_4x_with_a_late_cabinet_is_smooth() {
        let out =
            run_oversampling_switch_with_cabinet(2, || cabinet_starting_at(2048), 2048, 30, 60);
        let block = BLOCK as usize;
        let steady = max_step(&out[8 * block..16 * block]);
        let seam = max_step(&out[8 * block..]);
        assert!(
            seam <= 1.5 * steady,
            "4x switch with a cabinet 2048 frames late: step {seam:.6} vs steady {steady:.6}"
        );
    }

    /// The same switch with a realistic 4096-sample IR.  It needs 4096 samples of warm-up, so the switch
    /// happens at block 50, once the cabinet is settled; steady is measured just
    /// before it and the fade-in ends at block 62.
    #[test]
    fn realistic_ir_oversampling_switch_is_smooth_after_the_transition() {
        let out = run_oversampling_switch_with_cabinet(1, realistic_cabinet, 0, 50, 80);
        let block = BLOCK as usize;
        let steady = max_step(&out[40 * block..50 * block]);
        let after = max_step(&out[62 * block..]);
        assert!(
            after <= 1.5 * steady,
            "realistic IR: step {after:.6} after the transition vs steady {steady:.6}"
        );
    }

    /// Replacing a settled IR with a realistic 4096-sample IR must not
    /// step the output, and once the fade is over the output must equal the
    /// settled convolution of the new IR (the engine has its full history).
    #[test]
    fn replacing_an_ir_with_a_realistic_one_has_no_step() {
        let block = BLOCK as usize;
        let blocks = 80;
        let replacement = std::cell::RefCell::new(Some(realistic_cabinet()));
        let out = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 64,
                        convolver: cabinet(),
                    });
                }
                if index == 20 {
                    if let Some(cab) = replacement.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
            },
            sine,
        );
        let reference_cab = std::cell::RefCell::new(Some(realistic_cabinet()));
        let reference = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = reference_cab.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
            },
            sine,
        );
        let steady = max_step(&out[64 * block..80 * block]);
        let seam = max_step(&out[19 * block..64 * block]);
        assert!(
            seam <= 1.5 * steady,
            "replacement: step {seam:.6} vs steady {steady:.6}"
        );
        // 20 blocks before the switch, then the 4096-sample warm-up, the
        // 480-sample fade and one block of margin.
        let start = 20 * block + 4096 + 480 + block;
        let mut worst = 0.0f32;
        for index in start..blocks * block {
            worst = worst.max((out[index] - reference[index]).abs());
        }
        assert!(
            worst <= 1.0e-4,
            "replacement output differs from the settled convolution by {worst:.6}"
        );
    }

    /// Cutting and re-enabling a realistic 4096-sample IR must not step
    /// the output; the warmed-up engine has its history back before the fade.
    #[test]
    fn reenabling_a_realistic_ir_has_no_step() {
        let block = BLOCK as usize;
        let blocks = 120;
        let cab = std::cell::RefCell::new(Some(realistic_cabinet()));
        let out = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = cab.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 50 {
                    engine.controls.set_cab_enabled(false);
                }
                if index == 61 {
                    engine.controls.set_cab_enabled(true);
                }
            },
            sine,
        );
        let steady = max_step(&out[100 * block..120 * block]);
        let seam = max_step(&out[60 * block..100 * block]);
        assert!(
            seam <= 1.5 * steady,
            "re-enable: step {seam:.6} vs steady {steady:.6}"
        );
        let reference_cab = std::cell::RefCell::new(Some(realistic_cabinet()));
        let reference = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = reference_cab.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
            },
            sine,
        );
        // Re-enable at block 61, then the 4096-sample warm-up, the 480-sample
        // fade and one block of margin.
        let start = 61 * block + 4096 + 480 + block;
        let mut worst = 0.0f32;
        for index in start..blocks * block {
            worst = worst.max((out[index] - reference[index]).abs());
        }
        assert!(
            worst <= 1.0e-4,
            "re-enabled output differs from the settled convolution by {worst:.6}"
        );
    }

    /// The largest sample-to-sample step of the 200 Hz, 0.5 test sine.  That
    /// sine is the established signal before each transition, so the cutoff
    /// and the re-enable must not step it by more than 1.5x.
    const SINE_STEP: f32 = 0.013089595;

    /// Switching the cabinet off during the warm-up of a replacement must
    /// start the 480-sample deactivation at once, from the current output,
    /// instead of waiting for the warm-up and the crossfade to finish.
    #[test]
    fn cutoff_during_a_warmup_reaches_the_dry_signal() {
        let block = BLOCK as usize;
        let blocks = 80;
        let first = std::cell::RefCell::new(Some(cabinet()));
        let replacement = std::cell::RefCell::new(Some(realistic_cabinet()));
        let out = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = first.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 20 {
                    // A 4096-sample IR warms up for 32 blocks; the cutoff at
                    // block 27 lands 7 blocks into it.
                    if let Some(cab) = replacement.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 27 {
                    engine.controls.set_cab_enabled(false);
                }
            },
            sine,
        );
        let dry = run(blocks, |_, _, _| {}, sine);
        // 480 samples round up to four blocks of 128, so block 31 is the
        // first block that must carry the dry signal only.
        for index in 31 * block..blocks * block {
            assert_eq!(
                out[index], dry[index],
                "sample {index} is not dry after the cutoff"
            );
        }
        let seam = max_step(&out[26 * block..40 * block]);
        assert!(
            seam <= 1.5 * SINE_STEP,
            "cutoff during the warm-up: step {seam:.6}"
        );
    }

    /// The same cutoff in the middle of the crossfade between the two IRs.
    #[test]
    fn cutoff_during_a_crossfade_reaches_the_dry_signal() {
        let block = BLOCK as usize;
        let blocks = 80;
        let first = std::cell::RefCell::new(Some(cabinet()));
        let replacement = std::cell::RefCell::new(Some(realistic_cabinet()));
        let out = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = first.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 20 {
                    if let Some(cab) = replacement.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 54 {
                    // The warm-up ends at block 52; block 54 is 256 samples
                    // into the 480-sample crossfade.
                    engine.controls.set_cab_enabled(false);
                }
            },
            sine,
        );
        let dry = run(blocks, |_, _, _| {}, sine);
        for index in 58 * block..blocks * block {
            assert_eq!(
                out[index], dry[index],
                "sample {index} is not dry after the cutoff"
            );
        }
        let seam = max_step(&out[53 * block..66 * block]);
        assert!(
            seam <= 1.5 * SINE_STEP,
            "cutoff during the crossfade: step {seam:.6}"
        );
    }

    /// After a cutoff during a warm-up, switching the cabinet back on brings back the
    /// last IR chosen, with its usual warm-up and ramp.  Until that warm-up
    /// ends the cabinet must stay out of the signal.
    #[test]
    fn reenabling_after_a_cutoff_brings_back_the_last_ir() {
        let block = BLOCK as usize;
        let blocks = 140;
        let first = std::cell::RefCell::new(Some(cabinet()));
        let replacement = std::cell::RefCell::new(Some(realistic_cabinet()));
        let out = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = first.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 20 {
                    if let Some(cab) = replacement.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 27 {
                    engine.controls.set_cab_enabled(false);
                }
                if index == 40 {
                    engine.controls.set_cab_enabled(true);
                }
            },
            sine,
        );
        let dry = run(blocks, |_, _, _| {}, sine);
        // The re-enable at block 40 warms the IR up for 4096 samples, or 32
        // blocks; the cabinet stays out of the signal until block 72.
        for index in 40 * block..72 * block {
            assert_eq!(
                out[index], dry[index],
                "sample {index} is not dry during the re-enable warm-up"
            );
        }
        let reference = {
            let cab = std::cell::RefCell::new(Some(realistic_cabinet()));
            run(
                blocks,
                move |index, engine, cab_tx| {
                    if index == 0 {
                        engine.controls.set_cab_enabled(true);
                        if let Some(cab) = cab.borrow_mut().take() {
                            let _ = cab_tx.push(CabCommand::Set {
                                ir_align_samples: 0,
                                convolver: cab,
                            });
                        }
                    }
                },
                sine,
            )
        };
        // Re-enable at block 40, then the 4096-sample warm-up, the 480-sample
        // ramp and one block of margin.
        let start = 40 * block + 4096 + 480 + block;
        let mut worst = 0.0f32;
        for index in start..blocks * block {
            worst = worst.max((out[index] - reference[index]).abs());
        }
        assert!(
            worst <= 1.0e-4,
            "re-enabled output differs from the settled convolution by {worst:.6}"
        );
        let seam = max_step(&out[40 * block..80 * block]);
        assert!(seam <= 1.5 * SINE_STEP, "re-enable: step {seam:.6}");
    }

    /// The cutoff during a warm-up and the later re-enable allocate
    /// nothing on the audio path.
    #[test]
    fn cutoff_and_reenable_do_not_allocate() {
        let first = std::cell::RefCell::new(Some(cabinet()));
        let replacement = std::cell::RefCell::new(Some(realistic_cabinet()));
        let before_allocations = alloc_audit::allocations();
        let before_deallocations = alloc_audit::deallocations();
        let out = run_without_allocating(
            100,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = first.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 20 {
                    if let Some(cab) = replacement.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 27 {
                    engine.controls.set_cab_enabled(false);
                }
                if index == 40 {
                    engine.controls.set_cab_enabled(true);
                }
            },
            sine,
        );
        assert_eq!(
            alloc_audit::allocations(),
            before_allocations,
            "the cutoff allocated {} time(s)",
            alloc_audit::allocations() - before_allocations
        );
        assert_eq!(
            alloc_audit::deallocations(),
            before_deallocations,
            "the cutoff deallocated {} time(s)",
            alloc_audit::deallocations() - before_deallocations
        );
        assert!(out.iter().all(|sample| sample.is_finite()));
    }

    /// The `RingTrace` variant writes every mark into a bounded ring; the
    /// capture fills after 22 slots and the remaining marks only test the
    /// flag.  None of it allocates on the audio path.
    #[test]
    fn ring_trace_does_not_allocate_on_the_audio_path() {
        let mut trace = RingTrace::new(
            FakeClock::new(&[
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
            ]),
            2,
            Arc::new(TraceStateCell::new()),
        );
        let before_allocations = alloc_audit::allocations();
        let before_deallocations = alloc_audit::deallocations();
        let out = run_without_allocating_with(
            8,
            |_, engine: &EngineShared, _| {
                engine.controls.set_input_db(-3.0);
                engine.controls.set_output_db(2.0);
            },
            sine,
            &mut trace,
        );
        assert_eq!(
            alloc_audit::allocations(),
            before_allocations,
            "the ring trace allocated on the audio path"
        );
        assert_eq!(
            alloc_audit::deallocations(),
            before_deallocations,
            "the ring trace deallocated on the audio path"
        );
        assert!(out.iter().all(|sample| sample.is_finite()));
        assert_eq!(trace.written(), 22);
        assert_eq!(trace.stop_reason(), StopReason::Full);
    }

    /// Runs the same replacement twice: once with the cabinet cut off at
    /// `cut`, once left on, plus a no-cabinet reference.  The run left on
    /// keeps producing the crossfade the cut-off must blend down to dry.
    fn run_cutoff_scenario(cut: usize, blocks: usize) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
        let first = std::cell::RefCell::new(Some(cabinet()));
        let replacement = std::cell::RefCell::new(Some(realistic_cabinet()));
        let out = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = first.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 20 {
                    if let Some(cab) = replacement.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == cut {
                    engine.controls.set_cab_enabled(false);
                }
            },
            sine,
        );
        let first = std::cell::RefCell::new(Some(cabinet()));
        let replacement = std::cell::RefCell::new(Some(realistic_cabinet()));
        let reference = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = first.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 20 {
                    if let Some(cab) = replacement.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
            },
            sine,
        );
        let dry = run(blocks, |_, _, _| {}, sine);
        (out, reference, dry)
    }

    /// During the cut-off ramp every sample is exactly
    /// `(1 - g) * dry + g * S`, where S is the same run without the cut-off and
    /// g falls by 1/480 per sample from the cut-off sample.  The two
    /// transitions cover the replacement's warm-up and its crossfade.
    #[test]
    fn cutoff_ramp_mixes_the_running_ir_change_exactly() {
        let block = BLOCK as usize;
        let blocks = 80;
        for cut in [27usize, 54] {
            let (out, reference, dry) = run_cutoff_scenario(cut, blocks);
            let start = cut * block;
            let step = 1.0 / 480.0;
            // Follow the slot's own recurrence: 1 - i/480 drifts by up to
            // 6.7e-6 in f32 over the ramp.
            let mut g = 1.0f32;
            for offset in 0..480 {
                let index = start + offset;
                let expected = (1.0 - g) * dry[index] + g * reference[index];
                let error = (out[index] - expected).abs();
                assert!(
                    error <= 1.0e-6,
                    "cut at block {cut}, ramp sample {offset}: error {error:.9}"
                );
                g -= step;
            }
        }
    }

    /// Runs the re-enable scenario: the replacement is installed at block 20,
    /// the cabinet is cut at `cut`, and switched back on at `reenable`.
    /// Returns the run and the settled convolution of the replacement IR.
    fn run_reenable_scenario(cut: usize, reenable: usize, blocks: usize) -> (Vec<f32>, Vec<f32>) {
        let first = std::cell::RefCell::new(Some(cabinet()));
        let replacement = std::cell::RefCell::new(Some(realistic_cabinet()));
        let out = run(
            blocks,
            move |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    if let Some(cab) = first.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == 20 {
                    if let Some(cab) = replacement.borrow_mut().take() {
                        let _ = cab_tx.push(CabCommand::Set {
                            ir_align_samples: 0,
                            convolver: cab,
                        });
                    }
                }
                if index == cut {
                    engine.controls.set_cab_enabled(false);
                }
                if index == reenable {
                    engine.controls.set_cab_enabled(true);
                }
            },
            sine,
        );
        let reference = {
            let cab = std::cell::RefCell::new(Some(realistic_cabinet()));
            run(
                blocks,
                move |index, engine, cab_tx| {
                    if index == 0 {
                        engine.controls.set_cab_enabled(true);
                        if let Some(cab) = cab.borrow_mut().take() {
                            let _ = cab_tx.push(CabCommand::Set {
                                ir_align_samples: 0,
                                convolver: cab,
                            });
                        }
                    }
                },
                sine,
            )
        };
        (out, reference)
    }

    /// Re-enabling two blocks into the cut-off ramp ramps the level back
    /// up from its current value.  The replacement's warm-up and fade keep
    /// advancing during the ramp, so the settled output is the new IR's
    /// convolution, not a restarted warm-up.
    #[test]
    fn reenabling_mid_ramp_continues_the_warm_up() {
        let block = BLOCK as usize;
        let blocks = 140;
        let (out, reference) = run_reenable_scenario(27, 29, blocks);
        // The replacement warm-up starts at block 20.  Nine blocks are done
        // when the cabinet is switched back on at block 29 (7 before the
        // cut-off, 2 cut off), leaving 2944 of its 4096 samples; then the
        // 480-sample fade and one block of margin.
        let start = 29 * block + 2944 + 480 + block;
        let mut worst = 0.0f32;
        for index in start..blocks * block {
            worst = worst.max((out[index] - reference[index]).abs());
        }
        assert!(
            worst <= 1.0e-4,
            "re-enable mid warm-up: differs from the settled convolution by {worst:.6}"
        );
        let seam = max_step(&out[27 * block..70 * block]);
        assert!(
            seam <= 1.5 * SINE_STEP,
            "re-enable mid warm-up: step {seam:.6}"
        );
    }

    /// The same re-enable in the middle of the crossfade.  The fade keeps
    /// running during the cut-off ramp and finishes there; the level then
    /// ramps back up to the new IR.
    #[test]
    fn reenabling_mid_ramp_continues_the_crossfade() {
        let block = BLOCK as usize;
        let blocks = 120;
        let (out, reference) = run_reenable_scenario(54, 56, blocks);
        // The fade starts at block 52; 224 of its 480 samples are left at the
        // cut-off, and they finish during the ramp.  Re-enable at block 56,
        // then the level ramps up over about 256 samples; 480 samples plus one
        // block of margin is conservative.
        let start = 56 * block + 480 + block;
        let mut worst = 0.0f32;
        for index in start..blocks * block {
            worst = worst.max((out[index] - reference[index]).abs());
        }
        assert!(
            worst <= 1.0e-4,
            "re-enable mid fade: differs from the settled convolution by {worst:.6}"
        );
        let seam = max_step(&out[54 * block..80 * block]);
        assert!(
            seam <= 1.5 * SINE_STEP,
            "re-enable mid fade: step {seam:.6}"
        );
    }

    /// The applied factor changes at the switch (block b + 4), and the
    /// transition is over after 12 blocks.
    #[test]
    fn oversampling_transition_lasts_twelve_blocks() {
        let mut factors = Vec::new();
        let out = run_with_model_observed(
            identity(),
            20,
            |index, engine, _| engine.controls.set_oversample(u8::from(index >= 5)),
            |_, buffer| buffer.fill(1.0),
            |_, engine, _| factors.push(engine.telemetry.oversample_factor()),
        );
        assert!(
            factors[..9].iter().all(|factor| *factor == 0),
            "applied factor changed before block 9: {factors:?}"
        );
        assert_eq!(factors[9], 1, "applied factor at block 9: {factors:?}");
        let block = BLOCK as usize;
        let tail = &out[17 * block..20 * block];
        let first = tail[0];
        assert!(
            tail.iter().all(|sample| (sample - first).abs() < 1.0e-6),
            "transition still running after 12 blocks"
        );
    }

    /// The hold phase is exactly 512 frames at 48 kHz / 128.
    #[test]
    fn oversampling_transition_holds_exactly_512_zero_frames() {
        let out = run(
            20,
            |index, engine, _| engine.controls.set_oversample(u8::from(index >= 5)),
            |_, buffer| buffer.fill(1.0),
        );
        let block = BLOCK as usize;
        let start = 9 * block;
        let count = out[start..]
            .iter()
            .take_while(|sample| **sample == 0.0)
            .count();
        assert_eq!(count, 512, "hold lasted {count} frames");
        assert!(
            out[start + 512] != 0.0,
            "fade-in did not resume after the hold"
        );
    }

    /// Silence in must stay silence out through the whole transition.
    #[test]
    fn oversampling_transition_silence_stays_silent() {
        let out = run(
            20,
            |index, engine, _| engine.controls.set_oversample(u8::from(index >= 5)),
            |_, buffer| buffer.fill(0.0),
        );
        assert!(
            out.iter().all(|sample| *sample == 0.0),
            "transition injected a non-zero sample"
        );
    }

    /// The transition adds no allocation on the audio path.
    #[test]
    fn oversampling_transition_does_not_allocate() {
        let before_allocations = alloc_audit::allocations();
        let before_deallocations = alloc_audit::deallocations();
        let out = run_without_allocating(
            20,
            |index, engine, _| engine.controls.set_oversample(u8::from(index >= 5)),
            sine,
        );
        assert_eq!(
            alloc_audit::allocations(),
            before_allocations,
            "transition allocated {} time(s)",
            alloc_audit::allocations() - before_allocations
        );
        assert_eq!(
            alloc_audit::deallocations(),
            before_deallocations,
            "transition deallocated {} time(s)",
            alloc_audit::deallocations() - before_deallocations
        );
        assert!(out.iter().all(|sample| sample.is_finite()));
    }

    /// No deferral during a cabinet ramp; the final gain covers both.
    #[test]
    fn oversampling_switch_during_a_cab_ramp_has_no_click() {
        let out = run(
            20,
            |index, engine, cab_tx| {
                if index == 2 {
                    engine.controls.set_cab_enabled(true);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 64,
                        convolver: cabinet(),
                    });
                }
                engine.controls.set_oversample(u8::from(index >= 3));
            },
            sine,
        );
        let step = max_step(&out);
        assert!(
            step <= 1.5 * 0.013089595,
            "cab ramp + oversampling switch: step {step:.6}"
        );
    }

    /// An oversampling transition in bypass must not mute the dry signal.
    /// The transition gain belongs to the processed chain; the dry signal stays
    /// audible throughout.  The 0.20 floor is below the smallest 64-frame RMS
    /// of a 200 Hz sine at 0.5 (0.2254) and far above the zero of a muted hold.
    #[test]
    fn oversampling_change_in_bypass_keeps_the_dry_signal_audible() {
        let out = run(
            30,
            |index, engine, _| {
                engine.controls.set_bypass(true);
                engine.controls.set_oversample(u8::from(index >= 5));
            },
            sine,
        );
        let min_rms = min_window_rms(&out, 64);
        assert!(
            min_rms >= 0.20,
            "a 64-frame window fell to RMS {min_rms:.4} during the oversampling transition"
        );
        let step = max_step(&out);
        assert!(
            step <= 0.02,
            "oversampling change in bypass: step {step:.4} exceeds 0.02"
        );
    }

    /// The dry delay keeps its history when the oversampling factor
    /// changes while bypass holds it.  The chain starts unbypassed at 2x with
    /// an IR that starts after 2048 (dry delay 2048 + 12 = 2060); bypass is
    /// engaged at block 20 together with a switch to 4x, so the dry delay is
    /// held at 2060.  An impulse 100 frames before the switch must emerge at
    /// full level 2060 frames later; a dry-delay reset at the switch would
    /// erase it.
    #[test]
    fn oversampling_switch_keeps_the_dry_history() {
        let out = run(
            40,
            |index, engine, cab_tx| {
                if index == 0 {
                    engine.controls.set_cab_enabled(true);
                    engine.controls.set_oversample(1);
                    let _ = cab_tx.push(CabCommand::Set {
                        ir_align_samples: 2048,
                        convolver: cabinet_starting_at(2048),
                    });
                }
                if index == 20 {
                    engine.controls.set_bypass(true);
                    engine.controls.set_oversample(2);
                }
            },
            |index, buffer| {
                buffer.fill(0.0);
                if index == 19 {
                    buffer[28] = 1.0;
                }
            },
        );
        let impulse = 19 * BLOCK as usize + 28;
        let expected = impulse + 2048 + 12;
        assert!(
            out[expected].abs() > 0.5,
            "dry history lost at the switch: impulse {impulse}, output {} at {expected}",
            out[expected]
        );
    }

    /// `render_model` accepts a stage exactly at capacity instead of zeroing
    /// the block.  Build that state directly: the model writes `model_len`
    /// samples, so the carry is `capacity - model_len`.
    #[test]
    fn render_model_accepts_a_full_resample_stage() {
        let mut model = resampled_model();
        let block = 512usize;
        let max_block = crate::audio::MAX_MODEL_BLOCK as usize;
        let capacity = max_block + 512;
        let input = vec![0.25f32; block];
        let mut probe = NamResampler::new_simple(RATE, 44_100).expect("probe resampler");
        let mut probe_l = vec![0.0f32; max_block];
        let mut probe_r = vec![0.0f32; max_block];
        let model_len = probe
            .process_input_mono(&input, &mut probe_l, &mut probe_r)
            .samples_written;
        model.resample_carry_len = capacity - model_len;
        model.resample_carry.fill(0.25);
        assert_eq!(model.resample_carry_len + model_len, capacity);

        let mut output = vec![0.0f32; block];
        let mut resample_l = vec![0.0f32; max_block];
        let mut resample_r = vec![0.0f32; max_block];
        let mut resample_stage = vec![0.0f32; capacity];
        let mut resample_host_r = vec![0.0f32; block];
        let rt_status = RtStatusFlags::new();
        render_model(
            &mut model,
            &input,
            &mut output,
            0,
            &mut [],
            &mut [],
            &mut resample_l,
            &mut resample_r,
            &mut resample_stage,
            &mut resample_host_r,
            &rt_status,
        );
        assert!(
            output.iter().any(|sample| sample.abs() > 1.0e-6),
            "a full resample stage was zeroed"
        );
    }

    #[test]
    fn check_rt_status_reports_and_clears_the_non_finite_flag() {
        let engine = EngineShared::new();
        let rt_status = RtStatusFlags::new();
        rt_status
            .set_flag(neural_amp_modeler_rs::common::spsc::RT_STATUS_NON_FINITE_INPUT_DETECTED);
        check_rt_status(&engine, &rt_status);
        assert!(
            !rt_status.check_flag(
                neural_amp_modeler_rs::common::spsc::RT_STATUS_NON_FINITE_INPUT_DETECTED
            ),
            "the non-finite flag was not cleared"
        );
        let notice = engine.telemetry.notice.read();
        assert!(
            notice.contains("DSP contract violation detected and contained."),
            "notice was {notice:?}"
        );
    }

    #[test]
    fn render_model_records_the_active_factor() {
        let mut model = identity();
        let input = vec![0.1f32; BLOCK as usize];
        let mut output = vec![0.0f32; BLOCK as usize];
        let mut os_input = vec![0.0f32; BLOCK as usize * 4];
        let mut os_output = vec![0.0f32; BLOCK as usize * 4];
        let rt_status = RtStatusFlags::new();
        for factor in [1u8, 2, 0, 1] {
            render_model(
                &mut model,
                &input,
                &mut output,
                factor,
                &mut os_input,
                &mut os_output,
                &mut [],
                &mut [],
                &mut [],
                &mut [],
                &rt_status,
            );
            assert_eq!(
                model.os_factor, factor,
                "render_model did not record factor {factor}"
            );
        }
    }
}

#[cfg(test)]
#[path = "latency_truth_tests.rs"]
mod latency_truth_tests;
