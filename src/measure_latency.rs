//! Analysis of the `--measure-latency` recordings.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use neural_amp_modeler_rs::common::params::AdaptiveComputeMode;

use crate::audio::probe::LatencyProbe;
use crate::audio::rate_check::RateMonitor;
use crate::cli::Config;
use crate::headless::wait_for_signal;
use crate::ipc::AudioCommand;
use crate::shared::{Controls, EngineShared, UiQueues};
use crate::telemetry::{EngineState, ModelState};

/// Pulses per pass: the bypassed chain, then the whole chain.
pub const PULSES_PER_PASS: usize = 20;
/// Pulses one pass must detect to be accepted.
pub const MIN_ACCEPTED: usize = 15;
/// The refusal when no model can be tested.
pub const NO_MODEL_MESSAGE: &str =
    "measure-latency: no model to test: give --model or put one in the model folders";
/// The wiring instructions, printed before the card is opened.
pub const INSTRUCTION: &str = "Wire output 2 to input 1 and output 1 to input 2. Inputs at line level, Direct Monitor off, headphones and speakers unplugged: output 2 plays loud clicks. It takes about a minute. Ctrl-C stops.";
/// The prompt shown when standard input is a terminal.
pub const START_PROMPT: &str = "Press Enter to start.";
/// The first pass, with the chain bypassed.
pub const PASS1_LINE: &str = "Pass 1 of 2: chain bypassed";
/// The second pass, through the whole chain.
pub const PASS2_LINE: &str = "Pass 2 of 2: whole chain";
/// The normal stop when a signal arrives during the measurement.
pub const STOPPED_LINE: &str = "Stopped: nothing measured.";
/// The refusal when the session ends before the recording is complete.
pub const SESSION_STOPPED_MESSAGE: &str = "The session stopped before the end of the measurement.";
/// The refusal when the chain is not ready for the second pass.
pub const MODEL_NOT_READY_MESSAGE: &str = "The model was not ready for the second pass.";

/// Why a measurement could not be analysed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeasureError {
    /// Input 1 never saw the pulse that output 2 played.
    NoPulseOnInput1,
    /// Input 2 never saw the output of the chain.
    NoPulseBackOnInput2,
    /// The measured latency is under a millisecond, so Direct Monitor is on.
    DirectMonitor,
}

/// One pass of accepted pulse latencies, in frames.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PassResult {
    /// Median of the accepted latencies, in frames.
    pub median_frames: f64,
    /// Largest accepted latency minus the smallest, in frames.
    pub spread_frames: usize,
    /// Number of accepted pulses, out of [`PULSES_PER_PASS`].
    pub accepted: usize,
}

/// Both passes of one measurement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Measurement {
    /// First pass: the chain bypassed.
    pub bypassed: PassResult,
    /// Second pass: the whole chain.
    pub whole_chain: PassResult,
}

/// The first header line: the card, the period, the buffer, the model and the
/// active IR.
pub fn head_line(
    device: &str,
    period: u32,
    buffer: u32,
    model: Option<&Path>,
    ir: Option<&Path>,
) -> String {
    format!(
        "measure-latency: {device}, period {period}, buffer {buffer}, model {}, IR {}",
        file_name(model),
        file_name(ir)
    )
}

fn file_name(path: Option<&Path>) -> String {
    path.and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "none".to_string())
}

/// Puts the controls in the state the measurement needs before the audio
/// thread starts: no adaptive governor, no gate, bypass on, and the user's gains
/// at 0 dB, since low ones would hide the pulses from the detector.
pub fn prepare_controls(controls: &Controls) {
    controls.set_input_db(0.0);
    controls.set_output_db(0.0);
    controls.set_adaptive_mode(AdaptiveComputeMode::Off);
    controls.set_gate_enabled(false);
    controls.set_bypass(true);
}

/// The recorded frame at which the bypass must come off.
pub fn second_pass_threshold(
    settle_frames: usize,
    interval_frames: usize,
    pulses_per_pass: usize,
) -> usize {
    settle_frames
        .saturating_add(pulses_per_pass.saturating_mul(interval_frames))
        .saturating_sub(interval_frames / 2)
}

/// Whether the chain is ready to be measured unbypassed.
pub fn second_pass_ready(
    engine_state: EngineState,
    model_state: ModelState,
    expect_ir: bool,
    ir_active: bool,
) -> bool {
    engine_state == EngineState::Running
        && model_state == ModelState::Active
        && (!expect_ir || ir_active)
}

/// The user-facing message for an analysis error.
pub fn measure_error_message(error: MeasureError) -> &'static str {
    match error {
        MeasureError::NoPulseOnInput1 => "No pulse on input 1: is output 2 wired to input 1?",
        MeasureError::NoPulseBackOnInput2 => {
            "No pulse back on input 2: is output 1 wired to input 2, with its gain up?"
        }
        MeasureError::DirectMonitor => {
            "The pulse came back in under 1 ms: turn Direct Monitor off."
        }
    }
}

fn frames_text(frames: f64) -> String {
    format!("{:.0}", frames.round())
}

/// The four report lines for both passes and the header estimate.
pub fn report_lines(
    measurement: &Measurement,
    estimated_latency_us: u32,
    rate: u32,
) -> Vec<String> {
    let rate = f64::from(rate);
    let to_ms = |frames: f64| frames * 1000.0 / rate;
    let estimate_ms = f64::from(estimated_latency_us) / 1000.0;
    let bypassed = measurement.bypassed;
    let whole = measurement.whole_chain;
    let whole_ms = to_ms(whole.median_frames);
    let mut lines = vec![
        format!(
            "Chain bypassed: {:.2} ms ({} frames), spread {:.2} ms, {} of {} pulses",
            to_ms(bypassed.median_frames),
            frames_text(bypassed.median_frames),
            to_ms(bypassed.spread_frames as f64),
            bypassed.accepted,
            PULSES_PER_PASS
        ),
        format!(
            "Whole chain:    {:.2} ms ({} frames), spread {:.2} ms, {} of {} pulses",
            whole_ms,
            frames_text(whole.median_frames),
            to_ms(whole.spread_frames as f64),
            whole.accepted,
            PULSES_PER_PASS
        ),
        format!("Estimate shown in the header: {:.2} ms", estimate_ms),
    ];
    if whole_ms >= estimate_ms {
        lines.push(format!(
            "The estimate counts the buffers, the oversampling, the IR and the limiter. The other {:.2} ms of the whole chain are the converters, the USB transfer and the model's own delay.",
            whole_ms - estimate_ms
        ));
    } else {
        lines.push(format!(
            "The estimate is {:.2} ms above the measurement: check the wiring.",
            estimate_ms - whole_ms
        ));
    }
    lines
}

