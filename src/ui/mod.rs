//! Terminal user interface.  French labels, keyboard only, 15 Hz refresh.
//!
//! The UI reads atomics and shared text only.  It never touches ALSA or the
//! NAM engine directly.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, Gauge, List, ListItem, ListState, Padding, Paragraph, Row,
    Scrollbar, ScrollbarOrientation, ScrollbarState, Sparkline, Table, TableState, Tabs, Wrap,
};
use ratatui::{Frame, Terminal};

use crate::alsa::devices::{self, DeviceInfo};
use crate::audio::cab::CabCommand;
use crate::cli::Config;
use crate::ipc::{AudioCommand, ModelPath, Producer};
use crate::irs;
use crate::models::{self, ModelEntry};
use crate::rt;
use crate::settings::Settings;
use crate::shared::{lock, EngineConfig, EngineShared, UiQueues};
use crate::system::SystemReport;
use crate::telemetry::{EngineState, FormatCode, LoadMeter, ModelState};
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimIr;

mod pages;

const REFRESH: Duration = Duration::from_millis(66);
const PAGE_COUNT: usize = 7;
const PAGE_LABELS: [&str; PAGE_COUNT] = [
    "Amp", "DSP", "Cabinet", "Audio", "Model", "Presets", "System",
];
const SYSTEM_PAGE: usize = 6;
const CAB_PARTITION: usize = 64;

/// Period sizes reachable with the arrow keys, in frames.
const PERIOD_LADDER: [u32; 14] = [
    8, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024,
];

const ASCII_BARS: ratatui::symbols::bar::Set = ratatui::symbols::bar::Set {
    full: "#",
    seven_eighths: "#",
    three_quarters: "=",
    five_eighths: "=",
    half: "+",
    three_eighths: "-",
    one_quarter: ".",
    one_eighth: ".",
    empty: " ",
};

pub fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    models_dirs: Vec<PathBuf>,
) -> io::Result<()> {
    let mut app = App::new(engine, queues, config, models_dirs);
    let mut last_draw = Instant::now() - REFRESH;
    let result = (|| -> io::Result<()> {
        loop {
            while event::poll(Duration::from_millis(16))? {
                if let Event::Key(key) = event::read()? {
                    app.handle_key(key);
                }
                if app.quit {
                    break;
                }
            }
            if app.quit {
                break;
            }
            if last_draw.elapsed() >= REFRESH {
                terminal.draw(|frame| app.draw(frame))?;
                last_draw = Instant::now();
            }
        }
        Ok(())
    })();
    if let Err(error) = app.save_settings() {
        app.engine.log(format!("settings save: {error}"));
    }
    let _ = app.commands.push(AudioCommand::Quit);
    app.engine.shutdown.store(true, Ordering::Release);
    result
}

struct App {
    engine: Arc<EngineShared>,
    commands: Producer<AudioCommand, 32>,
    cab_requests: Producer<CabCommand, 2>,
    config: Config,
    models_dirs: Vec<PathBuf>,
    models: Vec<ModelEntry>,
    filtered: Vec<usize>,
    filter: String,
    selector_open: bool,
    selected_model: usize,
    selected_control: usize,
    selected_system: usize,
    system_report: Option<SystemReport>,
    #[cfg(test)]
    system_collector: Option<Box<dyn FnMut() -> SystemReport>>,
    page: usize,
    device_open: bool,
    devices: Vec<DeviceInfo>,
    selected_device: usize,
    ir_dirs: Vec<PathBuf>,
    ir_files: Vec<PathBuf>,
    ir_open: bool,
    selected_ir: usize,
    cab_path: Option<PathBuf>,
    cab_normalize: bool,
    cab_latency: u32,
    cab_clearing: bool,
    help_open: bool,
    presets: Vec<String>,
    preset_open: bool,
    preset_input: String,
    status: String,
    quit: bool,
    period: u32,
    periods: u32,
    buffer: u32,
    input_channel: u32,
    device: String,
    rt_priority: i32,
    no_rt: bool,
    rt_hardening: bool,
    audio_dirty: bool,
    dsp_load: f32,
    load_meter: LoadMeter,
    housekeeping_pinned: bool,
    housekeeping_attempts: u8,
    dsp_history: VecDeque<u64>,
}

impl App {
    fn new(
        engine: Arc<EngineShared>,
        queues: UiQueues,
        config: Config,
        models_dirs: Vec<PathBuf>,
    ) -> Self {
        let period = config.period;
        let periods = (config.buffer / config.period.max(1)).clamp(2, 8);
        let buffer = config.buffer;
        let input_channel = config.input_channel;
        let device = config.device.clone();
        let rt_priority = config.rt_priority;
        let no_rt = config.no_rt;
        let rt_hardening = config.rt_hardening;
        let initial_ir = config.initial_ir.clone();
        let ir_normalize = config.ir_normalize;
        let ir_dirs = config.resolved_ir_dirs();
        let ir_files = irs::scan_irs(&ir_dirs);
        let mut app = Self {
            engine,
            commands: queues.commands,
            cab_requests: queues.cab_requests,
            config,
            models_dirs,
            models: Vec::new(),
            filtered: Vec::new(),
            filter: String::new(),
            selector_open: false,
            selected_model: 0,
            selected_control: 0,
            selected_system: 0,
            system_report: None,
            #[cfg(test)]
            system_collector: None,
            page: 0,
            device_open: false,
            devices: Vec::new(),
            selected_device: 0,
            ir_dirs,
            ir_files,
            ir_open: false,
            selected_ir: 0,
            cab_path: None,
            cab_normalize: ir_normalize,
            cab_latency: 0,
            cab_clearing: false,
            help_open: false,
            presets: Settings::preset_names(),
            preset_open: false,
            preset_input: String::new(),
            status: String::new(),
            quit: false,
            period,
            periods,
            buffer,
            input_channel,
            device,
            rt_priority,
            no_rt,
            rt_hardening,
            audio_dirty: false,
            dsp_load: 0.0,
            load_meter: LoadMeter::new(),
            housekeeping_pinned: false,
            housekeeping_attempts: 0,
            dsp_history: VecDeque::with_capacity(120),
        };
        app.reload_models(false);
        app.status = if app.models.is_empty() {
            "No .nam/.namb model found.".to_string()
        } else {
            let noun = if app.models.len() == 1 {
                "model"
            } else {
                "models"
            };
            format!("{} {noun} found.", app.models.len())
        };
        if let Some(path) = initial_ir {
            let enabled = app.engine.controls.cab_enabled();
            app.load_ir_path(path, ir_normalize);
            app.engine.controls.set_cab_enabled(enabled);
        }
        app
    }

    fn current_settings(&self) -> Settings {
        let telemetry = &self.engine.telemetry;
        let actual_period = telemetry.period_frames.load(Ordering::Relaxed);
        let actual_buffer = telemetry.buffer_frames.load(Ordering::Relaxed);
        let actual_input = telemetry.input_channel.load(Ordering::Relaxed);
        let active_device = lock(&self.engine.active_device);
        let device = if active_device.is_empty() {
            self.device.clone()
        } else {
            active_device.clone()
        };
        let rt_priority = telemetry.rt_priority.load(Ordering::Relaxed);
        let model = lock(&self.engine.desired_model).clone();
        let model_basename = model
            .as_ref()
            .and_then(|path| path.file_name())
            .map(|name| name.to_string_lossy().into_owned());
        let model_hash = model
            .as_ref()
            .and_then(|path| crate::settings::file_hash(path));
        let controls = &self.engine.controls;
        Settings {
            version: crate::settings::SETTINGS_VERSION,
            device,
            period: if actual_period > 0 {
                actual_period
            } else {
                self.period
            },
            buffer: if actual_buffer > 0 {
                actual_buffer
            } else {
                self.buffer
            },
            input_channel: if actual_period > 0 {
                actual_input
            } else {
                self.input_channel
            },
            rt_priority: if rt_priority > 0 {
                rt_priority
            } else {
                self.rt_priority
            },
            no_rt: self.no_rt,
            rt_hardening: self.rt_hardening,
            model,
            model_basename,
            model_hash,
            model_search_paths: self.models_dirs.clone(),
            ir: self.cab_path.clone(),
            ir_normalize: self.cab_normalize,
            cab_enabled: controls.cab_enabled(),
            input_db: controls.input_db(),
            output_db: controls.output_db(),
            quality: controls.quality(),
            bypass: controls.bypass(),
            gate_enabled: controls.gate_enabled(),
            gate_threshold_db: controls.gate_threshold_db(),
            gate_hysteresis_db: controls.gate_hysteresis_db(),
            gate_hold_ms: controls.gate_hold_ms(),
            gate_release_ms: controls.gate_release_ms(),
            activation_fast: controls.activation_fast(),
            oversample: controls.oversample(),
            adaptive: controls.adaptive_mode() != AdaptiveComputeMode::Off,
            adaptive_mode: controls.adaptive_mode().to_f32() as u8,
            slim_override: controls.slim_override() as u8,
        }
    }

    fn save_settings(&self) -> Result<(), String> {
        self.current_settings().save()
    }

