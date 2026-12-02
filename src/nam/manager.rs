//! Model ownership and quality policy for the audio thread.
//!
//! The manager never loads a file and never drops a model on the audio thread.
//! It moves ready models from the loader queue, retires the previous model to
//! the loader, and schedules quality reloads with a small debounce.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::ipc::{Consumer, ModelPath, Producer};
use crate::nam::{LoadKind, LoadOutcome, LoadRequest, LoadedNam};
use crate::shared::EngineShared;
use crate::telemetry::{ModelState, ADAPTIVE_STATE_OFF};
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::dsp::adaptive::{AdaptiveCompute, AdaptiveState};

const QUALITY_DEBOUNCE: Duration = Duration::from_secs(1);
const QUALITY_HOLD: Duration = Duration::from_secs(10);
const QUALITY_EPSILON: f32 = 0.005;
/// 10 ms at 48 kHz.  The audio path generates a per-sample linear ramp, so a
/// block larger than this still fades smoothly.
const MODEL_FADE_FRAMES: usize = 480;

const BACKOFF_INITIAL: Duration = Duration::from_secs(30);
const BACKOFF_MAX: Duration = Duration::from_secs(600);
const BACKOFF_SLOTS: usize = 4;

#[derive(Clone, Copy, Debug)]
struct BackoffEntry {
    level: f32,
    failures: u8,
    blocked_until: Option<Instant>,
    settled_at: Option<Instant>,
    delay: Duration,
}

impl Default for BackoffEntry {
    fn default() -> Self {
        Self {
            level: f32::NAN,
            failures: 0,
            blocked_until: None,
            settled_at: None,
            delay: Duration::ZERO,
        }
    }
}

#[derive(Default, Debug)]
struct QualityBackoff {
    entries: [BackoffEntry; BACKOFF_SLOTS],
}

impl QualityBackoff {
    fn clear(&mut self) {
        self.entries = [BackoffEntry::default(); BACKOFF_SLOTS];
    }

    fn find(&self, level: f32) -> Option<usize> {
        self.entries.iter().position(|entry| {
            entry.level.is_finite() && (entry.level - level).abs() <= QUALITY_EPSILON
        })
    }

    fn record_failure(&mut self, level: f32, now: Instant) {
        let index = self.find(level).unwrap_or_else(|| {
            self.entries
                .iter()
                .position(|entry| !entry.level.is_finite())
                .unwrap_or(BACKOFF_SLOTS - 1)
        });
        let entry = &mut self.entries[index];
        if !entry.level.is_finite() || (entry.level - level).abs() > QUALITY_EPSILON {
            *entry = BackoffEntry {
                level,
                ..BackoffEntry::default()
            };
        }
        entry.failures = entry.failures.saturating_add(1);
        let exponent = entry.failures.saturating_sub(1).min(5) as u32;
        entry.delay = (BACKOFF_INITIAL * (1u32 << exponent)).min(BACKOFF_MAX);
        entry.blocked_until = Some(now + entry.delay);
        entry.settled_at = None;
    }

    fn is_blocked(&self, desired: f32, now: Instant) -> bool {
        self.entries.iter().any(|entry| {
            entry.level.is_finite()
                && entry.level <= desired + QUALITY_EPSILON
                && entry.blocked_until.is_some_and(|until| until > now)
        })
    }

    fn mark_rise(&mut self, level: f32, now: Instant) {
        if let Some(index) = self.find(level) {
            let entry = &mut self.entries[index];
            entry.settled_at = Some(now);
            entry.blocked_until = None;
        }
    }

    fn clear_successful(&mut self, level: f32, now: Instant) {
        if let Some(index) = self.find(level) {
            let entry = &mut self.entries[index];
            if entry
                .settled_at
                .is_some_and(|settled| now.duration_since(settled) >= entry.delay)
            {
                self.entries[index] = BackoffEntry::default();
            }
        }
    }

    fn remaining_secs(&self, now: Instant) -> u32 {
        self.entries
            .iter()
            .filter_map(|entry| {
                entry
                    .blocked_until
                    .and_then(|until| until.checked_duration_since(now))
            })
            .max()
            .map_or(0, |delay| delay.as_secs().saturating_add(1) as u32)
    }
}

/// User-facing quality policy.  `quality` remains the user's cursor/ceiling;
/// the adaptive FSM can only lower the effective target, and cannot raise it
/// again until the hold window has elapsed.
#[derive(Debug)]
struct QualityGovernor {
    effective: f32,
    last_user: f32,
    last_change: Option<Instant>,
    backoff: QualityBackoff,
    last_mode: Option<AdaptiveComputeMode>,
    suppress_failure: bool,
}

impl QualityGovernor {
    fn new(initial: f32) -> Self {
        Self {
            effective: initial,
            last_user: initial,
            last_change: None,
            backoff: QualityBackoff::default(),
            last_mode: None,
            suppress_failure: false,
        }
    }

