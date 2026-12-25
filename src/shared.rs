//! Process-wide shared state between the UI, audio thread and model loader.
//!
//! Everything the audio thread touches is lock-free.  Mutexes are confined to
//! not-real-time paths (UI, startup, loader logging, fatal error reporting).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use crate::audio::cab::CabCommand;
use crate::audio::trace::TraceStateCell;
use crate::ipc::{AudioCommand, Consumer, Producer, SpscQueue};
use crate::nam::{
    LoadOutcome, LoadRequest, LoadedNam, DEFAULT_INTERFACE_DBU, MAX_INTERFACE_DBU,
    MIN_INTERFACE_DBU,
};
use crate::telemetry::Telemetry;
use crate::text::clean_text;
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub device: String,
    pub period: u32,
    pub buffer: u32,
    pub rate: u32,
    pub input_channel: u32,
    pub rt_priority: i32,
    pub no_rt: bool,
    pub rt_hardening: bool,
    pub rt_cpu: Option<usize>,
    pub initial_model: Option<PathBuf>,
}

pub struct Controls {
    input_db: AtomicU32,
    output_db: AtomicU32,
    quality: AtomicU32,
    bypass: AtomicBool,
    calibrate_input: AtomicBool,
    normalise_output: AtomicBool,
    interface_dbu: AtomicU32,
    gate_enabled: AtomicBool,
    gate_threshold_db: AtomicU32,
    gate_hysteresis_db: AtomicU32,
    gate_hold_ms: AtomicU32,
    gate_release_ms: AtomicU32,
    activation_fast: AtomicBool,
    oversample: AtomicU8,
    adaptive_mode: AtomicU8,
    slim_override: AtomicU8,
    cab_enabled: AtomicBool,
}

