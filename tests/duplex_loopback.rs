//! Local-only ALSA loopback smoke test. It fails when snd-aloop is absent.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use nam_tui::wav;
use nam_tui::{Duplex, Transfer};
use neural_amp_modeler_rs::common::spsc::RtStatusFlags;

const SAMPLE_RATE: u32 = 48_000;
// snd-aloop delivers late at 128 and sometimes at 256 frames; 512 was clean
// every time we measured.
const LOOPBACK_PERIOD: u32 = 512;
// snd-aloop's timer is not representative: a session with xruns says nothing
// about the signal path, so it is run again.
const MAX_LOOPBACK_SESSIONS: u32 = 3;
const LOOPBACK_RT_PRIORITY: u64 = 70;

fn loopback_present(module: bool, proc_entry: bool) -> bool {
    module || proc_entry
}

fn loopback_available() -> bool {
    loopback_present(
        std::path::Path::new("/sys/module/snd_aloop").exists(),
        std::path::Path::new("/proc/asound/Loopback").exists(),
    )
}

fn realtime_priority_limit() -> Option<u64> {
    let limits = std::fs::read_to_string("/proc/self/limits").ok()?;
    let line = limits
        .lines()
        .find(|line| line.starts_with("Max realtime priority"))?;
    let soft = line.split_whitespace().nth(3)?;
    if soft == "unlimited" {
        Some(u64::MAX)
    } else {
        soft.parse().ok()
    }
}

// A real session runs SCHED_FIFO. Without it, the unoptimised test binary
// falls behind while the other end of the loopback runs, and the playback
// side underruns.
fn require_loopback_realtime_limits() {
    let allowed = realtime_priority_limit().unwrap_or(0);
    if allowed < LOOPBACK_RT_PRIORITY {
        panic!(
            "the loopback tests need real-time limits (ulimit -r of at least 70), like a real session"
        );
    }
}

fn temporary_directory(label: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nam-tui-loopback-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&path).expect("create temporary directory");
    path
}

