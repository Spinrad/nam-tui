//! What Enter and the left and right arrows do on the DSP page.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};

use crate::audio::gate::{
    GateKind, GatePosition, MAX_DEPTH_DB, MIN_AUTO_MAX_MS, MIN_DEPTH_DB, MIN_LOW_CUT_HZ,
};
use crate::audio::output::LimiterKind;
use crate::telemetry::EngineState;
use crate::ui::pages::dsp::{quality_change_label, resampler_label, rows, Row};
use crate::ui::{adaptive_label, os_label, slim_label, App};

/// The attack times the arrows go through, in ms.
const ATTACK_STEPS: [f32; 17] = [
    0.1, 0.2, 0.5, 1.0, 2.0, 3.0, 5.0, 7.0, 10.0, 15.0, 20.0, 30.0, 50.0, 100.0, 200.0, 300.0,
    500.0,
];

/// The measurement takes 1.5 s; after that, the audio is not listening.
const NOISE_PATIENCE: Duration = Duration::from_secs(4);

impl App {
    fn dsp_row(&self) -> Option<Row> {
        rows(&self.engine.controls)
            .get(self.selected_control)
            .copied()
    }

    pub(super) fn activate_dsp(&mut self) {
        match self.dsp_row() {
            Some(Row::Threshold) => self.measure_noise(),
            Some(Row::Release) => {
                let automatic = !self.engine.controls.gate_release_auto();
                self.engine.controls.set_gate_release_auto(automatic);
                self.status = if automatic {
                    "Release: AUTO, fast when you stop, slow when a note rings.".to_string()
                } else {
                    format!("Release: {} ms", self.engine.controls.gate_release_ms())
                };
            }
            Some(Row::Layers) => {
                self.engine.controls.set_layers(0);
                self.status = "Layers: all".to_string();
            }
            Some(
                Row::Gate
                | Row::GateType
                | Row::Position
                | Row::Hears
                | Row::Activation
                | Row::Oversampling
                | Row::Resampler
                | Row::AdaptiveQuality
                | Row::QualityLock
                | Row::QualityChange
                | Row::WarmUp
                | Row::DcFilter
                | Row::Limiter,
            ) => self.adjust_dsp(1.0, false),
            _ => {}
        }
    }

    /// Asks for a measurement of the noise, unless the audio does not run.
    fn measure_noise(&mut self) {
        if self.engine.telemetry.engine_state() != EngineState::Running {
            self.status = "The threshold needs the audio to listen: start it first.".to_string();
            return;
        }
        let request = self.engine.controls.request_noise();
        self.noise_measurement = Some((request, Instant::now()));
        self.status = "Hands on the strings, stay quiet for two seconds.".to_string();
    }

    /// Sets the threshold of every gate once the noise is measured.
    pub(super) fn settle_noise_measurement(&mut self, now: Instant) {
        let Some((request, since)) = self.noise_measurement else {
            return;
        };
        let Some(reading) = self.engine.telemetry.noise(request) else {
            if now.saturating_duration_since(since) > NOISE_PATIENCE {
                self.noise_measurement = None;
                self.status = "The audio stopped: the threshold has not changed.".to_string();
            }
            return;
        };
        self.noise_measurement = None;
        if !reading.steady {
            self.status = "Not quiet enough: the threshold has not changed.".to_string();
            return;
        }
        let controls = &self.engine.controls;
        let thresholds = reading.thresholds_db(
            controls.gate_hysteresis_db(),
            controls.gate_classic_hysteresis_db(),
        );
        // The reading is that of the guitar alone.
        let input = if controls.gate_after_input() {
            controls.input_db()
        } else {
            0.0
        };
        controls.set_gate_nam_threshold_db(thresholds.nam_rs + input);
        controls.set_gate_threshold_db(thresholds.nam_tui);
        controls.set_gate_expander_threshold_db(thresholds.expander + input);
        controls.set_gate_eco_threshold_db(thresholds.eco + input);
        controls.set_gate_classic_threshold_db(thresholds.classic + input);
        let threshold = match controls.gate_kind() {
            GateKind::NamRs => controls.gate_nam_threshold_db(),
            GateKind::NamTui => controls.gate_threshold_db(),
            GateKind::Expander => controls.gate_expander_threshold_db(),
            GateKind::Eco => controls.gate_eco_threshold_db(),
            GateKind::Classic => controls.gate_classic_threshold_db(),
        };
        self.status =
            format!("Threshold just above your noise: {threshold:.1} dB, and in every gate.");
    }

