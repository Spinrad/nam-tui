//! Offline integration tests for the in-process NAM engine.
//!
//! Small deterministic fixtures run unconditionally.  The external real-model
//! test is opt-in via `NAM_TUI_TEST_MODEL` (and is `#[ignore]`).

use nam_tui::{
    allocations, clean_text, deallocations, enter_audio, leave_audio, lock, spawn_loader,
    split_queues, stop_loader, AudioQueues, EngineShared, LoadKind, LoadOutcome, LoadRequest,
    ModelPath,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;
use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};
use neural_amp_modeler_rs::loader::{
    nam_json::NamMetadata, peek_metadata, DEFAULT_METADATA_PEEK_BYTES,
};
use neural_amp_modeler_rs::models::NamModel;
use neural_amp_modeler_rs::prelude::*;

fn start_loader(
    engine: &Arc<EngineShared>,
    rate: u32,
    max_block: u32,
) -> (std::thread::JoinHandle<()>, AudioQueues) {
    let (_ui, audio, loader) = split_queues();
    let handle = spawn_loader(Arc::clone(engine), rate, max_block, loader).expect("spawn loader");
    (handle, audio)
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(name)
}

fn fixture_ir(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/irs")
        .join(name)
}

fn test_model() -> PathBuf {
    fixture("linear.nam")
}

fn loaded_metadata(name: &str) -> Option<NamMetadata> {
    let system = SystemSnapshot::capture();
    let pair = load_and_build_model(&fixture(name), &system, false, LoadOptions::default())
        .unwrap_or_else(|error| panic!("{name}: {error:#}"));
    pair.metadata
}

fn peeked_metadata(name: &str) -> Result<NamMetadata, LoadError> {
    peek_metadata(&fixture(name), DEFAULT_METADATA_PEEK_BYTES)
}

fn assert_metadata_not_found(name: &str) {
    match peeked_metadata(name) {
        Err(LoadError::MetadataNotFound { format }) => assert_eq!(format, "nam", "{name}"),
        Ok(metadata) => panic!("{name}: unexpected Ok({metadata:?})"),
        Err(error) => panic!("{name}: unexpected error {error:?}"),
    }
}

fn assert_full_metadata(metadata: &NamMetadata) {
    assert_eq!(metadata.name.as_deref(), Some("Fixture Full"));
    assert_eq!(metadata.modeled_by.as_deref(), Some("nam-tui tests"));
    assert_eq!(metadata.gear_make.as_deref(), Some("Test Make"));
    assert_eq!(metadata.gear_model.as_deref(), Some("Test Model 1"));
    assert_eq!(metadata.gear_type.as_deref(), Some("amp"));
    assert_eq!(metadata.tone_type.as_deref(), Some("clean"));
    let date = metadata.date.as_ref().expect("date");
    assert_eq!(
        (date.year, date.month, date.day),
        (Some(2026), Some(12), Some(3))
    );
    assert_eq!(
        (date.hour, date.minute, date.second),
        (Some(10), Some(20), Some(30))
    );
    assert_eq!(metadata.input_level_dbu, Some(12.0));
    assert_eq!(metadata.output_level_dbu, Some(8.0));
    assert_eq!(metadata.loudness, Some(-18.5));
    assert_eq!(
        metadata
            .training
            .as_ref()
            .and_then(|training| training.get("validation_esr"))
            .and_then(serde_json::Value::as_f64),
        Some(0.125)
    );
}

