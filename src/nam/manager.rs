//! Model ownership and quality policy for the audio thread.
//!
//! The manager never loads a file and never drops a model on the audio thread.
//! It moves ready models from the loader queue, retires the previous model to
//! the loader, and schedules quality reloads with a small debounce.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::audio::gate::GateState;
use crate::ipc::{Consumer, ModelPath, Producer};
use crate::nam::model::LiveChange;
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

/// The quality ceiling a manual lock imposes on the user's quality.
///
/// `Auto` and `ForceFull` leave the user's ceiling: the controls and the
/// loader clamp it to 0..=1, the same ceiling as `ForceFull`'s 1.0.
/// `ForceLite` lowers it to 0.25, the engine's slimmable size for its reduced
/// mode.  The render mode uses the same rule with adaptive compute off.
pub(crate) fn quality_lock_ceiling(user: f32, slim: SlimOverride) -> f32 {
    match slim {
        SlimOverride::ForceLite => user.min(0.25),
        _ => user,
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn optional_bits(value: Option<f32>) -> u32 {
    value.map_or(f32::NAN.to_bits(), f32::to_bits)
}

/// Publishes the loader facts into telemetry without allocating.  Shared by the
/// manager and by the snapshot harness so tests exercise the real path.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub(crate) fn publish_facts(
    telemetry: &crate::telemetry::Telemetry,
    facts: &crate::nam::model::ModelFacts,
) {
    telemetry
        .model_has_metadata
        .store(facts.has_metadata, Ordering::Relaxed);
    telemetry.model_name.write(facts.name.as_bytes());
    telemetry.model_author.write(facts.author.as_bytes());
    telemetry.model_gear.write(facts.gear.as_bytes());
    telemetry.model_kind.write(facts.kind.as_bytes());
    telemetry.model_date.write(facts.date.as_bytes());
    telemetry
        .model_input_dbu
        .store(optional_bits(facts.input_dbu), Ordering::Relaxed);
    telemetry
        .model_output_dbu
        .store(optional_bits(facts.output_dbu), Ordering::Relaxed);
    telemetry
        .model_loudness
        .store(optional_bits(facts.loudness), Ordering::Relaxed);
    telemetry
        .model_measured_loudness
        .store(optional_bits(facts.measured_loudness), Ordering::Relaxed);
    telemetry
        .model_training_esr
        .store(optional_bits(facts.training_esr), Ordering::Relaxed);
    telemetry
        .model_training_delay
        .store(facts.training_delay.tag(), Ordering::Relaxed);
    telemetry
        .model_training_delay_samples
        .store(facts.training_delay.samples(), Ordering::Relaxed);
    telemetry.model_training_delay_disagreement.store(
        facts.training_delay_warnings.disagreement_too_high,
        Ordering::Relaxed,
    );
    telemetry.model_training_delay_lookahead.store(
        facts.training_delay_warnings.matches_lookahead,
        Ordering::Relaxed,
    );
    telemetry.model_file_name.write(facts.file_name.as_bytes());
    telemetry.model_format.write(facts.format.as_bytes());
    telemetry
        .model_rate_assumed
        .store(facts.rate_assumed, Ordering::Relaxed);
    telemetry
        .model_quality_steps
        .store(facts.quality_steps, Ordering::Relaxed);
    telemetry
        .model_quality_count
        .store(facts.quality_count, Ordering::Relaxed);
    telemetry
        .model_input_mult_adj
        .store(facts.input_mult_adj.to_bits(), Ordering::Relaxed);
    telemetry
        .model_output_mult_adj
        .store(facts.output_mult_adj.to_bits(), Ordering::Relaxed);
    telemetry
        .model_calibrate_input
        .store(facts.calibrate_input, Ordering::Relaxed);
    telemetry
        .model_output_mode
        .store(facts.output_mode.to_u32(), Ordering::Relaxed);
    telemetry
        .model_interface_dbu
        .store(facts.interface_dbu.to_bits(), Ordering::Relaxed);
    telemetry
        .model_oversample
        .store(facts.oversample, Ordering::Relaxed);
    telemetry
        .model_layers
        .store(facts.layers, Ordering::Relaxed);
    telemetry
        .model_linear_resampler
        .store(facts.linear_resampler, Ordering::Relaxed);
    telemetry
        .model_layer_count
        .store(facts.layer_count, Ordering::Relaxed);
    telemetry
        .model_memory_bytes
        .store(facts.memory_bytes, Ordering::Relaxed);
}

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
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn clear(&mut self) {
        self.entries = [BackoffEntry::default(); BACKOFF_SLOTS];
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn find(&self, level: f32) -> Option<usize> {
        self.entries.iter().position(|entry| {
            entry.level.is_finite() && (entry.level - level).abs() <= QUALITY_EPSILON
        })
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn is_blocked(&self, desired: f32, now: Instant) -> bool {
        self.entries.iter().any(|entry| {
            entry.level.is_finite()
                && entry.level <= desired + QUALITY_EPSILON
                && entry.blocked_until.is_some_and(|until| until > now)
        })
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mark_rise(&mut self, level: f32, now: Instant) {
        if let Some(index) = self.find(level) {
            let entry = &mut self.entries[index];
            entry.settled_at = Some(now);
            entry.blocked_until = None;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn observe_user(&mut self, user: f32, now: Instant) {
        if (user - self.last_user).abs() > QUALITY_EPSILON {
            self.last_user = user;
            self.last_change = Some(now);
            self.backoff.clear();
            self.suppress_failure = true;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn on_model_installed(&mut self, quality: f32, kind: Option<LoadKind>, now: Instant) {
        self.effective = quality;
        self.last_change = Some(now);
        if kind != Some(LoadKind::Quality) {
            self.backoff.clear();
        }
        self.suppress_failure = false;
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn backoff_remaining(&self, now: Instant) -> u32 {
        self.backoff.remaining_secs(now)
    }
}

pub struct ModelManager<'a> {
    slot: ModelSlot<'a, 8>,
    load_in_progress: bool,
    /// The last model the user asked for during a load: the next one to load.
    next_user_model: Option<ModelPath>,
    quality_change_at: Option<Instant>,
    observed_quality: f32,
    quality_disabled: bool,
    quality_notice_shown: bool,
    /// Frames before a change made while the model plays is over.
    quality_settles_in: usize,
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
            next_user_model: None,
            quality_change_at: None,
            observed_quality: initial_quality,
            quality_disabled: false,
            quality_notice_shown: false,
            quality_settles_in: 0,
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
                engine.telemetry.clear_model_facts();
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

    /// The oversampling factor and its latency, as heard.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn oversampling(&self) -> (u8, u32) {
        self.slot
            .current
            .as_ref()
            .or(self.slot.fading.as_ref())
            .map_or((0, 0), |model| {
                (model.oversample(), model.oversample_latency())
            })
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn current(&self) -> Option<&LoadedNam> {
        self.slot.current.as_deref()
    }

    /// Input calibration of the model that is fading out, if any.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn fading_input_mult_adj(&self) -> Option<f32> {
        self.slot
            .fading
            .as_deref()
            .map(|model| model.input_mult_adj)
    }

    /// True while a newly installed first model fades in from the dry signal.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn fades_from_dry(&self) -> bool {
        self.slot.fade_from_dry
    }

    /// Records that a block was processed with no model playing.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn note_rendered_without_model(&mut self) {
        self.slot.note_rendered_without_model();
    }

    /// Current and outgoing models, borrowed disjointly for the crossfade.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn current_and_fade_mut(&mut self) -> (Option<&mut LoadedNam>, Option<&mut LoadedNam>) {
        (
            self.slot.current.as_deref_mut(),
            self.slot.fading.as_deref_mut(),
        )
    }

    /// Returns `(new_gain_at_block_start, gain_step, remaining_frames)`.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn fade_state(&self) -> Option<(f32, f32, usize)> {
        self.slot.fade_state()
    }

    /// True from the request of a load to the end of the fade to its model.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_changing(&self) -> bool {
        self.load_in_progress || self.slot.fade_state().is_some()
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn advance_fade(&mut self, frames: usize) {
        self.slot.advance_fade(frames);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn resampler_latency(&self) -> u32 {
        self.slot
            .current
            .iter()
            .chain(self.slot.fading.iter())
            .map(|model| model.resampler_latency_frames)
            .max()
            .unwrap_or(0)
    }

    /// Host-frame delay the dry path needs to line up with the rendered
    /// models, before the cabinet latency is added.  It follows the slower of
    /// the two chains during a crossfade, and each chain counts its own
    /// conversion: resampler or oversampling.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn dry_delay_latency(&self) -> u32 {
        self.slot
            .current
            .iter()
            .chain(self.slot.fading.iter())
            .map(|model| model.chain_latency())
            .max()
            .unwrap_or(0)
    }

    /// Loads the model the user asks for, or, during another load, once it is
    /// over.  Only the last one asked for waits.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn request_user_load(&mut self, engine: &EngineShared, path: ModelPath) {
        if self.load_in_progress && engine.loader_alive.load(Ordering::Acquire) {
            self.next_user_model = Some(path);
            engine
                .telemetry
                .model_message
                .write("another model is loading: this one is next".as_bytes());
            return;
        }
        if self.request(engine, path, engine.controls.quality(), LoadKind::User) {
            self.quality_disabled = false;
            self.quality_notice_shown = false;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn reload_playing_model(&mut self, engine: &EngineShared) {
        if self.load_in_progress {
            return;
        }
        let Some(model) = self.slot.current.as_ref() else {
            return;
        };
        let path = model.path;
        let quality = model.quality;
        let _ = self.request(engine, path, quality, LoadKind::GainSwitches);
    }

    /// Processes loader outcomes, loader failures and the quality debounce.
    /// Called once per audio cycle before waiting for capture.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn poll(&mut self, engine: &EngineShared, block_frames: usize) {
        self.check_loader(engine);
        self.accept_loaded(engine);
        self.poll_quality(engine, block_frames);
    }

    /// Processes loader outcomes while no audio session is running.
    ///
    /// The loaded model is installed and waits for the next session; the
    /// quality governor is not advanced without audio blocks.
    pub fn poll_while_waiting(&mut self, engine: &EngineShared) {
        self.check_loader(engine);
        self.accept_loaded(engine);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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
        self.next_user_model = None;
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

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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
                self.slot.install(loaded);
                self.load_in_progress = false;
                self.quality_change_at = None;
                self.quality_settles_in = 0;
                if kind != Some(LoadKind::GainSwitches) {
                    self.quality_disabled = false;
                    self.quality_notice_shown = false;
                    if kind == Some(LoadKind::Quality) {
                        self.adaptive.reset(self.rt_status);
                    }
                    self.governor
                        .on_model_installed(quality, kind, Instant::now());
                }
                self.publish(engine);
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
                    // The playing model never stopped: put its header back,
                    // then report the failure below.
                    self.publish(engine);
                } else {
                    engine.telemetry.set_model_state(ModelState::Failed);
                    engine.telemetry.model_arch.clear();
                    engine.telemetry.model_topology.clear();
                    engine.telemetry.clear_model_facts();
                    engine
                        .telemetry
                        .quality_supported
                        .store(false, Ordering::Relaxed);
                }
                engine.telemetry.model_message.write(message.as_bytes());
            }
        }
        if let Some(path) = self.next_user_model.take() {
            self.request_user_load(engine, path);
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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

        // A block without the amp says nothing of what the amp costs, nor does one
        // where two of its sizes run.
        let amp_ran = engine.telemetry.gate_state() != GateState::AmpStopped;
        let one_size = self.quality_settles_in == 0;
        if amp_ran {
            self.quality_settles_in = self.quality_settles_in.saturating_sub(block_frames);
        }

        // The FSM only runs on models that actually expose quality control.
        if supports && mode != AdaptiveComputeMode::Off {
            let budget_us = (block_frames as u64).saturating_mul(1_000_000) / 48_000; // The >= mutation is equivalent: AdaptiveCompute::update returns immediately when budget_us is zero, so passing zero changes nothing.
            if budget_us > 0 && amp_ran && one_size {
                let latency_us = engine.telemetry.last_process_ns.load(Ordering::Relaxed) / 1_000;
                self.adaptive
                    .update(latency_us, budget_us, 48_000, self.rt_status);
            }
        }

        let manual_override = slim != SlimOverride::Auto;
        // The `supports ||` mutation is equivalent: with `supports` false,
        // `select` ignores `fsm_quality`; with `supports` true, adaptive
        // compute off and no lock, `select` returns the user quality at its
        // `mode == Off && !manual_override` branch before reading `fsm_quality`,
        // and `slimmable_size` is only an accessor.
        let fsm_quality = if supports && (mode != AdaptiveComputeMode::Off || manual_override) {
            if manual_override {
                quality_lock_ceiling(user_quality, slim)
            } else {
                self.adaptive.slimmable_size()
            }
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

        if self.load_in_progress || (effective - applied).abs() <= QUALITY_EPSILON {
            self.quality_change_at = None;
            return;
        }
        if engine.controls.quality_live() && self.change_quality_live(engine, effective, now) {
            return;
        }
        if self.quality_disabled {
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

    /// Changes the size of the playing model without loading it again, if it
    /// holds several.  There is nothing to wait for: the last change wins.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn change_quality_live(&mut self, engine: &EngineShared, quality: f32, now: Instant) -> bool {
        let Some(model) = self.slot.current.as_deref_mut() else {
            return false;
        };
        let change = model.change_quality(quality, self.rt_status);
        if change == LiveChange::NeedsLoad {
            return false;
        }
        engine
            .telemetry
            .applied_quality
            .store(quality.to_bits(), Ordering::Relaxed);
        engine.telemetry.set_model_cost_ns(model.cost_ns_per_sample);
        self.observed_quality = quality;
        self.quality_change_at = None;
        if change == LiveChange::SameSize {
            return true;
        }
        self.quality_settles_in = model.quality_change_frames(48_000);
        // As after a load for the quality.
        self.adaptive.reset(self.rt_status);
        self.governor
            .on_model_installed(quality, Some(LoadKind::Quality), now);
        true
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn request(
        &mut self,
        engine: &EngineShared,
        path: ModelPath,
        quality: f32,
        kind: LoadKind,
    ) -> bool {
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
        let calibrate_input = engine.controls.calibrate_input();
        let output_mode = engine.controls.output_mode();
        let interface_dbu = engine.controls.interface_dbu();
        let request = LoadRequest {
            path,
            quality,
            kind,
            calibrate_input,
            output_mode,
            interface_dbu,
            oversample: engine.controls.oversample(),
            layers: engine.controls.layers(),
            choices: engine.controls.load_choices(),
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
        // The kind belongs to the load in progress: only an accepted request
        // may change it, and the refusal paths above leave it untouched.
        self.pending_load_kind = Some(kind);
        self.quality_change_at = None;
        if self.slot.current.is_none() {
            engine.telemetry.set_model_cost_ns(0.0);
        }
        engine.telemetry.model_path.write(path.as_bytes());
        engine.telemetry.set_model_state(ModelState::Loading);
        engine.telemetry.model_message.write(match kind {
            LoadKind::User | LoadKind::GainSwitches => "loading in progress…".as_bytes(),
            LoadKind::Quality => "applying quality…".as_bytes(),
        });
        engine.telemetry.model_loads.fetch_add(1, Ordering::Release);
        true
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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
        publish_facts(&engine.telemetry, &model.facts);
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
    fade_from_dry: bool,
    rendered_without_model: bool,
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
            fade_from_dry: false,
            rendered_without_model: false,
            parking: std::array::from_fn(|_| None),
            leaks: 0,
            retired,
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn install(&mut self, new: Box<LoadedNam>) {
        self.drain_parking();
        if let Some(old) = self.current.take() {
            if let Some(previous_fade) = self.fading.replace(old) {
                self.retire(previous_fade);
            }
            self.fade_from_dry = false;
            self.fade_remaining = MODEL_FADE_FRAMES;
        } else if self.rendered_without_model {
            self.fade_from_dry = true;
            self.fade_remaining = MODEL_FADE_FRAMES;
        } else {
            self.fade_from_dry = false;
            self.fade_remaining = 0;
        }
        self.rendered_without_model = false;
        self.current = Some(new);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn fade_state(&self) -> Option<(f32, f32, usize)> {
        if self.fading.is_none() && !self.fade_from_dry {
            return None;
        }
        let total = MODEL_FADE_FRAMES as f32;
        let progress = 1.0 - self.fade_remaining as f32 / total;
        Some((progress, 1.0 / total, self.fade_remaining))
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn note_rendered_without_model(&mut self) {
        if self.current.is_none() {
            self.rendered_without_model = true;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn advance_fade(&mut self, frames: usize) {
        self.drain_parking();
        if self.fading.is_none() && !self.fade_from_dry {
            return;
        }
        if frames >= self.fade_remaining {
            self.fade_remaining = 0;
            self.fade_from_dry = false;
            if let Some(old) = self.fading.take() {
                self.retire(old);
            }
        } else {
            self.fade_remaining -= frames;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn drain_parking(&mut self) {
        for slot in &mut self.parking {
            let Some(model) = slot.take() else { continue };
            if let Err(model) = self.retired.push(model) {
                *slot = Some(model);
                break;
            }
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub(crate) fn parking_leaks(&self) -> u64 {
        self.slot.leaks
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::{Consumer, Producer, SpscQueue};
    use crate::nam::LoadChoices;
    use crate::nam::OutputMode;
    use crate::shared::{lock, EngineShared};
    use neural_amp_modeler_rs::prelude::*;

    fn synthetic_model(path: &str) -> Box<LoadedNam> {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0]}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic model");
        let model = pair.model_l.take().expect("model");
        Box::new(LoadedNam::for_test(model, 48_000, None, Path::new(path)))
    }

    struct TestQueues {
        requests_tx: Producer<LoadRequest, 8>,
        requests_rx: Consumer<LoadRequest, 8>,
        outcomes_tx: Producer<LoadOutcome, 4>,
        outcomes_rx: Consumer<LoadOutcome, 4>,
        retired_tx: Producer<Box<LoadedNam>, 8>,
    }

    impl TestQueues {
        fn new() -> Self {
            let (requests_tx, requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
            let (outcomes_tx, outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
            let (retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
            Self {
                requests_tx,
                requests_rx,
                outcomes_tx,
                outcomes_rx,
                retired_tx,
            }
        }
    }

    fn manager_with<'a>(
        engine: &'a EngineShared,
        requests: &'a mut Producer<LoadRequest, 8>,
        outcomes: &'a mut Consumer<LoadOutcome, 4>,
        retired: &'a mut Producer<Box<LoadedNam>, 8>,
        rt_status: &'a RtStatusFlags,
        model: Option<Box<LoadedNam>>,
    ) -> ModelManager<'a> {
        let mut manager =
            ModelManager::new(engine, requests, outcomes, retired, None, 1.0, rt_status);
        if let Some(model) = model {
            manager.slot.install(model);
        }
        manager
    }

    #[test]
    fn saturating_retired_queue_parks_then_counts_leaks() {
        let (mut retired_tx, retired_rx) = SpscQueue::<Box<LoadedNam>, 2>::new().split();
        assert!(retired_tx.push(synthetic_model("/tmp/fill.nam")).is_ok());
        let mut slot = ModelSlot::new(&mut retired_tx);
        for index in 0..6 {
            slot.install(synthetic_model(&format!("/tmp/m{index}.nam")));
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
            slot.install(synthetic_model("/tmp/a.nam"));
            slot.install(synthetic_model("/tmp/b.nam"));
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
    fn installing_a_model_with_metadata_does_not_allocate_on_audio() {
        use crate::nam::model::{FixedText, ModelFacts, TrainingDelay, TrainingDelayWarnings};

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
        let mut model = synthetic_model("/tmp/metadata.nam");
        let mut facts = ModelFacts::empty();
        facts.has_metadata = true;
        facts.name = FixedText::from_text("Test Model");
        facts.author = FixedText::from_text("Steve");
        facts.gear = FixedText::from_text("Darkglass Electronics / Microtubes 900 v2");
        facts.kind = FixedText::from_text("amp, clean");
        facts.date = FixedText::from_text("2024-10-09");
        facts.input_dbu = Some(18.3);
        facts.output_dbu = Some(12.3);
        facts.loudness = Some(-20.0);
        facts.training_esr = Some(0.1334);
        facts.training_delay = TrainingDelay::Calibrated(-17);
        facts.training_delay_warnings = TrainingDelayWarnings {
            disagreement_too_high: true,
            matches_lookahead: false,
        };
        facts.file_name = FixedText::from_text("metadata.nam");
        facts.format = FixedText::from_text(".nam");
        facts.quality_steps = 2;
        model.facts = facts;
        assert!(outcomes_tx.push(LoadOutcome::Loaded(model)).is_ok());

        crate::alloc_audit::enter_audio();
        let before_allocations = crate::alloc_audit::allocations();
        let before_deallocations = crate::alloc_audit::deallocations();
        manager.poll(&engine, 128);
        let after_allocations = crate::alloc_audit::allocations();
        let after_deallocations = crate::alloc_audit::deallocations();
        crate::alloc_audit::leave_audio();

        assert_eq!(
            after_allocations,
            before_allocations,
            "install allocated {} time(s)",
            after_allocations - before_allocations
        );
        assert_eq!(
            after_deallocations,
            before_deallocations,
            "install deallocated {} time(s)",
            after_deallocations - before_deallocations
        );
        assert_eq!(engine.telemetry.model_name.read(), "Test Model");
        assert_eq!(engine.telemetry.model_author.read(), "Steve");
        assert_eq!(
            engine.telemetry.model_quality_steps.load(Ordering::Relaxed),
            2
        );
        assert_eq!(
            engine
                .telemetry
                .model_training_delay
                .load(Ordering::Relaxed),
            2
        );
        assert_eq!(
            engine
                .telemetry
                .model_training_delay_samples
                .load(Ordering::Relaxed),
            -17
        );
        assert!(engine
            .telemetry
            .model_training_delay_disagreement
            .load(Ordering::Relaxed));
        assert!(!engine
            .telemetry
            .model_training_delay_lookahead
            .load(Ordering::Relaxed));
    }

    #[test]
    fn publish_facts_carries_each_training_delay_variant() {
        use crate::nam::model::{TrainingDelay, TrainingDelayWarnings};

        let engine = EngineShared::new();
        for (delay, warnings, tag, samples, disagreement, lookahead) in [
            (
                TrainingDelay::NotDeclared,
                TrainingDelayWarnings::default(),
                0,
                0,
                false,
                false,
            ),
            (
                TrainingDelay::NotDetected,
                TrainingDelayWarnings::default(),
                1,
                0,
                false,
                false,
            ),
            (
                TrainingDelay::Calibrated(-17),
                TrainingDelayWarnings {
                    disagreement_too_high: true,
                    matches_lookahead: false,
                },
                2,
                -17,
                true,
                false,
            ),
            (
                TrainingDelay::Manual(12),
                TrainingDelayWarnings {
                    disagreement_too_high: false,
                    matches_lookahead: true,
                },
                3,
                12,
                false,
                true,
            ),
        ] {
            let mut facts = facts_named("Delay");
            facts.training_delay = delay;
            facts.training_delay_warnings = warnings;
            publish_facts(&engine.telemetry, &facts);
            assert_eq!(
                engine
                    .telemetry
                    .model_training_delay
                    .load(Ordering::Relaxed),
                tag,
                "{delay:?}"
            );
            assert_eq!(
                engine
                    .telemetry
                    .model_training_delay_samples
                    .load(Ordering::Relaxed),
                samples,
                "{delay:?}"
            );
            assert_eq!(
                engine
                    .telemetry
                    .model_training_delay_disagreement
                    .load(Ordering::Relaxed),
                disagreement,
                "{delay:?}"
            );
            assert_eq!(
                engine
                    .telemetry
                    .model_training_delay_lookahead
                    .load(Ordering::Relaxed),
                lookahead,
                "{delay:?}"
            );
        }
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
    fn a_refused_request_keeps_the_kind_of_the_load_in_progress() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        engine
            .controls
            .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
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

        let quality = ModelPath::from_path(Path::new("/tmp/quality.nam")).expect("path");
        let other = ModelPath::from_path(Path::new("/tmp/other.nam")).expect("path");
        assert!(manager.request(&engine, quality, 0.5, LoadKind::Quality));
        assert!(!manager.request(&engine, other, 1.0, LoadKind::User));

        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/quality.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert_eq!(manager.adaptive.state(), AdaptiveState::Full);
    }

    #[test]
    fn request_reads_both_model_gain_switches_from_the_controls() {
        for (calibrate_input, output_mode) in [
            (true, OutputMode::Normalized),
            (true, OutputMode::Raw),
            (true, OutputMode::Calibrated),
            (false, OutputMode::Normalized),
            (false, OutputMode::Raw),
            (false, OutputMode::Calibrated),
        ] {
            let engine = EngineShared::new();
            engine.loader_alive.store(true, Ordering::Release);
            engine.controls.set_calibrate_input(calibrate_input);
            engine.controls.set_output_mode(output_mode);
            let (mut requests_tx, mut requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
            let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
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
            let path = ModelPath::from_path(Path::new("/tmp/switches.nam")).expect("path");
            assert!(manager.request(&engine, path, 1.0, LoadKind::User));
            let request = requests_rx.pop().expect("request queued");
            assert_eq!(request.calibrate_input, calibrate_input);
            assert_eq!(request.output_mode, output_mode);
        }
    }

    #[test]
    fn reload_playing_model_carries_the_current_level_and_oversampling() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, mut requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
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
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/interface.nam")))
            .is_ok());
        manager.poll(&engine, 128);

        engine.controls.set_interface_dbu(18.5);
        engine.controls.set_oversample(2);
        engine.controls.set_layers(7);
        engine.controls.set_linear_resampler(true);
        engine.controls.set_warm_up(false);
        engine.controls.set_quality_live(true);
        manager.reload_playing_model(&engine);
        let request = requests_rx.pop().expect("a reload request");
        assert_eq!((request.oversample, request.layers), (2, 7));
        assert_eq!(request.choices, engine.controls.load_choices());
        assert_eq!(request.kind, LoadKind::GainSwitches);
        assert_eq!(request.interface_dbu.to_bits(), 18.5f32.to_bits());
    }

    #[test]
    fn publish_facts_publishes_both_gain_switch_flags() {
        let engine = EngineShared::new();
        for (calibrate_input, output_mode) in [
            (true, OutputMode::Normalized),
            (true, OutputMode::Raw),
            (true, OutputMode::Calibrated),
            (false, OutputMode::Normalized),
            (false, OutputMode::Raw),
            (false, OutputMode::Calibrated),
        ] {
            let mut facts = facts_named("Flags");
            facts.calibrate_input = calibrate_input;
            facts.output_mode = output_mode;
            publish_facts(&engine.telemetry, &facts);
            assert_eq!(
                engine
                    .telemetry
                    .model_calibrate_input
                    .load(Ordering::Relaxed),
                calibrate_input
            );
            assert_eq!(
                engine.telemetry.model_output_mode.load(Ordering::Relaxed),
                output_mode.to_u32()
            );
        }
    }

    #[test]
    fn publish_facts_publishes_the_interface_level_and_the_loudness() {
        let engine = EngineShared::new();
        let mut facts = facts_named("Interface");
        facts.interface_dbu = 18.5;
        facts.oversample = 2;
        (facts.layers, facts.layer_count) = (7, 23);
        facts.linear_resampler = true;
        facts.memory_bytes = 1_234;
        publish_facts(&engine.telemetry, &facts);
        let measured = &engine.telemetry.model_measured_loudness;
        assert_eq!(f32::from_bits(measured.load(Ordering::Relaxed)), -17.2);
        assert_eq!(engine.telemetry.model_oversample.load(Ordering::Relaxed), 2);
        let telemetry = &engine.telemetry;
        assert_eq!(telemetry.model_layers.load(Ordering::Relaxed), 7);
        assert!(telemetry.model_linear_resampler.load(Ordering::Relaxed));
        assert_eq!(telemetry.model_layer_count.load(Ordering::Relaxed), 23);
        assert_eq!(telemetry.model_memory_bytes.load(Ordering::Relaxed), 1_234);
        assert_eq!(
            f32::from_bits(engine.telemetry.model_interface_dbu.load(Ordering::Relaxed)).to_bits(),
            18.5f32.to_bits()
        );
        engine.telemetry.clear_model_facts();
        assert_eq!(
            f32::from_bits(engine.telemetry.model_interface_dbu.load(Ordering::Relaxed)).to_bits(),
            12.0f32.to_bits()
        );
    }

    #[test]
    fn a_failed_load_puts_the_playing_model_back_in_the_header() {
        use crate::nam::model::FixedText;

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

        let mut model = synthetic_model("/tmp/a.nam");
        let mut facts = facts_named("Model A");
        facts.file_name = FixedText::from_text("a.nam");
        model.facts = facts;
        assert!(outcomes_tx.push(LoadOutcome::Loaded(model)).is_ok());
        manager.poll(&engine, 128);
        assert_eq!(engine.telemetry.model_path.read(), "/tmp/a.nam");

        let other = ModelPath::from_path(Path::new("/tmp/b.nam")).expect("path");
        assert!(manager.request(&engine, other, 0.25, LoadKind::User));
        assert_eq!(engine.telemetry.model_path.read(), "/tmp/b.nam");

        crate::alloc_audit::enter_audio();
        let before_allocations = crate::alloc_audit::allocations();
        let before_deallocations = crate::alloc_audit::deallocations();
        assert!(outcomes_tx
            .push(LoadOutcome::Failed {
                kind: LoadKind::User,
                message: FixedText::from_text("failed: bad model"),
            })
            .is_ok());
        manager.poll(&engine, 128);
        let after_allocations = crate::alloc_audit::allocations();
        let after_deallocations = crate::alloc_audit::deallocations();
        crate::alloc_audit::leave_audio();

        assert_eq!(after_allocations, before_allocations);
        assert_eq!(after_deallocations, before_deallocations);
        assert_eq!(engine.telemetry.model_path.read(), "/tmp/a.nam");
        assert_eq!(engine.telemetry.model_arch.read(), "Linear");
        assert_eq!(engine.telemetry.model_topology.read(), "test");
        assert_eq!(engine.telemetry.model_name.read(), "Model A");
        assert_eq!(engine.telemetry.model_file_name.read(), "a.nam");
        assert_eq!(
            f32::from_bits(engine.telemetry.applied_quality.load(Ordering::Relaxed)),
            1.0
        );
        assert!(!engine.telemetry.quality_supported.load(Ordering::Relaxed));
        assert_eq!(engine.telemetry.model_state(), ModelState::Active);
        assert_eq!(engine.telemetry.model_message.read(), "failed: bad model");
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
    fn backoff_keeps_separate_slots_for_several_levels() {
        let start = Instant::now();
        let mut backoff = QualityBackoff::default();
        backoff.record_failure(0.5, start);
        backoff.record_failure(0.25, start);
        backoff.record_failure(0.5, start);
        let half = backoff.find(0.5).expect("the 0.5 slot");
        let quarter = backoff.find(0.25).expect("the 0.25 slot");
        assert_ne!(half, quarter);
        assert_eq!(backoff.entries[half].failures, 2);
        assert_eq!(backoff.entries[half].delay, Duration::from_secs(60));
        assert_eq!(backoff.entries[quarter].failures, 1);
        assert_eq!(backoff.entries[quarter].delay, Duration::from_secs(30));
        assert!(backoff.is_blocked(0.5, start + Duration::from_secs(1)));
        assert!(backoff.is_blocked(0.25, start + Duration::from_secs(1)));
    }

    #[test]
    fn a_fifth_backoff_level_reuses_the_last_slot() {
        let start = Instant::now();
        let mut backoff = QualityBackoff::default();
        for level in [0.1, 0.2, 0.3, 0.4] {
            backoff.record_failure(level, start);
        }
        assert!(backoff.find(0.1).is_some());
        assert!(backoff.find(0.4).is_some());
        backoff.record_failure(0.5, start);
        assert!(backoff.find(0.5).is_some(), "the new level must be tracked");
        assert!(backoff.find(0.4).is_none(), "the last slot was overwritten");
        assert!(backoff.find(0.3).is_some());
        assert_eq!(
            backoff
                .entries
                .iter()
                .filter(|entry| entry.level.is_finite())
                .count(),
            4
        );
    }

    #[test]
    fn backoff_treats_a_level_within_epsilon_as_the_same_slot() {
        let start = Instant::now();
        let mut backoff = QualityBackoff::default();
        backoff.record_failure(0.0, start);
        backoff.record_failure(0.0, start);
        let index = backoff.find(0.0).expect("the slot");
        assert_eq!(backoff.entries[index].failures, 2);
        assert_eq!(backoff.entries[index].delay, Duration::from_secs(60));
        backoff.record_failure(QUALITY_EPSILON, start);
        let index = backoff.find(0.0).expect("the same slot");
        assert_eq!(backoff.entries[index].failures, 3);
        assert_eq!(backoff.entries[index].delay, Duration::from_secs(120));
    }

    #[test]
    fn backoff_clears_a_settled_level_only_after_its_delay() {
        let start = Instant::now();
        let mut backoff = QualityBackoff::default();
        backoff.record_failure(0.5, start);
        backoff.mark_rise(0.5, start);
        assert!(backoff.find(0.5).is_some());
        backoff.clear_successful(0.5, start + Duration::from_secs(29));
        assert!(backoff.find(0.5).is_some(), "before the delay");
        backoff.clear_successful(0.5, start + Duration::from_secs(30));
        assert!(backoff.find(0.5).is_none(), "after the delay");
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
        governor.on_model_installed(1.0, Some(LoadKind::User), start + Duration::from_secs(3));
        assert_eq!(
            governor.backoff_remaining(start + Duration::from_secs(3)),
            0
        );
    }

    #[test]
    fn quality_reload_keeps_the_backoff_before_rising_again() {
        let start = Instant::now();
        let mode = AdaptiveComputeMode::Aggressive;
        let mut governor = QualityGovernor::new(1.0);
        assert_eq!(governor.select(1.0, 0.25, mode, true, false, start), 0.25);
        assert!(governor.backoff_remaining(start) > 0);

        // The quality reload that applies the lower level is not a user
        // change: the history of the drop must survive it.
        governor.on_model_installed(
            0.25,
            Some(LoadKind::Quality),
            start + Duration::from_secs(1),
        );

        assert_eq!(
            governor.select(1.0, 1.0, mode, true, false, start + Duration::from_secs(11)),
            0.25
        );
        assert_eq!(
            governor.select(1.0, 1.0, mode, true, false, start + Duration::from_secs(29)),
            0.25
        );
        assert_eq!(
            governor.select(1.0, 1.0, mode, true, false, start + Duration::from_secs(30)),
            1.0
        );

        // A second drop from 1.0 doubles the delay to 60 s.
        assert_eq!(
            governor.select(
                1.0,
                0.25,
                mode,
                true,
                false,
                start + Duration::from_secs(31)
            ),
            0.25
        );
        assert_eq!(
            governor.select(1.0, 1.0, mode, true, false, start + Duration::from_secs(90)),
            0.25
        );
        assert_eq!(
            governor.select(1.0, 1.0, mode, true, false, start + Duration::from_secs(91)),
            1.0
        );
    }

    #[test]
    fn accept_loaded_keeps_the_backoff_only_for_a_quality_reload() {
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
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/initial.nam")))
            .is_ok());
        manager.poll(&engine, 128);

        let start = Instant::now();
        manager.governor.backoff.record_failure(1.0, start);
        assert!(manager.governor.backoff_remaining(start) > 0);

        manager.pending_load_kind = Some(LoadKind::Quality);
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/quality.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert!(
            manager.governor.backoff_remaining(Instant::now()) > 0,
            "a quality reload must keep the back-off history"
        );

        manager.pending_load_kind = Some(LoadKind::User);
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/user.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert_eq!(
            manager.governor.backoff_remaining(Instant::now()),
            0,
            "a user model change must clear the back-off history"
        );
    }

    #[test]
    fn reload_playing_model_requests_the_applied_quality() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, mut requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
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
        let mut playing = synthetic_model("/tmp/playing.nam");
        playing.quality = 0.25;
        playing.supports_quality = true;
        assert!(outcomes_tx.push(LoadOutcome::Loaded(playing)).is_ok());
        manager.poll(&engine, 128);
        assert!(requests_rx.is_empty());

        engine.controls.set_quality(1.0);
        manager.reload_playing_model(&engine);
        let request = requests_rx.pop().expect("a reload request");
        assert_eq!(request.path.display(), "/tmp/playing.nam");
        assert_eq!(request.quality.to_bits(), 0.25f32.to_bits());
        assert_eq!(request.kind, LoadKind::GainSwitches);
    }

    #[test]
    fn reload_for_gain_switches_keeps_the_governor_state() {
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
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/initial.nam")))
            .is_ok());
        manager.poll(&engine, 128);

        let start = Instant::now();
        manager.governor.backoff.record_failure(1.0, start);
        let backoff = manager.governor.backoff_remaining(start);
        assert!(backoff > 0);
        manager.quality_disabled = true;
        manager.quality_notice_shown = true;

        manager.pending_load_kind = Some(LoadKind::GainSwitches);
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/reloaded.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert_eq!(manager.governor.backoff_remaining(start), backoff);
        assert!(manager.quality_disabled);
        assert!(manager.quality_notice_shown);
    }

    #[test]
    fn reload_playing_model_requests_nothing_without_a_model_or_during_a_load() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, mut requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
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
        manager.reload_playing_model(&engine);
        assert!(requests_rx.pop().is_none(), "no model is playing");

        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(synthetic_model("/tmp/playing.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        let path = ModelPath::from_path(Path::new("/tmp/other.nam")).expect("path");
        assert!(manager.request(&engine, path, 1.0, LoadKind::User));
        assert!(requests_rx.pop().is_some());
        manager.reload_playing_model(&engine);
        assert!(requests_rx.pop().is_none(), "a load is already in progress");
    }

    /// Two presets in a row: the second one is not lost, whatever becomes of the
    /// first, and it loads with the settings in force by then.
    #[test]
    fn the_last_model_asked_for_during_a_load_is_the_next_one() {
        let path = |name: &str| ModelPath::from_path(Path::new(name)).expect("path");
        for fails in [false, true] {
            let engine = EngineShared::new();
            engine.loader_alive.store(true, Ordering::Release);
            let mut queues = TestQueues::new();
            let rt_status = RtStatusFlags::new();
            let mut manager = manager_with(
                &engine,
                &mut queues.requests_tx,
                &mut queues.outcomes_rx,
                &mut queues.retired_tx,
                &rt_status,
                None,
            );
            let mut asked = || {
                let request = queues.requests_rx.pop()?;
                Some(request.path.to_path_buf())
            };
            manager.request_user_load(&engine, path("/tmp/a.nam"));
            assert_eq!(asked(), Some("/tmp/a.nam".into()));
            manager.request_user_load(&engine, path("/tmp/b.nam"));
            manager.request_user_load(&engine, path("/tmp/c.nam"));
            manager.poll(&engine, 128);
            assert_eq!(asked(), None);

            let outcome = |name| match fails {
                false => LoadOutcome::Loaded(synthetic_model(name)),
                true => LoadOutcome::failed(LoadKind::User, "broken"),
            };
            assert!(queues.outcomes_tx.push(outcome("/tmp/a.nam")).is_ok());
            engine.controls.set_oversample(2);
            manager.poll(&engine, 128);
            assert_eq!(engine.telemetry.model_state(), ModelState::Loading);
            assert!(manager.is_changing());
            let request = queues.requests_rx.pop().expect("the last one");
            assert_eq!(request.path.to_path_buf(), Path::new("/tmp/c.nam"));
            assert_eq!(request.oversample, 2);

            // Nothing waits any more.
            assert!(queues.outcomes_tx.push(outcome("/tmp/c.nam")).is_ok());
            manager.poll(&engine, 128);
            assert!(queues.requests_rx.pop().is_none());
        }
    }

    #[test]
    fn a_model_does_not_wait_for_a_loader_that_stopped() {
        let path = |name: &str| ModelPath::from_path(Path::new(name)).expect("path");
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            None,
        );
        manager.request_user_load(&engine, path("/tmp/a.nam"));
        manager.request_user_load(&engine, path("/tmp/b.nam"));
        engine.loader_alive.store(false, Ordering::Release);
        manager.poll(&engine, 128);
        assert!(manager.next_user_model.is_none());
        let message = || engine.telemetry.model_message.read();
        assert_eq!(message(), "failed: loader thread stopped");
        manager.request_user_load(&engine, path("/tmp/c.nam"));
        assert!(manager.next_user_model.is_none());
        assert_eq!(message(), "failed: loader thread stopped");
    }

    #[test]
    fn poll_quality_applies_the_lock_when_adaptive_is_off() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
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
        let mut model = synthetic_model("/tmp/locked.nam");
        model.supports_quality = true;
        manager.slot.install(model);
        engine.controls.set_slim_override(SlimOverride::ForceLite);
        manager.poll_quality(&engine, 128);
        assert_eq!(
            f32::from_bits(engine.telemetry.effective_quality.load(Ordering::Relaxed)).to_bits(),
            0.25f32.to_bits()
        );
    }

    #[test]
    fn poll_quality_uses_the_adaptive_state_when_adaptive_is_on() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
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
        let mut model = synthetic_model("/tmp/adaptive.nam");
        model.supports_quality = true;
        manager.slot.install(model);
        manager
            .adaptive
            .set_mode(AdaptiveComputeMode::Aggressive, &rt_status);
        for _ in 0..3 {
            manager
                .adaptive
                .update(100_000, 100_000, 48_000, &rt_status);
        }
        assert_eq!(manager.adaptive.state(), AdaptiveState::Reduced);
        engine
            .controls
            .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
        engine.telemetry.last_process_ns.store(0, Ordering::Relaxed);
        manager.poll_quality(&engine, 128);
        assert_eq!(
            f32::from_bits(engine.telemetry.effective_quality.load(Ordering::Relaxed)).to_bits(),
            0.25f32.to_bits()
        );
    }

    #[test]
    fn quality_reload_debounce_ignores_short_bursts() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let (mut requests_tx, mut requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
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
        let mut model = synthetic_model("/tmp/quality.nam");
        model.supports_quality = true;
        manager.slot.install(model);
        engine.controls.set_quality(0.5);

        // All these polls are close together, well inside the debounce, so the
        // pending change must not reach the loader.
        for _ in 0..3 {
            manager.poll_quality(&engine, 128);
            assert!(
                requests_rx.is_empty(),
                "a quality change inside the debounce reached the loader"
            );
        }

        // Once the debounce has elapsed, the pending change is sent, once.
        manager.quality_change_at =
            Some(Instant::now() - QUALITY_DEBOUNCE - Duration::from_millis(1));
        manager.poll_quality(&engine, 128);
        let request = requests_rx
            .pop()
            .expect("a quality reload after the debounce");
        assert_eq!(request.kind, LoadKind::Quality);
        assert_eq!(request.quality, 0.5);
        assert!(requests_rx.is_empty(), "more than one reload was sent");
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
        slot.install(synthetic_model("/tmp/a.nam"));
        slot.install(synthetic_model("/tmp/b.nam"));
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

    #[test]
    fn first_model_fade_state_tracks_the_dry_source() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 4>::new().split();
        let mut slot = ModelSlot::new(&mut retired_tx);
        assert!(slot.fade_state().is_none());
        slot.install(synthetic_model("/tmp/early.nam"));
        assert!(
            slot.fade_state().is_none(),
            "a model installed before any block does not fade"
        );
        drop(slot);

        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 4>::new().split();
        let mut slot = ModelSlot::new(&mut retired_tx);
        slot.note_rendered_without_model();
        slot.install(synthetic_model("/tmp/late.nam"));
        let (start, step, remaining) = slot.fade_state().expect("the first model fades from dry");
        assert_eq!(remaining, MODEL_FADE_FRAMES);
        assert_eq!(start, 0.0);
        assert!((step - 1.0 / MODEL_FADE_FRAMES as f32).abs() < 1.0e-6);
        slot.advance_fade(MODEL_FADE_FRAMES / 2);
        let (middle, _, remaining) = slot.fade_state().expect("the dry fade is still running");
        assert!((middle - 0.5).abs() < 0.01);
        assert_eq!(remaining, MODEL_FADE_FRAMES / 2);
        slot.advance_fade(MODEL_FADE_FRAMES / 2);
        assert!(slot.fade_state().is_none(), "the dry fade has finished");

        slot.install(synthetic_model("/tmp/next.nam"));
        assert!(slot.fade_state().is_some(), "a model crossfade still fades");
    }

    #[test]
    fn fades_from_dry_is_true_only_during_the_dry_fade() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let rt_status = RtStatusFlags::new();
        {
            let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
            let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
            let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
            let mut manager = ModelManager::new(
                &engine,
                &mut requests_tx,
                &mut outcomes_rx,
                &mut retired_tx,
                None,
                1.0,
                &rt_status,
            );
            assert!(!manager.fades_from_dry());
            manager.slot.install(synthetic_model("/tmp/early.nam"));
            assert!(!manager.fades_from_dry());
            manager.advance_fade(MODEL_FADE_FRAMES);
            manager.slot.install(synthetic_model("/tmp/next.nam"));
            assert!(
                !manager.fades_from_dry(),
                "a model crossfade is not a dry fade"
            );
        }
        {
            let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
            let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
            let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
            let mut manager = ModelManager::new(
                &engine,
                &mut requests_tx,
                &mut outcomes_rx,
                &mut retired_tx,
                None,
                1.0,
                &rt_status,
            );
            manager.note_rendered_without_model();
            manager.slot.install(synthetic_model("/tmp/late.nam"));
            assert!(manager.fades_from_dry());
            manager.advance_fade(MODEL_FADE_FRAMES / 2);
            assert!(manager.fades_from_dry());
            manager.advance_fade(MODEL_FADE_FRAMES / 2);
            assert!(!manager.fades_from_dry());
        }
    }

    fn facts_named(name: &str) -> crate::nam::model::ModelFacts {
        use crate::nam::model::{FixedText, ModelFacts, TrainingDelay, TrainingDelayWarnings};

        let mut facts = ModelFacts::empty();
        facts.has_metadata = true;
        facts.name = FixedText::from_text(name);
        facts.author = FixedText::from_text("Author");
        facts.gear = FixedText::from_text("Gear");
        facts.kind = FixedText::from_text("amp");
        facts.date = FixedText::from_text("2026-12-03");
        facts.input_dbu = Some(12.0);
        facts.output_dbu = Some(8.0);
        facts.loudness = Some(-18.5);
        facts.training_esr = Some(0.125);
        facts.training_delay = TrainingDelay::Manual(12);
        facts.training_delay_warnings = TrainingDelayWarnings {
            disagreement_too_high: true,
            matches_lookahead: true,
        };
        facts.file_name = FixedText::from_text("stale.nam");
        facts.format = FixedText::from_text(".nam");
        facts.rate_assumed = true;
        facts.quality_steps = 2;
        facts.quality_count = 3;
        facts.input_mult_adj = 1.5;
        facts.output_mult_adj = 0.5;
        facts.calibrate_input = true;
        facts.output_mode = OutputMode::Measured;
        facts.measured_loudness = Some(-17.2);
        facts
    }

    fn assert_facts_are_empty(engine: &EngineShared) {
        let telemetry = &engine.telemetry;
        assert!(!telemetry.model_has_metadata.load(Ordering::Relaxed));
        assert!(!telemetry.model_rate_assumed.load(Ordering::Relaxed));
        assert_eq!(telemetry.model_name.read(), "");
        assert_eq!(telemetry.model_author.read(), "");
        assert_eq!(telemetry.model_gear.read(), "");
        assert_eq!(telemetry.model_kind.read(), "");
        assert_eq!(telemetry.model_date.read(), "");
        assert!(f32::from_bits(telemetry.model_input_dbu.load(Ordering::Relaxed)).is_nan());
        assert!(f32::from_bits(telemetry.model_output_dbu.load(Ordering::Relaxed)).is_nan());
        assert!(f32::from_bits(telemetry.model_loudness.load(Ordering::Relaxed)).is_nan());
        let measured = telemetry.model_measured_loudness.load(Ordering::Relaxed);
        assert!(f32::from_bits(measured).is_nan());
        assert!(f32::from_bits(telemetry.model_training_esr.load(Ordering::Relaxed)).is_nan());
        assert_eq!(telemetry.model_training_delay.load(Ordering::Relaxed), 0);
        assert_eq!(
            telemetry
                .model_training_delay_samples
                .load(Ordering::Relaxed),
            0
        );
        assert!(!telemetry
            .model_training_delay_disagreement
            .load(Ordering::Relaxed));
        assert!(!telemetry
            .model_training_delay_lookahead
            .load(Ordering::Relaxed));
        assert_eq!(telemetry.model_file_name.read(), "");
        assert_eq!(telemetry.model_format.read(), "");
        assert_eq!(telemetry.model_quality_steps.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.model_quality_count.load(Ordering::Relaxed), 0);
        assert_eq!(
            f32::from_bits(telemetry.model_input_mult_adj.load(Ordering::Relaxed)),
            1.0
        );
        assert_eq!(
            f32::from_bits(telemetry.model_output_mult_adj.load(Ordering::Relaxed)),
            1.0
        );
        assert!(!telemetry.model_calibrate_input.load(Ordering::Relaxed));
        assert_eq!(
            telemetry.model_output_mode.load(Ordering::Relaxed),
            OutputMode::Raw.to_u32()
        );
    }

    #[test]
    fn failed_load_without_a_current_model_clears_the_published_facts() {
        use crate::nam::model::FixedText;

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

        publish_facts(&engine.telemetry, &facts_named("Published"));
        assert_eq!(engine.telemetry.model_name.read(), "Published");

        assert!(outcomes_tx
            .push(LoadOutcome::Failed {
                kind: LoadKind::User,
                message: FixedText::from_text("bad model"),
            })
            .is_ok());
        manager.poll(&engine, 128);

        assert_eq!(engine.telemetry.model_state(), ModelState::Failed);
        assert_facts_are_empty(&engine);
    }

    #[test]
    fn starting_without_a_model_clears_stale_published_facts() {
        let engine = EngineShared::new();
        publish_facts(&engine.telemetry, &facts_named("Stale"));
        assert_eq!(engine.telemetry.model_name.read(), "Stale");

        let (mut requests_tx, _requests_rx) = SpscQueue::<LoadRequest, 8>::new().split();
        let (_outcomes_tx, mut outcomes_rx) = SpscQueue::<LoadOutcome, 4>::new().split();
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<LoadedNam>, 8>::new().split();
        let rt_status = RtStatusFlags::new();
        let _manager = ModelManager::new(
            &engine,
            &mut requests_tx,
            &mut outcomes_rx,
            &mut retired_tx,
            None,
            1.0,
            &rt_status,
        );

        assert_eq!(engine.telemetry.model_state(), ModelState::None);
        assert_facts_are_empty(&engine);
    }

    /// A 44.1 kHz model on a 48 kHz host: its chain is the resampler alone.
    fn resampled_model(path: &str) -> Box<LoadedNam> {
        use neural_amp_modeler_rs::dsp::resampler::NamResampler;

        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0],
            "sample_rate":44100}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic 44.1 kHz model");
        let model = pair.model_l.take().expect("model");
        let resampler = NamResampler::new(48_000, 44_100).expect("resampler");
        Box::new(
            LoadedNam::for_test(model, 44_100, None, Path::new(path)).with_resampler(resampler, 7),
        )
    }

    fn oversampled_model() -> Box<LoadedNam> {
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models/wavenet_small.nam");
        let system = SystemSnapshot::capture();
        let mut pair =
            load_and_build_model(&path, &system, false, LoadOptions::default()).expect("model");
        let model = pair.model_l.take().expect("mono model");
        Box::new(LoadedNam::for_test(model, 48_000, None, &path).with_oversampling(1))
    }

    #[test]
    fn dry_delay_follows_the_slower_chain_during_a_crossfade() {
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
        assert_eq!(manager.dry_delay_latency(), 0);

        // First a model at 2x: its chain is the oversampling filters.
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(oversampled_model()))
            .is_ok());
        manager.poll(&engine, 128);
        // Then a 44.1 kHz model: its chain is the 7-frame resampler. The
        // oversampled model fades out over 480 frames.
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(resampled_model("/tmp/resampled.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert!(manager.fade_state().is_some(), "the models crossfade");

        // The slower chain is the oversampled one, not the resampler.
        assert_eq!(manager.dry_delay_latency(), 12);

        manager.advance_fade(MODEL_FADE_FRAMES);
        assert!(manager.fade_state().is_none(), "the crossfade is over");
        // Only the resampled chain remains.
        assert_eq!(manager.dry_delay_latency(), 7);
        assert_eq!(manager.oversampling(), (0, 0));
    }

    #[test]
    fn dry_delay_follows_the_slower_chain_when_the_resampled_model_fades_out() {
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

        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(resampled_model("/tmp/resampled.nam")))
            .is_ok());
        manager.poll(&engine, 128);
        assert!(outcomes_tx
            .push(LoadOutcome::Loaded(oversampled_model()))
            .is_ok());
        manager.poll(&engine, 128);
        assert!(manager.fade_state().is_some(), "the models crossfade");

        // The resampled model fades out while the oversampled one is current.
        assert_eq!(manager.dry_delay_latency(), 12);

        manager.advance_fade(MODEL_FADE_FRAMES);
        assert!(manager.fade_state().is_none(), "the crossfade is over");
        // Only the oversampled chain remains.
        assert_eq!(manager.dry_delay_latency(), 12);
        assert_eq!(manager.oversampling(), (1, 12));
    }

    #[test]
    fn observing_an_unchanged_user_quality_keeps_the_backoff_and_the_hold() {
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
        assert!(governor.backoff_remaining(start) > 0);
        let changed_at = governor.last_change;
        governor.observe_user(1.0, start + Duration::from_secs(1));
        assert!(governor
            .backoff
            .is_blocked(1.0, start + Duration::from_secs(1)));
        assert_eq!(governor.last_change, changed_at);
        assert!(!governor.suppress_failure);

        let mut governor = QualityGovernor::new(0.0);
        governor.observe_user(QUALITY_EPSILON, start);
        assert_eq!(governor.last_user.to_bits(), 0.0f32.to_bits());
        assert!(!governor.suppress_failure);
    }

    #[test]
    fn adaptive_mode_changes_clear_the_backoff_and_repeated_modes_keep_it() {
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
        assert!(governor.backoff_remaining(start) > 0);
        governor.select(
            1.0,
            0.25,
            AdaptiveComputeMode::Aggressive,
            true,
            false,
            start + Duration::from_secs(1),
        );
        assert!(governor.backoff_remaining(start + Duration::from_secs(1)) > 0);
        governor.select(
            1.0,
            0.25,
            AdaptiveComputeMode::Conservative,
            true,
            false,
            start + Duration::from_secs(2),
        );
        assert_eq!(
            governor.backoff_remaining(start + Duration::from_secs(2)),
            0
        );
    }

    #[test]
    fn an_unsupported_model_keeps_its_change_time_when_the_user_quality_is_unchanged() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(0.8);
        assert_eq!(
            governor.select(0.8, 0.25, AdaptiveComputeMode::Off, false, false, start),
            0.8
        );
        assert_eq!(governor.last_change, None);

        let mut governor = QualityGovernor::new(0.0);
        assert_eq!(
            governor.select(
                QUALITY_EPSILON,
                0.25,
                AdaptiveComputeMode::Off,
                false,
                false,
                start
            ),
            0.0
        );
        assert_eq!(governor.last_change, None);
    }

    #[test]
    fn turning_adaptive_off_keeps_the_change_time_when_the_user_quality_is_unchanged() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(0.8);
        assert_eq!(
            governor.select(0.8, 0.25, AdaptiveComputeMode::Off, true, false, start),
            0.8
        );
        assert_eq!(governor.last_change, None);

        let mut governor = QualityGovernor::new(0.0);
        assert_eq!(
            governor.select(
                QUALITY_EPSILON,
                0.25,
                AdaptiveComputeMode::Off,
                true,
                false,
                start
            ),
            0.0
        );
        assert_eq!(governor.last_change, None);
    }

    #[test]
    fn selecting_the_current_or_within_epsilon_quality_does_not_start_a_hold() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(0.5);
        assert_eq!(
            governor.select(
                1.0,
                0.5,
                AdaptiveComputeMode::Aggressive,
                true,
                false,
                start
            ),
            0.5
        );
        assert_eq!(governor.last_change, None);

        let mut governor = QualityGovernor::new(0.5);
        let rise = 0.5f32 + QUALITY_EPSILON;
        assert_eq!(
            governor.select(
                1.0,
                rise,
                AdaptiveComputeMode::Aggressive,
                true,
                false,
                start
            ),
            0.5
        );
        assert_eq!(governor.last_change, None);
    }

    #[test]
    fn a_quality_drop_of_exactly_epsilon_is_not_a_descent() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        let desired = 1.0f32 - QUALITY_EPSILON;
        assert_eq!(
            governor.select(
                1.0,
                desired,
                AdaptiveComputeMode::Aggressive,
                true,
                false,
                start
            ),
            1.0
        );
        assert_eq!(governor.last_change, None);
        assert_eq!(governor.backoff_remaining(start), 0);
    }

    #[test]
    fn a_manual_lock_descent_does_not_record_a_backoff() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        assert_eq!(
            governor.select(1.0, 0.25, AdaptiveComputeMode::Off, true, true, start),
            0.25
        );
        assert_eq!(governor.backoff_remaining(start), 0);
    }

    #[test]
    fn a_user_quality_change_suppresses_the_descent_backoff() {
        let start = Instant::now();
        let mut governor = QualityGovernor::new(1.0);
        governor.observe_user(0.5, start);
        assert_eq!(
            governor.select(
                0.5,
                0.25,
                AdaptiveComputeMode::Aggressive,
                true,
                false,
                start
            ),
            0.25
        );
        assert_eq!(governor.backoff_remaining(start), 0);
    }

    #[test]
    fn poll_quality_publishes_each_adaptive_state_and_off_for_unsupported_models() {
        for (updates, expected_state, expected_code) in [
            (0usize, AdaptiveState::Full, 0u8),
            (3, AdaptiveState::Reduced, 1),
            (6, AdaptiveState::Minimal, 2),
        ] {
            let engine = EngineShared::new();
            engine.loader_alive.store(true, Ordering::Release);
            let mut queues = TestQueues::new();
            let rt_status = RtStatusFlags::new();
            let mut model = synthetic_model("/tmp/state.nam");
            model.supports_quality = true;
            let mut manager = manager_with(
                &engine,
                &mut queues.requests_tx,
                &mut queues.outcomes_rx,
                &mut queues.retired_tx,
                &rt_status,
                Some(model),
            );
            manager
                .adaptive
                .set_mode(AdaptiveComputeMode::Aggressive, &rt_status);
            for _ in 0..updates {
                manager
                    .adaptive
                    .update(120_000, 100_000, 48_000, &rt_status);
            }
            engine
                .controls
                .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
            engine.controls.set_quality(1.0);
            engine.telemetry.last_process_ns.store(0, Ordering::Relaxed);
            manager.poll_quality(&engine, 128);
            assert_eq!(manager.adaptive.state(), expected_state);
            assert_eq!(
                engine.telemetry.adaptive_state.load(Ordering::Relaxed),
                expected_code
            );
        }

        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let model = synthetic_model("/tmp/fixed-state.nam");
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine
            .controls
            .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
        engine.controls.set_quality(1.0);
        engine.telemetry.last_process_ns.store(0, Ordering::Relaxed);
        manager.poll_quality(&engine, 128);
        assert_eq!(
            engine.telemetry.adaptive_state.load(Ordering::Relaxed),
            ADAPTIVE_STATE_OFF
        );
    }

    #[test]
    fn poll_quality_does_not_run_the_adaptive_fsm_for_unsupported_models() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let model = synthetic_model("/tmp/fixed-fsm.nam");
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine
            .controls
            .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
        engine.controls.set_quality(1.0);
        engine
            .telemetry
            .last_process_ns
            .store(2_000_000, Ordering::Relaxed);
        for _ in 0..3 {
            manager.poll_quality(&engine, 128);
        }
        assert_eq!(manager.adaptive.state(), AdaptiveState::Full);
        assert_eq!(
            engine.telemetry.adaptive_state.load(Ordering::Relaxed),
            ADAPTIVE_STATE_OFF
        );
    }

    /// Without the amp, a block is cheap whatever the amp costs.
    #[test]
    fn poll_quality_ignores_the_blocks_where_the_amp_is_stopped() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut model = synthetic_model("/tmp/stopped.nam");
        model.supports_quality = true;
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine
            .controls
            .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
        engine
            .telemetry
            .last_process_ns
            .store(4_000_000, Ordering::Relaxed);
        engine.telemetry.set_gate_state(GateState::AmpStopped);
        for _ in 0..8 {
            manager.poll_quality(&engine, 128);
        }
        assert_eq!(manager.adaptive.state(), AdaptiveState::Full);
        engine.telemetry.set_gate_state(GateState::Closed);
        for _ in 0..8 {
            manager.poll_quality(&engine, 128);
        }
        assert_ne!(manager.adaptive.state(), AdaptiveState::Full);
    }

    fn loaded_a2(engine: &EngineShared) -> Box<LoadedNam> {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/models/a2.nam");
        engine.loader_running.store(true, Ordering::Release);
        let request = LoadRequest {
            path: ModelPath::from_path(Path::new(path)).expect("path"),
            quality: 1.0,
            kind: LoadKind::User,
            calibrate_input: false,
            output_mode: OutputMode::Raw,
            interface_dbu: 12.0,
            oversample: 0,
            layers: 0,
            choices: LoadChoices {
                live_quality: true,
                ..Default::default()
            },
        };
        let system = neural_amp_modeler_rs::prelude::SystemSnapshot::capture();
        let block = crate::audio::MAX_MODEL_BLOCK;
        match crate::nam::loader::load_model_blocking(&system, engine, request, 48_000, block) {
            LoadOutcome::Loaded(loaded) => loaded,
            LoadOutcome::Failed { message, .. } => panic!("{}", message.display()),
        }
    }

    /// At once and without a load, even with the loader gone; a model that has
    /// to be built again still goes through the loader, after the wait.
    #[test]
    fn a_live_quality_change_needs_no_loader() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let model = loaded_a2(&engine);
        let costs = [model.size_costs[0].1, model.size_costs[1].1];
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        manager.quality_disabled = true;
        engine.controls.set_quality(0.2);
        manager.poll_quality(&engine, 128);
        let applied = || f32::from_bits(engine.telemetry.applied_quality.load(Ordering::Relaxed));
        let playing = |manager: &ModelManager<'_>| manager.current().expect("a model").quality;
        assert_eq!(playing(&manager), 1.0, "RELOAD waits for the loader");

        engine.controls.set_quality_live(true);
        manager.poll_quality(&engine, 128);
        assert_eq!((playing(&manager), applied()), (0.2, 0.2));
        assert_eq!(engine.telemetry.model_cost_ns(), costs[0]);
        engine.controls.set_quality(0.9);
        manager.poll_quality(&engine, 128);
        assert_eq!((playing(&manager), applied()), (0.9, 0.9));
        assert_eq!(engine.telemetry.model_cost_ns(), costs[1]);
        assert!(manager.quality_change_at.is_none() && !manager.load_in_progress);
        // The end of the change counts down without adaptive quality too; a
        // step within the same size does not start another one.
        let left = manager.quality_settles_in;
        engine.controls.set_quality(0.8);
        manager.poll_quality(&engine, 128);
        assert_eq!((playing(&manager), applied()), (0.8, 0.8));
        assert_eq!(manager.quality_settles_in, left - 128);

        // `synthetic_model` is a single network.
        let mut other = synthetic_model("/tmp/one-network.nam");
        other.supports_quality = true;
        manager.quality_disabled = false;
        manager.slot.install(other);
        engine.controls.set_quality(0.5);
        manager.poll_quality(&engine, 128);
        assert!(manager.quality_change_at.is_some(), "it waits");
        assert_eq!(playing(&manager), 1.0);
        drop(manager);
        assert!(queues.requests_rx.pop().is_none());
    }

    /// Two sizes run during the change: what it costs says nothing of the new
    /// one, and must not send the quality lower still.
    #[test]
    fn adaptive_quality_waits_for_the_end_of_a_live_change() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let model = loaded_a2(&engine);
        let frames = model.quality_change_frames(48_000);
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine.controls.set_quality_live(true);
        engine
            .controls
            .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
        let overload = &engine.telemetry.last_process_ns;
        overload.store(4_000_000, Ordering::Relaxed);
        let mut blocks = 0;
        while manager.current().expect("a model").quality == 1.0 {
            manager.poll_quality(&engine, 128);
            blocks += 1;
            assert!(blocks < 10, "the change comes with the overload");
        }
        assert_eq!(manager.quality_settles_in, frames);
        for _ in 0..frames.div_ceil(128) {
            assert_eq!(manager.adaptive.state(), AdaptiveState::Full);
            manager.poll_quality(&engine, 128);
        }
        assert_eq!(manager.quality_settles_in, 0);
        assert_eq!(manager.adaptive.state(), AdaptiveState::Full);
        let listens = (0..10).any(|_| {
            manager.poll_quality(&engine, 128);
            manager.adaptive.state() != AdaptiveState::Full
        });
        assert!(listens, "then it listens again");
    }

    #[test]
    fn poll_quality_degrades_the_model_after_three_overload_polls() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut model = synthetic_model("/tmp/overload.nam");
        model.supports_quality = true;
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine
            .controls
            .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
        engine.controls.set_quality(1.0);
        engine
            .telemetry
            .last_process_ns
            .store(2_000_000, Ordering::Relaxed);
        for _ in 0..2 {
            manager.poll_quality(&engine, 128);
            assert_eq!(manager.adaptive.state(), AdaptiveState::Full);
        }
        manager.poll_quality(&engine, 128);
        assert_eq!(manager.adaptive.state(), AdaptiveState::Reduced);
    }

    #[test]
    fn poll_quality_stays_full_below_the_overload_threshold() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut model = synthetic_model("/tmp/underload.nam");
        model.supports_quality = true;
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine
            .controls
            .set_adaptive_mode(AdaptiveComputeMode::Aggressive);
        engine.controls.set_quality(1.0);
        engine
            .telemetry
            .last_process_ns
            .store(1_000_000, Ordering::Relaxed);
        for _ in 0..3 {
            manager.poll_quality(&engine, 128);
        }
        assert_eq!(manager.adaptive.state(), AdaptiveState::Full);
    }

    #[test]
    fn poll_quality_reports_an_unadjustable_quality_once_only_when_it_differs() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let model = synthetic_model("/tmp/fixed-quality.nam");
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine.controls.set_adaptive_mode(AdaptiveComputeMode::Off);
        engine.controls.set_quality(1.0);
        engine.telemetry.model_message.clear();
        manager.poll_quality(&engine, 128);
        assert_eq!(engine.telemetry.model_message.read(), "");
        assert!(!manager.quality_notice_shown);

        engine.controls.set_quality(0.5);
        manager.poll_quality(&engine, 128);
        assert_eq!(
            engine.telemetry.model_message.read(),
            "quality is not adjustable for this model"
        );
        assert!(manager.quality_notice_shown);

        engine.controls.set_quality(0.25);
        engine.telemetry.model_message.clear();
        manager.poll_quality(&engine, 128);
        assert_eq!(
            engine.telemetry.model_message.read(),
            "",
            "the notice is shown once"
        );
    }

    #[test]
    fn poll_quality_hides_the_unadjustable_notice_at_the_epsilon_boundary() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut model = synthetic_model("/tmp/fixed-boundary.nam");
        model.quality = 0.0;
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine.controls.set_adaptive_mode(AdaptiveComputeMode::Off);
        engine.controls.set_quality(QUALITY_EPSILON);
        engine.telemetry.model_message.clear();
        manager.poll_quality(&engine, 128);
        assert_eq!(
            engine.telemetry.model_message.read(),
            "",
            "a difference of exactly epsilon is not a difference"
        );
        assert!(!manager.quality_notice_shown);
    }

    #[test]
    fn poll_quality_waits_while_quality_is_disabled_or_a_load_is_in_progress() {
        for (load_in_progress, quality_disabled) in [(false, true), (true, false)] {
            let engine = EngineShared::new();
            engine.loader_alive.store(true, Ordering::Release);
            let mut queues = TestQueues::new();
            let rt_status = RtStatusFlags::new();
            let mut model = synthetic_model("/tmp/blocked-quality.nam");
            model.supports_quality = true;
            let mut manager = manager_with(
                &engine,
                &mut queues.requests_tx,
                &mut queues.outcomes_rx,
                &mut queues.retired_tx,
                &rt_status,
                Some(model),
            );
            engine.controls.set_adaptive_mode(AdaptiveComputeMode::Off);
            engine.controls.set_quality(0.5);
            manager.load_in_progress = load_in_progress;
            manager.quality_disabled = quality_disabled;
            manager.observed_quality = 0.5;
            manager.quality_change_at =
                Some(Instant::now() - QUALITY_DEBOUNCE - Duration::from_millis(1));
            manager.poll_quality(&engine, 128);
            assert!(queues.requests_rx.pop().is_none());
            assert_eq!(manager.quality_change_at, None);
        }
    }

    #[test]
    fn poll_quality_does_nothing_when_the_applied_quality_matches() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut model = synthetic_model("/tmp/matching-quality.nam");
        model.quality = 0.5;
        model.supports_quality = true;
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine.controls.set_adaptive_mode(AdaptiveComputeMode::Off);
        engine.controls.set_quality(0.5);
        manager.observed_quality = 0.5;
        manager.quality_change_at = None;
        manager.poll_quality(&engine, 128);
        assert!(queues.requests_rx.pop().is_none());
        assert_eq!(manager.quality_change_at, None);
    }

    #[test]
    fn quality_reload_after_the_debounce_is_not_reset_by_an_unchanged_effective_quality() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut model = synthetic_model("/tmp/debounced-quality.nam");
        model.supports_quality = true;
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine.controls.set_adaptive_mode(AdaptiveComputeMode::Off);
        engine.controls.set_quality(0.5);
        manager.observed_quality = 0.5;
        manager.quality_change_at =
            Some(Instant::now() - QUALITY_DEBOUNCE - Duration::from_millis(1));
        manager.poll_quality(&engine, 128);
        let request = queues
            .requests_rx
            .pop()
            .expect("the reload after the debounce");
        assert_eq!(request.kind, LoadKind::Quality);
        assert_eq!(request.quality.to_bits(), 0.5f32.to_bits());
        assert_eq!(request.path.display(), "/tmp/debounced-quality.nam");
        assert_eq!(manager.quality_change_at, None);
    }

    #[test]
    fn quality_reload_at_the_observed_quality_epsilon_is_not_reset() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut model = synthetic_model("/tmp/epsilon-quality.nam");
        model.supports_quality = true;
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine.controls.set_adaptive_mode(AdaptiveComputeMode::Off);
        engine.controls.set_quality(0.0);
        manager.observed_quality = QUALITY_EPSILON;
        manager.quality_change_at =
            Some(Instant::now() - QUALITY_DEBOUNCE - Duration::from_millis(1));
        manager.poll_quality(&engine, 128);
        let request = queues
            .requests_rx
            .pop()
            .expect("a difference of exactly epsilon is not a new observation");
        assert_eq!(request.kind, LoadKind::Quality);
        assert_eq!(request.quality.to_bits(), 0.0f32.to_bits());
    }

    #[test]
    fn poll_quality_reports_a_stopped_loader_and_disables_quality() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut model = synthetic_model("/tmp/stopped-quality.nam");
        model.supports_quality = true;
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine.controls.set_adaptive_mode(AdaptiveComputeMode::Off);
        engine.controls.set_quality(0.5);
        manager.observed_quality = 0.5;
        manager.quality_change_at =
            Some(Instant::now() - QUALITY_DEBOUNCE - Duration::from_millis(1));
        engine.loader_alive.store(false, Ordering::Release);
        manager.poll_quality(&engine, 128);
        assert_eq!(
            engine.telemetry.model_message.read(),
            "quality change failed: loader thread stopped"
        );
        assert!(manager.quality_disabled);
        assert_eq!(manager.quality_change_at, None);
        assert!(queues.requests_rx.pop().is_none());
    }

    #[test]
    fn a_live_loader_is_not_reported_as_stopped() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            None,
        );
        engine.telemetry.notice.clear();
        manager.poll(&engine, 128);
        assert!(engine.telemetry.loader_alive.load(Ordering::Relaxed));
        assert_eq!(engine.telemetry.notice.read(), "");
        assert!(!manager.loader_warning);
    }

    #[test]
    fn a_stopped_loader_is_reported_and_fails_a_load_in_progress() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            None,
        );
        let path = ModelPath::from_path(Path::new("/tmp/stopped.nam")).expect("path");
        assert!(manager.request(&engine, path, 1.0, LoadKind::User));
        assert!(queues.requests_rx.pop().is_some());
        engine.loader_alive.store(false, Ordering::Release);
        engine.telemetry.notice.clear();
        engine.telemetry.model_failures.store(0, Ordering::Relaxed);
        manager.poll(&engine, 128);
        assert!(!engine.telemetry.loader_alive.load(Ordering::Relaxed));
        assert_eq!(
            engine.telemetry.notice.read(),
            "loader thread stopped: models unavailable"
        );
        assert_eq!(
            engine.telemetry.model_message.read(),
            "failed: loader thread stopped"
        );
        assert_eq!(engine.telemetry.model_state(), ModelState::Failed);
        assert_eq!(engine.telemetry.model_failures.load(Ordering::Relaxed), 1);
        assert!(!manager.load_in_progress);
        assert!(manager.loader_warning);
        manager.poll(&engine, 128);
        assert_eq!(
            engine.telemetry.model_failures.load(Ordering::Relaxed),
            1,
            "the stopped loader is reported once"
        );
    }

    #[test]
    fn a_stopped_loader_keeps_the_playing_model_active_in_the_header() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let model = synthetic_model("/tmp/playing-stopped.nam");
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        manager.load_in_progress = true;
        engine.loader_alive.store(false, Ordering::Release);
        manager.check_loader(&engine);
        assert_eq!(engine.telemetry.model_state(), ModelState::Active);
        assert_eq!(
            engine.telemetry.model_message.read(),
            "failed: loader thread stopped"
        );
    }

    #[test]
    fn a_failed_quality_reload_disables_quality_but_other_failures_do_not() {
        for (kind, expected_disabled) in [
            (LoadKind::Quality, true),
            (LoadKind::User, false),
            (LoadKind::GainSwitches, false),
        ] {
            let engine = EngineShared::new();
            engine.loader_alive.store(true, Ordering::Release);
            let mut queues = TestQueues::new();
            let rt_status = RtStatusFlags::new();
            let model = synthetic_model("/tmp/failed-kind.nam");
            let mut manager = manager_with(
                &engine,
                &mut queues.requests_tx,
                &mut queues.outcomes_rx,
                &mut queues.retired_tx,
                &rt_status,
                Some(model),
            );
            manager.quality_disabled = false;
            manager.quality_change_at = Some(Instant::now());
            assert!(queues
                .outcomes_tx
                .push(LoadOutcome::Failed {
                    kind,
                    message: crate::nam::model::FixedText::from_text("failed"),
                })
                .is_ok());
            manager.poll(&engine, 128);
            assert_eq!(manager.quality_disabled, expected_disabled, "{kind:?}");
            assert_eq!(manager.quality_change_at, None, "{kind:?}");
        }
    }

    #[test]
    fn request_user_load_clears_quality_notices_when_the_request_is_accepted() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            None,
        );
        manager.quality_disabled = true;
        manager.quality_notice_shown = true;
        let path = ModelPath::from_path(Path::new("/tmp/user-load.nam")).expect("path");
        manager.request_user_load(&engine, path);
        let request = queues.requests_rx.pop().expect("the user request");
        assert_eq!(request.kind, LoadKind::User);
        assert!(!manager.quality_disabled);
        assert!(!manager.quality_notice_shown);
    }

    #[test]
    fn a_request_without_a_live_loader_reports_the_stopped_loader() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            None,
        );
        engine.loader_alive.store(false, Ordering::Release);
        engine.telemetry.model_failures.store(0, Ordering::Relaxed);
        let path = ModelPath::from_path(Path::new("/tmp/dead-loader.nam")).expect("path");
        assert!(!manager.request(&engine, path, 1.0, LoadKind::User));
        assert_eq!(
            engine.telemetry.model_message.read(),
            "failed: loader thread stopped"
        );
        assert_eq!(engine.telemetry.model_state(), ModelState::Failed);
        assert_eq!(engine.telemetry.model_failures.load(Ordering::Relaxed), 1);
        assert!(queues.requests_rx.pop().is_none());
        assert!(!manager.load_in_progress);

        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let model = synthetic_model("/tmp/dead-loader-current.nam");
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            Some(model),
        );
        engine.loader_alive.store(false, Ordering::Release);
        let path = ModelPath::from_path(Path::new("/tmp/dead-loader-next.nam")).expect("path");
        assert!(!manager.request(&engine, path, 1.0, LoadKind::User));
        assert_eq!(engine.telemetry.model_state(), ModelState::Active);
    }

    #[test]
    fn a_full_request_queue_reports_the_full_queue() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        let rt_status = RtStatusFlags::new();
        let path = ModelPath::from_path(Path::new("/tmp/queue-full.nam")).expect("path");
        let request = LoadRequest {
            choices: Default::default(),
            path,
            quality: 1.0,
            kind: LoadKind::User,
            calibrate_input: true,
            output_mode: OutputMode::Normalized,
            interface_dbu: 12.0,
            oversample: 0,
            layers: 0,
        };
        for _ in 0..7 {
            assert!(queues.requests_tx.push(request).is_ok());
        }
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            None,
        );
        engine.telemetry.model_failures.store(0, Ordering::Relaxed);
        assert!(!manager.request(&engine, path, 1.0, LoadKind::User));
        assert_eq!(
            engine.telemetry.model_message.read(),
            "failed: load queue full"
        );
        assert_eq!(engine.telemetry.model_state(), ModelState::Failed);
        assert!(!manager.load_in_progress);
        assert_eq!(manager.pending_load_kind, None);
        assert_eq!(engine.telemetry.model_failures.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn parked_models_move_to_the_retired_queue_when_it_has_room() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<LoadedNam>, 2>::new().split();
        assert!(retired_tx.push(synthetic_model("/tmp/fill.nam")).is_ok());
        let mut slot = ModelSlot::new(&mut retired_tx);
        for index in 0..3 {
            slot.install(synthetic_model(&format!("/tmp/m{index}.nam")));
        }
        slot.advance_fade(MODEL_FADE_FRAMES);
        assert!(
            slot.parking.iter().all(Option::is_some),
            "the full queue parked both retirements"
        );
        assert!(retired_rx.pop().is_some(), "free one queue slot");
        slot.drain_parking();
        let moved = retired_rx
            .pop()
            .expect("the first parked model moved to the queue");
        assert_eq!(moved.path.display(), "/tmp/m0.nam");
        assert!(slot.parking[0].is_none());
        assert!(slot.parking[1].is_some());
        assert!(retired_rx.pop().is_none(), "the slot is free");
        slot.drain_parking();
        let moved = retired_rx
            .pop()
            .expect("the second parked model moved to the queue");
        assert_eq!(moved.path.display(), "/tmp/m1.nam");
        assert!(slot.parking.iter().all(Option::is_none));
    }

    #[test]
    fn manager_reports_parked_model_leaks() {
        let engine = EngineShared::new();
        engine.loader_alive.store(true, Ordering::Release);
        let mut queues = TestQueues::new();
        for index in 0..7 {
            assert!(queues
                .retired_tx
                .push(synthetic_model(&format!("/tmp/p{index}.nam")))
                .is_ok());
        }
        let rt_status = RtStatusFlags::new();
        let mut manager = manager_with(
            &engine,
            &mut queues.requests_tx,
            &mut queues.outcomes_rx,
            &mut queues.retired_tx,
            &rt_status,
            None,
        );
        for index in 0..5 {
            manager
                .slot
                .install(synthetic_model(&format!("/tmp/q{index}.nam")));
            manager.advance_fade(MODEL_FADE_FRAMES);
        }
        assert_eq!(manager.parking_leaks(), 2);
    }
}
