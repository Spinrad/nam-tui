//! What Enter and the left and right arrows do on each page.

use crossterm::event::KeyModifiers;

use crate::alsa::pcm::Transfer;
use crate::irs::IrCuts;
use crate::nam::{OutputMode, MAX_INTERFACE_DBU, MIN_INTERFACE_DBU};
use crate::rt::Hardening;
use crate::ui::file_browser::BrowserKind;
use crate::ui::pages::{amp, audio, cabinet, model};
use crate::ui::{App, Page};

impl App {
    /// The line the user is on, among those of a page.
    fn selected<R: Copy>(&self, rows: &[R]) -> Option<R> {
        rows.get(self.selected_control).copied()
    }

    pub(super) fn activate_page(&mut self) {
        match self.page {
            Page::Amp => self.activate_amp(),
            Page::Dsp => self.activate_dsp(),
            Page::Cabinet => self.activate_cabinet(),
            Page::Audio => self.activate_audio(),
            Page::Model => self.activate_model(),
            Page::Presets if self.selected_control < self.presets.len() => {
                self.load_preset(self.selected_control);
            }
            Page::Presets => self.open_preset_save(),
            Page::System => {}
        }
    }

    pub(super) fn adjust_page(&mut self, direction: f32, modifiers: KeyModifiers) {
        let fine = modifiers.contains(KeyModifiers::SHIFT);
        match self.page {
            Page::Amp => self.adjust_amp(direction, fine),
            Page::Dsp => self.adjust_dsp(direction, fine),
            Page::Cabinet => self.adjust_cabinet(direction, fine),
            Page::Audio => self.adjust_audio(direction, fine),
            Page::Model => {
                if self.selected(&model::ROWS) == Some(model::Row::Choose) {
                    self.step_file(BrowserKind::Model, direction.is_sign_positive());
                }
            }
            Page::Presets | Page::System => {}
        }
    }

    fn activate_amp(&mut self) {
        let Some(row) = self.selected(&amp::ROWS) else {
            return;
        };
        match row {
            amp::Row::Bypass => self.toggle_bypass(),
            amp::Row::CalibrateInput => self.toggle_calibrate_input(),
            amp::Row::OutputMode => self.step_output_mode(true),
            amp::Row::GuitarPeak => {
                self.engine.telemetry.reset_guitar_peak();
                self.status =
                    "Guitar peak: play your loudest for a few seconds, then read it.".to_string();
            }
            amp::Row::Input | amp::Row::Output | amp::Row::Quality | amp::Row::InterfaceLevel => {}
        }
    }

    fn adjust_amp(&mut self, direction: f32, fine: bool) {
        let Some(row) = self.selected(&amp::ROWS) else {
            return;
        };
        let step = if fine { 0.1 } else { 1.0 } * direction;
        let controls = &self.engine.controls;
        match row {
            amp::Row::Input => {
                controls.set_input_db((controls.input_db() + step).clamp(-20.0, 20.0));
            }
            amp::Row::Output => {
                controls.set_output_db((controls.output_db() + step).clamp(-20.0, 20.0));
            }
            amp::Row::Quality => {
                controls.set_quality((controls.quality() + step).clamp(0.0, 1.0));
            }
            amp::Row::Bypass => self.toggle_bypass(),
            amp::Row::CalibrateInput => self.toggle_calibrate_input(),
            amp::Row::OutputMode => self.step_output_mode(direction.is_sign_positive()),
            amp::Row::InterfaceLevel => {
                let value =
                    (controls.interface_dbu() + step).clamp(MIN_INTERFACE_DBU, MAX_INTERFACE_DBU);
                controls.set_interface_dbu((value * 10.0).round() / 10.0);
                self.status = format!("Interface level: {:.1} dBu", controls.interface_dbu());
            }
            amp::Row::GuitarPeak => {}
        }
    }

    fn activate_cabinet(&mut self) {
        let cuts = self.cab_shape.cuts;
        match self.selected(&cabinet::ROWS) {
            Some(cabinet::Row::Ir) => self.open_ir_selector(),
            Some(cabinet::Row::Cabinet) => self.toggle_cabinet(),
            Some(cabinet::Row::Normalize) => self.step_cab_normalize(true),
            Some(cabinet::Row::LowCut) => self.set_ir_cuts(IrCuts { low_hz: 0, ..cuts }),
            Some(cabinet::Row::HighCut) => self.set_ir_cuts(IrCuts { high_hz: 0, ..cuts }),
            Some(cabinet::Row::Engine) => self.step_ir_engine(true),
            Some(cabinet::Row::Remove) => {
                self.clear_cab();
            }
            None => {}
        }
    }

    fn adjust_cabinet(&mut self, direction: f32, fine: bool) {
        let cuts = self.cab_shape.cuts;
        let up = direction.is_sign_positive();
        match self.selected(&cabinet::ROWS) {
            Some(cabinet::Row::Ir) => self.step_file(BrowserKind::Ir, up),
            Some(cabinet::Row::Cabinet) => self.toggle_cabinet(),
            Some(cabinet::Row::Normalize) => self.step_cab_normalize(up),
            Some(cabinet::Row::LowCut) => self.set_ir_cuts(cuts.step_low(up, fine)),
            Some(cabinet::Row::HighCut) => self.set_ir_cuts(cuts.step_high(up, fine)),
            Some(cabinet::Row::Engine) => self.step_ir_engine(up),
            Some(cabinet::Row::Remove) | None => {}
        }
    }