fn assert_control_metadata(metadata: &NamMetadata) {
    let name = metadata.name.as_deref().expect("control name");
    assert_eq!(name.chars().count(), 200);
    for needle in [
        "\0",
        "\u{1b}[31m",
        "\u{1b}]0;title\u{7}",
        "\u{202e}",
        "\u{200b}",
        "\n",
        "\t",
        "音",
        "🙂",
        "e\u{301}",
    ] {
        assert!(
            name.contains(needle),
            "missing {needle:?} in the 200-char name"
        );
    }
    assert_eq!(
        metadata.modeled_by.as_deref(),
        Some("author\u{1b}[31m\u{202e}")
    );
    assert_eq!(metadata.gear_make.as_deref(), Some("make\u{200b}"));
    assert_eq!(metadata.gear_model.as_deref(), Some("model\0"));
    assert_eq!(metadata.gear_type.as_deref(), Some("amp"));
    assert_eq!(metadata.tone_type.as_deref(), Some("clean\u{1b}"));
    let date = metadata.date.as_ref().expect("date");
    assert_eq!(
        (date.year, date.month, date.day),
        (Some(2026), Some(12), Some(3))
    );
    assert_eq!(
        (date.hour, date.minute, date.second),
        (Some(10), Some(20), Some(30))
    );
    assert_eq!(metadata.input_level_dbu, Some(12.0));
    assert_eq!(metadata.output_level_dbu, Some(8.0));
    assert_eq!(metadata.loudness, Some(-18.5));
    assert_eq!(
        metadata
            .training
            .as_ref()
            .and_then(|training| training.get("validation_esr"))
            .and_then(serde_json::Value::as_f64),
        Some(0.25)
    );
}

#[test]
fn metadata_fixtures_characterize_loaded_pair_and_peek() {
    for name in [
        "linear.nam",
        "metadata_absent.nam",
        "slimmable_container.nam",
    ] {
        assert!(loaded_metadata(name).is_none(), "{name}");
        assert_metadata_not_found(name);
    }

    let full = loaded_metadata("metadata_full.nam").expect("full metadata");
    assert_full_metadata(&full);
    let full_peek = peeked_metadata("metadata_full.nam").expect("full peek");
    assert_full_metadata(&full_peek);

    let control = loaded_metadata("metadata_control.nam").expect("control metadata");
    assert_control_metadata(&control);
    let control_peek = peeked_metadata("metadata_control.nam").expect("control peek");
    assert_control_metadata(&control_peek);

    let cleaned = clean_text(control.name.as_deref().expect("control name"), 64);
    assert!(cleaned.chars().count() <= 64);
    assert!(!cleaned.chars().any(char::is_control));
    assert!(!cleaned.contains("[31m"));
    assert!(!cleaned.contains('\u{202e}'));
    assert!(!cleaned.contains('\u{200b}'));
}

#[test]
fn linear_truth_fixtures_load_with_expected_metadata() {
    let system = SystemSnapshot::capture();
    for (name, rate, receptive_field) in [
        ("linear_delay_0_pos.nam", 48_000, 1),
        ("linear_delay_5_pos.nam", 48_000, 6),
        ("linear_delay_5_neg.nam", 48_000, 6),
        ("linear_delay_17_pos.nam", 48_000, 18),
        ("linear_silent.nam", 48_000, 1),
        ("linear_delay_0_pos_44100.nam", 44_100, 1),
    ] {
        let path = fixture(name);
        let mut pair = load_and_build_model(&path, &system, false, LoadOptions::default())
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
        assert_eq!(pair.sample_rate, rate, "{name}: sample rate");
        assert_eq!(pair.architecture, "Linear", "{name}: architecture");
        let model = pair
            .model_l
            .take()
            .unwrap_or_else(|| panic!("{name}: no mono model was built"));
        assert_eq!(
            model.receptive_field(),
            receptive_field,
            "{name}: receptive field"
        );
    }
}

#[test]
fn dirac_ir_fixtures_load_with_expected_length_and_first_sample() {
    for (name, original_rate, length, first) in [
        ("dirac_48000.wav", 48_000u32, 64usize, 1.0f32),
        ("dirac_44100.wav", 44_100, 140, 4.285_684_8e-7),
    ] {
        let path = fixture_ir(name);
        let ir =
            CabSimIr::load(&path, 48_000, false).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(ir.original_rate, original_rate, "{name}: original rate");
        assert_eq!(ir.sample_rate, 48_000, "{name}: loaded rate");
        assert_eq!(ir.samples.len(), length, "{name}: length after loading");
        assert_eq!(ir.samples[0], first, "{name}: first sample after loading");
    }
}

