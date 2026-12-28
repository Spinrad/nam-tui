//! Offline, deterministic benchmark.  It never opens ALSA.

use std::hint::black_box;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use neural_amp_modeler_rs::prelude::*;
use neural_amp_modeler_rs::rt_hardening::PmQosGuard;
use serde::Serialize;

use crate::audio::cab::CabConvolver;
use crate::audio::gate::{Gate, GateKind, GateSettings};
use crate::audio::trace::STAGE_STATS_CLOCK_READS;
use crate::cli::Config;
use crate::error::{AppError, Result};
use crate::models;
use crate::rt::{self, CpuSleep, Hardening};
use crate::system::collect::{CpuSpeed, SysRoot};

const BLOCKS: [usize; 6] = [16, 32, 64, 128, 256, 512];
const PASSES: usize = 5;
const SCHEMA_VERSION: u32 = 4;
const WARMUP_BLOCKS: usize = 8;
const MIN_AUDIO_SECONDS: f64 = 1.0;
const CONTAINER_TARGET: f32 = 0.25;
const CONTAINER_DURATION_SECONDS: f64 = 0.30;
const SILENCE_SECONDS: f64 = 5.0;
const WINDOW_MS: usize = 10;
const AMPLITUDE: f32 = 0.251_188_64; // -12 dBFS peak

#[derive(Serialize)]
struct Report {
    schema_version: u32,
    host_arch: &'static str,
    pointer_bits: u32,
    model: String,
    variant: &'static str,
    sample_rate: u32,
    #[serde(flatten)]
    cpu: CpuReport,
    clock_source: String,
    tsc_hz_est: f64,
    timer_overhead_ns: f64,
    stage_timer_overhead_ns: f64,
    cases: Vec<Case>,
    container: Option<ContainerReport>,
    silence: SilenceReport,
}

/// Where the benchmark ran and at what speed.
#[derive(Debug, Serialize)]
struct CpuReport {
    /// `None` when Linux chose, and changed its mind as it liked.
    bench_cpu: Option<usize>,
    cpu_isolated: bool,
    cpu_sleep: &'static str,
    cpu_governor: String,
    cpu_cur_freq_khz: u64,
    cpu_lowest_freq_khz: u64,
    cpu_max_freq_khz: u64,
    warnings: Vec<String>,
}

#[derive(Serialize)]
struct Case {
    block: usize,
    passes: usize,
    audio_seconds: f64,
    ns_per_sample_median: f64,
    ns_per_sample_min: f64,
    ns_per_sample_worst_pass: f64,
    tsc_ticks_per_sample_median: f64,
    budget_percent_median: f64,
    ns_per_block_median: f64,
}

#[derive(Serialize)]
struct SilenceReport {
    ftz_on: SilenceTiming,
    ftz_off: SilenceTiming,
}

#[derive(Serialize)]
struct SilenceTiming {
    block: usize,
    passes: usize,
    note_seconds: f64,
    silence_seconds: f64,
    note_median_ns: f64,
    note_max_ns: f64,
    silence_median_ns: f64,
    silence_max_ns: f64,
    tail_peak: f32,
    finite: bool,
}

#[derive(Serialize)]
struct ContainerReport {
    cases: Vec<ContainerCase>,
}

#[derive(Serialize)]
struct ContainerCase {
    prewarm_on_reset: bool,
    oversample: u8,
    switch_us: f64,
    settle_ms: f64,
    windows: Vec<Window>,
    finite: bool,
}

#[derive(Serialize)]
struct Window {
    start_ms: u64,
    max_error: f32,
    rms_db: f32,
}

