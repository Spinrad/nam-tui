//! Latency truth tests: the lag between the dry and the processed signal,
//! measured with an impulse and with guitar-band noise, at 48 kHz in
//! 128-sample blocks.
//!
//! The criterion is the lag, not the amplitude: an oversampled impulse is
//! filtered, so its peak is not 1.0 even when the two paths line up.

use super::*;
use crate::alsa::pcm::SampleFormat;
use crate::audio::align::{
    band_lag, guitar_band_noise, measure_ir_delay, measure_resampler_delay, ALIGN_NOISE_LEN,
    ALIGN_RMS_DB, ALIGN_SEED, ALIGN_SKIP,
};
use crate::audio::trace::NoTrace;
use crate::ipc::SpscQueue;
use crate::nam::{LoadOutcome, LoadRequest};
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::prelude::*;

const RATE: u32 = 48_000;
const BLOCK: u32 = 128;
const IMPULSE_AT: usize = 1000;
const IMPULSE_BLOCKS: usize = 40;
/// The cabinet partition size used by the application (`CAB_PARTITION`).
const IR_PARTITION: usize = 64;

#[derive(Clone, Copy)]
struct CaseSpec {
    model: &'static str,
    oversample: u8,
    ir: Option<&'static str>,
    expected_oversample: u32,
    expected_resampler: u32,
    expected_cab: u32,
    impulse_tolerance: i32,
}

impl CaseSpec {
    fn published_latency(&self) -> u32 {
        self.expected_oversample + self.expected_resampler + self.expected_cab
    }
}

const CASE_A: CaseSpec = CaseSpec {
    model: "linear_delay_0_pos.nam",
    oversample: 0,
    ir: None,
    expected_oversample: 0,
    expected_resampler: 0,
    expected_cab: 0,
    impulse_tolerance: 0,
};

const CASE_B: CaseSpec = CaseSpec {
    model: "linear_delay_0_pos.nam",
    oversample: 1,
    ir: None,
    expected_oversample: 12,
    expected_resampler: 0,
    expected_cab: 0,
    impulse_tolerance: 0,
};

const CASE_C: CaseSpec = CaseSpec {
    model: "linear_delay_0_pos.nam",
    oversample: 2,
    ir: None,
    expected_oversample: 18,
    expected_resampler: 0,
    expected_cab: 0,
    impulse_tolerance: 0,
};

const CASE_D: CaseSpec = CaseSpec {
    model: "linear_delay_0_pos.nam",
    oversample: 0,
    ir: Some("dirac_48000.wav"),
    expected_oversample: 0,
    expected_resampler: 0,
    expected_cab: 64,
    impulse_tolerance: 0,
};

const CASE_E: CaseSpec = CaseSpec {
    model: "linear_delay_0_pos.nam",
    oversample: 0,
    ir: Some("dirac_44100.wav"),
    expected_oversample: 0,
    expected_resampler: 0,
    expected_cab: 68,
    impulse_tolerance: 0,
};

const CASE_F: CaseSpec = CaseSpec {
    model: "linear_delay_0_pos_44100.nam",
    oversample: 0,
    ir: None,
    expected_oversample: 0,
    expected_resampler: 7,
    expected_cab: 0,
    impulse_tolerance: 1,
};

#[derive(Clone, Copy, Debug)]
struct Published {
    oversample: u32,
    resampler: u32,
    cab: u32,
}

struct Run {
    samples: Vec<f32>,
    published: Published,
}

fn fixture_model(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(name)
}

fn fixture_ir(name: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/irs")
        .join(name)
}

/// Loads a truth fixture the way the loader loads a real model, then pins the
/// calibration multipliers to unity. The loader's LUT residual at 0 dB is
/// `1.0000014`; it is a gain, not a delay, and these tests compare dry and
/// processed samples, so unity keeps the comparison exact.
fn load_model(name: &str) -> Box<LoadedNam> {
    let path = fixture_model(name);
    let system = SystemSnapshot::capture();
    let mut pair = load_and_build_model(&path, &system, false, LoadOptions::default())
        .unwrap_or_else(|error| panic!("{name}: {error:#}"));
    let native_rate = pair.sample_rate;
    let mut model = pair.model_l.take().expect("mono model");
    model
        .set_max_buffer_size(MAX_MODEL_BLOCK as usize)
        .expect("max buffer");
    model
        .reset(native_rate, MAX_MODEL_BLOCK as usize)
        .expect("reset");
    let dispatch_profile = crate::nam::model::dispatch_profile(&model);
    let mut loaded = LoadedNam::for_test(model, native_rate, Some(MAX_MODEL_BLOCK as usize), &path)
        .with_os_window(MAX_MODEL_BLOCK as usize)
        .with_architecture(pair.architecture)
        .with_topology(&pair.topology)
        .with_dispatch_profile(dispatch_profile)
        .with_calibration(1.0, 1.0);
    if native_rate != RATE {
        let mut resampler = NamResampler::new_simple(RATE, native_rate).expect("resampler");
        let latency = measure_resampler_delay(&mut resampler, RATE)
            .unwrap_or_else(|_| resampler.latency_samples(RATE));
        resampler.reset();
        loaded = loaded
            .with_resampler(resampler, latency)
            .with_resample_carry(MAX_MODEL_BLOCK as usize + 512);
    }
    Box::new(loaded)
}