#[test]
fn fixture_corpus_loads_and_processes() {
    let system = SystemSnapshot::capture();
    for name in ["linear.nam", "wavenet_small.nam", "lstm_small.nam"] {
        let path = fixture(name);
        let mut pair = load_and_build_model(&path, &system, false, LoadOptions::default())
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
        let mut model = pair
            .model_l
            .take()
            .unwrap_or_else(|| panic!("{name}: no mono model"));
        model.set_max_buffer_size(512).expect("max block");
        model.reset(48_000, 512).expect("reset");
        let input = [0.01f32; 128];
        let mut output = [0.0f32; 128];
        model.process(&input, &mut output);
        assert!(output.iter().all(|sample| sample.is_finite()), "{name}");
    }
}

#[test]
fn loads_and_processes_a_real_model() {
    // `linear.nam` is an identity FIR: processing it cannot show that a real
    // network ran.  Use the small WaveNet fixture and check the output is not
    // the input.
    let path = fixture("wavenet_small.nam");
    let system = SystemSnapshot::capture();
    let mut pair =
        load_and_build_model(&path, &system, false, LoadOptions::default()).expect("load model");
    assert_eq!(pair.sample_rate, 48_000);
    let mut model = pair.model_l.take().expect("mono model");
    model.set_max_buffer_size(1024).expect("max block");
    model.reset(48_000, 1024).expect("reset");

    let mut input = [0.0f32; 128];
    let mut output = [0.0f32; 128];
    for (index, sample) in input.iter_mut().enumerate() {
        *sample = (index as f32 * 0.01).sin() * 0.1;
    }
    model.process(&input, &mut output);
    assert!(
        output
            .iter()
            .zip(input.iter())
            .any(|(wet, dry)| (wet - dry).abs() > 1.0e-6),
        "the WaveNet returned its input unchanged"
    );
    enter_audio();
    let allocations_before = allocations();
    let deallocations_before = deallocations();
    for _ in 0..8 {
        model.process(&input, &mut output);
        assert!(output.iter().all(|sample| sample.is_finite()));
    }
    let allocations_after = allocations();
    let deallocations_after = deallocations();
    leave_audio();
    assert_eq!(
        allocations_after, allocations_before,
        "NeuralAmpModeler-rs process() allocated on the audio thread"
    );
    assert_eq!(
        deallocations_after, deallocations_before,
        "NeuralAmpModeler-rs process() deallocated on the audio thread"
    );
    assert!(output.iter().any(|sample| *sample != 0.0));
}

#[test]
fn four_x_oversampling_is_finite_and_allocation_free() {
    let path = test_model();
    let system = SystemSnapshot::capture();
    let mut pair =
        load_and_build_model(&path, &system, false, LoadOptions::default()).expect("load model");
    let mut model = pair.model_l.take().expect("mono model");
    model.set_max_buffer_size(4096).expect("max block");
    model.reset(48_000, 4096).expect("reset");

    let block = 128usize;
    let mut input = [0.0f32; 128];
    for (index, sample) in input.iter_mut().enumerate() {
        *sample = (index as f32 * 0.02).sin() * 0.1;
    }
    let mut oversampled_in = [0.0f32; 512];
    let mut oversampled_out = [0.0f32; 512];
    let mut output = [0.0f32; 128];
    let mut engine = OversampleEngine::new(OversampleFactor::X4, block).expect("oversampler");

    enter_audio();
    let allocations_before = allocations();
    let deallocations_before = deallocations();
    for _ in 0..4 {
        let os_len = engine.upsample(&input, &mut oversampled_in, None);
        assert_eq!(os_len, block * 4);
        model.process(&oversampled_in[..os_len], &mut oversampled_out[..os_len]);
        let native = engine.downsample(&oversampled_out[..os_len], &mut output, None);
        assert_eq!(native, block);
        assert!(output.iter().all(|sample| sample.is_finite()));
    }
    let allocations_after = allocations();
    let deallocations_after = deallocations();
    leave_audio();
    assert_eq!(
        allocations_after, allocations_before,
        "oversampled processing allocated on the audio thread"
    );
    assert_eq!(
        deallocations_after, deallocations_before,
        "oversampled processing deallocated on the audio thread"
    );
}

