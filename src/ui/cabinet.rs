//! The IR selector, loading an IR and turning the cabinet off.  An IR is
//! read, resampled and aligned here, on the interface thread, then handed to
//! the audio thread ready to run.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::audio::cab::{build_cab_convolver, CabCommand};
use crate::irs::{self, IrCuts, IrShape};
use crate::models::is_nam_file;
use crate::ui::file_browser::BrowserKind;
use crate::ui::App;

pub(super) fn cut_text(hz: u32) -> String {
    match hz {
        0 => "OFF".to_string(),
        hz => format!("{hz} Hz"),
    }
}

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
                    self.load_ir_path(path, self.cab_shape);
                }
            }
            _ => {}
        }
    }

    /// Loads an IR and reports whether it succeeded.  On failure the reason is
    /// left in `self.status`.
    pub(super) fn load_ir_path(&mut self, path: PathBuf, shape: impl Into<IrShape>) -> bool {
        let shape = shape.into();
        let rate = self.engine.telemetry.sample_rate.load(Ordering::Relaxed);
        let rate = if rate == 0 { 48_000 } else { rate };
        let (convolver, ir_align_samples) =
            match build_cab_convolver(&path, shape, rate, &self.engine) {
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
            self.cab_hash = crate::settings::file_hash(&path);
            self.cab_path = Some(path);
            self.missing_at_start.ir = false;
            self.cab_shape = shape;
            self.cab_reshape_waits = false;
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
    /// the choice only changes if that works.  A `.nam` cabinet has no use for
    /// it, nor for the cuts.
    pub(super) fn step_cab_normalize(&mut self, forward: bool) {
        let normalize = self.cab_shape.normalize.step(forward);
        self.reshape_ir(
            IrShape {
                normalize,
                ..self.cab_shape
            },
            "Normalize",
            format!("IR normalization: {}", normalize.label()),
        );
    }

    /// Goes to the next engine for the IR, which loads again.
    pub(super) fn step_ir_engine(&mut self, forward: bool) {
        let engine = self.cab_shape.engine.step(forward);
        self.reshape_ir(
            IrShape {
                engine,
                ..self.cab_shape
            },
            "IR engine",
            format!("IR engine: {}", engine.label()),
        );
    }

    pub(super) fn set_ir_cuts(&mut self, cuts: IrCuts) {
        self.reshape_ir(
            IrShape {
                cuts,
                ..self.cab_shape
            },
            "A cut",
            format!(
                "IR low cut: {}, high cut: {}",
                cut_text(cuts.low_hz),
                cut_text(cuts.high_hz)
            ),
        );
    }

    fn reshape_ir(&mut self, shape: IrShape, what: &str, done: String) {
        if self.cab_path.as_deref().is_some_and(is_nam_file) {
            self.status = format!("{what} only applies to a .wav IR.");
            return;
        }
        if shape == self.cab_shape {
            return;
        }
        if self.cab_path.is_some() && !self.cab_requests.is_full() {
            self.reload_ir(shape);
        } else {
            self.cab_reshape_waits = self.cab_path.is_some();
            self.cab_shape = shape;
            self.status = done;
        }
    }

    fn reload_ir(&mut self, shape: IrShape) {
        if let Some(path) = self.cab_path.clone() {
            let enabled = self.engine.controls.cab_enabled();
            if self.load_ir_path(path, shape) {
                self.engine.controls.set_cab_enabled(enabled);
            }
        }
    }

    /// A key held down asks for more than the crossfades can follow: the last
    /// value is loaded once there is room for it.
    pub(super) fn settle_reshape(&mut self) {
        if self.cab_reshape_waits && !self.cab_requests.is_full() {
            self.cab_reshape_waits = false;
            self.reload_ir(self.cab_shape);
        }
    }

    /// Takes the IR away; false if the engine has no room for the request.
    pub(super) fn clear_cab(&mut self) -> bool {
        self.last_requested[BrowserKind::Ir.index()] = None;
        let asked = self.cab_requests.push(CabCommand::Clear).is_ok();
        if asked {
            self.cab_path = None;
            self.cab_hash = None;
            self.cab_reshape_waits = false;
            self.missing_at_start.ir = false;
            self.cab_latency = 0;
            self.cab_clearing = true;
            self.status = "Cabinet: fading out…".to_string();
        } else {
            self.status = "Cabinet command queue full: try again.".to_string();
        }
        asked
    }

    pub(super) fn settle_cab_clear(&mut self) {
        if self.cab_clearing && !self.engine.telemetry.cab_active() {
            self.engine.controls.set_cab_enabled(false);
            self.cab_clearing = false;
        }
    }
}