fn fixture_model(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(name)
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn child(&mut self) -> &mut Child {
        self.child.as_mut().expect("child still running")
    }

    fn wait_timeout(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let start = Instant::now();
        loop {
            if let Some(status) = self.child().try_wait().expect("try_wait") {
                self.child = None;
                return status;
            }
            if start.elapsed() >= timeout {
                if let Some(mut child) = self.child.take() {
                    let _ = child.kill();
                    let _ = child.wait();
                }
                panic!("the headless session did not stop within {timeout:?}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopbackDecision {
    Retry,
    Valid,
    Fail,
}

fn loopback_counts(end_line: &str, label: &str) -> Option<(u64, u64)> {
    let rest = end_line.split_once(label)?.1;
    let counts = rest.split(',').next()?.trim();
    let (first, second) = counts.split_once('/')?;
    Some((first.trim().parse().ok()?, second.trim().parse().ok()?))
}

fn loopback_xruns(end_line: &str) -> Option<(u64, u64)> {
    loopback_counts(end_line, "xruns ")
}

fn loopback_allocations(end_line: &str) -> Option<(u64, u64)> {
    loopback_counts(end_line, "audio alloc ")
}

fn loopback_attempt_decision(
    end_line: &str,
    exit_code: Option<i32>,
    attempt: u32,
    max_attempts: u32,
) -> LoopbackDecision {
    if exit_code != Some(0) {
        return LoopbackDecision::Fail;
    }
    let Some((capture_xruns, playback_xruns)) = loopback_xruns(end_line) else {
        return LoopbackDecision::Fail;
    };
    let Some((allocations, frees)) = loopback_allocations(end_line) else {
        return LoopbackDecision::Fail;
    };
    if allocations != 0 || frees != 0 {
        return LoopbackDecision::Fail;
    }
    if capture_xruns != 0 || playback_xruns != 0 {
        if attempt >= max_attempts {
            LoopbackDecision::Fail
        } else {
            LoopbackDecision::Retry
        }
    } else {
        LoopbackDecision::Valid
    }
}

struct LoopbackSession<T> {
    data: T,
    end_line: String,
}

fn run_loopback_sessions<T>(
    spawn: impl Fn() -> Child,
    expected_start: &str,
    stop_timeout: Duration,
    mut exercise: impl FnMut() -> T,
) -> LoopbackSession<T> {
    let mut end_lines = Vec::new();
    for attempt in 1..=MAX_LOOPBACK_SESSIONS {
        let mut guard = ChildGuard::new(spawn());
        let stderr = guard.child().stderr.take().expect("stderr pipe");
        let (line_tx, line_rx) = mpsc::channel();
        let reader = std::thread::spawn(move || {
            for line in BufReader::new(stderr).lines() {
                let Ok(line) = line else { break };
                if line_tx.send(line).is_err() {
                    break;
                }
            }
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut lines = Vec::new();
        let start_line = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!("no headless start line: {lines:?}");
            }
            match line_rx.recv_timeout(remaining) {
                Ok(line) => {
                    lines.push(line.clone());
                    if line.starts_with("headless: ") {
                        break line;
                    }
                }
                Err(_) => panic!("no headless start line: {lines:?}"),
            }
        };
        assert_eq!(start_line, expected_start);
        let data = exercise();
        let status = guard.wait_timeout(stop_timeout);
        reader.join().expect("stderr reader");
        while let Ok(line) = line_rx.try_recv() {
            lines.push(line);
        }
        let end_line = lines
            .iter()
            .find(|line| line.starts_with("headless: ") && line.contains("audio alloc"))
            .cloned()
            .unwrap_or_else(|| {
                panic!("no headless end line; exit status: {status:?}, stderr: {lines:?}")
            });
        let _ = writeln!(std::io::stderr(), "{end_line}");
        let decision =
            loopback_attempt_decision(&end_line, status.code(), attempt, MAX_LOOPBACK_SESSIONS);
        if status.code() != Some(0) {
            panic!("headless exit status: {status:?}");
        }
        let Some((capture_xruns, playback_xruns)) = loopback_xruns(&end_line) else {
            panic!("malformed headless end line: {end_line}");
        };
        let Some((allocations, frees)) = loopback_allocations(&end_line) else {
            panic!("malformed headless end line: {end_line}");
        };
        end_lines.push(end_line.clone());
        if allocations != 0 || frees != 0 {
            panic!("audio allocations: {end_line}");
        }
        if capture_xruns != 0 || playback_xruns != 0 {
            let _ = writeln!(
                std::io::stderr(),
                "loopback: xruns {capture_xruns}/{playback_xruns}, attempt {attempt} of {MAX_LOOPBACK_SESSIONS} discarded"
            );
        }
        match decision {
            LoopbackDecision::Valid => {
                return LoopbackSession { data, end_line };
            }
            LoopbackDecision::Retry => {}
            LoopbackDecision::Fail => {
                panic!(
                    "audio xruns in all {MAX_LOOPBACK_SESSIONS} sessions:\n{}",
                    end_lines.join("\n")
                );
            }
        }
    }
    unreachable!("the attempt loop always returns or fails")
}

fn sample_bytes(label: &str) -> usize {
    match label {
        "FLOAT_LE" | "S32_LE" => 4,
        "S16_LE" => 2,
        other => panic!("unexpected sample format {other}"),
    }
}

fn tone_sample(frame: usize) -> f32 {
    let amplitude = 10.0f32.powf(-12.0 / 20.0);
    let phase = 2.0 * std::f64::consts::PI * 1000.0 * frame as f64 / 48_000.0;
    amplitude * phase.sin() as f32
}

fn write_sample(buffer: &mut [u8], offset: usize, sample: f32, label: &str) {
    match label {
        "FLOAT_LE" => buffer[offset..offset + 4].copy_from_slice(&sample.to_le_bytes()),
        "S32_LE" => {
            let scaled = (f64::from(sample.clamp(-1.0, 1.0)) * f64::from(i32::MAX)) as i32;
            buffer[offset..offset + 4].copy_from_slice(&scaled.to_le_bytes());
        }
        "S16_LE" => {
            let scaled = (f64::from(sample.clamp(-1.0, 1.0)) * f64::from(i16::MAX)) as i16;
            buffer[offset..offset + 2].copy_from_slice(&scaled.to_le_bytes());
        }
        other => panic!("unexpected sample format {other}"),
    }
}

fn read_sample(buffer: &[u8], offset: usize, label: &str) -> f32 {
    match label {
        "FLOAT_LE" => f32::from_le_bytes([
            buffer[offset],
            buffer[offset + 1],
            buffer[offset + 2],
            buffer[offset + 3],
        ]),
        "S32_LE" => {
            let value = i32::from_le_bytes([
                buffer[offset],
                buffer[offset + 1],
                buffer[offset + 2],
                buffer[offset + 3],
            ]);
            value as f32 / i32::MAX as f32
        }
        "S16_LE" => {
            let value = i16::from_le_bytes([buffer[offset], buffer[offset + 1]]);
            value as f32 / i16::MAX as f32
        }
        other => panic!("unexpected sample format {other}"),
    }
}

fn fill_playback(
    buffer: &mut [u8],
    frame_offset: usize,
    frames: usize,
    channels: usize,
    label: &str,
) {
    let bytes = sample_bytes(label);
    for frame in 0..frames {
        let sample = tone_sample(frame_offset + frame);
        for channel in 0..channels {
            let offset = (frame * channels + channel) * bytes;
            let value = if channel == 0 { sample } else { 0.0 };
            write_sample(buffer, offset, value, label);
        }
    }
}

fn capture_first_channel(
    buffer: &[u8],
    frames: usize,
    channels: usize,
    label: &str,
    captured: &mut Vec<f32>,
) {
    let bytes = sample_bytes(label);
    for frame in 0..frames {
        let offset = frame * channels * bytes;
        captured.push(read_sample(buffer, offset, label));
    }
}

fn signal_playback(
    buffer: &mut [u8],
    frame_offset: usize,
    frames: usize,
    channels: usize,
    label: &str,
    signal: &[f32],
) {
    let bytes = sample_bytes(label);
    for frame in 0..frames {
        let sample = signal[frame_offset + frame];
        for channel in 0..channels {
            let offset = (frame * channels + channel) * bytes;
            let value = if channel == 0 { sample } else { 0.0 };
            write_sample(buffer, offset, value, label);
        }
    }
}

/// 0.5 s of silence, a 100 Hz to 10 kHz sweep at -12 dBFS, three isolated
/// impulses, then 0.5 s of silence, for a total of 4 s at 48 kHz.
fn match_signal() -> Vec<f32> {
    let rate = f64::from(SAMPLE_RATE);
    let mut samples = vec![0.0f32; 4 * SAMPLE_RATE as usize];
    let amplitude = 10.0f32.powf(-12.0 / 20.0);
    let sweep_start = SAMPLE_RATE as usize / 2;
    let sweep_frames = (SAMPLE_RATE * 5 / 2) as usize;
    let sweep_seconds = sweep_frames as f64 / rate;
    let start_hz = 100.0f64;
    let end_hz = 10_000.0f64;
    let ratio = end_hz / start_hz;
    for frame in 0..sweep_frames {
        let time = frame as f64 / rate;
        let phase = 2.0 * std::f64::consts::PI * start_hz * sweep_seconds / ratio.ln()
            * (ratio.powf(time / sweep_seconds) - 1.0);
        samples[sweep_start + frame] = amplitude * phase.sin() as f32;
    }
    for (index, frame) in [148_800usize, 153_600, 158_400].into_iter().enumerate() {
        samples[frame] = if index % 2 == 0 {
            amplitude
        } else {
            -amplitude
        };
    }
    samples
}

/// In-place radix-2 FFT over split real and imaginary arrays.
fn fft(real: &mut [f64], imaginary: &mut [f64], inverse: bool) {
    let length = real.len();
    let mut reversed = 0usize;
    for index in 1..length {
        let mut bit = length >> 1;
        while reversed & bit != 0 {
            reversed ^= bit;
            bit >>= 1;
        }
        reversed ^= bit;
        if index < reversed {
            real.swap(index, reversed);
            imaginary.swap(index, reversed);
        }
    }
    let mut size = 2usize;
    while size <= length {
        let angle = 2.0 * std::f64::consts::PI / size as f64 * if inverse { 1.0 } else { -1.0 };
        let (sin_step, cos_step) = angle.sin_cos();
        let mut start = 0usize;
        while start < length {
            let mut twiddle_real = 1.0f64;
            let mut twiddle_imaginary = 0.0f64;
            let mut offset = 0usize;
            while offset < size / 2 {
                let even = start + offset;
                let odd = even + size / 2;
                let odd_twiddled_real =
                    real[odd] * twiddle_real - imaginary[odd] * twiddle_imaginary;
                let odd_twiddled_imaginary =
                    real[odd] * twiddle_imaginary + imaginary[odd] * twiddle_real;
                let even_real = real[even];
                let even_imaginary = imaginary[even];
                real[even] = even_real + odd_twiddled_real;
                imaginary[even] = even_imaginary + odd_twiddled_imaginary;
                real[odd] = even_real - odd_twiddled_real;
                imaginary[odd] = even_imaginary - odd_twiddled_imaginary;
                let next_real = twiddle_real * cos_step - twiddle_imaginary * sin_step;
                let next_imaginary = twiddle_real * sin_step + twiddle_imaginary * cos_step;
                twiddle_real = next_real;
                twiddle_imaginary = next_imaginary;
                offset += 1;
            }
            start += size;
        }
        size <<= 1;
    }
    if inverse {
        for (real, imaginary) in real.iter_mut().zip(imaginary.iter_mut()) {
            *real /= length as f64;
            *imaginary /= length as f64;
        }
    }
}

/// Finds, for each reference window, the integer offset where that window
/// best matches the recording: `recording[offset + index] ~
/// reference[reference_start + index]`.  Returns `None` when the recording or
/// the window is silent, so a muted channel cannot produce an alignment.
fn estimate_offsets(
    reference: &[f32],
    recording: &[f32],
    windows: &[(usize, usize)],
) -> Vec<Option<usize>> {
    let recording_silent = recording.iter().all(|sample| *sample == 0.0);
    let max_window = windows.iter().map(|(_, length)| *length).max().unwrap_or(0);
    if recording_silent || max_window == 0 || recording.len() < max_window {
        return vec![None; windows.len()];
    }
    let length = (recording.len() + max_window - 1).next_power_of_two();
    let mut recording_real = vec![0.0f64; length];
    let mut recording_imaginary = vec![0.0f64; length];
    for (index, sample) in recording.iter().enumerate() {
        recording_real[index] = f64::from(*sample);
    }
    fft(&mut recording_real, &mut recording_imaginary, false);

    let mut offsets = Vec::with_capacity(windows.len());
    for &(start, window) in windows {
        if start + window > reference.len()
            || window == 0
            || recording.len() < window
            || start > recording.len() - window
            || reference[start..start + window]
                .iter()
                .all(|sample| *sample == 0.0)
        {
            offsets.push(None);
            continue;
        }
        let mut window_real = vec![0.0f64; length];
        let mut window_imaginary = vec![0.0f64; length];
        for (index, sample) in reference[start..start + window].iter().enumerate() {
            window_real[index] = f64::from(*sample);
        }
        fft(&mut window_real, &mut window_imaginary, false);
        let mut correlation_real = vec![0.0f64; length];
        let mut correlation_imaginary = vec![0.0f64; length];
        for index in 0..length {
            correlation_real[index] = recording_real[index] * window_real[index]
                + recording_imaginary[index] * window_imaginary[index];
            correlation_imaginary[index] = recording_imaginary[index] * window_real[index]
                - recording_real[index] * window_imaginary[index];
        }
        fft(&mut correlation_real, &mut correlation_imaginary, true);
        let mut best = start;
        let mut best_value = correlation_real[start];
        for (matched, &value) in correlation_real[start..=recording.len() - window]
            .iter()
            .enumerate()
        {
            if value > best_value {
                best_value = value;
                best = start + matched;
            }
        }
        offsets.push(Some(best - start));
    }
    offsets
}

fn max_abs_error(
    recording: &[f32],
    reference: &[f32],
    offset: usize,
    start: usize,
    end: usize,
) -> f32 {
    assert!(
        start <= end && end <= reference.len(),
        "invalid reference range"
    );
    assert!(
        offset + end <= recording.len(),
        "aligned recording is too short"
    );
    let mut maximum = 0.0f32;
    for index in start..end {
        let difference = (recording[offset + index] - reference[index]).abs();
        if !difference.is_finite() {
            return difference;
        }
        maximum = maximum.max(difference);
    }
    maximum
}

fn error_dbfs(error: f32) -> f64 {
    if error == 0.0 {
        f64::NEG_INFINITY
    } else {
        20.0 * f64::from(error.abs()).log10()
    }
}

fn rms(samples: &[f32]) -> f64 {
    let sum: f64 = samples
        .iter()
        .map(|&sample| f64::from(sample) * f64::from(sample))
        .sum();
    (sum / samples.len() as f64).sqrt()
}

fn analysis_signal(frames: usize) -> Vec<f32> {
    let mut state = 0x1234_5678u32;
    (0..frames)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.5
        })
        .collect()
}

fn with_lead(lead: usize, body: &[f32], tail: usize) -> Vec<f32> {
    let mut recording = vec![0.0f32; lead];
    recording.extend_from_slice(body);
    recording.resize(recording.len() + tail, 0.0);
    recording
}

/// Zero crossings with linear interpolation between samples, in sample
/// positions, so a short clean segment still gives an accurate frequency.
fn zero_crossings(samples: &[f32]) -> Vec<f64> {
    let mut crossings = Vec::new();
    for index in 0..samples.len().saturating_sub(1) {
        let a = f64::from(samples[index]);
        let b = f64::from(samples[index + 1]);
        if (a < 0.0) != (b < 0.0) {
            crossings.push(index as f64 + a / (a - b));
        }
    }
    crossings
}

#[test]
fn loopback_decision_follows_the_module_or_proc_entry() {
    assert!(!loopback_present(false, false));
    assert!(loopback_present(true, false));
    assert!(loopback_present(false, true));
    assert!(loopback_present(true, true));
}

#[test]
fn loopback_session_decision_retries_xruns_and_fails_after_three_sessions() {
    let clean = "headless: 6.0 s, xruns 0/0, audio alloc 0/0";
    let capture_xruns = "headless: 6.0 s, xruns 1/0, audio alloc 0/0";
    let playback_xruns = "headless: 8.0 s, xruns 0/17, audio alloc 0/0";
    let allocations = "headless: 6.0 s, xruns 0/0, audio alloc 1/0";
    let frees = "headless: 6.0 s, xruns 0/0, audio alloc 0/2";
    assert_eq!(
        loopback_attempt_decision(clean, Some(0), 1, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Valid
    );
    assert_eq!(
        loopback_attempt_decision(capture_xruns, Some(0), 1, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Retry
    );
    assert_eq!(
        loopback_attempt_decision(playback_xruns, Some(0), 2, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Retry
    );
    assert_eq!(
        loopback_attempt_decision(capture_xruns, Some(0), 3, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Fail
    );
    assert_eq!(
        loopback_attempt_decision(allocations, Some(0), 1, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Fail
    );
    assert_eq!(
        loopback_attempt_decision(frees, Some(0), 1, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Fail
    );
    assert_eq!(
        loopback_attempt_decision(clean, Some(1), 1, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Fail
    );
    assert_eq!(
        loopback_attempt_decision(clean, None, 1, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Fail
    );
    assert_eq!(
        loopback_attempt_decision("headless: 6.0 s", Some(0), 1, MAX_LOOPBACK_SESSIONS),
        LoopbackDecision::Fail
    );
}

#[test]
fn alignment_finds_a_known_shift_in_the_first_and_last_window() {
    let reference = analysis_signal(24_000);
    let lead = 1_234usize;
    let recording = with_lead(lead, &reference, 777);
    let windows = [(0, 4_000), (reference.len() - 4_000, 4_000)];
    assert_eq!(
        estimate_offsets(&reference, &recording, &windows),
        vec![Some(lead), Some(lead)]
    );
}

#[test]
fn a_lost_sample_splits_the_two_alignments() {
    let reference = analysis_signal(24_000);
    let lead = 900usize;
    let cut = 12_000usize;
    let mut damaged = Vec::with_capacity(reference.len() - 1);
    damaged.extend_from_slice(&reference[..cut]);
    damaged.extend_from_slice(&reference[cut + 1..]);
    let recording = with_lead(lead, &damaged, 300);
    let windows = [(0, 4_000), (reference.len() - 4_000, 4_000)];
    let offsets = estimate_offsets(&reference, &recording, &windows);
    assert_eq!(offsets[0], Some(lead));
    assert_eq!(offsets[1], Some(lead - 1));
    assert_ne!(offsets[0], offsets[1]);
}

#[test]
fn a_doubled_sample_splits_the_two_alignments() {
    let reference = analysis_signal(24_000);
    let lead = 900usize;
    let duplicate = 12_000usize;
    let mut damaged = Vec::with_capacity(reference.len() + 1);
    damaged.extend_from_slice(&reference[..=duplicate]);
    damaged.extend_from_slice(&reference[duplicate..]);
    let recording = with_lead(lead, &damaged, 300);
    let windows = [(0, 4_000), (reference.len() - 4_000, 4_000)];
    let offsets = estimate_offsets(&reference, &recording, &windows);
    assert_eq!(offsets[0], Some(lead));
    assert_eq!(offsets[1], Some(lead + 1));
    assert_ne!(offsets[0], offsets[1]);
}

#[test]
fn a_muted_channel_has_no_alignment() {
    let reference = analysis_signal(8_000);
    let recording = vec![0.0f32; 12_000];
    let windows = [(0, 4_000), (4_000, 4_000)];
    assert_eq!(
        estimate_offsets(&reference, &recording, &windows),
        vec![None, None]
    );
    let silent_window = vec![0.0f32; 8_000];
    let recording = with_lead(500, &reference, 500);
    assert_eq!(
        estimate_offsets(&silent_window, &recording, &[(0, 4_000)]),
        vec![None]
    );
}

#[test]
fn error_reports_the_largest_aligned_difference_and_dbfs() {
    let reference = [0.0f32, 0.5, -0.25, 0.125, 0.0];
    let recording = [9.0f32, 0.0, 0.5, -0.25, 0.125, 0.0];
    assert_eq!(max_abs_error(&recording, &reference, 1, 0, 5), 0.0);
    assert_eq!(error_dbfs(0.0), f64::NEG_INFINITY);
    assert_eq!(max_abs_error(&recording, &reference, 1, 0, 4), 0.0);
    let mut different = reference;
    different[2] = 0.75;
    let error = max_abs_error(&recording, &different, 1, 0, 5);
    assert!((error - 1.0).abs() < 1.0e-6, "error: {error}");
    assert!((error_dbfs(error) - 0.0).abs() < 1.0e-6);
    assert_eq!(max_abs_error(&recording, &different, 1, 2, 3), 1.0);
    assert!((error_dbfs(0.5) + 6.020_599_9).abs() < 1.0e-6);
}

#[test]
#[ignore = "needs snd-aloop"]
fn loopback_open_recover_and_reopen() {
    if !loopback_available() {
        panic!("snd-aloop is not loaded: run `sudo modprobe snd-aloop` first");
    }
    let rt = RtStatusFlags::new();
    let device = "hw:Loopback,0,0";
    for transfer in [Transfer::Rw, Transfer::Mmap] {
        open_recover_and_reopen(device, transfer, &rt);
    }
}

fn open_recover_and_reopen(device: &str, transfer: Transfer, rt: &RtStatusFlags) {
    let open = || {
        Duplex::open_with_capture_channels(device, 48_000, 128, 256, 0, 1, transfer)
            .expect("open loopback")
    };
    let mut duplex = open();
    assert_eq!(duplex.capture_config().transfer, transfer);
    assert_eq!(duplex.playback_config().transfer, transfer);
    let block = duplex.block();
    let frame_bytes = duplex.playback_config().channels as usize
        * duplex.playback_config().format.bytes_per_sample();
    let silence = vec![0u8; block as usize * frame_bytes * 2];
    duplex.arm(&silence).expect("arm");
    duplex
        .recover_rt(&silence, true, 0, rt)
        .expect("recover xrun");
    drop(duplex);

    let reopened = open();
    assert_eq!(reopened.block(), block);
    drop(reopened);
}

#[test]
#[ignore = "needs snd-aloop"]
fn loopback_matches_render_sample_by_sample() {
    if !loopback_available() {
        panic!("snd-aloop is not loaded: run `sudo modprobe snd-aloop` first");
    }
    require_loopback_realtime_limits();
    for (model, transfer) in [
        ("linear.nam", "rw"),
        ("linear.nam", "mmap"),
        ("wavenet_small.nam", "rw"),
    ] {
        compare_loopback_with_render(model, transfer);
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "one test in order: play the signal, record it, render it, align it and compare it sample by sample"
)]
fn compare_loopback_with_render(model_name: &str, transfer: &str) {
    let root = temporary_directory(&format!("match-{}", model_name.trim_end_matches(".nam")));
    let model = fixture_model(model_name);
    let input_path = root.join("input.wav");
    let rendered_path = root.join("rendered.wav");
    let metrics_path = root.join("m.json");
    let input_samples = match_signal();
    wav::write_float32_mono(&input_path, &input_samples, SAMPLE_RATE).expect("write the input WAV");

    let expected_start = format!(
        "headless: hw:Loopback,0,0, period {LOOPBACK_PERIOD}, buffer {}; stops after 8 s",
        LOOPBACK_PERIOD * 2
    );
    let spawn = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nam-tui"));
        command
            .arg("--headless")
            .arg("--duration")
            .arg("8")
            .arg("--period")
            .arg(LOOPBACK_PERIOD.to_string())
            .arg("--periods")
            .arg("2")
            .arg("--device")
            .arg("hw:Loopback,0,0")
            .arg("--model")
            .arg(&model)
            .arg("--transfer")
            .arg(transfer)
            .arg("--metrics-json")
            .arg(&metrics_path)
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", &root)
            .env("XDG_DATA_HOME", &root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        command.spawn().expect("start the headless session")
    };
    let exercise = || {
        let mut other = Duplex::open(
            "hw:Loopback,1,0",
            SAMPLE_RATE,
            LOOPBACK_PERIOD,
            LOOPBACK_PERIOD * 2,
            0,
        )
        .expect("open the other end");
        let block = other.block() as usize;
        let capture_channels = other.capture_config().channels as usize;
        let playback_channels = other.playback_config().channels as usize;
        let capture_label = other.capture_config().format.label();
        let playback_label = other.playback_config().format.label();
        assert_eq!(
            capture_label, "FLOAT_LE",
            "{model_name}: the loopback capture negotiated {capture_label}; bit identity needs FLOAT_LE"
        );
        assert_eq!(
            playback_label, "FLOAT_LE",
            "{model_name}: the loopback playback negotiated {playback_label}; bit identity needs FLOAT_LE"
        );
        let capture_frame_bytes = capture_channels * sample_bytes(capture_label);
        let playback_frame_bytes = playback_channels * sample_bytes(playback_label);
        let silence = vec![0u8; block * playback_frame_bytes * 2];
        other.arm(&silence).expect("arm the other end");
        let mut playback_buffer = vec![0u8; block * playback_frame_bytes];
        let mut capture_buffer = vec![0u8; block * capture_frame_bytes];
        let target_capture = 6 * SAMPLE_RATE as usize / block * block;
        let mut playback_samples = input_samples.clone();
        playback_samples.resize(target_capture, 0.0);
        let mut captured = Vec::with_capacity(target_capture);
        let mut frame_offset = 0usize;
        let rt = RtStatusFlags::new();
        let loop_deadline = Instant::now() + Duration::from_secs(15);
        let mut other_recoveries = 0usize;
        while frame_offset < playback_samples.len() || captured.len() < target_capture {
            assert!(
                Instant::now() < loop_deadline,
                "the loop made no progress: wrote {frame_offset} frames, captured {}",
                captured.len()
            );
            if frame_offset < playback_samples.len() {
                match other.wait_playback(Instant::now() + Duration::from_millis(1)) {
                    Ok(true) => {
                        signal_playback(
                            &mut playback_buffer[..block * playback_frame_bytes],
                            frame_offset,
                            block,
                            playback_channels,
                            playback_label,
                            &playback_samples,
                        );
                        match other.write_playback(
                            &playback_buffer[..block * playback_frame_bytes],
                            block as u32,
                            Duration::from_millis(50),
                        ) {
                            Ok(()) => frame_offset += block,
                            Err(error) if error.is_xrun() || error.is_suspended() => {
                                other_recoveries += 1;
                                other
                                    .recover_rt(&silence, true, 0, &rt)
                                    .expect("recover the playback stream");
                            }
                            Err(error) => panic!("play the signal: {error}"),
                        }
                    }
                    Ok(false) => {}
                    Err(error) if error.is_xrun() || error.is_suspended() => {
                        other_recoveries += 1;
                        other
                            .recover_rt(&silence, true, 0, &rt)
                            .expect("recover the playback stream");
                    }
                    Err(error) => panic!("wait for playback space: {error}"),
                }
            }
            match other.wait_capture(Instant::now() + Duration::from_millis(1)) {
                Ok(Some(_)) => match other.read_capture(
                    &mut capture_buffer[..block * capture_frame_bytes],
                    block as u32,
                    Duration::from_millis(50),
                ) {
                    Ok(()) => capture_first_channel(
                        &capture_buffer[..block * capture_frame_bytes],
                        block,
                        capture_channels,
                        capture_label,
                        &mut captured,
                    ),
                    Err(error) if error.is_xrun() || error.is_suspended() => {
                        other_recoveries += 1;
                        other
                            .recover_rt(&silence, true, 0, &rt)
                            .expect("recover the capture stream");
                    }
                    Err(error) => panic!("read the returned signal: {error}"),
                },
                Ok(None) => {}
                Err(error) if error.is_xrun() || error.is_suspended() => {
                    other_recoveries += 1;
                    other
                        .recover_rt(&silence, true, 0, &rt)
                        .expect("recover the capture stream");
                }
                Err(error) => panic!("wait for captured frames: {error}"),
            }
        }
        drop(other);

        (captured, other_recoveries)
    };
    let LoopbackSession { data, end_line } =
        run_loopback_sessions(spawn, &expected_start, Duration::from_secs(20), exercise);
    let (captured, other_recoveries) = data;

    let metrics_text = std::fs::read_to_string(&metrics_path).expect("read the metrics JSON");
    let metrics: serde_json::Value =
        serde_json::from_str(&metrics_text).expect("parse the metrics JSON");
    let estimated_latency_us = metrics["audio"]["estimated_latency_us"]
        .as_u64()
        .expect("estimated_latency_us");
    assert_eq!(metrics["audio"]["transfer"], transfer.to_uppercase());

    let render = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input_path)
        .arg(&rendered_path)
        .arg("--model")
        .arg(&model)
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &root)
        .env("XDG_DATA_HOME", &root)
        .output()
        .expect("run the reference render");
    assert!(
        render.status.success(),
        "render stderr: {}",
        String::from_utf8_lossy(&render.stderr)
    );
    let rendered = wav::read_wav(&rendered_path, 0).expect("read the rendered output");
    assert_eq!(rendered.sample_rate, SAMPLE_RATE);
    assert_eq!(rendered.samples.len(), input_samples.len());

    let second = SAMPLE_RATE as usize;
    let windows = [(0, second), (rendered.samples.len() - second, second)];
    let offsets = estimate_offsets(&rendered.samples, &captured, &windows);
    let first_offset = offsets[0].expect("no alignment in the first second");
    let last_offset = offsets[1].expect("no alignment in the last second");
    assert_eq!(
        first_offset, last_offset,
        "{model_name}: offset moved from {first_offset} frames in the first second to {last_offset} in the last second"
    );
    let offset = first_offset;
    assert!(
        offset + rendered.samples.len() <= captured.len(),
        "{model_name}: aligned recording is too short"
    );
    let compare_start = SAMPLE_RATE as usize;
    let error = max_abs_error(
        &captured,
        &rendered.samples,
        offset,
        compare_start,
        rendered.samples.len(),
    );
    let dbfs = error_dbfs(error);
    let bit_identical = error == 0.0;
    let first_ms = first_offset as f64 * 1_000.0 / f64::from(SAMPLE_RATE);
    let last_ms = last_offset as f64 * 1_000.0 / f64::from(SAMPLE_RATE);
    let _ = writeln!(
        std::io::stderr(),
        "loopback match {model_name}: {end_line}; offset start {first_offset} frames ({first_ms:.3} ms), end {last_offset} frames ({last_ms:.3} ms), other recoveries {other_recoveries}, max error {error:.9e} ({dbfs:.2} dBFS, bit-identical {bit_identical}), estimated_latency_us {estimated_latency_us}"
    );
    assert!(
        bit_identical,
        "{model_name}: maximum aligned error is {error:.9e} ({dbfs:.3} dBFS); the loopback must match the render bit for bit"
    );
    std::fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
#[ignore = "needs snd-aloop"]
#[expect(
    clippy::too_many_lines,
    reason = "one test in order: start the session, play a tone, stop it, compare with the reference render"
)]
fn loopback_headless_session_carries_a_tone() {
    if !loopback_available() {
        panic!("snd-aloop is not loaded: run `sudo modprobe snd-aloop` first");
    }
    require_loopback_realtime_limits();
    let root = temporary_directory("headless");
    let model = fixture_model("linear.nam");
    let expected_start = format!(
        "headless: hw:Loopback,0,0, period {LOOPBACK_PERIOD}, buffer {}; stops after 6 s",
        LOOPBACK_PERIOD * 2
    );
    let spawn = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nam-tui"));
        command
            .arg("--headless")
            .arg("--duration")
            .arg("6")
            .arg("--device")
            .arg("hw:Loopback,0,0")
            .arg("--period")
            .arg(LOOPBACK_PERIOD.to_string())
            .arg("--periods")
            .arg("2")
            .arg("--model")
            .arg(&model)
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", &root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        command.spawn().expect("start the headless session")
    };
    let exercise = || {
        let mut other = Duplex::open(
            "hw:Loopback,1,0",
            48_000,
            LOOPBACK_PERIOD,
            LOOPBACK_PERIOD * 2,
            0,
        )
        .expect("open the other loopback end");
        let block = other.block() as usize;
        let capture_channels = other.capture_config().channels as usize;
        let playback_channels = other.playback_config().channels as usize;
        let capture_label = other.capture_config().format.label();
        let playback_label = other.playback_config().format.label();
        let capture_frame_bytes = capture_channels * sample_bytes(capture_label);
        let playback_frame_bytes = playback_channels * sample_bytes(playback_label);
        let silence = vec![0u8; block * playback_frame_bytes * 2];
        other.arm(&silence).expect("arm the other loopback end");
        let mut playback_buffer = vec![0u8; block * playback_frame_bytes];
        let mut capture_buffer = vec![0u8; block * capture_frame_bytes];
        let mut captured = Vec::with_capacity(3 * 48_000);
        let mut frame_offset = 0usize;
        let rt = RtStatusFlags::new();
        let tone_deadline = Instant::now() + Duration::from_secs(10);
        while frame_offset < 3 * 48_000 || captured.len() < 2 * 48_000 {
            assert!(
                Instant::now() < tone_deadline,
                "the tone loop made no progress: wrote {frame_offset} frames, captured {}",
                captured.len()
            );
            if frame_offset < 3 * 48_000 {
                match other.wait_playback(Instant::now() + Duration::from_millis(1)) {
                    Ok(true) => {
                        fill_playback(
                            &mut playback_buffer[..block * playback_frame_bytes],
                            frame_offset,
                            block,
                            playback_channels,
                            playback_label,
                        );
                        match other.write_playback(
                            &playback_buffer[..block * playback_frame_bytes],
                            block as u32,
                            Duration::from_millis(50),
                        ) {
                            Ok(()) => frame_offset += block,
                            Err(error) if error.is_xrun() || error.is_suspended() => {
                                other
                                    .recover_rt(&silence, true, 0, &rt)
                                    .expect("recover the playback stream");
                            }
                            Err(error) => panic!("play the tone: {error}"),
                        }
                    }
                    Ok(false) => {}
                    Err(error) if error.is_xrun() || error.is_suspended() => {
                        other
                            .recover_rt(&silence, true, 0, &rt)
                            .expect("recover the playback stream");
                    }
                    Err(error) => panic!("wait for playback space: {error}"),
                }
            }
            match other.wait_capture(Instant::now() + Duration::from_millis(1)) {
                Ok(Some(_)) => match other.read_capture(
                    &mut capture_buffer[..block * capture_frame_bytes],
                    block as u32,
                    Duration::from_millis(50),
                ) {
                    Ok(()) => capture_first_channel(
                        &capture_buffer[..block * capture_frame_bytes],
                        block,
                        capture_channels,
                        capture_label,
                        &mut captured,
                    ),
                    Err(error) if error.is_xrun() || error.is_suspended() => {
                        other
                            .recover_rt(&silence, true, 0, &rt)
                            .expect("recover the capture stream");
                    }
                    Err(error) => panic!("read the returned signal: {error}"),
                },
                Ok(None) => {}
                Err(error) if error.is_xrun() || error.is_suspended() => {
                    other
                        .recover_rt(&silence, true, 0, &rt)
                        .expect("recover the capture stream");
                }
                Err(error) => panic!("wait for captured frames: {error}"),
            }
        }
        drop(other);

        captured
    };
    let LoopbackSession { data: captured, .. } =
        run_loopback_sessions(spawn, &expected_start, Duration::from_secs(15), exercise);

    let input = root.join("tone.wav");
    let rendered_output = root.join("rendered.wav");
    let render_root = root.join("render");
    std::fs::create_dir_all(&render_root).expect("render config directory");
    let input_samples: Vec<f32> = (0..2 * 48_000).map(tone_sample).collect();
    wav::write_float32_mono(&input, &input_samples, 48_000).expect("write the reference tone");
    let render = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--render-wav")
        .arg(&input)
        .arg(&rendered_output)
        .arg("--model")
        .arg(&model)
        .env("HOME", &render_root)
        .env("XDG_CONFIG_HOME", &render_root)
        .env("XDG_DATA_HOME", &render_root)
        .output()
        .expect("run the reference render");
    assert!(
        render.status.success(),
        "render stderr: {}",
        String::from_utf8_lossy(&render.stderr)
    );
    let rendered = wav::read_wav(&rendered_output, 0).expect("read the rendered reference");
    assert_eq!(rendered.sample_rate, 48_000);
    assert!(rendered.samples.len() >= 72_000);
    assert!(
        captured.len() >= 72_000,
        "captured only {} frames",
        captured.len()
    );
    let window = &captured[24_000..];
    let mut silent_run = 0usize;
    for (index, &sample) in window.iter().enumerate() {
        if sample.abs() < 1e-3 {
            silent_run += 1;
            assert!(
                silent_run < 8,
                "a silent gap starts at sample {} of the captured tone",
                24_000 + index + 1 - silent_run
            );
        } else {
            silent_run = 0;
        }
    }
    let crossings = zero_crossings(window);
    let mut half_periods: Vec<f64> = crossings.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert!(
        half_periods.len() >= 20,
        "only {} half-periods in {} active samples",
        half_periods.len(),
        window.len()
    );
    half_periods.sort_by(|left, right| left.total_cmp(right));
    let median = half_periods[half_periods.len() / 2];
    let frequency = 48_000.0 / (2.0 * median);
    let reference_window = &rendered.samples[24_000..72_000];
    assert!(
        (frequency - 1000.0).abs() <= 10.0,
        "returned tone frequency: {frequency:.2} Hz"
    );
    let live_rms = rms(window);
    let reference_rms = rms(reference_window);
    assert!(reference_rms > 0.0, "the reference render is silent");
    let difference_db = 20.0 * (live_rms / reference_rms).log10();
    assert!(
        difference_db.abs() <= 0.5,
        "live RMS {live_rms:.6} vs render RMS {reference_rms:.6}: {difference_db:.3} dB"
    );
    std::fs::remove_dir_all(root).expect("remove temporary directory");
}

#[test]
#[ignore = "needs snd-aloop"]
fn loopback_measure_latency_finds_no_pulse_on_input_one() {
    if !loopback_available() {
        panic!("snd-aloop is not loaded: run `sudo modprobe snd-aloop` first");
    }
    let root = temporary_directory("measure-latency");
    let model = fixture_model("wavenet_small.nam");
    let started = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_nam-tui"))
        .arg("--measure-latency")
        .arg("--device")
        .arg("hw:Loopback,0")
        .arg("--model")
        .arg(&model)
        .arg("--period")
        .arg(LOOPBACK_PERIOD.to_string())
        .arg("--periods")
        .arg("2")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("HOME", &root)
        .env("XDG_CONFIG_HOME", &root)
        .spawn()
        .expect("start the measurement");
    loop {
        if child.try_wait().expect("wait for nam-tui").is_some() {
            break;
        }
        if started.elapsed() >= Duration::from_secs(90) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the measurement took more than 90 seconds");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let run = child.wait_with_output().expect("collect nam-tui output");
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(90),
        "the measurement took {elapsed:?}"
    );
    let stdout = String::from_utf8_lossy(&run.stdout);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(1), "{:?}: {stderr}", run.status);
    assert!(
        stdout.starts_with(
            "measure-latency: hw:CARD=Loopback,DEV=0, period 512, buffer 1024, model wavenet_small.nam, IR none\n"
        ),
        "{stdout}{stderr}"
    );
    assert!(
        stdout.contains("Pass 1 of 2: chain bypassed\n"),
        "{stdout}{stderr}"
    );
    assert!(
        stdout.contains("Pass 2 of 2: whole chain\n"),
        "{stdout}{stderr}"
    );
    let no_pulse = "No pulse on input 1: is output 2 wired to input 1?\n";
    if stderr != no_pulse {
        let count = stderr.split_whitespace().next();
        let is_xruns = count.and_then(|value| value.parse::<u64>().ok()).is_some()
            && stderr.ends_with(" xruns during the measurement: try a larger period.\n");
        assert!(is_xruns, "unexpected stderr: {stderr}");
    }
    assert!(
        !root.join("nam-tui/settings.json").exists(),
        "--measure-latency created a settings file"
    );
    std::fs::remove_dir_all(root).expect("remove temporary directory");
}