/// The largest absolute sample of the settle window, on one channel.
fn noise_floor(signal: &[f32], settle_frames: usize) -> f32 {
    let recorded = signal.len();
    let start = (settle_frames / 2).min(recorded);
    let end = settle_frames.min(recorded);
    signal[start..end]
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs()))
}

/// Finds the start of a pulse in `[start, end)`, bounded by what was recorded.
fn detect_start(signal: &[f32], start: usize, end: usize, noise: f32) -> Option<usize> {
    let recorded = signal.len();
    if start >= recorded {
        return None;
    }
    let end = end.min(recorded);
    if start >= end {
        return None;
    }
    let window = &signal[start..end];
    let peak = window
        .iter()
        .fold(0.0f32, |peak, sample| peak.max(sample.abs()));
    if peak < 0.01 || peak < 8.0 * noise {
        return None;
    }
    let threshold = peak / 4.0;
    window
        .iter()
        .position(|sample| sample.abs() >= threshold)
        .map(|offset| start + offset)
}

fn analyze_pass(
    sent: &[f32],
    returned: &[f32],
    pulse_starts: &[usize],
    first_pulse: usize,
    interval_frames: usize,
    sent_noise: f32,
    returned_noise: f32,
) -> Result<PassResult, MeasureError> {
    let mut latencies = Vec::with_capacity(PULSES_PER_PASS);
    let mut sent_missed = 0usize;
    let mut returned_missed = 0usize;
    for index in first_pulse..first_pulse + PULSES_PER_PASS {
        let Some(&pulse_start) = pulse_starts.get(index) else {
            sent_missed += 1;
            continue;
        };
        let sent_end = pulse_start.saturating_add(interval_frames);
        let Some(sent_start) = detect_start(sent, pulse_start, sent_end, sent_noise) else {
            sent_missed += 1;
            continue;
        };
        let returned_end = sent_start.saturating_add(interval_frames);
        let Some(returned_start) = detect_start(returned, sent_start, returned_end, returned_noise)
        else {
            returned_missed += 1;
            continue;
        };
        latencies.push(returned_start - sent_start);
    }
    if latencies.len() < MIN_ACCEPTED {
        return Err(if sent_missed > returned_missed {
            MeasureError::NoPulseOnInput1
        } else {
            MeasureError::NoPulseBackOnInput2
        });
    }
    latencies.sort_unstable();
    let count = latencies.len();
    let median_frames = if count % 2 == 0 {
        (latencies[count / 2 - 1] as f64 + latencies[count / 2] as f64) / 2.0
    } else {
        latencies[count / 2] as f64
    };
    Ok(PassResult {
        median_frames,
        spread_frames: latencies[count - 1] - latencies[0],
        accepted: count,
    })
}