#[test]
fn cabinet_convolution_is_finite_and_allocation_free() {
    let root = std::env::temp_dir().join(format!("nam-tui-cab-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("temp");
    let wav = root.join("test.wav");
    let samples = [i16::MAX, 0, 0, 0];
    let data_len = (samples.len() * 2) as u32;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&48_000u32.to_le_bytes());
    bytes.extend_from_slice(&96_000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(&wav, bytes).expect("wav");

    let ir = CabSimIr::load(&wav, 48_000, true).expect("ir");
    let conv = ConvEngine::new(&ir.samples, 64).expect("conv");
    let mut adapter = CabSimAdapter::new(Box::new(conv)).expect("adapter");
    let mut block = [0.0f32; 128];
    block[0] = 1.0;
    enter_audio();
    let before = allocations();
    let dealloc_before = deallocations();
    for _ in 0..8 {
        adapter.process_block(&mut block, None);
        assert!(block.iter().all(|sample| sample.is_finite()));
    }
    let after = allocations();
    let dealloc_after = deallocations();
    leave_audio();
    assert_eq!(
        after, before,
        "cabinet convolution allocated on the audio thread"
    );
    assert_eq!(
        dealloc_after, dealloc_before,
        "cabinet convolution deallocated on the audio thread"
    );
    std::fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn loader_thread_delivers_a_model_and_failure_is_reported() {
    let path = test_model();
    let engine = Arc::new(EngineShared::new());
    let (loader, mut audio) = start_loader(&engine, 48_000, 1024);
    let model_path = ModelPath::from_path(&path).expect("path fits");

    assert!(audio
        .model_requests
        .push(LoadRequest {
            path: model_path,
            quality: 1.0,
            kind: LoadKind::User,
            calibrate_input: true,
            normalise_output: true,
            interface_dbu: 12.0,
        })
        .is_ok());

    let deadline = Instant::now() + Duration::from_secs(30);
    let loaded = loop {
        if let Some(outcome) = audio.model_outcomes.pop() {
            match outcome {
                LoadOutcome::Loaded(model) => break model,
                LoadOutcome::Failed { message, .. } => panic!("load failed: {}", message.display()),
            }
        }
        assert!(Instant::now() < deadline, "timeout waiting for model");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(!loaded.architecture.is_empty());
    assert!(loaded.cost_ns_per_sample > 0.0);
    assert!(engine.telemetry.loader_message.read().is_empty());
    assert!(engine.telemetry.model_message.read().is_empty());
    assert_eq!(lock(&engine.desired_model).as_deref(), Some(path.as_path()));
    assert!(audio.model_retired.push(loaded).is_ok());

    let missing = Path::new("/nonexistent/nam-tui-loader-test.nam");
    assert!(audio
        .model_requests
        .push(LoadRequest {
            path: ModelPath::from_path(missing).expect("path fits"),
            quality: 1.0,
            kind: LoadKind::User,
            calibrate_input: true,
            normalise_output: true,
            interface_dbu: 12.0,
        })
        .is_ok());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(outcome) = audio.model_outcomes.pop() {
            match outcome {
                LoadOutcome::Failed { message, .. } => {
                    assert!(!message.is_empty());
                    break;
                }
                LoadOutcome::Loaded(_) => panic!("unexpected success"),
            }
        }
        assert!(Instant::now() < deadline, "timeout waiting for failure");
        std::thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(lock(&engine.desired_model).as_deref(), Some(path.as_path()));
    stop_loader(&engine, loader);
    assert!(!engine
        .loader_alive
        .load(std::sync::atomic::Ordering::Acquire));
}

#[test]
fn loader_clears_its_message_after_delivering() {
    let path = test_model();
    let engine = Arc::new(EngineShared::new());
    let (loader, mut audio) = start_loader(&engine, 48_000, 1024);
    assert!(audio
        .model_requests
        .push(LoadRequest {
            path: ModelPath::from_path(&path).expect("path fits"),
            quality: 1.0,
            kind: LoadKind::User,
            calibrate_input: true,
            normalise_output: true,
            interface_dbu: 12.0,
        })
        .is_ok());
    let deadline = Instant::now() + Duration::from_secs(30);
    let loaded = loop {
        if let Some(outcome) = audio.model_outcomes.pop() {
            match outcome {
                LoadOutcome::Loaded(model) => break model,
                LoadOutcome::Failed { message, .. } => panic!("load failed: {}", message.display()),
            }
        }
        assert!(Instant::now() < deadline, "timeout waiting for model");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(engine.telemetry.loader_message.read().is_empty());
    assert!(audio.model_retired.push(loaded).is_ok());
    stop_loader(&engine, loader);
}

#[test]
#[ignore = "requires NAM_TUI_TEST_MODEL pointing to a real .nam/.namb model"]
fn loads_an_external_real_model() {
    let path =
        PathBuf::from(std::env::var_os("NAM_TUI_TEST_MODEL").expect("set NAM_TUI_TEST_MODEL"));
    let system = SystemSnapshot::capture();
    let mut pair = load_and_build_model(&path, &system, false, LoadOptions::default())
        .expect("load external model");
    let mut model = pair.model_l.take().expect("mono model");
    model.set_max_buffer_size(1024).expect("max block");
    model.reset(pair.sample_rate, 1024).expect("reset");
    let input = [0.01f32; 128];
    let mut output = [0.0f32; 128];
    model.process(&input, &mut output);
    assert!(output.iter().all(|sample| sample.is_finite()));
}

#[test]
#[ignore = "times peek_metadata on NAM_TUI_PEEK_MODEL"]
fn peek_metadata_timing() {
    let path = PathBuf::from(
        std::env::var_os("NAM_TUI_PEEK_MODEL")
            .expect("set NAM_TUI_PEEK_MODEL to a .nam or .namb file"),
    );
    let size = std::fs::metadata(&path).expect("peek model metadata").len();

    // One warm-up call, then 20 timed calls with the loader's budget.
    let _ = peek_metadata(&path, DEFAULT_METADATA_PEEK_BYTES);
    let mut times_us = Vec::with_capacity(20);
    let mut result = None;
    for _ in 0..20 {
        let start = Instant::now();
        let outcome = peek_metadata(&path, DEFAULT_METADATA_PEEK_BYTES);
        times_us.push(start.elapsed().as_secs_f64() * 1.0e6);
        result = Some(outcome);
    }
    times_us.sort_by(f64::total_cmp);
    let median = (times_us[9] + times_us[10]) / 2.0;
    let max = times_us[19];
    println!("peek_metadata: {size} bytes, median {median:.1} us, max {max:.1} us");
    match result.expect("timed calls") {
        Ok(metadata) => println!("peek_metadata: Ok(name={:?})", metadata.name),
        Err(error) => println!("peek_metadata: Err({error:?}) / {error}"),
    }
}

#[test]
fn slimmable_quality_is_applied_off_rt() {
    let path = fixture("slimmable_container.nam");
    let engine = Arc::new(EngineShared::new());
    let (loader, mut audio) = start_loader(&engine, 48_000, 1024);
    assert!(audio
        .model_requests
        .push(LoadRequest {
            path: ModelPath::from_path(&path).expect("path fits"),
            quality: 0.25,
            kind: LoadKind::User,
            calibrate_input: true,
            normalise_output: true,
            interface_dbu: 12.0,
        })
        .is_ok());
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut loaded = loop {
        if let Some(outcome) = audio.model_outcomes.pop() {
            match outcome {
                LoadOutcome::Loaded(model) => break model,
                LoadOutcome::Failed { message, .. } => panic!("load failed: {}", message.display()),
            }
        }
        assert!(Instant::now() < deadline, "timeout");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(loaded.supports_quality);
    assert!((loaded.quality - 0.25).abs() < 1.0e-6);
    let model = loaded.model.as_mut();
    let input = [0.01f32; 128];
    let mut output = [0.0f32; 128];
    model.process(&input, &mut output);
    enter_audio();
    let before = allocations();
    let dealloc_before = deallocations();
    for _ in 0..8 {
        model.process(&input, &mut output);
    }
    let after = allocations();
    let dealloc_after = deallocations();
    leave_audio();
    assert_eq!(after, before, "slimmable quality transition allocated");
    assert_eq!(
        dealloc_after, dealloc_before,
        "slimmable quality transition deallocated"
    );
    assert!(audio.model_retired.push(loaded).is_ok());
    stop_loader(&engine, loader);
}

/// The slimmable WaveNet fixture exposes three tiers on its first array
/// (channels 1, 2, 3) and two on its second (1, 2).  Each requested quality
/// must deliver a model that plays exactly the widths of that quality's tier.
#[test]
fn slimmable_wavenet_plays_the_widths_of_the_requested_quality() {
    let path = fixture("slimmable_wavenet.nam");
    let engine = Arc::new(EngineShared::new());
    let (loader, mut audio) = start_loader(&engine, 48_000, 1024);
    for (quality, expected) in [
        (1.0_f32, [3_usize, 2]),
        (0.6, [2, 2]),
        (0.4, [2, 1]),
        (0.0, [1, 1]),
    ] {
        assert!(audio
            .model_requests
            .push(LoadRequest {
                path: ModelPath::from_path(&path).expect("path fits"),
                quality,
                kind: LoadKind::User,
                calibrate_input: true,
                normalise_output: true,
                interface_dbu: 12.0,
            })
            .is_ok());
        let deadline = Instant::now() + Duration::from_secs(30);
        let loaded = loop {
            if let Some(outcome) = audio.model_outcomes.pop() {
                match outcome {
                    LoadOutcome::Loaded(model) => break model,
                    LoadOutcome::Failed { message, .. } => {
                        panic!("quality {quality}: load failed: {}", message.display())
                    }
                }
            }
            assert!(Instant::now() < deadline, "quality {quality}: timeout");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(loaded.supports_quality, "quality {quality}");
        assert_eq!(loaded.quality, quality, "quality {quality}");
        let widths: Vec<usize> = match loaded.model.as_ref() {
            StaticModel::WavenetDyn(model) => model.arrays().iter().map(|a| a.ch()).collect(),
            _ => panic!("quality {quality}: the fixture did not load as WavenetDyn"),
        };
        assert_eq!(widths, expected, "quality {quality}");
        assert!(audio.model_retired.push(loaded).is_ok());
    }
    stop_loader(&engine, loader);
}

#[test]
fn loads_a_44100_model_through_the_resampler() {
    let directory = std::env::temp_dir().join(format!("nam-tui-resample-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let path = directory.join("resampled.nam");
    let json = br#"{"version":"0.7.0","architecture":"Linear",
        "config":{"receptive_field":1,"bias":false},"weights":[1.0],
        "sample_rate":44100}"#;
    std::fs::write(&path, json).expect("write model");

    let engine = Arc::new(EngineShared::new());
    let (loader, mut audio) = start_loader(&engine, 48_000, 4096);
    let model_path = ModelPath::from_path(&path).expect("path fits");
    assert!(audio
        .model_requests
        .push(LoadRequest {
            path: model_path,
            quality: 1.0,
            kind: LoadKind::User,
            calibrate_input: true,
            normalise_output: true,
            interface_dbu: 12.0,
        })
        .is_ok());

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut loaded = loop {
        if Instant::now() > deadline {
            panic!("timeout loading 44.1 kHz model");
        }
        if let Some(outcome) = audio.model_outcomes.pop() {
            match outcome {
                LoadOutcome::Loaded(model) => break model,
                LoadOutcome::Failed { message, .. } => {
                    panic!("load failed: {}", message.display())
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    assert_eq!(loaded.sample_rate, 44_100, "native model rate");
    assert!(loaded.resampler.is_some());
    assert_eq!(loaded.resampler_latency_frames, 7);
    let resampler = loaded.resampler.as_mut().expect("resampler");
    assert!(resampler.latency_samples(48_000) > 0);
    let host = vec![0.1f32; 1024];
    let mut left = vec![0.0f32; 4096];
    let mut right = vec![0.0f32; 4096];
    let mut model_out = vec![0.0f32; 4096];
    let mut host_out = vec![0.0f32; 1024];
    let mut host_out_r = vec![0.0f32; 1024];
    let input_progress = resampler.process_input_mono(&host, &mut left, &mut right);
    assert_eq!(input_progress.samples_read, host.len());
    assert!(input_progress.samples_written > 0);
    loaded.model.process(
        &left[..input_progress.samples_written],
        &mut model_out[..input_progress.samples_written],
    );
    let output_progress = resampler.process_output_mono(
        &model_out[..input_progress.samples_written],
        &mut host_out,
        &mut host_out_r,
    );
    assert_eq!(output_progress.samples_written, host.len());
    assert!(output_progress.samples_read <= input_progress.samples_written);
    assert!(host_out.iter().all(|sample| sample.is_finite()));
    assert!(audio.model_retired.push(loaded).is_ok());
    stop_loader(&engine, loader);
    std::fs::remove_dir_all(&directory).expect("cleanup");
}

#[test]
fn loads_a_96000_model_and_resamples_a_full_block() {
    let directory =
        std::env::temp_dir().join(format!("nam-tui-resample-96-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let path = directory.join("resampled96.nam");
    let json = br#"{"version":"0.7.0","architecture":"Linear",
        "config":{"receptive_field":1,"bias":false},"weights":[1.0],
        "sample_rate":96000}"#;
    std::fs::write(&path, json).expect("write model");
    let engine = Arc::new(EngineShared::new());
    let (loader, mut audio) = start_loader(&engine, 48_000, 4096);
    assert!(audio
        .model_requests
        .push(LoadRequest {
            path: ModelPath::from_path(&path).expect("path"),
            quality: 1.0,
            kind: LoadKind::User,
            calibrate_input: true,
            normalise_output: true,
            interface_dbu: 12.0,
        })
        .is_ok());
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut loaded = loop {
        if Instant::now() > deadline {
            panic!("timeout loading 96 kHz model");
        }
        if let Some(outcome) = audio.model_outcomes.pop() {
            match outcome {
                LoadOutcome::Loaded(model) => break model,
                LoadOutcome::Failed { message, .. } => {
                    panic!("load failed: {}", message.display())
                }
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let resampler = loaded.resampler.as_mut().expect("resampler");
    let host = vec![0.1f32; 1024];
    let mut left = vec![0.0f32; 4096];
    let mut right = vec![0.0f32; 4096];
    let mut model_out = vec![0.0f32; 4096];
    let mut host_out = vec![0.0f32; 1024];
    let mut host_out_r = vec![0.0f32; 1024];
    let input_progress = resampler.process_input_mono(&host, &mut left, &mut right);
    assert_eq!(input_progress.samples_read, host.len());
    loaded.model.process(
        &left[..input_progress.samples_written],
        &mut model_out[..input_progress.samples_written],
    );
    let output_progress = resampler.process_output_mono(
        &model_out[..input_progress.samples_written],
        &mut host_out,
        &mut host_out_r,
    );
    assert_eq!(output_progress.samples_written, host.len());
    assert!(output_progress.samples_read > 0);
    assert!(audio.model_retired.push(loaded).is_ok());
    stop_loader(&engine, loader);
    std::fs::remove_dir_all(&directory).expect("cleanup");
}