    fn reload_models(&mut self, announce: bool) {
        self.models = models::scan_models(&self.models_dirs);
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

    fn apply_filter(&mut self) {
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

    fn handle_key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
            self.request_quit();
            return;
        }
        if self.help_open {
            if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?')) {
                self.help_open = false;
            }
            return;
        }
        if self.preset_open {
            self.handle_preset_key(key);
            return;
        }
        if self.selector_open {
            self.handle_selector_key(key);
            return;
        }
        if self.device_open {
            self.handle_device_key(key);
            return;
        }
        if self.ir_open {
            self.handle_ir_key(key);
            return;
        }
        self.handle_main_key(key);
    }

    fn handle_main_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('m') => self.open_selector(),
            KeyCode::Char('a') => self.apply_audio_settings(),
            KeyCode::Char('s') if self.page == 5 => self.open_preset_save(),
            KeyCode::Char('r') | KeyCode::Char('R') if self.page == SYSTEM_PAGE => {
                self.collect_system()
            }
            KeyCode::Char('r') | KeyCode::F(5) => self.reload_models(true),
            KeyCode::Char('?') => self.help_open = true,
            KeyCode::Char('b') | KeyCode::Char(' ') => {
                let bypass = self.engine.controls.bypass();
                self.engine.controls.set_bypass(!bypass);
                self.status = format!("Bypass: {}", if bypass { "off" } else { "on" });
            }
            KeyCode::Tab => self.switch_page(true),
            KeyCode::BackTab => self.switch_page(false),
            KeyCode::Up => {
                if self.page == SYSTEM_PAGE {
                    self.selected_system = pages::system::move_selection(
                        self.system_report.as_ref(),
                        self.selected_system,
                        -1,
                    );
                } else {
                    let count = self.page_len();
                    self.selected_control = (self.selected_control + count - 1) % count;
                }
            }
            KeyCode::Down => {
                if self.page == SYSTEM_PAGE {
                    self.selected_system = pages::system::move_selection(
                        self.system_report.as_ref(),
                        self.selected_system,
                        1,
                    );
                } else {
                    let count = self.page_len();
                    self.selected_control = (self.selected_control + 1) % count;
                }
            }
            KeyCode::Left => self.adjust_page(-1.0, key.modifiers),
            KeyCode::Right => self.adjust_page(1.0, key.modifiers),
            KeyCode::Enter => self.activate_page(),
            _ => {}
        }
    }

    fn page_len(&self) -> usize {
        match self.page {
            0 => 4,
            1 => 9,
            2 => 4,
            3 => 8,
            4 => 2,
            5 => self.presets.len() + 1,
            _ => pages::system::selectable_count(self.system_report.as_ref()),
        }
    }

    fn audio_device(&self) -> String {
        let active = lock(&self.engine.active_device).clone();
        if active.is_empty() {
            self.device.clone()
        } else {
            active
        }
    }

    fn real_system_report(&self) -> SystemReport {
        pages::system::collect(&self.engine, self.audio_device(), self.rt_priority)
    }

    #[cfg(test)]
    fn next_system_report(&mut self) -> SystemReport {
        if let Some(collector) = self.system_collector.as_mut() {
            collector()
        } else {
            self.real_system_report()
        }
    }

    #[cfg(not(test))]
    fn next_system_report(&mut self) -> SystemReport {
        self.real_system_report()
    }

    fn collect_system(&mut self) {
        let previous =
            pages::system::selected_id(self.system_report.as_ref(), self.selected_system);
        let report = self.next_system_report();
        self.selected_system = previous
            .and_then(|id| pages::system::find_check(&report, id))
            .unwrap_or(0);
        self.system_report = Some(report);
    }

    #[cfg(test)]
    fn set_system_collector(&mut self, collector: impl FnMut() -> SystemReport + 'static) {
        self.system_collector = Some(Box::new(collector));
    }

    fn switch_page(&mut self, forward: bool) {
        self.page = if forward {
            (self.page + 1) % PAGE_COUNT
        } else {
            (self.page + PAGE_COUNT - 1) % PAGE_COUNT
        };
        self.selected_control = 0;
        if self.page == SYSTEM_PAGE {
            self.collect_system();
        }
    }

    fn activate_page(&mut self) {
        match (self.page, self.selected_control) {
            (0, 3) => {
                let bypass = self.engine.controls.bypass();
                self.engine.controls.set_bypass(!bypass);
            }
            (1, 0) => {
                let enabled = self.engine.controls.gate_enabled();
                self.engine.controls.set_gate_enabled(!enabled);
                self.status = format!("Gate: {}", if enabled { "off" } else { "on" });
            }
            (1, 5) => {
                let fast = self.engine.controls.activation_fast();
                self.engine.controls.set_activation_fast(!fast);
                self.status = format!("Activation: {}", if fast { "Standard" } else { "Fast" });
            }
            (1, 6) => {
                let next = (self.engine.controls.oversample() + 1) % 3;
                self.engine.controls.set_oversample(next);
                self.status = format!("Oversampling: {}", os_label(next));
            }
            (1, 7) => {
                let next = match self.engine.controls.adaptive_mode() {
                    AdaptiveComputeMode::Off => AdaptiveComputeMode::Conservative,
                    AdaptiveComputeMode::Conservative => AdaptiveComputeMode::Aggressive,
                    _ => AdaptiveComputeMode::Off,
                };
                self.engine.controls.set_adaptive_mode(next);
                self.status = format!("Adaptive quality: {}", adaptive_label(next));
            }
            (1, 8) => {
                let next = match self.engine.controls.slim_override() {
                    SlimOverride::Auto => SlimOverride::ForceFull,
                    SlimOverride::ForceFull => SlimOverride::ForceLite,
                    _ => SlimOverride::Auto,
                };
                self.engine.controls.set_slim_override(next);
                self.status = format!("Quality lock: {}", slim_label(next));
            }
            (2, 0) => self.open_ir_selector(),
            (2, 1) => {
                let enabled = self.engine.controls.cab_enabled();
                if self.cab_path.is_some() {
                    self.engine.controls.set_cab_enabled(!enabled);
                    self.status = format!("Cabinet: {}", if enabled { "off" } else { "on" });
                } else {
                    self.status = "No cabinet loaded: choose an IR.".to_string();
                }
            }
            (2, 2) => {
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
            (2, 3) => self.clear_cab(),
            (3, 0) => self.open_device_selector(),
            (3, 6) => {
                self.no_rt = !self.no_rt;
                self.audio_dirty = true;
                self.status = format!(
                    "Real-time: {} (press a to apply)",
                    if self.no_rt { "off" } else { "on" }
                );
            }
            (3, 7) => {
                self.rt_hardening = !self.rt_hardening;
                self.audio_dirty = true;
                self.status = format!(
                    "RT hardening: {} (press a to apply)",
                    if self.rt_hardening { "on" } else { "off" }
                );
            }
            (4, 0) => self.open_selector(),
            (4, 1) => self.reload_models(true),
            (5, 0) if self.presets.is_empty() => self.open_preset_save(),
            (5, _) if self.selected_control < self.presets.len() => {
                self.load_preset(self.selected_control);
            }
            (5, _) => self.open_preset_save(),
            _ => {}
        }
    }

    fn adjust_page(&mut self, direction: f32, modifiers: KeyModifiers) {
        let fine = modifiers.contains(KeyModifiers::SHIFT);
        match (self.page, self.selected_control) {
            (0, 0) => {
                let step = if fine { 0.1 } else { 1.0 } * direction;
                let value = (self.engine.controls.input_db() + step).clamp(-20.0, 20.0);
                self.engine.controls.set_input_db(value);
            }
            (0, 1) => {
                let step = if fine { 0.1 } else { 1.0 } * direction;
                let value = (self.engine.controls.output_db() + step).clamp(-20.0, 20.0);
                self.engine.controls.set_output_db(value);
            }
            (0, 2) => {
                let step = if fine { 0.1 } else { 1.0 } * direction;
                let value = (self.engine.controls.quality() + step).clamp(0.0, 1.0);
                self.engine.controls.set_quality(value);
            }
            (0, 3) => {
                let bypass = self.engine.controls.bypass();
                self.engine.controls.set_bypass(!bypass);
            }
            (1, 0) => {
                let enabled = self.engine.controls.gate_enabled();
                self.engine.controls.set_gate_enabled(!enabled);
                self.status = format!("Gate: {}", if enabled { "off" } else { "on" });
            }
            (1, 1) => {
                let step = if fine { 0.5 } else { 1.0 } * direction;
                self.engine
                    .controls
                    .set_gate_threshold_db(self.engine.controls.gate_threshold_db() + step);
            }
            (1, 2) => {
                let step = if fine { 0.5 } else { 1.0 } * direction;
                self.engine
                    .controls
                    .set_gate_hysteresis_db(self.engine.controls.gate_hysteresis_db() + step);
            }
            (1, 3) => {
                let step = if fine { 1 } else { 10 } * direction as i32;
                let value = self.engine.controls.gate_hold_ms() as i32 + step;
                self.engine
                    .controls
                    .set_gate_hold_ms(value.clamp(0, 500) as u32);
            }
            (1, 4) => {
                let step = if fine { 1 } else { 5 } * direction as i32;
                let value = self.engine.controls.gate_release_ms() as i32 + step;
                self.engine
                    .controls
                    .set_gate_release_ms(value.clamp(1, 200) as u32);
            }
            (1, 5) => {
                let fast = self.engine.controls.activation_fast();
                self.engine.controls.set_activation_fast(!fast);
                self.status = format!("Activation: {}", if fast { "Standard" } else { "Fast" });
            }
            (1, 6) => {
                let next = (self.engine.controls.oversample() + 1) % 3;
                self.engine.controls.set_oversample(next);
                self.status = format!("Oversampling: {}", os_label(next));
            }
            (1, 7) => {
                let next = match self.engine.controls.adaptive_mode() {
                    AdaptiveComputeMode::Off => AdaptiveComputeMode::Conservative,
                    AdaptiveComputeMode::Conservative => AdaptiveComputeMode::Aggressive,
                    _ => AdaptiveComputeMode::Off,
                };
                self.engine.controls.set_adaptive_mode(next);
                self.status = format!("Adaptive quality: {}", adaptive_label(next));
            }
            (1, 8) => {
                let next = match self.engine.controls.slim_override() {
                    SlimOverride::Auto => SlimOverride::ForceFull,
                    SlimOverride::ForceFull => SlimOverride::ForceLite,
                    _ => SlimOverride::Auto,
                };
                self.engine.controls.set_slim_override(next);
                self.status = format!("Quality lock: {}", slim_label(next));
            }
            (2, 0) => self.open_ir_selector(),
            (2, 1) => self.activate_page(),
            (2, 2) => self.activate_page(),
            (2, 3) => self.clear_cab(),
            (3, 0) => self.open_device_selector(),
            (3, 1) => self.change_period(direction, fine),
            (3, 2) => self.change_periods(direction),
            (3, 3) => self.change_buffer(direction),
            (3, 4) => self.change_channel(direction),
            (3, 5) => {
                let step = if fine { 1 } else { 5 } * direction as i32;
                self.rt_priority = (self.rt_priority + step).clamp(1, 99);
                self.audio_dirty = true;
                self.status = format!(
                    "Target RT priority: {} (press a to apply)",
                    self.rt_priority
                );
            }
            (3, 6) => self.activate_page(),
            _ => {}
        }
    }

    fn open_ir_selector(&mut self) {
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

    fn handle_ir_key(&mut self, key: KeyEvent) {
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

    fn load_ir_path(&mut self, path: PathBuf, normalize: bool) {
        let adapter = match build_cab_adapter(&path, normalize) {
            Ok(adapter) => adapter,
            Err(message) => {
                self.status = message;
                return;
            }
        };
        let latency = adapter.latency_samples() as u32;
        let Some(path_text) = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
        else {
            self.status = "Invalid IR name.".to_string();
            return;
        };
        if self.cab_requests.push(CabCommand::Set(adapter)).is_ok() {
            self.cab_path = Some(path);
            self.cab_normalize = normalize;
            self.cab_latency = latency;
            self.cab_clearing = false;
            self.engine.controls.set_cab_enabled(true);
            self.status = format!("Cabinet: {path_text} (latency {latency} samples)");
        } else {
            self.status = "Cabinet command queue full: try again.".to_string();
        }
    }

    fn clear_cab(&mut self) {
        if self.cab_requests.push(CabCommand::Clear).is_ok() {
            self.cab_path = None;
            self.cab_latency = 0;
            self.cab_clearing = true;
            self.status = "Cabinet: fading out…".to_string();
        } else {
            self.status = "Cabinet command queue full: try again.".to_string();
        }
    }

    fn sync_after_rollback(&mut self) {
        if !self.engine.rollback.load(Ordering::Acquire)
            || self.engine.telemetry.engine_state() != EngineState::Running
        {
            return;
        }
        if !self.engine.rollback.swap(false, Ordering::AcqRel) {
            return;
        }
        let telemetry = &self.engine.telemetry;
        let period = telemetry.period_frames.load(Ordering::Relaxed);
        let buffer = telemetry.buffer_frames.load(Ordering::Relaxed);
        if period > 0 {
            self.period = period;
        }
        if buffer > 0 {
            self.buffer = buffer;
            self.periods = (buffer / self.period.max(1)).clamp(2, 8);
        }
        self.input_channel = telemetry.input_channel.load(Ordering::Relaxed);
        let device = lock(&self.engine.active_device);
        if !device.is_empty() {
            self.device = device.clone();
        }
        let rt_priority = telemetry.rt_priority.load(Ordering::Relaxed);
        if rt_priority > 0 {
            self.rt_priority = rt_priority;
        }
        self.audio_dirty = false;
        self.status =
            "Configuration refused: restored the previous audio configuration.".to_string();
    }

    fn settle_cab_clear(&mut self) {
        if self.cab_clearing && !self.engine.telemetry.cab_active() {
            self.engine.controls.set_cab_enabled(false);
            self.cab_clearing = false;
        }
    }

    fn open_device_selector(&mut self) {
        let cards = devices::enumerate_cards();
        self.devices = cards
            .into_iter()
            .flat_map(|card| card.devices)
            .filter(|device| device.playback && device.capture)
            .collect();
        self.selected_device = self
            .devices
            .iter()
            .position(|device| device.hw_name() == self.device)
            .unwrap_or(0);
        if self.devices.is_empty() {
            self.status = "No duplex hw: PCM found.".to_string();
        }
        self.device_open = true;
    }

    fn handle_device_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.device_open = false,
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Up => {
                if !self.devices.is_empty() {
                    self.selected_device =
                        (self.selected_device + self.devices.len() - 1) % self.devices.len();
                }
            }
            KeyCode::Down => {
                if !self.devices.is_empty() {
                    self.selected_device = (self.selected_device + 1) % self.devices.len();
                }
            }
            KeyCode::Char('r') => self.open_device_selector(),
            KeyCode::Enter => {
                if let Some(device) = self.devices.get(self.selected_device) {
                    self.device = device.hw_name();
                    self.audio_dirty = true;
                    self.status = format!("Target device: {} (press a to apply)", self.device);
                }
                self.device_open = false;
            }
            _ => {}
        }
    }

    fn open_preset_save(&mut self) {
        self.preset_input.clear();
        self.preset_open = true;
        self.status = "Preset name then Enter (Esc cancels).".to_string();
    }

    fn handle_preset_key(&mut self, key: KeyEvent) {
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
                let settings = self.current_settings();
                match settings.save_preset(&name) {
                    Ok(()) => {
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
                    && self.preset_input.len() < 64 =>
            {
                self.preset_input.push(c);
            }
            _ => {}
        }
    }

    fn refresh_presets(&mut self) {
        self.presets = Settings::preset_names();
        self.selected_control = self
            .selected_control
            .min(self.presets.len().saturating_sub(1));
    }

    fn load_preset(&mut self, index: usize) {
        let Some(name) = self.presets.get(index).cloned() else {
            return;
        };
        let settings = match Settings::load_preset(&name) {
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
        settings.apply_to_controls(&self.engine.controls);
        self.period = settings.period;
        self.buffer = settings.buffer;
        self.periods = (self.buffer / self.period.max(1)).clamp(2, 8);
        self.input_channel = settings.input_channel;
        self.rt_priority = settings.rt_priority;
        self.no_rt = settings.no_rt;
        self.rt_hardening = settings.rt_hardening;
        self.device = settings.device.clone();
        self.audio_dirty = true;
        let mut config = Config::default();
        settings.apply_to_config(&mut config);
        if let Some(path) = config.model {
            if let Some(model) = ModelPath::from_path(&path) {
                if self.commands.push(AudioCommand::LoadModel(model)).is_err() {
                    self.status = "Command queue full: try again.".to_string();
                    return;
                }
            }
        }
        if let Some(ir) = config.initial_ir {
            self.load_ir_path(ir, config.ir_normalize);
        } else {
            self.clear_cab();
        }
        self.status = format!("Preset loaded: {name} (press a to apply the audio settings)");
    }

    fn handle_selector_key(&mut self, key: KeyEvent) {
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
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.filter.clear();
                self.apply_filter();
            }
            KeyCode::Char(character)
                if !key.modifiers.contains(KeyModifiers::CONTROL) && self.filter.len() < 128 =>
            {
                self.filter.push(character);
                self.apply_filter();
            }
            _ => {}
        }
    }

    fn move_selection(&mut self, delta: isize) {
        if self.filtered.is_empty() {
            self.selected_model = 0;
            return;
        }
        let last = self.filtered.len() - 1;
        let next = self.selected_model as isize + delta;
        self.selected_model = next.clamp(0, last as isize) as usize;
    }

    fn open_selector(&mut self) {
        if self.models.is_empty() {
            self.reload_models(false);
        }
        self.filter.clear();
        self.selected_model = 0;
        self.apply_filter();
        self.selector_open = true;
    }

    fn load_selected_model(&mut self) {
        let Some(index) = self.filtered.get(self.selected_model) else {
            self.status = "No model selected.".to_string();
            return;
        };
        let entry = &self.models[*index];
        let path = match models::absolute_model_path(&entry.path) {
            Ok(path) => path,
            Err(error) => {
                self.status = error.to_string();
                return;
            }
        };
        let Some(model) = ModelPath::from_path(&path) else {
            self.status = "Model path too long.".to_string();
            return;
        };
        if self.commands.push(AudioCommand::LoadModel(model)).is_ok() {
            self.status = format!("Load requested: {}", entry.name);
            self.selector_open = false;
        } else {
            self.status = "Command queue full: try again.".to_string();
        }
    }

    fn change_period(&mut self, direction: f32, shift: bool) {
        let next = if shift && direction < 0.0 {
            PERIOD_LADDER[0]
        } else if shift && direction > 0.0 {
            PERIOD_LADDER[PERIOD_LADDER.len() - 1]
        } else if direction < 0.0 {
            PERIOD_LADDER
                .iter()
                .rev()
                .copied()
                .find(|&rung| rung < self.period)
                .unwrap_or(PERIOD_LADDER[0])
        } else if direction > 0.0 {
            PERIOD_LADDER
                .iter()
                .copied()
                .find(|&rung| rung > self.period)
                .unwrap_or(PERIOD_LADDER[PERIOD_LADDER.len() - 1])
        } else {
            self.period
        };
        self.period = next;
        self.buffer = self.period.saturating_mul(self.periods);
        self.audio_dirty = true;
        self.status = format!("Target period: {} frames (press a to apply)", self.period);
    }

    fn change_periods(&mut self, direction: f32) {
        let next = self.periods as i32 + direction as i32;
        self.periods = next.clamp(2, 8) as u32;
        self.buffer = self.period.saturating_mul(self.periods);
        self.audio_dirty = true;
        self.status = format!("Target periods: {} (press a to apply)", self.periods);
    }

    fn change_buffer(&mut self, direction: f32) {
        let next = self.buffer as i32 + (self.period as i32 * direction as i32);
        self.buffer = next.clamp(
            self.period.saturating_mul(2) as i32,
            self.period.saturating_mul(8) as i32,
        ) as u32;
        self.periods = (self.buffer / self.period.max(1)).clamp(2, 8);
        self.buffer = self.period.saturating_mul(self.periods);
        self.audio_dirty = true;
        self.status = format!(
            "Target buffer: {} frames ({} periods) (press a to apply)",
            self.buffer, self.periods
        );
    }

    fn change_channel(&mut self, direction: f32) {
        let next = self.input_channel as i32 + direction as i32;
        self.input_channel = next.clamp(0, 31) as u32;
        self.audio_dirty = true;
        self.status = format!("Pending channel: {} (press a to apply)", self.input_channel);
    }

    fn apply_audio_settings(&mut self) {
        if !self.audio_dirty {
            self.status = "No pending audio change.".to_string();
            return;
        }
        if matches!(
            self.engine.telemetry.engine_state(),
            EngineState::Error | EngineState::Stopped
        ) {
            self.status = "Audio engine stopped: restart nam-tui.".to_string();
            return;
        }
        let capture_channels = self
            .engine
            .telemetry
            .capture_channels
            .load(Ordering::Relaxed);
        if capture_channels > 0 && self.input_channel >= capture_channels {
            self.status = format!(
                "Channel {} invalid: negotiated capture has {} channel(s).",
                self.input_channel, capture_channels
            );
            return;
        }
        let pending = EngineConfig {
            device: self.device.clone(),
            period: self.period,
            buffer: self.buffer,
            rate: self.config.rate,
            input_channel: self.input_channel,
            rt_priority: self.rt_priority,
            no_rt: self.no_rt,
            rt_hardening: self.rt_hardening,
            rt_cpu: self.config.rt_cpu,
            initial_model: None,
        };
        *lock(&self.engine.pending_config) = Some(pending);
        if self.commands.push(AudioCommand::Reconfigure).is_ok() {
            self.audio_dirty = false;
            self.status = "Audio restart: negotiating the new configuration…".to_string();
        } else {
            *lock(&self.engine.pending_config) = None;
            self.status = "Command queue full: try again.".to_string();
        }
    }

    fn request_quit(&mut self) {
        let _ = self.commands.push(AudioCommand::Quit);
        self.quit = true;
    }

    fn draw(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        if !self.housekeeping_pinned && self.housekeeping_attempts < 200 {
            self.housekeeping_pinned = crate::rt::pin_housekeeping(&self.engine);
            self.housekeeping_attempts = self.housekeeping_attempts.saturating_add(1);
        }
        let telemetry = &self.engine.telemetry;
        self.dsp_load = self.load_meter.update(
            telemetry.blocks.load(Ordering::Relaxed),
            telemetry.process_total_ns.load(Ordering::Relaxed),
            telemetry.period_frames.load(Ordering::Relaxed),
            telemetry.sample_rate.load(Ordering::Relaxed),
        );
        let load = self.dsp_load.clamp(0.0, 100.0) as u64;
        if self.dsp_history.len() == 120 {
            self.dsp_history.pop_front();
        }
        self.dsp_history.push_back(load);
        self.sync_after_rollback();
        self.settle_cab_clear();

        if area.width < 60 || area.height < 18 {
            let message = format!(
                "Terminal too small\n{}x{} (minimum 60x18)",
                area.width, area.height
            );
            let block = Block::default().borders(Borders::ALL).title(" nam-tui ");
            frame.render_widget(
                Paragraph::new(message)
                    .alignment(Alignment::Center)
                    .block(block),
                area,
            );
            return;
        }

        let compact = area.width < 100 || area.height < 28;
        let header_height = if compact { 8 } else { 6 };
        let chunks = Layout::vertical([
            Constraint::Length(header_height),
            Constraint::Length(1),
            Constraint::Min(4),
            Constraint::Length(5),
        ])
        .split(area);
        self.draw_header(frame, chunks[0], compact, compact);
        self.draw_tabs(frame, chunks[1]);
        if compact {
            self.draw_page(frame, chunks[2]);
        } else {
            let columns =
                Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)])
                    .split(chunks[2]);
            self.draw_signal(frame, columns[0]);
            self.draw_page(frame, columns[1]);
        }
        self.draw_footer(frame, chunks[3], compact);

        if self.selector_open {
            self.draw_model_selector(frame, area);
        }
        if self.device_open {
            self.draw_device_selector(frame, area);
        }
        if self.ir_open {
            self.draw_ir_selector(frame, area);
        }
        if self.preset_open {
            self.draw_preset_name(frame, area);
        }
        if self.help_open {
            self.draw_help(frame, area);
        }
    }

    fn draw_tabs(&self, frame: &mut Frame<'_>, area: Rect) {
        let tabs = Tabs::new(PAGE_LABELS)
            .select(self.page)
            .divider("|")
            .padding(" ", " ")
            .style(Style::new().fg(Color::DarkGray))
            .highlight_style(
                Style::new()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            );
        frame.render_widget(tabs, area);
    }

    fn draw_header(&self, frame: &mut Frame<'_>, area: Rect, compact: bool, show_levels: bool) {
        let telemetry = &self.engine.telemetry;
        let rate = telemetry.sample_rate.load(Ordering::Relaxed);
        let period = telemetry.period_frames.load(Ordering::Relaxed);
        let buffer = telemetry.buffer_frames.load(Ordering::Relaxed);
        let periods = telemetry.periods.load(Ordering::Relaxed);
        let capture_period = telemetry.capture_period_frames.load(Ordering::Relaxed);
        let playback_period = telemetry.playback_period_frames.load(Ordering::Relaxed);
        let capture_buffer = telemetry.capture_buffer_frames.load(Ordering::Relaxed);
        let playback_buffer = telemetry.playback_buffer_frames.load(Ordering::Relaxed);
        let capture_channels = telemetry.capture_channels.load(Ordering::Relaxed);
        let input_channel = telemetry.input_channel.load(Ordering::Relaxed);
        let playback_channels = telemetry.playback_channels.load(Ordering::Relaxed);
        let capture_format = FormatCode::from_u8(telemetry.capture_format.load(Ordering::Relaxed));
        let playback_format =
            FormatCode::from_u8(telemetry.playback_format.load(Ordering::Relaxed));
        let linked = telemetry.linked.load(Ordering::Relaxed);
        let model_path = telemetry.model_path.read();
        let model_arch = telemetry.model_arch.read();
        let model_topology = telemetry.model_topology.read();
        let applied_quality = f32::from_bits(telemetry.applied_quality.load(Ordering::Relaxed));
        let quality_supported = telemetry.quality_supported.load(Ordering::Relaxed);
        let model_state = telemetry.model_state();
        let engine_state = telemetry.engine_state();
        let percentiles = telemetry.percentiles();
        let dsp_load = self.dsp_load;
        let p99_load = if rate > 0 && period > 0 {
            percentiles.p99_us / (period as f32 / rate as f32 * 1.0e6) * 100.0
        } else {
            0.0
        };
        let estimated_us = telemetry.estimated_latency_us.load(Ordering::Relaxed);
        let capture_xruns = telemetry.capture_xruns.load(Ordering::Relaxed);
        let playback_xruns = telemetry.playback_xruns.load(Ordering::Relaxed);
        let model_loads = telemetry.model_loads.load(Ordering::Relaxed);
        let model_failures = telemetry.model_failures.load(Ordering::Relaxed);
        let audio_allocs = telemetry.audio_allocations.load(Ordering::Relaxed);
        let audio_deallocs = telemetry.audio_deallocations.load(Ordering::Relaxed);
        let input_peak = telemetry.input_peak();
        let output_peak = telemetry.output_peak();
        let input_clips = telemetry.input_clips.load(Ordering::Relaxed);
        let output_clips = telemetry.output_clips.load(Ordering::Relaxed);
        let rt_policy = telemetry.rt_policy.load(Ordering::Relaxed) as i32;
        let rt_priority = telemetry.rt_priority.load(Ordering::Relaxed);
        let mlock = telemetry.mlock.load(Ordering::Relaxed);
        let loader_alive = telemetry.loader_alive.load(Ordering::Relaxed);

        let label = Style::new().fg(Color::Cyan);
        let value = Style::new().add_modifier(Modifier::BOLD);
        let narrow = area.width < 78;
        let model_name = shorten(
            &model_name(&model_path),
            if narrow {
                24
            } else if compact {
                34
            } else {
                48
            },
        );
        let model_color = model_color(model_state);
        let arch = if model_arch.is_empty() {
            "—"
        } else {
            &model_arch
        };
        let topology = if model_topology.is_empty() {
            "—"
        } else {
            &model_topology
        };
        let quality = if quality_supported {
            format!("{applied_quality:.2}")
        } else {
            "fixed".to_string()
        };
        let rate_text = if rate == 0 {
            "—".to_string()
        } else {
            format!("{rate} Hz")
        };
        let period_text = if capture_period == playback_period {
            if capture_period == 0 {
                "P—".to_string()
            } else {
                format!("P{capture_period}")
            }
        } else {
            format!("P{capture_period}/{playback_period}")
        };
        let buffer_text = if capture_buffer == playback_buffer {
            if buffer == 0 {
                "B—".to_string()
            } else {
                format!("B{buffer}")
            }
        } else {
            format!("B{capture_buffer}/{playback_buffer}")
        };
        let link_text = if linked { "linked" } else { "split" };
        let rt_text = if rt_priority > 0 {
            format!("{} {}", rt::policy_label(rt_policy), rt_priority)
        } else {
            rt::policy_label(rt_policy).to_string()
        };

        let mut lines = Vec::with_capacity(6);
        let mut title_line = vec![
            Span::styled("Amp  ", label),
            Span::styled(model_name, value),
            Span::raw("  "),
            Span::styled(model_state_label(model_state), Style::new().fg(model_color)),
        ];
        if !compact {
            title_line.push(Span::raw("   "));
            title_line.push(Span::styled("NAM ", label));
            title_line.push(Span::raw(format!("{arch} / {topology}")));
            title_line.push(Span::raw("   "));
            title_line.push(Span::styled("Quality ", label));
            title_line.push(Span::raw(quality.clone()));
        }
        lines.push(Line::from(title_line));
        if compact {
            let arch = shorten(arch, if narrow { 14 } else { 22 });
            let topology = shorten(topology, if narrow { 12 } else { 20 });
            lines.push(Line::from(vec![
                Span::styled("NAM    ", label),
                Span::raw(format!("{arch} / {topology}")),
                Span::raw("   "),
                Span::styled("Quality ", label),
                Span::raw(quality),
            ]));
            let alsa = if narrow {
                format!(
                    "ALSA   {}  {}  {period_text}  {buffer_text}  ch{}",
                    self.device, rate_text, input_channel
                )
            } else {
                format!(
                    "ALSA   {}  {}  {period_text} {buffer_text} ({periods} p.)  channel {input_channel}  {link_text}",
                    self.device, rate_text
                )
            };
            lines.push(Line::from(alsa));
        } else {
            lines.push(Line::from(format!(
                "ALSA   {}  {}  {}ch {} -> {}ch {}  {period_text} {buffer_text} ({} p.)  ch{input_channel}  {link_text}",
                self.device,
                rate_text,
                capture_channels,
                capture_format.label(),
                playback_channels,
                playback_format.label(),
                periods
            )));
        }

        if show_levels {
            let clip_style = if input_peak >= 1.0 || output_peak >= 1.0 {
                Style::new().fg(Color::Yellow)
            } else {
                Style::new()
            };
            if narrow {
                lines.push(
                    Line::from(format!(
                        "In [{}] {:>5}  Out [{}] {:>5}",
                        level_bar_width(input_peak, 8),
                        level_db(input_peak),
                        level_bar_width(output_peak, 8),
                        level_db(output_peak)
                    ))
                    .style(clip_style),
                );
            } else {
                lines.push(
                    Line::from(vec![
                        Span::styled("In  ", label),
                        Span::styled(
                            level_bar(input_peak),
                            Style::new().fg(level_color(input_peak)),
                        ),
                        Span::raw(format!(" {:>6} dB   Out ", level_db(input_peak))),
                        Span::styled(
                            level_bar(output_peak),
                            Style::new().fg(level_color(output_peak)),
                        ),
                        Span::raw(format!(
                            " {:>6} dB   clip in/out {input_clips}/{output_clips}",
                            level_db(output_peak)
                        )),
                    ])
                    .style(clip_style),
                );
            }
        }

        if compact {
            if narrow {
                lines.push(Line::from(format!(
                    "Lat {:.1}ms  DSP {:.0}% p99 {:.0}%  xr {}/{}",
                    estimated_us as f32 / 1000.0,
                    dsp_load,
                    p99_load,
                    capture_xruns,
                    playback_xruns
                )));
                lines.push(Line::from(format!(
                    "Load {}  mod {}/{}  RT {}",
                    if loader_alive { "active" } else { "stopped" },
                    model_loads,
                    model_failures,
                    rt_text
                )));
            } else {
                lines.push(Line::from(format!(
                    "Lat {:.1} ms  •  DSP {:.1}% p99 {:.1}%  •  xruns {}/{}  •  RT {}",
                    estimated_us as f32 / 1000.0,
                    dsp_load,
                    p99_load,
                    capture_xruns,
                    playback_xruns,
                    rt_text
                )));
                lines.push(Line::from(format!(
                    "Loader {}  •  models {}/{}  •  alloc/dealloc {}/{}  •  engine {}",
                    if loader_alive { "active" } else { "stopped" },
                    model_loads,
                    model_failures,
                    audio_allocs,
                    audio_deallocs,
                    engine_state_label(engine_state)
                )));
            }
        } else {
            lines.push(Line::from(format!(
                "DSP {:.1}%  p99 {:.1}%  max {:.0} µs  •  OS {}  •  CAB {}  •  lat {:.1} ms  •  xr {}/{}",
                dsp_load,
                p99_load,
                percentiles.max_us,
                os_label(telemetry.oversample_factor()),
                if telemetry.cab_active() { "on" } else { "off" },
                estimated_us as f32 / 1000.0,
                capture_xruns,
                playback_xruns
            )));
            lines.push(Line::from(format!(
                "Loader {}  •  models {}/{}  •  alloc {}/{}  •  RT {}  •  mlock {}",
                if loader_alive { "active" } else { "stopped" },
                model_loads,
                model_failures,
                audio_allocs,
                audio_deallocs,
                rt_text,
                if mlock { "ON" } else { "OFF" }
            )));
        }

        let border = match engine_state {
            EngineState::Error => Color::Red,
            EngineState::Starting | EngineState::Recovering => Color::Yellow,
            _ => Color::Cyan,
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(border))
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(format!(
                " nam-tui {}  •  NAM guitar processor ",
                crate::version::display()
            ));
        frame.render_widget(Paragraph::new(Text::from(lines)).block(block), area);
    }

    fn draw_signal(&self, frame: &mut Frame<'_>, area: Rect) {
        let telemetry = &self.engine.telemetry;
        let rate = telemetry.sample_rate.load(Ordering::Relaxed);
        let period = telemetry.period_frames.load(Ordering::Relaxed);
        let buffer = telemetry.buffer_frames.load(Ordering::Relaxed);
        let periods = telemetry.periods.load(Ordering::Relaxed);
        let input_peak = telemetry.input_peak();
        let output_peak = telemetry.output_peak();
        let input_clips = telemetry.input_clips.load(Ordering::Relaxed);
        let output_clips = telemetry.output_clips.load(Ordering::Relaxed);
        let estimated_us = telemetry.estimated_latency_us.load(Ordering::Relaxed);
        let percentiles = telemetry.percentiles();
        let dsp_load = self.dsp_load;

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Cyan))
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(" Signal ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let chunks = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Min(3),
        ])
        .split(inner);

        let input_gauge = Gauge::default()
            .ratio(peak_ratio(input_peak))
            .label(format!("Input  {:>6} dB", level_db(input_peak)))
            .use_unicode(false)
            .gauge_style(Style::new().fg(level_color(input_peak)));
        frame.render_widget(input_gauge, chunks[0]);
        let output_gauge = Gauge::default()
            .ratio(peak_ratio(output_peak))
            .label(format!("Output  {:>6} dB", level_db(output_peak)))
            .use_unicode(false)
            .gauge_style(Style::new().fg(level_color(output_peak)));
        frame.render_widget(output_gauge, chunks[1]);

        let info = Text::from(vec![
            Line::from(format!(
                "Clip {}/{}  •  OS {}  •  CAB {}",
                input_clips,
                output_clips,
                os_label(telemetry.oversample_factor()),
                if telemetry.cab_active() { "on" } else { "off" }
            )),
            Line::from(format!(
                "Lat {:.1} ms  •  P{} B{} ({} p.)",
                estimated_us as f32 / 1000.0,
                period,
                buffer,
                periods
            )),
        ]);
        frame.render_widget(Paragraph::new(info).wrap(Wrap { trim: true }), chunks[2]);

        let spark_block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::DarkGray))
            .title(format!(" DSP load — {:.1}% avg ", dsp_load));
        let sparkline = Sparkline::default()
            .data(self.dsp_history.iter().copied())
            .max(100)
            .bar_set(ASCII_BARS)
            .style(Style::new().fg(Color::Cyan));
        frame.render_widget(sparkline.block(spark_block), chunks[3]);
        if percentiles.count > 0 && chunks[3].width >= 60 {
            let label = format!(
                "p99 {:.1}%  max {:.0} µs",
                percentiles.p99_us / (period.max(1) as f32 / rate.max(1) as f32 * 1.0e6) * 100.0,
                percentiles.max_us
            );
            let label_area = Rect {
                x: chunks[3].x + 1,
                y: chunks[3].y,
                width: chunks[3].width.saturating_sub(2),
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(label)
                    .alignment(Alignment::Right)
                    .style(Style::new().fg(Color::DarkGray)),
                label_area,
            );
        }
    }

    fn draw_footer(&self, frame: &mut Frame<'_>, area: Rect, compact: bool) {
        let fatal = self.engine.fatal();
        let notice = self.engine.telemetry.notice.read();
        let alsa_message = self.engine.telemetry.alsa_message.read();
        let model_message = self.engine.telemetry.model_message.read();
        let loader_message = self.engine.telemetry.loader_message.read();
        let last_log = self.engine.last_log().unwrap_or_default();

        let status = if let Some(fatal) = &fatal {
            format!("ERROR: {fatal}")
        } else if !self.status.is_empty() {
            self.status.clone()
        } else if !last_log.is_empty() {
            last_log
        } else {
            "Ready.".to_string()
        };
        let status_style = if fatal.is_some() {
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)
        } else {
            Style::new().add_modifier(Modifier::BOLD)
        };

        let mut lines = vec![Line::from(vec![
            Span::styled("> ", Style::new().fg(Color::Cyan)),
            Span::styled(status, status_style),
        ])];

        let mut messages = Vec::new();
        if !model_message.is_empty() {
            messages.push(format!("Model: {model_message}"));
        }
        if !loader_message.is_empty() {
            messages.push(format!("Loader: {loader_message}"));
        }
        if !notice.is_empty() {
            messages.push(format!("Engine: {notice}"));
        }
        if !alsa_message.is_empty() {
            messages.push(format!("ALSA: {alsa_message}"));
        }
        if compact {
            if !messages.is_empty() {
                lines.push(Line::from(Span::styled(
                    messages.join("  |  "),
                    Style::new().fg(Color::Yellow),
                )));
            }
        } else {
            if !model_message.is_empty() || !loader_message.is_empty() {
                let mut parts = Vec::new();
                if !model_message.is_empty() {
                    parts.push(format!("Model: {model_message}"));
                }
                if !loader_message.is_empty() {
                    parts.push(format!("Loader: {loader_message}"));
                }
                lines.push(Line::from(Span::styled(
                    parts.join("  |  "),
                    Style::new().fg(Color::Yellow),
                )));
            }
            if !notice.is_empty() || !alsa_message.is_empty() {
                let message = match (notice.is_empty(), alsa_message.is_empty()) {
                    (false, false) => format!("Engine: {notice}  |  ALSA: {alsa_message}"),
                    (false, true) => format!("Engine: {notice}"),
                    (true, false) => format!("ALSA: {alsa_message}"),
                    (true, true) => String::new(),
                };
                lines.push(Line::from(Span::styled(
                    message,
                    Style::new().fg(Color::Yellow),
                )));
            }
        }
        let hints = if self.page == SYSTEM_PAGE {
            "Tab page  ↑↓/←→  a apply  b bypass  m models  r refresh  ? help  q quit"
        } else {
            "Tab page  ↑↓/←→  a apply  b bypass  m models  ? help  q quit"
        };
        lines.push(Line::from(hints));

        let border = if fatal.is_some() {
            Color::Red
        } else {
            Color::DarkGray
        };
        let paragraph = Paragraph::new(Text::from(lines))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::new().fg(border))
                    .padding(Padding::horizontal(1))
                    .title(" Status "),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, area);
    }

    fn draw_model_selector(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 90 } else { 80 };
        let popup = centered_rect(area, width, 80);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Cyan))
            .title(" Models — Enter: load  Esc: close ");
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(inner);

        let filter_text = if self.filter.is_empty() {
            "Type to filter…".to_string()
        } else {
            self.filter.clone()
        };
        frame.render_widget(
            Paragraph::new(format!(
                "Filter: {filter_text}    ({} models)",
                self.filtered.len()
            ))
            .style(Style::new().fg(Color::Cyan)),
            chunks[0],
        );

        if self.filtered.is_empty() {
            let directories = self
                .models_dirs
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            frame.render_widget(
                Paragraph::new(format!(
                    "No .nam/.namb model found.\nDirectories: {}",
                    if directories.is_empty() {
                        "—"
                    } else {
                        directories.as_str()
                    }
                ))
                .wrap(Wrap { trim: true }),
                chunks[1],
            );
        } else {
            let visible = chunks[1].height.saturating_sub(1) as usize;
            let start = self
                .selected_model
                .saturating_sub(visible / 2)
                .min(self.filtered.len().saturating_sub(visible));
            let end = (start + visible).min(self.filtered.len());
            let rows = self.filtered[start..end]
                .iter()
                .map(|index| {
                    let entry = &self.models[*index];
                    Row::new(vec![
                        Cell::from(Span::styled(
                            entry.name.clone(),
                            Style::new().add_modifier(Modifier::BOLD),
                        )),
                        Cell::from(Span::styled(
                            entry.display_path(),
                            Style::new().fg(Color::DarkGray),
                        )),
                    ])
                })
                .collect::<Vec<_>>();
            let header = Row::new(["Model", "Path"])
                .style(Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD));
            let table = Table::new(
                rows,
                [Constraint::Percentage(38), Constraint::Percentage(62)],
            )
            .header(header)
            .column_spacing(1)
            .row_highlight_style(
                Style::new()
                    .bg(Color::DarkGray)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("> ");
            let mut state = TableState::default();
            state.select(Some(self.selected_model.saturating_sub(start)));
            frame.render_stateful_widget(table, chunks[1], &mut state);

            if self.filtered.len() > visible {
                let mut scrollbar = ScrollbarState::new(self.filtered.len())
                    .position(start)
                    .viewport_content_length(visible);
                frame.render_stateful_widget(
                    Scrollbar::new(ScrollbarOrientation::VerticalRight)
                        .thumb_symbol("#")
                        .track_symbol(Some("."))
                        .begin_symbol(None)
                        .end_symbol(None)
                        .style(Style::new().fg(Color::DarkGray)),
                    chunks[1],
                    &mut scrollbar,
                );
            }
        }

        frame.render_widget(
            Paragraph::new("↑↓ select  •  Enter load  •  Backspace clear  •  F5 rescan")
                .style(Style::new().fg(Color::DarkGray)),
            chunks[2],
        );
    }

    fn draw_ir_selector(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 92 } else { 78 };
        let popup = centered_rect(area, width, 75);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Cyan))
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(" Cabinet IR (.wav) ");
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::vertical([Constraint::Min(3), Constraint::Length(2)]).split(inner);

        if self.ir_files.is_empty() {
            let directories = self
                .ir_dirs
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            frame.render_widget(
                Paragraph::new(format!(
                    "No .wav file found.\n\nDirectories: {}",
                    if directories.is_empty() {
                        "—"
                    } else {
                        directories.as_str()
                    }
                ))
                .wrap(Wrap { trim: true }),
                chunks[0],
            );
        } else {
            let items = self
                .ir_files
                .iter()
                .map(|path| ListItem::new(Span::raw(path.display().to_string())))
                .collect::<Vec<_>>();
            let list = List::new(items)
                .highlight_style(
                    Style::new()
                        .bg(Color::DarkGray)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("> ");
            let mut state = ListState::default();
            state.select(Some(self.selected_ir));
            frame.render_stateful_widget(list, chunks[0], &mut state);
        }
        frame.render_widget(
            Paragraph::new("↑↓ select  Enter load  r rescan  Esc close")
                .style(Style::new().fg(Color::DarkGray)),
            chunks[1],
        );
    }

    fn draw_page(&self, frame: &mut Frame<'_>, area: Rect) {
        if self.page == SYSTEM_PAGE {
            pages::system::draw(
                frame,
                area,
                self.system_report.as_ref(),
                self.selected_system,
            );
            return;
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Blue))
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(format!(" Settings — {} ", PAGE_LABELS[self.page]));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let (list_area, info_area) = if inner.height >= 9 {
            let chunks = Layout::vertical([Constraint::Min(3), Constraint::Length(4)]).split(inner);
            (chunks[0], Some(chunks[1]))
        } else {
            (inner, None)
        };

        let items = match self.page {
            0 => pages::amp::items(self),
            1 => pages::dsp::items(self),
            2 => pages::cabinet::items(self),
            3 => pages::audio::items(self),
            4 => pages::model::items(self),
            5 => pages::presets::items(self),
            _ => Vec::new(),
        };
        draw_control_list(self, frame, list_area, items);

        let Some(info_area) = info_area else {
            return;
        };
        let data = pages::PageData::new(self);
        let info = match self.page {
            0 => pages::amp::info(&data),
            1 => pages::dsp::info(self, &data),
            2 => pages::cabinet::info(self, area),
            3 => pages::audio::info(self, &data),
            4 => pages::model::info(self, area, &data),
            5 => pages::presets::info(self),
            _ => Vec::new(),
        };
        draw_page_info(frame, info_area, info);
    }

    fn draw_device_selector(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 92 } else { 78 };
        let popup = centered_rect(area, width, 75);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Cyan))
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(" Duplex hw: devices ");
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::vertical([Constraint::Min(3), Constraint::Length(2)]).split(inner);

        if self.devices.is_empty() {
            frame.render_widget(
                Paragraph::new("No duplex hw: PCM found.\n\nCheck /dev/snd and ALSA permissions.")
                    .wrap(Wrap { trim: true }),
                chunks[0],
            );
        } else {
            let items = self
                .devices
                .iter()
                .map(|device| {
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            device.hw_name(),
                            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("  "),
                        Span::raw(device.name.clone()),
                    ]))
                })
                .collect::<Vec<_>>();
            let list = List::new(items)
                .highlight_style(
                    Style::new()
                        .bg(Color::DarkGray)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("> ");
            let mut state = ListState::default();
            state.select(Some(self.selected_device));
            frame.render_stateful_widget(list, chunks[0], &mut state);
        }
        frame.render_widget(
            Paragraph::new("↑↓ select  Enter apply  r rescan  Esc close")
                .style(Style::new().fg(Color::DarkGray)),
            chunks[1],
        );
    }

    fn draw_preset_name(&self, frame: &mut Frame<'_>, area: Rect) {
        let popup = centered_rect(area, 60, 30);
        frame.render_widget(Clear, popup);
        let lines = vec![
            Line::from("Preset name:"),
            Line::from(format!("{}_", self.preset_input)),
            Line::from(""),
            Line::from("Enter: save  •  Esc: cancel"),
            Line::from("Letters, digits, space, '-', '_' and '.'"),
        ];
        frame.render_widget(
            Paragraph::new(Text::from(lines))
                .wrap(Wrap { trim: true })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(Style::new().fg(Color::Yellow))
                        .padding(Padding::horizontal(1))
                        .title(" Save preset "),
                ),
            popup,
        );
    }

    fn draw_help(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 90 } else { 70 };
        let height = if area.height < 28 { 92 } else { 80 };
        let popup = centered_rect(area, width, height);
        frame.render_widget(Clear, popup);
        let lines = vec![
            Line::from("Tab/Shift-Tab: pages; ↑↓ control; ←→ adjust (Shift = end)"),
            Line::from("b or Space: toggle bypass"),
            Line::from("Period/Periods/Buffer/Channel: arrows, then press a to apply"),
            Line::from("m: select a .nam / .namb model"),
            Line::from("Pages: Amp, DSP, Cabinet, Audio, Model, Presets, System"),
            Line::from("Presets: Enter loads, s saves the current state"),
            Line::from("r or F5: rescan model directories (System page: refresh the report)"),
            Line::from("q or Ctrl-C: quit"),
            Line::from(""),
            Line::from("Bypass: 10 ms dry/wet crossfade, click-free."),
            Line::from("Quality: off-RT reload; current model keeps playing."),
            Line::from("Audio/Cabinet: hw: PCM, RT priority, latency, buffer, .wav IR."),
            Line::from("a: apply audio settings (ALSA restarts; model and IR stay loaded)."),
            Line::from("Estimated latency excludes ADC/DAC converters."),
            Line::from("Esc or ?: close this help"),
        ];
        let paragraph = Paragraph::new(Text::from(lines))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::new().fg(Color::Cyan))
                    .title(" Help "),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }
}