/// Finds every accepted pulse latency and summarizes both passes.
pub fn analyze(
    sent: &[f32],
    returned: &[f32],
    pulse_starts: &[usize],
    settle_frames: usize,
    interval_frames: usize,
    pulses_per_pass: usize,
    rate: u32,
) -> Result<Measurement, MeasureError> {
    let recorded = sent.len().min(returned.len());
    let sent = &sent[..recorded];
    let returned = &returned[..recorded];
    let sent_noise = noise_floor(sent, settle_frames);
    let returned_noise = noise_floor(returned, settle_frames);
    let bypassed = analyze_pass(
        sent,
        returned,
        pulse_starts,
        0,
        interval_frames,
        sent_noise,
        returned_noise,
    )?;
    let whole_chain = analyze_pass(
        sent,
        returned,
        pulse_starts,
        pulses_per_pass,
        interval_frames,
        sent_noise,
        returned_noise,
    )?;
    let one_millisecond = f64::from(rate / 1000);
    if bypassed.median_frames < one_millisecond || whole_chain.median_frames < one_millisecond {
        return Err(MeasureError::DirectMonitor);
    }
    Ok(Measurement {
        bypassed,
        whole_chain,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WaitResult {
    Reached,
    Done,
    Signal,
    Stopped,
}

fn wait_for_progress(
    engine: &EngineShared,
    progress: &AtomicUsize,
    done: &AtomicBool,
    threshold: usize,
    mut signal: impl FnMut() -> bool,
) -> WaitResult {
    let mut saw_running = false;
    loop {
        if done.load(Ordering::Acquire) {
            return WaitResult::Done;
        }
        let signaled = signal();
        if done.load(Ordering::Acquire) {
            return WaitResult::Done;
        }
        if signaled {
            return WaitResult::Signal;
        }
        let state = engine.telemetry.engine_state();
        if state == EngineState::Running {
            saw_running = true;
        } else if state != EngineState::Recovering
            && (saw_running || matches!(state, EngineState::Error | EngineState::Stopped))
        {
            return WaitResult::Stopped;
        }
        if progress.load(Ordering::Relaxed) >= threshold {
            return WaitResult::Reached;
        }
    }
}

fn stop_and_join(
    engine: &EngineShared,
    queues: &mut UiQueues,
    audio_thread: JoinHandle<Option<LatencyProbe>>,
) -> Option<LatencyProbe> {
    let _ = queues.commands.push(AudioCommand::Quit);
    engine.shutdown.store(true, Ordering::Release);
    audio_thread.join().ok().flatten()
}

fn xrun_count(engine: &EngineShared) -> u64 {
    let telemetry = &engine.telemetry;
    telemetry
        .capture_xruns
        .load(Ordering::Relaxed)
        .saturating_add(telemetry.playback_xruns.load(Ordering::Relaxed))
}

fn session_stopped_message(engine: &EngineShared) -> String {
    match engine.fatal() {
        Some(cause) => {
            format!("The session stopped before the end of the measurement: {cause}")
        }
        None => SESSION_STOPPED_MESSAGE.to_string(),
    }
}

/// Runs the two passes on a started engine, then prints the report.
pub fn run(
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    expect_ir: bool,
    progress: Arc<AtomicUsize>,
    done: Arc<AtomicBool>,
    audio_thread: JoinHandle<Option<LatencyProbe>>,
) -> Result<(), String> {
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let mut monitor = RateMonitor::new();
    let observed = Arc::clone(&engine);
    run_with_output(
        engine,
        queues,
        config,
        expect_ir,
        progress,
        done,
        audio_thread,
        &mut output,
        || {
            monitor.observe(&observed.telemetry, Instant::now());
            wait_for_signal(Duration::from_millis(10))
        },
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "the driver takes the engine, its queues, the probe handles, the output and the signal wait"
)]
fn run_with_output<W: Write, S: FnMut() -> bool>(
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    expect_ir: bool,
    progress: Arc<AtomicUsize>,
    done: Arc<AtomicBool>,
    audio_thread: JoinHandle<Option<LatencyProbe>>,
    output: &mut W,
    mut signal: S,
) -> Result<(), String> {
    let mut queues = queues;
    let rate = config.rate;
    let settle_frames = rate as usize;
    let interval_frames = rate as usize;
    let threshold = second_pass_threshold(settle_frames, interval_frames, PULSES_PER_PASS);
    let start_xruns = xrun_count(&engine);
    let _ = writeln!(output, "{PASS1_LINE}");
    let _ = output.flush();

    let first = wait_for_progress(&engine, &progress, &done, threshold, &mut signal);
    match first {
        WaitResult::Signal => {
            let _ = stop_and_join(&engine, &mut queues, audio_thread);
            let _ = writeln!(output, "{STOPPED_LINE}");
            let _ = output.flush();
            return Ok(());
        }
        WaitResult::Stopped => {
            let _ = stop_and_join(&engine, &mut queues, audio_thread);
            return Err(session_stopped_message(&engine));
        }
        WaitResult::Reached => {
            let ready = second_pass_ready(
                engine.telemetry.engine_state(),
                engine.telemetry.model_state(),
                expect_ir,
                engine.telemetry.cab_active(),
            );
            if !ready {
                let model_failed = engine.telemetry.model_state() == ModelState::Failed;
                let model_message = if model_failed {
                    Some(engine.telemetry.model_message.read())
                } else {
                    None
                };
                let _ = stop_and_join(&engine, &mut queues, audio_thread);
                return Err(match model_message {
                    Some(message) => format!("The model did not load: {message}"),
                    None => MODEL_NOT_READY_MESSAGE.to_string(),
                });
            }
            engine.controls.set_bypass(false);
            let _ = writeln!(output, "{PASS2_LINE}");
            let _ = output.flush();
            match wait_for_progress(&engine, &progress, &done, usize::MAX, &mut signal) {
                WaitResult::Done => {}
                WaitResult::Signal => {
                    let _ = stop_and_join(&engine, &mut queues, audio_thread);
                    let _ = writeln!(output, "{STOPPED_LINE}");
                    let _ = output.flush();
                    return Ok(());
                }
                WaitResult::Stopped => {
                    let _ = stop_and_join(&engine, &mut queues, audio_thread);
                    return Err(session_stopped_message(&engine));
                }
                WaitResult::Reached => unreachable!("the second wait has no threshold"),
            }
        }
        WaitResult::Done => {}
    }
    let estimated_latency_us = engine
        .telemetry
        .estimated_latency_us
        .load(Ordering::Relaxed);
    let Some(probe) = stop_and_join(&engine, &mut queues, audio_thread) else {
        return Err(session_stopped_message(&engine));
    };
    if probe.interrupted() || !probe.complete() {
        return Err(session_stopped_message(&engine));
    }
    let xruns = xrun_count(&engine).saturating_sub(start_xruns);
    if xruns > 0 {
        return Err(format!(
            "{xruns} xruns during the measurement: try a larger period."
        ));
    }
    let measured_hz = engine.telemetry.rate_warning_hz.load(Ordering::Relaxed);
    if measured_hz > 0 {
        return Err(format!(
            "The card runs at {measured_hz} Hz instead of {rate} Hz at this period, so the times would be wrong: use a larger period."
        ));
    }
    let measurement = analyze(
        probe.sent(),
        probe.returned(),
        probe.pulse_starts(),
        settle_frames,
        interval_frames,
        PULSES_PER_PASS,
        rate,
    )
    .map_err(|error| measure_error_message(error).to_string())?;
    for line in report_lines(&measurement, estimated_latency_us, rate) {
        let _ = writeln!(output, "{line}");
    }
    let _ = output.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alsa::pcm::{SampleFormat, StreamConfig, Transfer};
    use crate::audio::probe::{LatencyProbeSettings, Probe};
    use crate::shared::split_queues;
    use crate::shared::Controls;
    use crate::telemetry::{EngineState, ModelState};
    use neural_amp_modeler_rs::common::params::AdaptiveComputeMode;
    use std::path::Path;

    const RATE: u32 = 48_000;
    const SETTLE: usize = 240;
    const INTERVAL: usize = 640;
    const D1: usize = 13;
    const PULSE_FRAMES: usize = 8;
    const SENT_PULSE: [f32; PULSE_FRAMES] = [0.5; PULSE_FRAMES];
    const PASS1_RESPONSE: [f32; PULSE_FRAMES] = [0.4; PULSE_FRAMES];
    const PASS2_RESPONSE: [f32; PULSE_FRAMES] =
        [0.5, 0.375, 0.281, 0.211, 0.158, 0.119, 0.089, 0.067];

    fn add_noise(buffer: &mut [f32]) {
        for (frame, sample) in buffer.iter_mut().enumerate() {
            *sample = ((frame % 7) as f32 - 3.0) * 0.0002;
        }
    }

    struct Fixture {
        sent: Vec<f32>,
        returned: Vec<f32>,
        pulse_starts: Vec<usize>,
    }

    fn pulse_starts() -> Vec<usize> {
        (0..40).map(|index| SETTLE + index * INTERVAL).collect()
    }

    fn build(
        sent_pulse: &[f32],
        sent_offset: usize,
        sent_missing: &[usize],
        latencies: &[Option<usize>],
        noise: bool,
    ) -> Fixture {
        let starts = pulse_starts();
        let capacity = SETTLE + 40 * INTERVAL;
        let mut sent = vec![0.0f32; capacity];
        let mut returned = vec![0.0f32; capacity];
        if noise {
            add_noise(&mut sent);
            add_noise(&mut returned);
        }
        for (index, &pulse_start) in starts.iter().enumerate() {
            if sent_missing.contains(&index) {
                continue;
            }
            let sent_start = pulse_start + D1;
            for (offset, sample) in sent_pulse.iter().enumerate() {
                sent[sent_start + offset] = *sample;
            }
            let Some(latency) = latencies[index] else {
                continue;
            };
            let response = if index < 20 {
                &PASS1_RESPONSE[..]
            } else {
                &PASS2_RESPONSE[..]
            };
            let returned_start = sent_start + sent_offset + latency;
            for (offset, sample) in response.iter().enumerate() {
                returned[returned_start + offset] = *sample;
            }
        }
        Fixture {
            sent,
            returned,
            pulse_starts: starts,
        }
    }

    fn analyze_fixture(fixture: &Fixture) -> Result<Measurement, MeasureError> {
        analyze(
            &fixture.sent,
            &fixture.returned,
            &fixture.pulse_starts,
            SETTLE,
            INTERVAL,
            20,
            RATE,
        )
    }

    fn uniform(pass1: usize, pass2: usize) -> Vec<Option<usize>> {
        let mut latencies = vec![Some(pass1); 20];
        latencies.extend(vec![Some(pass2); 20]);
        latencies
    }

    const RUN_RATE: u32 = 1_000;
    const RUN_SETTLE: usize = 1_000;
    const RUN_INTERVAL: usize = 1_000;
    const RUN_D1: usize = 10;

    fn capture_config() -> StreamConfig {
        StreamConfig {
            rate: RUN_RATE,
            channels: 2,
            format: SampleFormat::FloatLe,
            period: 256,
            buffer: 512,
            periods: 2,
            transfer: Transfer::Rw,
        }
    }

    fn make_probe(latencies: &[Option<usize>], sent_missing: &[usize]) -> LatencyProbe {
        let settings = LatencyProbeSettings {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: RUN_RATE,
            interval_frames: RUN_RATE,
            pulses: 40,
            ..LatencyProbeSettings::default()
        };
        let mut probe = LatencyProbe::new(settings);
        let capacity = RUN_SETTLE + 40 * RUN_INTERVAL;
        let mut sent = vec![0.0f32; capacity];
        let mut returned = vec![0.0f32; capacity];
        for index in 0..40 {
            if sent_missing.contains(&index) {
                continue;
            }
            let sent_start = RUN_SETTLE + index * RUN_INTERVAL + RUN_D1;
            for frame in 0..8 {
                sent[sent_start + frame] = 0.5;
            }
            if let Some(latency) = latencies.get(index).copied().flatten() {
                let returned_start = sent_start + latency;
                for frame in 0..8 {
                    returned[returned_start + frame] = 0.4;
                }
            }
        }
        let config = capture_config();
        let block = 256usize;
        let mut position = 0usize;
        while position < capacity {
            let count = (capacity - position).min(block);
            let mut raw = vec![0u8; count * 2 * 4];
            for frame in 0..count {
                let offset = frame * 2 * 4;
                raw[offset..offset + 4].copy_from_slice(&sent[position + frame].to_le_bytes());
                raw[offset + 4..offset + 8]
                    .copy_from_slice(&returned[position + frame].to_le_bytes());
            }
            probe.capture(&raw, count as u32, config);
            position += count;
        }
        assert!(probe.complete());
        probe
    }

    fn running_engine() -> Arc<EngineShared> {
        let engine = Arc::new(EngineShared::new());
        engine.controls.set_bypass(true);
        engine.telemetry.set_engine_state(EngineState::Running);
        engine.telemetry.set_model_state(ModelState::Active);
        engine
    }

    fn run_queues() -> UiQueues {
        let (ui, audio, loader) = split_queues();
        drop(audio);
        drop(loader);
        ui
    }

    fn run_config() -> Config {
        Config {
            rate: RUN_RATE,
            ..Config::default()
        }
    }

    fn spawn_done_after_bypass(
        probe: LatencyProbe,
        done: Arc<AtomicBool>,
        engine: Arc<EngineShared>,
        capture_xruns: u64,
        playback_xruns: u64,
    ) -> JoinHandle<Option<LatencyProbe>> {
        std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while engine.controls.bypass() && start.elapsed() < Duration::from_secs(2) {
                std::thread::yield_now();
            }
            engine
                .telemetry
                .capture_xruns
                .store(capture_xruns, Ordering::Relaxed);
            engine
                .telemetry
                .playback_xruns
                .store(playback_xruns, Ordering::Relaxed);
            done.store(true, Ordering::Release);
            Some(probe)
        })
    }

    fn spawn_probe(probe: LatencyProbe) -> JoinHandle<Option<LatencyProbe>> {
        std::thread::spawn(move || Some(probe))
    }

    fn bounded_signal() -> impl FnMut() -> bool {
        let mut calls = 0u32;
        move || {
            calls += 1;
            if calls >= 200 {
                return true;
            }
            std::thread::sleep(Duration::from_millis(1));
            false
        }
    }

    #[test]
    fn wait_for_progress_keeps_waiting_through_recovery() {
        let engine = running_engine();
        let progress = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let mut calls = 0u32;
        let result = wait_for_progress(&engine, &progress, &done, 100, || {
            calls += 1;
            match calls {
                1 => engine.telemetry.set_engine_state(EngineState::Running),
                2 => engine.telemetry.set_engine_state(EngineState::Recovering),
                3 => {
                    engine.telemetry.set_engine_state(EngineState::Running);
                    progress.store(100, Ordering::Relaxed);
                }
                _ => panic!("wait_for_progress did not reach the threshold in three steps"),
            }
            false
        });
        assert_eq!(result, WaitResult::Reached);
    }

    #[test]
    fn wait_for_progress_stops_on_waiting_after_running() {
        let engine = running_engine();
        let progress = Arc::new(AtomicUsize::new(0));
        let done = Arc::new(AtomicBool::new(false));
        let mut calls = 0u32;
        let result = wait_for_progress(&engine, &progress, &done, 100, || {
            calls += 1;
            if calls == 2 {
                engine.telemetry.set_engine_state(EngineState::Waiting);
            }
            assert!(calls < 10, "wait_for_progress did not stop on Waiting");
            false
        });
        assert_eq!(result, WaitResult::Stopped);
    }

    #[test]
    fn exact_latencies_medians_and_spreads() {
        let fixture = build(&SENT_PULSE, 0, &[], &uniform(64, 96), true);
        let measurement = analyze_fixture(&fixture).expect("measurement");
        assert_eq!(measurement.bypassed.median_frames, 64.0);
        assert_eq!(measurement.bypassed.spread_frames, 0);
        assert_eq!(measurement.bypassed.accepted, 20);
        assert_eq!(measurement.whole_chain.median_frames, 96.0);
        assert_eq!(measurement.whole_chain.spread_frames, 0);
        assert_eq!(measurement.whole_chain.accepted, 20);
    }

    #[test]
    fn median_and_spread_follow_every_accepted_pulse() {
        let mut latencies = vec![None; 40];
        for (index, slot) in latencies.iter_mut().take(20).enumerate() {
            *slot = Some(60 + index % 5);
        }
        for slot in latencies.iter_mut().skip(20) {
            *slot = Some(96);
        }
        let fixture = build(&SENT_PULSE, 0, &[], &latencies, true);
        let measurement = analyze_fixture(&fixture).expect("measurement");
        assert_eq!(measurement.bypassed.median_frames, 62.0);
        assert_eq!(measurement.bypassed.spread_frames, 4);
        assert_eq!(measurement.bypassed.accepted, 20);
        assert_eq!(measurement.whole_chain.median_frames, 96.0);
        assert_eq!(measurement.whole_chain.spread_frames, 0);
    }

    #[test]
    fn a_ramp_start_is_the_first_frame_at_a_quarter_of_the_peak() {
        let ramp = [0.0f32, 0.1, 0.2, 0.5, 0.4, 0.2, 0.1, 0.0];
        let fixture = build(&ramp, 2, &[], &uniform(64, 96), true);
        let measurement = analyze_fixture(&fixture).expect("measurement");
        assert_eq!(measurement.bypassed.median_frames, 64.0);
        assert_eq!(measurement.whole_chain.median_frames, 96.0);
    }

    #[test]
    fn fifteen_accepted_pulses_are_enough_and_fourteen_are_not() {
        let mut seventeen = uniform(64, 96);
        for slot in seventeen.iter_mut().take(3) {
            *slot = None;
        }
        let fixture = build(&SENT_PULSE, 0, &[], &seventeen, true);
        let measurement = analyze_fixture(&fixture).expect("seventeen accepted");
        assert_eq!(measurement.bypassed.accepted, 17);
        assert_eq!(measurement.bypassed.median_frames, 64.0);

        let mut fifteen = uniform(64, 96);
        for slot in fifteen.iter_mut().take(5) {
            *slot = None;
        }
        let fixture = build(&SENT_PULSE, 0, &[], &fifteen, true);
        let measurement = analyze_fixture(&fixture).expect("fifteen accepted");
        assert_eq!(measurement.bypassed.accepted, 15);

        let mut fourteen = uniform(64, 96);
        for slot in fourteen.iter_mut().take(6) {
            *slot = None;
        }
        let fixture = build(&SENT_PULSE, 0, &[], &fourteen, true);
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseBackOnInput2)
        );
    }

    #[test]
    fn a_missing_cable_names_the_input_it_never_reached() {
        let fixture = build(&SENT_PULSE, 0, &[0, 1, 2, 3, 4, 5], &uniform(64, 96), true);
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseOnInput1)
        );

        let mut no_return = uniform(64, 96);
        for slot in no_return.iter_mut().take(20) {
            *slot = None;
        }
        let fixture = build(&SENT_PULSE, 0, &[], &no_return, true);
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseBackOnInput2)
        );
    }

    #[test]
    fn the_majority_of_missed_pulses_names_the_cable() {
        let mut most_sent = uniform(64, 96);
        let sent_missing = [0, 1, 2, 3];
        for index in [4, 5] {
            most_sent[index] = None;
        }
        let fixture = build(&SENT_PULSE, 0, &sent_missing, &most_sent, true);
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseOnInput1)
        );

        let mut most_returned = uniform(64, 96);
        for index in [0, 1, 2, 3] {
            most_returned[index] = None;
        }
        let fixture = build(&SENT_PULSE, 0, &[4, 5], &most_returned, true);
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseBackOnInput2)
        );

        let mut tie = uniform(64, 96);
        for index in [3, 4, 5] {
            tie[index] = None;
        }
        let fixture = build(&SENT_PULSE, 0, &[0, 1, 2], &tie, true);
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseBackOnInput2)
        );
    }

    #[test]
    fn a_latency_under_one_millisecond_is_direct_monitor() {
        let fixture = build(&SENT_PULSE, 0, &[], &uniform(30, 20), true);
        assert_eq!(analyze_fixture(&fixture), Err(MeasureError::DirectMonitor));

        let fixture = build(&SENT_PULSE, 0, &[], &uniform(64, 20), true);
        assert_eq!(analyze_fixture(&fixture), Err(MeasureError::DirectMonitor));

        let fixture = build(&SENT_PULSE, 0, &[], &uniform(48, 64), true);
        assert!(analyze_fixture(&fixture).is_ok());

        let fixture = build(&SENT_PULSE, 0, &[], &uniform(47, 64), true);
        assert_eq!(analyze_fixture(&fixture), Err(MeasureError::DirectMonitor));
    }

    #[test]
    fn zero_noise_keeps_the_absolute_threshold() {
        let quiet = [0.005f32; PULSE_FRAMES];
        let fixture = build(&quiet, 0, &[], &uniform(64, 96), false);
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseOnInput1)
        );

        let at_threshold = [0.01f32; PULSE_FRAMES];
        let fixture = build(&at_threshold, 0, &[], &uniform(64, 96), false);
        let measurement = analyze_fixture(&fixture).expect("the absolute threshold passes");
        assert_eq!(measurement.bypassed.median_frames, 64.0);
    }

    #[test]
    fn an_even_number_of_pulses_averages_the_two_middle_latencies() {
        let mut latencies = vec![None; 40];
        for slot in latencies.iter_mut().take(8) {
            *slot = Some(60);
        }
        for slot in latencies.iter_mut().skip(8).take(8) {
            *slot = Some(70);
        }
        for slot in latencies.iter_mut().skip(20) {
            *slot = Some(96);
        }
        let fixture = build(&SENT_PULSE, 0, &[], &latencies, true);
        let measurement = analyze_fixture(&fixture).expect("measurement");
        assert_eq!(measurement.bypassed.accepted, 16);
        assert_eq!(measurement.bypassed.median_frames, 65.0);
        assert_eq!(measurement.bypassed.spread_frames, 10);
    }

    #[test]
    fn latencies_are_sorted_before_the_median() {
        let mut latencies = vec![None; 40];
        for slot in latencies.iter_mut().take(9) {
            *slot = Some(60);
        }
        for slot in latencies.iter_mut().skip(9).take(7) {
            *slot = Some(70);
        }
        for slot in latencies.iter_mut().skip(20) {
            *slot = Some(96);
        }
        let fixture = build(&SENT_PULSE, 0, &[], &latencies, true);
        let measurement = analyze_fixture(&fixture).expect("measurement");
        assert_eq!(measurement.bypassed.median_frames, 60.0);
        assert_eq!(measurement.bypassed.spread_frames, 10);
    }

    #[test]
    fn the_noise_floor_reads_only_the_second_half_of_the_settle_window() {
        let mut fixture = build(&SENT_PULSE, 0, &[], &uniform(64, 96), true);
        fixture.sent[SETTLE / 4] = 0.5;
        fixture.returned[SETTLE / 4] = 0.5;
        let measurement = analyze_fixture(&fixture).expect("measurement");
        assert_eq!(measurement.bypassed.median_frames, 64.0);
        assert_eq!(measurement.whole_chain.median_frames, 96.0);
    }

    #[test]
    fn the_eight_times_noise_threshold_counts_the_boundary() {
        let mut fixture = build(&[0.125; PULSE_FRAMES], 0, &[], &uniform(64, 96), false);
        for frame in SETTLE / 2..SETTLE {
            fixture.sent[frame] = 0.015625;
            fixture.returned[frame] = 0.015625;
        }
        let measurement = analyze_fixture(&fixture).expect("the boundary is detected");
        assert_eq!(measurement.bypassed.median_frames, 64.0);

        let mut fixture = build(&[0.124; PULSE_FRAMES], 0, &[], &uniform(64, 96), false);
        for frame in SETTLE / 2..SETTLE {
            fixture.sent[frame] = 0.015625;
            fixture.returned[frame] = 0.015625;
        }
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseOnInput1)
        );
    }

    #[test]
    fn a_start_exactly_at_a_quarter_of_the_peak_counts() {
        let pulse = [0.0f32, 0.125, 0.5, 0.4, 0.0, 0.0, 0.0, 0.0];
        let fixture = build(&pulse, 1, &[], &uniform(64, 96), true);
        let measurement = analyze_fixture(&fixture).expect("measurement");
        assert_eq!(measurement.bypassed.median_frames, 64.0);
        assert_eq!(measurement.whole_chain.median_frames, 96.0);
    }

    #[test]
    fn the_second_pass_threshold_is_halfway_through_the_last_window() {
        assert_eq!(second_pass_threshold(48_000, 48_000, 20), 984_000);
        assert_eq!(second_pass_threshold(10, 100, 3), 260);
        assert_eq!(second_pass_threshold(0, 0, 20), 0);
    }

    #[test]
    fn the_second_pass_needs_the_engine_the_model_and_the_active_ir() {
        assert!(second_pass_ready(
            EngineState::Running,
            ModelState::Active,
            false,
            false
        ));
        assert!(second_pass_ready(
            EngineState::Running,
            ModelState::Active,
            true,
            true
        ));
        assert!(!second_pass_ready(
            EngineState::Starting,
            ModelState::Active,
            false,
            false
        ));
        assert!(!second_pass_ready(
            EngineState::Running,
            ModelState::Loading,
            false,
            false
        ));
        assert!(!second_pass_ready(
            EngineState::Running,
            ModelState::Active,
            true,
            false
        ));
    }

    #[test]
    fn the_head_line_names_the_card_the_model_and_the_ir() {
        assert_eq!(
            head_line(
                "hw:1,0",
                128,
                256,
                Some(Path::new("/models/amp.nam")),
                Some(Path::new("/irs/cab.wav"))
            ),
            "measure-latency: hw:1,0, period 128, buffer 256, model amp.nam, IR cab.wav"
        );
        assert_eq!(
            head_line("hw:1,0", 64, 512, None, None),
            "measure-latency: hw:1,0, period 64, buffer 512, model none, IR none"
        );
    }

    #[test]
    fn preparing_the_controls_bypasses_the_chain_without_muting_it() {
        let controls = Controls::new();
        controls.set_adaptive_mode(AdaptiveComputeMode::Conservative);
        controls.set_gate_enabled(true);
        controls.set_bypass(false);
        controls.set_input_db(-20.0);
        controls.set_output_db(-20.0);
        prepare_controls(&controls);
        assert_eq!(controls.adaptive_mode(), AdaptiveComputeMode::Off);
        assert!(!controls.gate_enabled());
        assert!(controls.bypass());
        assert_eq!(controls.input_db(), 0.0);
        assert_eq!(controls.output_db(), 0.0);
    }

    #[test]
    fn the_report_prints_both_passes_and_the_remaining_delay() {
        let measurement = Measurement {
            bypassed: PassResult {
                median_frames: 100.0,
                spread_frames: 20,
                accepted: 20,
            },
            whole_chain: PassResult {
                median_frames: 200.0,
                spread_frames: 10,
                accepted: 18,
            },
        };
        assert_eq!(
            report_lines(&measurement, 2_000, RATE),
            vec![
                "Chain bypassed: 2.08 ms (100 frames), spread 0.42 ms, 20 of 20 pulses".to_string(),
                "Whole chain:    4.17 ms (200 frames), spread 0.21 ms, 18 of 20 pulses".to_string(),
                "Estimate shown in the header: 2.00 ms".to_string(),
                "The estimate counts the buffers, the oversampling, the IR and the limiter. The other 2.17 ms of the whole chain are the converters, the USB transfer and the model's own delay.".to_string(),
            ]
        );
    }

    #[test]
    fn the_report_warns_when_the_estimate_exceeds_the_measurement() {
        let measurement = Measurement {
            bypassed: PassResult {
                median_frames: 80.0,
                spread_frames: 0,
                accepted: 20,
            },
            whole_chain: PassResult {
                median_frames: 100.0,
                spread_frames: 0,
                accepted: 20,
            },
        };
        assert_eq!(
            report_lines(&measurement, 5_000, RATE),
            vec![
                "Chain bypassed: 1.67 ms (80 frames), spread 0.00 ms, 20 of 20 pulses".to_string(),
                "Whole chain:    2.08 ms (100 frames), spread 0.00 ms, 20 of 20 pulses".to_string(),
                "Estimate shown in the header: 5.00 ms".to_string(),
                "The estimate is 2.92 ms above the measurement: check the wiring.".to_string(),
            ]
        );
    }

    #[test]
    fn the_report_takes_a_measurement_equal_to_the_estimate_as_enough() {
        let measurement = Measurement {
            bypassed: PassResult {
                median_frames: 80.0,
                spread_frames: 0,
                accepted: 20,
            },
            whole_chain: PassResult {
                median_frames: 96.0,
                spread_frames: 0,
                accepted: 20,
            },
        };
        assert_eq!(
            report_lines(&measurement, 2_000, RATE),
            vec![
                "Chain bypassed: 1.67 ms (80 frames), spread 0.00 ms, 20 of 20 pulses".to_string(),
                "Whole chain:    2.00 ms (96 frames), spread 0.00 ms, 20 of 20 pulses".to_string(),
                "Estimate shown in the header: 2.00 ms".to_string(),
                "The estimate counts the buffers, the oversampling, the IR and the limiter. The other 0.00 ms of the whole chain are the converters, the USB transfer and the model's own delay.".to_string(),
            ]
        );
    }

    #[test]
    fn the_analysis_errors_name_the_cable_and_the_fix() {
        assert_eq!(
            measure_error_message(MeasureError::NoPulseOnInput1),
            "No pulse on input 1: is output 2 wired to input 1?"
        );
        assert_eq!(
            measure_error_message(MeasureError::NoPulseBackOnInput2),
            "No pulse back on input 2: is output 1 wired to input 2, with its gain up?"
        );
        assert_eq!(
            measure_error_message(MeasureError::DirectMonitor),
            "The pulse came back in under 1 ms: turn Direct Monitor off."
        );
    }

    #[test]
    fn run_prints_the_passes_and_the_report_then_returns() {
        let engine = running_engine();
        engine
            .telemetry
            .estimated_latency_us
            .store(10_000, Ordering::Relaxed);
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_done_after_bypass(probe, Arc::clone(&done), Arc::clone(&engine), 0, 0);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!(
                "{PASS1_LINE}\n{PASS2_LINE}\nChain bypassed: 5.00 ms (5 frames), spread 0.00 ms, 20 of 20 pulses\nWhole chain:    25.00 ms (25 frames), spread 0.00 ms, 20 of 20 pulses\nEstimate shown in the header: 10.00 ms\nThe estimate counts the buffers, the oversampling, the IR and the limiter. The other 15.00 ms of the whole chain are the converters, the USB transfer and the model's own delay.\n"
            )
        );
    }

    #[test]
    fn run_stops_cleanly_on_a_signal_during_the_first_pass() {
        let engine = running_engine();
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_probe(probe);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            || true,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n{STOPPED_LINE}\n")
        );
    }

    #[test]
    fn run_stops_cleanly_on_a_signal_during_the_second_pass() {
        let engine = running_engine();
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_probe(probe);
        let mut output = Vec::new();
        let mut calls = 0u32;
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            || {
                calls += 1;
                calls >= 2
            },
        );
        assert_eq!(result, Ok(()));
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n{PASS2_LINE}\n{STOPPED_LINE}\n")
        );
    }

    #[test]
    fn run_refuses_a_card_that_does_not_keep_the_rate() {
        let engine = running_engine();
        engine
            .telemetry
            .rate_warning_hz
            .store(750, Ordering::Relaxed);
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        let thread = spawn_probe(probe);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(
            result,
            Err(
                "The card runs at 750 Hz instead of 1000 Hz at this period, so the times would be wrong: use a larger period."
                    .to_string()
            )
        );
    }

    #[test]
    fn run_reports_a_model_that_is_not_ready() {
        let engine = running_engine();
        engine.telemetry.set_model_state(ModelState::Loading);
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_probe(probe);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(result, Err(MODEL_NOT_READY_MESSAGE.to_string()));
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n")
        );
    }

    #[test]
    fn run_reports_a_model_that_failed_to_load() {
        let engine = running_engine();
        engine.telemetry.set_model_state(ModelState::Failed);
        engine
            .telemetry
            .model_message
            .write(b"unsupported model: bad topology");
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_probe(probe);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(
            result,
            Err("The model did not load: unsupported model: bad topology".to_string())
        );
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n")
        );
    }

    #[test]
    fn run_reports_a_session_that_stopped_before_the_end() {
        let engine = running_engine();
        engine.telemetry.set_engine_state(EngineState::Error);
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_probe(probe);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(result, Err(SESSION_STOPPED_MESSAGE.to_string()));
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n")
        );
    }

    #[test]
    fn run_reads_the_fatal_cause_after_joining_the_audio_thread() {
        let engine = running_engine();
        engine.telemetry.set_engine_state(EngineState::Error);
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread_engine = Arc::clone(&engine);
        let thread = std::thread::spawn(move || {
            while !thread_engine.shutdown.load(Ordering::Acquire) {
                std::thread::yield_now();
            }
            thread_engine.set_fatal("the card is gone");
            Some(probe)
        });
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(
            result,
            Err(
                "The session stopped before the end of the measurement: the card is gone"
                    .to_string()
            )
        );
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n")
        );
    }

    #[test]
    fn run_reports_a_session_that_stopped_during_the_second_pass() {
        let engine = running_engine();
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread_engine = Arc::clone(&engine);
        let thread = std::thread::spawn(move || {
            let start = std::time::Instant::now();
            while thread_engine.controls.bypass() && start.elapsed() < Duration::from_secs(2) {
                std::thread::yield_now();
            }
            thread_engine.telemetry.set_engine_state(EngineState::Error);
            Some(probe)
        });
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(result, Err(SESSION_STOPPED_MESSAGE.to_string()));
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n{PASS2_LINE}\n")
        );
    }

    #[test]
    fn run_reports_the_xruns_that_happened_during_the_measurement() {
        let engine = running_engine();
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_done_after_bypass(probe, Arc::clone(&done), Arc::clone(&engine), 1, 1);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(
            result,
            Err("2 xruns during the measurement: try a larger period.".to_string())
        );
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n{PASS2_LINE}\n")
        );
    }

    #[test]
    fn run_reports_the_xruns_when_a_recovery_happened_during_the_measurement() {
        let engine = running_engine();
        let probe = make_probe(&uniform(5, 25), &[]);
        let progress = probe.progress_counter();
        progress.store(0, Ordering::Relaxed);
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_probe(probe);
        let signal_engine = Arc::clone(&engine);
        let signal_progress = Arc::clone(&progress);
        let signal_done = Arc::clone(&done);
        let mut output = Vec::new();
        let mut calls = 0u32;
        let result = run_with_output(
            engine,
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            || {
                calls += 1;
                match calls {
                    1 => signal_engine
                        .telemetry
                        .set_engine_state(EngineState::Running),
                    2 => signal_engine
                        .telemetry
                        .set_engine_state(EngineState::Recovering),
                    3 => {
                        signal_engine
                            .telemetry
                            .set_engine_state(EngineState::Running);
                        signal_progress.store(usize::MAX / 2, Ordering::Relaxed);
                    }
                    4 => {
                        signal_engine
                            .telemetry
                            .capture_xruns
                            .store(1, Ordering::Relaxed);
                        signal_engine
                            .telemetry
                            .playback_xruns
                            .store(1, Ordering::Relaxed);
                        signal_done.store(true, Ordering::Release);
                    }
                    _ => panic!("run_with_output did not finish in four steps"),
                }
                false
            },
        );
        assert_eq!(
            result,
            Err("2 xruns during the measurement: try a larger period.".to_string())
        );
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n{PASS2_LINE}\n")
        );
    }

    #[test]
    fn run_reports_the_analysis_error_after_a_completed_recording() {
        let engine = running_engine();
        let missing: Vec<usize> = (0..40).collect();
        let probe = make_probe(&uniform(5, 25), &missing);
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(false, Ordering::Release);
        let thread = spawn_done_after_bypass(probe, Arc::clone(&done), Arc::clone(&engine), 0, 0);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(
            result,
            Err("No pulse on input 1: is output 2 wired to input 1?".to_string())
        );
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n{PASS2_LINE}\n")
        );
    }

    #[test]
    fn run_reports_an_incomplete_recording_as_a_session_that_stopped() {
        let engine = running_engine();
        let probe = LatencyProbe::new(LatencyProbeSettings {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: RUN_RATE,
            interval_frames: RUN_INTERVAL as u32,
            pulses: 40,
            ..LatencyProbeSettings::default()
        });
        let progress = probe.progress_counter();
        let done = probe.done_flag();
        done.store(true, Ordering::Release);
        let thread = spawn_probe(probe);
        let mut output = Vec::new();
        let result = run_with_output(
            Arc::clone(&engine),
            run_queues(),
            run_config(),
            false,
            progress,
            done,
            thread,
            &mut output,
            bounded_signal(),
        );
        assert_eq!(result, Err(SESSION_STOPPED_MESSAGE.to_string()));
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            format!("{PASS1_LINE}\n")
        );
    }

    #[test]
    fn missing_pulse_starts_count_as_missed_on_input_one() {
        let mut fixture = build(&SENT_PULSE, 0, &[], &uniform(64, 96), true);
        fixture.pulse_starts.truncate(19);
        assert_eq!(
            analyze_fixture(&fixture),
            Err(MeasureError::NoPulseOnInput1)
        );
    }

    #[test]
    fn an_odd_number_of_pulses_takes_the_middle_latency() {
        let mut latencies = vec![None; 40];
        for (index, slot) in latencies.iter_mut().take(17).enumerate() {
            *slot = Some(60 + index);
        }
        for slot in latencies.iter_mut().skip(20) {
            *slot = Some(96);
        }
        let fixture = build(&SENT_PULSE, 0, &[], &latencies, true);
        let measurement = analyze_fixture(&fixture).expect("measurement");
        assert_eq!(measurement.bypassed.accepted, 17);
        assert_eq!(measurement.bypassed.median_frames, 68.0);
        assert_eq!(measurement.bypassed.spread_frames, 16);
    }

    #[test]
    fn the_whole_chain_median_exactly_one_millisecond_is_not_direct_monitor() {
        let fixture = build(&SENT_PULSE, 0, &[], &uniform(64, 48), true);
        let measurement = analyze_fixture(&fixture).expect("allowed latency");
        assert_eq!(measurement.bypassed.median_frames, 64.0);
        assert_eq!(measurement.whole_chain.median_frames, 48.0);
    }
}
