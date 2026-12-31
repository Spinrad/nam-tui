//! Process-wide shared state between the UI, audio thread and model loader.
//!
//! Everything the audio thread touches is lock-free.  Mutexes are confined to
//! not-real-time paths (UI, startup, loader logging, fatal error reporting).

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use crate::alsa::pcm::Transfer;
use crate::audio::cab::CabCommand;
use crate::audio::cab::CabConvolver;
use crate::audio::gate::{
    GateKind, GatePosition, GateSettings, MAX_ATTACK_MS, MAX_DEPTH_DB, MAX_FADE_MS, MAX_HOLD_MS,
    MAX_HYSTERESIS_DB, MAX_LOW_CUT_HZ, MAX_RATIO, MAX_RELEASE_MS, MAX_THRESHOLD_DB, MIN_ATTACK_MS,
    MIN_AUTO_MAX_MS, MIN_DEPTH_DB, MIN_FADE_MS, MIN_LOW_CUT_HZ, MIN_RATIO, MIN_RELEASE_MS,
    MIN_THRESHOLD_DB,
};
use crate::audio::output::LimiterKind;
use crate::audio::trace::TraceStateCell;
use crate::ipc::{AudioCommand, Consumer, Producer, SpscQueue};
use crate::nam::{
    LoadChoices, LoadOutcome, LoadRequest, LoadedNam, OutputMode, DEFAULT_INTERFACE_DBU,
    MAX_INTERFACE_DBU, MIN_INTERFACE_DBU,
};
use crate::rt::{CpuSleep, Hardening};
use crate::telemetry::Telemetry;
use crate::text::clean_text;
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub device: String,
    pub period: u32,
    pub buffer: u32,
    pub rate: u32,
    pub input_channel: u32,
    pub rt_priority: i32,
    pub no_rt: bool,
    pub rt_hardening: Hardening,
    pub cpu_sleep: CpuSleep,
    pub transfer: Transfer,
    pub rt_cpu: Option<usize>,
    pub initial_model: Option<PathBuf>,
}

pub struct Controls {
    input_db: AtomicU32,
    output_db: AtomicU32,
    quality: AtomicU32,
    bypass: AtomicBool,
    calibrate_input: AtomicBool,
    output_mode: AtomicU32,
    interface_dbu: AtomicU32,
    gate_enabled: AtomicBool,
    gate_kind: AtomicU8,
    gate_nam_threshold_db: AtomicU32,
    gate_threshold_db: AtomicU32,
    gate_after_amp: AtomicBool,
    gate_hysteresis_db: AtomicU32,
    gate_attack_ms: AtomicU32,
    gate_hold_ms: AtomicU32,
    gate_release_ms: AtomicU32,
    gate_release_auto: AtomicBool,
    gate_auto_max_ms: AtomicU32,
    gate_depth_db: AtomicU32,
    gate_low_cut_hz: AtomicU32,
    gate_expander_threshold_db: AtomicU32,
    gate_expander_ratio: AtomicU32,
    gate_eco_threshold_db: AtomicU32,
    gate_classic_threshold_db: AtomicU32,
    gate_classic_hysteresis_db: AtomicU32,
    gate_classic_hold_ms: AtomicU32,
    gate_classic_fade_ms: AtomicU32,
    gate_after_input: AtomicBool,
    /// Number of noise measurements asked for; the audio thread answers the last.
    noise_request: AtomicU32,
    activation_fast: AtomicBool,
    dc_filter: AtomicBool,
    limiter: AtomicU8,
    oversample: AtomicU8,
    layers: AtomicU8,
    linear_resampler: AtomicBool,
    warm_up: AtomicBool,
    quality_live: AtomicBool,
    adaptive_mode: AtomicU8,
    slim_override: AtomicU8,
    cab_enabled: AtomicBool,
}