pub fn run(config: &Config) -> Result<()> {
    let system = SystemSnapshot::capture();
    let mut place = Place::like_a_session(config)?;
    eprintln!("{}", place.description());
    let (mut model, model_label, variant, rate) = load_model(config, &system)?;
    model
        .set_max_buffer_size(crate::audio::MAX_MODEL_BLOCK as usize)
        .map_err(|error| AppError::Audio(format!("bench: buffer model: {error}")))?;
    model
        .reset(rate, crate::audio::MAX_MODEL_BLOCK as usize)
        .map_err(|error| AppError::Audio(format!("bench: reset model: {error}")))?;

    neural_amp_modeler_rs::common::tsc::calibrate_tsc();
    // SAFETY: only this benchmark thread's FP control register is changed.
    unsafe {
        neural_amp_modeler_rs::math::common::set_daz_ftz();
    }
    let timer_overhead_ns = measure_timer_overhead();
    let tsc_hz_est = estimate_tsc_hz();
    let mut cases = Vec::new();
    for block in BLOCKS {
        cases.push(measure_process(&mut model, rate, block)?);
        place.note_speed();
    }
    let silence = SilenceReport {
        ftz_on: measure_silence(&mut model, rate, true)?,
        ftz_off: measure_silence(&mut model, rate, false)?,
    };
    place.note_speed();
    let container = if matches!(model.as_ref(), StaticModel::Container(_)) {
        Some(measure_container(config, &system, rate)?)
    } else {
        None
    };
    let cpu = place.report();
    for warning in &cpu.warnings {
        eprintln!("Warning: {warning}");
    }
    let clock_source = SysRoot::default().clocksource();
    let report = Report {
        schema_version: SCHEMA_VERSION,
        host_arch: std::env::consts::ARCH,
        pointer_bits: usize::BITS,
        model: model_label,
        variant,
        sample_rate: rate,
        cpu,
        clock_source,
        tsc_hz_est,
        timer_overhead_ns,
        stage_timer_overhead_ns: stage_timer_overhead(timer_overhead_ns),
        cases,
        container,
        silence,
    };
    write_report(&report, config)
}

fn load_model(
    config: &Config,
    system: &SystemSnapshot,
) -> Result<(Box<StaticModel>, String, &'static str, u32)> {
    if let Some(path) = config.model.as_deref() {
        let pair = load_and_build_model(path, system, false, LoadOptions::default())
            .map_err(|error| AppError::Audio(format!("bench: loading: {error:#}")))?;
        let model = pair
            .model_l
            .ok_or_else(|| AppError::Audio("bench: no mono model".to_string()))?;
        let variant = crate::nam::model::dispatch_profile(&model);
        return Ok((model, path.display().to_string(), variant, pair.sample_rate));
    }
    let roots = config.resolved_models_dirs();
    if let Some(path) = models::first_available_model(&roots) {
        let pair = load_and_build_model(&path, system, false, LoadOptions::default())
            .map_err(|error| AppError::Audio(format!("bench: loading: {error:#}")))?;
        let model = pair
            .model_l
            .ok_or_else(|| AppError::Audio("bench: no mono model".to_string()))?;
        let variant = crate::nam::model::dispatch_profile(&model);
        return Ok((model, path.display().to_string(), variant, pair.sample_rate));
    }
    let json = br#"{"version":"0.7.0","architecture":"Linear",
        "config":{"receptive_field":1,"bias":false},"weights":[1.0],
        "sample_rate":48000}"#;
    let pair = load_and_build_model_from_bytes(json, system, false, LoadOptions::default())
        .map_err(|error| AppError::Audio(format!("bench: synthetic model: {error:#}")))?;
    let model = pair
        .model_l
        .ok_or_else(|| AppError::Audio("bench: no synthetic model".to_string()))?;
    let variant = crate::nam::model::dispatch_profile(&model);
    Ok((
        model,
        "synthetic-linear".to_string(),
        variant,
        pair.sample_rate,
    ))
}

fn make_signal(rate: u32) -> Vec<f32> {
    let length = rate as usize + 2048;
    let mut signal = Vec::with_capacity(length);
    for index in 0..length {
        signal.push(AMPLITUDE * ((index as f32) * 0.01).sin());
    }
    signal
}

