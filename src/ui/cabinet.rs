//! The IR selector, loading an IR and turning the cabinet off.  An IR is
//! read, resampled and aligned here, on the interface thread, then handed to
//! the audio thread ready to run.

use std::path::PathBuf;
use std::sync::atomic::Ordering;

use crossterm::event::{KeyCode, KeyEvent};
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;

use crate::audio::align::{ir_align_or_log, measure_ir_delay};
use crate::audio::cab::CabCommand;
use crate::irs;
use crate::ui::App;

const CAB_PARTITION: usize = 64;

impl App {
    pub(super) fn open_ir_selector(&mut self) {
        self.ir_files = irs::scan_irs(&self.ir_dirs);
        self.selected_ir = self
            .cab_path
            .as_ref()
            .and_then(|path| self.ir_files.iter().position(|candidate| candidate == path))
            .unwrap_or(0);
        if self.ir_files.is_empty() {
            self.status = "No .wav file found in the IR directories.".to_string();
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
    pub(super) fn load_ir_path(&mut self, path: PathBuf, normalize: bool) -> bool {
        let rate = self.engine.telemetry.sample_rate.load(Ordering::Relaxed);
        let rate = if rate == 0 { 48_000 } else { rate };
        let (adapter, ir_len, ir_align_samples) =
            match build_cab_adapter(&path, normalize, rate, &self.engine) {
                Ok(pair) => pair,
                Err(message) => {
                    self.status = message;
                    return false;
                }
            };
        let latency = adapter.latency_samples() as u32 + ir_align_samples;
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
                adapter,
                ir_len,
                ir_align_samples,
            })
            .is_ok()
        {
            self.cab_path = Some(path);
            self.cab_normalize = normalize;
            self.cab_latency = latency;
            self.cab_clearing = false;
            self.engine.controls.set_cab_enabled(true);
            self.status = format!("Cabinet: {path_text} (latency {latency} samples)");
            true
        } else {
            self.status = "Cabinet command queue full: try again.".to_string();
            false
        }
    }

    pub(super) fn clear_cab(&mut self) {
        if self.cab_requests.push(CabCommand::Clear).is_ok() {
            self.cab_path = None;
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

fn build_cab_adapter(
    path: &std::path::Path,
    normalize: bool,
    rate: u32,
    engine: &crate::shared::EngineShared,
) -> Result<(Box<CabSimAdapter>, usize, u32), String> {
    // The IR is loaded and measured on the UI thread, before the adapter is
    // queued to the audio thread.
    let ir =
        CabSimIr::load(path, rate, normalize).map_err(|error| format!("IR loading: {error}"))?;
    let ir_len = ir.samples.len();
    let ir_align_samples = ir_align_or_log(engine, measure_ir_delay(&ir.samples, rate));
    let conv =
        ConvEngine::new(&ir.samples, CAB_PARTITION).map_err(|error| format!("IR: {error}"))?;
    CabSimAdapter::new(Box::new(conv))
        .map(|adapter| (Box::new(adapter), ir_len, ir_align_samples))
        .map_err(|error| format!("IR adapter: {error}"))
}
