//! What Enter and the left and right arrows do on each page.

use crossterm::event::KeyModifiers;

use crate::nam::{OutputMode, MAX_INTERFACE_DBU, MIN_INTERFACE_DBU};
use crate::ui::file_browser::BrowserKind;
use crate::ui::{App, Page};

impl App {
    pub(super) fn activate_page(&mut self) {
        match (self.page, self.selected_control) {
            (Page::Amp, 3) => {
                let bypass = self.engine.controls.bypass();
                self.engine.controls.set_bypass(!bypass);
            }
            (Page::Amp, 4) => self.toggle_calibrate_input(),
            (Page::Amp, 5) => self.step_output_mode(true),
            (Page::Amp, 7) => {
                self.engine.telemetry.reset_guitar_peak();
                self.status =
                    "Guitar peak: play your loudest for a few seconds, then read it.".to_string();
            }
            (Page::Dsp, _) => self.activate_dsp(),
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
            (Page::Cabinet, 2) => self.step_cab_normalize(true),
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
            (Page::Amp, 5) => self.step_output_mode(direction.is_sign_positive()),
            (Page::Dsp, _) => self.adjust_dsp(direction, fine),
            (Page::Cabinet, 0) => self.step_file(BrowserKind::Ir, direction.is_sign_positive()),
            (Page::Cabinet, 1) => self.activate_page(),
            (Page::Cabinet, 2) => self.step_cab_normalize(direction.is_sign_positive()),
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
            (Page::Model, 0) => self.step_file(BrowserKind::Model, direction.is_sign_positive()),
            _ => {}
        }
    }

    fn toggle_calibrate_input(&mut self) {
        let enabled = self.engine.controls.calibrate_input();
        self.engine.controls.set_calibrate_input(!enabled);
        self.status = format!("Calibrate input: {}", if enabled { "off" } else { "on" });
    }

    fn step_output_mode(&mut self, forward: bool) {
        let mode = match (self.engine.controls.output_mode(), forward) {
            (OutputMode::Raw, true) | (OutputMode::Calibrated, false) => OutputMode::Normalized,
            (OutputMode::Normalized, true) | (OutputMode::Raw, false) => OutputMode::Calibrated,
            (OutputMode::Calibrated, true) | (OutputMode::Normalized, false) => OutputMode::Raw,
        };
        self.engine.controls.set_output_mode(mode);
        self.status = format!("Output mode: {mode}");
    }
}