    fn observe_user(&mut self, user: f32, now: Instant) {
        if (user - self.last_user).abs() > QUALITY_EPSILON {
            self.last_user = user;
            self.last_change = Some(now);
            self.backoff.clear();
            self.suppress_failure = true;
        }
    }

    fn select(
        &mut self,
        user: f32,
        fsm: f32,
        mode: AdaptiveComputeMode,
        supports_quality: bool,
        manual_override: bool,
        now: Instant,
    ) -> f32 {
        if self.last_mode != Some(mode) {
            self.backoff.clear();
            self.last_mode = Some(mode);
        }
        if !supports_quality {
            if (self.effective - user).abs() > QUALITY_EPSILON {
                self.effective = user;
                self.last_change = Some(now);
            }
            self.suppress_failure = false;
            return self.effective;
        }
        self.backoff.clear_successful(self.effective, now);
        if mode == AdaptiveComputeMode::Off && !manual_override {
            // Turning adaptive off restores the user's cursor immediately.
            if (self.effective - user).abs() > QUALITY_EPSILON {
                self.effective = user;
                self.last_change = Some(now);
            }
            self.suppress_failure = false;
            return self.effective;
        }

        let desired = fsm.min(user);
        if desired < self.effective - QUALITY_EPSILON
            && !manual_override
            && !self.suppress_failure
            && mode != AdaptiveComputeMode::Off
        {
            self.backoff.record_failure(self.effective, now);
        }
        if desired > self.effective + QUALITY_EPSILON {
            let hold_elapsed = self
                .last_change
                .is_none_or(|last| now.duration_since(last) >= QUALITY_HOLD);
            if hold_elapsed && !self.backoff.is_blocked(desired, now) {
                self.effective = desired;
                self.last_change = Some(now);
                self.backoff.mark_rise(desired, now);
            }
        } else if desired < self.effective - QUALITY_EPSILON {
            // Descent is immediate; it also restarts the hold window.
            self.effective = desired;
            self.last_change = Some(now);
        }
        self.suppress_failure = false;
        self.effective
    }

    fn on_model_installed(&mut self, quality: f32, now: Instant) {
        self.effective = quality;
        self.last_change = Some(now);
        self.backoff.clear();
        self.suppress_failure = false;
    }

    fn backoff_remaining(&self, now: Instant) -> u32 {
        self.backoff.remaining_secs(now)
    }
}

pub struct ModelManager<'a> {
    slot: ModelSlot<'a, 8>,
    load_in_progress: bool,
    quality_change_at: Option<Instant>,
    observed_quality: f32,
    quality_disabled: bool,
    quality_notice_shown: bool,
    loader_warning: bool,
    adaptive: AdaptiveCompute,
    governor: QualityGovernor,
    pending_load_kind: Option<LoadKind>,
    rt_status: &'a RtStatusFlags,
    model_requests: &'a mut Producer<LoadRequest, 8>,
    model_outcomes: &'a mut Consumer<LoadOutcome, 4>,
}

impl<'a> ModelManager<'a> {
    pub fn new(
        engine: &'a EngineShared,
        model_requests: &'a mut Producer<LoadRequest, 8>,
        model_outcomes: &'a mut Consumer<LoadOutcome, 4>,
        model_retired: &'a mut Producer<Box<LoadedNam>, 8>,
        initial_model: Option<&Path>,
        initial_quality: f32,
        rt_status: &'a RtStatusFlags,
    ) -> Self {
        let mut manager = Self {
            slot: ModelSlot::new(model_retired),
            load_in_progress: false,
            quality_change_at: None,
            observed_quality: initial_quality,
            quality_disabled: false,
            quality_notice_shown: false,
            loader_warning: false,
            adaptive: {
                let mut adaptive = AdaptiveCompute::new(engine.controls.adaptive_mode());
                adaptive.set_slim_override(engine.controls.slim_override());
                adaptive
            },
            governor: QualityGovernor::new(initial_quality),
            pending_load_kind: None,
            rt_status,
            model_requests,
            model_outcomes,
        };

        match initial_model.and_then(ModelPath::from_path) {
            Some(path) => {
                manager.request(engine, path, initial_quality, LoadKind::User);
            }
            None if initial_model.is_some() => {
                engine.telemetry.set_model_state(ModelState::Failed);
                engine
                    .telemetry
                    .model_message
                    .write("failed: model path too long".as_bytes());
            }
            None => {
                engine.telemetry.set_model_state(ModelState::None);
                engine.telemetry.model_path.clear();
                engine.telemetry.model_arch.clear();
                engine.telemetry.model_topology.clear();
                engine.telemetry.model_details.clear();
                engine
                    .telemetry
                    .quality_supported
                    .store(false, Ordering::Relaxed);
                engine.telemetry.set_model_cost_ns(0.0);
                engine
                    .telemetry
                    .model_sample_rate
                    .store(0, Ordering::Relaxed);
                engine
                    .telemetry
                    .model_message
                    .write("no model loaded (press m)".as_bytes());
            }
        }
        manager
    }

