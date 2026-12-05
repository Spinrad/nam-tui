//! Terminal user interface.  English labels, keyboard only, 15 Hz refresh.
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
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Tabs};
use ratatui::{Frame, Terminal};

use crate::alsa::devices::DeviceInfo;
use crate::audio::cab::CabCommand;
use crate::cli::Config;
use crate::ipc::{AudioCommand, Producer};
use crate::irs;
use crate::models::ModelEntry;
use crate::settings::Settings;
use crate::shared::{lock, EngineShared, UiQueues};
use crate::system::SystemReport;
use crate::telemetry::{EngineState, LoadMeter};
use neural_amp_modeler_rs::common::params::AdaptiveComputeMode;
use widgets::{
    adaptive_label, adaptive_state_label, centered_rect, control_item, draw_control_list,
    draw_page_info, draw_page_info_unwrapped, engine_state_label, level_bar, level_bar_width,
    level_db, meter_bar, model_name, model_state_label, os_label, peak_ratio, shorten, slim_label,
    wrap_segments, ASCII_BARS,
};

mod actions;
mod audio_controls;
mod cabinet;
mod devices;
mod draw;
mod model_preview;
mod model_select;
mod pages;
mod presets;
mod system;
#[cfg(test)]
mod test_support;
mod theme;
mod widgets;

const REFRESH: Duration = Duration::from_millis(66);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Page {
    Amp,
    Dsp,
    Cabinet,
    Audio,
    Model,
    Presets,
    System,
}

impl Page {
    const ALL: [Page; 7] = [
        Page::Amp,
        Page::Dsp,
        Page::Cabinet,
        Page::Audio,
        Page::Model,
        Page::Presets,
        Page::System,
    ];

    fn index(self) -> usize {
        self as usize
    }

    fn label(self) -> &'static str {
        match self {
            Page::Amp => "Amp",
            Page::Dsp => "DSP",
            Page::Cabinet => "Cabinet",
            Page::Audio => "Audio",
            Page::Model => "Model",
            Page::Presets => "Presets",
            Page::System => "System",
        }
    }

    fn next(self) -> Page {
        Page::ALL[(self.index() + 1) % Page::ALL.len()]
    }

    fn previous(self) -> Page {
        Page::ALL[(self.index() + Page::ALL.len() - 1) % Page::ALL.len()]
    }
}

#[cfg(test)]
const PAGE_COUNT: usize = Page::ALL.len();

pub struct UiSession {
    pub result: io::Result<()>,
    pub settings: Settings,
}

pub fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    models_dirs: Vec<PathBuf>,
    stored_device: String,
) -> UiSession {
    let mut app = App::new(
        engine,
        queues,
        config,
        models_dirs,
        Settings::presets_dir(Settings::config_root().as_deref()),
    );
    app.stored_device = stored_device;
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
    let settings = app.current_settings();
    let _ = app.commands.push(AudioCommand::Quit);
    app.engine.shutdown.store(true, Ordering::Release);
    UiSession { result, settings }
}

