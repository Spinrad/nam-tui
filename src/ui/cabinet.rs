//! The IR selector, loading an IR and turning the cabinet off.  An IR is
//! read, resampled and aligned here, on the interface thread, then handed to
//! the audio thread ready to run.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::audio::cab::{build_cab_convolver, CabCommand};
use crate::irs::{self, IrNormalize};
use crate::models::is_nam_file;
use crate::ui::file_browser::BrowserKind;
use crate::ui::App;

impl App {
    pub(super) fn open_ir_selector(&mut self) {
        self.ir_files = irs::scan_irs(&self.ir_dirs);
        self.selected_ir = self
            .cab_path
            .as_ref()
            .and_then(|path| self.ir_files.iter().position(|candidate| candidate == path))
            .unwrap_or(0);
        if self.ir_files.is_empty() {
            self.status = "No .wav or .nam file found in the IR directories.".to_string();
        }
        self.ir_open = true;
    }

    pub(super) fn handle_ir_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.ir_open = false,
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Up => {
                if !self.ir_files.is_empty() {
                    self.selected_ir =
                        (self.selected_ir + self.ir_files.len() - 1) % self.ir_files.len();
                }
            }
            KeyCode::Down => {
                if !self.ir_files.is_empty() {
                    self.selected_ir = (self.selected_ir + 1) % self.ir_files.len();
                }
            }
            KeyCode::Char('r') => self.open_ir_selector(),
            KeyCode::Char('o') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.open_file_browser(BrowserKind::Ir);
            }
            KeyCode::Enter => {
                if let Some(path) = self.ir_files.get(self.selected_ir).cloned() {
                    self.ir_open = false;
                    self.load_ir_path(path, self.cab_normalize);
                }
            }
            _ => {}
        }
    }

    /// Loads an IR and reports whether it succeeded.  On failure the reason is
    /// left in `self.status`.
    pub(super) fn load_ir_path(&mut self, path: PathBuf, normalize: IrNormalize) -> bool {
        let rate = self.engine.telemetry.sample_rate.load(Ordering::Relaxed);
        let rate = if rate == 0 { 48_000 } else { rate };
        let (convolver, ir_align_samples) =
            match build_cab_convolver(&path, normalize, rate, &self.engine) {
                Ok(pair) => pair,
                Err(message) => {
                    self.last_requested[BrowserKind::Ir.index()] = Some(path);
                    self.status = message;
                    return false;
                }
            };
        let requested = path.clone();
        // Settings and presets save this path; an absolute one keeps loading
        // from another working directory.
        let path = std::fs::canonicalize(&path).unwrap_or(path);
        let Some(path_text) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            self.status = "Invalid IR name.".to_string();
            return false;
        };
        if self
            .cab_requests
            .push(CabCommand::Set {
                convolver,
                ir_align_samples,
            })
            .is_ok()
        {
            self.last_requested[BrowserKind::Ir.index()] = Some(requested);
            self.cab_path = Some(path);
            self.missing_at_start.ir = false;
            self.cab_normalize = normalize;
            self.cab_latency = ir_align_samples;
            self.cab_clearing = false;
            self.engine.controls.set_cab_enabled(true);
            self.status = format!("Cabinet: {path_text} (latency {ir_align_samples} samples)");
            true
        } else {
            self.status = "Cabinet command queue full: try again.".to_string();
            false
        }
    }

    /// Goes to the next normalization.  A loaded IR is loaded again with it, and
    /// the choice only changes if that works.  A `.nam` cabinet has no use for it.
    pub(super) fn step_cab_normalize(&mut self, forward: bool) {
        if self.cab_path.as_deref().is_some_and(is_nam_file) {
            self.status = "Normalize only applies to a .wav IR.".to_string();
            return;
        }
        let normalize = self.cab_normalize.step(forward);
        if let Some(path) = self.cab_path.clone() {
            let enabled = self.engine.controls.cab_enabled();
            if self.load_ir_path(path, normalize) {
                self.engine.controls.set_cab_enabled(enabled);
            }
        } else {
            self.cab_normalize = normalize;
            self.status = format!("IR normalization: {}", normalize.label());
        }
    }

    pub(super) fn clear_cab(&mut self) {
        self.last_requested[BrowserKind::Ir.index()] = None;
        if self.cab_requests.push(CabCommand::Clear).is_ok() {
            self.cab_path = None;
            self.missing_at_start.ir = false;
            self.cab_latency = 0;
            self.cab_clearing = true;
            self.status = "Cabinet: fading out…".to_string();
        } else {
            self.status = "Cabinet command queue full: try again.".to_string();
        }
    }

    pub(super) fn settle_cab_clear(&mut self) {
        if self.cab_clearing && !self.engine.telemetry.cab_active() {
            self.engine.controls.set_cab_enabled(false);
            self.cab_clearing = false;
        }
    }
}