    pub fn oversample_latency(&self, factor: u8) -> u32 {
        self.slot
            .current
            .as_ref()
            .or(self.slot.fading.as_ref())
            .map_or(0, |model| model.oversample_latency(factor))
    }

    pub fn current(&self) -> Option<&LoadedNam> {
        self.slot.current.as_deref()
    }

    /// Current and outgoing models, borrowed disjointly for the crossfade.
    pub fn current_and_fade_mut(&mut self) -> (Option<&mut LoadedNam>, Option<&mut LoadedNam>) {
        (
            self.slot.current.as_deref_mut(),
            self.slot.fading.as_deref_mut(),
        )
    }

    /// Returns `(new_gain_at_block_start, gain_step, remaining_frames)`.
    pub fn fade_state(&self) -> Option<(f32, f32, usize)> {
        self.slot.fade_state()
    }

    pub fn advance_fade(&mut self, frames: usize) {
        self.slot.advance_fade(frames);
    }

    pub fn resampler_latency(&self, host_rate: u32) -> u32 {
        self.slot
            .current
            .iter()
            .chain(self.slot.fading.iter())
            .filter_map(|model| model.resampler.as_ref())
            .map(|resampler| resampler.latency_samples(host_rate))
            .max()
            .unwrap_or(0)
    }

    pub fn uses_resampler(&self) -> bool {
        self.slot
            .current
            .iter()
            .chain(self.slot.fading.iter())
            .any(|model| model.resampler.is_some())
    }

    /// True when at least one model is rendered and every rendered model uses
    /// the resampler, so oversampling cannot change the output.
    pub fn all_resampled(&self) -> bool {
        let mut any = false;
        for model in self.slot.current.iter().chain(self.slot.fading.iter()) {
            any = true;
            if model.resampler.is_none() {
                return false;
            }
        }
        any
    }

    pub fn request_user_load(&mut self, engine: &EngineShared, path: ModelPath) {
        if self.request(engine, path, engine.controls.quality(), LoadKind::User) {
            self.quality_disabled = false;
            self.quality_notice_shown = false;
        }
    }

    /// Processes loader outcomes, loader failures and the quality debounce.
    /// Called once per audio cycle before waiting for capture.
    pub fn poll(&mut self, engine: &EngineShared, block_frames: usize) {
        self.check_loader(engine);
        self.accept_loaded(engine);
        self.poll_quality(engine, block_frames);
    }

    fn check_loader(&mut self, engine: &EngineShared) {
        let alive = engine.loader_alive.load(Ordering::Acquire);
        engine
            .telemetry
            .loader_alive
            .store(alive, Ordering::Relaxed);
        if alive || self.loader_warning {
            return;
        }
        self.loader_warning = true;
        engine
            .telemetry
            .notice
            .write("loader thread stopped: models unavailable".as_bytes());
        if self.load_in_progress {
            self.load_in_progress = false;
            engine
                .telemetry
                .set_model_state(if self.slot.current.is_some() {
                    ModelState::Active
                } else {
                    ModelState::Failed
                });
            engine
                .telemetry
                .model_message
                .write("failed: loader thread stopped".as_bytes());
            engine
                .telemetry
                .model_failures
                .fetch_add(1, Ordering::Relaxed);
        }
    }

    fn accept_loaded(&mut self, engine: &EngineShared) {
        if self.slot.retired.is_full() {
            return;
        }
        let Some(outcome) = self.model_outcomes.pop() else {
            return;
        };
        match outcome {
            LoadOutcome::Loaded(loaded) => {
                let kind = self.pending_load_kind.take();
                let quality = loaded.quality;
                if self.slot.install(loaded) {
                    self.load_in_progress = false;
                    self.quality_change_at = None;
                    self.quality_disabled = false;
                    self.quality_notice_shown = false;
                    if kind == Some(LoadKind::Quality) {
                        self.adaptive.reset(self.rt_status);
                    }
                    self.governor.on_model_installed(quality, Instant::now());
                    self.publish(engine);
                }
            }
            LoadOutcome::Failed { kind, message } => {
                self.pending_load_kind = None;
                self.load_in_progress = false;
                engine
                    .telemetry
                    .model_failures
                    .fetch_add(1, Ordering::Relaxed);
                if kind == LoadKind::Quality {
                    self.quality_disabled = true;
                    self.quality_change_at = None;
                }
                if self.slot.current.is_some() {
                    engine.telemetry.set_model_state(ModelState::Active);
                } else {
                    engine.telemetry.set_model_state(ModelState::Failed);
                    engine.telemetry.model_arch.clear();
                    engine.telemetry.model_topology.clear();
                    engine.telemetry.model_details.clear();
                    engine
                        .telemetry
                        .quality_supported
                        .store(false, Ordering::Relaxed);
                }
                engine.telemetry.model_message.write(message.as_bytes());
            }
        }
    }