struct App {
    engine: Arc<EngineShared>,
    commands: Producer<AudioCommand, 32>,
    cab_requests: Producer<CabCommand, 2>,
    config: Config,
    models_dirs: Vec<PathBuf>,
    models: Vec<ModelEntry>,
    filtered: Vec<usize>,
    model_previews: std::collections::HashMap<PathBuf, model_preview::PreviewEntry>,
    #[cfg(test)]
    preview_reads: usize,
    filter: String,
    selector_open: bool,
    selected_model: usize,
    selected_control: usize,
    selected_system: usize,
    system_report: Option<SystemReport>,
    #[cfg(test)]
    system_collector: Option<Box<dyn FnMut() -> SystemReport>>,
    #[cfg(test)]
    model_selector_guard: Option<crate::ui::test_support::TempDir>,
    page: Page,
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
    log_open: bool,
    log_scroll: usize,
    log_page_height: usize,
    details_open: bool,
    details_scroll: usize,
    preset_dir: Option<PathBuf>,
    presets: Vec<String>,
    preset_open: bool,
    preset_input: String,
    status: String,
    version: String,
    codename: String,
    quit: bool,
    period: u32,
    periods: u32,
    buffer: u32,
    input_channel: u32,
    device: String,
    stored_device: String,
    last_running_device: Option<String>,
    rt_priority: i32,
    no_rt: bool,
    rt_hardening: bool,
    no_color: bool,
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
        preset_dir: Option<PathBuf>,
    ) -> Self {
        let period = config.period;
        let periods = (config.buffer / config.period.max(1)).clamp(2, 8);
        let buffer = config.buffer;
        let input_channel = config.input_channel;
        let device = config.device.clone();
        let stored_device = device.clone();
        let rt_priority = config.rt_priority;
        let no_rt = config.no_rt;
        let rt_hardening = config.rt_hardening;
        let no_color = theme::no_color(std::env::var("NO_COLOR").ok().as_deref());
        let initial_ir = config.initial_ir.clone();
        let ir_normalize = config.ir_normalize;
        let ir_dirs = config.resolved_ir_dirs();
        let ir_files = irs::scan_irs(&ir_dirs);
        let presets = preset_dir
            .as_deref()
            .map(Settings::preset_names)
            .unwrap_or_default();
        let mut app = Self {
            engine,
            commands: queues.commands,
            cab_requests: queues.cab_requests,
            config,
            models_dirs,
            models: Vec::new(),
            filtered: Vec::new(),
            model_previews: std::collections::HashMap::new(),
            #[cfg(test)]
            preview_reads: 0,
            filter: String::new(),
            selector_open: false,
            selected_model: 0,
            selected_control: 0,
            selected_system: 0,
            system_report: None,
            #[cfg(test)]
            system_collector: None,
            #[cfg(test)]
            model_selector_guard: None,
            page: Page::Amp,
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
            log_open: false,
            log_scroll: 0,
            log_page_height: 1,
            details_open: false,
            details_scroll: 0,
            preset_dir,
            presets,
            preset_open: false,
            preset_input: String::new(),
            status: String::new(),
            quit: false,
            period,
            periods,
            buffer,
            input_channel,
            device,
            stored_device,
            last_running_device: None,
            rt_priority,
            no_rt,
            rt_hardening,
            no_color,
            audio_dirty: false,
            version: crate::version::VERSION.to_string(),
            codename: crate::version::CODENAME.to_string(),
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

    /// Keeps the card of the last session the engine reported as running.
    ///
    /// Saving `active_device` directly would also save a device that opened but
    /// never ran, and the requested device when the open failed.  The UI sees
    /// the Running state at 15 Hz and is the only writer of this field.
    fn remember_running_device(&mut self) {
        if self.engine.telemetry.engine_state() != EngineState::Running {
            return;
        }
        let active = lock(&self.engine.active_device).clone();
        if !active.is_empty() {
            self.last_running_device = Some(active);
        }
    }

    fn current_settings(&mut self) -> Settings {
        self.remember_running_device();
        let telemetry = &self.engine.telemetry;
        let actual_period = telemetry.period_frames.load(Ordering::Relaxed);
        let actual_buffer = telemetry.buffer_frames.load(Ordering::Relaxed);
        let actual_input = telemetry.input_channel.load(Ordering::Relaxed);
        let device = crate::settings::device_to_save(
            self.last_running_device.as_deref(),
            &self.stored_device,
        );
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

    fn handle_key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
            self.request_quit();
            return;
        }
        if self.log_open {
            self.handle_log_key(key);
            return;
        }
        if self.help_open {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::Char('q')
            ) {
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
        if self.details_open {
            self.handle_details_key(key);
            return;
        }
        self.handle_main_key(key);
    }

    fn open_log(&mut self) {
        self.log_open = true;
        self.log_scroll = usize::MAX;
    }

    fn handle_log_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('l') | KeyCode::Char('q') => {
                self.log_open = false;
                self.log_scroll = 0;
            }
            KeyCode::Up => self.log_scroll = self.log_scroll.saturating_sub(1),
            KeyCode::Down => self.log_scroll = self.log_scroll.saturating_add(1),
            KeyCode::PageUp => {
                self.log_scroll = self.log_scroll.saturating_sub(self.log_page_height.max(1));
            }
            KeyCode::PageDown => {
                self.log_scroll = self.log_scroll.saturating_add(self.log_page_height.max(1));
            }
            KeyCode::Home => self.log_scroll = 0,
            KeyCode::End => self.log_scroll = usize::MAX,
            _ => {}
        }
    }

    fn handle_details_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.details_open = false;
                self.details_scroll = 0;
            }
            KeyCode::Up => {
                self.details_scroll = self.details_scroll.saturating_sub(1);
            }
            KeyCode::Down => {
                self.details_scroll = self.details_scroll.saturating_add(1);
            }
            KeyCode::Tab => {
                self.details_open = false;
                self.details_scroll = 0;
                self.switch_page(true);
            }
            KeyCode::BackTab => {
                self.details_open = false;
                self.details_scroll = 0;
                self.switch_page(false);
            }
            KeyCode::Char('q') => self.request_quit(),
            _ => {}
        }
    }

    fn handle_main_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('m') => self.open_selector(),
            KeyCode::Char('a') => self.apply_audio_settings(),
            KeyCode::Char('s') if self.page == Page::Presets => self.open_preset_save(),
            KeyCode::Char('r') | KeyCode::Char('R') if self.page == Page::System => {
                self.collect_system()
            }
            KeyCode::Char('r') | KeyCode::F(5) => self.reload_models(true),
            KeyCode::Char('l') => self.open_log(),
            KeyCode::Char('?') => self.help_open = true,
            KeyCode::Char('b') | KeyCode::Char(' ') => {
                let bypass = self.engine.controls.bypass();
                self.engine.controls.set_bypass(!bypass);
                self.status = format!("Bypass: {}", if bypass { "off" } else { "on" });
            }
            KeyCode::Tab => self.switch_page(true),
            KeyCode::BackTab => self.switch_page(false),
            KeyCode::Up => {
                if self.page == Page::System {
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
                if self.page == Page::System {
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
            Page::Amp => 4,
            Page::Dsp => 9,
            Page::Cabinet => 4,
            Page::Audio => 8,
            Page::Model => 3,
            Page::Presets => self.presets.len() + 1,
            _ => pages::system::selectable_count(self.system_report.as_ref()),
        }
    }

    fn switch_page(&mut self, forward: bool) {
        self.page = if forward {
            self.page.next()
        } else {
            self.page.previous()
        };
        self.selected_control = 0;
        self.details_open = false;
        self.details_scroll = 0;
        if self.page == Page::System {
            self.collect_system();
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
        self.remember_running_device();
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
        if self.log_open {
            self.draw_log(frame, area);
        }
    }

    fn draw_tabs(&self, frame: &mut Frame<'_>, area: Rect) {
        let tabs = Tabs::new(Page::ALL.map(Page::label))
            .select(self.page.index())
            .divider("|")
            .padding(" ", " ")
            .style(theme::MUTED)
            .highlight_style(theme::ACTIVE_TAB);
        frame.render_widget(tabs, area);
    }

    fn draw_page(&self, frame: &mut Frame<'_>, area: Rect) {
        if self.page == Page::System {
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
            .border_style(theme::FRAME)
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(format!(" Settings — {} ", self.page.label()));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if self.page == Page::Model && self.details_open {
            pages::model::draw_details(frame, inner, self);
            return;
        }
        let audio_page = self.page == Page::Audio;
        let (list_area, info_area) = if audio_page {
            if inner.height >= 7 + 8 {
                let chunks =
                    Layout::vertical([Constraint::Min(8), Constraint::Length(7)]).split(inner);
                (chunks[0], Some(chunks[1]))
            } else {
                (inner, None)
            }
        } else {
            let model_page = self.page == Page::Model;
            let info_height = if model_page { 7 } else { 4 };
            let minimum = if model_page { 7 + self.page_len() } else { 9 };
            if usize::from(inner.height) < minimum {
                (inner, None)
            } else {
                let chunks =
                    Layout::vertical([Constraint::Min(3), Constraint::Length(info_height)])
                        .split(inner);
                (chunks[0], Some(chunks[1]))
            }
        };

        let items = match self.page {
            Page::Amp => pages::amp::items(self),
            Page::Dsp => pages::dsp::items(self),
            Page::Cabinet => pages::cabinet::items(self),
            Page::Audio => pages::audio::items(self),
            Page::Model => pages::model::items(self),
            Page::Presets => pages::presets::items(self),
            _ => Vec::new(),
        };
        draw_control_list(self, frame, list_area, items);

        let Some(info_area) = info_area else {
            return;
        };
        let data = pages::PageData::new(self);
        let info = match self.page {
            Page::Amp => pages::amp::info(&data),
            Page::Dsp => pages::dsp::info(self, &data),
            Page::Cabinet => pages::cabinet::info(self, area),
            Page::Audio => pages::audio::info_wrapped(self, &data, info_area.width as usize),
            Page::Model => pages::model::info(self, info_area, &data),
            Page::Presets => pages::presets::info(self),
            _ => Vec::new(),
        };
        if audio_page || self.page == Page::Model {
            draw_page_info_unwrapped(frame, info_area, info);
        } else {
            draw_page_info(frame, info_area, info);
        }
    }
}

#[cfg(test)]
#[expect(clippy::too_many_lines)]
mod tests;