#[cfg(target_arch = "x86_64")]
fn read_cycles() -> u64 {
    // SAFETY: LFENCE+RDTSC only reads the cycle counter; no memory side effects.
    unsafe {
        core::arch::x86_64::_mm_lfence();
        core::arch::x86_64::_rdtsc()
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn read_cycles() -> u64 {
    neural_amp_modeler_rs::common::tsc::rdtsc_nanos()
}

fn measure_process(model: &mut StaticModel, rate: u32, block: usize) -> Result<Case> {
    let signal = make_signal(rate);
    let mut output = vec![0.0f32; block];
    for index in 0..WARMUP_BLOCKS {
        let start = (index * block) % (signal.len() - block);
        model.process(&signal[start..start + block], &mut output);
    }
    let iterations = ((rate as f64 * MIN_AUDIO_SECONDS) / block as f64).ceil() as usize;
    let audio_seconds = (iterations * block) as f64 / rate as f64;
    let mut ns_samples = Vec::with_capacity(PASSES);
    let mut ticks_samples = Vec::with_capacity(PASSES);
    let mut budget_samples = Vec::with_capacity(PASSES);
    let mut block_ns_samples = Vec::with_capacity(PASSES);
    for _ in 0..PASSES {
        let start = Instant::now();
        let start_cycles = read_cycles();
        for index in 0..iterations {
            let offset = (index * block) % (signal.len() - block);
            model.process(&signal[offset..offset + block], &mut output);
            black_box(&output);
        }
        let elapsed = start.elapsed();
        let ticks = read_cycles().wrapping_sub(start_cycles);
        let ns_per_block = elapsed.as_nanos() as f64 / iterations as f64;
        let ns_per_sample = ns_per_block / block as f64;
        let budget_ns = block as f64 / rate as f64 * 1.0e9;
        ns_samples.push(ns_per_sample);
        ticks_samples.push(ticks as f64 / (iterations * block) as f64);
        budget_samples.push(ns_per_block / budget_ns * 100.0);
        block_ns_samples.push(ns_per_block);
        if !output.iter().all(|sample| sample.is_finite()) {
            return Err(AppError::Audio("bench: non-finite output".to_string()));
        }
    }
    Ok(Case {
        block,
        passes: PASSES,
        audio_seconds,
        ns_per_sample_median: median(&mut ns_samples),
        ns_per_sample_min: ns_samples.iter().copied().fold(f64::INFINITY, f64::min),
        ns_per_sample_worst_pass: ns_samples.iter().copied().fold(f64::NEG_INFINITY, f64::max),
        tsc_ticks_per_sample_median: median(&mut ticks_samples),
        budget_percent_median: median(&mut budget_samples),
        ns_per_block_median: median(&mut block_ns_samples),
    })
}

fn measure_silence(model: &mut StaticModel, rate: u32, ftz: bool) -> Result<SilenceTiming> {
    set_ftz(ftz);
    let block = 128usize;
    let signal = make_signal(rate);
    let mut input = vec![0.0f32; block];
    let mut output = vec![0.0f32; block];
    let note_blocks = (rate as usize / block).max(1);
    let silence_blocks = (SILENCE_SECONDS * rate as f64 / block as f64).ceil() as usize;
    let mut note_times = Vec::with_capacity(note_blocks * PASSES);
    let mut silence_times = Vec::with_capacity(silence_blocks * PASSES);
    let mut tail_peak = 0.0f32;
    let mut finite = true;
    let settings = GateSettings {
        enabled: true,
        kind: GateKind::NamTui,
        threshold_db: -40.0,
        ..GateSettings::default()
    };
    for _ in 0..PASSES {
        let mut gate = Gate::new();
        let mut cab = CabConvolver::new(&[1.0, 0.5, 0.25, 0.125])
            .map_err(|error| AppError::Audio(format!("bench: {error}")))?;
        model
            .reset(rate, crate::audio::MAX_MODEL_BLOCK as usize)
            .map_err(|error| AppError::Audio(format!("bench: reset silence: {error}")))?;
        for block_index in 0..note_blocks {
            let offset = (block_index * block) % (signal.len() - block);
            input.copy_from_slice(&signal[offset..offset + block]);
            let start = Instant::now();
            run_chain(
                model,
                &mut input,
                &mut output,
                &mut gate,
                settings,
                &mut cab,
                block,
                rate,
            );
            note_times.push(start.elapsed().as_nanos() as f64);
        }
        for index in 0..silence_blocks {
            input.fill(0.0);
            let start = Instant::now();
            run_chain(
                model,
                &mut input,
                &mut output,
                &mut gate,
                settings,
                &mut cab,
                block,
                rate,
            );
            silence_times.push(start.elapsed().as_nanos() as f64);
            if index > 0 {
                tail_peak = tail_peak.max(
                    output
                        .iter()
                        .fold(0.0f32, |peak, sample| peak.max(sample.abs())),
                );
            }
            if !output.iter().all(|sample| sample.is_finite()) {
                finite = false;
            }
        }
    }
    set_ftz(true);
    Ok(SilenceTiming {
        block,
        passes: PASSES,
        note_seconds: note_blocks as f64 * block as f64 / rate as f64,
        silence_seconds: silence_blocks as f64 * block as f64 / rate as f64,
        note_median_ns: median(&mut note_times),
        note_max_ns: note_times.iter().copied().fold(0.0, f64::max),
        silence_median_ns: median(&mut silence_times),
        silence_max_ns: silence_times.iter().copied().fold(0.0, f64::max),
        tail_peak,
        finite,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "offline harness passes model, buffers and timer state separately; to be grouped with the engine.rs refactor tracked in the roadmap"
)]
fn run_chain(
    model: &mut StaticModel,
    input: &mut [f32],
    output: &mut [f32],
    gate: &mut Gate,
    settings: GateSettings,
    cab: &mut CabConvolver,
    block: usize,
    rate: u32,
) {
    gate.process(&input[..block], rate, &settings);
    gate.apply_before(input);
    model.process(input, output);
    cab.process_block(output);
}

struct OsScratch {
    in2: Vec<f32>,
    out2: Vec<f32>,
    in4: Vec<f32>,
    out4: Vec<f32>,
}

impl OsScratch {
    fn new(block: usize) -> Self {
        Self {
            in2: vec![0.0; block * 2],
            out2: vec![0.0; block * 2],
            in4: vec![0.0; block * 4],
            out4: vec![0.0; block * 4],
        }
    }
}

fn measure_container(
    config: &Config,
    system: &SystemSnapshot,
    rate: u32,
) -> Result<ContainerReport> {
    let (mut subject, _, _, _) = load_model(config, system)?;
    let (mut reference, _, _, _) = load_model(config, system)?;
    subject
        .set_max_buffer_size(crate::audio::MAX_MODEL_BLOCK as usize)
        .map_err(|error| AppError::Audio(format!("bench: container subject: {error}")))?;
    reference
        .set_max_buffer_size(crate::audio::MAX_MODEL_BLOCK as usize)
        .map_err(|error| AppError::Audio(format!("bench: container reference: {error}")))?;
    let rt_status = RtStatusFlags::new();
    let block = 128usize;
    let signal = make_signal(rate);
    let windows = (CONTAINER_DURATION_SECONDS * 1000.0 / WINDOW_MS as f64).ceil() as usize;
    let blocks = (CONTAINER_DURATION_SECONDS * rate as f64 / block as f64).ceil() as usize;
    let mut cases = Vec::new();

    for prewarm in [true, false] {
        for oversample in [0u8, 1, 2] {
            let mut subject_x2 = OversampleEngine::new(OversampleFactor::X2, block)
                .map_err(|error| AppError::Audio(format!("bench: OS subject: {error}")))?;
            let mut subject_x4 = OversampleEngine::new(OversampleFactor::X4, block)
                .map_err(|error| AppError::Audio(format!("bench: OS subject: {error}")))?;
            let mut reference_x2 = OversampleEngine::new(OversampleFactor::X2, block)
                .map_err(|error| AppError::Audio(format!("bench: OS reference: {error}")))?;
            let mut reference_x4 = OversampleEngine::new(OversampleFactor::X4, block)
                .map_err(|error| AppError::Audio(format!("bench: OS reference: {error}")))?;
            let mut scratch = OsScratch::new(block);
            subject.set_prewarm_on_reset(prewarm);
            subject
                .reset(rate, crate::audio::MAX_MODEL_BLOCK as usize)
                .map_err(|error| AppError::Audio(format!("bench: reset subject: {error}")))?;
            reference.set_prewarm_on_reset(true);
            reference
                .reset(rate, crate::audio::MAX_MODEL_BLOCK as usize)
                .map_err(|error| AppError::Audio(format!("bench: reset reference: {error}")))?;
            subject.set_slimmable_size(1.0, Some(&rt_status));
            reference.set_slimmable_size(CONTAINER_TARGET, Some(&rt_status));
            let mut subject_out = vec![0.0f32; block];
            let mut reference_out = vec![0.0f32; block];
            for index in 0..(rate as usize / block) {
                let offset = (index * block) % (signal.len() - block);
                render_container(
                    &mut subject,
                    &signal[offset..offset + block],
                    &mut subject_out,
                    oversample,
                    &mut subject_x2,
                    &mut subject_x4,
                    &mut scratch,
                );
                render_container(
                    &mut reference,
                    &signal[offset..offset + block],
                    &mut reference_out,
                    oversample,
                    &mut reference_x2,
                    &mut reference_x4,
                    &mut scratch,
                );
            }
            let start = Instant::now();
            subject.set_slimmable_size(CONTAINER_TARGET, Some(&rt_status));
            let switch_us = start.elapsed().as_nanos() as f64 / 1_000.0;

            let mut results = Vec::with_capacity(windows);
            let mut error_samples = Vec::with_capacity(block);
            let mut reference_samples = Vec::with_capacity(block);
            let mut max_error = 0.0f32;
            let mut window_start = 0usize;
            let mut finite = true;
            let mut settle_ms = CONTAINER_DURATION_SECONDS * 1000.0;
            for index in 0..blocks {
                let offset = (index * block) % (signal.len() - block);
                render_container(
                    &mut subject,
                    &signal[offset..offset + block],
                    &mut subject_out,
                    oversample,
                    &mut subject_x2,
                    &mut subject_x4,
                    &mut scratch,
                );
                render_container(
                    &mut reference,
                    &signal[offset..offset + block],
                    &mut reference_out,
                    oversample,
                    &mut reference_x2,
                    &mut reference_x4,
                    &mut scratch,
                );
                for (subject_sample, reference_sample) in
                    subject_out.iter().zip(reference_out.iter())
                {
                    if !subject_sample.is_finite() || !reference_sample.is_finite() {
                        finite = false;
                    }
                    let error = (subject_sample - reference_sample).abs();
                    max_error = max_error.max(error);
                    error_samples.push(error);
                    reference_samples.push(*reference_sample);
                }
                if error_samples.len() >= rate as usize / 1000 * WINDOW_MS {
                    let rms_error = rms(&error_samples);
                    let rms_reference = rms(&reference_samples).max(1.0e-12);
                    let rms_db = 20.0 * (rms_error / rms_reference).max(1.0e-12).log10();
                    let start_ms = window_start as u64 * WINDOW_MS as u64;
                    if rms_db <= -60.0 && settle_ms == CONTAINER_DURATION_SECONDS * 1000.0 {
                        settle_ms = start_ms as f64;
                    }
                    results.push(Window {
                        start_ms,
                        max_error,
                        rms_db,
                    });
                    error_samples.clear();
                    reference_samples.clear();
                    max_error = 0.0;
                    window_start += 1;
                }
            }
            cases.push(ContainerCase {
                prewarm_on_reset: prewarm,
                oversample,
                switch_us,
                settle_ms,
                windows: results,
                finite,
            });
        }
    }
    Ok(ContainerReport { cases })
}

fn render_container(
    model: &mut StaticModel,
    input: &[f32],
    output: &mut [f32],
    oversample: u8,
    x2: &mut OversampleEngine,
    x4: &mut OversampleEngine,
    scratch: &mut OsScratch,
) {
    let len = input.len();
    match oversample {
        1 => {
            let n = x2.upsample(input, &mut scratch.in2[..len * 2], None);
            model.process(&scratch.in2[..n], &mut scratch.out2[..n]);
            x2.downsample(&scratch.out2[..n], output, None);
        }
        2 => {
            let n = x4.upsample(input, &mut scratch.in4[..len * 4], None);
            model.process(&scratch.in4[..n], &mut scratch.out4[..n]);
            x4.downsample(&scratch.out4[..n], output, None);
        }
        _ => model.process(input, output),
    }
}

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples
        .iter()
        .map(|sample| f64::from(*sample) * f64::from(*sample))
        .sum();
    (sum / samples.len() as f64).sqrt() as f32
}

fn median(values: &mut [f64]) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if values.is_empty() {
        0.0
    } else {
        values[values.len() / 2]
    }
}

#[cfg(test)]
fn percentile(values: &mut [f64], fraction: f64) -> f64 {
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    if values.is_empty() {
        return 0.0;
    }
    let index = ((values.len() - 1) as f64 * fraction).round() as usize;
    values[index]
}

fn measure_timer_overhead() -> f64 {
    let iterations = 10_000;
    let start = Instant::now();
    for _ in 0..iterations {
        black_box(Instant::now());
    }
    start.elapsed().as_nanos() as f64 / iterations as f64
}

fn stage_timer_overhead(timer_overhead_ns: f64) -> f64 {
    timer_overhead_ns * f64::from(STAGE_STATS_CLOCK_READS)
}

fn estimate_tsc_hz() -> f64 {
    let start_cycles = read_cycles();
    let start = Instant::now();
    std::thread::sleep(Duration::from_millis(50));
    let elapsed = start.elapsed().as_secs_f64();
    let cycles = read_cycles().wrapping_sub(start_cycles);
    if elapsed > 0.0 {
        cycles as f64 / elapsed
    } else {
        0.0
    }
}

/// The core and the settings of a session, for as long as the benchmark runs.
///
/// The thread stays in normal scheduling: under `SCHED_FIFO`, Linux stops a
/// thread that never waits for a twentieth of the time.
struct Place {
    /// The CPU it is pinned to, or `None` when Linux chooses.
    cpu: Option<usize>,
    isolated: bool,
    cpu_sleep: CpuSleep,
    speed: CpuSpeed,
    lowest_khz: u64,
    warnings: Vec<String>,
    _pm_qos: Option<PmQosGuard>,
}

impl Place {
    fn like_a_session(config: &Config) -> Result<Self> {
        let root = SysRoot::default();
        let mut place = Self {
            cpu: None,
            isolated: false,
            cpu_sleep: CpuSleep::Deep,
            speed: CpuSpeed::default(),
            lowest_khz: u64::MAX,
            warnings: Vec::new(),
            _pm_qos: None,
        };
        if config.rt_hardening.applies(config.rt_cpu) {
            let rt_status = RtStatusFlags::new();
            let hardening = Hardening::On;
            let report = rt::prepare(true, hardening, config.cpu_sleep, config.rt_cpu, &rt_status);
            if report.hardening_succeeded & rt::HARDENING_AFFINITY != 0 {
                place.cpu = usize::try_from(rt_status.rt_target_cpu.load(Ordering::Relaxed)).ok();
            }
            if report.pm_qos.is_some() {
                place.cpu_sleep = config.cpu_sleep;
            }
            (place.warnings).extend(refused_sleep_warning(
                report.hardening_failed,
                config.cpu_sleep,
            ));
            place._pm_qos = report.pm_qos;
        }
        if let Some(cpu) = config.bench_cpu {
            pin_bench_cpu(cpu)?;
            place.cpu = Some(cpu);
        }
        let isolated = root.cpu_list("devices/system/cpu/isolated");
        place.isolated = place.cpu.is_some_and(|cpu| isolated.contains(&cpu));
        if let Some(process) = root.playing_process(std::process::id()) {
            place.warnings.push(format!(
                "nam-tui is playing at the same time (process {process}): it slows the benchmark down."
            ));
        }
        Ok(place)
    }

    fn description(&self) -> String {
        let sleep = self.cpu_sleep.label();
        match self.cpu {
            Some(cpu) if self.isolated => {
                format!("Benchmark on CPU {cpu} (isolated), CPU sleep {sleep}.")
            }
            Some(cpu) => format!("Benchmark on CPU {cpu}, CPU sleep {sleep}."),
            None => format!("Benchmark on the CPU that Linux chooses, CPU sleep {sleep}."),
        }
    }

    /// To call right after some work, while the CPU still runs at full speed.
    fn note_speed(&mut self) {
        // SAFETY: `sched_getcpu` takes no argument and only returns a number.
        let current = usize::try_from(unsafe { libc::sched_getcpu() }).unwrap_or(0);
        let root = SysRoot::default();
        let cpu = self.cpu.unwrap_or(current);
        self.speed = root.cpu_speed(cpu);
        if (root.cpu_list("devices/system/cpu/nohz_full")).contains(&cpu) {
            // The kernel measures the speed at each tick, and this CPU has none
            // while it works: the figure would be an old one.
            self.speed.current_khz = 0;
        }
        self.lowest_khz = self.lowest_khz.min(self.speed.current_khz);
    }

    fn report(mut self) -> CpuReport {
        self.warnings
            .extend(slow_cpu_warning(self.lowest_khz, self.speed.max_khz));
        CpuReport {
            bench_cpu: self.cpu,
            cpu_isolated: self.isolated,
            cpu_sleep: self.cpu_sleep.label(),
            cpu_governor: self.speed.governor,
            cpu_cur_freq_khz: self.speed.current_khz,
            cpu_lowest_freq_khz: self.lowest_khz,
            cpu_max_freq_khz: self.speed.max_khz,
            warnings: self.warnings,
        }
    }
}

/// Without its limit, CPU sleep is that of `DEEP`: say that it was not chosen.
fn refused_sleep_warning(failed: u8, wanted: CpuSleep) -> Option<String> {
    (failed & rt::HARDENING_PM_QOS != 0).then(|| {
        format!(
            "CPU sleep {} was refused, so it is DEEP, as in a session: nam-tui cannot write to /dev/cpu_dma_latency.",
            wanted.label()
        )
    })
}

/// Under half of its maximum, a busy CPU is being held back.  A speed of 0 is
/// one that the system does not give.
fn slow_cpu_warning(lowest_khz: u64, max_khz: u64) -> Option<String> {
    if lowest_khz == 0 || lowest_khz.saturating_mul(2) >= max_khz {
        return None;
    }
    let ghz = |khz: u64| khz as f64 / 1_000_000.0;
    Some(format!(
        "the CPU went down to {:.1} GHz, of {:.1} GHz at most: do not compare this result with others.",
        ghz(lowest_khz),
        ghz(max_khz)
    ))
}

fn pin_bench_cpu(cpu: usize) -> Result<()> {
    let rt_status = RtStatusFlags::new();
    neural_amp_modeler_rs::rt_hardening::set_cpu_affinity(&[cpu], &rt_status)
        .map_err(|error| AppError::Audio(format!("bench: CPU affinity {cpu}: {error}")))
}

#[cfg(target_arch = "x86_64")]
#[allow(deprecated)]
fn set_ftz(enabled: bool) {
    // SAFETY: MXCSR is per-thread and only the DAZ/FTZ control bits are changed.
    unsafe {
        let mut csr = core::arch::x86_64::_mm_getcsr();
        if enabled {
            csr |= 0x8040;
        } else {
            csr &= !0x8040;
        }
        core::arch::x86_64::_mm_setcsr(csr);
    }
}

#[cfg(not(target_arch = "x86_64"))]
fn set_ftz(_enabled: bool) {}

fn write_report(report: &Report, config: &Config) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(report)
        .map_err(|error| AppError::Audio(format!("bench: JSON: {error}")))?;
    if let Some(path) = config.bench_json.as_deref() {
        write_json(path, &bytes)
    } else {
        println!("{}", String::from_utf8_lossy(&bytes));
        Ok(())
    }
}