fn draw_control_list(app: &App, frame: &mut Frame<'_>, area: Rect, items: Vec<ListItem<'static>>) {
    let list = List::new(items)
        .highlight_style(
            Style::new()
                .bg(Color::DarkGray)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("> ");
    let mut state = ListState::default();
    state.select(Some(
        app.selected_control.min(app.page_len().saturating_sub(1)),
    ));
    frame.render_stateful_widget(list, area, &mut state);
}

fn draw_page_info(frame: &mut Frame<'_>, area: Rect, info: Vec<Line<'static>>) {
    frame.render_widget(
        Paragraph::new(Text::from(info)).wrap(Wrap { trim: true }),
        area,
    );
}

fn centered_rect(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let vertical = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(area);
    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(vertical[1])[1]
}

fn model_name(path: &str) -> String {
    if path.is_empty() {
        return "none".to_string();
    }
    std::path::Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn build_cab_adapter(
    path: &std::path::Path,
    normalize: bool,
) -> Result<Box<CabSimAdapter>, String> {
    let ir =
        CabSimIr::load(path, 48_000, normalize).map_err(|error| format!("IR loading: {error}"))?;
    let engine =
        ConvEngine::new(&ir.samples, CAB_PARTITION).map_err(|error| format!("IR: {error}"))?;
    CabSimAdapter::new(Box::new(engine))
        .map(Box::new)
        .map_err(|error| format!("IR adapter: {error}"))
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut shortened: String = text.chars().take(max.saturating_sub(3)).collect();
    shortened.push('…');
    shortened
}

fn control_item(
    label: &str,
    value: String,
    value_style: Style,
    bar: Option<String>,
) -> ListItem<'static> {
    let mut spans = vec![
        Span::styled(format!("{label:<13}"), Style::new().fg(Color::Cyan)),
        Span::styled(value, value_style),
    ];
    if let Some(bar) = bar {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(bar, Style::new().fg(Color::Green)));
    }
    ListItem::new(Line::from(spans))
}

