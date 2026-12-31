//! The model selector: scanning the model folders, filtering as you type, and
//! asking the loader for the chosen model.

use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::ipc::{AudioCommand, ModelPath};
use crate::models;
use crate::nam::convert;
use crate::shared::lock;
use crate::text::clean_text;
use crate::ui::file_browser::BrowserKind;
use crate::ui::App;

impl App {
    pub(super) fn reload_models(&mut self, announce: bool) {
        self.models = models::scan_models(&self.models_dirs);
        self.clear_model_previews();
        self.apply_filter();
        if announce {
            self.status = if self.models.is_empty() {
                "No .nam/.namb model found.".to_string()
            } else {
                let noun = if self.models.len() == 1 {
                    "model"
                } else {
                    "models"
                };
                format!("{} {noun} found.", self.models.len())
            };
        }
    }

    /// Writes the playing model as a `.namb` file, next to its own.
    pub(super) fn convert_model(&mut self) {
        let Some(path) = lock(&self.engine.desired_model).clone() else {
            self.status = "No model to convert.".to_string();
            return;
        };
        match convert::to_namb(&path, convert::WeightsLayout::Original) {
            Ok(converted) => {
                self.reload_models(false);
                let name = converted.path.file_name().unwrap_or_default();
                self.status = format!(
                    "Saved: {}, {}% of the size.",
                    clean_text(&name.to_string_lossy(), usize::MAX),
                    converted.bytes_after * 100 / converted.bytes_before.max(1)
                );
            }
            Err(error) => {
                self.status = format!("Not converted: {}", clean_text(&error, usize::MAX));
            }
        }
    }

    pub(super) fn apply_filter(&mut self) {
        self.filtered = self
            .models
            .iter()
            .enumerate()
            .filter(|(_, entry)| models::matches_query(entry, &self.filter))
            .map(|(index, _)| index)
            .collect();
        self.selected_model = self
            .selected_model
            .min(self.filtered.len().saturating_sub(1));
    }

    pub(super) fn handle_selector_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.selector_open = false,
            KeyCode::Up => self.move_selection(-1),
            KeyCode::Down => self.move_selection(1),
            KeyCode::PageUp => self.move_selection(-10),
            KeyCode::PageDown => self.move_selection(10),
            KeyCode::Home => self.selected_model = 0,
            KeyCode::End => {
                self.selected_model = self.filtered.len().saturating_sub(1);
            }
            KeyCode::Enter => self.load_selected_model(),
            KeyCode::Backspace => {
                self.filter.pop();
                self.apply_filter();
            }
            KeyCode::Delete => {
                self.filter.clear();
                self.apply_filter();
            }
            KeyCode::F(5) => self.reload_models(true),
            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_file_browser(BrowserKind::Model);
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filter.clear();
                self.apply_filter();
            }
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && self.filter.chars().count() < 128 =>
            {
                self.filter.push(character);
                self.apply_filter();
            }
            _ => {}
        }
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            self.selected_model = 0;
            return;
        }
        let last = self.filtered.len() - 1;
        let next = self.selected_model as isize + delta;
        self.selected_model = next.clamp(0, last as isize) as usize;
    }

    pub(super) fn open_selector(&mut self) {
        if self.models.is_empty() {
            self.reload_models(false);
        }
        self.filter.clear();
        self.selected_model = 0;
        self.apply_filter();
        self.selector_open = true;
    }

    pub(super) fn load_selected_model(&mut self) {
        let Some(index) = self.filtered.get(self.selected_model) else {
            self.status = "No model selected.".to_string();
            return;
        };
        let entry = &self.models[*index];
        let path = entry.path.clone();
        let name = entry.name.clone();
        if self.request_model_load(&path, &name) {
            self.selector_open = false;
        }
    }

    /// The model standing in for a missing one, chosen on purpose, is saved
    /// like any other.
    pub(super) fn note_model_chosen(&mut self, path: &Path) {
        if self.missing_at_start.fallback_model.as_deref() == Some(path) {
            self.missing_at_start.model = false;
        }
    }

    /// Asks the loader for `path` under `name`.  The status carries the reason
    /// on failure and "Load requested" on success.
    pub(super) fn request_model_load(&mut self, path: &Path, name: &str) -> bool {
        let requested = path;
        let path = match models::absolute_model_path(path) {
            Ok(path) => path,
            Err(error) => {
                self.last_requested[BrowserKind::Model.index()] = Some(requested.to_path_buf());
                self.status = error.to_string();
                return false;
            }
        };
        let Some(model) = ModelPath::from_path(&path) else {
            self.status = "Model path too long.".to_string();
            return false;
        };
        if self.commands.push(AudioCommand::LoadModel(model)).is_ok() {
            self.last_requested[BrowserKind::Model.index()] = Some(requested.to_path_buf());
            self.note_model_chosen(&path);
            self.status = format!("Load requested: {}", clean_text(name, usize::MAX));
            true
        } else {
            self.status = "Command queue full: try again.".to_string();
            false
        }
    }
}
