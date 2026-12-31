//! Terminal user interface.  English labels, keyboard only, 15 Hz refresh.
//!
//! The UI reads atomics and shared text only.  It never touches ALSA or the
//! NAM engine directly.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Tabs};
use ratatui::{Frame, Terminal};

use crate::alsa::devices::DeviceInfo;
use crate::alsa::pcm::Transfer;
use crate::audio::cab::CabCommand;
use crate::audio::engine::note_card_back;
use crate::audio::rate_check::{self, RateMonitor};
use crate::audio::trace::TraceState;
use crate::cli::{CliOverrides, Config};
use crate::ipc::{AudioCommand, Producer};
use crate::irs::{self, IrNormalize, IrShape};
use crate::models::ModelEntry;
use crate::nam::OutputMode;
use crate::rt::{CpuSleep, Hardening, Housekeeping};
use crate::settings::Settings;
use crate::shared::{lock, EngineShared, UiQueues};
use crate::system::SystemReport;
use crate::telemetry::{EngineState, LoadMeter, ModelState};
use crate::text::clean_text;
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
mod dsp;
mod file_browser;
mod hangup;
mod model_preview;
mod model_select;
mod pages;
mod presets;
mod system;
#[cfg(test)]
mod test_support;
mod theme;
mod widgets;

pub use hangup::quit_on_signals;
use hangup::{quitting, Keyboard};
pub(crate) use pages::model::calibration_text;
#[cfg(test)]
pub(crate) use tests::page_lines;

pub(crate) const REFRESH: Duration = Duration::from_millis(66);
const KEY_WAIT: Duration = Duration::from_millis(16);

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

#[derive(Default)]
struct ReplacedFields {
    period: bool,
    buffer: bool,
    input_channel: bool,
    interface_dbu: bool,
    layers: bool,
    rt_priority: bool,
    no_rt: bool,
    rt_hardening: bool,
    cpu_sleep: bool,
    transfer: bool,
    model: bool,
    model_search_paths: bool,
    ir: bool,
    cab_enabled: bool,
}