fn meter_bar(value: f32, min: f32, max: f32, width: usize) -> String {
    let normalized = ((value - min) / (max - min)).clamp(0.0, 1.0);
    let filled = (normalized * width as f32).round() as usize;
    format!("{}{}", "#".repeat(filled), "-".repeat(width - filled))
}

fn level_bar_width(peak: f32, width: usize) -> String {
    let db = if peak > 1.0e-6 {
        20.0 * peak.log10()
    } else {
        -60.0
    };
    meter_bar(db, -60.0, 0.0, width)
}

fn level_bar(peak: f32) -> String {
    level_bar_width(peak, 10)
}

fn adaptive_state_label(state: u8) -> &'static str {
    match state {
        0 => "Full",
        1 => "Reduced",
        2 => "Minimal",
        _ => "Off",
    }
}

fn adaptive_label(mode: AdaptiveComputeMode) -> &'static str {
    match mode {
        AdaptiveComputeMode::Off => "Off",
        AdaptiveComputeMode::Conservative => "Conservative",
        AdaptiveComputeMode::Aggressive => "Aggressive",
        _ => "?",
    }
}

fn slim_label(mode: SlimOverride) -> &'static str {
    match mode {
        SlimOverride::Auto => "Auto",
        SlimOverride::ForceFull => "Full",
        SlimOverride::ForceLite => "Lite",
        _ => "?",
    }
}