fn peak_index(samples: &[f32]) -> usize {
    samples
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.abs().partial_cmp(&b.1.abs()).expect("finite output"))
        .map(|(index, _)| index)
        .expect("non-empty signal")
}

/// Rule 1: delay of the maximum of `|processed|` relative to the maximum of
/// `|dry|`, in samples.
fn impulse_lag(dry: &[f32], processed: &[f32]) -> i32 {
    peak_index(processed) as i32 - peak_index(dry) as i32
}

fn impulse_input() -> Vec<f32> {
    let mut input = vec![0.0f32; IMPULSE_BLOCKS * BLOCK as usize];
    input[IMPULSE_AT] = 1.0;
    input
}

fn run_case(spec: &CaseSpec, input: &[f32], initial_bypass: bool) -> Run {
    assert_eq!(
        input.len() % BLOCK as usize,
        0,
        "input must be a whole number of blocks"
    );
    let blocks = input.len() / BLOCK as usize;
    let engine = EngineShared::new();
    engine.loader_alive.store(true, Ordering::Release);
    let rt_status = RtStatusFlags::new();
    let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
    let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
    let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
    let (mut cab_requests_tx, mut cab_requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
    let (mut cab_retired_tx, _cab_retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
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
        .push(LoadOutcome::Loaded(load_model(spec.model)))
        .unwrap_or_else(|_| panic!("outcome queue full"));
    models.poll(&engine, BLOCK as usize);
    assert!(models.current().is_some(), "fixture did not install");

    if let Some(name) = spec.ir {
        let ir = CabSimIr::load(&fixture_ir(name), RATE, false)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let ir_align_samples = measure_ir_delay(&ir.samples, RATE).unwrap_or(0);
        let conv = ConvEngine::new(&ir.samples, IR_PARTITION).unwrap_or_else(|e| panic!("{e}"));
        let adapter = CabSimAdapter::new(Box::new(conv)).unwrap_or_else(|e| panic!("{e}"));
        cab_requests_tx
            .push(CabCommand::Set {
                ir_align_samples,
                adapter: Box::new(adapter),
                ir_len: ir.samples.len(),
            })
            .unwrap_or_else(|_| panic!("cab command queue full"));
    }
    cab.poll(&mut cab_requests_rx);
    let cab_enabled = spec.ir.is_some();
    engine.controls.set_cab_enabled(cab_enabled);
    engine.controls.set_oversample(spec.oversample);
    engine.controls.set_bypass(initial_bypass);
    let cab_latency = cab.latency(cab_enabled);
    engine
        .telemetry
        .set_cab(cab.is_active(cab_enabled), cab_latency);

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
    };
    let needed = BLOCK as usize * 8;
    let mut left = Vec::with_capacity(input.len());

    for index in 0..blocks {
        let start = index * BLOCK as usize;
        buffers.input[..BLOCK as usize].copy_from_slice(&input[start..start + BLOCK as usize]);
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
        for chunk in buffers.playback_raw[..needed].as_chunks::<8>().0 {
            left.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
        }
    }

    Run {
        samples: left,
        published: Published {
            oversample: engine
                .telemetry
                .oversample_latency_frames
                .load(Ordering::Relaxed),
            resampler: engine
                .telemetry
                .resampler_latency_frames
                .load(Ordering::Relaxed),
            cab: engine.telemetry.cab_latency_frames.load(Ordering::Relaxed),
        },
    }
}

/// Runs the same input once with the bypass fully engaged (dry only) and once
/// fully released (processed only). Both fades are finished from the first
/// sample because `BypassCrossfade` starts at its target.
fn run_pair(spec: &CaseSpec, input: &[f32]) -> (Vec<f32>, Vec<f32>, Published) {
    let dry = run_case(spec, input, true);
    let processed = run_case(spec, input, false);
    (dry.samples, processed.samples, processed.published)
}

fn check_case(spec: &CaseSpec) {
    let mut failures: Vec<String> = Vec::new();

    let impulse = impulse_input();
    let (dry_impulse, processed_impulse, published) = run_pair(spec, &impulse);
    let impulse_lag = impulse_lag(&dry_impulse, &processed_impulse);
    println!(
        "{}: published oversampling={} resampler={} cabinet={} sum={}; impulse lag={}",
        spec.model,
        published.oversample,
        published.resampler,
        published.cab,
        published.oversample + published.resampler + published.cab,
        impulse_lag
    );
    if published.oversample != spec.expected_oversample
        || published.resampler != spec.expected_resampler
        || published.cab != spec.expected_cab
    {
        failures.push(format!(
            "published chain latency {:?} != expected ({}, {}, {})",
            published, spec.expected_oversample, spec.expected_resampler, spec.expected_cab
        ));
    }
    if impulse_lag.abs() > spec.impulse_tolerance {
        failures.push(format!(
            "impulse lag {impulse_lag} is outside +/-{}",
            spec.impulse_tolerance
        ));
    }

    let band = guitar_band_noise(ALIGN_NOISE_LEN, RATE, ALIGN_SEED, ALIGN_RMS_DB);
    let (dry_band, processed_band, _) = run_pair(spec, &band);
    let (band_lag, correlation) = band_lag(&dry_band, &processed_band, -64..=64, ALIGN_SKIP, 0.9)
        .expect("band correlation peak");
    println!(
        "{}: published latency {}; band lag={} correlation={:.12}",
        spec.model,
        spec.published_latency(),
        band_lag,
        correlation
    );
    if band_lag != 0 {
        failures.push(format!("band lag {band_lag} != 0"));
    }
    if correlation <= 0.0 {
        failures.push(format!(
            "band correlation {correlation:.12} is not positive"
        ));
    }

    if !failures.is_empty() {
        panic!("{}", failures.join("\n"));
    }
}

#[test]
fn lag_rules_find_a_three_sample_delay() {
    let mut signal = vec![0.0f32; 4096];
    signal[1500] = 1.0;
    signal[1700] = -0.5;
    signal[2000] = 0.25;
    let mut delayed = vec![0.0f32; signal.len()];
    delayed[3..].copy_from_slice(&signal[..signal.len() - 3]);

    assert_eq!(impulse_lag(&signal, &delayed), 3);
    let (band_lag, correlation) =
        band_lag(&signal, &delayed, -64..=64, ALIGN_SKIP, 0.9).expect("clear peak");
    assert_eq!(band_lag, 3);
    assert!((correlation - 1.0).abs() < 1.0e-12);
}

#[test]
fn band_lag_is_negative_for_an_inverted_copy() {
    let mut signal = vec![0.0f32; 4096];
    signal[1500] = 1.0;
    signal[1700] = -0.5;
    signal[2000] = 0.25;
    let inverted: Vec<f32> = signal.iter().map(|sample| -sample).collect();

    let (band_lag, correlation) =
        band_lag(&signal, &inverted, -64..=64, ALIGN_SKIP, 0.9).expect("negative peak");
    assert_eq!(band_lag, 0);
    assert!(correlation < 0.0);
    assert!((correlation + 1.0).abs() < 1.0e-12);
    assert_eq!(impulse_lag(&signal, &inverted), 0);
}

#[test]
fn case_a_off_no_ir_dry_wet_lag_is_zero() {
    check_case(&CASE_A);
}

#[test]
fn case_b_x2_no_ir_dry_wet_lag_is_zero() {
    check_case(&CASE_B);
}

#[test]
fn case_c_x4_no_ir_dry_wet_lag_is_zero() {
    check_case(&CASE_C);
}

#[test]
fn case_d_off_dirac_48k_dry_wet_lag_is_zero() {
    check_case(&CASE_D);
}

// The IR was resampled from 44.1 kHz and starts four samples in. Its measured
// start delay is now part of the published cabinet latency, so the dry and
// processed paths align with both rules.
#[test]
fn case_e_off_dirac_44100_dry_wet_lag_is_zero() {
    check_case(&CASE_E);
}

// A minimum-phase resampler has no single delay, and an impulse weights the
// high frequencies more than the guitar band. The measured guitar-band delay
// is now the published resampler latency, so the band rule gives zero; the
// impulse rule may differ by one sample, which is why the tolerance is 1.
#[test]
fn case_f_44100_model_off_dry_wet_lag_is_zero() {
    check_case(&CASE_F);
}
