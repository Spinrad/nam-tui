//! Saving and loading presets.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::cli::Config;
use crate::ipc::{AudioCommand, ModelPath};
use crate::irs::IrShape;
use crate::settings::Settings;
use crate::ui::file_browser::BrowserKind;
use crate::ui::{display_name, App};

impl App {
    pub(super) fn open_preset_save(&mut self) {
        self.preset_input.clear();
        self.preset_open = true;
        self.status = "Preset name then Enter (Esc cancels).".to_string();
    }

    pub(super) fn handle_preset_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.preset_open = false;
                self.preset_input.clear();
            }
            KeyCode::Enter => {
                let name = self.preset_input.trim().to_string();
                if name.is_empty() {
                    self.status = "Preset name is empty.".to_string();
                    return;
                }
                let settings = self.playing_settings();
                match settings.save_preset_with_notices(self.preset_dir.as_deref(), &name) {
                    Ok(notices) => {
                        for notice in notices {
                            self.engine.log(notice);
                        }
                        self.preset_open = false;
                        self.preset_input.clear();
                        self.refresh_presets();
                        self.status = format!("Preset saved: {name}");
                    }
                    Err(error) => self.status = format!("Preset: {error}"),
                }
            }
            KeyCode::Backspace => {
                self.preset_input.pop();
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && self.preset_input.chars().count() < 64 =>
            {
                self.preset_input.push(c);
            }
            _ => {}
        }
    }

    pub(super) fn refresh_presets(&mut self) {
        self.presets = self
            .preset_dir
            .as_deref()
            .map(Settings::preset_names)
            .unwrap_or_default();
        self.selected_control = self
            .selected_control
            .min(self.presets.len().saturating_sub(1));
    }

    pub(super) fn load_preset(&mut self, index: usize) {
        let Some(name) = self.presets.get(index).cloned() else {
            return;
        };
        let settings = match Settings::load_preset(self.preset_dir.as_deref(), &name) {
            Ok(Some(settings)) => settings,
            Ok(None) => {
                self.status = format!("Preset not found: {name}");
                return;
            }
            Err(error) => {
                self.status = format!("Preset: {error}");
                return;
            }
        };
        // The cabinet follows below: the engine keeps the one being heard until
        // the new model is in place, so the model must be asked for first.
        let cab_was_on = self.engine.controls.cab_enabled();
        settings.apply_to_controls(&self.engine.controls);
        self.engine.controls.set_cab_enabled(cab_was_on);
        // Keep the current device when the preset carries an invalid one.
        let mut config = Config {
            device: self.device.clone(),
            ..Config::default()
        };
        settings.apply_to_config(&mut config);
        config.model = settings.find_model(&self.models_dirs);
        let ir = settings.find_ir(&self.ir_dirs);
        for (kind, saved, found) in [
            ("model", &settings.model, &config.model),
            ("IR", &settings.ir, &ir),
        ] {
            if let (Some(saved), Some(found)) = (saved, found) {
                if saved != found {
                    self.log_moved(kind, saved, found);
                }
            }
        }
        self.period = config.period;
        self.buffer = config.buffer;
        self.periods = (self.buffer / self.period.max(1)).clamp(2, 8);
        self.input_channel = config.input_channel;
        self.rt_priority = config.rt_priority;
        self.no_rt = settings.no_rt;
        // In a preset from 0.3, `false` is what nobody had touched.
        if settings.hardening.is_some() || settings.rt_hardening {
            self.rt_hardening = settings.hardening();
        }
        self.cpu_sleep = settings.cpu_sleep.unwrap_or(self.cpu_sleep);
        self.transfer = settings.transfer.unwrap_or(self.transfer);
        self.device = config.device.clone();
        self.audio_dirty = true;
        let missing_model = match (&config.model, &settings.model) {
            (None, Some(path)) => Some(display_name(path)),
            _ => None,
        };
        if let Some(path) = config.model {
            if let Some(model) = ModelPath::from_path(&path) {
                if self.commands.push(AudioCommand::LoadModel(model)).is_err() {
                    self.status = "Command queue full: try again.".to_string();
                    return;
                }
                self.note_model_chosen(&path);
                self.last_requested[BrowserKind::Model.index()] = Some(path);
            }
        }
        let had_cabinet = cab_was_on && self.cab_path.is_some();
        let has_cabinet = settings.cab_enabled && settings.ir.is_some();
        let mut ir_error = None;
        let mut cabinet_kept = false;
        if missing_model.is_some() && had_cabinet && !has_cabinet {
            // The amp stays: so does its cabinet.
            cabinet_kept = true;
        } else if let Some(ir) = ir.or(settings.ir.clone()) {
            let shape = IrShape {
                engine: settings.ir_engine().unwrap_or(self.cab_shape.engine),
                ..settings.ir_shape()
            };
            if self.load_ir_path(ir, shape) {
                // Loading an IR turns the cabinet on; the preset decides.
                self.engine.controls.set_cab_enabled(settings.cab_enabled);
            } else {
                ir_error = Some(self.status.clone());
                if had_cabinet && has_cabinet {
                    // Any cabinet is closer to the preset than the bare amp.
                    cabinet_kept = true;
                } else {
                    self.leave_without_cabinet(settings.cab_enabled);
                }
            }
        } else {
            self.leave_without_cabinet(settings.cab_enabled);
        }
        let mut status = format!("Preset loaded: {name}");
        if let Some(model) = missing_model {
            status.push_str(&format!(", without its model: {model} not found"));
        }
        if let Some(message) = ir_error {
            status.push_str(&format!(", without its IR: {message}"));
        }
        if cabinet_kept {
            // The arrows start from what plays, not from a file that failed.
            self.last_requested[BrowserKind::Ir.index()] = None;
            status.push_str(", the current cabinet stays");
        }
        status.push_str(" (press a to apply the audio settings)");
        self.status = status;
    }

    /// What a preset without an IR asks for.  If the engine cannot take the IR
    /// away, as while it waits for its card, turning it off sounds the same.
    fn leave_without_cabinet(&mut self, enabled: bool) {
        let cleared = self.clear_cab();
        self.engine.controls.set_cab_enabled(enabled && cleared);
    }
}