/// What the saved settings named and this session started without.  The
/// settings keep it until the user chooses something else.
#[derive(Default)]
struct MissingAtStart {
    model: bool,
    /// The model playing in its place.
    fallback_model: Option<PathBuf>,
    ir: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct LoadControls {
    calibrate_input: bool,
    output_mode: OutputMode,
    interface_dbu_bits: u32,
    oversample: u8,
    layers: u8,
    linear_resampler: bool,
}

#[derive(Clone, Copy)]
struct GainReloadRequest {
    target: LoadControls,
    /// The load counter when the request was sent.
    loads_before: u64,
    /// Whether a load started since then.
    saw_loading: bool,
}

pub fn run(
    terminal: &mut Terminal<CrosstermBackend<io::Stdout>>,
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    models_dirs: Vec<PathBuf>,
    stored_device: String,
    stored_settings: Settings,
) -> UiSession {
    let mut app = new_app(
        engine,
        queues,
        config,
        models_dirs,
        Settings::presets_dir(Settings::config_root().as_deref()),
        stored_device,
        stored_settings,
    );
    let mut last_draw = refresh_origin(Instant::now());
    let result = (|| -> io::Result<()> {
        let mut keyboard = Keyboard::new()?;
        loop {
            let mut wait = KEY_WAIT;
            while let Some(event) = keyboard.next(wait)? {
                if let Event::Key(key) = event {
                    app.handle_key(key);
                }
                if app.quit {
                    break;
                }
                wait = Duration::ZERO;
            }
            if app.quit || keyboard.must_quit() {
                break;
            }
            if last_draw.elapsed() >= REFRESH {
                terminal.draw(|frame| app.draw(frame))?;
                last_draw = Instant::now();
            }
        }
        Ok(())
    })();
    quitting();
    let settings = app.current_settings();
    let _ = app.commands.push(AudioCommand::Quit);
    app.engine.shutdown.store(true, Ordering::Release);
    UiSession { result, settings }
}

/// Builds the application state the same way for the interface and for a
/// headless session.
pub(crate) fn new_app(
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    models_dirs: Vec<PathBuf>,
    preset_dir: Option<PathBuf>,
    stored_device: String,
    stored_settings: Settings,
) -> App {
    let mut app = App::new(
        engine,
        queues,
        config,
        models_dirs,
        preset_dir,
        stored_settings,
    );
    app.stored_device = stored_device;
    app.auto_core = crate::rt::auto_core(app.config.rt_cpu);
    app
}

/// Starts the refresh timer one interval in the past so the first frame is
/// due right away.
fn refresh_origin(now: Instant) -> Instant {
    now - REFRESH
}

pub(crate) struct App {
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
    #[cfg(test)]
    preview_metadata_reads: usize,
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
    file_browser: Option<file_browser::FileBrowser>,
    last_browse_dirs: [Option<PathBuf>; 2],
    /// The last file asked for, per kind, even when its loading failed: `←`
    /// and `→` start from it.
    last_requested: [Option<PathBuf>; 2],
    page: Page,
    device_open: bool,
    devices: Vec<DeviceInfo>,
    selected_device: usize,
    ir_dirs: Vec<PathBuf>,
    ir_files: Vec<PathBuf>,
    ir_open: bool,
    selected_ir: usize,
    cab_path: Option<PathBuf>,
    /// That of the file when it was loaded: it can move while it plays.
    cab_hash: Option<String>,
    cab_shape: IrShape,
    /// `cab_shape` changed while the audio thread was busy with the last one.
    cab_reshape_waits: bool,
    cab_latency: u32,
    cab_clearing: bool,
    help_open: bool,
    help_scroll: usize,
    help_page_height: usize,
    log_open: bool,
    log_scroll: usize,
    log_page_height: usize,
    details_open: bool,
    details_scroll: usize,
    details_max_scroll: usize,
    preset_dir: Option<PathBuf>,
    presets: Vec<String>,
    preset_open: bool,
    preset_input: String,
    status: String,
    trace_state: TraceState,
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
    rt_hardening: Hardening,
    /// The core that Hardening on `AUTO` takes; `None` when it does nothing.
    auto_core: Option<usize>,
    cpu_sleep: CpuSleep,
    transfer: Transfer,
    stored_settings: Settings,
    cli_overrides: CliOverrides,
    command_line_model: Option<PathBuf>,
    /// The IR of the command line, as loaded.
    command_line_ir: Option<PathBuf>,
    replaced: ReplacedFields,
    no_color: bool,
    audio_dirty: bool,
    dsp_load: f32,
    load_meter: LoadMeter,
    rate_monitor: RateMonitor,
    /// The noise measurement asked for, and when.
    noise_measurement: Option<(u32, Instant)>,
    seen_reconnects: u64,
    housekeeping: Housekeeping,
    dsp_history: VecDeque<u64>,
    model_gain_reload_request: Option<GainReloadRequest>,
    missing_at_start: MissingAtStart,
}

/// A file name from the settings, made safe to show.
fn display_name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    clean_text(&name.to_string_lossy(), usize::MAX)
}

/// The least height of the DSP page that shows the help under the list.
const HELP_ROOM: usize = 8;