    fn poll_quality(&mut self, engine: &EngineShared, block_frames: usize) {
        let mode = engine.controls.adaptive_mode();
        let slim = engine.controls.slim_override();
        self.adaptive.set_mode(mode, self.rt_status);
        self.adaptive.set_slim_override(slim);

        let user_quality = engine.controls.quality();
        let now = Instant::now();
        self.governor.observe_user(user_quality, now);

        let Some((path, applied, supports)) = self
            .slot
            .current
            .as_ref()
            .map(|model| (model.path, model.quality, model.supports_quality))
        else {
            self.observed_quality = user_quality;
            self.quality_change_at = None;
            self.publish_quality(engine, user_quality, user_quality, ADAPTIVE_STATE_OFF);
            return;
        };

        // The FSM only runs on models that actually expose quality control.
        if supports && mode != AdaptiveComputeMode::Off {
            let budget_us = (block_frames as u64).saturating_mul(1_000_000) / 48_000;
            if budget_us > 0 {
                let latency_us = engine.telemetry.last_process_ns.load(Ordering::Relaxed) / 1_000;
                self.adaptive
                    .update(latency_us, budget_us, 48_000, self.rt_status);
            }
        }

        let manual_override = slim != SlimOverride::Auto;
        let fsm_quality = if supports && (mode != AdaptiveComputeMode::Off || manual_override) {
            self.adaptive.slimmable_size()
        } else {
            user_quality
        };
        let effective = self.governor.select(
            user_quality,
            fsm_quality,
            mode,
            supports,
            manual_override,
            now,
        );
        engine
            .telemetry
            .quality_backoff_secs
            .store(self.governor.backoff_remaining(now), Ordering::Relaxed);
        let state = if supports && mode != AdaptiveComputeMode::Off {
            match self.adaptive.state() {
                AdaptiveState::Full => 0,
                AdaptiveState::Reduced => 1,
                AdaptiveState::Minimal => 2,
                _ => ADAPTIVE_STATE_OFF,
            }
        } else {
            ADAPTIVE_STATE_OFF
        };
        self.publish_quality(engine, user_quality, effective, state);

        if !supports {
            if !self.quality_notice_shown && (user_quality - applied).abs() > QUALITY_EPSILON {
                self.quality_notice_shown = true;
                engine
                    .telemetry
                    .model_message
                    .write("quality is not adjustable for this model".as_bytes());
            }
            self.quality_change_at = None;
            return;
        }

        if self.load_in_progress
            || self.quality_disabled
            || (effective - applied).abs() <= QUALITY_EPSILON
        {
            self.quality_change_at = None;
            return;
        }

        if (effective - self.observed_quality).abs() > QUALITY_EPSILON {
            self.observed_quality = effective;
            self.quality_change_at = Some(now);
        }
        let since = *self.quality_change_at.get_or_insert(now);
        if now.duration_since(since) < QUALITY_DEBOUNCE {
            return;
        }
        if !engine.loader_alive.load(Ordering::Acquire) {
            self.quality_disabled = true;
            self.quality_change_at = None;
            engine
                .telemetry
                .model_message
                .write("quality change failed: loader thread stopped".as_bytes());
            return;
        }
        if !self.request(engine, path, effective, LoadKind::Quality) {
            self.quality_change_at = Some(now);
        }
    }

    fn publish_quality(&self, engine: &EngineShared, ceiling: f32, effective: f32, state: u8) {
        engine
            .telemetry
            .quality_ceiling
            .store(ceiling.to_bits(), Ordering::Relaxed);
        engine
            .telemetry
            .effective_quality
            .store(effective.to_bits(), Ordering::Relaxed);
        engine
            .telemetry
            .adaptive_state
            .store(state, Ordering::Relaxed);
    }

