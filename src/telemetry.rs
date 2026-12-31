//! Lock-free telemetry published by the audio thread and read by the UI.
//!
//! The audio thread only performs atomic stores and one O(1) histogram update
//! per cycle.  Percentile computation happens in the UI thread.

use std::sync::atomic::{
    AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, AtomicU8, Ordering,
};

use crate::audio::gate::GateState;
use crate::audio::noise::NoiseReading;
use crate::nam::{OutputMode, DEFAULT_INTERFACE_DBU};

pub const HIST_BUCKETS: usize = 2048;
/// Telemetry sentinel for an adaptive controller that is off.
pub const ADAPTIVE_STATE_OFF: u8 = 255;
pub const HIST_BUCKET_NS: u64 = 10_000;
pub const TEXT_CAPACITY: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum EngineState {
    Starting = 0,
    Running = 1,
    Recovering = 2,
    Stopped = 3,
    Error = 4,
    Waiting = 5,
}

impl EngineState {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Running,
            2 => Self::Recovering,
            3 => Self::Stopped,
            4 => Self::Error,
            5 => Self::Waiting,
            _ => Self::Starting,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ModelState {
    None = 0,
    Loading = 1,
    Active = 2,
    Failed = 3,
}

impl ModelState {
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Loading,
            2 => Self::Active,
            3 => Self::Failed,
            _ => Self::None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FormatCode {
    Unknown = 0,
    FloatLe = 1,
    S32Le = 2,
    S16Le = 3,
}

impl FormatCode {
    pub fn label(self) -> &'static str {
        match self {
            Self::FloatLe => "F32_LE",
            Self::S32Le => "S32_LE",
            Self::S16Le => "S16_LE",
            Self::Unknown => "?",
        }
    }

    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::FloatLe,
            2 => Self::S32Le,
            3 => Self::S16Le,
            _ => Self::Unknown,
        }
    }
}

/// A small bounded text cell with atomic bytes and a try-lock serializing
/// writers.
///
/// The reader uses a sequence number and retries during a write.  Unlike a
/// byte-buffer seqlock, every buffer access is atomic, so concurrent read/write
/// is not a data race.  Writers never block: a writer that loses the lock drops
/// its update, which is appropriate for diagnostic text on the audio thread.
/// Seqlock shared by the audio/UI threads. The writer marks the sequence odd
/// before touching bytes and publishes with a release fence; the reader copies
/// with relaxed loads, then uses an acquire fence and re-reads the sequence.
/// Atomic byte loads/stores are used because safe Rust cannot read a `[u8]`
/// concurrently without a data race.
pub struct SharedText {
    seq: AtomicU32,
    len: AtomicU32,
    writer: AtomicBool,
    buffer: [AtomicU8; TEXT_CAPACITY],
}

struct WriterGuard<'a>(&'a AtomicBool);

impl<'a> WriterGuard<'a> {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn try_acquire(lock: &'a AtomicBool) -> Option<Self> {
        lock.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| Self(lock))
    }
}