fn os_label(factor: u8) -> &'static str {
    match factor {
        1 => "2x",
        2 => "4x",
        _ => "off",
    }
}

fn peak_ratio(peak: f32) -> f64 {
    let db = if peak > 1.0e-6 {
        20.0 * peak.log10()
    } else {
        -60.0
    };
    f64::from(((db + 60.0) / 60.0).clamp(0.0, 1.0))
}

fn level_color(peak: f32) -> Color {
    if peak >= 1.0 {
        Color::Red
    } else if peak >= 0.5 {
        Color::Yellow
    } else if peak > 1.0e-5 {
        Color::Green
    } else {
        Color::DarkGray
    }
}

fn level_db(peak: f32) -> String {
    if !peak.is_finite() || peak < 1.0e-5 {
        "—".to_string()
    } else {
        format!("{:+.1}", 20.0 * peak.log10())
    }
}

fn model_state_label(state: ModelState) -> &'static str {
    match state {
        ModelState::None => "[none]",
        ModelState::Loading => "[loading…]",
        ModelState::Active => "[active]",
        ModelState::Failed => "[failed]",
    }
}

fn model_color(state: ModelState) -> Color {
    match state {
        ModelState::Active => Color::Green,
        ModelState::Loading => Color::Yellow,
        ModelState::Failed => Color::Red,
        ModelState::None => Color::DarkGray,
    }
}