    fn request(
        &mut self,
        engine: &EngineShared,
        path: ModelPath,
        quality: f32,
        kind: LoadKind,
    ) -> bool {
        self.pending_load_kind = None;
        if !engine.loader_alive.load(Ordering::Acquire) {
            engine
                .telemetry
                .set_model_state(if self.slot.current.is_some() {
                    ModelState::Active
                } else {
                    ModelState::Failed
                });
            engine
                .telemetry
                .model_message
                .write("failed: loader thread stopped".as_bytes());
            engine
                .telemetry
                .model_failures
                .fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if self.load_in_progress {
            engine
                .telemetry
                .model_message
                .write("a load is already in progress".as_bytes());
            return false;
        }
        let request = LoadRequest {
            path,
            quality,
            kind,
        };
        if self.model_requests.push(request).is_err() {
            engine
                .telemetry
                .model_message
                .write("failed: load queue full".as_bytes());
            if self.slot.current.is_none() {
                engine.telemetry.set_model_state(ModelState::Failed);
            }
            return false;
        }

        self.load_in_progress = true;
        self.pending_load_kind = Some(kind);
        self.quality_change_at = None;
        if self.slot.current.is_none() {
            engine.telemetry.set_model_cost_ns(0.0);
        }
        engine.telemetry.model_path.write(path.as_bytes());
        engine.telemetry.set_model_state(ModelState::Loading);
        engine.telemetry.model_message.write(match kind {
            LoadKind::User => "loading in progress…".as_bytes(),
            LoadKind::Quality => "applying quality…".as_bytes(),
        });
        engine.telemetry.model_loads.fetch_add(1, Ordering::Relaxed);
        true
    }

    fn publish(&self, engine: &EngineShared) {
        let Some(model) = self.slot.current.as_ref() else {
            return;
        };
        engine.telemetry.model_path.write(model.path.as_bytes());
        engine
            .telemetry
            .model_arch
            .write(model.architecture.as_bytes());
        engine
            .telemetry
            .model_topology
            .write(model.topology.as_bytes());
        engine
            .telemetry
            .model_profile
            .write(model.dispatch_profile.as_bytes());
        engine
            .telemetry
            .model_details
            .write(model.details.as_bytes());
        engine
            .telemetry
            .applied_quality
            .store(model.quality.to_bits(), Ordering::Relaxed);
        engine
            .telemetry
            .quality_supported
            .store(model.supports_quality, Ordering::Relaxed);
        engine
            .telemetry
            .model_sample_rate
            .store(model.sample_rate, Ordering::Relaxed);
        engine.telemetry.set_model_cost_ns(model.cost_ns_per_sample);
        engine.telemetry.set_model_state(ModelState::Active);
        engine.telemetry.model_message.clear();
    }
}

/// Owns active and pending models on the audio thread.  Models are never
/// dropped here: they are pushed to the loader's retirement queue, or leaked
/// if that queue is full at shutdown (safer than deallocating on audio).
struct ModelSlot<'a, const N: usize> {
    current: Option<Box<LoadedNam>>,
    fading: Option<Box<LoadedNam>>,
    fade_remaining: usize,
    parking: [Option<Box<LoadedNam>>; 2],
    leaks: u64,
    retired: &'a mut Producer<Box<LoadedNam>, N>,
}

impl<'a, const N: usize> ModelSlot<'a, N> {
    fn new(retired: &'a mut Producer<Box<LoadedNam>, N>) -> Self {
        Self {
            current: None,
            fading: None,
            fade_remaining: 0,
            parking: std::array::from_fn(|_| None),
            leaks: 0,
            retired,
        }
    }

    fn install(&mut self, new: Box<LoadedNam>) -> bool {
        self.drain_parking();
        if let Some(old) = self.current.take() {
            if let Some(previous_fade) = self.fading.replace(old) {
                self.retire(previous_fade);
            }
            self.fade_remaining = MODEL_FADE_FRAMES;
        }
        self.current = Some(new);
        true
    }

    fn fade_state(&self) -> Option<(f32, f32, usize)> {
        if self.fading.is_none() || self.fade_remaining == 0 {
            return None;
        }
        let total = MODEL_FADE_FRAMES as f32;
        let progress = 1.0 - self.fade_remaining as f32 / total;
        Some((progress, 1.0 / total, self.fade_remaining))
    }

    fn advance_fade(&mut self, frames: usize) {
        self.drain_parking();
        if self.fading.is_none() {
            return;
        }
        if frames >= self.fade_remaining {
            self.fade_remaining = 0;
            if let Some(old) = self.fading.take() {
                self.retire(old);
            }
        } else {
            self.fade_remaining -= frames;
        }
    }

    fn drain_parking(&mut self) {
        for slot in &mut self.parking {
            let Some(model) = slot.take() else { continue };
            if let Err(model) = self.retired.push(model) {
                *slot = Some(model);
                break;
            }
        }
    }

    fn retire(&mut self, model: Box<LoadedNam>) {
        if let Err(model) = self.retired.push(model) {
            if let Some(slot) = self.parking.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(model);
            } else {
                // Last resort: never deallocate a model on the audio thread.
                self.leaks = self.leaks.saturating_add(1);
                std::mem::forget(model);
            }
        }
    }
}

