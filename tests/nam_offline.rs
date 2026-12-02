//! Offline integration tests for the in-process NAM engine.
//!
//! Small deterministic fixtures run unconditionally.  The external real-model
//! test is opt-in via `NAM_TUI_TEST_MODEL` (and is `#[ignore]`).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use nam_tui::ipc::ModelPath;
use nam_tui::nam::{spawn_loader, stop_loader, LoadKind, LoadOutcome, LoadRequest};
use nam_tui::shared::{lock, split_queues, AudioQueues, EngineShared};
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;
use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};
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

fn test_model() -> PathBuf {
    fixture("linear.nam")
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
    let path = test_model();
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
    nam_tui::alloc_audit::enter_audio();
    let allocations_before = nam_tui::alloc_audit::allocations();
    let deallocations_before = nam_tui::alloc_audit::deallocations();
    for _ in 0..8 {
        model.process(&input, &mut output);
        assert!(output.iter().all(|sample| sample.is_finite()));
    }
    let allocations_after = nam_tui::alloc_audit::allocations();
    let deallocations_after = nam_tui::alloc_audit::deallocations();
    nam_tui::alloc_audit::leave_audio();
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

    nam_tui::alloc_audit::enter_audio();
    let allocations_before = nam_tui::alloc_audit::allocations();
    let deallocations_before = nam_tui::alloc_audit::deallocations();
    for _ in 0..4 {
        let os_len = engine.upsample(&input, &mut oversampled_in, None);
        assert_eq!(os_len, block * 4);
        model.process(&oversampled_in[..os_len], &mut oversampled_out[..os_len]);
        let native = engine.downsample(&oversampled_out[..os_len], &mut output, None);
        assert_eq!(native, block);
        assert!(output.iter().all(|sample| sample.is_finite()));
    }
    let allocations_after = nam_tui::alloc_audit::allocations();
    let deallocations_after = nam_tui::alloc_audit::deallocations();
    nam_tui::alloc_audit::leave_audio();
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
    nam_tui::alloc_audit::enter_audio();
    let before = nam_tui::alloc_audit::allocations();
    let dealloc_before = nam_tui::alloc_audit::deallocations();
    for _ in 0..8 {
        adapter.process_block(&mut block, None);
        assert!(block.iter().all(|sample| sample.is_finite()));
    }
    let after = nam_tui::alloc_audit::allocations();
    let dealloc_after = nam_tui::alloc_audit::deallocations();
    nam_tui::alloc_audit::leave_audio();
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
    nam_tui::alloc_audit::enter_audio();
    let before = nam_tui::alloc_audit::allocations();
    let dealloc_before = nam_tui::alloc_audit::deallocations();
    for _ in 0..8 {
        model.process(&input, &mut output);
    }
    let after = nam_tui::alloc_audit::allocations();
    let dealloc_after = nam_tui::alloc_audit::deallocations();
    nam_tui::alloc_audit::leave_audio();
    assert_eq!(after, before, "slimmable quality transition allocated");
    assert_eq!(
        dealloc_after, dealloc_before,
        "slimmable quality transition deallocated"
    );
    assert!(audio.model_retired.push(loaded).is_ok());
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
    assert_eq!(loaded.sample_rate, 44_100);
    assert!(loaded.details.contains("44100 Hz"));
    assert!(loaded.resampler.is_some());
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