    pub(super) fn adjust_dsp(&mut self, direction: f32, fine: bool) {
        let Some(row) = self.dsp_row() else {
            return;
        };
        let controls = &self.engine.controls;
        let up = direction.is_sign_positive();
        match row {
            Row::Gate => {
                let enabled = controls.gate_enabled();
                controls.set_gate_enabled(!enabled);
                self.status = format!("Gate: {}", if enabled { "off" } else { "on" });
            }
            Row::GateType => {
                let kinds = GateKind::ALL.len();
                let step = if up { 1 } else { kinds - 1 };
                let kind = GateKind::ALL[(controls.gate_kind() as usize + step) % kinds];
                controls.set_gate_kind(kind);
                self.status = format!("Gate type: {}", kind.label());
            }
            Row::Threshold => {
                let step = if fine { 0.5 } else { 1.0 } * direction;
                match controls.gate_kind() {
                    GateKind::NamRs => {
                        controls.set_gate_nam_threshold_db(controls.gate_nam_threshold_db() + step);
                    }
                    GateKind::NamTui => {
                        controls.set_gate_threshold_db(controls.gate_threshold_db() + step);
                    }
                    GateKind::Expander => {
                        let threshold = controls.gate_expander_threshold_db() + step;
                        controls.set_gate_expander_threshold_db(threshold);
                    }
                    GateKind::Eco => {
                        controls.set_gate_eco_threshold_db(controls.gate_eco_threshold_db() + step);
                    }
                    GateKind::Classic => {
                        let threshold = controls.gate_classic_threshold_db() + step;
                        controls.set_gate_classic_threshold_db(threshold);
                    }
                }
            }
            Row::Position => {
                let position = match controls.gate_position() {
                    GatePosition::BeforeAmp => GatePosition::AfterAmp,
                    GatePosition::AfterAmp => GatePosition::BeforeAmp,
                };
                controls.set_gate_position(position);
                self.status = format!("Gate position: {}", position.label());
            }
            Row::Hysteresis => {
                let step = if fine { 0.5 } else { 1.0 } * direction;
                if controls.gate_kind() == GateKind::Classic {
                    let hysteresis = controls.gate_classic_hysteresis_db() + step;
                    controls.set_gate_classic_hysteresis_db(hysteresis);
                } else {
                    controls.set_gate_hysteresis_db(controls.gate_hysteresis_db() + step);
                }
            }
            Row::Attack => {
                controls.set_gate_attack_ms(next_attack(controls.gate_attack_ms(), up, fine));
            }
            Row::Hold => {
                let step = if fine { 1 } else { 10 } * direction as i32;
                if controls.gate_kind() == GateKind::Classic {
                    controls
                        .set_gate_classic_hold_ms(stepped(controls.gate_classic_hold_ms(), step));
                } else {
                    controls.set_gate_hold_ms(stepped(controls.gate_hold_ms(), step));
                }
            }
            Row::Fade => {
                let step = if fine { 1 } else { 5 } * direction as i32;
                controls.set_gate_classic_fade_ms(stepped(controls.gate_classic_fade_ms(), step));
            }
            Row::Release if controls.gate_release_auto() => {
                self.status = "Release is automatic: press Enter to set a time.".to_string();
            }
            Row::Release => {
                let value = controls.gate_release_ms();
                let step = match (fine, value) {
                    (true, _) => 1,
                    (false, ..100) => 5,
                    (false, _) => 20,
                };
                controls.set_gate_release_ms(stepped(value, step * direction as i32));
            }
            Row::AutoMax => {
                let step = if fine { 10 } else { 50 } * direction as i32;
                let value = stepped(controls.gate_auto_max_ms(), step);
                controls.set_gate_auto_max_ms(value.max(MIN_AUTO_MAX_MS));
            }
            Row::Depth => {
                let step = if fine { 0.5 } else { 1.0 } * direction;
                let depth = match controls.gate_depth_db() {
                    None if up => Some(MIN_DEPTH_DB),
                    None => None,
                    Some(depth) if depth + step < MIN_DEPTH_DB => None,
                    Some(depth) => Some((depth + step).min(MAX_DEPTH_DB)),
                };
                controls.set_gate_depth_db(depth);
            }
            Row::LowCut => {
                let step = if fine { 1 } else { 10 } * direction as i32;
                let hz = match controls.gate_low_cut_hz() {
                    0 if up => MIN_LOW_CUT_HZ,
                    0 => 0,
                    hz => match stepped(hz, step) {
                        ..MIN_LOW_CUT_HZ => 0,
                        hz => hz,
                    },
                };
                controls.set_gate_low_cut_hz(hz);
            }
            Row::Ratio => {
                let step = if fine { 0.1 } else { 0.5 } * direction;
                let ratio = controls.gate_expander_ratio() + step;
                controls.set_gate_expander_ratio((ratio * 10.0).round() / 10.0);
            }
            Row::Hears => {
                let after_input = !controls.gate_after_input();
                controls.set_gate_after_input(after_input);
                self.status = if after_input {
                    "The gate hears the guitar after the Input gain.".to_string()
                } else {
                    "The gate hears the guitar alone.".to_string()
                };
            }
            row => self.adjust_after_the_gate(row, up),
        }
    }

