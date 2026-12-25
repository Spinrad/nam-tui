//! What Enter and the left and right arrows do on each page.

use crossterm::event::KeyModifiers;
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};

use crate::nam::{MAX_INTERFACE_DBU, MIN_INTERFACE_DBU};
use crate::ui::{adaptive_label, os_label, slim_label, App, Page};

impl App {
    pub(super) fn activate_page(&mut self) {
        match (self.page, self.selected_control) {
            (Page::Amp, 3) => {
                let bypass = self.engine.controls.bypass();
                self.engine.controls.set_bypass(!bypass);
            }
            (Page::Amp, 4) => self.toggle_calibrate_input(),
            (Page::Amp, 5) => self.toggle_normalise_output(),
            (Page::Dsp, 0) => {
                let enabled = self.engine.controls.gate_enabled();
                self.engine.controls.set_gate_enabled(!enabled);
                self.status = format!("Gate: {}", if enabled { "off" } else { "on" });
            }
            (Page::Dsp, 5) => {
                let fast = self.engine.controls.activation_fast();
                self.engine.controls.set_activation_fast(!fast);
                self.status = format!("Activation: {}", if fast { "Standard" } else { "Fast" });
            }
            (Page::Dsp, 6) => {
                let next = (self.engine.controls.oversample() + 1) % 3;
                self.engine.controls.set_oversample(next);
                self.status = format!("Oversampling: {}", os_label(next));
            }
            (Page::Dsp, 7) => {
                let next = match self.engine.controls.adaptive_mode() {
                    AdaptiveComputeMode::Off => AdaptiveComputeMode::Conservative,
                    AdaptiveComputeMode::Conservative => AdaptiveComputeMode::Aggressive,
                    _ => AdaptiveComputeMode::Off,
                };
                self.engine.controls.set_adaptive_mode(next);
                self.status = format!("Adaptive quality: {}", adaptive_label(next));
            }
            (Page::Dsp, 8) => {
                let next = match self.engine.controls.slim_override() {
                    SlimOverride::Auto => SlimOverride::ForceFull,
                    SlimOverride::ForceFull => SlimOverride::ForceLite,
                    _ => SlimOverride::Auto,
                };
                self.engine.controls.set_slim_override(next);
                self.status = format!("Quality lock: {}", slim_label(next));
            }
            (Page::Cabinet, 0) => self.open_ir_selector(),
            (Page::Cabinet, 1) => {
                let enabled = self.engine.controls.cab_enabled();
                if self.cab_path.is_some() {
                    self.engine.controls.set_cab_enabled(!enabled);
                    self.status = format!("Cabinet: {}", if enabled { "off" } else { "on" });
                } else {
                    self.status = "No cabinet loaded: choose an IR.".to_string();
                }
            }
            (Page::Cabinet, 2) => {
                self.cab_normalize = !self.cab_normalize;
                if let Some(path) = self.cab_path.clone() {
                    let enabled = self.engine.controls.cab_enabled();
                    self.load_ir_path(path, self.cab_normalize);
                    self.engine.controls.set_cab_enabled(enabled);
                } else {
                    self.status = format!(
                        "IR normalization: {}",
                        if self.cab_normalize { "yes" } else { "no" }
                    );
                }
            }
            (Page::Cabinet, 3) => self.clear_cab(),
            (Page::Audio, 0) => self.open_device_selector(),
            (Page::Audio, 6) => {
                self.no_rt = !self.no_rt;
                self.audio_dirty = true;
                self.status = format!(
                    "Real-time: {} (press a to apply)",
                    if self.no_rt { "off" } else { "on" }
                );
            }
            (Page::Audio, 7) => {
                self.rt_hardening = !self.rt_hardening;
                self.audio_dirty = true;
                self.status = format!(
                    "RT hardening: {} (press a to apply)",
                    if self.rt_hardening { "on" } else { "off" }
                );
            }
            (Page::Model, 0) => self.open_selector(),
            (Page::Model, 1) => self.reload_models(true),
            (Page::Model, 2) => {
                self.details_open = true;
                self.details_scroll = 0;
            }
            // With `is_empty()` replaced by false, an empty list falls through
            // to the final arm, which opens the same save popup; the two are
            // equivalent. The true mutant is caught by loading a non-empty
            // row 0, and the final arm by an out-of-range selection.
            (Page::Presets, 0) if self.presets.is_empty() => self.open_preset_save(),
            (Page::Presets, _) if self.selected_control < self.presets.len() => {
                self.load_preset(self.selected_control);
            }
            (Page::Presets, _) => self.open_preset_save(),
            _ => {}
        }
    }