fn engine_state_label(state: EngineState) -> &'static str {
    match state {
        EngineState::Starting => "starting",
        EngineState::Running => "running",
        EngineState::Recovering => "recovering",
        EngineState::Stopped => "stopped",
        EngineState::Error => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::{split_queues, AudioQueues};
    use crate::system::{Permission, Scope, Status, SystemCheck};
    use ratatui::backend::TestBackend;
    use std::sync::atomic::AtomicUsize;
    use std::sync::Mutex;

    fn test_app() -> App {
        test_app_with_queues().0
    }

    fn test_app_with_queues() -> (App, AudioQueues) {
        let engine = Arc::new(EngineShared::new());
        engine.telemetry.set_engine_state(EngineState::Running);
        engine
            .telemetry
            .sample_rate
            .store(48_000, Ordering::Relaxed);
        engine.telemetry.period_frames.store(128, Ordering::Relaxed);
        engine.telemetry.buffer_frames.store(256, Ordering::Relaxed);
        engine.telemetry.periods.store(2, Ordering::Relaxed);
        engine
            .telemetry
            .capture_buffer_frames
            .store(256, Ordering::Relaxed);
        engine
            .telemetry
            .playback_buffer_frames
            .store(256, Ordering::Relaxed);
        engine
            .telemetry
            .capture_channels
            .store(2, Ordering::Relaxed);
        engine
            .telemetry
            .playback_channels
            .store(2, Ordering::Relaxed);
        engine
            .telemetry
            .capture_period_frames
            .store(128, Ordering::Relaxed);
        engine
            .telemetry
            .playback_period_frames
            .store(128, Ordering::Relaxed);
        engine.telemetry.model_path.write(b"/tmp/amp.nam");
        engine.telemetry.set_model_state(ModelState::Active);
        let (ui, audio, _) = split_queues();
        let mut app = App::new(engine, ui, Config::default(), Vec::new());
        app.set_system_collector(|| SystemReport::new(Vec::new()));
        (app, audio)
    }

    fn system_check(id: &'static str, section: &'static str, value: &str) -> SystemCheck {
        SystemCheck::new(
            id,
            section,
            Status::Info,
            value,
            "test",
            Permission::User,
            Scope::Both,
        )
    }

    fn kernel_report(ids: &[&'static str]) -> SystemReport {
        SystemReport::new(
            ids.iter()
                .map(|id| system_check(id, "kernel", "value"))
                .collect(),
        )
    }

    fn counting_app() -> (App, Arc<AtomicUsize>, Arc<Mutex<SystemReport>>) {
        let mut app = test_app();
        let calls = Arc::new(AtomicUsize::new(0));
        let next = Arc::new(Mutex::new(SystemReport::new(Vec::new())));
        app.set_system_collector({
            let calls = Arc::clone(&calls);
            let next = Arc::clone(&next);
            move || {
                calls.fetch_add(1, Ordering::SeqCst);
                next.lock().expect("injected report").clone()
            }
        });
        (app, calls, next)
    }

    fn render_size(app: &mut App, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    fn render(app: &mut App) -> String {
        render_size(app, 120, 40)
    }

    #[test]
    fn dsp_sparkline_keeps_a_fixed_scale() {
        let mut app = test_app();
        app.dsp_history = (0..80).map(|_| 8).collect();
        let text = render_size(&mut app, 100, 30);
        assert!(
            text.matches('#').count() < 80,
            "10% must not fill the graph"
        );
    }

    #[test]
    #[ignore = "regenerates docs/screenshot.txt"]
    fn write_main_screen_capture() {
        let mut app = test_app();
        app.engine
            .telemetry
            .model_path
            .write(b"tests/fixtures/models/wavenet_small.nam");
        app.engine.telemetry.model_arch.write(b"WaveNet");
        app.engine.telemetry.model_topology.write(b"A1 small");
        app.engine.telemetry.model_profile.write(b"specialized");
        app.engine
            .telemetry
            .model_message
            .write(b"wavenet_small loaded");
        app.engine.telemetry.model_loads.store(4, Ordering::Relaxed);
        app.engine
            .telemetry
            .loader_alive
            .store(true, Ordering::Relaxed);
        app.engine
            .telemetry
            .quality_supported
            .store(false, Ordering::Relaxed);
        app.models_dirs = vec![
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models")
        ];
        app.reload_models(false);
        let noun = if app.models.len() == 1 {
            "model"
        } else {
            "models"
        };
        app.status = format!("{} {noun} found.", app.models.len());
        app.engine.telemetry.set_model_state(ModelState::Active);
        app.engine.telemetry.set_cab(true, 64);
        app.engine.controls.set_cab_enabled(true);
        app.cab_path = Some(std::path::PathBuf::from(
            "~/.local/share/nam/irs/cabinet-demo.wav",
        ));
        app.cab_latency = 64;
        app.device = "hw:CARD=U192k,DEV=0".to_string();
        app.engine
            .telemetry
            .rt_policy
            .store(libc::SCHED_FIFO as u8, Ordering::Relaxed);
        app.engine
            .telemetry
            .rt_priority
            .store(70, Ordering::Relaxed);
        app.engine.telemetry.rt_cpu.store(2, Ordering::Relaxed);
        app.engine.telemetry.rt_tid.store(4242, Ordering::Relaxed);
        app.engine
            .telemetry
            .rt_isolated
            .store(true, Ordering::Relaxed);
        app.engine.telemetry.mlock.store(true, Ordering::Relaxed);
        app.engine.telemetry.linked.store(true, Ordering::Relaxed);
        app.engine
            .telemetry
            .input_channel
            .store(0, Ordering::Relaxed);
        app.engine
            .telemetry
            .capture_xruns
            .store(0, Ordering::Relaxed);
        app.engine
            .telemetry
            .playback_xruns
            .store(0, Ordering::Relaxed);
        app.engine
            .telemetry
            .estimated_latency_us
            .store(12_000, Ordering::Relaxed);
        app.dsp_load = 12.0;
        app.dsp_history = (0..80).map(|_| 8).collect();
        app.engine
            .telemetry
            .capture_format
            .store(2, Ordering::Relaxed);
        app.engine
            .telemetry
            .playback_format
            .store(2, Ordering::Relaxed);
        app.engine.controls.set_input_db(-6.0);
        app.engine.controls.set_output_db(3.0);
        app.engine.controls.set_quality(1.0);
        app.engine.controls.set_oversample(2);
        app.engine.telemetry.set_oversample(2, 64);
        app.engine.telemetry.set_levels(0.42, 0, 0.37, 0);
        app.engine.telemetry.set_model_cost_ns(120.0);
        app.engine.loader_alive.store(true, Ordering::Release);
        app.engine
            .telemetry
            .sample_rate
            .store(48_000, Ordering::Relaxed);
        app.engine
            .telemetry
            .period_frames
            .store(128, Ordering::Relaxed);
        app.engine
            .telemetry
            .buffer_frames
            .store(256, Ordering::Relaxed);
        app.engine.telemetry.periods.store(2, Ordering::Relaxed);
        app.engine.telemetry.blocks.store(12_480, Ordering::Relaxed);
        app.engine
            .telemetry
            .process_total_ns
            .store(10_450_000_000, Ordering::Relaxed);
        app.load_meter.update(12_480, 10_450_000_000, 128, 48_000);
        app.engine.telemetry.blocks.store(12_481, Ordering::Relaxed);
        app.engine
            .telemetry
            .process_total_ns
            .store(10_450_213_000, Ordering::Relaxed);
        app.engine.telemetry.record_cycle(270_000);
        app.engine.telemetry.set_engine_state(EngineState::Running);
        let backend = TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        let mut text = String::new();
        for (index, cell) in buffer.content().iter().enumerate() {
            text.push_str(cell.symbol());
            if (index + 1) % width == 0 {
                text.push('\n');
            }
        }
        std::fs::write(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("docs/screenshot.txt"),
            text,
        )
        .expect("write screenshot");
    }

    #[test]
    fn main_screen_contains_english_labels_and_model() {
        let mut app = test_app();
        let text = render(&mut app);
        assert!(text.contains("guitar processor"));
        assert!(text.contains("Settings — Amp"));
        assert!(text.contains("Amp"));
        assert!(text.contains("amp"));
        assert!(text.contains("Bypass"));
        assert!(text.contains("quit"));
    }

    #[test]
    fn arrow_keys_adjust_selected_control() {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.engine.controls.input_db(), 1.0);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(app.engine.controls.output_db(), -0.1);
    }

    #[test]
    fn level_bar_is_bounded_and_shows_signal() {
        assert_eq!(level_bar(0.0).chars().count(), 10);
        assert!(!level_bar(0.0).contains('#'));
        assert_eq!(level_bar(1.0), "##########");
        assert_eq!(level_bar(1.0).chars().filter(|c| *c == '#').count(), 10);
        assert_eq!(level_db(0.0), "—");
        assert_eq!(level_db(1.0), "+0.0");
    }

    #[test]
    fn dsp_page_controls_gate_and_activation() {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.page, 1);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.engine.controls.gate_enabled());
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.engine.controls.gate_threshold_db(), -59.0);
        for _ in 0..4 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.engine.controls.activation_fast());
    }

    #[test]
    fn buffer_control_changes_by_one_period() {
        let mut app = test_app();
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.buffer, 384);
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let pending = lock(&app.engine.pending_config)
            .take()
            .expect("pending config");
        assert_eq!(pending.buffer, 384);
        assert_eq!(pending.period, 128);
    }

    #[test]
    fn periods_control_updates_buffer() {
        let mut app = test_app();
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        for _ in 0..2 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.periods, 3);
        assert_eq!(app.buffer, 384);
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let pending = lock(&app.engine.pending_config)
            .take()
            .expect("pending config");
        assert_eq!(pending.buffer, 384);
    }

    fn select_audio_period_control(app: &mut App) {
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }

    #[test]
    fn period_ladder_walks_every_rung_in_both_directions() {
        let mut app = test_app();
        select_audio_period_control(&mut app);
        app.period = PERIOD_LADDER[0];
        let mut seen = vec![app.period];
        for _ in 1..PERIOD_LADDER.len() {
            app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
            seen.push(app.period);
        }
        assert_eq!(seen, PERIOD_LADDER.to_vec());
        assert_eq!(app.buffer, app.period * app.periods);
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.period, 1024);

        let mut seen = vec![app.period];
        for _ in 1..PERIOD_LADDER.len() {
            app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
            seen.push(app.period);
        }
        let mut descending = PERIOD_LADDER.to_vec();
        descending.reverse();
        assert_eq!(seen, descending);
        assert_eq!(app.buffer, app.period * app.periods);
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.period, 8);
    }

    #[test]
    fn shift_moves_the_period_to_the_ladder_ends() {
        let mut app = test_app();
        select_audio_period_control(&mut app);
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
        assert_eq!(app.period, 1024);
        assert_eq!(app.buffer, 2048);
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(app.period, 8);
        assert_eq!(app.buffer, 16);
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        assert_eq!(app.period, 8);
    }

    #[test]
    fn off_ladder_period_snaps_to_the_next_rung() {
        let mut app = test_app();
        select_audio_period_control(&mut app);
        app.period = 100;
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.period, 128);
        assert_eq!(app.buffer, 256);
        app.period = 100;
        app.buffer = 200;
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
        assert_eq!(app.period, 96);
        assert_eq!(app.buffer, 192);
    }

    #[test]
    fn latency_controls_are_applied_through_reconfigure_command() {
        let (mut app, mut audio) = test_app_with_queues();
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.period, 192);
        assert!(app.audio_dirty);
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        assert!(!app.audio_dirty);
        let pending = lock(&app.engine.pending_config)
            .take()
            .expect("pending config");
        assert_eq!(pending.period, 192);
        assert_eq!(pending.buffer, 384);
        assert_eq!(pending.input_channel, 0);
        assert!(matches!(
            audio.commands.pop(),
            Some(AudioCommand::Reconfigure)
        ));
    }

    #[test]
    fn cabinet_loads_a_wav_into_the_audio_queue() {
        let root = std::env::temp_dir().join(format!("nam-tui-ir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp ir");
        let wav = root.join("test.wav");
        write_test_wav(&wav);
        let config = Config {
            ir_dirs: vec![root.clone()],
            ..Config::default()
        };
        let engine = Arc::new(EngineShared::new());
        engine.telemetry.set_engine_state(EngineState::Running);
        let (ui, mut audio, _) = split_queues();
        let mut app = App::new(engine, ui, config, Vec::new());
        app.load_ir_path(wav.clone(), true);
        assert_eq!(app.cab_path.as_deref(), Some(wav.as_path()));
        assert!(app.engine.controls.cab_enabled());
        assert!(matches!(audio.cab_requests.pop(), Some(CabCommand::Set(_))));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    fn write_test_wav(path: &std::path::Path) {
        let samples = [i16::MAX, 0, 0, 0];
        let data_len = (samples.len() * 2) as u32;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&48_000u32.to_le_bytes());
        bytes.extend_from_slice(&96_000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for sample in samples {
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, bytes).expect("write wav");
    }

    #[test]
    fn cabinet_clear_is_deferred_until_the_fade_finishes() {
        let root = std::env::temp_dir().join(format!("nam-tui-ir-clear-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp ir");
        let wav = root.join("test.wav");
        write_test_wav(&wav);
        let config = Config {
            ir_dirs: vec![root.clone()],
            ..Config::default()
        };
        let engine = Arc::new(EngineShared::new());
        engine.telemetry.set_engine_state(EngineState::Running);
        let (ui, mut audio, _) = split_queues();
        let mut app = App::new(engine, ui, config, Vec::new());
        app.load_ir_path(wav, true);
        let _ = audio.cab_requests.pop();
        app.clear_cab();
        assert!(app.cab_path.is_none());
        assert!(app.cab_clearing);
        assert!(app.engine.controls.cab_enabled());
        app.settle_cab_clear();
        assert!(!app.engine.controls.cab_enabled());
        assert!(!app.cab_clearing);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn cabinet_tab_opens_ir_selector() {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.page, 2);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.ir_open);
        let text = render(&mut app);
        assert!(text.contains("Cabinet IR"));
        assert!(text.contains("Esc"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.ir_open);
    }

    #[test]
    fn audio_page_shows_readable_rt_values() {
        let app = test_app();
        app.engine.telemetry.rt_reason.write(b"chosen by heuristic");
        app.engine.telemetry.rt_housekeeping.write(b"0-1,4-7");
        let data = pages::PageData::new(&app);
        let lines: Vec<String> = pages::audio::info(&app, &data)
            .iter()
            .map(|line| {
                line.spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect::<String>()
            })
            .collect();
        assert!(lines.contains(
            &"RT selection: isolated no  •  housekeeping 0-1,4-7  •  reason chosen by heuristic"
                .to_string()
        ));
    }

    #[test]
    fn audio_page_edits_rt_and_latency() {
        let mut app = test_app();
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        assert_eq!(app.page, 3);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.period, 192);
        for _ in 0..4 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.rt_priority, 75);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.no_rt);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.rt_hardening);
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let pending = lock(&app.engine.pending_config)
            .take()
            .expect("pending config");
        assert_eq!(pending.period, 192);
        assert_eq!(pending.rt_priority, 75);
        assert!(pending.no_rt);
        assert!(pending.rt_hardening);
    }

    #[test]
    fn device_selector_opens_and_closes() {
        let mut app = test_app();
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.device_open);
        let text = render(&mut app);
        assert!(text.contains("Duplex hw: devices"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.device_open);
    }

    #[test]
    fn wide_layout_shows_the_signal() {
        let mut app = test_app();
        let text = render_size(&mut app, 140, 40);
        assert!(text.contains("Signal"));
        assert!(text.contains("Input"));
        assert!(text.contains("Lat"));
    }

    #[test]
    fn eighty_by_twenty_four_keeps_the_controls_readable() {
        let mut app = test_app();
        for _ in 0..3 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        let text = render_size(&mut app, 80, 24);
        assert!(text.contains("Device"));
        assert!(text.contains("Buffer"));
        assert!(text.contains("ALSA"));
        assert!(text.contains("quit"));
    }

    #[test]
    fn small_terminal_gets_a_clear_message() {
        let mut app = test_app();
        let text = render_size(&mut app, 50, 15);
        assert!(text.contains("Terminal too small"));
        assert!(text.contains("60x18"));
    }

    #[test]
    fn minimum_size_stays_readable() {
        let mut app = test_app();
        let text = render_size(&mut app, 60, 18);
        assert!(text.contains("ALSA"));
        assert!(!text.contains("Terminal too small"));
    }

    #[test]
    fn rollback_sync_clears_the_flag_and_refreshes_audio_fields() {
        let (mut app, _audio) = test_app_with_queues();
        app.engine
            .telemetry
            .period_frames
            .store(256, Ordering::Relaxed);
        app.engine
            .telemetry
            .buffer_frames
            .store(512, Ordering::Relaxed);
        app.engine
            .telemetry
            .input_channel
            .store(1, Ordering::Relaxed);
        app.engine
            .telemetry
            .rt_priority
            .store(70, Ordering::Relaxed);
        *lock(&app.engine.active_device) = "hw:2,0".to_string();
        app.engine.rollback.store(true, Ordering::Release);
        app.period = 128;
        app.buffer = 256;
        app.device = "hw:1,0".to_string();
        app.audio_dirty = true;
        app.sync_after_rollback();
        assert!(!app.engine.rollback.load(Ordering::Acquire));
        assert_eq!(app.period, 256);
        assert_eq!(app.buffer, 512);
        assert_eq!(app.periods, 2);
        assert_eq!(app.input_channel, 1);
        assert_eq!(app.device, "hw:2,0");
        assert!(!app.audio_dirty);
    }

    #[test]
    fn presets_page_opens_the_save_popup() {
        let mut app = test_app();
        for _ in 0..5 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        assert_eq!(app.page, 5);
        app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        assert!(app.preset_open);
        let text = render_size(&mut app, 100, 30);
        assert!(text.contains("Preset name"));
        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.preset_open);
    }

    #[test]
    fn dsp_page_exposes_nam_adaptive_modes_and_slim_override() {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        for _ in 0..7 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.engine.controls.adaptive_mode(),
            AdaptiveComputeMode::Conservative
        );
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.engine.controls.adaptive_mode(),
            AdaptiveComputeMode::Aggressive
        );
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(
            app.engine.controls.adaptive_mode(),
            AdaptiveComputeMode::Off
        );
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.engine.controls.slim_override(), SlimOverride::ForceFull);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.engine.controls.slim_override(), SlimOverride::ForceLite);
    }

    #[test]
    fn dsp_page_fits_a_small_tty() {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        let text = render_size(&mut app, 60, 18);
        assert!(text.contains("DSP"));
        assert!(text.contains("Gate"));
    }

    #[test]
    fn dsp_page_cycles_oversampling() {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        for _ in 0..6 {
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        }
        assert_eq!(app.selected_control, 6);
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(app.engine.controls.oversample(), 1);
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        assert_eq!(app.engine.controls.oversample(), 2);
    }

    #[test]
    fn queue_full_model_selection_does_not_change_desired_model() {
        let root = std::env::temp_dir().join(format!("nam-tui-desired-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp models");
        std::fs::write(root.join("amp.nam"), b"x").expect("model");
        let engine = Arc::new(EngineShared::new());
        engine.telemetry.set_engine_state(EngineState::Running);
        let (ui, _audio, _loader) = split_queues();
        let mut app = App::new(engine, ui, Config::default(), vec![root.clone()]);
        let old = std::path::PathBuf::from("/tmp/old.nam");
        *lock(&app.engine.desired_model) = Some(old.clone());
        while app.commands.push(AudioCommand::Quit).is_ok() {}
        app.open_selector();
        app.load_selected_model();
        assert_eq!(
            lock(&app.engine.desired_model).as_deref(),
            Some(old.as_path())
        );
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn model_selector_renders_a_table() {
        let root = std::env::temp_dir().join(format!("nam-tui-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp models");
        std::fs::write(root.join("amp.nam"), b"x").expect("model a");
        std::fs::write(root.join("bass.nam"), b"x").expect("model b");
        let engine = Arc::new(EngineShared::new());
        engine.telemetry.set_engine_state(EngineState::Running);
        let (ui, _, _) = split_queues();
        let mut app = App::new(engine, ui, Config::default(), vec![root.clone()]);
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        let text = render(&mut app);
        assert!(text.contains("Model"));
        assert!(text.contains("amp.nam"));
        assert!(text.contains("bass.nam"));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn bypass_shortcut_toggles_and_selector_draws() {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
        assert!(app.engine.controls.bypass());
        app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
        assert!(app.selector_open);
        let text = render(&mut app);
        assert!(text.contains("Models"));
    }

    #[test]
    fn model_page_renders_model_metadata_and_actions() {
        let mut app = test_app();
        for _ in 0..4 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        let text = render(&mut app);
        assert!(text.contains("Settings — Model"));
        assert!(text.contains("Model"));
        assert!(text.contains("Quality") || text.contains("Architecture"));
    }

    #[test]
    fn system_page_is_reached_with_tab_and_collects() {
        let mut app = test_app();
        app.set_system_collector(|| kernel_report(&["kernel.release"]));
        for _ in 0..PAGE_COUNT - 1 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        assert_eq!(app.page, SYSTEM_PAGE);
        assert!(app.system_report.is_some());
        let text = render(&mut app);
        assert!(text.contains("System"));
        assert!(text.contains("Kernel: value"));
        assert!(text.contains("r refresh"));
    }

    #[test]
    fn shift_tab_from_the_first_page_reaches_the_system_page() {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
        assert_eq!(app.page, SYSTEM_PAGE);
    }

    #[test]
    fn system_collects_on_open_and_on_r() {
        let (mut app, calls, _) = counting_app();
        for _ in 0..PAGE_COUNT - 1 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        assert_eq!(app.page, SYSTEM_PAGE);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn r_outside_the_system_page_does_not_collect() {
        let (mut app, calls, _) = counting_app();
        app.status = "unchanged".to_string();
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(app.status, "No .nam/.namb model found.");
    }

    #[test]
    fn leaving_and_returning_collects_again() {
        let (mut app, calls, _) = counting_app();
        for _ in 0..PAGE_COUNT - 1 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.page, 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
        assert_eq!(app.page, SYSTEM_PAGE);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn collection_keeps_the_selection_on_the_same_check_id() {
        let (mut app, _, next) = counting_app();
        *next.lock().expect("report") =
            kernel_report(&["kernel.release", "kernel.preempt", "cmdline.threadirqs"]);
        for _ in 0..PAGE_COUNT - 1 {
            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        }
        assert_eq!(app.selected_system, 0);
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
        assert_eq!(app.selected_system, 1);

        *next.lock().expect("report") =
            kernel_report(&["cmdline.threadirqs", "kernel.release", "kernel.preempt"]);
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(app.selected_system, 2);

        *next.lock().expect("report") = kernel_report(&["kernel.release", "cmdline.threadirqs"]);
        app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        assert_eq!(app.selected_system, 0);
    }
}