    /// The lines below those of the gate.
    fn adjust_after_the_gate(&mut self, row: Row, up: bool) {
        let controls = &self.engine.controls;
        match row {
            Row::Activation => {
                let fast = controls.activation_fast();
                controls.set_activation_fast(!fast);
                self.status = format!("Activation: {}", if fast { "Standard" } else { "Fast" });
            }
            Row::Oversampling => {
                let next = (controls.oversample() + 1) % 3;
                controls.set_oversample(next);
                self.status = format!("Oversampling: {}", os_label(next));
            }
            Row::Resampler => {
                let linear = !controls.linear_resampler();
                controls.set_linear_resampler(linear);
                self.status = format!("Resampler: {}", resampler_label(linear));
            }
            Row::AdaptiveQuality => {
                let next = match controls.adaptive_mode() {
                    AdaptiveComputeMode::Off => AdaptiveComputeMode::Conservative,
                    AdaptiveComputeMode::Conservative => AdaptiveComputeMode::Aggressive,
                    _ => AdaptiveComputeMode::Off,
                };
                controls.set_adaptive_mode(next);
                self.status = format!("Adaptive quality: {}", adaptive_label(next));
            }
            Row::QualityLock => {
                let next = match controls.slim_override() {
                    SlimOverride::Auto => SlimOverride::ForceFull,
                    SlimOverride::ForceFull => SlimOverride::ForceLite,
                    _ => SlimOverride::Auto,
                };
                controls.set_slim_override(next);
                self.status = format!("Quality lock: {}", slim_label(next));
            }
            Row::QualityChange => {
                let live = !controls.quality_live();
                controls.set_quality_live(live);
                self.status = format!("Quality change: {}", quality_change_label(live));
            }
            Row::WarmUp => {
                let on = !controls.warm_up();
                controls.set_warm_up(on);
                self.status = format!(
                    "Warm-up: {}, from the next model on",
                    if on { "on" } else { "off" }
                );
            }
            Row::Layers => self.step_layers(up),
            Row::DcFilter => {
                let enabled = controls.dc_filter();
                controls.set_dc_filter(!enabled);
                self.status = format!("DC filter: {}", if enabled { "off" } else { "on" });
            }
            Row::Limiter => {
                let kinds = LimiterKind::ALL.len();
                let next = (controls.limiter() as usize + if up { 1 } else { kinds - 1 }) % kinds;
                let next = LimiterKind::ALL[next];
                controls.set_limiter(next);
                self.status = format!("Limiter: {}", next.label());
            }
            _ => {}
        }
    }

    /// One layer more or less, all of them being one past the last.
    fn step_layers(&mut self, up: bool) {
        let count = &self.engine.telemetry.model_layer_count;
        let count = count.load(Ordering::Relaxed);
        if count == 0 {
            self.status = "This model plays whole: only a WaveNet can skip layers.".to_string();
            return;
        }
        let layers = match self.engine.controls.layers() {
            0 => count,
            layers => layers.min(count),
        };
        let layers = if up {
            layers.saturating_add(1)
        } else {
            layers.saturating_sub(1).max(1)
        };
        let layers = if layers >= count { 0 } else { layers };
        self.engine.controls.set_layers(layers);
        self.status = match layers {
            0 => "Layers: all".to_string(),
            layers => format!("Layers: {layers} of {count}"),
        };
    }
}

fn stepped(value: u32, step: i32) -> u32 {
    value.saturating_add_signed(step)
}

/// The next attack time of the list, or 0.1 ms further with Shift (1 ms from
/// 10 ms on).
fn next_attack(value: f32, up: bool, fine: bool) -> f32 {
    if fine {
        let step = if value >= 10.0 { 1.0 } else { 0.1 };
        let value = if up { value + step } else { value - step };
        return (value * 10.0).round() / 10.0;
    }
    let next = if up {
        ATTACK_STEPS.iter().find(|step| **step > value)
    } else {
        ATTACK_STEPS.iter().rev().find(|step| **step < value)
    };
    next.copied().unwrap_or(value)
}