impl Controls {
    pub fn new() -> Self {
        let gate = GateSettings::default();
        Self {
            input_db: AtomicU32::new(0.0f32.to_bits()),
            output_db: AtomicU32::new(0.0f32.to_bits()),
            quality: AtomicU32::new(1.0f32.to_bits()),
            bypass: AtomicBool::new(false),
            calibrate_input: AtomicBool::new(true),
            output_mode: AtomicU32::new(OutputMode::Normalized.to_u32()),
            interface_dbu: AtomicU32::new(DEFAULT_INTERFACE_DBU.to_bits()),
            gate_enabled: AtomicBool::new(gate.enabled),
            gate_kind: AtomicU8::new(gate.kind as u8),
            gate_nam_threshold_db: AtomicU32::new(gate.nam_threshold_db.to_bits()),
            gate_threshold_db: AtomicU32::new(gate.threshold_db.to_bits()),
            gate_after_amp: AtomicBool::new(gate.position == GatePosition::AfterAmp),
            gate_hysteresis_db: AtomicU32::new(gate.hysteresis_db.to_bits()),
            gate_attack_ms: AtomicU32::new(gate.attack_ms.to_bits()),
            gate_hold_ms: AtomicU32::new(gate.hold_ms),
            gate_release_ms: AtomicU32::new(gate.release_ms),
            gate_release_auto: AtomicBool::new(gate.release_auto),
            gate_auto_max_ms: AtomicU32::new(gate.auto_max_ms),
            gate_depth_db: AtomicU32::new(gate.depth_db.unwrap_or(f32::NEG_INFINITY).to_bits()),
            gate_low_cut_hz: AtomicU32::new(gate.low_cut_hz),
            gate_expander_threshold_db: AtomicU32::new(gate.expander_threshold_db.to_bits()),
            gate_expander_ratio: AtomicU32::new(gate.expander_ratio.to_bits()),
            gate_eco_threshold_db: AtomicU32::new(gate.eco_threshold_db.to_bits()),
            gate_classic_threshold_db: AtomicU32::new(gate.classic_threshold_db.to_bits()),
            gate_classic_hysteresis_db: AtomicU32::new(gate.classic_hysteresis_db.to_bits()),
            gate_classic_hold_ms: AtomicU32::new(gate.classic_hold_ms),
            gate_classic_fade_ms: AtomicU32::new(gate.classic_fade_ms),
            gate_after_input: AtomicBool::new(gate.after_input),
            noise_request: AtomicU32::new(0),
            activation_fast: AtomicBool::new(false),
            dc_filter: AtomicBool::new(false),
            limiter: AtomicU8::new(0),
            oversample: AtomicU8::new(0),
            layers: AtomicU8::new(0),
            linear_resampler: AtomicBool::new(false),
            warm_up: AtomicBool::new(true),
            quality_live: AtomicBool::new(false),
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
    /// infinity gives an exact zero gain without adding work to the loop.  Nothing
    /// restores it: the program ends with the search.  A normal session never
    /// calls this.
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
    pub fn output_mode(&self) -> OutputMode {
        OutputMode::from_u32(self.output_mode.load(Ordering::Relaxed))
    }

    pub fn set_output_mode(&self, mode: OutputMode) {
        self.output_mode.store(mode.to_u32(), Ordering::Relaxed);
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

    /// Every gate setting, as the audio thread reads them once per block.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate(&self) -> GateSettings {
        GateSettings {
            enabled: self.gate_enabled(),
            kind: self.gate_kind(),
            nam_threshold_db: self.gate_nam_threshold_db(),
            threshold_db: self.gate_threshold_db(),
            position: self.gate_position(),
            hysteresis_db: self.gate_hysteresis_db(),
            attack_ms: self.gate_attack_ms(),
            hold_ms: self.gate_hold_ms(),
            release_ms: self.gate_release_ms(),
            release_auto: self.gate_release_auto(),
            auto_max_ms: self.gate_auto_max_ms(),
            depth_db: self.gate_depth_db(),
            low_cut_hz: self.gate_low_cut_hz(),
            expander_threshold_db: self.gate_expander_threshold_db(),
            expander_ratio: self.gate_expander_ratio(),
            eco_threshold_db: self.gate_eco_threshold_db(),
            classic_threshold_db: self.gate_classic_threshold_db(),
            classic_hysteresis_db: self.gate_classic_hysteresis_db(),
            classic_hold_ms: self.gate_classic_hold_ms(),
            classic_fade_ms: self.gate_classic_fade_ms(),
            after_input: self.gate_after_input(),
        }
    }

    pub fn set_gate(&self, gate: &GateSettings) {
        self.set_gate_enabled(gate.enabled);
        self.set_gate_kind(gate.kind);
        self.set_gate_nam_threshold_db(gate.nam_threshold_db);
        self.set_gate_threshold_db(gate.threshold_db);
        self.set_gate_position(gate.position);
        self.set_gate_hysteresis_db(gate.hysteresis_db);
        self.set_gate_attack_ms(gate.attack_ms);
        self.set_gate_hold_ms(gate.hold_ms);
        self.set_gate_release_ms(gate.release_ms);
        self.set_gate_release_auto(gate.release_auto);
        self.set_gate_auto_max_ms(gate.auto_max_ms);
        self.set_gate_depth_db(gate.depth_db);
        self.set_gate_low_cut_hz(gate.low_cut_hz);
        self.set_gate_expander_threshold_db(gate.expander_threshold_db);
        self.set_gate_expander_ratio(gate.expander_ratio);
        self.set_gate_eco_threshold_db(gate.eco_threshold_db);
        self.set_gate_classic_threshold_db(gate.classic_threshold_db);
        self.set_gate_classic_hysteresis_db(gate.classic_hysteresis_db);
        self.set_gate_classic_hold_ms(gate.classic_hold_ms);
        self.set_gate_classic_fade_ms(gate.classic_fade_ms);
        self.set_gate_after_input(gate.after_input);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_enabled(&self) -> bool {
        self.gate_enabled.load(Ordering::Relaxed)
    }

    pub fn set_gate_enabled(&self, value: bool) {
        self.gate_enabled.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_kind(&self) -> GateKind {
        GateKind::from_u8(self.gate_kind.load(Ordering::Relaxed))
    }

    pub fn set_gate_kind(&self, kind: GateKind) {
        self.gate_kind.store(kind as u8, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_nam_threshold_db(&self) -> f32 {
        f32::from_bits(self.gate_nam_threshold_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_nam_threshold_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_nam_threshold_db.store(
                value.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_threshold_db(&self) -> f32 {
        f32::from_bits(self.gate_threshold_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_threshold_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_threshold_db.store(
                value.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_expander_threshold_db(&self) -> f32 {
        f32::from_bits(self.gate_expander_threshold_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_expander_threshold_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_expander_threshold_db.store(
                value.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_expander_ratio(&self) -> f32 {
        f32::from_bits(self.gate_expander_ratio.load(Ordering::Relaxed))
    }

    pub fn set_gate_expander_ratio(&self, value: f32) {
        if value.is_finite() {
            self.gate_expander_ratio.store(
                value.clamp(MIN_RATIO, MAX_RATIO).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_classic_threshold_db(&self) -> f32 {
        f32::from_bits(self.gate_classic_threshold_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_classic_threshold_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_classic_threshold_db.store(
                value.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_classic_hysteresis_db(&self) -> f32 {
        f32::from_bits(self.gate_classic_hysteresis_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_classic_hysteresis_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_classic_hysteresis_db.store(
                value.clamp(0.0, MAX_HYSTERESIS_DB).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_classic_hold_ms(&self) -> u32 {
        self.gate_classic_hold_ms.load(Ordering::Relaxed)
    }

    pub fn set_gate_classic_hold_ms(&self, value: u32) {
        self.gate_classic_hold_ms
            .store(value.min(MAX_HOLD_MS), Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_classic_fade_ms(&self) -> u32 {
        self.gate_classic_fade_ms.load(Ordering::Relaxed)
    }

    pub fn set_gate_classic_fade_ms(&self, value: u32) {
        self.gate_classic_fade_ms
            .store(value.clamp(MIN_FADE_MS, MAX_FADE_MS), Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_eco_threshold_db(&self) -> f32 {
        f32::from_bits(self.gate_eco_threshold_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_eco_threshold_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_eco_threshold_db.store(
                value.clamp(MIN_THRESHOLD_DB, MAX_THRESHOLD_DB).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_after_input(&self) -> bool {
        self.gate_after_input.load(Ordering::Relaxed)
    }

    pub fn set_gate_after_input(&self, value: bool) {
        self.gate_after_input.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_position(&self) -> GatePosition {
        if self.gate_after_amp.load(Ordering::Relaxed) {
            GatePosition::AfterAmp
        } else {
            GatePosition::BeforeAmp
        }
    }

    pub fn set_gate_position(&self, position: GatePosition) {
        self.gate_after_amp
            .store(position == GatePosition::AfterAmp, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_hysteresis_db(&self) -> f32 {
        f32::from_bits(self.gate_hysteresis_db.load(Ordering::Relaxed))
    }

    pub fn set_gate_hysteresis_db(&self, value: f32) {
        if value.is_finite() {
            self.gate_hysteresis_db.store(
                value.clamp(0.0, MAX_HYSTERESIS_DB).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_attack_ms(&self) -> f32 {
        f32::from_bits(self.gate_attack_ms.load(Ordering::Relaxed))
    }

    pub fn set_gate_attack_ms(&self, value: f32) {
        if value.is_finite() {
            self.gate_attack_ms.store(
                value.clamp(MIN_ATTACK_MS, MAX_ATTACK_MS).to_bits(),
                Ordering::Relaxed,
            );
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_hold_ms(&self) -> u32 {
        self.gate_hold_ms.load(Ordering::Relaxed)
    }

    pub fn set_gate_hold_ms(&self, value: u32) {
        self.gate_hold_ms
            .store(value.min(MAX_HOLD_MS), Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_release_ms(&self) -> u32 {
        self.gate_release_ms.load(Ordering::Relaxed)
    }

    pub fn set_gate_release_ms(&self, value: u32) {
        self.gate_release_ms.store(
            value.clamp(MIN_RELEASE_MS, MAX_RELEASE_MS),
            Ordering::Relaxed,
        );
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_release_auto(&self) -> bool {
        self.gate_release_auto.load(Ordering::Relaxed)
    }

    pub fn set_gate_release_auto(&self, value: bool) {
        self.gate_release_auto.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_auto_max_ms(&self) -> u32 {
        self.gate_auto_max_ms.load(Ordering::Relaxed)
    }

    pub fn set_gate_auto_max_ms(&self, value: u32) {
        self.gate_auto_max_ms.store(
            value.clamp(MIN_AUTO_MAX_MS, MAX_RELEASE_MS),
            Ordering::Relaxed,
        );
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn noise_request(&self) -> u32 {
        self.noise_request.load(Ordering::Relaxed)
    }

    /// Asks the audio thread to measure the noise; returns the request, that
    /// its answer in the telemetry carries.
    pub fn request_noise(&self) -> u32 {
        self.noise_request
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1)
    }

    /// `None` is silence, stored as a depth without end.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_depth_db(&self) -> Option<f32> {
        let depth = f32::from_bits(self.gate_depth_db.load(Ordering::Relaxed));
        depth.is_finite().then_some(depth)
    }

    pub fn set_gate_depth_db(&self, value: Option<f32>) {
        let depth = match value {
            Some(depth) if depth.is_nan() => return,
            Some(depth) => depth.clamp(MIN_DEPTH_DB, MAX_DEPTH_DB),
            None => f32::NEG_INFINITY,
        };
        self.gate_depth_db.store(depth.to_bits(), Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn gate_low_cut_hz(&self) -> u32 {
        self.gate_low_cut_hz.load(Ordering::Relaxed)
    }

    pub fn set_gate_low_cut_hz(&self, value: u32) {
        self.gate_low_cut_hz.store(
            match value {
                0 => 0,
                hz => hz.clamp(MIN_LOW_CUT_HZ, MAX_LOW_CUT_HZ),
            },
            Ordering::Relaxed,
        );
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn activation_fast(&self) -> bool {
        self.activation_fast.load(Ordering::Relaxed)
    }

    pub fn set_activation_fast(&self, value: bool) {
        self.activation_fast.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn dc_filter(&self) -> bool {
        self.dc_filter.load(Ordering::Relaxed)
    }

    pub fn set_dc_filter(&self, value: bool) {
        self.dc_filter.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn limiter(&self) -> LimiterKind {
        LimiterKind::from_u8(self.limiter.load(Ordering::Relaxed))
    }

    pub fn set_limiter(&self, kind: LimiterKind) {
        self.limiter.store(kind as u8, Ordering::Relaxed);
    }

    /// 0 = off, 1 = 2x, 2 = 4x.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn oversample(&self) -> u8 {
        self.oversample.load(Ordering::Relaxed).min(2)
    }

    pub fn set_layers(&self, value: u8) {
        self.layers.store(value, Ordering::Relaxed);
    }

    /// How many layers of the model play, 0 being all of them.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn layers(&self) -> u8 {
        self.layers.load(Ordering::Relaxed)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn linear_resampler(&self) -> bool {
        self.linear_resampler.load(Ordering::Relaxed)
    }

    pub fn set_linear_resampler(&self, value: bool) {
        self.linear_resampler.store(value, Ordering::Relaxed);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn warm_up(&self) -> bool {
        self.warm_up.load(Ordering::Relaxed)
    }

    pub fn set_warm_up(&self, value: bool) {
        self.warm_up.store(value, Ordering::Relaxed);
    }

    /// Whether the quality changes while the model plays, without a load.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn quality_live(&self) -> bool {
        self.quality_live.load(Ordering::Relaxed)
    }

    pub fn set_quality_live(&self, value: bool) {
        self.quality_live.store(value, Ordering::Relaxed);
    }

    /// What the next load is asked for, beside the sound.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn load_choices(&self) -> LoadChoices {
        LoadChoices {
            linear_resampler: self.linear_resampler(),
            warm_up: self.warm_up(),
            live_quality: self.quality_live(),
        }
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

const LOG_LINES: usize = 64;
/// About fifteen come with each model at `debug`.
const LOG_LINES_WITH_THE_ENGINE: usize = 512;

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
    pub cab_retired: Producer<Box<CabConvolver>, 4>,
}

pub struct LoaderQueues {
    pub model_requests: Consumer<LoadRequest, 8>,
    pub model_outcomes: Producer<LoadOutcome, 4>,
    pub model_retired: Consumer<Box<LoadedNam>, 8>,
    pub cab_retired: Consumer<Box<CabConvolver>, 4>,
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
    /// The models measured so far, for [`OutputMode::Measured`].
    pub measured_loudness: crate::nam::loudness::Measured,
    /// CPUs reserved for UI and loader when RT hardening selected a dedicated core.
    pub housekeeping_cpus: Mutex<Vec<usize>>,
    /// Device actually opened by the current audio session.
    pub active_device: Mutex<String>,
    /// The configuration of that session.
    pub active_config: Mutex<Option<EngineConfig>>,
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
            measured_loudness: crate::nam::loudness::Measured::default(),
            housekeeping_cpus: Mutex::new(Vec::new()),
            active_device: Mutex::new(String::new()),
            active_config: Mutex::new(None),
            rollback: AtomicBool::new(false),
            shutdown: AtomicBool::new(false),
            logs: Mutex::new(LogRing::new(LOG_LINES)),
            trace_state: Arc::new(TraceStateCell::new()),
            fatal: Mutex::new(None),
        }
    }

    /// Keeps more lines, so that those of the engine do not push ours out.
    pub fn make_room_for_the_engine_log(&self) {
        lock(&self.logs).capacity = LOG_LINES_WITH_THE_ENGINE;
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
        controls.set_gate(&GateSettings {
            enabled: true,
            kind: GateKind::NamTui,
            nam_threshold_db: -200.0,
            threshold_db: -200.0,
            position: GatePosition::AfterAmp,
            hysteresis_db: -1.0,
            attack_ms: 0.0,
            hold_ms: 0,
            release_ms: 0,
            release_auto: false,
            auto_max_ms: 0,
            depth_db: Some(-200.0),
            low_cut_hz: 1,
            expander_threshold_db: -200.0,
            expander_ratio: 0.0,
            eco_threshold_db: -200.0,
            classic_threshold_db: -200.0,
            classic_hysteresis_db: -1.0,
            classic_hold_ms: 0,
            classic_fade_ms: 0,
            after_input: true,
        });
        let lowest = GateSettings {
            enabled: true,
            kind: GateKind::NamTui,
            nam_threshold_db: -100.0,
            threshold_db: -100.0,
            position: GatePosition::AfterAmp,
            hysteresis_db: 0.0,
            attack_ms: 0.1,
            hold_ms: 0,
            release_ms: 1,
            release_auto: false,
            auto_max_ms: 50,
            depth_db: Some(-80.0),
            low_cut_hz: 40,
            expander_threshold_db: -100.0,
            expander_ratio: 1.5,
            eco_threshold_db: -100.0,
            classic_threshold_db: -100.0,
            classic_hysteresis_db: 0.0,
            classic_hold_ms: 0,
            classic_fade_ms: 1,
            after_input: true,
        };
        assert_eq!(controls.gate(), lowest);
        controls.set_gate_nam_threshold_db(f32::NAN);
        controls.set_gate_threshold_db(f32::NAN);
        controls.set_gate_expander_threshold_db(f32::NAN);
        controls.set_gate_expander_ratio(f32::NAN);
        controls.set_gate_eco_threshold_db(f32::NAN);
        controls.set_gate_classic_threshold_db(f32::NAN);
        controls.set_gate_classic_hysteresis_db(f32::NAN);
        controls.set_gate_hysteresis_db(f32::NAN);
        controls.set_gate_attack_ms(f32::NAN);
        controls.set_gate_depth_db(Some(f32::NAN));
        assert_eq!(controls.gate(), lowest);
        controls.set_gate(&GateSettings {
            enabled: false,
            kind: GateKind::NamRs,
            nam_threshold_db: 20.0,
            threshold_db: 20.0,
            position: GatePosition::BeforeAmp,
            hysteresis_db: 99.0,
            attack_ms: 9_999.0,
            hold_ms: 9_999,
            release_ms: 9_999,
            release_auto: true,
            auto_max_ms: 9_999,
            depth_db: Some(0.0),
            low_cut_hz: 9_999,
            expander_threshold_db: 20.0,
            expander_ratio: 99.0,
            eco_threshold_db: 20.0,
            classic_threshold_db: 20.0,
            classic_hysteresis_db: 90.0,
            classic_hold_ms: 9_000,
            classic_fade_ms: 9_000,
            after_input: false,
        });
        assert_eq!(
            controls.gate(),
            GateSettings {
                enabled: false,
                kind: GateKind::NamRs,
                nam_threshold_db: 0.0,
                threshold_db: 0.0,
                position: GatePosition::BeforeAmp,
                hysteresis_db: 40.0,
                attack_ms: 500.0,
                hold_ms: 500,
                release_ms: 1_000,
                release_auto: true,
                auto_max_ms: 1_000,
                depth_db: Some(-6.0),
                low_cut_hz: 200,
                expander_threshold_db: 0.0,
                expander_ratio: 20.0,
                eco_threshold_db: 0.0,
                classic_threshold_db: 0.0,
                classic_hysteresis_db: 40.0,
                classic_hold_ms: 500,
                classic_fade_ms: 500,
                after_input: false,
            }
        );
        controls.set_gate_depth_db(None);
        controls.set_gate_low_cut_hz(0);
        assert_eq!(controls.gate_depth_db(), None);
        assert_eq!(controls.gate_low_cut_hz(), 0);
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
        assert_eq!(controls.output_mode(), OutputMode::Normalized);
        controls.set_calibrate_input(false);
        assert!(!controls.calibrate_input());
        assert_eq!(controls.output_mode(), OutputMode::Normalized);
        controls.set_output_mode(OutputMode::Raw);
        assert_eq!(controls.output_mode(), OutputMode::Raw);
        controls.set_calibrate_input(true);
        assert!(controls.calibrate_input());
        assert_eq!(controls.output_mode(), OutputMode::Raw);
    }

    #[test]
    fn a_load_carries_each_choice() {
        let controls = Controls::new();
        let choices = |linear_resampler, warm_up, live_quality| LoadChoices {
            linear_resampler,
            warm_up,
            live_quality,
        };
        assert_eq!(controls.load_choices(), choices(false, true, false));
        controls.set_linear_resampler(true);
        assert_eq!(controls.load_choices(), choices(true, true, false));
        controls.set_warm_up(false);
        assert_eq!(controls.load_choices(), choices(true, false, false));
        controls.set_quality_live(true);
        assert_eq!(controls.load_choices(), choices(true, false, true));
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
        drop(logs);

        engine.make_room_for_the_engine_log();
        for index in 65..600 {
            engine.log(format!("message {index}"));
        }
        let logs = lock(&engine.logs);
        assert_eq!(logs.entries.len(), 512);
        assert_eq!(logs.entries.front().map(String::as_str), Some("message 88"));
    }
}
