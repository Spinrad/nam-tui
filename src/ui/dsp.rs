//! What Enter and the left and right arrows do on the DSP page.

use std::time::{Duration, Instant};

use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};

use crate::audio::gate::{
    GateKind, GatePosition, MAX_DEPTH_DB, MIN_AUTO_MAX_MS, MIN_DEPTH_DB, MIN_LOW_CUT_HZ,
};
use crate::telemetry::EngineState;
use crate::ui::pages::dsp::{rows, Row};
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
            Some(
                Row::Gate
                | Row::GateType
                | Row::Position
                | Row::Activation
                | Row::Oversampling
                | Row::AdaptiveQuality
                | Row::QualityLock,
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

    /// Sets the threshold of both gates once the noise is measured.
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
        let (nam, ours) = reading.thresholds_db(controls.gate_hysteresis_db());
        controls.set_gate_nam_threshold_db(nam);
        controls.set_gate_threshold_db(ours);
        self.status = format!(
            "Threshold just above your noise: NAM-RS {:.1} dB, NAM-TUI {:.1} dB.",
            controls.gate_nam_threshold_db(),
            controls.gate_threshold_db()
        );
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
                let kind = match controls.gate_kind() {
                    GateKind::NamRs => GateKind::NamTui,
                    GateKind::NamTui => GateKind::NamRs,
                };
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
                controls.set_gate_hysteresis_db(controls.gate_hysteresis_db() + step);
            }
            Row::Attack => {
                controls.set_gate_attack_ms(next_attack(controls.gate_attack_ms(), up, fine));
            }
            Row::Hold => {
                let step = if fine { 1 } else { 10 } * direction as i32;
                controls.set_gate_hold_ms(stepped(controls.gate_hold_ms(), step));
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
        }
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