impl App {
    fn new(
        engine: Arc<EngineShared>,
        queues: UiQueues,
        config: Config,
        models_dirs: Vec<PathBuf>,
        preset_dir: Option<PathBuf>,
        stored_settings: Settings,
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
        let cpu_sleep = config.cpu_sleep;
        let transfer = config.transfer;
        let cli_overrides = config.cli_overrides;
        let command_line_model = if config.cli_overrides.model {
            config.model.as_ref().map(|path| {
                crate::models::absolute_model_path(path).unwrap_or_else(|_| path.clone())
            })
        } else {
            None
        };
        let no_color = theme::no_color(std::env::var("NO_COLOR").ok().as_deref());
        let initial_ir = config.initial_ir.clone();
        let ir_shape = config.ir_shape;
        let ir_dirs = config.resolved_ir_dirs();
        let ir_files = irs::scan_irs(&ir_dirs);
        let presets = preset_dir
            .as_deref()
            .map(Settings::preset_names)
            .unwrap_or_default();
        let seen_reconnects = engine.telemetry.reconnects.load(Ordering::Relaxed);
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
            #[cfg(test)]
            preview_metadata_reads: 0,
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
            file_browser: None,
            last_browse_dirs: [None, None],
            last_requested: [None, None],
            page: Page::Amp,
            device_open: false,
            devices: Vec::new(),
            selected_device: 0,
            ir_dirs,
            ir_files,
            ir_open: false,
            selected_ir: 0,
            cab_path: None,
            cab_hash: None,
            cab_shape: ir_shape,
            cab_reshape_waits: false,
            cab_latency: 0,
            cab_clearing: false,
            help_open: false,
            help_scroll: 0,
            help_page_height: 1,
            log_open: false,
            log_scroll: 0,
            log_page_height: 1,
            details_open: false,
            details_scroll: 0,
            details_max_scroll: 0,
            preset_dir,
            presets,
            preset_open: false,
            preset_input: String::new(),
            status: String::new(),
            trace_state: TraceState::Off,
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
            auto_core: None,
            cpu_sleep,
            transfer,
            stored_settings,
            cli_overrides,
            command_line_model,
            command_line_ir: None,
            replaced: ReplacedFields::default(),
            no_color,
            audio_dirty: false,
            version: crate::version::VERSION.to_string(),
            codename: crate::version::CODENAME.to_string(),
            dsp_load: 0.0,
            load_meter: LoadMeter::new(),
            rate_monitor: RateMonitor::new(),
            noise_measurement: None,
            seen_reconnects,
            housekeeping: Housekeeping::default(),
            dsp_history: VecDeque::with_capacity(120),
            model_gain_reload_request: None,
            missing_at_start: MissingAtStart::default(),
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
            app.load_ir_path(path, ir_shape);
            app.engine.controls.set_cab_enabled(enabled);
            if cli_overrides.ir {
                app.command_line_ir = app.cab_path.clone();
            }
        }
        app.note_missing_at_start();
        app
    }

    /// Says which saved model or IR this session starts without, and marks
    /// them so that the settings keep them.
    fn note_missing_at_start(&mut self) {
        let mut missing = Vec::new();
        let mut moved = Vec::new();
        if let Some(path) = &self.stored_settings.model {
            if !self.cli_overrides.model {
                match &self.config.model {
                    Some(found) if found != path => moved.push(("model", path, found)),
                    Some(_) => {}
                    None => {
                        self.missing_at_start.model = true;
                        self.missing_at_start.fallback_model =
                            lock(&self.engine.desired_model).clone();
                        missing.push(("model", path));
                    }
                }
            }
        }
        if let Some(path) = &self.stored_settings.ir {
            self.missing_at_start.ir = self.cab_path.is_none();
            match &self.config.initial_ir {
                Some(found) if found != path && !self.cli_overrides.ir => {
                    moved.push(("IR", path, found));
                }
                Some(_) => {}
                None => missing.push(("IR", path)),
            }
        }
        for (kind, path, found) in &moved {
            self.log_moved(kind, path, found);
        }
        for (kind, path) in &missing {
            self.engine
                .log(format!("Saved {kind} not found: {}", path.display()));
        }
        let list = |items: Vec<String>, separator| items.join(separator);
        if !missing.is_empty() {
            let kinds = missing.iter().map(|(kind, _)| kind.to_string()).collect();
            let names = missing.iter().map(|(_, path)| display_name(path)).collect();
            self.status = format!(
                "Saved {} not found: {}; the {} kept.",
                list(kinds, " and "),
                list(names, ", "),
                if missing.len() == 1 {
                    "setting is"
                } else {
                    "settings are"
                }
            );
        } else if !moved.is_empty() {
            let kinds = moved.iter().map(|(kind, ..)| kind.to_string()).collect();
            let names = moved.iter().map(|(.., found)| display_name(found));
            self.status = format!(
                "Saved {} {} moved: found {}.",
                list(kinds, " and "),
                if moved.len() == 1 { "has" } else { "have" },
                list(names.collect(), ", "),
            );
        }
        if let Some(error) = &self.config.settings_ignored {
            self.engine.log(format!("Settings ignored: {error}"));
            self.status =
                "Settings unreadable: these are the defaults. Your file is kept (l: log)."
                    .to_string();
        }
    }

    fn log_moved(&self, kind: &str, path: &Path, found: &Path) {
        let (path, found) = (path.display(), found.display());
        self.engine
            .log(format!("Saved {kind} has moved: {path} is now {found}"));
    }

    /// Logs a card that came back, once, from the reconnect counter.
    fn sync_reconnect_log(&mut self) {
        let reconnects = self.engine.telemetry.reconnects.load(Ordering::Relaxed);
        if reconnects > self.seen_reconnects {
            self.seen_reconnects = reconnects;
            let card = self.engine.telemetry.waiting_for.read();
            note_card_back(&self.engine, &card);
        }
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

    /// Logs the trace transitions the interface has not seen yet.
    ///
    /// The cell only moves forward and stops at `Full` or `Restarted`, so the
    /// only line that can be skipped between two draws is `Recording`; `Full`
    /// and `Restarted` are exclusive because a full ring ignores `reset`.
    /// Each transition is therefore logged exactly once, in order.
    fn sync_trace_state(&mut self) {
        let current = self.engine.trace_state.get();
        if current == self.trace_state {
            return;
        }
        let Some(path) = self.config.trace.as_deref() else {
            self.trace_state = current;
            return;
        };
        if self.trace_state == TraceState::Off && current != TraceState::Off {
            self.engine.log(format!(
                "Trace: recording to {}; the file is written when nam-tui quits.",
                clean_text(&path.display().to_string(), usize::MAX)
            ));
        }
        match current {
            TraceState::Full => self.engine.log(
                "Trace: buffer full, recording stopped; the file is written when nam-tui quits.",
            ),
            TraceState::Restarted => self
                .engine
                .log("Trace: stopped by an audio restart; the file is written when nam-tui quits."),
            TraceState::Off | TraceState::Recording => {}
        }
        self.trace_state = current;
    }

    /// Reloads the playing model when the calibration or the oversampling it
    /// was loaded with no longer matches the controls.  One request stays pending at a time: changes
    /// made while it waits are coalesced, since the manager reads the current
    /// controls when it starts the load.  A failed reload is not retried
    /// until a control changes again.
    fn sync_model_gain_switches(&mut self) {
        let controls = LoadControls {
            calibrate_input: self.engine.controls.calibrate_input(),
            output_mode: self.engine.controls.output_mode(),
            interface_dbu_bits: self.engine.controls.interface_dbu().to_bits(),
            oversample: self.engine.controls.oversample(),
            layers: self.engine.controls.layers(),
            linear_resampler: self.engine.controls.linear_resampler(),
        };
        // A small model can load between two refreshes, so the counter tells
        // what `Loading` may not show.  It is read before the state.
        let loads = self.engine.telemetry.model_loads.load(Ordering::Acquire);
        let state = self.engine.telemetry.model_state();
        if let Some(request) = self.model_gain_reload_request.as_mut() {
            request.saw_loading |= loads != request.loads_before;
        }
        if state == ModelState::Loading {
            if let Some(request) = self.model_gain_reload_request.as_mut() {
                request.saw_loading = true;
            }
            return;
        }
        if state != ModelState::Active {
            return;
        }
        let applied = LoadControls {
            calibrate_input: self
                .engine
                .telemetry
                .model_calibrate_input
                .load(Ordering::Relaxed),
            output_mode: OutputMode::from_u32(
                self.engine
                    .telemetry
                    .model_output_mode
                    .load(Ordering::Relaxed),
            ),
            interface_dbu_bits: self
                .engine
                .telemetry
                .model_interface_dbu
                .load(Ordering::Relaxed),
            oversample: self
                .engine
                .telemetry
                .model_oversample
                .load(Ordering::Relaxed),
            layers: self.engine.telemetry.model_layers.load(Ordering::Relaxed),
            linear_resampler: self
                .engine
                .telemetry
                .model_linear_resampler
                .load(Ordering::Relaxed),
        };
        let declared =
            |level: &AtomicU32| f32::from_bits(level.load(Ordering::Relaxed)).is_finite();
        let telemetry = &self.engine.telemetry;
        let switches_changed = controls.calibrate_input != applied.calibrate_input
            || controls.output_mode != applied.output_mode
            || controls.oversample != applied.oversample
            || controls.layers != applied.layers;
        // The interface level only matters to a gain that uses it.
        let level_used = (controls.calibrate_input && declared(&telemetry.model_input_dbu))
            || (controls.output_mode == OutputMode::Calibrated
                && declared(&telemetry.model_output_dbu));
        let level_changed = level_used && controls.interface_dbu_bits != applied.interface_dbu_bits;
        // Nor does the resampler, to a model that needs none.
        let resampler_changed =
            controls.linear_resampler != applied.linear_resampler && self.model_is_resampled();
        if !switches_changed && !level_changed && !resampler_changed {
            self.model_gain_reload_request = None;
            return;
        }
        if let Some(request) = self.model_gain_reload_request {
            if request.saw_loading && request.target != controls {
                self.model_gain_reload_request = None;
            } else {
                if !request.saw_loading {
                    self.model_gain_reload_request = Some(GainReloadRequest {
                        target: controls,
                        ..request
                    });
                }
                return;
            }
        }
        if self.commands.push(AudioCommand::ReloadModel).is_ok() {
            self.model_gain_reload_request = Some(GainReloadRequest {
                target: controls,
                loads_before: loads,
                saw_loading: false,
            });
        }
    }

    /// Whether the playing model runs at another rate than the session.
    pub(crate) fn model_is_resampled(&self) -> bool {
        let rate = &self.engine.telemetry.model_sample_rate;
        !matches!(rate.load(Ordering::Relaxed), 0 | 48_000)
    }

    /// The settings the session is playing.  Command-line values are part of
    /// them, unlike what `settings.json` keeps.
    fn playing_settings(&mut self) -> Settings {
        self.note_model_in_force();
        self.note_ir_in_force();
        self.note_interface_in_force();
        self.note_layers_in_force();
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
        let model_search_paths = self.models_dirs.clone();
        let controls = &self.engine.controls;
        let gate = controls.gate();
        let period = if actual_period > 0 {
            actual_period
        } else {
            self.period
        };
        let buffer = if actual_buffer > 0 {
            actual_buffer
        } else {
            self.buffer
        };
        let input_channel = if actual_period > 0 {
            actual_input
        } else {
            self.input_channel
        };
        let rt_priority = if rt_priority > 0 {
            rt_priority
        } else {
            self.rt_priority
        };
        let (no_rt, rt_hardening, cpu_sleep, transfer) = match &*lock(&self.engine.active_config) {
            Some(running) => (
                running.no_rt,
                running.rt_hardening,
                running.cpu_sleep,
                running.transfer,
            ),
            None => (self.no_rt, self.rt_hardening, self.cpu_sleep, self.transfer),
        };
        Settings {
            version: crate::settings::SETTINGS_VERSION,
            device,
            period,
            buffer,
            input_channel,
            rt_priority,
            no_rt,
            rt_hardening: rt_hardening == Hardening::On,
            hardening: Some(rt_hardening),
            cpu_sleep: Some(cpu_sleep),
            transfer: Some(transfer),
            model,
            model_basename,
            model_hash,
            model_search_paths,
            ir: self.cab_path.clone(),
            ir_hash: self.cab_hash.clone(),
            ir_normalize: self.cab_shape.normalize != IrNormalize::Off,
            ir_normalize_by: self.cab_shape.normalize.into(),
            ir_low_cut_hz: self.cab_shape.cuts.low_hz,
            ir_high_cut_hz: self.cab_shape.cuts.high_hz,
            ir_engine: Some(self.cab_shape.engine.into()),
            cab_enabled: controls.cab_enabled(),
            input_db: controls.input_db(),
            output_db: controls.output_db(),
            quality: controls.quality(),
            bypass: controls.bypass(),
            calibrate_input: controls.calibrate_input(),
            // What 0.3 plays when it reads this file.
            normalise_output: controls.output_mode() != OutputMode::Raw,
            output_mode: Some(controls.output_mode().into()),
            interface_dbu: controls.interface_dbu(),
            gate_enabled: gate.enabled,
            gate_type: gate.kind.into(),
            gate_nam_threshold_db: gate.nam_threshold_db,
            gate_threshold_db: gate.threshold_db,
            gate_position: gate.position.into(),
            gate_hysteresis_db: gate.hysteresis_db,
            gate_attack_ms: gate.attack_ms,
            gate_hold_ms: gate.hold_ms,
            gate_release_ms: gate.release_ms,
            gate_release_auto: gate.release_auto,
            gate_auto_max_ms: gate.auto_max_ms,
            gate_depth_db: gate.depth_db,
            gate_low_cut_hz: gate.low_cut_hz,
            gate_expander_threshold_db: gate.expander_threshold_db,
            gate_expander_ratio: gate.expander_ratio,
            gate_eco_threshold_db: gate.eco_threshold_db,
            gate_classic_threshold_db: gate.classic_threshold_db,
            gate_classic_hysteresis_db: gate.classic_hysteresis_db,
            gate_classic_hold_ms: gate.classic_hold_ms,
            gate_classic_fade_ms: gate.classic_fade_ms,
            gate_after_input: gate.after_input,
            activation_fast: controls.activation_fast(),
            oversample: controls.oversample(),
            resampler_linear: controls.linear_resampler(),
            quality_live: Some(controls.quality_live()),
            warm_up: Some(controls.warm_up()),
            layers: controls.layers(),
            dc_filter: controls.dc_filter(),
            limiter: controls.limiter().into(),
            adaptive: controls.adaptive_mode() != AdaptiveComputeMode::Off,
            adaptive_mode: controls.adaptive_mode().to_f32() as u8,
            slim_override: controls.slim_override() as u8,
        }
    }

    /// The stored value while a command-line field has not been replaced;
    /// otherwise the value in force.
    fn saved_value<T>(current: T, from_command_line: bool, replaced: bool, stored: T) -> T {
        if from_command_line && !replaced {
            stored
        } else {
            current
        }
    }

    /// The settings to write to `settings.json`: a field the command line set
    /// keeps its stored value until another value has been in force during the
    /// session; from then on the value in force is saved, even if it is the
    /// command-line value again.
    fn current_settings(&mut self) -> Settings {
        let mut settings = self.playing_settings();
        let stored = self.stored_settings.clone();
        settings.period = Self::saved_value(
            settings.period,
            self.cli_overrides.period,
            self.replaced.period,
            stored.period,
        );
        settings.buffer = Self::saved_value(
            settings.buffer,
            self.cli_overrides.buffer,
            self.replaced.buffer,
            stored.buffer,
        );
        settings.input_channel = Self::saved_value(
            settings.input_channel,
            self.cli_overrides.input_channel,
            self.replaced.input_channel,
            stored.input_channel,
        );
        settings.interface_dbu = Self::saved_value(
            settings.interface_dbu,
            self.cli_overrides.interface_dbu,
            self.replaced.interface_dbu,
            stored.interface_dbu,
        );
        settings.layers = Self::saved_value(
            settings.layers,
            self.cli_overrides.layers,
            self.replaced.layers,
            stored.layers,
        );
        settings.rt_priority = Self::saved_value(
            settings.rt_priority,
            self.cli_overrides.rt_priority,
            self.replaced.rt_priority,
            stored.rt_priority,
        );
        settings.no_rt = Self::saved_value(
            settings.no_rt,
            self.cli_overrides.no_rt,
            self.replaced.no_rt,
            stored.no_rt,
        );
        settings.rt_hardening = Self::saved_value(
            settings.rt_hardening,
            self.cli_overrides.rt_hardening,
            self.replaced.rt_hardening,
            stored.rt_hardening,
        );
        settings.hardening = Self::saved_value(
            settings.hardening,
            self.cli_overrides.rt_hardening,
            self.replaced.rt_hardening,
            stored.hardening,
        );
        settings.cpu_sleep = Self::saved_value(
            settings.cpu_sleep,
            self.cli_overrides.cpu_sleep,
            self.replaced.cpu_sleep,
            stored.cpu_sleep,
        );
        settings.transfer = Self::saved_value(
            settings.transfer,
            self.cli_overrides.transfer,
            self.replaced.transfer,
            stored.transfer,
        );
        if self.cli_overrides.model && !self.replaced.model {
            settings.model = stored.model;
            settings.model_basename = stored.model_basename;
            settings.model_hash = stored.model_hash;
        }
        if self.missing_at_start.model
            && *lock(&self.engine.desired_model) == self.missing_at_start.fallback_model
        {
            settings.model = self.stored_settings.model.clone();
            settings.model_basename = self.stored_settings.model_basename.clone();
            settings.model_hash = self.stored_settings.model_hash.clone();
        }
        if self.missing_at_start.ir || (self.cli_overrides.ir && !self.replaced.ir) {
            settings.ir = stored.ir;
            settings.ir_hash = stored.ir_hash;
        }
        settings.cab_enabled = Self::saved_value(
            settings.cab_enabled,
            self.cli_overrides.ir,
            self.replaced.ir || self.replaced.cab_enabled,
            stored.cab_enabled,
        );
        settings.model_search_paths = Self::saved_value(
            settings.model_search_paths,
            self.cli_overrides.model_search_paths,
            self.replaced.model_search_paths,
            stored.model_search_paths,
        );
        settings
    }

    /// Marks each command-line audio field as replaced once the `a` key applies
    /// a value that differs from the command-line value.
    fn note_applied_audio_settings(&mut self) {
        Self::mark_replaced(
            &mut self.replaced.period,
            self.cli_overrides.period,
            &self.period,
            &self.config.period,
        );
        Self::mark_replaced(
            &mut self.replaced.buffer,
            self.cli_overrides.buffer,
            &self.buffer,
            &self.config.buffer,
        );
        Self::mark_replaced(
            &mut self.replaced.input_channel,
            self.cli_overrides.input_channel,
            &self.input_channel,
            &self.config.input_channel,
        );
        Self::mark_replaced(
            &mut self.replaced.rt_priority,
            self.cli_overrides.rt_priority,
            &self.rt_priority,
            &self.config.rt_priority,
        );
        Self::mark_replaced(
            &mut self.replaced.no_rt,
            self.cli_overrides.no_rt,
            &self.no_rt,
            &self.config.no_rt,
        );
        Self::mark_replaced(
            &mut self.replaced.rt_hardening,
            self.cli_overrides.rt_hardening,
            &self.rt_hardening,
            &self.config.rt_hardening,
        );
        Self::mark_replaced(
            &mut self.replaced.cpu_sleep,
            self.cli_overrides.cpu_sleep,
            &self.cpu_sleep,
            &self.config.cpu_sleep,
        );
        Self::mark_replaced(
            &mut self.replaced.transfer,
            self.cli_overrides.transfer,
            &self.transfer,
            &self.config.transfer,
        );
    }

    fn mark_replaced<T: PartialEq>(
        replaced: &mut bool,
        from_command_line: bool,
        applied: &T,
        command_line: &T,
    ) {
        if from_command_line && applied != command_line {
            *replaced = true;
        }
    }

    /// Marks the command-line model as replaced once another model is in
    /// force.  A model whose loading failed never changes `desired_model`.
    fn note_model_in_force(&mut self) {
        if !self.cli_overrides.model {
            return;
        }
        if self.replaced.model {
            return;
        }
        let Some(current) = lock(&self.engine.desired_model).clone() else {
            return;
        };
        if self.command_line_model.as_deref() != Some(current.as_path()) {
            self.replaced.model = true;
        }
    }

    /// Marks the command-line IR as replaced once another IR, or none, is in
    /// force, and the cabinet it turned on once it is off.
    fn note_ir_in_force(&mut self) {
        if !self.cli_overrides.ir {
            return;
        }
        if self.cab_path != self.command_line_ir {
            self.replaced.ir = true;
        }
        if !self.engine.controls.cab_enabled() {
            self.replaced.cab_enabled = true;
        }
    }

    /// Marks the command-line interface level as replaced once another level
    /// has been in force during the session.
    fn note_interface_in_force(&mut self) {
        if !self.cli_overrides.interface_dbu {
            return;
        }
        if self.engine.controls.interface_dbu().to_bits() != self.config.interface_dbu.to_bits() {
            self.replaced.interface_dbu = true;
        }
    }

    /// The same for the number of layers.
    fn note_layers_in_force(&mut self) {
        if self.cli_overrides.layers && self.engine.controls.layers() != self.config.layers {
            self.replaced.layers = true;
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
            match key.code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::Char('q') => {
                    self.help_open = false;
                    self.help_scroll = 0;
                }
                KeyCode::Up => self.help_scroll = self.help_scroll.saturating_sub(1),
                KeyCode::Down => self.help_scroll = self.help_scroll.saturating_add(1),
                KeyCode::PageUp => {
                    self.help_scroll = self
                        .help_scroll
                        .saturating_sub(self.help_page_height.max(1));
                }
                KeyCode::PageDown => {
                    self.help_scroll = self
                        .help_scroll
                        .saturating_add(self.help_page_height.max(1));
                }
                KeyCode::Home => self.help_scroll = 0,
                KeyCode::End => self.help_scroll = usize::MAX,
                _ => {}
            }
            return;
        }
        if self.preset_open {
            self.handle_preset_key(key);
            return;
        }
        if self.file_browser.is_some() {
            self.handle_file_browser_key(key);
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
                self.details_scroll = self
                    .details_scroll
                    .saturating_add(1)
                    .min(self.details_max_scroll);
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
            KeyCode::Char('?') => {
                self.help_open = true;
                self.help_scroll = 0;
            }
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

    /// Number of selectable controls on the current page.  The lists are the
    /// same ones `draw_page` builds, so a page cannot report a length that
    /// differs from what it draws.
    fn page_len(&self) -> usize {
        match self.page {
            Page::Amp => pages::amp::ROWS.len(),
            Page::Dsp => pages::dsp::rows(&self.engine.controls).len(),
            Page::Cabinet => pages::cabinet::ROWS.len(),
            Page::Audio => pages::audio::ROWS.len(),
            Page::Model => pages::model::ROWS.len(),
            Page::Presets => pages::presets::items(self).len(),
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

    pub(crate) fn request_quit(&mut self) {
        let _ = self.commands.push(AudioCommand::Quit);
        self.quit = true;
    }

    /// Everything a refresh does besides drawing: service-thread pinning,
    /// load meter, rollback and device sync, cabinet clear, trace state and
    /// model gain switches.
    pub(crate) fn update(&mut self) {
        self.update_at(Instant::now());
    }

    /// The same refresh at an injected instant, so tests can drive the rate
    /// monitor without waiting on the wall clock.
    fn update_at(&mut self, now: Instant) {
        if let Some(alert) = self.rate_monitor.observe(&self.engine.telemetry, now) {
            self.engine.log(rate_check::log_message(
                alert.measured_hz,
                alert.requested_hz,
                alert.period_frames,
            ));
        }
        self.housekeeping.follow(&self.engine);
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
        self.sync_reconnect_log();
        self.remember_running_device();
        self.note_model_in_force();
        self.note_ir_in_force();
        self.settle_cab_clear();
        self.settle_reshape();
        self.settle_noise_measurement(now);
        self.sync_trace_state();
        self.sync_model_gain_switches();
    }

    fn draw(&mut self, frame: &mut Frame<'_>) {
        self.update();
        let area = frame.area();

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
        if self.file_browser.is_some() {
            self.draw_file_browser(frame, area);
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

    /// The page, and the selected line when the lines do not all fit.
    fn page_title(&self, area: Rect) -> String {
        let label = self.page.label();
        let lines = self.page_len();
        if lines > usize::from(area.height.saturating_sub(2)) {
            let selected = self.selected_control.min(lines - 1) + 1;
            format!(" Settings — {label} ({selected}/{lines}) ")
        } else {
            format!(" Settings — {label} ")
        }
    }

    fn draw_page(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if self.page == Page::System {
            pages::system::draw(
                frame,
                area,
                self.system_report.as_ref(),
                self.selected_system,
                self.no_color,
            );
            return;
        }
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme::FRAME)
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(self.page_title(area));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if self.page == Page::Model && self.details_open {
            pages::model::draw_details(frame, inner, self);
            return;
        }
        let audio_page = self.page == Page::Audio;
        let (list_area, info_area) = if audio_page {
            // Every setting first, then its help and what the session got, in
            // what is left.
            let lines = self.page_len() as u16;
            let left = inner.height.saturating_sub(lines).min(9);
            if left >= 2 {
                let chunks = Layout::vertical([Constraint::Min(lines), Constraint::Length(left)])
                    .split(inner);
                (chunks[0], Some(chunks[1]))
            } else {
                (inner, None)
            }
        } else {
            let model_page = self.page == Page::Model;
            // The gate with every setting fills the page: the help stays, under a
            // list that scrolls.
            let short = self.page == Page::Dsp
                && (HELP_ROOM..4 + self.page_len()).contains(&usize::from(inner.height));
            let info_height = match (model_page, short) {
                (true, _) => 7,
                (false, true) => 2,
                (false, false) => 4,
            };
            let minimum = match self.page {
                Page::Model => 7 + self.page_len(),
                Page::Dsp => HELP_ROOM,
                _ => 9,
            };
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
            Page::Model => pages::model::items(),
            Page::Presets => pages::presets::items(self),
            _ => Vec::new(),
        };
        draw_control_list(self, frame, list_area, items);

        let Some(info_area) = info_area else {
            return;
        };
        let data = pages::PageData::new(self);
        let info = match self.page {
            Page::Amp => pages::amp::info(self, &data),
            Page::Dsp => pages::dsp::info(self, &data),
            Page::Cabinet => pages::cabinet::info(self, area),
            Page::Audio => {
                let selected = self.selected_control.min(pages::audio::ROWS.len() - 1);
                let help = pages::audio::help(self, pages::audio::ROWS[selected]);
                let session = pages::audio::info_wrapped(self, &data, info_area.width as usize);
                // With little room, the help goes first; then what the session got
                // takes all it needs, and the help what is left.
                let room = usize::from(info_area.height);
                let (help_lines, session_lines) = if room < 5 {
                    (help.len(), 0)
                } else {
                    (room.saturating_sub(session.len()), session.len())
                };
                help.into_iter()
                    .take(help_lines)
                    .map(ratatui::text::Line::from)
                    .chain(session.into_iter().take(session_lines))
                    .collect()
            }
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
#[expect(
    clippy::too_many_lines,
    reason = "a test module: one function per case"
)]
mod tests;