    fn activate_audio(&mut self) {
        match self.selected(&audio::ROWS) {
            Some(audio::Row::Device) => self.open_device_selector(),
            Some(audio::Row::Transfer) => self.toggle_transfer(),
            Some(audio::Row::RealTime) => self.toggle_real_time(),
            Some(audio::Row::Hardening) => self.step_hardening(true),
            Some(audio::Row::CpuSleep) => self.step_cpu_sleep(true),
            Some(
                audio::Row::Period
                | audio::Row::Periods
                | audio::Row::Buffer
                | audio::Row::Channel
                | audio::Row::RtPriority,
            )
            | None => {}
        }
    }

    fn adjust_audio(&mut self, direction: f32, fine: bool) {
        match self.selected(&audio::ROWS) {
            Some(audio::Row::Period) => self.change_period(direction, fine),
            Some(audio::Row::Periods) => self.change_periods(direction),
            Some(audio::Row::Buffer) => self.change_buffer(direction),
            Some(audio::Row::Channel) => self.change_channel(direction),
            Some(audio::Row::RtPriority) => {
                let step = if fine { 1 } else { 5 } * direction as i32;
                self.rt_priority = (self.rt_priority + step).clamp(1, 99);
                self.audio_dirty = true;
                self.status = format!(
                    "Target RT priority: {} (press a to apply)",
                    self.rt_priority
                );
            }
            Some(audio::Row::Transfer) => self.toggle_transfer(),
            Some(audio::Row::RealTime) => self.toggle_real_time(),
            Some(audio::Row::Hardening) => self.step_hardening(direction.is_sign_positive()),
            Some(audio::Row::CpuSleep) => self.step_cpu_sleep(direction.is_sign_positive()),
            Some(audio::Row::Device) | None => {}
        }
    }

    fn activate_model(&mut self) {
        match self.selected(&model::ROWS) {
            Some(model::Row::Choose) => self.open_selector(),
            Some(model::Row::Rescan) => self.reload_models(true),
            Some(model::Row::Details) => {
                self.details_open = true;
                self.details_scroll = 0;
            }
            Some(model::Row::Convert) => self.convert_model(),
            None => {}
        }
    }

    fn toggle_bypass(&mut self) {
        let bypass = self.engine.controls.bypass();
        self.engine.controls.set_bypass(!bypass);
    }

    fn toggle_cabinet(&mut self) {
        let enabled = self.engine.controls.cab_enabled();
        if self.cab_path.is_some() {
            self.engine.controls.set_cab_enabled(!enabled);
            self.status = format!("Cabinet: {}", if enabled { "off" } else { "on" });
        } else {
            self.status = "No cabinet loaded: choose an IR.".to_string();
        }
    }

    fn toggle_transfer(&mut self) {
        self.transfer = match self.transfer {
            Transfer::Rw => Transfer::Mmap,
            Transfer::Mmap => Transfer::Rw,
        };
        self.audio_dirty = true;
        self.status = format!("Transfer: {} (press a to apply)", self.transfer.label());
    }

    fn toggle_real_time(&mut self) {
        self.no_rt = !self.no_rt;
        self.audio_dirty = true;
        self.status = format!(
            "Real-time: {} (press a to apply)",
            if self.no_rt { "off" } else { "on" }
        );
    }

    /// Whether the settings on screen harden the session, once applied.
    pub(super) fn hardening_applies(&self) -> bool {
        match self.rt_hardening {
            Hardening::Off => false,
            Hardening::On => true,
            Hardening::Auto => self.auto_core.is_some(),
        }
    }

    fn step_cpu_sleep(&mut self, deeper: bool) {
        if !self.hardening_applies() {
            self.status = "CPU sleep: turn Hardening on first.".to_string();
            return;
        }
        self.cpu_sleep = if deeper {
            self.cpu_sleep.deeper()
        } else {
            self.cpu_sleep.deeper().deeper()
        };
        self.audio_dirty = true;
        self.status = format!("CPU sleep: {} (press a to apply)", self.cpu_sleep.label());
    }

    fn step_hardening(&mut self, forward: bool) {
        self.rt_hardening = if forward {
            self.rt_hardening.next()
        } else {
            self.rt_hardening.next().next()
        };
        self.audio_dirty = true;
        self.status = format!(
            "Hardening: {} (press a to apply)",
            self.rt_hardening.label()
        );
    }

    fn toggle_calibrate_input(&mut self) {
        let enabled = self.engine.controls.calibrate_input();
        self.engine.controls.set_calibrate_input(!enabled);
        self.status = format!("Calibrate input: {}", if enabled { "off" } else { "on" });
    }

    fn step_output_mode(&mut self, forward: bool) {
        let mode = match (self.engine.controls.output_mode(), forward) {
            (OutputMode::Measured, true) | (OutputMode::Calibrated, false) => {
                OutputMode::Normalized
            }
            (OutputMode::Normalized, true) | (OutputMode::Raw, false) => OutputMode::Calibrated,
            (OutputMode::Calibrated, true) | (OutputMode::Measured, false) => OutputMode::Raw,
            (OutputMode::Raw, true) | (OutputMode::Normalized, false) => OutputMode::Measured,
        };
        self.engine.controls.set_output_mode(mode);
        self.status = format!("Output mode: {mode}");
    }
}