    pub(super) fn adjust_page(&mut self, direction: f32, modifiers: KeyModifiers) {
        let fine = modifiers.contains(KeyModifiers::SHIFT);
        match (self.page, self.selected_control) {
            (Page::Amp, 6) => {
                let step = if fine { 0.1 } else { 1.0 } * direction;
                let value = (self.engine.controls.interface_dbu() + step)
                    .clamp(MIN_INTERFACE_DBU, MAX_INTERFACE_DBU);
                let value = (value * 10.0).round() / 10.0;
                self.engine.controls.set_interface_dbu(value);
                self.status = format!(
                    "Interface level: {:.1} dBu",
                    self.engine.controls.interface_dbu()
                );
            }
            (Page::Amp, 0) => {
                let step = if fine { 0.1 } else { 1.0 } * direction;
                let value = (self.engine.controls.input_db() + step).clamp(-20.0, 20.0);
                self.engine.controls.set_input_db(value);
            }
            (Page::Amp, 1) => {
                let step = if fine { 0.1 } else { 1.0 } * direction;
                let value = (self.engine.controls.output_db() + step).clamp(-20.0, 20.0);
                self.engine.controls.set_output_db(value);
            }
            (Page::Amp, 2) => {
                let step = if fine { 0.1 } else { 1.0 } * direction;
                let value = (self.engine.controls.quality() + step).clamp(0.0, 1.0);
                self.engine.controls.set_quality(value);
            }
            (Page::Amp, 3) => {
                let bypass = self.engine.controls.bypass();
                self.engine.controls.set_bypass(!bypass);
            }
            (Page::Amp, 4) => self.toggle_calibrate_input(),
            (Page::Amp, 5) => self.toggle_normalise_output(),
            (Page::Dsp, 0) => {
                let enabled = self.engine.controls.gate_enabled();
                self.engine.controls.set_gate_enabled(!enabled);
                self.status = format!("Gate: {}", if enabled { "off" } else { "on" });
            }
            (Page::Dsp, 1) => {
                let step = if fine { 0.5 } else { 1.0 } * direction;
                self.engine
                    .controls
                    .set_gate_threshold_db(self.engine.controls.gate_threshold_db() + step);
            }
            (Page::Dsp, 2) => {
                let step = if fine { 0.5 } else { 1.0 } * direction;
                self.engine
                    .controls
                    .set_gate_hysteresis_db(self.engine.controls.gate_hysteresis_db() + step);
            }
            (Page::Dsp, 3) => {
                let step = if fine { 1 } else { 10 } * direction as i32;
                let value = self.engine.controls.gate_hold_ms() as i32 + step;
                self.engine
                    .controls
                    .set_gate_hold_ms(value.clamp(0, 500) as u32);
            }
            (Page::Dsp, 4) => {
                let step = if fine { 1 } else { 5 } * direction as i32;
                let value = self.engine.controls.gate_release_ms() as i32 + step;
                self.engine
                    .controls
                    .set_gate_release_ms(value.clamp(1, 200) as u32);
            }
            (Page::Dsp, 5) => {
                let fast = self.engine.controls.activation_fast();
                self.engine.controls.set_activation_fast(!fast);
                self.status = format!("Activation: {}", if fast { "Standard" } else { "Fast" });
            }
            (Page::Dsp, 6) => {
                let next = (self.engine.controls.oversample() + 1) % 3;
                self.engine.controls.set_oversample(next);
                self.status = format!("Oversampling: {}", os_label(next));
            }
            (Page::Dsp, 7) => {
                let next = match self.engine.controls.adaptive_mode() {
                    AdaptiveComputeMode::Off => AdaptiveComputeMode::Conservative,
                    AdaptiveComputeMode::Conservative => AdaptiveComputeMode::Aggressive,
                    _ => AdaptiveComputeMode::Off,
                };
                self.engine.controls.set_adaptive_mode(next);
                self.status = format!("Adaptive quality: {}", adaptive_label(next));
            }
            (Page::Dsp, 8) => {
                let next = match self.engine.controls.slim_override() {
                    SlimOverride::Auto => SlimOverride::ForceFull,
                    SlimOverride::ForceFull => SlimOverride::ForceLite,
                    _ => SlimOverride::Auto,
                };
                self.engine.controls.set_slim_override(next);
                self.status = format!("Quality lock: {}", slim_label(next));
            }
            (Page::Cabinet, 1) => self.activate_page(),
            (Page::Cabinet, 2) => self.activate_page(),
            (Page::Audio, 1) => self.change_period(direction, fine),
            (Page::Audio, 2) => self.change_periods(direction),
            (Page::Audio, 3) => self.change_buffer(direction),
            (Page::Audio, 4) => self.change_channel(direction),
            (Page::Audio, 5) => {
                let step = if fine { 1 } else { 5 } * direction as i32;
                self.rt_priority = (self.rt_priority + step).clamp(1, 99);
                self.audio_dirty = true;
                self.status = format!(
                    "Target RT priority: {} (press a to apply)",
                    self.rt_priority
                );
            }
            (Page::Audio, 6) => self.activate_page(),
            (Page::Audio, 7) => self.activate_page(),
            _ => {}
        }
    }

    fn toggle_calibrate_input(&mut self) {
        let enabled = self.engine.controls.calibrate_input();
        self.engine.controls.set_calibrate_input(!enabled);
        self.status = format!("Calibrate input: {}", if enabled { "off" } else { "on" });
    }

    fn toggle_normalise_output(&mut self) {
        let enabled = self.engine.controls.normalise_output();
        self.engine.controls.set_normalise_output(!enabled);
        self.status = format!("Normalise output: {}", if enabled { "off" } else { "on" });
    }
}