impl Controls {
    pub fn new() -> Self {
        Self {
            input_db: AtomicU32::new(0.0f32.to_bits()),
            output_db: AtomicU32::new(0.0f32.to_bits()),
            quality: AtomicU32::new(1.0f32.to_bits()),
            bypass: AtomicBool::new(false),
            calibrate_input: AtomicBool::new(true),
            normalise_output: AtomicBool::new(true),
            interface_dbu: AtomicU32::new(DEFAULT_INTERFACE_DBU.to_bits()),
            gate_enabled: AtomicBool::new(false),
            gate_threshold_db: AtomicU32::new((-60.0f32).to_bits()),
            gate_hysteresis_db: AtomicU32::new(10.0f32.to_bits()),
            gate_hold_ms: AtomicU32::new(100),
            gate_release_ms: AtomicU32::new(30),
            activation_fast: AtomicBool::new(false),
            oversample: AtomicU8::new(0),
            adaptive_mode: AtomicU8::new(0),
            slim_override: AtomicU8::new(0),
            cab_enabled: AtomicBool::new(false),
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn input_db(&self) -> f32 {
        f32::from_bits(self.input_db.load(Ordering::Relaxed))
    }

    pub fn set_input_db(&self, value: f32) {
        if value.is_finite() {
            self.input_db
                .store(value.clamp(-20.0, 20.0).to_bits(), Ordering::Relaxed);
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn output_db(&self) -> f32 {
        f32::from_bits(self.output_db.load(Ordering::Relaxed))
    }

    pub fn set_output_db(&self, value: f32) {
        if value.is_finite() {
            self.output_db
                .store(value.clamp(-20.0, 20.0).to_bits(), Ordering::Relaxed);
        }
    }

    /// Silences the output for the period search.
    ///
    /// The audio path already multiplies every block by `db_to_linear` of this
    /// value, and a non-finite target counts as settled there, so negative
    /// infinity gives an exact zero gain without adding work to the loop.  The
    /// search restores a finite value by rewriting the settings from disk; a
    /// normal session never calls this.
    pub fn set_output_muted(&self) {
        self.output_db
            .store(f32::NEG_INFINITY.to_bits(), Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn quality(&self) -> f32 {
        f32::from_bits(self.quality.load(Ordering::Relaxed))
    }

    pub fn set_quality(&self, value: f32) {
        if value.is_finite() {
            self.quality
                .store(value.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn bypass(&self) -> bool {
        self.bypass.load(Ordering::Relaxed)
    }

    pub fn set_bypass(&self, value: bool) {
        self.bypass.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn calibrate_input(&self) -> bool {
        self.calibrate_input.load(Ordering::Relaxed)
    }

    pub fn set_calibrate_input(&self, value: bool) {
        self.calibrate_input.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn normalise_output(&self) -> bool {
        self.normalise_output.load(Ordering::Relaxed)
    }

    pub fn set_normalise_output(&self, value: bool) {
        self.normalise_output.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn interface_dbu(&self) -> f32 {
        f32::from_bits(self.interface_dbu.load(Ordering::Relaxed))
    }

    pub fn set_interface_dbu(&self, value: f32) {
        if value.is_finite() {
            self.interface_dbu.store(
                value.clamp(MIN_INTERFACE_DBU, MAX_INTERFACE_DBU).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_enabled(&self) -> bool {
        self.gate_enabled.load(Ordering::Relaxed)
    }

    pub fn set_gate_enabled(&self, value: bool) {
        self.gate_enabled.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_threshold_db(&self) -> f32 {
        f32::from_bits(self.gate_threshold_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_threshold_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_threshold_db
                .store(value.clamp(-80.0, -20.0).to_bits(), Ordering::Relaxed);
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_hysteresis_db(&self) -> f32 {
        f32::from_bits(self.gate_hysteresis_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_hysteresis_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_hysteresis_db
                .store(value.clamp(0.0, 40.0).to_bits(), Ordering::Relaxed);
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_hold_ms(&self) -> u32 {
        self.gate_hold_ms.load(Ordering::Relaxed)
    }

    pub fn set_gate_hold_ms(&self, value: u32) {
        self.gate_hold_ms.store(value.min(500), Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_release_ms(&self) -> u32 {
        self.gate_release_ms.load(Ordering::Relaxed)
    }

    pub fn set_gate_release_ms(&self, value: u32) {
        self.gate_release_ms
            .store(value.clamp(1, 200), Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn activation_fast(&self) -> bool {
        self.activation_fast.load(Ordering::Relaxed)
    }

    pub fn set_activation_fast(&self, value: bool) {
        self.activation_fast.store(value, Ordering::Relaxed);
    }

    /// 0 = off, 1 = 2x, 2 = 4x.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn oversample(&self) -> u8 {
        self.oversample.load(Ordering::Relaxed).min(2)
    }

    pub fn set_oversample(&self, value: u8) {
        self.oversample.store(value.min(2), Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn adaptive_mode(&self) -> AdaptiveComputeMode {
        AdaptiveComputeMode::from_f32(self.adaptive_mode.load(Ordering::Relaxed) as f32)
    }

    pub fn set_adaptive_mode(&self, value: AdaptiveComputeMode) {
        self.adaptive_mode
            .store(value.to_f32() as u8, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn slim_override(&self) -> SlimOverride {
        match self.slim_override.load(Ordering::Relaxed) {
            1 => SlimOverride::ForceFull,
            2 => SlimOverride::ForceLite,
            _ => SlimOverride::Auto,
        }
    }

    pub fn set_slim_override(&self, value: SlimOverride) {
        self.slim_override.store(value as u8, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn cab_enabled(&self) -> bool {
        self.cab_enabled.load(Ordering::Relaxed)
    }

    pub fn set_cab_enabled(&self, value: bool) {
        self.cab_enabled.store(value, Ordering::Relaxed);
    }
}

impl Default for Controls {
    fn default() -> Self {
        Self::new()
    }
}

pub struct LogRing {
    entries: VecDeque<String>,
    capacity: usize,
}

impl LogRing {
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    pub fn push(&mut self, message: String) {
        // A log line can carry terminal escape sequences, control characters
        // or bidi overrides from device or model text.  Run the shared cleaner
        // once, here, off the audio thread; messages with nothing to remove
        // keep their exact spacing.
        let message = if crate::text::needs_cleaning(&message) {
            clean_text(&message, usize::MAX)
        } else {
            message.trim().replace('\n', " ")
        };
        if message.is_empty() {
            return;
        }
        if self.entries.len() == self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(message);
    }

    pub fn last(&self) -> Option<&str> {
        self.entries.back().map(String::as_str)
    }

    /// A snapshot in session order, oldest first.
    pub fn messages(&self) -> Vec<String> {
        self.entries.iter().cloned().collect()
    }
}

pub struct UiQueues {
    pub commands: Producer<AudioCommand, 32>,
    pub cab_requests: Producer<CabCommand, 2>,
}

pub struct AudioQueues {
    pub commands: Consumer<AudioCommand, 32>,
    pub cab_requests: Consumer<CabCommand, 2>,
    pub model_requests: Producer<LoadRequest, 8>,
    pub model_outcomes: Consumer<LoadOutcome, 4>,
    pub model_retired: Producer<Box<LoadedNam>, 8>,
    pub cab_retired: Producer<Box<CabSimAdapter>, 4>,
}

pub struct LoaderQueues {
    pub model_requests: Consumer<LoadRequest, 8>,
    pub model_outcomes: Producer<LoadOutcome, 4>,
    pub model_retired: Consumer<Box<LoadedNam>, 8>,
    pub cab_retired: Consumer<Box<CabSimAdapter>, 4>,
}

pub fn split_queues() -> (UiQueues, AudioQueues, LoaderQueues) {
    let (commands_tx, commands_rx) = SpscQueue::new().split();
    let (cab_requests_tx, cab_requests_rx) = SpscQueue::new().split();
    let (model_requests_tx, model_requests_rx) = SpscQueue::new().split();
    let (model_outcomes_tx, model_outcomes_rx) = SpscQueue::new().split();
    let (model_retired_tx, model_retired_rx) = SpscQueue::new().split();
    let (cab_retired_tx, cab_retired_rx) = SpscQueue::new().split();
    (
        UiQueues {
            commands: commands_tx,
            cab_requests: cab_requests_tx,
        },
        AudioQueues {
            commands: commands_rx,
            cab_requests: cab_requests_rx,
            model_requests: model_requests_tx,
            model_outcomes: model_outcomes_rx,
            model_retired: model_retired_tx,
            cab_retired: cab_retired_tx,
        },
        LoaderQueues {
            model_requests: model_requests_rx,
            model_outcomes: model_outcomes_tx,
            model_retired: model_retired_rx,
            cab_retired: cab_retired_rx,
        },
    )
}

pub struct EngineShared {
    pub controls: Controls,
    pub telemetry: Telemetry,
    pub loader_running: std::sync::atomic::AtomicBool,
    pub loader_alive: std::sync::atomic::AtomicBool,
    /// Set by the UI before sending `AudioCommand::Reconfigure`; consumed
    /// between audio sessions by the engine thread.
    pub pending_config: Mutex<Option<EngineConfig>>,
    /// Model that must be loaded when an audio session starts (or restarts).
    pub desired_model: Mutex<Option<PathBuf>>,
    /// CPUs reserved for UI and loader when RT hardening selected a dedicated core.
    pub housekeeping_cpus: Mutex<Vec<usize>>,
    /// Device actually opened by the current audio session.
    pub active_device: Mutex<String>,
    /// Set by the engine when a rejected reconfiguration fell back to the
    /// previous session; the UI consumes it to resynchronise its drafts.
    pub rollback: AtomicBool,
    /// Set by the UI/main thread when the session must stop even if the
    /// command producer is gone.
    pub shutdown: AtomicBool,
    pub logs: Mutex<LogRing>,
    /// Trace state published by the `RingTrace` of a `--trace` session.
    pub trace_state: Arc<TraceStateCell>,
    fatal: Mutex<Option<String>>,
}

impl EngineShared {
    pub fn new() -> Self {
        crate::audio::rate_check::init_clock();
        Self {
            controls: Controls::new(),
            telemetry: Telemetry::new(),
            loader_running: std::sync::atomic::AtomicBool::new(false),
            loader_alive: std::sync::atomic::AtomicBool::new(false),
            pending_config: Mutex::new(None),
            desired_model: Mutex::new(None),
            housekeeping_cpus: Mutex::new(Vec::new()),
            active_device: Mutex::new(String::new()),
            rollback: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            logs: Mutex::new(LogRing::new(64)),
            trace_state: Arc::new(TraceStateCell::new()),
            fatal: Mutex::new(None),
        }
    }

    pub fn log(&self, message: impl Into<String>) {
        let mut logs = lock(&self.logs);
        logs.push(message.into());
    }

    pub fn last_log(&self) -> Option<String> {
        let logs = lock(&self.logs);
        logs.last().map(ToOwned::to_owned)
    }

    pub fn set_fatal(&self, message: impl Into<String>) {
        let message = message.into();
        self.log(message.clone());
        *lock(&self.fatal) = Some(message);
    }

    pub fn fatal(&self) -> Option<String> {
        lock(&self.fatal).clone()
    }
}

impl Default for EngineShared {
    fn default() -> Self {
        Self::new()
    }
}

/// Locks a mutex without letting a poisoned lock take down the UI or engine.
pub fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn advanced_controls_clamp() {
        let controls = Controls::new();
        assert!(!controls.gate_enabled());
        controls.set_gate_threshold_db(-200.0);
        assert_eq!(controls.gate_threshold_db(), -80.0);
        controls.set_gate_threshold_db(20.0);
        assert_eq!(controls.gate_threshold_db(), -20.0);
        controls.set_gate_hysteresis_db(99.0);
        assert_eq!(controls.gate_hysteresis_db(), 40.0);
        controls.set_gate_hold_ms(9999);
        assert_eq!(controls.gate_hold_ms(), 500);
        controls.set_gate_release_ms(0);
        assert_eq!(controls.gate_release_ms(), 1);
        controls.set_activation_fast(true);
        assert!(controls.activation_fast());
        controls.set_oversample(9);
        assert_eq!(controls.oversample(), 2);
    }

    #[test]
    fn controls_clamp_and_ignore_non_finite() {
        let controls = Controls::new();
        assert_eq!(controls.input_db(), 0.0);
        controls.set_input_db(100.0);
        assert_eq!(controls.input_db(), 20.0);
        controls.set_input_db(f32::NAN);
        assert_eq!(controls.input_db(), 20.0);
        controls.set_quality(-1.0);
        assert_eq!(controls.quality(), 0.0);
        controls.set_bypass(true);
        assert!(controls.bypass());
    }

    #[test]
    fn model_gain_controls_default_on_and_toggle_independently() {
        let controls = Controls::new();
        assert!(controls.calibrate_input());
        assert!(controls.normalise_output());
        controls.set_calibrate_input(false);
        assert!(!controls.calibrate_input());
        assert!(controls.normalise_output());
        controls.set_normalise_output(false);
        assert!(!controls.normalise_output());
        controls.set_calibrate_input(true);
        assert!(controls.calibrate_input());
        assert!(!controls.normalise_output());
    }

    #[test]
    fn output_can_be_muted_without_changing_the_audio_path() {
        let controls = Controls::new();
        controls.set_output_db(3.0);
        controls.set_output_muted();
        assert_eq!(controls.output_db(), f32::NEG_INFINITY);
        controls.set_output_db(2.0);
        assert_eq!(controls.output_db(), 2.0);
    }

    #[test]
    fn log_ring_is_bounded() {
        let mut ring = LogRing::new(2);
        ring.push("one".to_string());
        ring.push("two".to_string());
        ring.push("three".to_string());
        assert_eq!(ring.last(), Some("three"));
    }

    #[test]
    fn fatal_message_is_read_back_whole() {
        let engine = EngineShared::new();
        assert!(engine.fatal().is_none());

        engine.set_fatal("engine failure: device gone");
        assert_eq!(
            engine.fatal().as_deref(),
            Some("engine failure: device gone")
        );
        assert_eq!(
            engine.last_log().as_deref(),
            Some("engine failure: device gone")
        );
    }

    #[test]
    fn log_last_log_keeps_the_latest_message_and_order() {
        let engine = EngineShared::new();
        engine.log("first");
        engine.log("second");
        engine.log("third");
        assert_eq!(engine.last_log().as_deref(), Some("third"));

        let logs = lock(&engine.logs);
        let messages = logs.entries.iter().map(String::as_str).collect::<Vec<_>>();
        assert_eq!(messages, vec!["first", "second", "third"]);
    }

    #[test]
    fn log_ring_holds_sixty_four_messages_and_evicts_the_oldest() {
        let engine = EngineShared::new();
        for index in 0..64 {
            engine.log(format!("message {index}"));
        }
        assert_eq!(engine.last_log().as_deref(), Some("message 63"));

        engine.log("message 64");
        let logs = lock(&engine.logs);
        assert_eq!(logs.entries.len(), 64);
        assert_eq!(logs.entries.front().map(String::as_str), Some("message 1"));
        assert_eq!(logs.entries.back().map(String::as_str), Some("message 64"));
        assert!(!logs
            .entries
            .iter()
            .any(|message| message.as_str() == "message 0"));
    }
}