impl Drop for WriterGuard<'_> {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl SharedText {
    pub fn new() -> Self {
        Self {
            seq: AtomicU32::new(0),
            len: AtomicU32::new(0),
            writer: AtomicBool::new(false),
            buffer: std::array::from_fn(|_| AtomicU8::new(0)),
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn write(&self, value: &[u8]) {
        let Some(_guard) = WriterGuard::try_acquire(&self.writer) else {
            return;
        };
        let length = value.len().min(TEXT_CAPACITY);
        self.seq.fetch_add(1, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        for (slot, byte) in self.buffer.iter().zip(value.iter()).take(length) {
            slot.store(*byte, Ordering::Relaxed);
        }
        self.len.store(length as u32, Ordering::Release);
        self.seq.fetch_add(1, Ordering::Release);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn clear(&self) {
        self.write(&[]);
    }

    /// Clears the text only when it currently equals `expected`.
    ///
    /// The audio thread uses this to withdraw its own scheduling notice after a
    /// successful re-promotion without erasing a different notice (a DSP
    /// contract violation, for example).  Like [`write`](Self::write) it never
    /// allocates and never waits: it takes the writer lock, so a writer that is
    /// already updating the text makes it drop the clear instead of spinning.
    /// The comparison is exact, length and bytes, so a text that merely starts
    /// like the expected one is left alone.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn clear_if_equals(&self, expected: &[u8]) {
        let Some(_guard) = WriterGuard::try_acquire(&self.writer) else {
            return;
        };
        let length = (self.len.load(Ordering::Acquire) as usize).min(TEXT_CAPACITY);
        if length != expected.len() {
            return;
        }
        let equal = self
            .buffer
            .iter()
            .zip(expected.iter())
            .all(|(slot, byte)| slot.load(Ordering::Relaxed) == *byte);
        if !equal {
            return;
        }
        self.seq.fetch_add(1, Ordering::Relaxed);
        std::sync::atomic::fence(Ordering::Release);
        self.len.store(0, Ordering::Release);
        self.seq.fetch_add(1, Ordering::Release);
    }

    pub fn read(&self) -> String {
        let mut local = [0u8; TEXT_CAPACITY];
        loop {
            let first = self.seq.load(Ordering::Acquire);
            if first & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }
            let length = (self.len.load(Ordering::Acquire) as usize).min(TEXT_CAPACITY);
            for (destination, slot) in local.iter_mut().zip(self.buffer.iter()).take(length) {
                *destination = slot.load(Ordering::Relaxed);
            }
            std::sync::atomic::fence(Ordering::Acquire);
            let second = self.seq.load(Ordering::Acquire);
            if first == second && second & 1 == 0 {
                return String::from_utf8_lossy(&local[..length]).into_owned();
            }
            std::hint::spin_loop();
        }
    }
}

impl Default for SharedText {
    fn default() -> Self {
        Self::new()
    }
}

/// UI-side DSP load meter. It owns the previous counter snapshot and never
/// writes to the audio telemetry.
#[derive(Debug, Default)]
pub struct LoadMeter {
    last_blocks: u64,
    last_total_ns: u64,
    last_period: u32,
    last_rate: u32,
    load: f32,
}

impl LoadMeter {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn update(&mut self, blocks: u64, total_ns: u64, period_frames: u32, rate: u32) -> f32 {
        if period_frames == 0 || rate == 0 {
            return self.load;
        }
        if blocks < self.last_blocks
            || total_ns < self.last_total_ns
            || period_frames != self.last_period
            || rate != self.last_rate
        {
            self.last_blocks = blocks;
            self.last_total_ns = total_ns;
            self.last_period = period_frames;
            self.last_rate = rate;
            self.load = 0.0;
            return 0.0;
        }
        let delta_blocks = blocks - self.last_blocks;
        let delta_ns = total_ns - self.last_total_ns;
        self.last_blocks = blocks;
        self.last_total_ns = total_ns;
        self.last_period = period_frames;
        self.last_rate = rate;
        if delta_blocks == 0 {
            return self.load;
        }
        let budget_ns = f64::from(period_frames) * 1.0e9 / f64::from(rate);
        let average_ns = delta_ns as f64 / delta_blocks as f64;
        self.load = (average_ns / budget_ns * 100.0) as f32;
        self.load
    }

    #[cfg(test)]
    pub fn load(&self) -> f32 {
        self.load
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Percentiles {
    pub count: u64,
    pub p50_us: f32,
    pub p95_us: f32,
    pub p99_us: f32,
    pub p999_us: f32,
    pub max_us: f32,
}

pub struct Telemetry {
    pub engine_state: AtomicU8,
    pub model_state: AtomicU8,
    pub model_path: SharedText,
    pub model_message: SharedText,
    pub loader_message: SharedText,
    pub notice: SharedText,
    pub waiting_for: SharedText,
    pub alsa_message: SharedText,
    pub model_arch: SharedText,
    pub model_topology: SharedText,
    pub model_profile: SharedText,

    pub sample_rate: AtomicU32,
    pub period_frames: AtomicU32,
    pub buffer_frames: AtomicU32,
    pub periods: AtomicU32,
    pub capture_period_frames: AtomicU32,
    pub capture_buffer_frames: AtomicU32,
    pub playback_period_frames: AtomicU32,
    pub playback_buffer_frames: AtomicU32,
    pub input_channel: AtomicU32,
    pub capture_channels: AtomicU32,
    pub playback_channels: AtomicU32,
    pub capture_format: AtomicU8,
    pub capture_mmap: AtomicBool,
    pub playback_mmap: AtomicBool,
    pub playback_format: AtomicU8,
    pub linked: AtomicBool,
    pub loader_alive: AtomicBool,
    pub quality_supported: AtomicBool,
    pub applied_quality: AtomicU32,
    pub effective_quality: AtomicU32,
    pub quality_ceiling: AtomicU32,
    pub adaptive_state: AtomicU8,
    pub quality_backoff_secs: AtomicU32,
    pub rt_policy: AtomicU8,
    pub rt_priority: AtomicI32,
    pub rt_cpu: AtomicI32,
    pub rt_tid: AtomicI64,
    pub rt_sched_err: AtomicI32,
    pub rt_getsched_err: AtomicI32,
    pub rt_affinity_err: AtomicI32,
    pub rt_isolated: AtomicBool,
    pub rt_hardening: AtomicBool,
    pub rt_hardening_succeeded: AtomicU8,
    pub rt_hardening_failed: AtomicU8,
    pub rt_nohz_full: AtomicBool,
    pub rt_core_reason: AtomicU8,
    pub rt_reason: SharedText,
    pub rt_housekeeping: SharedText,
    pub mlock: AtomicBool,

    pub blocks: AtomicU64,
    /// Monotonic instant, in nanoseconds, at which the current session entered
    /// `Running`; written once per session by the audio thread.
    pub running_since_ns: AtomicU64,
    /// Average rate the card really delivers after the session warm-up, as
    /// measured off the audio thread.
    pub measured_rate_hz: AtomicU32,
    /// Measured rate of the current session when the card was judged too
    /// slow, or 0 when it was not.
    pub rate_warning_hz: AtomicU32,
    pub process_total_ns: AtomicU64,
    pub last_process_ns: AtomicU64,
    pub process_max_ns: AtomicU64,
    pub histogram: [AtomicU32; HIST_BUCKETS],

    pub capture_xruns: AtomicU64,
    pub reconnects: AtomicU64,
    pub playback_xruns: AtomicU64,
    pub playback_timeouts: AtomicU64,
    pub discarded_frames: AtomicU64,
    pub late_cycles: AtomicU64,
    pub model_loads: AtomicU64,
    pub model_failures: AtomicU64,
    pub model_cost_ns: AtomicU32,
    pub model_sample_rate: AtomicU32,
    pub model_rate_assumed: AtomicBool,
    pub model_has_metadata: AtomicBool,
    pub model_name: SharedText,
    pub model_author: SharedText,
    pub model_gear: SharedText,
    pub model_kind: SharedText,
    pub model_date: SharedText,
    pub model_input_dbu: AtomicU32,
    pub model_output_dbu: AtomicU32,
    pub model_loudness: AtomicU32,
    pub model_measured_loudness: AtomicU32,
    /// The oversampling the playing model was loaded for; the one it plays
    /// with is in `oversample_factor`.
    pub model_oversample: AtomicU8,
    /// The layers asked for when the model was loaded, 0 being all of them.
    pub model_layers: AtomicU8,
    /// The resampler the playing model was loaded for.
    pub model_linear_resampler: AtomicBool,
    /// How many the whole model has, 0 when it cannot play fewer.
    pub model_layer_count: AtomicU8,
    pub model_memory_bytes: AtomicU64,
    pub model_training_esr: AtomicU32,
    pub model_training_delay: AtomicU8,
    pub model_training_delay_samples: AtomicI64,
    pub model_training_delay_disagreement: AtomicBool,
    pub model_training_delay_lookahead: AtomicBool,
    pub model_file_name: SharedText,
    pub model_format: SharedText,
    pub model_quality_steps: AtomicU8,
    pub model_quality_count: AtomicU8,
    pub model_input_mult_adj: AtomicU32,
    pub model_output_mult_adj: AtomicU32,
    pub model_calibrate_input: AtomicBool,
    /// The [`OutputMode`] the output gain was computed for.
    pub model_output_mode: AtomicU32,
    pub model_interface_dbu: AtomicU32,
    pub oversample_factor: AtomicU8,
    pub oversample_latency_frames: AtomicU32,
    pub resampler_latency_frames: AtomicU32,
    pub limiter_latency_frames: AtomicU32,
    pub cab_active: AtomicBool,
    pub cab_latency_frames: AtomicU32,
    pub audio_allocations: AtomicU64,
    pub audio_deallocations: AtomicU64,
    pub retired_leaks: AtomicU64,
    pub ftz_restores: AtomicU64,

    pub capture_delay_frames: AtomicI32,
    pub playback_delay_frames: AtomicI32,
    pub estimated_latency_us: AtomicU32,
    pub input_peak: AtomicU32,
    /// The last [`NoiseReading`], and the request it answers, written last.
    noise_answered: AtomicU32,
    noise_mean: AtomicU32,
    noise_loudest: AtomicU32,
    noise_loudest_raw: AtomicU32,
    noise_steady: AtomicBool,
    /// The [`GateState`] at the end of the last block.
    gate_state: AtomicU8,
    /// The highest sample of the interface since the last reset, before the
    /// gate and every gain.
    guitar_peak: AtomicU32,
    pub output_peak: AtomicU32,
    pub input_clips: AtomicU64,
    pub output_clips: AtomicU64,
}

impl Telemetry {
    pub fn new() -> Self {
        Self {
            engine_state: AtomicU8::new(EngineState::Starting as u8),
            model_state: AtomicU8::new(ModelState::None as u8),
            model_path: SharedText::new(),
            model_message: SharedText::new(),
            loader_message: SharedText::new(),
            notice: SharedText::new(),
            waiting_for: SharedText::new(),
            alsa_message: SharedText::new(),
            model_arch: SharedText::new(),
            model_topology: SharedText::new(),
            model_profile: SharedText::new(),
            sample_rate: AtomicU32::new(0),
            period_frames: AtomicU32::new(0),
            buffer_frames: AtomicU32::new(0),
            periods: AtomicU32::new(0),
            capture_period_frames: AtomicU32::new(0),
            capture_buffer_frames: AtomicU32::new(0),
            playback_period_frames: AtomicU32::new(0),
            playback_buffer_frames: AtomicU32::new(0),
            input_channel: AtomicU32::new(0),
            capture_channels: AtomicU32::new(0),
            playback_channels: AtomicU32::new(0),
            capture_format: AtomicU8::new(FormatCode::Unknown as u8),
            capture_mmap: AtomicBool::new(false),
            playback_mmap: AtomicBool::new(false),
            playback_format: AtomicU8::new(FormatCode::Unknown as u8),
            linked: AtomicBool::new(false),
            loader_alive: AtomicBool::new(false),
            quality_supported: AtomicBool::new(false),
            applied_quality: AtomicU32::new(f32::to_bits(1.0)),
            effective_quality: AtomicU32::new(f32::to_bits(1.0)),
            quality_ceiling: AtomicU32::new(f32::to_bits(1.0)),
            adaptive_state: AtomicU8::new(255),
            quality_backoff_secs: AtomicU32::new(0),
            rt_policy: AtomicU8::new(0),
            rt_priority: AtomicI32::new(0),
            rt_cpu: AtomicI32::new(-1),
            rt_tid: AtomicI64::new(0),
            rt_sched_err: AtomicI32::new(0),
            rt_getsched_err: AtomicI32::new(0),
            rt_affinity_err: AtomicI32::new(0),
            rt_isolated: AtomicBool::new(false),
            rt_hardening: AtomicBool::new(false),
            rt_hardening_succeeded: AtomicU8::new(0),
            rt_hardening_failed: AtomicU8::new(0),
            rt_nohz_full: AtomicBool::new(false),
            rt_core_reason: AtomicU8::new(0),
            rt_reason: SharedText::new(),
            rt_housekeeping: SharedText::new(),
            mlock: AtomicBool::new(false),
            blocks: AtomicU64::new(0),
            running_since_ns: AtomicU64::new(0),
            measured_rate_hz: AtomicU32::new(0),
            rate_warning_hz: AtomicU32::new(0),
            process_total_ns: AtomicU64::new(0),
            last_process_ns: AtomicU64::new(0),
            process_max_ns: AtomicU64::new(0),
            histogram: std::array::from_fn(|_| AtomicU32::new(0)),
            capture_xruns: AtomicU64::new(0),
            reconnects: AtomicU64::new(0),
            playback_xruns: AtomicU64::new(0),
            playback_timeouts: AtomicU64::new(0),
            discarded_frames: AtomicU64::new(0),
            late_cycles: AtomicU64::new(0),
            model_loads: AtomicU64::new(0),
            model_failures: AtomicU64::new(0),
            model_cost_ns: AtomicU32::new(0),
            model_sample_rate: AtomicU32::new(0),
            model_rate_assumed: AtomicBool::new(false),
            model_has_metadata: AtomicBool::new(false),
            model_name: SharedText::new(),
            model_author: SharedText::new(),
            model_gear: SharedText::new(),
            model_kind: SharedText::new(),
            model_date: SharedText::new(),
            model_input_dbu: AtomicU32::new(f32::NAN.to_bits()),
            model_output_dbu: AtomicU32::new(f32::NAN.to_bits()),
            model_loudness: AtomicU32::new(f32::NAN.to_bits()),
            model_measured_loudness: AtomicU32::new(f32::NAN.to_bits()),
            model_oversample: AtomicU8::new(0),
            model_layers: AtomicU8::new(0),
            model_linear_resampler: AtomicBool::new(false),
            model_layer_count: AtomicU8::new(0),
            model_memory_bytes: AtomicU64::new(0),
            model_training_esr: AtomicU32::new(f32::NAN.to_bits()),
            model_training_delay: AtomicU8::new(0),
            model_training_delay_samples: AtomicI64::new(0),
            model_training_delay_disagreement: AtomicBool::new(false),
            model_training_delay_lookahead: AtomicBool::new(false),
            model_file_name: SharedText::new(),
            model_format: SharedText::new(),
            model_quality_steps: AtomicU8::new(0),
            model_quality_count: AtomicU8::new(0),
            model_input_mult_adj: AtomicU32::new(f32::to_bits(1.0)),
            model_output_mult_adj: AtomicU32::new(f32::to_bits(1.0)),
            model_calibrate_input: AtomicBool::new(false),
            model_output_mode: AtomicU32::new(OutputMode::Raw.to_u32()),
            model_interface_dbu: AtomicU32::new(DEFAULT_INTERFACE_DBU.to_bits()),
            oversample_factor: AtomicU8::new(0),
            oversample_latency_frames: AtomicU32::new(0),
            resampler_latency_frames: AtomicU32::new(0),
            limiter_latency_frames: AtomicU32::new(0),
            cab_active: AtomicBool::new(false),
            cab_latency_frames: AtomicU32::new(0),
            audio_allocations: AtomicU64::new(0),
            audio_deallocations: AtomicU64::new(0),
            retired_leaks: AtomicU64::new(0),
            ftz_restores: AtomicU64::new(0),
            capture_delay_frames: AtomicI32::new(0),
            playback_delay_frames: AtomicI32::new(0),
            estimated_latency_us: AtomicU32::new(0),
            input_peak: AtomicU32::new(0),
            noise_answered: AtomicU32::new(0),
            noise_mean: AtomicU32::new(0),
            noise_loudest: AtomicU32::new(0),
            noise_loudest_raw: AtomicU32::new(0),
            noise_steady: AtomicBool::new(false),
            gate_state: AtomicU8::new(0),
            guitar_peak: AtomicU32::new(0),
            output_peak: AtomicU32::new(0),
            input_clips: AtomicU64::new(0),
            output_clips: AtomicU64::new(0),
        }
    }

    /// Publishes block peaks (linear) and accumulates clipped-sample counts.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set_levels(
        &self,
        input_peak: f32,
        input_clips: u32,
        output_peak: f32,
        output_clips: u32,
    ) {
        self.input_peak
            .store(input_peak.to_bits(), Ordering::Relaxed);
        self.output_peak
            .store(output_peak.to_bits(), Ordering::Relaxed);
        if input_clips > 0 {
            self.input_clips
                .fetch_add(u64::from(input_clips), Ordering::Relaxed);
        }
        if output_clips > 0 {
            self.output_clips
                .fetch_add(u64::from(output_clips), Ordering::Relaxed);
        }
    }

    /// Keeps `peak` if it is the highest since the last reset.  A reset that
    /// lands between the two atomic steps is only lost to a louder block.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn raise_guitar_peak(&self, peak: f32) {
        if peak > self.guitar_peak() {
            self.guitar_peak.store(peak.to_bits(), Ordering::Relaxed);
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set_gate_state(&self, state: GateState) {
        let code = match state {
            GateState::Off => 0,
            GateState::Open => 1,
            GateState::Closed => 2,
            GateState::AmpStopped => 3,
        };
        self.gate_state.store(code, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set_noise(&self, request: u32, reading: &NoiseReading) {
        self.noise_mean
            .store(reading.mean.to_bits(), Ordering::Relaxed);
        self.noise_loudest
            .store(reading.loudest.to_bits(), Ordering::Relaxed);
        self.noise_loudest_raw
            .store(reading.loudest_raw.to_bits(), Ordering::Relaxed);
        self.noise_steady.store(reading.steady, Ordering::Relaxed);
        self.noise_answered.store(request, Ordering::Release);
    }

    /// The answer to a request, once the audio thread has given it.
    pub fn noise(&self, request: u32) -> Option<NoiseReading> {
        (self.noise_answered.load(Ordering::Acquire) == request).then(|| NoiseReading {
            mean: f32::from_bits(self.noise_mean.load(Ordering::Relaxed)),
            loudest: f32::from_bits(self.noise_loudest.load(Ordering::Relaxed)),
            loudest_raw: f32::from_bits(self.noise_loudest_raw.load(Ordering::Relaxed)),
            steady: self.noise_steady.load(Ordering::Relaxed),
        })
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_state(&self) -> GateState {
        match self.gate_state.load(Ordering::Relaxed) {
            1 => GateState::Open,
            2 => GateState::Closed,
            3 => GateState::AmpStopped,
            _ => GateState::Off,
        }
    }

    pub fn reset_guitar_peak(&self) {
        self.guitar_peak.store(0, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn guitar_peak(&self) -> f32 {
        f32::from_bits(self.guitar_peak.load(Ordering::Relaxed))
    }

    pub fn input_peak(&self) -> f32 {
        f32::from_bits(self.input_peak.load(Ordering::Relaxed))
    }

    pub fn output_peak(&self) -> f32 {
        f32::from_bits(self.output_peak.load(Ordering::Relaxed))
    }

    pub fn model_cost_ns(&self) -> f32 {
        f32::from_bits(self.model_cost_ns.load(Ordering::Relaxed))
    }

    pub fn oversample_factor(&self) -> u8 {
        self.oversample_factor.load(Ordering::Relaxed).min(2)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set_oversample(&self, factor: u8, latency_frames: u32) {
        self.oversample_factor
            .store(factor.min(2), Ordering::Relaxed);
        self.oversample_latency_frames
            .store(latency_frames, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set_cab(&self, active: bool, latency_frames: u32) {
        self.cab_active.store(active, Ordering::Relaxed);
        self.cab_latency_frames
            .store(latency_frames, Ordering::Relaxed);
    }

    pub fn cab_active(&self) -> bool {
        self.cab_active.load(Ordering::Relaxed)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set_model_cost_ns(&self, value: f32) {
        let bits = if value.is_finite() {
            value.to_bits()
        } else {
            0
        };
        self.model_cost_ns.store(bits, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set_engine_state(&self, state: EngineState) {
        self.engine_state.store(state as u8, Ordering::Release);
    }

    pub fn engine_state(&self) -> EngineState {
        EngineState::from_u8(self.engine_state.load(Ordering::Acquire))
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set_model_state(&self, state: ModelState) {
        self.model_state.store(state as u8, Ordering::Release);
    }

    pub fn model_state(&self) -> ModelState {
        ModelState::from_u8(self.model_state.load(Ordering::Acquire))
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn record_cycle(&self, process_ns: u64) {
        let process_ns = process_ns.min(u32::MAX as u64);
        self.blocks.fetch_add(1, Ordering::Relaxed);
        self.process_total_ns
            .fetch_add(process_ns, Ordering::Relaxed);
        self.last_process_ns.store(process_ns, Ordering::Relaxed);
        self.process_max_ns.fetch_max(process_ns, Ordering::Relaxed);

        let bucket = (process_ns / HIST_BUCKET_NS) as usize;
        let bucket = bucket.min(HIST_BUCKETS - 1);
        self.histogram[bucket].fetch_add(1, Ordering::Relaxed);
    }

    /// How blocks move in this session; a card can accept MMAP one way only.
    pub fn transfer_text(&self) -> &'static str {
        let capture = self.capture_mmap.load(Ordering::Relaxed);
        let playback = self.playback_mmap.load(Ordering::Relaxed);
        match (capture, playback) {
            (false, false) => "RW",
            (true, true) => "MMAP",
            (true, false) => "MMAP in, RW out",
            (false, true) => "RW in, MMAP out",
        }
    }

    /// Publishes the instant the audio session entered `Running`.
    ///
    /// This is the one write the rate check needs from the audio thread; it
    /// happens once per session and never in the per-block loop.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn record_running_start(&self, now_ns: u64) {
        self.running_since_ns.store(now_ns, Ordering::Release);
    }

    /// Clears the model facts when the active model goes away.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn clear_model_facts(&self) {
        self.model_has_metadata.store(false, Ordering::Relaxed);
        self.model_rate_assumed.store(false, Ordering::Relaxed);
        self.model_name.clear();
        self.model_author.clear();
        self.model_gear.clear();
        self.model_kind.clear();
        self.model_date.clear();
        self.model_input_dbu
            .store(f32::NAN.to_bits(), Ordering::Relaxed);
        self.model_output_dbu
            .store(f32::NAN.to_bits(), Ordering::Relaxed);
        self.model_loudness
            .store(f32::NAN.to_bits(), Ordering::Relaxed);
        self.model_measured_loudness
            .store(f32::NAN.to_bits(), Ordering::Relaxed);
        self.model_training_esr
            .store(f32::NAN.to_bits(), Ordering::Relaxed);
        self.model_training_delay.store(0, Ordering::Relaxed);
        self.model_training_delay_samples
            .store(0, Ordering::Relaxed);
        self.model_training_delay_disagreement
            .store(false, Ordering::Relaxed);
        self.model_training_delay_lookahead
            .store(false, Ordering::Relaxed);
        self.model_file_name.clear();
        self.model_format.clear();
        self.model_quality_steps.store(0, Ordering::Relaxed);
        self.model_quality_count.store(0, Ordering::Relaxed);
        self.model_input_mult_adj
            .store(f32::to_bits(1.0), Ordering::Relaxed);
        self.model_output_mult_adj
            .store(f32::to_bits(1.0), Ordering::Relaxed);
        self.model_calibrate_input.store(false, Ordering::Relaxed);
        self.model_output_mode
            .store(OutputMode::Raw.to_u32(), Ordering::Relaxed);
        self.model_interface_dbu
            .store(DEFAULT_INTERFACE_DBU.to_bits(), Ordering::Relaxed);
    }

    /// Restarts the block-time statistics for a new audio session.  Event
    /// counters (xruns, discarded frames, allocations, ...) cover the whole
    /// run and are left untouched.
    pub fn reset_session(&self) {
        self.blocks.store(0, Ordering::Relaxed);
        self.running_since_ns.store(0, Ordering::Relaxed);
        self.process_total_ns.store(0, Ordering::Relaxed);
        self.last_process_ns.store(0, Ordering::Relaxed);
        self.process_max_ns.store(0, Ordering::Relaxed);
        for bucket in &self.histogram {
            bucket.store(0, Ordering::Relaxed);
        }
    }

    pub fn percentiles(&self) -> Percentiles {
        let mut counts = [0u32; HIST_BUCKETS];
        let mut total = 0u64;
        for (index, counter) in self.histogram.iter().enumerate() {
            let count = counter.load(Ordering::Relaxed);
            counts[index] = count;
            total += u64::from(count);
        }
        if total == 0 {
            return Percentiles::default();
        }

        let percentile = |fraction: f64| -> f32 {
            let target = ((total as f64) * fraction).ceil().max(1.0) as u64;
            let mut cumulative = 0u64;
            for (index, count) in counts.iter().enumerate() {
                cumulative += u64::from(*count);
                if cumulative >= target {
                    return (index as u64 * HIST_BUCKET_NS) as f32 / 1000.0;
                }
            }
            (HIST_BUCKETS as u64 * HIST_BUCKET_NS) as f32 / 1000.0
        };

        Percentiles {
            count: total,
            p50_us: percentile(0.50),
            p95_us: percentile(0.95),
            p99_us: percentile(0.99),
            p999_us: percentile(0.999),
            max_us: self.process_max_ns.load(Ordering::Relaxed) as f32 / 1000.0,
        }
    }
}

impl Default for Telemetry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_text_round_trip_and_truncation() {
        let text = SharedText::new();
        text.write(b"hello");
        assert_eq!(text.read(), "hello");
        let long = vec![b'x'; TEXT_CAPACITY + 64];
        text.write(&long);
        assert_eq!(text.read().len(), TEXT_CAPACITY);
        text.clear();
        assert_eq!(text.read(), "");
    }

    #[test]
    fn concurrent_writers_do_not_corrupt_shared_text() {
        use std::sync::Arc;

        #[cfg(miri)]
        const WRITER_ITERATIONS: usize = 200;
        #[cfg(not(miri))]
        const WRITER_ITERATIONS: usize = 10_000;

        let text = Arc::new(SharedText::new());
        let writer_a = Arc::clone(&text);
        let writer_b = Arc::clone(&text);
        let reader = Arc::clone(&text);
        let a = std::thread::spawn(move || {
            for _ in 0..WRITER_ITERATIONS {
                writer_a.write(b"aaaaaaaa");
            }
        });
        let b = std::thread::spawn(move || {
            for _ in 0..WRITER_ITERATIONS {
                writer_b.write(b"bbbbbbbb");
            }
        });
        let read = std::thread::spawn(move || {
            for _ in 0..WRITER_ITERATIONS {
                let value = reader.read();
                assert!(value.len() <= TEXT_CAPACITY);
                assert!(value.is_empty() || value == "aaaaaaaa" || value == "bbbbbbbb");
            }
        });
        a.join().expect("writer a");
        b.join().expect("writer b");
        read.join().expect("reader");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn histogram_percentiles_are_monotonic() {
        let telemetry = Telemetry::new();
        for _ in 0..90 {
            telemetry.record_cycle(100_000);
        }
        for _ in 0..9 {
            telemetry.record_cycle(500_000);
        }
        telemetry.record_cycle(1_000_000);
        let p = telemetry.percentiles();
        assert_eq!(p.count, 100);
        assert!(p.p50_us <= p.p95_us);
        assert!(p.p95_us <= p.p99_us);
        assert!(p.p99_us <= p.p999_us);
        assert!(p.p999_us <= p.max_us);
        assert!(p.max_us >= 1000.0);
        assert_eq!(telemetry.blocks.load(Ordering::Relaxed), 100);
    }

    #[test]
    fn states_and_formats_round_trip() {
        for state in [
            EngineState::Starting,
            EngineState::Running,
            EngineState::Recovering,
            EngineState::Stopped,
            EngineState::Error,
            EngineState::Waiting,
        ] {
            assert_eq!(EngineState::from_u8(state as u8), state);
        }
        for state in [
            ModelState::None,
            ModelState::Loading,
            ModelState::Active,
            ModelState::Failed,
        ] {
            assert_eq!(ModelState::from_u8(state as u8), state);
        }
        for format in [
            FormatCode::Unknown,
            FormatCode::FloatLe,
            FormatCode::S32Le,
            FormatCode::S16Le,
        ] {
            assert_eq!(FormatCode::from_u8(format as u8), format);
        }
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn record_cycle_publishes_the_last_block_duration() {
        let telemetry = Telemetry::new();
        telemetry.record_cycle(12_345);
        assert_eq!(telemetry.last_process_ns.load(Ordering::Relaxed), 12_345);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn load_meter_drops_after_a_burst() {
        let telemetry = Telemetry::new();
        telemetry.sample_rate.store(48_000, Ordering::Relaxed);
        telemetry.period_frames.store(128, Ordering::Relaxed);
        let mut meter = LoadMeter::new();
        for _ in 0..64 {
            telemetry.record_cycle(1_000_000);
        }
        meter.update(
            telemetry.blocks.load(Ordering::Relaxed),
            telemetry.process_total_ns.load(Ordering::Relaxed),
            128,
            48_000,
        );
        for _ in 0..256 {
            telemetry.record_cycle(10_000);
        }
        let load = meter.update(
            telemetry.blocks.load(Ordering::Relaxed),
            telemetry.process_total_ns.load(Ordering::Relaxed),
            128,
            48_000,
        );
        assert!(load < 5.0, "load still includes the old burst: {load:.2} %");
    }

    #[test]
    fn format_labels_cover_all_variants() {
        assert_eq!(FormatCode::Unknown.label(), "?");
        assert_eq!(FormatCode::FloatLe.label(), "F32_LE");
        assert_eq!(FormatCode::S32Le.label(), "S32_LE");
        assert_eq!(FormatCode::S16Le.label(), "S16_LE");
    }

    #[test]
    fn the_guitar_peak_keeps_the_loudest_until_reset() {
        let telemetry = Telemetry::new();
        assert_eq!(telemetry.guitar_peak(), 0.0);
        for (peak, expected) in [(0.25, 0.25), (0.5, 0.5), (0.1, 0.5), (f32::NAN, 0.5)] {
            telemetry.raise_guitar_peak(peak);
            assert_eq!(telemetry.guitar_peak(), expected);
        }
        telemetry.reset_guitar_peak();
        assert_eq!(telemetry.guitar_peak(), 0.0);
        telemetry.raise_guitar_peak(0.1);
        assert_eq!(telemetry.guitar_peak(), 0.1);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn levels_peaks_and_clips_are_published() {
        let telemetry = Telemetry::new();
        telemetry.set_levels(0.5, 2, 0.25, 3);
        assert_eq!(telemetry.input_peak(), 0.5);
        assert_eq!(telemetry.output_peak(), 0.25);
        assert_eq!(telemetry.input_clips.load(Ordering::Relaxed), 2);
        assert_eq!(telemetry.output_clips.load(Ordering::Relaxed), 3);
        telemetry.set_levels(0.1, 0, 0.2, 0);
        assert_eq!(telemetry.input_clips.load(Ordering::Relaxed), 2);
        assert_eq!(telemetry.output_clips.load(Ordering::Relaxed), 3);
        telemetry.set_model_cost_ns(12.5);
        assert_eq!(telemetry.model_cost_ns(), 12.5);
        telemetry.set_model_cost_ns(f32::NAN);
        assert_eq!(telemetry.model_cost_ns(), 0.0);
        telemetry.set_oversample(4, 128);
        assert_eq!(telemetry.oversample_factor(), 2);
        telemetry.set_cab(true, 64);
        assert!(telemetry.cab_active());
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn empty_histogram_has_default_percentiles() {
        let p = Telemetry::new().percentiles();
        assert_eq!(p.count, 0);
        assert_eq!(p.max_us, 0.0);
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn histogram_uses_bucket_width_and_tracks_max() {
        let telemetry = Telemetry::new();
        telemetry.record_cycle(0);
        telemetry.record_cycle(super::HIST_BUCKET_NS);
        telemetry.record_cycle(super::HIST_BUCKET_NS * 3);
        let p = telemetry.percentiles();
        assert_eq!(p.count, 3);
        assert!(p.p50_us >= 0.0);
        assert!(p.max_us >= 3.0);
        assert_eq!(
            telemetry.last_process_ns.load(Ordering::Relaxed),
            super::HIST_BUCKET_NS * 3
        );
        assert_eq!(
            telemetry.process_max_ns.load(Ordering::Relaxed),
            super::HIST_BUCKET_NS * 3
        );
    }

    #[test]
    fn load_meter_rejects_zero_config_and_resets_on_counter_gap() {
        let mut meter = LoadMeter::new();
        assert_eq!(meter.update(1, 1000, 0, 48_000), 0.0);
        assert_eq!(meter.update(1, 1000, 128, 0), 0.0);
        let first = meter.update(10, 10_000, 128, 48_000);
        assert_eq!(first, 0.0);
        let second = meter.update(11, 20_000, 128, 48_000);
        assert!(second > 0.0);
        let stale = meter.update(9, 20_000, 128, 48_000);
        assert_eq!(stale, 0.0);
        let stale = meter.update(10, 9_999, 128, 48_000);
        assert_eq!(stale, 0.0);
        let stale = meter.update(10, 10_000, 256, 48_000);
        assert_eq!(stale, 0.0);
        let stale = meter.update(10, 10_000, 128, 44_100);
        assert_eq!(stale, 0.0);
        let same = meter.update(10, 10_000, 128, 44_100);
        assert_eq!(same, 0.0);
        assert_eq!(meter.load(), 0.0);
    }

    #[test]
    fn shared_text_clear_and_boundaries() {
        let text = SharedText::new();
        assert_eq!(text.read(), "");
        text.write(&[0xff, 0x00, b'a']);
        assert!(!text.read().is_empty());
        text.write(&vec![b'z'; TEXT_CAPACITY]);
        assert_eq!(text.read().len(), TEXT_CAPACITY);
        text.clear();
        assert_eq!(text.read(), "");
        assert_eq!(text.read(), "");
    }

    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn load_meter_uses_period_budget() {
        let telemetry = Telemetry::new();
        telemetry.sample_rate.store(48_000, Ordering::Relaxed);
        telemetry.period_frames.store(128, Ordering::Relaxed);
        let mut meter = LoadMeter::new();
        assert_eq!(meter.update(0, 0, 128, 48_000), 0.0);
        telemetry.record_cycle(1_333_333);
        let load = meter.update(1, 1_333_333, 128, 48_000);
        assert!((load - 50.0).abs() < 0.5, "load = {load}");
    }

    // An empty histogram returns the all-zero default, every percentile
    // included, not only `count` and `max_us` as the older test above does.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn percentiles_of_empty_histogram_are_all_zero() {
        let p = Telemetry::new().percentiles();
        assert_eq!(p.count, 0);
        assert_eq!(p.p50_us, 0.0);
        assert_eq!(p.p95_us, 0.0);
        assert_eq!(p.p99_us, 0.0);
        assert_eq!(p.p999_us, 0.0);
        assert_eq!(p.max_us, 0.0);
    }

    // Two mutants in `percentiles` are equivalent: no test can kill them.
    // Removing `.max(1.0)` on the target changes nothing, because for
    // `total >= 1` and every fraction used (>= 0.5) `ceil(total * fraction) >= 1`
    // already. The fallback after the bucket loop (line 545) is unreachable:
    // the cumulative count reaches `total` at the last bucket and
    // `target <= total`, so the loop always returns before it. Killing them
    // would require violating the histogram invariant.
    // Reference distribution over four buckets; `p99` is the exact-ceiling
    // case (`cumulative == target`), the only case that kills `>=` -> `>`.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn percentiles_reference_distribution() {
        let telemetry = Telemetry::new();
        telemetry.record_cycle(0);
        for _ in 0..89 {
            telemetry.record_cycle(100_000);
        }
        for _ in 0..9 {
            telemetry.record_cycle(500_000);
        }
        telemetry.record_cycle(1_000_000);

        let p = telemetry.percentiles();
        assert_eq!(p.count, 100);
        assert_eq!(p.p50_us, 100.0);
        assert_eq!(p.p95_us, 500.0);
        assert_eq!(p.p99_us, 500.0);
        assert_eq!(p.p999_us, 1000.0);
        assert_eq!(p.max_us, 1000.0);
    }

    // A percentile is the lower bound of its bucket, not a rounded value.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn percentiles_floor_to_the_bucket_lower_bound() {
        let at_boundary = Telemetry::new();
        at_boundary.record_cycle(10_000);
        let p = at_boundary.percentiles();
        assert_eq!(p.p50_us, 10.0);
        assert_eq!(p.max_us, 10.0);

        let below_boundary = Telemetry::new();
        below_boundary.record_cycle(9_999);
        let p = below_boundary.percentiles();
        assert_eq!(p.p50_us, 0.0);
        assert_eq!(p.max_us, 9_999.0_f32 / 1000.0);
    }

    // `max_us` is the exact maximum, not the bucket lower bound.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn percentiles_max_is_exact_not_floored() {
        let telemetry = Telemetry::new();
        telemetry.record_cycle(10_005);
        telemetry.record_cycle(10_005);
        let p = telemetry.percentiles();
        assert_eq!(p.count, 2);
        assert_eq!(p.p50_us, 10.0);
        assert_eq!(p.max_us, 10_005.0_f32 / 1000.0);
    }

    // Nearest-rank with an odd total rounds the target up, never down.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn percentiles_nearest_rank_with_odd_total() {
        let telemetry = Telemetry::new();
        telemetry.record_cycle(0);
        telemetry.record_cycle(0);
        for _ in 0..3 {
            telemetry.record_cycle(100_000);
        }
        let p = telemetry.percentiles();
        assert_eq!(p.count, 5);
        assert_eq!(p.p50_us, 100.0);
        assert_eq!(p.p95_us, 100.0);
        assert_eq!(p.p99_us, 100.0);
        assert_eq!(p.p999_us, 100.0);
        assert_eq!(p.max_us, 100.0);
    }

    // Durations beyond the histogram range saturate in the last bucket,
    // and `record_cycle` clamps a u64 duration to u32::MAX.
    #[test]
    #[cfg_attr(
        miri,
        ignore = "no unsafe or concurrency: Miri cost of Telemetry::new() with no added value"
    )]
    fn percentiles_saturate_the_last_bucket() {
        let telemetry = Telemetry::new();
        telemetry.record_cycle(u32::MAX as u64);
        let p = telemetry.percentiles();
        assert_eq!(p.count, 1);
        assert_eq!(p.p50_us, 20_470.0);
        assert_eq!(p.max_us, (u32::MAX as f32) / 1000.0);

        let clamped = Telemetry::new();
        clamped.record_cycle(u64::MAX);
        assert_eq!(
            clamped.last_process_ns.load(Ordering::Relaxed),
            u32::MAX as u64
        );
        let p = clamped.percentiles();
        assert_eq!(p.p50_us, 20_470.0);
        assert_eq!(p.max_us, (u32::MAX as f32) / 1000.0);
    }

    // 48 frames at 48 kHz budget exactly 1_000_000 ns, so 500_000 ns per
    // block is exactly 50.0 %, through the return value and the accessor.
    #[test]
    fn load_meter_reports_exact_fifty_percent() {
        let mut meter = LoadMeter::new();
        assert_eq!(meter.update(0, 0, 48, 48_000), 0.0);
        let load = meter.update(10, 5_000_000, 48, 48_000);
        assert_eq!(load, 50.0);
        assert_eq!(meter.load(), 50.0);
    }

    // 100 % and 150 % with non-zero deltas; no clamping of over-budget load.
    #[test]
    fn load_meter_reports_hundred_and_one_hundred_fifty_percent() {
        let mut meter = LoadMeter::new();
        assert_eq!(meter.update(0, 0, 48, 48_000), 0.0);
        assert_eq!(meter.update(10, 5_000_000, 48, 48_000), 50.0);
        assert_eq!(meter.update(20, 15_000_000, 48, 48_000), 100.0);
        assert_eq!(meter.update(30, 30_000_000, 48, 48_000), 150.0);
    }

    // A zero period or rate returns the previous load and keeps the
    // snapshot, as the final update proves by resuming from (10, 5e6).
    #[test]
    fn load_meter_zero_config_returns_previous_load() {
        let mut meter = LoadMeter::new();
        assert_eq!(meter.update(0, 0, 48, 48_000), 0.0);
        assert_eq!(meter.update(10, 5_000_000, 48, 48_000), 50.0);
        assert_eq!(meter.update(11, 9_000_000, 0, 48_000), 50.0);
        assert_eq!(meter.update(12, 9_500_000, 48, 0), 50.0);
        let load = meter.update(13, 10_000_000, 48, 48_000);
        assert!((load - 166.666_67).abs() < 1e-3, "load = {load}");
    }

    // Every reset condition, each with counters that advance afterwards.
    // A reset returns 0.0, not the previous load, and memorises the snapshot.
    #[test]
    fn load_meter_resets_when_counters_or_config_go_backwards() {
        let mut meter = LoadMeter::new();
        assert_eq!(meter.update(0, 0, 48, 48_000), 0.0);
        assert_eq!(meter.update(10, 5_000_000, 48, 48_000), 50.0);

        // a) block counter went backwards.
        assert_eq!(meter.update(9, 5_000_000, 48, 48_000), 0.0);
        // b) the reset memorised (9, 5e6), so one block over 1e6 ns is 100 %.
        assert_eq!(meter.update(9, 5_000_000, 48, 48_000), 0.0);
        assert_eq!(meter.update(10, 6_000_000, 48, 48_000), 100.0);
        // c) total_ns went backwards.
        assert_eq!(meter.update(11, 5_999_999, 48, 48_000), 0.0);
        // d) period changed.
        assert_eq!(meter.update(12, 6_999_999, 96, 48_000), 0.0);
        // e) rate changed.
        assert_eq!(meter.update(13, 8_999_999, 96, 44_100), 0.0);
    }

    // Unchanged counters keep the previous load instead of recomputing.
    #[test]
    fn load_meter_keeps_load_when_counters_do_not_advance() {
        let mut meter = LoadMeter::new();
        assert_eq!(meter.update(0, 0, 48, 48_000), 0.0);
        assert_eq!(meter.update(10, 5_000_000, 48, 48_000), 50.0);
        let load = meter.update(10, 5_000_000, 48, 48_000);
        assert_eq!(load, 50.0);
        assert_eq!(meter.load(), 50.0);
    }

    // A new audio session must not mix its block times with the previous one.
    #[test]
    fn telemetry_reset_session_restarts_the_distribution() {
        let telemetry = Telemetry::new();
        for _ in 0..1_000 {
            telemetry.record_cycle(2_000_000);
        }
        telemetry.capture_xruns.store(3, Ordering::Relaxed);
        telemetry.discarded_frames.store(80, Ordering::Relaxed);

        telemetry.reset_session();

        for _ in 0..10 {
            telemetry.record_cycle(500_000);
        }
        let percentiles = telemetry.percentiles();
        assert_eq!(percentiles.count, 10);
        assert_eq!(percentiles.p50_us, 500.0);
        assert_eq!(percentiles.p99_us, 500.0);
        assert_eq!(percentiles.max_us, 500.0);
        assert_eq!(telemetry.blocks.load(Ordering::Relaxed), 10);
        assert_eq!(
            telemetry.process_total_ns.load(Ordering::Relaxed),
            5_000_000
        );
        assert_eq!(telemetry.capture_xruns.load(Ordering::Relaxed), 3);
        assert_eq!(telemetry.discarded_frames.load(Ordering::Relaxed), 80);
    }

    #[test]
    fn reset_session_clears_the_running_start() {
        let telemetry = Telemetry::new();
        telemetry.running_since_ns.store(12_345, Ordering::Relaxed);
        telemetry.blocks.store(99, Ordering::Relaxed);
        telemetry.reset_session();
        assert_eq!(telemetry.running_since_ns.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.blocks.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn record_running_start_publishes_the_instant() {
        let telemetry = Telemetry::new();
        telemetry.record_running_start(12_345);
        assert_eq!(telemetry.running_since_ns.load(Ordering::Relaxed), 12_345);
    }
}