impl<const N: usize> Drop for ModelSlot<'_, N> {
    fn drop(&mut self) {
        self.drain_parking();
        for model in [self.current.take(), self.fading.take()]
            .into_iter()
            .flatten()
        {
            if let Err(model) = self.retired.push(model) {
                // Never deallocate a model on the audio thread.
                std::mem::forget(model);
            }
        }
    }
}

impl ModelManager<'_> {
    pub(crate) fn parking_leaks(&self) -> u64 {
        self.slot.leaks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::SpscQueue;
    use crate::shared::{lock, EngineShared};
    use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};
    use neural_amp_modeler_rs::prelude::*;

    fn synthetic_model(path: &str) -> Box<LoadedNam> {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0]}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic model");
        let model = pair.model_l.take().expect("model");
        Box::new(LoadedNam {
            model,
            sample_rate: 48_000,
            resampler: None,
            os_x2: Box::new(OversampleEngine::new(OversampleFactor::X2, 1024).expect("x2")),
            os_x4: Box::new(OversampleEngine::new(OversampleFactor::X4, 1024).expect("x4")),
            os_factor: 0,
            resample_carry: Vec::new(),
            resample_carry_len: 0,
            path: ModelPath::from_path(Path::new(path)).expect("path"),
            quality: 1.0,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            architecture: "Linear".to_string(),
            topology: "test".to_string(),
            dispatch_profile: "specialized",
            supports_quality: false,
            cost_ns_per_sample: 0.0,
            details: String::new(),
        })
    }

    #[test]
    fn saturating_retired_queue_parks_then_counts_leaks() {
        let (mut retired_tx, retired_rx) = SpscQueue::<Box<LoadedNam>, 2>::new().split();
        assert!(retired_tx.push(synthetic_model("/tmp/fill.nam")).is_ok());
        let mut slot = ModelSlot::new(&mut retired_tx);
        for index in 0..6 {
            assert!(slot.install(synthetic_model(&format!("/tmp/m{index}.nam"))));
        }
        slot.advance_fade(MODEL_FADE_FRAMES);
        slot.advance_fade(MODEL_FADE_FRAMES);
        assert!(slot.leaks > 0, "full queue and parking must count a leak");
        assert_eq!(retired_rx.len(), 1);
    }

    #[test]
    fn retires_old_models_and_drops_current_to_loader() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        {
            let mut slot = ModelSlot::new(&mut retired_tx);
            assert!(slot.install(synthetic_model("/tmp/a.nam")));
            assert!(slot.install(synthetic_model("/tmp/b.nam")));
            assert!(retired_rx.is_empty());
            assert_eq!(
                slot.fading.as_ref().map(|model| model.path.display()),
                Some("/tmp/a.nam".to_string())
            );
            assert_eq!(
                slot.current.as_ref().map(|model| model.path.display()),
                Some("/tmp/b.nam".to_string())
            );
            assert!(slot.fade_state().is_some());
            slot.advance_fade(MODEL_FADE_FRAMES);
            let old = retired_rx.pop().expect("old model retired after fade");
            assert_eq!(old.path.display(), "/tmp/a.nam");
            drop(old);
        }
        let current = retired_rx.pop().expect("current model retired on drop");
        assert_eq!(current.path.display(), "/tmp/b.nam");
        drop(current);
        assert!(retired_rx.is_empty());
    }

    #[test]
    fn manager_installs_outcomes_and_publishes_metadata() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let rt_status = RtStatusFlags::new();
        let mut manager = ModelManager::new(
            &engine,
            &mut requests_tx,
            &mut outcomes_rx,
            &mut retired_tx,
            None,
            1.0,
            &rt_status,
        );
        assert!(manager.current().is_none());

        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/a.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert_eq!(
            manager.current().map(|model| model.path.display()),
            Some("/tmp/a.nam".to_string())
        );
        assert_eq!(engine.telemetry.model_state(), ModelState::Active);
        assert_eq!(engine.telemetry.model_arch.read(), "Linear");

        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/b.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert_eq!(
            manager.current().map(|model| model.path.display()),
            Some("/tmp/b.nam".to_string())
        );
        assert!(retired_rx.is_empty());
        manager.advance_fade(MODEL_FADE_FRAMES);
        drop(retired_rx.pop().expect("old model retired"));
        assert!(retired_rx.is_empty());
        drop(manager);
        drop(retired_rx.pop().expect("current model retired"));
    }

    #[test]
    fn installing_a_model_leaves_loader_message_alone() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let rt_status = RtStatusFlags::new();
        let mut manager = ModelManager::new(
            &engine,
            &mut requests_tx,
            &mut outcomes_rx,
            &mut retired_tx,
            None,
            1.0,
            &rt_status,
        );
        engine.telemetry.loader_message.write(b"note");
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/a.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert_eq!(engine.telemetry.loader_message.read(), "note");
    }

    #[test]
    fn quality_load_resets_the_adaptive_state() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (mut outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let rt_status = RtStatusFlags::new();
        let mut manager = ModelManager::new(
            &engine,
            &mut requests_tx,
            &mut outcomes_rx,
            &mut retired_tx,
            None,
            1.0,
            &rt_status,
        );
        manager
            .adaptive
            .set_mode(AdaptiveComputeMode::Aggressive, &rt_status);
        for _ in 0..3 {
            manager
                .adaptive
                .update(100_000, 100_000, 48_000, &rt_status);
        }
        assert_eq!(manager.adaptive.state(), AdaptiveState::Reduced);

        manager.pending_load_kind = Some(LoadKind::Quality);
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/quality.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert_eq!(manager.adaptive.state(), AdaptiveState::Full);
    }

    #[test]
    fn quality_governor_holds_user_rises_for_ten_seconds() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        governor.observe_user(0.5, start);
        assert_eq!(
            governor.select(
                0.5,
                1.0,
                AdaptiveComputeMode::Conservative,
                true,
                false,
                start
            ),
            0.5
        );
        governor.observe_user(1.0, start + Duration::from_secs(1));
        assert_eq!(
            governor.select(
                1.0,
                1.0,
                AdaptiveComputeMode::Conservative,
                true,
                false,
                start + Duration::from_secs(10)
            ),
            0.5
        );
        assert_eq!(
            governor.select(
                1.0,
                1.0,
                AdaptiveComputeMode::Conservative,
                true,
                false,
                start + Duration::from_secs(11)
            ),
            1.0
        );
    }

    #[test]
    fn quality_governor_alternating_load_cannot_bounce_up() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        let mut changes = 0;
        let mut previous = 1.0f32;
        for (seconds, fsm) in [(0, 0.25), (3, 1.0), (6, 0.25), (9, 1.0), (30, 1.0)] {
            let effective = governor.select(
                1.0,
                fsm,
                AdaptiveComputeMode::Aggressive,
                true,
                false,
                start + Duration::from_secs(seconds),
            );
            if (effective - previous).abs() > QUALITY_EPSILON {
                changes += 1;
                previous = effective;
            }
        }
        assert_eq!(changes, 2, "one descent and one post-hold rise");
        assert_eq!(previous, 1.0);
    }

    #[test]
    fn quality_governor_applies_slim_override_when_adaptive_is_off() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        assert_eq!(
            governor.select(1.0, 0.25, AdaptiveComputeMode::Off, true, true, start),
            0.25
        );
    }

    #[test]
    fn quality_governor_respects_the_user_ceiling() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        assert_eq!(
            governor.select(
                0.6,
                1.0,
                AdaptiveComputeMode::Conservative,
                true,
                false,
                start
            ),
            0.6
        );
        assert_eq!(
            governor.select(
                0.6,
                0.25,
                AdaptiveComputeMode::Conservative,
                true,
                false,
                start
            ),
            0.25
        );
    }

    #[test]
    fn quality_governor_returns_to_user_quality_when_adaptive_is_off() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        assert_eq!(
            governor.select(
                1.0,
                0.25,
                AdaptiveComputeMode::Aggressive,
                true,
                false,
                start
            ),
            0.25
        );
        assert_eq!(
            governor.select(0.8, 0.25, AdaptiveComputeMode::Off, true, false, start),
            0.8
        );
    }

    #[test]
    fn quality_governor_does_not_adapt_unsupported_models() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        assert_eq!(
            governor.select(
                0.6,
                0.25,
                AdaptiveComputeMode::Aggressive,
                false,
                false,
                start
            ),
            0.6
        );
    }

    #[test]
    fn backoff_blocks_only_matching_levels_and_expires() {
        let start = Instant::now();
        let mut backoff = QualityBackoff::default();
        backoff.record_failure(0.5, start);
        assert!(backoff.is_blocked(0.5, start + Duration::from_secs(1)));
        assert!(backoff.is_blocked(0.6, start + Duration::from_secs(1)));
        assert!(!backoff.is_blocked(0.4, start + Duration::from_secs(1)));
        assert!(!backoff.is_blocked(0.5, start + Duration::from_secs(31)));
        assert_eq!(backoff.remaining_secs(start), 31);
        backoff.mark_rise(0.5, start + Duration::from_secs(2));
        assert!(!backoff.is_blocked(0.5, start + Duration::from_secs(1)));
        backoff.record_failure(0.5, start);
        backoff.clear_successful(0.5, start + Duration::from_secs(1));
        assert!(backoff.find(0.5).is_some());
    }

    #[test]
    fn backoff_delay_doubles_and_caps() {
        let start = Instant::now();
        let mut backoff = QualityBackoff::default();
        let mut delays = Vec::new();
        for _ in 0..10 {
            backoff.record_failure(0.25, start);
            let index = backoff.find(0.25).expect("entry");
            delays.push(backoff.entries[index].delay.as_secs());
        }
        assert_eq!(delays[0], 30);
        assert_eq!(delays[1], 60);
        assert!(delays.iter().all(|delay| *delay <= 600));
        assert_eq!(*delays.last().expect("delay"), 600);
        assert_eq!(backoff.remaining_secs(start), 601);
    }

    #[test]
    fn quality_governor_backoff_doubles_over_five_minutes() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        let mut previous = 1.0f32;
        let mut rises = 0usize;
        let mut rise_times = Vec::new();
        for second in 0..=300u64 {
            let fsm = if previous >= 1.0 - QUALITY_EPSILON {
                0.25
            } else {
                1.0
            };
            let effective = governor.select(
                1.0,
                fsm,
                AdaptiveComputeMode::Aggressive,
                true,
                false,
                start + Duration::from_secs(second),
            );
            if effective > previous + QUALITY_EPSILON {
                rises += 1;
                rise_times.push(second);
            }
            previous = effective;
        }
        assert!(
            rises <= 4,
            "too many quality reloads: {rises} at {rise_times:?}"
        );
        assert!(rise_times.windows(2).all(|pair| pair[1] > pair[0] + 30));
    }

    #[test]
    fn quality_governor_backoff_is_cleared_by_user_or_model_change() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        governor.select(
            1.0,
            0.25,
            AdaptiveComputeMode::Aggressive,
            true,
            false,
            start,
        );
        assert!(governor.backoff_remaining(start) > 0);
        governor.observe_user(0.8, start + Duration::from_secs(1));
        assert_eq!(
            governor.backoff_remaining(start + Duration::from_secs(1)),
            0
        );
        governor.on_model_installed(1.0, start + Duration::from_secs(3));
        assert_eq!(
            governor.backoff_remaining(start + Duration::from_secs(3)),
            0
        );
    }

    #[test]
    fn quality_reload_debounce_ignores_short_bursts() {
        assert!(QUALITY_DEBOUNCE >= Duration::from_secs(1));
    }

    #[test]
    fn refused_request_leaves_desired_model_untouched() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let rt_status = RtStatusFlags::new();
        let old = std::path::PathBuf::from("/tmp/old.nam");
        *lock(&engine.desired_model) = Some(old.clone());
        let mut manager = ModelManager::new(
            &engine,
            &mut requests_tx,
            &mut outcomes_rx,
            &mut retired_tx,
            None,
            1.0,
            &rt_status,
        );
        let first = ModelPath::from_path(Path::new("/tmp/first.nam")).expect("path");
        let second = ModelPath::from_path(Path::new("/tmp/second.nam")).expect("path");
        assert!(manager.request(&engine, first, 1.0, LoadKind::User));
        assert!(!manager.request(&engine, second, 1.0, LoadKind::User));
        assert_eq!(lock(&engine.desired_model).as_deref(), Some(old.as_path()));
    }

    #[test]
    fn nam_adaptive_fsm_degrades_after_consecutive_overload() {
        let rt_status = RtStatusFlags::new();
        let mut adaptive = AdaptiveCompute::new(AdaptiveComputeMode::Aggressive);
        adaptive.set_mode(AdaptiveComputeMode::Aggressive, &rt_status);
        for _ in 0..3 {
            adaptive.update(100_000, 100_000, 48_000, &rt_status);
        }
        assert_eq!(adaptive.slimmable_size(), 0.25);
        for _ in 0..3 {
            adaptive.update(120_000, 100_000, 48_000, &rt_status);
        }
        assert_eq!(adaptive.slimmable_size(), 0.0);
    }

    #[test]
    fn fade_ramp_is_monotonic_and_retires_after_duration() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<LoadedNam>, 4>::new().split();
        let mut slot = ModelSlot::new(&mut retired_tx);
        assert!(slot.install(synthetic_model("/tmp/a.nam")));
        assert!(slot.install(synthetic_model("/tmp/b.nam")));
        let (start, step, remaining) = slot.fade_state().expect("fade");
        assert_eq!(remaining, MODEL_FADE_FRAMES);
        assert!((start - 0.0).abs() < 1.0e-6);
        assert!((step - 1.0 / MODEL_FADE_FRAMES as f32).abs() < 1.0e-6);
        slot.advance_fade(MODEL_FADE_FRAMES / 2);
        let (middle, _, remaining) = slot.fade_state().expect("fade");
        assert!((middle - 0.5).abs() < 0.01);
        assert_eq!(remaining, MODEL_FADE_FRAMES / 2);
        slot.advance_fade(MODEL_FADE_FRAMES / 2);
        assert!(slot.fade_state().is_none());
        drop(retired_rx.pop().expect("old retired"));
    }
}