fn write_json(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).map_err(|error| AppError::io("bench", error))?;
        }
    }
    std::fs::write(path, bytes).map_err(|error| AppError::io("bench", error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_stays_within_minus_twelve_dbfs() {
        let signal = make_signal(48_000);
        let peak = signal.iter().fold(0.0f32, |p, s| p.max(s.abs()));
        assert!((peak - AMPLITUDE).abs() < 1.0e-5);
    }

    #[test]
    fn median_and_percentile_are_sane() {
        let mut values = [5.0, 1.0, 3.0, 2.0, 4.0];
        assert_eq!(median(&mut values), 3.0);
        assert_eq!(percentile(&mut values, 0.95), 5.0);
    }

    #[test]
    fn max_error_uses_reference_rms() {
        assert!(rms(&[0.5, -0.5]) > 0.49);
    }

    #[test]
    fn bench_median_takes_the_upper_middle_value() {
        assert_eq!(median(&mut [1.0, 2.0, 3.0, 4.0]), 3.0);
        let mut empty: [f64; 0] = [];
        assert_eq!(median(&mut empty), 0.0);
    }

    #[test]
    fn bench_percentile_rounds_to_the_nearest_index() {
        assert_eq!(percentile(&mut [1.0, 2.0, 3.0, 4.0, 100.0], 0.95), 100.0);
        assert_eq!(percentile(&mut [1.0, 2.0, 3.0, 4.0, 100.0], 0.5), 3.0);
        let mut empty: [f64; 0] = [];
        assert_eq!(percentile(&mut empty, 0.95), 0.0);
    }

    #[test]
    fn bench_run_propagates_a_model_load_error() {
        let config = Config {
            model: Some(std::path::PathBuf::from("tests/fixtures/models/absent.nam")),
            bench: true,
            ..Config::default()
        };
        assert!(run(&config).is_err());
    }

    #[test]
    fn bench_stage_timer_overhead_covers_five_clock_reads() {
        assert_eq!(stage_timer_overhead(10.0), 50.0);
        assert_eq!(stage_timer_overhead(0.0), 0.0);
    }

    #[test]
    fn bench_worst_pass_is_the_maximum() {
        let case = Case {
            block: 128,
            passes: PASSES,
            audio_seconds: 1.0,
            ns_per_sample_median: 2.0,
            ns_per_sample_min: 1.0,
            ns_per_sample_worst_pass: 3.0,
            tsc_ticks_per_sample_median: 1.0,
            budget_percent_median: 50.0,
            ns_per_block_median: 256.0,
        };
        let json = serde_json::to_value(case).expect("json");
        assert_eq!(json["ns_per_sample_worst_pass"], 3.0);
        assert!(json.get("ns_per_sample_p95").is_none());
        assert_eq!(SCHEMA_VERSION, 4);
    }

    fn place(cpu: Option<usize>, isolated: bool) -> Place {
        Place {
            cpu,
            isolated,
            cpu_sleep: CpuSleep::Light,
            speed: CpuSpeed {
                governor: "performance".to_string(),
                current_khz: 3_500_000,
                max_khz: 3_700_000,
            },
            lowest_khz: 1_000_000,
            warnings: Vec::new(),
            _pm_qos: None,
        }
    }

    #[test]
    fn the_benchmark_says_where_it_runs() {
        for (cpu, isolated, expected) in [
            (
                Some(6),
                true,
                "Benchmark on CPU 6 (isolated), CPU sleep LIGHT.",
            ),
            (Some(2), false, "Benchmark on CPU 2, CPU sleep LIGHT."),
            (
                None,
                false,
                "Benchmark on the CPU that Linux chooses, CPU sleep LIGHT.",
            ),
        ] {
            assert_eq!(place(cpu, isolated).description(), expected);
        }
    }

    #[test]
    fn a_cpu_under_half_its_speed_is_a_warning() {
        let warning = slow_cpu_warning(400_000, 3_700_000).expect("400 MHz");
        assert!(warning.starts_with("the CPU went down to 0.4 GHz, of 3.7 GHz at most"));
        assert_eq!(slow_cpu_warning(1_850_000, 3_700_000), None);
        assert!(slow_cpu_warning(1_849_999, 3_700_000).is_some());
        // The system does not say.
        assert_eq!(slow_cpu_warning(0, 3_700_000), None);
        assert_eq!(slow_cpu_warning(400_000, 0), None);
    }

    #[test]
    fn a_refused_limit_on_cpu_sleep_is_a_warning() {
        assert_eq!(refused_sleep_warning(0, CpuSleep::Light), None);
        let others = rt::HARDENING_THP | rt::HARDENING_AFFINITY;
        assert_eq!(refused_sleep_warning(others, CpuSleep::Light), None);
        let warning = refused_sleep_warning(rt::HARDENING_PM_QOS, CpuSleep::Light);
        assert!(warning
            .expect("a warning")
            .starts_with("CPU sleep LIGHT was refused, so it is DEEP"));
    }

    #[test]
    fn the_lowest_speed_is_kept() {
        let mut place = place(None, false);
        place.lowest_khz = u64::MAX;
        place.note_speed();
        assert_eq!(place.lowest_khz, place.speed.current_khz);
        place.lowest_khz = 0;
        place.note_speed();
        assert_eq!(place.lowest_khz, 0);
    }

    /// Like the audio thread: pinned with hardening, free without.
    #[test]
    fn the_benchmark_takes_the_place_of_a_session() {
        std::thread::spawn(|| {
            let allowed = rt::allowed_cpus();
            let mut config = Config {
                rt_hardening: Hardening::Off,
                ..Config::default()
            };
            let free = Place::like_a_session(&config).expect("free");
            assert_eq!((free.cpu, free.cpu_sleep), (None, CpuSleep::Deep));
            assert!(!free.isolated);

            config.rt_hardening = Hardening::On;
            let core = rt::predicted_audio_core(None).selected_cpu;
            let session = Place::like_a_session(&config).expect("hardened");
            assert_eq!(session.cpu, Some(core));
            assert_eq!(rt::allowed_cpus(), [core]);

            let other = allowed.into_iter().find(|cpu| *cpu != core);
            let other = other.unwrap_or(core);
            config.bench_cpu = Some(other);
            let chosen = Place::like_a_session(&config).expect("chosen");
            assert_eq!(chosen.cpu, Some(other));
            config.bench_cpu = Some(100_000);
            assert!(Place::like_a_session(&config).is_err());
        })
        .join()
        .expect("the benchmark's thread");
    }

    #[test]
    fn bench_report_json_carries_the_clock_source() {
        let silence = || SilenceTiming {
            block: 128,
            passes: PASSES,
            note_seconds: 0.0,
            silence_seconds: 0.0,
            note_median_ns: 0.0,
            note_max_ns: 0.0,
            silence_median_ns: 0.0,
            silence_max_ns: 0.0,
            tail_peak: 0.0,
            finite: true,
        };
        let report = Report {
            schema_version: SCHEMA_VERSION,
            host_arch: "x86_64",
            pointer_bits: 64,
            model: "model.nam".to_string(),
            variant: "Linear",
            sample_rate: 48_000,
            cpu: place(Some(2), true).report(),
            clock_source: "hpet".to_string(),
            tsc_hz_est: 1.0,
            timer_overhead_ns: 1.0,
            stage_timer_overhead_ns: 1.0,
            cases: Vec::new(),
            container: None,
            silence: SilenceReport {
                ftz_on: silence(),
                ftz_off: silence(),
            },
        };
        let json = serde_json::to_value(&report).expect("json");
        assert_eq!(json["clock_source"], "hpet");
        assert_eq!(json["cpu_governor"], "performance");
        assert_eq!(json["bench_cpu"], 2);
        assert_eq!(json["cpu_isolated"], true);
        assert_eq!(json["cpu_sleep"], "LIGHT");
        assert_eq!(json["cpu_cur_freq_khz"], 3_500_000);
        assert_eq!(json["cpu_lowest_freq_khz"], 1_000_000);
        assert_eq!(json["cpu_max_freq_khz"], 3_700_000);
        assert_eq!(json["warnings"].as_array().map(Vec::len), Some(1));
        assert_eq!(json["schema_version"], 4);
    }
}
