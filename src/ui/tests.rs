//! Interface tests.  The contract: the interface does what its help and the
//! README say, at every size from 60 × 18, and a screen only changes when its
//! snapshot in `tests/fixtures/ui/` is regenerated on purpose.

use super::audio_controls::PERIOD_LADDER;
use super::devices::active_device_index;
use super::file_browser::{BrowserEntry, BrowserEntryKind, BrowserKind, FileBrowser};
use super::test_support::TempDir;
use super::*;
use crate::alsa::devices::DeviceInfo;
use crate::audio::gate::{GateKind, GatePosition, GateSettings, GateState};
use crate::audio::noise::NoiseReading;
use crate::audio::output::LimiterKind;
use crate::audio::trace::TraceState;
use crate::cli::CliOverrides;
use crate::irs::{IrCuts, IrEngine};
use crate::nam::loader::build_model_facts;
use crate::nam::manager::publish_facts;
use crate::shared::{split_queues, AudioQueues};
use crate::system::{Permission, Scope, Status, SystemCheck};
use crate::telemetry::{EngineState, ModelState};
use crate::ui::pages::amp::Row as AmpRow;
use crate::ui::pages::audio;
use crate::ui::pages::dsp::{rows, Row};
use crate::ui::widgets::{wrapped_lines, CONTROL_LABEL_WIDTH};
use neural_amp_modeler_rs::common::params::{ActivationPrecision, SlimOverride};
use neural_amp_modeler_rs::dsp::cabsim::IrLevelPolicy;
use neural_amp_modeler_rs::dsp::calibration::{CalibrationConfig, OutputMode as EngineOutput};
use neural_amp_modeler_rs::dsp::gate::GateParams;
use neural_amp_modeler_rs::dsp::limiter::OutputLimitPolicy;
use neural_amp_modeler_rs::dsp::noise_gate::{NoiseGateMode, MODERN_DEFAULT_RATIO};
use neural_amp_modeler_rs::loader::PrewarmPolicy;
use neural_amp_modeler_rs::ProcessingParams;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier};
use ratatui::widgets::{List, ListItem, Widget};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicUsize;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};

fn test_app() -> App {
    test_app_with_queues().0
}

#[test]
fn the_first_refresh_is_due_immediately() {
    let now = Instant::now();
    let origin = refresh_origin(now);
    assert!(now.saturating_duration_since(origin) >= REFRESH);
}

/// A unique temporary path that exists only for this call: it stands in for
/// the default IR directory so the tests never scan the real home.
fn isolated_ir_dirs() -> Vec<PathBuf> {
    let dir = TempDir::new("empty-ir");
    vec![dir.path().to_path_buf()]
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
    let mut app = App::new(
        engine,
        ui,
        Config {
            ir_dirs: isolated_ir_dirs(),
            ..Config::default()
        },
        Vec::new(),
        None,
        Settings::default(),
    );
    app.set_system_collector(|| SystemReport::new(Vec::new()));
    (app, audio)
}

/// Builds an App with a stored settings file, a config carrying the
/// command-line values and the directories the session scans.
fn app_with_cli_and_models(stored: Settings, config: Config, models_dirs: Vec<PathBuf>) -> App {
    let engine = Arc::new(EngineShared::new());
    engine.telemetry.set_engine_state(EngineState::Running);
    let (ui, _audio, _) = split_queues();
    let mut config = config;
    if config.ir_dirs.is_empty() {
        config.ir_dirs = isolated_ir_dirs();
    }
    let mut app = App::new(engine, ui, config, models_dirs, None, stored);
    app.set_system_collector(|| SystemReport::new(Vec::new()));
    app
}

fn app_with_cli(stored: Settings, config: Config) -> App {
    app_with_cli_and_models(stored, config, Vec::new())
}

fn set_applied_gain_switches(app: &App, calibrate_input: bool, output_mode: OutputMode) {
    app.engine
        .telemetry
        .model_calibrate_input
        .store(calibrate_input, Ordering::Relaxed);
    app.engine
        .telemetry
        .model_output_mode
        .store(output_mode.to_u32(), Ordering::Relaxed);
}

fn set_applied_interface_level(app: &App, interface_dbu: f32) {
    app.engine
        .telemetry
        .model_interface_dbu
        .store(interface_dbu.to_bits(), Ordering::Relaxed);
}

fn set_declared_input_level(app: &App, input_dbu: f32) {
    app.engine
        .telemetry
        .model_input_dbu
        .store(input_dbu.to_bits(), Ordering::Relaxed);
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
fn app_new_keeps_the_build_version_and_codename() {
    let mut app = test_app();
    assert_eq!(app.version, crate::version::VERSION);
    assert_eq!(app.codename, crate::version::CODENAME);
    let text = render_size(&mut app, 120, 40);
    let title = format!(
        "nam-tui {} \"{}\"",
        crate::version::VERSION,
        crate::version::CODENAME
    );
    assert!(text.contains(&title), "{text}");
}

#[test]
fn snapshot_states_use_the_fixed_version_and_codename() {
    let mut app = screen_app("amp");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("0.0.0-test"), "{text}");
    assert!(text.contains("Snapshot"), "{text}");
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

/// The seven models shown by the public screen captures.  The captures are a
/// fixed public state: test fixtures can be added or removed without changing
/// them, so this list is explicit instead of a scan of the fixture directory.
const SCREEN_CAPTURE_MODELS: [&str; 7] = [
    "linear.nam",
    "lstm_small.nam",
    "metadata_absent.nam",
    "metadata_control.nam",
    "metadata_full.nam",
    "slimmable_container.nam",
    "wavenet_small.nam",
];

/// Installs the models the public screen captures display.  The capture and
/// the test below both call this function, so the test reads the capture's
/// actual model list rather than the constant alone.
fn install_screen_capture_models(app: &mut App) {
    let root = PathBuf::from("/screen-capture/models");
    app.models = SCREEN_CAPTURE_MODELS
        .iter()
        .map(|name| crate::models::ModelEntry::from_path(&root, root.join(name)))
        .collect();
    app.apply_filter();
}

#[test]
fn screen_capture_models_are_fixed_and_public() {
    let mut app = test_app();
    install_screen_capture_models(&mut app);
    let models: Vec<String> = app
        .models
        .iter()
        .map(crate::models::ModelEntry::display_path)
        .collect();
    assert!(
        models
            .iter()
            .all(|name| !name.starts_with("linear_delay") && name != "linear_silent"),
        "{models:?}"
    );
    assert_eq!(
        models,
        [
            "linear.nam",
            "lstm_small.nam",
            "metadata_absent.nam",
            "metadata_control.nam",
            "metadata_full.nam",
            "slimmable_container.nam",
            "wavenet_small.nam",
        ],
        "{models:?}"
    );
}

#[test]
#[ignore = "regenerates docs/screenshot.txt"]
fn write_screen_captures() {
    let mut app = test_app();
    app.set_system_collector(snapshot_system_report);
    app.engine
        .telemetry
        .model_path
        .write(b"tests/fixtures/models/wavenet_small.nam");
    app.engine.telemetry.model_arch.write(b"WaveNet");
    app.engine.telemetry.model_topology.write(b"A1 small");
    app.engine.telemetry.model_profile.write(b"specialized");
    app.engine
        .telemetry
        .model_sample_rate
        .store(48_000, Ordering::Relaxed);
    publish_wavenet_facts(&app);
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
    install_screen_capture_models(&mut app);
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
    app.rt_hardening = Hardening::On;
    app.engine
        .telemetry
        .rt_hardening
        .store(true, Ordering::Relaxed);
    app.engine
        .telemetry
        .rt_hardening_succeeded
        .store(crate::rt::HARDENING_ALL, Ordering::Relaxed);
    app.engine.telemetry.rt_reason.write(b"isolated core");
    app.engine.telemetry.rt_housekeeping.write(b"0-1");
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
    let mut text = String::from(
        "Every screen below is drawn by the test suite from made-up data: test models, a test sound card and a made-up System report. It shows the layout, not a real machine.\n\n",
    );
    for (index, page) in Page::ALL.iter().copied().enumerate() {
        app.page = page;
        app.selected_control = if page == Page::Audio { 1 } else { 0 };
        if page == Page::System {
            app.collect_system();
        }
        if index > 0 {
            text.push('\n');
        }
        text.push_str("== ");
        text.push_str(page.label());
        text.push_str(" ==\n");
        let backend = TestBackend::new(100, 30);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        for (cell_index, cell) in buffer.content().iter().enumerate() {
            text.push_str(cell.symbol());
            if (cell_index + 1) % width == 0 {
                text.push('\n');
            }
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

// level_bar_width `>` -> `>=` at peak == 1e-6 is equivalent for the text:
// -60 dB and -120 dB both clamp to an empty `meter_bar`.
#[test]
fn level_bar_is_bounded_and_shows_signal() {
    assert_eq!(level_bar(0.0).chars().count(), 10);
    assert!(!level_bar(0.0).contains('#'));
    assert_eq!(level_bar(1.0), "##########");
    assert_eq!(level_bar(1.0).chars().filter(|c| *c == '#').count(), 10);
    assert_eq!(level_db(0.0), "—");
    assert_eq!(level_db(1.0), "+0.0");
}

/// The name of each page of settings, with the labels of all its lines as the
/// screen shows them.
pub(crate) fn page_lines() -> Vec<(&'static str, Vec<String>)> {
    let app = test_app();
    app.engine.controls.set_gate_release_auto(true);
    // Each gate has its lines.
    let dsp = |kind| {
        app.engine.controls.set_gate_kind(kind);
        pages::dsp::items(&app)
    };
    let pages = Page::ALL.into_iter().filter_map(|page| {
        let items = match page {
            Page::Amp => pages::amp::items(&app),
            Page::Dsp => GateKind::ALL.into_iter().flat_map(dsp).collect(),
            Page::Cabinet => pages::cabinet::items(&app),
            Page::Audio => pages::audio::items(&app),
            Page::Model => pages::model::items(),
            // Files to load, and facts to read.
            Page::Presets | Page::System => return None,
        };
        Some((page, items))
    });
    let labels = pages.map(|(page, items)| {
        let area = Rect::new(0, 0, CONTROL_LABEL_WIDTH as u16, items.len() as u16);
        let mut buffer = Buffer::empty(area);
        Widget::render(List::new(items), area, &mut buffer);
        let label = |y| {
            let cells = (0..area.width).map(|x| buffer[(x, y)].symbol());
            cells.collect::<String>().trim_end().to_string()
        };
        (page.label(), (0..area.height).map(label).collect())
    });
    labels.collect()
}

/// The lines of a page as the screen shows them.
fn shown(items: Vec<ListItem<'static>>) -> Vec<String> {
    let area = Rect::new(0, 0, 80, items.len() as u16);
    let mut buffer = Buffer::empty(area);
    Widget::render(List::new(items), area, &mut buffer);
    let line = |y| (0..area.width).map(|x| buffer[(x, y)].symbol()).collect();
    (0..area.height).map(line).collect()
}

/// The help of every line, next to the line itself.
fn page_helps(app: &App) -> Vec<(String, pages::Help)> {
    let controls = &app.engine.controls;
    let mut lines = shown(pages::amp::items(app));
    lines.extend(shown(pages::dsp::items(app)));
    lines.extend(shown(pages::cabinet::items(app)));
    lines.extend(shown(pages::audio::items(app)));
    let amp = pages::amp::ROWS.map(|row| pages::amp::help(app, row));
    let dsp = pages::dsp::rows(controls);
    let dsp = dsp.into_iter().map(|row| pages::dsp::help(controls, row));
    let cabinet = pages::cabinet::ROWS.map(|row| pages::cabinet::help(app, row));
    let audio = pages::audio::ROWS.map(|row| pages::audio::help(app, row));
    let helps: Vec<_> = amp
        .into_iter()
        .chain(dsp)
        .chain(cabinet)
        .chain(audio)
        .collect();
    assert_eq!(lines.len(), helps.len());
    lines.into_iter().zip(helps).collect()
}

/// Every line says what it does, on one line of the panel at 100 columns.
#[test]
fn every_setting_has_a_help_that_fits() {
    let mut app = test_app();
    for round in 0..10 {
        let controls = &app.engine.controls;
        controls.set_gate_kind(GateKind::ALL[round % GateKind::ALL.len()]);
        let other = round >= 5;
        controls.set_gate_release_auto(other);
        controls.set_gate_position(if other {
            GatePosition::AfterAmp
        } else {
            GatePosition::BeforeAmp
        });
        controls.set_linear_resampler(other);
        controls.set_quality_live(other);
        controls.set_warm_up(other);
        controls.set_limiter(LimiterKind::ALL[round % LimiterKind::ALL.len()]);
        controls.set_output_mode(OutputMode::from_u32(round as u32));
        let supported = &app.engine.telemetry.quality_supported;
        supported.store(other, Ordering::Relaxed);
        app.cab_shape.engine = app.cab_shape.engine.step(true);
        app.rt_hardening = [Hardening::Auto, Hardening::On, Hardening::Off][round % 3];
        for (line, help) in page_helps(&app) {
            for text in help {
                assert!(!text.is_empty(), "{line}");
                assert!(text.chars().count() <= 58, "{line}\n{text}");
            }
        }
    }
}

/// The defaults that the page states are those of a new installation.
#[test]
fn the_help_states_the_real_defaults() {
    let settings = Settings::default();
    let mut app = test_app();
    let supported = &app.engine.telemetry.quality_supported;
    supported.store(true, Ordering::Relaxed);
    // CPU sleep has a value with it.
    app.rt_hardening = Hardening::On;
    app.engine.controls.set_output_mode(settings.output_mode());
    for kind in GateKind::ALL {
        app.engine.controls.set_gate(&GateSettings {
            kind,
            ..settings.gate()
        });
        for (line, [_, default]) in page_helps(&app) {
            let Some(default) = default.strip_prefix("Default: ") else {
                continue;
            };
            let ours = default.split([',', '•']).next().unwrap().trim_end();
            let (label, value) = line.split_at(CONTROL_LABEL_WIDTH);
            if label.trim_end() == "Hardening" {
                let hardening = crate::cli::Config::default().rt_hardening;
                assert_eq!((hardening, ours), (Hardening::Auto, "AUTO"));
            } else if label.trim_end() == "Gate type" {
                assert_eq!(settings.gate().kind.label(), format!("{ours} (DEFAULT)"));
            } else {
                assert!(value.starts_with(ours), "{line}\n{default}");
            }
        }
    }
}

/// What the page calls the default of NeuralAmpModeler-rs.
#[test]
fn the_help_states_the_defaults_of_the_engine() {
    let params = ProcessingParams::default();
    let app = test_app();
    let controls = &app.engine.controls;
    controls.set_gate_kind(GateKind::NamRs);
    let theirs = |[_, line]: pages::Help| match line.split_once("in NAM-RS: ") {
        Some((_, value)) => value.to_string(),
        None => {
            let line = line.strip_suffix(", as in NAM-RS").expect("their default");
            line.trim_start_matches("Default: ").to_string()
        }
    };
    let dsp = |row| theirs(pages::dsp::help(controls, row));
    let amp = |row| theirs(pages::amp::help(&app, row));
    let cabinet = theirs(pages::cabinet::help(&app, pages::cabinet::Row::Normalize));
    let db = |value: f32| format!("{value:+.1} dB");
    let on = |value| if value { "ON" } else { "OFF" };

    // Our names for theirs.
    assert_eq!(NoiseGateMode::default(), NoiseGateMode::ModernMusical);
    assert_eq!(dsp(Row::GateType), "EXPANDER");
    assert_eq!(OutputLimitPolicy::default(), OutputLimitPolicy::Off);
    assert_eq!(dsp(Row::Limiter), "OFF");
    assert_eq!(PrewarmPolicy::default(), PrewarmPolicy::Default);
    assert_eq!(dsp(Row::WarmUp), "ON");
    assert_eq!(IrLevelPolicy::default(), IrLevelPolicy::LoudnessNormalized);
    assert_eq!(cabinet, "LOUDNESS");
    assert_eq!(EngineOutput::default(), EngineOutput::Normalized);
    assert_eq!(amp(AmpRow::OutputMode), "NORMALIZED");
    assert_eq!(params.activation_precision, ActivationPrecision::Standard);
    assert_eq!(dsp(Row::Activation), "Standard");

    let threshold = format!("{:.1} dB", params.gate_threshold_db);
    assert_eq!(dsp(Row::Threshold), threshold);
    assert_eq!(dsp(Row::Ratio), format!("{MODERN_DEFAULT_RATIO:.1}:1"));
    controls.set_gate_kind(GateKind::Classic);
    let gate = GateParams::default();
    let hysteresis = gate.threshold_open_db - gate.threshold_close_db;
    assert_eq!(dsp(Row::Hysteresis), format!("{hysteresis:.1} dB"));
    let ms = |frames: usize| format!("{:.0} ms", frames as f32 / 48.0);
    assert_eq!(dsp(Row::Hold), ms(gate.hold_frames));
    assert_eq!(dsp(Row::Fade), ms(gate.fade_frames));
    assert_eq!(
        dsp(Row::Threshold),
        format!("{:.1} dB", gate.threshold_open_db)
    );
    controls.set_gate_kind(GateKind::NamRs);
    assert_eq!(dsp(Row::Oversampling), os_label(params.oversample as u8));
    let adaptive = adaptive_label(params.adaptive_compute);
    assert_eq!(dsp(Row::AdaptiveQuality), adaptive);
    assert_eq!(dsp(Row::QualityLock), slim_label(params.slim_override));
    assert_eq!(amp(AmpRow::Input), db(params.input_gain_db));
    assert_eq!(amp(AmpRow::Output), db(params.output_gain_db));
    assert_eq!(amp(AmpRow::Bypass), on(params.bypass));
    let calibration = CalibrationConfig::default();
    assert_eq!(amp(AmpRow::CalibrateInput), on(calibration.calibrate_input));
    let level = format!("{:.1} dBu", crate::nam::DEFAULT_INTERFACE_DBU);
    assert_eq!(amp(AmpRow::InterfaceLevel), level);
}

/// The help stays when the gate with every setting fills the page.
#[test]
fn a_long_dsp_page_keeps_its_help() {
    let mut app = test_app();
    app.engine.controls.set_gate_kind(GateKind::NamTui);
    for row in rows(&app.engine.controls) {
        select_dsp(&mut app, row);
        let [what, default] = pages::dsp::help(&app.engine.controls, row);
        for height in 24..45 {
            let text = render_size(&mut app, 120, height);
            assert!(text.contains(&what), "{height}: {what}\n{text}");
            assert!(text.contains(&default), "{height}: {default}\n{text}");
        }
    }
}

#[test]
fn the_switches_show_their_state() {
    let mut app = test_app();
    for on in [true, false] {
        let state = if on { "ON" } else { "OFF" };
        app.no_rt = !on;
        app.rt_hardening = if on { Hardening::On } else { Hardening::Off };
        app.engine.controls.set_cab_enabled(on);
        for (page, label) in [
            (Page::Audio, "Real-time"),
            (Page::Audio, "Hardening"),
            (Page::Cabinet, "Cabinet"),
        ] {
            app.page = page;
            let line = format!("{label:<CONTROL_LABEL_WIDTH$}{state} ");
            let text = render_size(&mut app, 120, 40);
            assert!(text.contains(&line), "missing {line:?} in\n{text}");
        }
    }
}

/// The position of a line of the Audio page.
fn audio_line(row: audio::Row) -> usize {
    let position = audio::ROWS.iter().position(|other| *other == row);
    position.unwrap_or_else(|| panic!("no {row:?} line"))
}

/// Goes to a line of the DSP page; ours is the gate with every line.
fn select_dsp(app: &mut App, row: Row) {
    app.page = Page::Dsp;
    app.selected_control = rows(&app.engine.controls)
        .iter()
        .position(|other| *other == row)
        .unwrap_or_else(|| panic!("no {row:?} line"));
}

/// An app on NAM-TUI, with a fixed release, at one line of the DSP page.
fn our_gate_app(row: Row) -> App {
    let mut app = test_app();
    app.engine.controls.set_gate_kind(GateKind::NamTui);
    app.engine.controls.set_gate_release_auto(false);
    select_dsp(&mut app, row);
    app
}

#[test]
fn dsp_page_controls_gate_and_activation() {
    let mut app = test_app();
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert_eq!(app.page, Page::Dsp);
    press(&mut app, KeyCode::Enter);
    assert!(app.engine.controls.gate_enabled());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.engine.controls.gate_nam_threshold_db(), -59.0);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.engine.controls.gate_after_input());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(app.engine.controls.activation_fast());
}

/// The gates of the engine have a threshold and what it is compared with, and
/// the expander a ratio; the rest belongs to NAM-TUI, and Auto max to its
/// automatic release.
#[test]
fn the_gate_lines_follow_its_type() {
    let mut app = test_app();
    let others = [
        Row::Activation,
        Row::Oversampling,
        Row::Resampler,
        Row::AdaptiveQuality,
        Row::QualityLock,
        Row::QualityChange,
        Row::WarmUp,
        Row::Layers,
        Row::DcFilter,
        Row::Limiter,
    ];
    let lines = |app: &App, gate: &[Row]| {
        assert_eq!(rows(&app.engine.controls), [gate, &others].concat());
    };
    lines(
        &app,
        &[Row::Gate, Row::GateType, Row::Threshold, Row::Hears],
    );

    select_dsp(&mut app, Row::GateType);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "Gate type: NAM-TUI");
    lines(
        &app,
        &[
            Row::Gate,
            Row::GateType,
            Row::Threshold,
            Row::Position,
            Row::Hysteresis,
            Row::Attack,
            Row::Hold,
            Row::Release,
            Row::AutoMax,
            Row::Depth,
            Row::LowCut,
        ],
    );

    select_dsp(&mut app, Row::Release);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.engine.controls.gate_release_ms(), 200);
    assert_eq!(
        app.status,
        "Release is automatic: press Enter to set a time."
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status, "Release: 200 ms");
    assert!(!rows(&app.engine.controls).contains(&Row::AutoMax));
    press(&mut app, KeyCode::Enter);
    assert!(app.engine.controls.gate_release_auto());
    assert_eq!(
        app.status,
        "Release: AUTO, fast when you stop, slow when a note rings."
    );

    select_dsp(&mut app, Row::GateType);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status, "Gate type: EXPANDER (NAM-RS)");
    lines(
        &app,
        &[
            Row::Gate,
            Row::GateType,
            Row::Threshold,
            Row::Ratio,
            Row::Hears,
        ],
    );
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "Gate type: ECO (NAM-RS)");
    lines(
        &app,
        &[Row::Gate, Row::GateType, Row::Threshold, Row::Hears],
    );
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "Gate type: CLASSIC (NAM-RS)");
    lines(
        &app,
        &[
            Row::Gate,
            Row::GateType,
            Row::Threshold,
            Row::Hysteresis,
            Row::Hold,
            Row::Fade,
            Row::Hears,
        ],
    );
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "Gate type: NAM-RS (DEFAULT)");
    assert_eq!(app.engine.controls.gate_kind(), GateKind::NamRs);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.engine.controls.gate_kind(), GateKind::Classic);
}

#[test]
fn each_gate_of_the_engine_moves_its_own_threshold() {
    let mut app = test_app();
    for (kind, expected) in [
        (GateKind::NamRs, (-59.0, -60.0, -60.0, -60.0)),
        (GateKind::Expander, (-59.0, -59.0, -60.0, -60.0)),
        (GateKind::Eco, (-59.0, -59.0, -59.0, -60.0)),
        (GateKind::Classic, (-59.0, -59.0, -59.0, -59.0)),
    ] {
        app.engine.controls.set_gate_kind(kind);
        select_dsp(&mut app, Row::Threshold);
        press(&mut app, KeyCode::Right);
        let gate = app.engine.controls.gate();
        let thresholds = (
            gate.nam_threshold_db,
            gate.expander_threshold_db,
            gate.eco_threshold_db,
            gate.classic_threshold_db,
        );
        assert_eq!(thresholds, expected, "{kind:?}");
        assert!(render_size(&mut app, 120, 40).contains("Threshold        -59.0 dB"));
        assert_eq!(gate.threshold_db, -60.0);
    }
}

/// CLASSIC has its own hysteresis and hold, under the same names.
#[test]
fn classic_moves_its_own_times() {
    let mut app = test_app();
    app.engine.controls.set_gate_kind(GateKind::Classic);
    let ours = app.engine.controls.gate();
    for (row, right, fine) in [
        (Row::Hysteresis, "Hysteresis       11.0 dB", "10.5 dB"),
        (Row::Hold, "Hold             53 ms", "52 ms"),
        (Row::Fade, "Fade             10 ms", "9 ms"),
    ] {
        select_dsp(&mut app, row);
        press(&mut app, KeyCode::Right);
        let screen = render_size(&mut app, 120, 40);
        assert!(screen.contains(right), "{screen}");
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
        let screen = render_size(&mut app, 120, 40);
        assert!(screen.contains(fine), "{screen}");
    }
    let gate = app.engine.controls.gate();
    let expected = GateSettings {
        classic_hysteresis_db: 10.5,
        classic_hold_ms: 52,
        classic_fade_ms: 9,
        ..ours
    };
    assert_eq!(gate, expected);
    app.engine.controls.set_gate_kind(GateKind::NamTui);
    let screen = render_size(&mut app, 120, 40);
    assert!(screen.contains("Hysteresis       6.0 dB"), "{screen}");
    assert!(screen.contains("Hold             30 ms"), "{screen}");
}

#[test]
fn the_ratio_moves_by_halves_and_by_tenths() {
    let mut app = test_app();
    app.engine.controls.set_gate_kind(GateKind::Expander);
    select_dsp(&mut app, Row::Ratio);
    let screen = render_size(&mut app, 120, 40);
    assert!(screen.contains("Ratio            2.0:1"), "{screen}");
    assert!(screen.contains("At 2: half."), "{screen}");
    press(&mut app, KeyCode::Right);
    assert_eq!(app.engine.controls.gate_expander_ratio(), 2.5);
    for _ in 0..3 {
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    }
    assert_eq!(app.engine.controls.gate_expander_ratio(), 2.2);
    // Enter changes nothing on a number.
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.engine.controls.gate_expander_ratio(), 2.2);
    for _ in 0..5 {
        press(&mut app, KeyCode::Left);
    }
    assert_eq!(app.engine.controls.gate_expander_ratio(), 1.5);
}

/// The noise is measured on the guitar: a gate that hears the Input gain needs
/// that much more.
#[test]
fn the_measured_threshold_follows_what_the_gate_hears() {
    let reading = NoiseReading {
        mean: 1.0e-7,
        loudest: 1.0e-6,
        loudest_raw: 1.0e-5,
        steady: true,
    };
    let mut app = test_app();
    app.engine.controls.set_input_db(9.0);
    select_dsp(&mut app, Row::Hears);
    let screen = render_size(&mut app, 120, 40);
    assert!(screen.contains("Gate hears       GUITAR   "), "{screen}");
    assert!(
        screen.contains("the threshold moves with the Input"),
        "{screen}"
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.status,
        "The gate hears the guitar after the Input gain."
    );
    assert!(render_size(&mut app, 120, 40).contains("Gate hears       GUITAR + INPUT"));
    select_dsp(&mut app, Row::Threshold);
    press(&mut app, KeyCode::Enter);
    app.engine.telemetry.set_noise(1, &reading);
    app.update();
    let gate = app.engine.controls.gate();
    assert_eq!(
        (
            gate.nam_threshold_db,
            gate.threshold_db,
            gate.expander_threshold_db,
            gate.eco_threshold_db,
            gate.classic_threshold_db
        ),
        (-46.0, -52.0, -46.0, -31.0, -27.0)
    );
    select_dsp(&mut app, Row::Hears);
    press(&mut app, KeyCode::Left);
    assert!(!app.engine.controls.gate_after_input());
    assert_eq!(app.status, "The gate hears the guitar alone.");
}

#[test]
fn the_gate_says_when_the_amp_is_stopped() {
    let mut app = test_app();
    app.engine.controls.set_gate_enabled(true);
    app.engine.telemetry.set_gate_state(GateState::AmpStopped);
    select_dsp(&mut app, Row::Gate);
    assert!(render_size(&mut app, 120, 40).contains("ON  •  AMP STOPPED"));
}

/// The text of each gate line, and what the page says of it.
#[test]
fn the_gate_lines_show_their_values_and_what_they_do() {
    let mut app = test_app();
    app.engine.controls.set_gate(&GateSettings {
        enabled: true,
        kind: GateKind::NamTui,
        nam_threshold_db: -61.0,
        threshold_db: -52.0,
        ..GateSettings::default()
    });
    let check = |app: &mut App, row: Row, line: &str, hint: &str| {
        select_dsp(app, row);
        let text = render_size(app, 120, 40);
        assert!(text.contains(line), "{row:?}: {line}\n{text}");
        assert!(text.contains(hint), "{row:?}: {hint}\n{text}");
    };
    for (state, line) in [
        (GateState::Off, "Gate             ON   "),
        (GateState::Open, "Gate             ON  •  OPEN"),
        (GateState::Closed, "Gate             ON  •  CLOSED"),
    ] {
        app.engine.telemetry.set_gate_state(state);
        check(&mut app, Row::Gate, line, "takes the noise away");
    }
    for (row, line, hint) in [
        (
            Row::GateType,
            "Gate type        NAM-TUI",
            "NAM-TUI: our gate",
        ),
        (
            Row::Threshold,
            "Threshold        -52.0 dB",
            "opens the gate",
        ),
        (
            Row::Position,
            "Position         BEFORE AMP",
            "Before the amp:",
        ),
        (
            Row::Hysteresis,
            "Hysteresis       6.0 dB",
            "below the threshold",
        ),
        (Row::Attack, "Attack           1.0 ms", "volume pedal"),
        (
            Row::Hold,
            "Hold             30 ms",
            "Quiet time before it closes",
        ),
        (Row::Release, "Release          AUTO", "Enter: fixed."),
        (Row::AutoMax, "Auto max         400 ms", "slowest fade"),
        (
            Row::Depth,
            "Depth            SILENCE",
            "What a closed gate leaves",
        ),
        (Row::LowCut, "Detector low cut OFF", "The gate ignores"),
        (Row::QualityLock, "Quality lock     Auto", "keeps that size"),
    ] {
        check(&mut app, row, line, hint);
    }
    app.engine
        .controls
        .set_gate_position(GatePosition::AfterAmp);
    app.engine.controls.set_gate_release_auto(false);
    app.engine.controls.set_gate_depth_db(Some(-24.0));
    app.engine.controls.set_gate_low_cut_hz(90);
    for (row, line, hint) in [
        (Row::Position, "AFTER AMP", "After the amp:"),
        (Row::Release, "Release          200 ms", "Enter: AUTO."),
        (Row::Depth, "-24.0 dB", "What a closed gate leaves"),
        (Row::LowCut, "90 Hz", "The gate ignores"),
    ] {
        check(&mut app, row, line, hint);
    }
    app.engine.controls.set_gate_kind(GateKind::NamRs);
    check(
        &mut app,
        Row::GateType,
        "NAM-RS (DEFAULT)",
        "the gate of NeuralAmpModeler-rs",
    );
    check(
        &mut app,
        Row::Threshold,
        "Threshold        -61.0 dB",
        "opens the gate",
    );
    app.engine.controls.set_gate_enabled(false);
    check(&mut app, Row::Gate, "Gate             OFF", "Gate:");
}

/// Enter on Threshold: the audio thread listens, then every gate is set.
#[test]
fn enter_on_the_threshold_sets_it_above_the_noise() {
    let reading = NoiseReading {
        mean: 1.0e-7,
        loudest: 1.0e-6,
        loudest_raw: 1.0e-5,
        steady: true,
    };
    for (kind, threshold) in [
        (GateKind::NamRs, "-55.0"),
        (GateKind::NamTui, "-52.0"),
        (GateKind::Expander, "-55.0"),
        (GateKind::Eco, "-40.0"),
        (GateKind::Classic, "-36.0"),
    ] {
        let mut app = our_gate_app(Row::Threshold);
        app.engine.controls.set_gate_kind(kind);
        let before = app.engine.controls.gate();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.engine.controls.noise_request(), 1);
        assert_eq!(
            app.status,
            "Hands on the strings, stay quiet for two seconds."
        );
        app.update();
        assert!(render_size(&mut app, 120, 40).contains("Threshold        LISTENING…"));
        assert_eq!(app.engine.controls.gate(), before);

        app.engine.telemetry.set_noise(1, &reading);
        app.update();
        let gate = app.engine.controls.gate();
        assert_eq!((gate.nam_threshold_db, gate.threshold_db), (-55.0, -52.0));
        assert_eq!(
            (gate.expander_threshold_db, gate.eco_threshold_db),
            (-55.0, -40.0)
        );
        assert_eq!(gate.classic_threshold_db, -36.0);
        assert_eq!(
            app.status,
            format!("Threshold just above your noise: {threshold} dB, and in every gate.")
        );
        assert!(!render_size(&mut app, 120, 40).contains("LISTENING"));
        // Settled once: what you change next stays.
        app.engine.controls.set_gate_threshold_db(-30.0);
        app.update();
        assert_eq!(app.engine.controls.gate_threshold_db(), -30.0);
    }
}

#[test]
fn a_measurement_that_fails_changes_no_threshold() {
    let mut app = our_gate_app(Row::Threshold);
    let before = app.engine.controls.gate();

    app.engine.telemetry.set_engine_state(EngineState::Stopped);
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.status,
        "The threshold needs the audio to listen: start it first."
    );
    assert_eq!(app.engine.controls.noise_request(), 0);
    app.engine.telemetry.set_engine_state(EngineState::Running);

    // A second Enter replaces the first request, whose answer is ignored.
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let mut reading = NoiseReading {
        mean: 1.0e-3,
        loudest: 1.0e-3,
        loudest_raw: 1.0e-3,
        steady: true,
    };
    app.engine.telemetry.set_noise(1, &reading);
    app.update();
    assert!(app.noise_measurement.is_some());
    reading.steady = false;
    app.engine.telemetry.set_noise(2, &reading);
    app.update();
    assert_eq!(
        app.status,
        "Not quiet enough: the threshold has not changed."
    );
    assert!(app.noise_measurement.is_none());

    press(&mut app, KeyCode::Enter);
    let now = Instant::now();
    app.update_at(now + Duration::from_secs(3));
    assert!(app.noise_measurement.is_some());
    app.update_at(now + Duration::from_secs(5));
    assert!(app.noise_measurement.is_none());
    assert_eq!(
        app.status,
        "The audio stopped: the threshold has not changed."
    );
    assert_eq!(app.engine.controls.gate(), before);
}

/// A page with more lines than room says where you are.
#[test]
fn a_page_that_scrolls_numbers_its_lines() {
    let mut app = our_gate_app(Row::Depth);
    app.engine.controls.set_gate_release_auto(true);
    select_dsp(&mut app, Row::Depth);
    let text = render_size(&mut app, 80, 24);
    assert!(text.contains(" Settings — DSP (10/21) "), "{text}");
    assert!(text.contains("> Depth "), "{text}");
    assert!(text.contains("What a closed gate leaves"), "{text}");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains(" Settings — DSP ─"), "{text}");
    // Without room for the two, the lines come first.
    let text = render_size(&mut app, 80, 20);
    assert!(text.contains("> Depth "), "{text}");
    assert!(!text.contains("What a closed gate leaves"), "{text}");
    // A selection past the end, as after a preset with fewer lines.
    app.selected_control = 99;
    let text = render_size(&mut app, 80, 24);
    assert!(text.contains(" Settings — DSP (21/21) "), "{text}");
    app.engine.controls.set_activation_fast(true);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("> Limiter "), "{text}");
    assert!(text.contains("Activation       Fast"), "{text}");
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
    let mut app = App::new(engine, ui, config, Vec::new(), None, Settings::default());
    app.load_ir_path(wav.clone(), IrNormalize::Peak);
    assert_eq!(app.cab_path.as_deref(), Some(wav.as_path()));
    assert!(app.engine.controls.cab_enabled());
    assert!(matches!(
        audio.cab_requests.pop(),
        Some(CabCommand::Set { .. })
    ));
    std::fs::remove_dir_all(&root).expect("cleanup");
}

#[test]
fn a_relative_ir_path_is_stored_canonical() {
    let relative = PathBuf::from("tests/fixtures/irs/dirac_48000.wav");
    let expected = std::fs::canonicalize(&relative).expect("canonical fixture IR");
    assert!(relative.is_relative());
    let (mut app, _audio) = test_app_with_queues();
    assert!(app.load_ir_path(relative, IrNormalize::Off));
    assert_eq!(app.cab_path.as_deref(), Some(expected.as_path()));
}

fn write_test_wav(path: &std::path::Path) {
    write_test_wav_samples(path, &[i16::MAX, 0, 0, 0]);
}

fn write_test_wav_samples(path: &std::path::Path, samples: &[i16]) {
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

fn write_delayed_test_wav(path: &std::path::Path, delay: usize) {
    let mut samples = vec![0i16; 64];
    samples[delay] = i16::MAX;
    write_test_wav_samples(path, &samples);
}

#[test]
fn cabinet_latency_includes_the_measured_ir_start() {
    let root = std::env::temp_dir().join(format!("nam-tui-ir-delay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("temp ir");
    let wav = root.join("delayed.wav");
    write_delayed_test_wav(&wav, 10);
    let config = Config {
        ir_dirs: vec![root.clone()],
        ..Config::default()
    };
    let engine = Arc::new(EngineShared::new());
    engine.telemetry.set_engine_state(EngineState::Running);
    engine
        .telemetry
        .sample_rate
        .store(48_000, Ordering::Relaxed);
    let (ui, mut audio, _) = split_queues();
    let mut app = App::new(engine, ui, config, Vec::new(), None, Settings::default());
    app.load_ir_path(wav.clone(), IrNormalize::Off);
    assert_eq!(app.cab_latency, 10, "the IR starts after 10 samples");
    match audio.cab_requests.pop() {
        Some(CabCommand::Set {
            ir_align_samples, ..
        }) => {
            assert_eq!(ir_align_samples, 10);
        }
        _ => panic!("no CabCommand::Set was queued"),
    }
    std::fs::remove_dir_all(&root).expect("cleanup");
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
    let mut app = App::new(engine, ui, config, Vec::new(), None, Settings::default());
    app.load_ir_path(wav, IrNormalize::Peak);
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
    assert_eq!(app.page, Page::Cabinet);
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
    let lines: Vec<String> = pages::audio::info_wrapped(&app, &data, usize::MAX)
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
fn wrap_segments_splits_at_field_separators() {
    use super::widgets::wrap_segments;

    let hardening = [
        "Applied: THP/PM QoS/affinity",
        "CPU 1023 / TID 4194304",
        "err sched -1 aff -1",
    ];
    let hardening_58 = wrap_segments(&hardening, 58);
    assert_eq!(
        hardening_58,
        vec![
            "Applied: THP/PM QoS/affinity  •  CPU 1023 / TID 4194304",
            "  •  err sched -1 aff -1",
        ]
    );
    assert_eq!(hardening_58[0].chars().count(), 55);
    assert_eq!(hardening_58[1].chars().count(), 24);
    assert_eq!(wrap_segments(&hardening, 70), hardening_58);

    let selection = [
        "RT selection: isolated yes",
        "housekeeping 0-1,3-1023",
        "reason chosen by heuristic",
    ];
    let selection_58 = wrap_segments(&selection, 58);
    assert_eq!(
        selection_58,
        vec![
            "RT selection: isolated yes  •  housekeeping 0-1,3-1023",
            "  •  reason chosen by heuristic",
        ]
    );
    assert_eq!(selection_58[0].chars().count(), 54);
    assert_eq!(selection_58[1].chars().count(), 31);
    assert_eq!(wrap_segments(&selection, 70), selection_58);

    assert_eq!(
        wrap_segments(&hardening, 200),
        vec!["Applied: THP/PM QoS/affinity  •  CPU 1023 / TID 4194304  •  err sched -1 aff -1"]
    );
    assert_eq!(
        wrap_segments(&selection, 200),
        vec![
            "RT selection: isolated yes  •  housekeeping 0-1,3-1023  •  reason chosen by heuristic"
        ]
    );
    assert_eq!(wrap_segments(&["single"], 1), vec!["single"]);
    assert!(wrap_segments(&[], 10).is_empty());
}

/// Every setting of the Audio page shows, whatever the session has to say.
#[test]
fn the_audio_page_shows_every_line_at_100_by_30() {
    let mut app = worst_case_audio_app();
    app.page = Page::Audio;
    let text = render_size(&mut app, 100, 30);
    for (page, lines) in page_lines() {
        for line in lines.iter().filter(|_| page == Page::Audio.label()) {
            assert!(
                text.contains(&format!(" {line:<CONTROL_LABEL_WIDTH$}")),
                "{line} in\n{text}"
            );
        }
    }
    assert!(text.contains("Applied: "), "{text}");
}

fn worst_case_audio_app() -> App {
    let mut app = screen_app("audio");
    app.device = "hw:CARD=LongCardXYZ".to_string();
    app.period = 1024;
    app.periods = 8;
    app.buffer = 8192;
    app.audio_dirty = true;
    app.rt_hardening = Hardening::On;
    let telemetry = &app.engine.telemetry;
    telemetry.period_frames.store(1024, Ordering::Relaxed);
    telemetry.buffer_frames.store(8192, Ordering::Relaxed);
    telemetry.periods.store(8, Ordering::Relaxed);
    telemetry.input_channel.store(0, Ordering::Relaxed);
    telemetry.rt_hardening.store(true, Ordering::Relaxed);
    let every_step = crate::rt::HARDENING_ALL;
    telemetry
        .rt_hardening_succeeded
        .store(every_step, Ordering::Relaxed);
    telemetry.rt_cpu.store(1023, Ordering::Relaxed);
    telemetry.rt_tid.store(4194304, Ordering::Relaxed);
    telemetry.rt_sched_err.store(-1, Ordering::Relaxed);
    telemetry.rt_affinity_err.store(-1, Ordering::Relaxed);
    telemetry.rt_isolated.store(true, Ordering::Relaxed);
    telemetry.rt_housekeeping.write(b"0-1,3-1023");
    telemetry.rt_reason.write(b"chosen by heuristic");
    app
}

#[test]
fn audio_panel_keeps_worst_case_lines_at_100x30_and_120x40() {
    let expected = [
        "Applied: THP/PM QoS/affinity  •  CPU 1023 / TID 4194304",
        "  •  err sched -1 aff -1",
        "RT selection: isolated yes  •  housekeeping 0-1,3-1023",
        "  •  reason chosen by heuristic",
    ];
    for (width, height) in [(100, 30), (120, 40)] {
        let mut app = worst_case_audio_app();
        let text = render_size(&mut app, width, height);
        for line in expected {
            assert!(text.contains(line), "{width}x{height}: missing {line:?}");
        }
    }
}

#[test]
fn audio_panel_is_hidden_at_80x24() {
    let mut app = worst_case_audio_app();
    let text = render_size(&mut app, 80, 24);
    assert!(!text.contains("Applied:"));
    assert!(!text.contains("RT selection:"));
}

#[test]
fn audio_page_names_hardening_once() {
    let mut app = worst_case_audio_app();
    let text = render_size(&mut app, 120, 40);
    assert_eq!(text.matches("Hardening").count(), 1, "{text}");
}

#[test]
fn audio_panel_reports_the_session_hardening_flag() {
    let mut app = screen_app("audio");
    app.rt_hardening = Hardening::On;
    app.engine
        .telemetry
        .rt_hardening
        .store(false, Ordering::Relaxed);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Applied: off"), "{text}");
    assert!(!text.contains("THP/PM QoS/affinity"));
}

fn audio_info_lines(app: &App) -> Vec<String> {
    let data = pages::PageData::new(app);
    pages::audio::info_wrapped(app, &data, usize::MAX)
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect()
}

fn audio_rt_line(app: &App) -> String {
    audio_info_lines(app)
        .into_iter()
        .find(|line| line.starts_with("RT selection:"))
        .expect("RT selection line")
}

#[test]
fn rt_selection_none_when_nothing_published() {
    let app = test_app();
    let lines = audio_info_lines(&app);
    assert!(lines.iter().any(|line| line == "RT selection: none"));
    assert!(lines.iter().all(|line| !line.contains("housekeeping")));
}

#[test]
fn rt_selection_placeholder_for_empty_housekeeping() {
    let app = test_app();
    app.engine.telemetry.rt_reason.write(b"least loaded");
    assert_eq!(
        audio_rt_line(&app),
        "RT selection: isolated no  •  housekeeping -  •  reason least loaded"
    );
}

#[test]
fn rt_selection_full_format_unchanged() {
    let app = test_app();
    app.engine
        .telemetry
        .rt_isolated
        .store(true, Ordering::Relaxed);
    app.engine.telemetry.rt_housekeeping.write(b"0-1,4-7");
    app.engine.telemetry.rt_reason.write(b"chosen by heuristic");
    let line = audio_rt_line(&app);
    assert_eq!(
        line,
        "RT selection: isolated yes  •  housekeeping 0-1,4-7  •  reason chosen by heuristic"
    );
    assert!(!line.contains("housekeeping -"));
    assert!(!line.contains("reason -"));
}

#[test]
fn audio_page_edits_rt_and_latency() {
    let mut app = test_app();
    for _ in 0..3 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::Audio);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.period, 192);
    app.selected_control = audio_line(audio::Row::RtPriority);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.rt_priority, 75);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.no_rt);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.rt_hardening, Hardening::On);
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let pending = lock(&app.engine.pending_config)
        .take()
        .expect("pending config");
    assert_eq!(pending.period, 192);
    assert_eq!(pending.rt_priority, 75);
    assert!(pending.no_rt);
    assert_eq!(pending.rt_hardening, Hardening::On);
}

#[test]
fn arrows_do_not_run_actions() {
    // Cabinet row 0: the IR selector opens only on Enter.
    let mut app = test_app();
    for _ in 0..2 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::Cabinet);
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(!app.ir_open);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.ir_open);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    // The last Cabinet row: Remove runs only on Enter.
    let (mut app, mut audio) = test_app_with_queues();
    app.page = Page::Cabinet;
    app.selected_control = pages::cabinet::ROWS.len() - 1;
    app.cab_path = Some(PathBuf::from("/ir/a.wav"));
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.cab_path, Some(PathBuf::from("/ir/a.wav")));
    assert!(audio.cab_requests.pop().is_none());
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.cab_path.is_none());
    assert!(matches!(audio.cab_requests.pop(), Some(CabCommand::Clear)));

    // Audio row 0: the device selector opens only on Enter.
    let mut app = test_app();
    for _ in 0..3 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::Audio);
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(!app.device_open);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.device_open);

    // Model rows: Choose and Details run only on Enter.
    let mut app = test_app();
    for _ in 0..4 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::Model);
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(!app.selector_open);
    assert!(!app.details_open);
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert!(!app.details_open);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.details_open);

    // Presets: a row loads only on Enter; the arrows do nothing.
    let mut app = test_app();
    app.page = Page::Presets;
    app.presets = vec!["p".to_string()];
    app.selected_control = 0;
    let before = app.status.clone();
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.status, before);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_ne!(app.status, before);
}

fn press(app: &mut App, code: KeyCode) {
    app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
}

fn on_page(page: Page) -> (App, AudioQueues) {
    let (mut app, audio) = test_app_with_queues();
    app.page = page;
    app.selected_control = 0;
    (app, audio)
}

fn cab_name(app: &App) -> String {
    display_name(app.cab_path.as_ref().expect("an IR"))
}

#[test]
fn arrows_on_the_ir_line_load_the_neighbours_and_go_past_a_bad_file() {
    let dir = TempDir::new("step-ir");
    for name in ["a.wav", "c.wav"] {
        write_test_wav(&dir.path().join(name));
    }
    std::fs::write(dir.path().join("b.wav"), b"not a wav").expect("bad wav");
    std::fs::write(dir.path().join("notes.txt"), b"text").expect("other file");
    let (mut app, mut audio) = on_page(Page::Cabinet);
    assert!(app.load_ir_path(dir.path().join("a.wav"), IrNormalize::Off));
    assert!(audio.cab_requests.pop().is_some());

    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "a.wav");
    assert!(
        app.status.starts_with("IR loading: b.wav: "),
        "{}",
        app.status
    );
    assert!(audio.cab_requests.pop().is_none());

    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "c.wav");
    assert_eq!(app.status, "Cabinet: c.wav (latency 0 samples)");
    assert!(audio.cab_requests.pop().is_some());

    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "a.wav");
    assert!(audio.cab_requests.pop().is_some());
    press(&mut app, KeyCode::Left);
    assert_eq!(cab_name(&app), "c.wav");
}

#[test]
fn a_nam_cabinet_loads_and_the_arrows_stay_in_its_format() {
    let dir = TempDir::new("step-nam-cab");
    let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models");
    for name in ["a.wav", "c.wav"] {
        write_test_wav(&dir.path().join(name));
    }
    for name in ["b.nam", "d.nam"] {
        std::fs::copy(models.join("linear.nam"), dir.path().join(name)).expect("copy");
    }
    let (mut app, mut audio) = on_page(Page::Cabinet);
    assert!(app.load_ir_path(dir.path().join("a.wav"), IrNormalize::Peak));
    assert!(audio.cab_requests.pop().is_some());
    assert!(!render_size(&mut app, 120, 40).contains("normalization: .wav only"));
    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "c.wav");
    assert!(audio.cab_requests.pop().is_some());

    assert!(app.load_ir_path(dir.path().join("b.nam"), IrNormalize::Peak));
    assert!(audio.cab_requests.pop().is_some());
    assert_eq!(app.status, "Cabinet: b.nam (latency 0 samples)");
    let screen = render_size(&mut app, 120, 40);
    assert!(screen.contains("normalization: .wav only"));
    for line in [
        "Normalize       ",
        "Low cut         ",
        "High cut        ",
        "IR engine       ",
    ] {
        assert!(screen.contains(&format!("{line} (.wav only)")), "{screen}");
    }
    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "d.nam");
    assert!(audio.cab_requests.pop().is_some());

    // Normalize does nothing to it, and does not change for the next .wav.
    app.selected_control = 2;
    for key in [KeyCode::Enter, KeyCode::Left, KeyCode::Right] {
        app.status.clear();
        press(&mut app, key);
        assert_eq!(app.status, "Normalize only applies to a .wav IR.");
    }
    assert!(audio.cab_requests.pop().is_none());
    assert_eq!(app.cab_shape.normalize, IrNormalize::Peak);
}

/// A preset without its model keeps the cabinet: the arrows start from it, not
/// from a file that failed to load before.
#[test]
fn the_arrows_start_from_the_cabinet_a_preset_kept() {
    let dir = TempDir::new("kept-arrows");
    for name in ["b.wav", "c.wav"] {
        write_test_wav(&dir.path().join(name));
    }
    let preset_dir = TempDir::new("kept-arrows-preset");
    Settings {
        model: Some(PathBuf::from("/nonexistent/gone.nam")),
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "p")
    .expect("save preset");
    let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
    assert!(app.load_ir_path(dir.path().join("b.wav"), IrNormalize::Peak));
    assert!(audio.cab_requests.pop().is_some());
    assert!(!app.load_ir_path(PathBuf::from("/elsewhere/a.wav"), IrNormalize::Peak));
    app.load_preset(0);
    assert!(app.status.ends_with(CABINET_STAYS), "{}", app.status);
    app.page = Page::Cabinet;
    app.selected_control = 0;
    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "c.wav");
}

#[test]
fn a_full_cabinet_queue_does_not_skip_an_ir() {
    let dir = TempDir::new("step-full");
    for name in ["a.wav", "b.wav", "c.wav"] {
        write_test_wav(&dir.path().join(name));
    }
    let (mut app, mut audio) = on_page(Page::Cabinet);
    assert!(app.load_ir_path(dir.path().join("a.wav"), IrNormalize::Off));
    // The audio side has not taken "a" yet, and the queue holds one command.
    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "a.wav");
    assert_eq!(app.status, "Cabinet command queue full: try again.");
    assert!(audio.cab_requests.pop().is_some());
    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "b.wav");
}

#[test]
fn arrows_on_the_ir_line_say_why_nothing_changes() {
    let dir = TempDir::new("step-alone");
    let folder = dir.path().join("irs");
    std::fs::create_dir(&folder).expect("folder");
    write_test_wav(&folder.join("a.wav"));
    let (mut app, mut audio) = on_page(Page::Cabinet);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "No IR loaded: press Enter to choose one.");
    assert!(app.load_ir_path(folder.join("a.wav"), IrNormalize::Off));
    assert!(audio.cab_requests.pop().is_some());
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "No other IR in this folder.");
    std::fs::remove_dir_all(&folder).expect("remove");
    press(&mut app, KeyCode::Left);
    assert!(app.status.starts_with("Cannot open "), "{}", app.status);
    assert!(audio.cab_requests.pop().is_none());

    // Once removed, the cabinet has no neighbours any more.
    app.clear_cab();
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "No IR loaded: press Enter to choose one.");
}

#[test]
fn arrows_on_choose_ask_for_the_neighbours_and_go_past_a_bad_model() {
    let dir = TempDir::new("step-model");
    for name in ["a.nam", "b.nam", "c.nam"] {
        std::fs::write(dir.path().join(name), b"{}").expect("model file");
    }
    let (mut app, mut audio) = on_page(Page::Model);
    *lock(&app.engine.desired_model) = None;
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "No model loaded: press Enter to choose one.");
    assert!(audio.commands.pop().is_none());

    let mut asked = || match audio.commands.pop() {
        Some(AudioCommand::LoadModel(path)) => display_name(&path.to_path_buf()),
        _ => panic!("a model request"),
    };
    // The model in force stays "a" all along, as when the others do not load.
    *lock(&app.engine.desired_model) = Some(dir.path().join("a.nam"));
    press(&mut app, KeyCode::Right);
    assert_eq!(asked(), "b.nam");
    assert_eq!(app.status, "Load requested: b");
    press(&mut app, KeyCode::Right);
    assert_eq!(asked(), "c.nam");
    press(&mut app, KeyCode::Right);
    assert_eq!(asked(), "a.nam");
    press(&mut app, KeyCode::Left);
    assert_eq!(asked(), "c.nam");
}

#[test]
fn arrows_on_choose_wait_for_the_end_of_a_load() {
    let dir = TempDir::new("step-model-busy");
    for name in ["a.nam", "b.nam", "c.nam"] {
        std::fs::write(dir.path().join(name), b"{}").expect("model file");
    }
    let (mut app, mut audio) = on_page(Page::Model);
    *lock(&app.engine.desired_model) = Some(dir.path().join("a.nam"));
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "Load requested: b");
    // Not taken by the engine yet.
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "A model is still loading: try again.");
    assert!(audio.commands.pop().is_some());
    app.engine.telemetry.set_model_state(ModelState::Loading);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "A model is still loading: try again.");
    assert!(audio.commands.pop().is_none());
    app.engine.telemetry.set_model_state(ModelState::Active);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "Load requested: c");
    // The cabinet does not wait for the model.
    app.engine.telemetry.set_model_state(ModelState::Loading);
    app.page = Page::Cabinet;
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "No IR loaded: press Enter to choose one.");
}

#[test]
fn arrows_on_choose_say_when_the_model_is_alone() {
    let dir = TempDir::new("step-model-alone");
    let model = dir.path().join("a.nam");
    std::fs::write(&model, b"{}").expect("model file");
    let (mut app, mut audio) = on_page(Page::Model);
    *lock(&app.engine.desired_model) = Some(model);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.status, "No other model in this folder.");
    assert!(audio.commands.pop().is_none());
}

#[test]
fn arrows_start_from_the_model_of_a_preset() {
    let dir = TempDir::new("step-preset");
    let presets = TempDir::new("step-preset-files");
    for name in ["a.nam", "b.nam", "c.nam"] {
        std::fs::write(dir.path().join(name), b"{}").expect("model file");
    }
    let settings = Settings {
        model: Some(dir.path().join("b.nam")),
        ..Settings::default()
    };
    settings
        .save_preset(Some(presets.path()), "p")
        .expect("preset");
    let (mut app, mut audio) = on_page(Page::Model);
    *lock(&app.engine.desired_model) = Some(dir.path().join("a.nam"));
    app.preset_dir = Some(presets.path().to_path_buf());
    app.presets = vec!["p".to_string()];
    app.load_preset(0);
    assert!(audio.commands.pop().is_some());
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "Load requested: c");
}

#[test]
fn value_rows_keep_their_arrows() {
    // DSP: the Quality lock cycles with the arrows.
    let mut app = test_app();
    select_dsp(&mut app, Row::QualityLock);
    let start = app.engine.controls.slim_override();
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    let next = app.engine.controls.slim_override();
    assert_ne!(next, start);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_ne!(app.engine.controls.slim_override(), next);

    // Cabinet row 1: the cabinet toggles with the arrows.
    let mut app = test_app();
    app.page = Page::Cabinet;
    app.selected_control = 1;
    app.cab_path = Some(PathBuf::from("/ir/a.wav"));
    let start = app.engine.controls.cab_enabled();
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_ne!(app.engine.controls.cab_enabled(), start);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.engine.controls.cab_enabled(), start);

    // Cabinet row 2: Normalize goes round with the arrows.
    let mut app = test_app();
    app.page = Page::Cabinet;
    app.selected_control = 2;
    assert_eq!(app.cab_shape.normalize, IrNormalize::Loudness);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.cab_shape.normalize, IrNormalize::LoudnessNamRs);
    assert_eq!(app.status, "IR normalization: LOUDNESS (NAM-RS)");
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert_eq!(app.cab_shape.normalize, IrNormalize::Peak);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.cab_shape.normalize, IrNormalize::Loudness);
}

/// Changing the normalization loads the IR again and leaves the switch alone.
/// If the file is gone, nothing changes: the page must not show a level that
/// does not play.
#[test]
fn normalize_reloads_the_ir_or_stays_as_it_is() {
    let dir = TempDir::new("normalize");
    let wav = dir.path().join("a.wav");
    write_test_wav(&wav);
    let (mut app, mut audio) = on_page(Page::Cabinet);
    assert!(app.load_ir_path(wav.clone(), IrNormalize::Peak));
    assert!(audio.cab_requests.pop().is_some());
    app.engine.controls.set_cab_enabled(false);
    app.selected_control = 2;
    press(&mut app, KeyCode::Enter);
    assert!(audio.cab_requests.pop().is_some());
    assert_eq!(app.cab_shape.normalize, IrNormalize::Loudness);
    assert!(!app.engine.controls.cab_enabled());
    let saved = app.current_settings();
    assert_eq!(saved.ir_normalization(), IrNormalize::Loudness);
    assert!(render_size(&mut app, 120, 40).contains("normalization: LOUDNESS (NAM-TUI)"));

    std::fs::remove_file(&wav).expect("remove");
    press(&mut app, KeyCode::Enter);
    assert!(audio.cab_requests.pop().is_none());
    assert_eq!(app.cab_shape.normalize, IrNormalize::Loudness);
    assert!(
        app.status.starts_with("IR loading: a.wav: "),
        "{}",
        app.status
    );
}

#[test]
fn the_ir_engine_loads_the_ir_again_and_its_latency_shows() {
    let dir = TempDir::new("ir-engine");
    let wav = dir.path().join("a.wav");
    write_test_wav(&wav);
    let (mut app, mut audio) = on_page(Page::Cabinet);
    assert!(app.load_ir_path(wav, IrNormalize::Off));
    assert!(audio.cab_requests.pop().is_some());
    let alone = app.cab_latency;
    let row = |row| pages::cabinet::ROWS.iter().position(|r| *r == row);
    app.selected_control = row(pages::cabinet::Row::Engine).expect("the line");
    // Backwards, from the first to the last.
    press(&mut app, KeyCode::Left);
    assert!(audio.cab_requests.pop().is_some());
    assert_eq!(app.cab_shape.engine, IrEngine::Blocks256);
    assert_eq!(app.cab_latency, alone + 256);
    assert_eq!(
        app.current_settings().ir_engine,
        Some(crate::settings::SavedIrEngine::Blocks256)
    );
    let screen = render_size(&mut app, 100, 30);
    assert!(screen.contains("BLOCKS OF 256 (NAM-RS)"), "{screen}");
    // On the smallest screen that shows them.
    for line in ["one block later. The larger", "Default: NAM-TUI"] {
        assert!(screen.contains(line), "{screen}");
    }
    press(&mut app, KeyCode::Enter);
    assert!(audio.cab_requests.pop().is_some());
    assert_eq!(
        (app.cab_shape.engine, app.cab_latency),
        (IrEngine::NamTui, alone)
    );
}

#[test]
fn the_cuts_load_the_ir_again_and_are_saved() {
    let dir = TempDir::new("ir-cuts");
    let wav = dir.path().join("a.wav");
    write_test_wav(&wav);
    let (mut app, mut audio) = on_page(Page::Cabinet);
    // Without an IR, they wait for the next one.
    app.selected_control = 3;
    press(&mut app, KeyCode::Right);
    assert_eq!(app.status, "IR low cut: 20 Hz, high cut: OFF");
    assert!(audio.cab_requests.pop().is_none());
    assert!(app.load_ir_path(wav.clone(), app.cab_shape));
    assert!(audio.cab_requests.pop().is_some());
    app.engine.controls.set_cab_enabled(false);
    press(&mut app, KeyCode::Right);
    assert!(audio.cab_requests.pop().is_some());
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    assert!(audio.cab_requests.pop().is_some());
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Left);
    assert!(audio.cab_requests.pop().is_some());
    assert!(!app.engine.controls.cab_enabled());
    let screen = render_size(&mut app, 120, 40);
    assert!(screen.contains("Low cut          31 Hz"), "{screen}");
    assert!(screen.contains("High cut         20000 Hz"), "{screen}");
    let saved = app.current_settings();
    assert_eq!((saved.ir_low_cut_hz, saved.ir_high_cut_hz), (31, 20_000));
    assert_eq!(saved.ir_hash, crate::settings::file_hash(&wav));

    press(&mut app, KeyCode::Enter);
    assert!(audio.cab_requests.pop().is_some());
    assert_eq!(app.cab_shape.cuts, IrCuts::new(31, 0));
    // Already off: nothing to load again.
    press(&mut app, KeyCode::Enter);
    assert!(audio.cab_requests.pop().is_none());
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.cab_shape.cuts, IrCuts::default());
}

/// A key held down goes on while the audio thread crossfades, and the last
/// value is the one that plays.
#[test]
fn the_cuts_do_not_wait_for_the_audio_thread() {
    let dir = TempDir::new("ir-cuts-held");
    let wav = dir.path().join("a.wav");
    write_test_wav(&wav);
    let (mut app, mut audio) = on_page(Page::Cabinet);
    assert!(app.load_ir_path(wav, app.cab_shape));
    app.engine.controls.set_cab_enabled(false);
    app.selected_control = 3;
    for _ in 0..5 {
        press(&mut app, KeyCode::Right);
        app.update();
    }
    assert_eq!(app.cab_shape.cuts, IrCuts::new(60, 0));
    assert_eq!(app.status, "IR low cut: 60 Hz, high cut: OFF");
    assert!(app.cab_reshape_waits);
    assert!(audio.cab_requests.pop().is_some());
    app.update();
    assert!(audio.cab_requests.pop().is_some());
    assert!(!app.cab_reshape_waits);
    assert!(!app.engine.controls.cab_enabled());
    app.update();
    assert!(audio.cab_requests.pop().is_none());

    // Removed meanwhile, it does not come back.
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert!(app.cab_reshape_waits);
    assert!(audio.cab_requests.pop().is_some());
    app.clear_cab();
    assert!(matches!(audio.cab_requests.pop(), Some(CabCommand::Clear)));
    app.update();
    assert!(audio.cab_requests.pop().is_none());
    assert!(app.cab_path.is_none());
}

/// The file can move while it plays: what is saved finds it again.
#[test]
fn the_hash_of_an_ir_is_that_of_the_file_that_was_loaded() {
    let dir = TempDir::new("ir-hash-kept");
    let wav = dir.path().join("a.wav");
    write_test_wav(&wav);
    let hash = crate::settings::file_hash(&wav);
    let mut app = test_app();
    assert!(app.load_ir_path(wav.clone(), IrNormalize::Off));
    std::fs::rename(&wav, dir.path().join("b.wav")).expect("rename");
    assert_eq!(app.current_settings().ir_hash, hash);
    app.cab_requests = split_queues().0.cab_requests;
    app.clear_cab();
    assert_eq!(app.current_settings().ir_hash, None);
}

/// A preset keeps its IR after its folder has moved, and brings its cuts.
#[test]
fn a_preset_finds_its_ir_again_and_brings_its_cuts() {
    let preset_dir = TempDir::new("preset-moved-ir");
    let (mut app, mut audio, ir_dir) = app_with_presets(preset_dir.path());
    let moved = ir_dir.path().join("renamed.wav");
    write_test_wav(&moved);
    Settings {
        ir: Some(PathBuf::from("/nonexistent/cab.wav")),
        ir_hash: crate::settings::file_hash(&moved),
        ir_low_cut_hz: 80,
        ir_high_cut_hz: 6_000,
        cab_enabled: true,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "moved")
    .expect("save preset");
    app.refresh_presets();
    app.load_preset(0);
    assert!(audio.cab_requests.pop().is_some());
    assert_eq!(cab_name(&app), "renamed.wav");
    assert_eq!(app.cab_shape.cuts, IrCuts::new(80, 6_000));
    assert_eq!(
        app.status,
        "Preset loaded: moved (press a to apply the audio settings)"
    );
}

/// The folders of the session count, those of `--models-dir` too; another amp
/// under the same name does not.
#[test]
fn a_preset_finds_its_model_again_by_its_content() {
    let preset_dir = TempDir::new("preset-moved-model");
    let models = TempDir::new("moved-models");
    let moved = models.path().join("amp.nam");
    std::fs::write(&moved, b"mine").expect("model");
    let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.models_dirs = vec![models.path().to_path_buf()];
    Settings {
        model: Some(PathBuf::from("/nonexistent/amp.nam")),
        model_basename: Some("amp.nam".to_string()),
        model_hash: crate::settings::file_hash(&moved),
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "moved")
    .expect("save preset");
    app.refresh_presets();
    app.load_preset(0);
    match audio.commands.pop() {
        Some(AudioCommand::LoadModel(path)) => assert_eq!(path.to_path_buf(), moved),
        _ => panic!("no model asked for"),
    }
    assert_eq!(
        app.engine.last_log(),
        Some(format!(
            "Saved model has moved: /nonexistent/amp.nam is now {}",
            moved.display()
        ))
    );
    assert_eq!(
        app.status,
        "Preset loaded: moved (press a to apply the audio settings)"
    );

    std::fs::write(&moved, b"another amp").expect("model");
    app.load_preset(0);
    assert!(audio.commands.pop().is_none());
    assert_eq!(
        app.status,
        "Preset loaded: moved, without its model: amp.nam not found (press a to apply the audio settings)"
    );
}

/// The engine takes no request while it waits for its card: the cabinet that
/// the preset does not have is off all the same.
#[test]
fn a_preset_without_an_ir_is_heard_without_one_when_the_queue_is_full() {
    let preset_dir = TempDir::new("preset-full-queue");
    let (mut app, _audio, ir_dir) = app_with_presets(preset_dir.path());
    let wav = ir_dir.path().join("cab.wav");
    write_test_wav(&wav);
    assert!(app.load_ir_path(wav, IrNormalize::Off));
    assert!(app.engine.controls.cab_enabled());
    while app.cab_requests.push(CabCommand::Clear).is_ok() {}
    Settings {
        cab_enabled: true,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "bare")
    .expect("save preset");
    app.refresh_presets();
    app.load_preset(0);
    assert!(!app.engine.controls.cab_enabled());
}

#[test]
fn a_model_that_moved_before_the_start_is_noted() {
    let stored = Settings {
        model: Some(PathBuf::from("/nonexistent/amp.nam")),
        ir: Some(PathBuf::from("/nonexistent/cab.wav")),
        ..Settings::default()
    };
    let dir = TempDir::new("moved-model-at-start");
    let wav = dir.path().join("cab.wav");
    write_test_wav(&wav);
    let moved = "/elsewhere/amp.nam";
    for (from_command_line, model, ir, expected) in [
        (
            false,
            moved,
            Some(&wav),
            "Saved model and IR have moved: found amp.nam, cab.wav.",
        ),
        (
            false,
            moved,
            None,
            "Saved IR not found: cab.wav; the setting is kept.",
        ),
        // The one of the command line, then the saved one, in its place.
        (
            true,
            moved,
            Some(&wav),
            "Saved IR has moved: found cab.wav.",
        ),
        (
            false,
            "/nonexistent/amp.nam",
            Some(&wav),
            "Saved IR has moved: found cab.wav.",
        ),
    ] {
        let config = Config {
            model: Some(PathBuf::from(model)),
            initial_ir: ir.cloned(),
            cli_overrides: CliOverrides {
                model: from_command_line,
                ..CliOverrides::default()
            },
            ..Config::default()
        };
        let app = app_with_cli(stored.clone(), config);
        assert_eq!(app.status, expected);
        let line = "Saved model has moved: /nonexistent/amp.nam is now /elsewhere/amp.nam";
        assert_eq!(
            lock(&app.engine.logs)
                .messages()
                .iter()
                .any(|logged| logged == line),
            !from_command_line && model == moved
        );
    }
}

#[test]
fn unreadable_settings_are_announced() {
    let config = Config {
        settings_ignored: Some("settings.json is corrupted".to_string()),
        ..Config::default()
    };
    let mut app = app_with_cli(Settings::default(), config);
    let log = app.engine.last_log().unwrap_or_default();
    assert_eq!(log, "Settings ignored: settings.json is corrupted");
    let screen = render_size(&mut app, 80, 24);
    assert!(screen.contains("Your file is kept (l: log)."), "{screen}");
}

#[test]
fn an_ir_that_moved_before_the_start_is_noted_and_saved_where_it_is() {
    let dir = TempDir::new("moved-at-start");
    let found = dir.path().join("cab.wav");
    write_test_wav(&found);
    let stored = Settings {
        ir: Some(PathBuf::from("/nonexistent/cab.wav")),
        ..Settings::default()
    };
    for from_command_line in [false, true] {
        let config = Config {
            initial_ir: Some(found.clone()),
            cli_overrides: CliOverrides {
                ir: from_command_line,
                ..CliOverrides::default()
            },
            ..Config::default()
        };
        let mut app = app_with_cli(stored.clone(), config);
        let log = app.engine.last_log().unwrap_or_default();
        assert_eq!(
            log.starts_with("Saved IR has moved: /nonexistent/cab.wav is now "),
            !from_command_line,
            "{log}"
        );
        assert_eq!(
            app.status == "Saved IR has moved: found cab.wav.",
            !from_command_line,
            "{}",
            app.status
        );
        if !from_command_line {
            let saved = app.current_settings();
            assert_eq!(
                saved.ir.as_deref().and_then(Path::file_name),
                found.file_name()
            );
            assert_ne!(saved.ir, stored.ir);
        }
    }
}

#[test]
fn arrows_step_hardening_both_ways() {
    let mut app = test_app();
    for _ in 0..3 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::Audio);
    app.selected_control = audio_line(audio::Row::RealTime);
    let real_time = app.no_rt;
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.no_rt, !real_time);
    assert!(app.audio_dirty);
    app.selected_control = audio_line(audio::Row::Hardening);
    for (key, hardening) in [
        (KeyCode::Right, Hardening::On),
        (KeyCode::Right, Hardening::Off),
        (KeyCode::Right, Hardening::Auto),
        (KeyCode::Left, Hardening::Off),
        (KeyCode::Left, Hardening::On),
    ] {
        app.audio_dirty = false;
        app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        assert_eq!(app.rt_hardening, hardening);
        assert!(app.audio_dirty);
        let status = format!("Hardening: {} (press a to apply)", hardening.label());
        assert_eq!(app.status, status);
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let pending = lock(&app.engine.pending_config).take();
    assert_eq!(pending.expect("pending").rt_hardening, Hardening::On);
}

/// `AUTO` says what it does on this machine, and CPU sleep follows.
#[test]
fn automatic_hardening_names_the_core_or_the_reason() {
    let mut app = test_app();
    app.page = Page::Audio;
    app.rt_hardening = Hardening::Auto;
    app.auto_core = None;
    app.selected_control = audio_line(audio::Row::Hardening);
    let text = render_size(&mut app, 80, 24);
    assert!(text.contains("AUTO (off: no isolated CPU)"), "{text}");
    app.selected_control = audio_line(audio::Row::CpuSleep);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.status, "CPU sleep: turn Hardening on first.");

    app.auto_core = Some(6);
    let text = render_size(&mut app, 120, 40);
    assert!(
        text.contains("Hardening        AUTO (on: CPU 6) "),
        "{text}"
    );
    assert!(text.contains("CPU sleep        LIGHT "), "{text}");

    // The core that the session really got.
    let telemetry = &app.engine.telemetry;
    telemetry.rt_cpu.store(4, Ordering::Relaxed);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("AUTO (on: CPU 6) "), "{text}");
    let telemetry = &app.engine.telemetry;
    telemetry.rt_hardening.store(true, Ordering::Relaxed);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("AUTO (on: CPU 4) "), "{text}");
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

/// What the session runs with: each switch away from its default.
fn running_switches() -> crate::shared::EngineConfig {
    crate::shared::EngineConfig {
        device: "hw:2,0".to_string(),
        period: 256,
        buffer: 512,
        rate: 48_000,
        input_channel: 1,
        rt_priority: 70,
        no_rt: true,
        rt_hardening: Hardening::On,
        cpu_sleep: CpuSleep::Deep,
        transfer: Transfer::Mmap,
        rt_cpu: None,
        initial_model: None,
    }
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
    *lock(&app.engine.active_config) = Some(running_switches());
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
    assert!(app.no_rt);
    assert_eq!(app.rt_hardening, Hardening::On);
    assert_eq!(app.cpu_sleep, CpuSleep::Deep);
    assert_eq!(app.transfer, Transfer::Mmap);
    assert!(!app.audio_dirty);
}

// Emptying `draw_preset_name` keeps `preset_open` true but
// draws nothing.  A test that polls the screen until "Preset name" shows up
// would then wait for ever, so cargo-mutants reports TIMEOUT instead of a
// failed assertion; the single-draw text check below catches the mutant at
// once, which is why no polling loop is used here.
#[test]
fn presets_page_opens_the_save_popup() {
    let mut app = test_app();
    for _ in 0..5 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::Presets);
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
    select_dsp(&mut app, Row::AdaptiveQuality);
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
    select_dsp(&mut app, Row::Oversampling);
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
    let mut app = App::new(
        engine,
        ui,
        Config {
            ir_dirs: isolated_ir_dirs(),
            ..Config::default()
        },
        vec![root.clone()],
        None,
        Settings::default(),
    );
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
    let mut app = App::new(
        engine,
        ui,
        Config {
            ir_dirs: isolated_ir_dirs(),
            ..Config::default()
        },
        vec![root.clone()],
        None,
        Settings::default(),
    );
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
fn system_page_with_no_rt_marks_disabled_checks_informational() {
    let mut app = test_app();
    app.config.no_rt = true;
    let report = app.real_system_report();
    let mlockall = report
        .checks
        .iter()
        .find(|check| check.id == "rt.mlockall")
        .expect("mlockall check");
    assert_eq!(mlockall.status, Status::Info);
    assert_eq!(mlockall.value, "off (--no-rt)");
    assert_eq!(mlockall.recommendation_id, None);
    let scheduler = report
        .checks
        .iter()
        .find(|check| check.id == "rt.scheduler")
        .expect("scheduler check");
    assert_eq!(scheduler.status, Status::Info);
    assert_eq!(scheduler.value, "SCHED_OTHER (--no-rt)");
    assert_eq!(scheduler.recommendation_id, None);
}

#[test]
fn system_page_is_reached_with_tab_and_collects() {
    let mut app = test_app();
    app.set_system_collector(|| kernel_report(&["kernel.release"]));
    for _ in 0..PAGE_COUNT - 1 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::System);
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
    assert_eq!(app.page, Page::System);
}

#[test]
fn system_collects_on_open_and_on_r() {
    let (mut app, calls, _) = counting_app();
    for _ in 0..PAGE_COUNT - 1 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::System);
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
    assert_eq!(app.page, Page::Amp);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE));
    assert_eq!(app.page, Page::System);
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

fn app_with_presets(preset_dir: &Path) -> (App, AudioQueues, TempDir) {
    let ir_dir = TempDir::new("ir");
    let engine = Arc::new(EngineShared::new());
    engine.telemetry.set_engine_state(EngineState::Running);
    let (ui, audio, _) = split_queues();
    let config = Config {
        ir_dirs: vec![ir_dir.path().to_path_buf()],
        ..Config::default()
    };
    let app = App::new(
        engine,
        ui,
        config,
        Vec::new(),
        Some(preset_dir.to_path_buf()),
        Settings::default(),
    );
    (app, audio, ir_dir)
}

#[test]
fn load_preset_applies_every_field() {
    let preset_dir = TempDir::new("a1-preset");
    Settings {
        period: 256,
        buffer: 1024,
        input_channel: 3,
        rt_priority: 80,
        no_rt: true,
        hardening: Some(Hardening::On),
        device: "hw:9,0".to_string(),
        input_db: -3.5,
        gate_enabled: true,
        gate_threshold_db: -45.0,
        model: None,
        ir: None,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "test")
    .expect("save preset");

    let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
    assert_eq!(app.presets, vec!["test".to_string()]);
    app.load_preset(0);

    assert_eq!(app.period, 256);
    assert_eq!(app.buffer, 1024);
    assert_eq!(app.periods, 4);
    assert_eq!(app.input_channel, 3);
    assert_eq!(app.rt_priority, 80);
    assert!(app.no_rt);
    assert_eq!(app.rt_hardening, Hardening::On);
    assert_eq!(app.device, "hw:9,0");
    assert!(app.audio_dirty);
    assert_eq!(app.engine.controls.input_db(), -3.5);
    assert!(app.engine.controls.gate_enabled());
    assert_eq!(app.engine.controls.gate_threshold_db(), -45.0);
    assert_eq!(
        app.status,
        "Preset loaded: test (press a to apply the audio settings)"
    );
    assert!(matches!(audio.cab_requests.pop(), Some(CabCommand::Clear)));
    assert!(audio.commands.pop().is_none());
}

#[test]
fn a_preset_from_before_these_options_keeps_the_current_ones() {
    let dir = TempDir::new("preset-options");
    let wav = dir.path().join("a.wav");
    write_test_wav(&wav);
    let newer = Settings {
        ir: Some(wav.clone()),
        ..Settings::default()
    };
    let older = Settings {
        hardening: None,
        cpu_sleep: None,
        transfer: None,
        ir: Some(wav.clone()),
        ir_engine: None,
        quality_live: None,
        warm_up: None,
        ..Settings::default()
    };
    for (name, settings) in [("a-newer", newer), ("b-older", older)] {
        settings
            .save_preset(Some(dir.path()), name)
            .expect("save preset");
    }
    let (mut app, mut audio, _ir_dir) = app_with_presets(dir.path());
    app.transfer = Transfer::Mmap;
    app.cpu_sleep = CpuSleep::Deep;
    app.rt_hardening = Hardening::On;
    app.cab_shape.engine = IrEngine::Direct;
    app.engine.controls.set_quality_live(true);
    app.engine.controls.set_warm_up(false);
    let ways = |app: &App| {
        let controls = &app.engine.controls;
        let engine = app.cab_shape.engine;
        (engine, controls.quality_live(), controls.warm_up())
    };
    app.load_preset(1);
    assert_eq!(app.cab_path.as_deref(), Some(wav.as_path()));
    assert_eq!(ways(&app), (IrEngine::Direct, true, false));
    assert!(audio.cab_requests.pop().is_some());
    assert_eq!(app.rt_hardening, Hardening::On);
    assert_eq!(app.transfer, Transfer::Mmap);
    assert_eq!(app.cpu_sleep, CpuSleep::Deep);
    app.load_preset(0);
    assert_eq!(ways(&app), (IrEngine::NamTui, false, true));
    assert_eq!(app.rt_hardening, Hardening::Auto);
    assert_eq!(app.transfer, Transfer::Rw);
    assert_eq!(app.cpu_sleep, CpuSleep::Light);
}

#[test]
fn transfer_changes_with_the_arrows_and_enter_and_waits_for_a() {
    let mut app = test_app();
    app.page = Page::Audio;
    app.selected_control = audio_line(audio::Row::Transfer);
    for (key, transfer) in [
        (KeyCode::Right, Transfer::Mmap),
        (KeyCode::Left, Transfer::Rw),
        (KeyCode::Enter, Transfer::Mmap),
    ] {
        app.audio_dirty = false;
        app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        assert_eq!(app.transfer, transfer);
        assert!(app.audio_dirty);
        let status = format!("Transfer: {} (press a to apply)", transfer.label());
        assert_eq!(app.status, status);
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let pending = lock(&app.engine.pending_config).take();
    assert_eq!(pending.expect("pending").transfer, Transfer::Mmap);
    assert_eq!(app.current_settings().transfer, Some(Transfer::Mmap));
}

#[test]
fn cpu_sleep_steps_both_ways_and_needs_hardening() {
    let mut app = test_app();
    app.page = Page::Audio;
    app.selected_control = audio_line(audio::Row::CpuSleep);
    app.rt_hardening = Hardening::Off;
    app.audio_dirty = false;
    let text = render_size(&mut app, 120, 40);
    assert!(
        text.contains("CPU sleep        (needs Hardening)"),
        "{text}"
    );
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.cpu_sleep, CpuSleep::Light);
    assert_eq!(app.status, "CPU sleep: turn Hardening on first.");
    assert!(!app.audio_dirty);

    app.rt_hardening = Hardening::On;
    for (key, sleep) in [
        (KeyCode::Right, CpuSleep::Deep),
        (KeyCode::Right, CpuSleep::None),
        (KeyCode::Left, CpuSleep::Deep),
        (KeyCode::Left, CpuSleep::Light),
        (KeyCode::Enter, CpuSleep::Deep),
    ] {
        app.audio_dirty = false;
        app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        assert_eq!(app.cpu_sleep, sleep);
        assert!(app.audio_dirty);
        let status = format!("CPU sleep: {} (press a to apply)", sleep.label());
        assert_eq!(app.status, status);
    }
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("CPU sleep        DEEP "), "{text}");
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    let pending = lock(&app.engine.pending_config).take();
    assert_eq!(pending.expect("pending").cpu_sleep, CpuSleep::Deep);
    assert_eq!(app.current_settings().cpu_sleep, Some(CpuSleep::Deep));
}

#[test]
fn a_command_line_cpu_sleep_or_transfer_is_saved_only_once_changed() {
    let config = Config {
        cpu_sleep: CpuSleep::None,
        transfer: Transfer::Mmap,
        cli_overrides: CliOverrides {
            cpu_sleep: true,
            transfer: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(Settings::default(), config);
    assert_eq!(app.transfer, Transfer::Mmap);
    assert_eq!(app.cpu_sleep, CpuSleep::None);
    let saved = app.current_settings();
    assert_eq!(saved.transfer, Some(Transfer::Rw));
    assert_eq!(saved.cpu_sleep, Some(CpuSleep::Light));
    // Another value, then the same as on the command line: a choice now.
    for (transfer, sleep) in [
        (Transfer::Rw, CpuSleep::Deep),
        (Transfer::Mmap, CpuSleep::None),
    ] {
        app.transfer = transfer;
        app.cpu_sleep = sleep;
        app.audio_dirty = true;
        app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let saved = app.current_settings();
        assert_eq!(saved.transfer, Some(transfer));
        assert_eq!(saved.cpu_sleep, Some(sleep));
    }
}

#[test]
fn the_audio_page_says_which_transfer_each_stream_got() {
    let mut app = screen_app("audio");
    for (capture, playback, text) in [
        (false, false, "RW"),
        (true, true, "MMAP"),
        (true, false, "MMAP in, RW out"),
        (false, true, "RW in, MMAP out"),
    ] {
        let telemetry = &app.engine.telemetry;
        telemetry.capture_mmap.store(capture, Ordering::Relaxed);
        telemetry.playback_mmap.store(playback, Ordering::Relaxed);
        let screen = render_size(&mut app, 120, 40);
        assert!(screen.contains(&format!("ch0  •  {text} ")), "{screen}");
    }
}

#[test]
fn load_preset_computes_periods_from_the_preset() {
    let preset_dir = TempDir::new("a2-preset");
    Settings {
        period: 128,
        buffer: 384,
        model: None,
        ir: None,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "ratio")
    .expect("save preset");

    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.load_preset(0);

    assert_eq!(app.period, 128);
    assert_eq!(app.buffer, 384);
    assert_eq!(app.periods, 3);
}

#[test]
fn load_preset_queues_the_model_and_clears_the_cab() {
    let preset_dir = TempDir::new("a3-preset");
    let model_dir = TempDir::new("a3-model");
    let model = model_dir.path().join("amp.nam");
    std::fs::write(&model, b"x").expect("model");

    Settings {
        model: Some(model),
        model_basename: None,
        ir: None,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "model")
    .expect("save preset");

    let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.load_preset(0);

    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::LoadModel(_))
    ));
    assert!(matches!(audio.cab_requests.pop(), Some(CabCommand::Clear)));
}

#[test]
fn load_preset_with_a_missing_ir_says_so() {
    let preset_dir = TempDir::new("a4-preset-ir-missing");
    let ir_dir = TempDir::new("a4-ir-missing");
    let missing = ir_dir.path().join("missing.wav");
    Settings {
        ir: Some(missing),
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "broken")
    .expect("save preset");

    let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.load_preset(0);

    assert_eq!(
        app.status,
        "Preset loaded: broken, without its IR: IR loading: missing.wav: No such file or directory (os error 2) (press a to apply the audio settings)"
    );
    assert!(matches!(audio.cab_requests.pop(), Some(CabCommand::Clear)));
}

#[test]
fn load_preset_keeps_the_cabinet_on_or_off_as_saved() {
    let ir_dir = TempDir::new("preset-cab-state-ir");
    let wav = ir_dir.path().join("cab.wav");
    write_test_wav(&wav);
    for saved in [false, true] {
        let preset_dir = TempDir::new("preset-cab-state");
        Settings {
            ir: Some(wav.clone()),
            cab_enabled: saved,
            ..Settings::default()
        }
        .save_preset(Some(preset_dir.path()), "cab")
        .expect("save preset");

        let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
        app.engine.controls.set_cab_enabled(!saved);
        app.load_preset(0);

        assert!(matches!(
            audio.cab_requests.pop(),
            Some(CabCommand::Set { .. })
        ));
        assert_eq!(app.engine.controls.cab_enabled(), saved);
    }
}

/// Loads a preset over a session that plays `cab.wav`, and returns the
/// application and what the cabinet received.
fn preset_over_a_cabinet(preset: Settings, cab_on: bool) -> (App, Option<CabCommand>, TempDir) {
    let ir_dir = TempDir::new("preset-previous-ir");
    let wav = ir_dir.path().join("cab.wav");
    write_test_wav(&wav);
    let preset_dir = TempDir::new("preset-over-cabinet");
    preset
        .save_preset(Some(preset_dir.path()), "p")
        .expect("save preset");
    let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
    assert!(app.load_ir_path(wav, IrNormalize::Off));
    assert!(audio.cab_requests.pop().is_some());
    app.engine.controls.set_cab_enabled(cab_on);
    app.load_preset(0);
    let command = audio.cab_requests.pop();
    (app, command, ir_dir)
}

const CABINET_STAYS: &str = ", the current cabinet stays (press a to apply the audio settings)";

#[test]
fn a_preset_whose_ir_is_missing_keeps_the_cabinet_being_heard() {
    let missing = |cab_enabled| Settings {
        ir: Some(PathBuf::from("/nonexistent/missing.wav")),
        cab_enabled,
        ..Settings::default()
    };
    let (mut app, command, ir_dir) = preset_over_a_cabinet(missing(true), true);
    assert!(command.is_none());
    assert_eq!(cab_name(&app), "cab.wav");
    assert!(app.engine.controls.cab_enabled());
    assert!(
        app.status
            .starts_with("Preset loaded: p, without its IR: IR loading: missing.wav: "),
        "{}",
        app.status
    );
    assert!(app.status.ends_with(CABINET_STAYS), "{}", app.status);
    // The arrows start from the IR being heard, not from the missing one.
    write_test_wav(&ir_dir.path().join("next.wav"));
    app.page = Page::Cabinet;
    app.selected_control = 0;
    press(&mut app, KeyCode::Right);
    assert_eq!(cab_name(&app), "next.wav");

    // Not heard before, or not wanted by the preset: it goes, as saved.
    for (saved_on, was_on) in [(true, false), (false, true), (false, false)] {
        let (app, command, _ir_dir) = preset_over_a_cabinet(missing(saved_on), was_on);
        assert!(matches!(command, Some(CabCommand::Clear)));
        assert!(app.cab_path.is_none());
        assert_eq!(app.engine.controls.cab_enabled(), saved_on);
        assert!(!app.status.contains("stays"), "{}", app.status);
    }
}

#[test]
fn a_preset_whose_model_is_missing_does_not_take_the_cabinet_away() {
    let gone = Settings {
        model: Some(PathBuf::from("/nonexistent/gone.nam")),
        cab_enabled: false,
        ..Settings::default()
    };
    let (app, command, _ir_dir) = preset_over_a_cabinet(gone.clone(), true);
    assert!(command.is_none());
    assert_eq!(cab_name(&app), "cab.wav");
    assert!(app.engine.controls.cab_enabled());
    assert_eq!(
        app.status,
        format!("Preset loaded: p, without its model: gone.nam not found{CABINET_STAYS}")
    );

    // With an IR of its own, the preset changes the cabinet as usual.
    let dir = TempDir::new("preset-own-ir");
    let own = dir.path().join("own.wav");
    write_test_wav(&own);
    let with_ir = Settings {
        ir: Some(own),
        cab_enabled: true,
        ..gone.clone()
    };
    let (app, command, _ir_dir) = preset_over_a_cabinet(with_ir, true);
    assert!(matches!(command, Some(CabCommand::Set { .. })));
    assert_eq!(cab_name(&app), "own.wav");

    // Without a cabinet being heard, there is nothing to keep.
    let (app, command, _ir_dir) = preset_over_a_cabinet(gone, false);
    assert!(matches!(command, Some(CabCommand::Clear)));
    assert!(!app.status.contains("stays"), "{}", app.status);
}

#[test]
fn a_preset_without_an_ir_removes_the_cabinet_and_applies_its_switch() {
    let (app, command, _ir_dir) = preset_over_a_cabinet(
        Settings {
            cab_enabled: false,
            ..Settings::default()
        },
        true,
    );
    assert!(matches!(command, Some(CabCommand::Clear)));
    assert!(app.cab_path.is_none());
    assert!(!app.engine.controls.cab_enabled());
}

#[test]
fn load_preset_with_a_valid_ir_keeps_the_loaded_status() {
    let preset_dir = TempDir::new("a4-preset-ir-valid");
    let ir_dir = TempDir::new("a4-ir-valid");
    let wav = ir_dir.path().join("cab.wav");
    write_test_wav(&wav);
    Settings {
        ir: Some(wav),
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "with-ir")
    .expect("save preset");

    let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.load_preset(0);

    assert_eq!(
        app.status,
        "Preset loaded: with-ir (press a to apply the audio settings)"
    );
    assert!(matches!(
        audio.cab_requests.pop(),
        Some(CabCommand::Set { .. })
    ));
}

#[test]
fn load_preset_with_a_missing_model_says_so() {
    let preset_dir = TempDir::new("preset-missing-model");
    let model_dir = TempDir::new("preset-missing-model-files");
    Settings {
        model: Some(model_dir.path().join("gone.nam")),
        model_basename: Some("gone.nam".to_string()),
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "gone")
    .expect("save preset");

    let (mut app, mut audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.load_preset(0);

    assert_eq!(
        app.status,
        "Preset loaded: gone, without its model: gone.nam not found (press a to apply the audio settings)"
    );
    assert!(audio.commands.pop().is_none());
}

/// An app started from settings whose model and IR are on a drive that is not
/// mounted, with `fallback` playing instead.
fn app_with_missing_files(dir: &Path, fallback: &Path) -> (App, AudioQueues, Settings) {
    let stored = Settings {
        model: Some(dir.join("unmounted/amp.nam")),
        model_basename: Some("amp.nam".to_string()),
        model_hash: Some("0123".to_string()),
        ir: Some(dir.join("unmounted/cab.wav")),
        ir_hash: Some("4567".to_string()),
        cab_enabled: true,
        ..Settings::default()
    };
    let engine = Arc::new(EngineShared::new());
    engine.telemetry.set_engine_state(EngineState::Running);
    *lock(&engine.desired_model) = Some(fallback.to_path_buf());
    stored.apply_to_controls(&engine.controls);
    let (ui, audio, _) = split_queues();
    let mut config = Config {
        models_dirs: vec![dir.join("models")],
        ir_dirs: isolated_ir_dirs(),
        ..Config::default()
    };
    stored.apply_to_config(&mut config);
    let app = App::new(engine, ui, config, Vec::new(), None, stored.clone());
    (app, audio, stored)
}

#[test]
fn a_model_and_an_ir_missing_at_start_are_reported_and_kept() {
    let dir = TempDir::new("missing-at-start");
    let fallback = dir.path().join("other.nam");
    std::fs::write(&fallback, b"x").expect("model");
    let (mut app, _audio, stored) = app_with_missing_files(dir.path(), &fallback);

    assert_eq!(
        app.status,
        "Saved model and IR not found: amp.nam, cab.wav; the settings are kept."
    );
    let saved = app.current_settings();
    assert_eq!(saved.model, stored.model);
    assert_eq!(saved.model_basename, stored.model_basename);
    assert_eq!(saved.model_hash, stored.model_hash);
    assert_eq!(saved.ir, stored.ir);
    assert_eq!(saved.ir_hash, stored.ir_hash);
    assert!(saved.cab_enabled);
}

#[test]
fn a_model_that_is_there_or_replaced_by_the_command_line_is_not_reported() {
    let dir = TempDir::new("not-missing");
    let present = dir.path().join("present.nam");
    std::fs::write(&present, b"x").expect("model");
    let gone = dir.path().join("gone.nam");
    for (saved, from_command_line) in [(&present, false), (&gone, true)] {
        let stored = Settings {
            model: Some(saved.clone()),
            ..Settings::default()
        };
        let engine = Arc::new(EngineShared::new());
        *lock(&engine.desired_model) = Some(present.clone());
        let (ui, _audio, _) = split_queues();
        let config = Config {
            model: Some(present.clone()),
            ir_dirs: isolated_ir_dirs(),
            cli_overrides: CliOverrides {
                model: from_command_line,
                ..CliOverrides::default()
            },
            ..Config::default()
        };
        let app = App::new(engine, ui, config, Vec::new(), None, stored);
        assert!(!app.missing_at_start.model);
        assert!(!app.status.contains("not found"), "{}", app.status);
    }
}

#[test]
fn a_model_chosen_after_a_missing_one_is_saved() {
    let dir = TempDir::new("missing-then-chosen");
    let fallback = dir.path().join("other.nam");
    let chosen = dir.path().join("chosen.nam");
    std::fs::write(&fallback, b"x").expect("model");
    std::fs::write(&chosen, b"y").expect("model");
    let (mut app, _audio, _) = app_with_missing_files(dir.path(), &fallback);
    // The loader accepted another model.
    *lock(&app.engine.desired_model) = Some(chosen.clone());
    assert_eq!(app.current_settings().model, Some(chosen));

    // The one already playing, chosen on purpose.
    let (mut app, _audio, _) = app_with_missing_files(dir.path(), &fallback);
    assert!(app.request_model_load(&fallback, "other"));
    assert_eq!(app.current_settings().model, Some(fallback.clone()));

    // The one already playing, called by a preset.
    let presets = dir.path().join("presets");
    Settings {
        model: Some(fallback.clone()),
        ..Settings::default()
    }
    .save_preset(Some(&presets), "other")
    .expect("save preset");
    let (mut app, _audio, _) = app_with_missing_files(dir.path(), &fallback);
    app.preset_dir = Some(presets);
    app.presets = vec!["other".to_string()];
    app.load_preset(0);
    assert_eq!(app.current_settings().model, Some(fallback));
}

#[test]
fn an_ir_chosen_or_removed_after_a_missing_one_is_saved() {
    let dir = TempDir::new("missing-ir-then-chosen");
    let fallback = dir.path().join("other.nam");
    std::fs::write(&fallback, b"x").expect("model");
    let wav = dir.path().join("new.wav");
    write_test_wav(&wav);
    let (mut app, _audio, _) = app_with_missing_files(dir.path(), &fallback);
    assert!(app.load_ir_path(wav, IrNormalize::Off));
    let saved = app.current_settings().ir.expect("an IR");
    assert!(saved.ends_with("new.wav"));

    let (mut app, _audio, _) = app_with_missing_files(dir.path(), &fallback);
    app.clear_cab();
    assert_eq!(app.current_settings().ir, None);
}

#[test]
fn an_unreadable_ir_at_start_is_kept_in_the_settings() {
    let dir = TempDir::new("unreadable-ir");
    let wav = dir.path().join("broken.wav");
    std::fs::write(&wav, b"not a wav").expect("file");
    let stored = Settings {
        ir: Some(wav.clone()),
        ..Settings::default()
    };
    let (ui, _audio, _) = split_queues();
    let mut config = Config {
        ir_dirs: isolated_ir_dirs(),
        ..Config::default()
    };
    stored.apply_to_config(&mut config);
    let mut app = App::new(
        Arc::new(EngineShared::new()),
        ui,
        config,
        Vec::new(),
        None,
        stored,
    );
    assert_eq!(app.current_settings().ir, Some(wav));
}

#[test]
fn missing_preset_sets_the_not_found_status() {
    let preset_dir = TempDir::new("missing-preset");
    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.presets = vec!["missing".to_string()];
    app.load_preset(0);
    assert_eq!(app.status, "Preset not found: missing");
}

#[test]
fn corrupt_preset_sets_the_preset_status() {
    let preset_dir = TempDir::new("corrupt-preset");
    std::fs::write(preset_dir.path().join("bad.json"), b"not json").expect("bad preset");
    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    assert_eq!(app.presets, vec!["bad".to_string()]);
    app.load_preset(0);
    assert!(app.status.starts_with("Preset: "), "{}", app.status);
    assert!(app.status.contains("is corrupted"), "{}", app.status);
}

// ---------------------------------------------------------------------------
// Full-screen character snapshots
// ---------------------------------------------------------------------------

/// Screens captured as text, with the sizes each one is captured at.  The
/// device selector is now posed by the test (public `DeviceInfo` fields), so
/// it no longer needs real ALSA hardware.
const SNAPSHOTS: &[(&str, &[(u16, u16)])] = &[
    ("amp", &[(120, 40), (80, 24)]),
    ("dsp", &[(120, 40), (80, 24)]),
    ("cabinet", &[(120, 40), (80, 24)]),
    ("audio", &[(120, 40), (80, 24)]),
    ("model", &[(120, 40), (80, 24)]),
    ("model-details", &[(80, 24), (120, 40)]),
    ("model-details-nometa", &[(120, 40)]),
    ("presets", &[(120, 40), (80, 24)]),
    ("system", &[(120, 40), (80, 24)]),
    ("model-selector", &[(120, 40), (80, 24)]),
    ("ir-selector", &[(120, 40), (80, 24)]),
    ("file-browser-model", &[(120, 40), (80, 24)]),
    ("file-browser-ir", &[(80, 24)]),
    ("file-browser-width-threshold", &[(100, 40)]),
    ("file-browser-long-path", &[(80, 24)]),
    ("file-browser-empty", &[(80, 24)]),
    ("file-browser-truncated", &[(80, 24)]),
    ("preset-name", &[(120, 40), (80, 24)]),
    ("help", &[(120, 40), (80, 24)]),
    ("log", &[(120, 40), (80, 24), (60, 18)]),
    ("log-empty", &[(80, 24)]),
    ("log-width-threshold", &[(100, 40)]),
    ("log-height-threshold", &[(120, 28)]),
    // States that the baseline snapshots never rendered.
    ("amp-clip", &[(120, 40)]),
    ("amp-clip-in", &[(80, 24), (120, 40)]),
    ("amp-clip-out", &[(80, 24), (120, 40)]),
    ("amp-peak-boundary", &[(120, 40)]),
    ("footer-model-notice", &[(120, 40)]),
    ("footer-loader-alsa", &[(120, 40)]),
    ("model-selector-long", &[(120, 40)]),
    ("signal-empty-histogram", &[(168, 28)]),
    ("header-zero-period", &[(80, 24)]),
    ("header-rt-zero", &[(120, 40)]),
    // `engine_border_style` chooses the header border colour from the engine state
    // (Red on Error, Yellow on Starting/Recovering, Cyan otherwise).  That is a
    // style-only effect: the text snapshots below render the same characters in
    // every state, so those mutants stay uncovered without a cell-style check.
    ("engine-starting", &[(80, 24)]),
    ("engine-recovering", &[(80, 24)]),
    ("engine-stopped", &[(80, 24)]),
    ("engine-error", &[(80, 24)]),
    ("amp-fatal", &[(120, 40)]),
    ("amp-log", &[(120, 40)]),
    ("amp-notices", &[(120, 40)]),
    ("model-failed-adaptive-reduced", &[(120, 40)]),
    ("model-loading-adaptive-minimal", &[(120, 40)]),
    ("model-none-adaptive-off", &[(120, 40)]),
    ("amp-percentiles", &[(168, 28)]),
    ("amp-percentiles-narrow", &[(120, 40)]),
    // Layout thresholds: one screen on each side of the comparison.
    ("threshold-too-small-width", &[(59, 40)]),
    ("threshold-minimum-width", &[(60, 40)]),
    ("threshold-too-small-height", &[(120, 17)]),
    ("threshold-minimum-height", &[(120, 18)]),
    ("threshold-compact-width", &[(99, 40)]),
    ("threshold-wide-width", &[(100, 40)]),
    ("threshold-compact-height", &[(120, 27)]),
    ("threshold-wide-height", &[(120, 28)]),
    ("threshold-narrow", &[(77, 24)]),
    ("threshold-not-narrow", &[(78, 24)]),
    ("threshold-page-info", &[(80, 25)]),
    ("help-width-threshold", &[(100, 40)]),
    ("help-height-threshold", &[(120, 28)]),
    ("model-selector-width-threshold", &[(100, 40)]),
    ("ir-selector-width-threshold", &[(100, 40)]),
    ("device-selector-compact", &[(99, 40)]),
    ("device-selector-wide", &[(100, 40)]),
];

/// Fixed system report so the System page never reads /proc, /sys or ALSA.
/// The statuses come from the real rules applied to the test values.
fn snapshot_system_report() -> SystemReport {
    use crate::system::rules::{self, GovernorInput, PreemptInput};

    let check = |id: &'static str, section: &'static str, status: Status, value: &str| {
        SystemCheck::new(
            id,
            section,
            status,
            value,
            "test",
            Permission::User,
            Scope::Both,
        )
    };
    let release = rules::kernel_release("6.8.0-31-generic");
    let preempt = rules::kernel_preempt(&PreemptInput {
        current: Some("voluntary".to_string()),
        ..PreemptInput::default()
    });
    let clocksource = rules::kernel_clocksource(Some("tsc"));
    let governor = rules::cpu_governor(&GovernorInput {
        driver: Some("acpi-cpufreq".to_string()),
        governor: Some("powersave".to_string()),
        epp: Some("performance".to_string()),
        cpu: Some(2),
    });
    let threadirqs = rules::cmdline_threadirqs(false, false);
    let rtprio = rules::rt_rtprio(Some(70), 70);
    // The test card's holder status cannot be read; the collector's read
    // failure rule gives its status and permission.
    let (holder_status, holder_permission) =
        crate::system::collect::read_failure(std::io::ErrorKind::NotFound);
    SystemReport::new(vec![
        check(
            "kernel.release",
            "kernel",
            release.status,
            "6.8.0-31-generic",
        ),
        check(
            "kernel.preempt",
            "kernel",
            preempt.status,
            "PREEMPT voluntary",
        ),
        check("kernel.clocksource", "kernel", clocksource.status, "tsc"),
        check(
            "cpu.governor",
            "cpu",
            governor.status,
            "powersave (epp performance)",
        ),
        check(
            "cmdline.threadirqs",
            "kernel",
            threadirqs.status,
            "not enabled",
        ),
        check("rt.rtprio", "rt", rtprio.status, "70 (SCHED_FIFO)"),
        SystemCheck::new(
            "sound.holder",
            "sound",
            holder_status,
            "hw:CARD=U192k,DEV=0",
            "test",
            holder_permission,
            Scope::Both,
        ),
    ])
}

/// Deterministic App state shared by every snapshot: fixed telemetry, fixed
/// device/model/IR/preset names and a fixed DSP-load history.
fn wavenet_facts() -> crate::nam::model::ModelFacts {
    use neural_amp_modeler_rs::prelude::{load_and_build_model, LoadOptions, SystemSnapshot};

    static FACTS: OnceLock<crate::nam::model::ModelFacts> = OnceLock::new();
    *FACTS.get_or_init(|| {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models/wavenet_small.nam");
        let system = SystemSnapshot::capture();
        let pair = load_and_build_model(&path, &system, false, LoadOptions::default())
            .expect("wavenet_small fixture");
        let breakpoints = pair
            .model_l
            .as_ref()
            .map(|model| model.slimmable_breakpoints().len())
            .unwrap_or(0);
        build_model_facts(&pair, &path, breakpoints)
    })
}

fn publish_wavenet_facts(app: &App) {
    publish_facts(&app.engine.telemetry, &wavenet_facts());
}

fn fixture_facts(name: &str) -> (crate::nam::model::ModelFacts, f32, f32, String, String, u32) {
    use neural_amp_modeler_rs::prelude::{load_and_build_model, LoadOptions, SystemSnapshot};

    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/models")
        .join(name);
    let system = SystemSnapshot::capture();
    let pair = load_and_build_model(&path, &system, false, LoadOptions::default())
        .unwrap_or_else(|error| panic!("{name}: {error:#}"));
    let breakpoints = pair
        .model_l
        .as_ref()
        .map(|model| model.slimmable_breakpoints().len())
        .unwrap_or(0);
    let facts = build_model_facts(&pair, &path, breakpoints);
    (
        facts,
        pair.input_mult_adj,
        pair.output_mult_adj,
        pair.architecture.clone(),
        pair.topology.clone(),
        pair.sample_rate,
    )
}

fn publish_fixture_facts(app: &App, name: &str) {
    let (facts, ..) = fixture_facts(name);
    publish_facts(&app.engine.telemetry, &facts);
}

fn snapshot_app() -> App {
    let engine = Arc::new(EngineShared::new());
    engine.telemetry.set_engine_state(EngineState::Running);
    let config = Config {
        ir_dirs: vec![PathBuf::from("/snapshot/ir")],
        ..Config::default()
    };
    let (ui, _audio, _loader) = split_queues();
    let mut app = App::new(engine, ui, config, Vec::new(), None, Settings::default());
    app.version = "0.0.0-test".to_string();
    app.codename = "Snapshot".to_string();
    app.set_system_collector(snapshot_system_report);
    app.status = "Ready.".to_string();

    {
        let telemetry = &app.engine.telemetry;
        telemetry.sample_rate.store(48_000, Ordering::Relaxed);
        telemetry.period_frames.store(128, Ordering::Relaxed);
        telemetry.buffer_frames.store(256, Ordering::Relaxed);
        telemetry.periods.store(2, Ordering::Relaxed);
        telemetry
            .capture_period_frames
            .store(128, Ordering::Relaxed);
        telemetry
            .playback_period_frames
            .store(128, Ordering::Relaxed);
        telemetry
            .capture_buffer_frames
            .store(256, Ordering::Relaxed);
        telemetry
            .playback_buffer_frames
            .store(256, Ordering::Relaxed);
        telemetry.capture_channels.store(2, Ordering::Relaxed);
        telemetry.playback_channels.store(2, Ordering::Relaxed);
        telemetry.input_channel.store(0, Ordering::Relaxed);
        telemetry.capture_format.store(2, Ordering::Relaxed);
        telemetry.playback_format.store(2, Ordering::Relaxed);
        telemetry.linked.store(true, Ordering::Relaxed);
        telemetry.loader_alive.store(true, Ordering::Relaxed);
        telemetry.quality_supported.store(true, Ordering::Relaxed);
        telemetry
            .applied_quality
            .store(f32::to_bits(1.0), Ordering::Relaxed);
        telemetry
            .effective_quality
            .store(f32::to_bits(0.85), Ordering::Relaxed);
        telemetry
            .quality_ceiling
            .store(f32::to_bits(1.0), Ordering::Relaxed);
        telemetry.adaptive_state.store(0, Ordering::Relaxed);
        telemetry
            .rt_policy
            .store(libc::SCHED_FIFO as u8, Ordering::Relaxed);
        telemetry.rt_priority.store(70, Ordering::Relaxed);
        telemetry.rt_cpu.store(2, Ordering::Relaxed);
        telemetry.rt_tid.store(4242, Ordering::Relaxed);
        telemetry.rt_sched_err.store(0, Ordering::Relaxed);
        telemetry.rt_affinity_err.store(0, Ordering::Relaxed);
        telemetry.rt_isolated.store(true, Ordering::Relaxed);
        telemetry.mlock.store(true, Ordering::Relaxed);
        telemetry.model_loads.store(4, Ordering::Relaxed);
        telemetry.model_failures.store(0, Ordering::Relaxed);
        telemetry.model_sample_rate.store(48_000, Ordering::Relaxed);
        telemetry.set_model_cost_ns(120.0);
        telemetry.set_oversample(2, 64);
        telemetry.set_cab(true, 64);
        telemetry
            .estimated_latency_us
            .store(12_000, Ordering::Relaxed);
        telemetry.set_levels(0.42, 0, 0.37, 0);
        telemetry.capture_xruns.store(0, Ordering::Relaxed);
        telemetry.playback_xruns.store(0, Ordering::Relaxed);
        telemetry.audio_allocations.store(0, Ordering::Relaxed);
        telemetry.audio_deallocations.store(0, Ordering::Relaxed);
        telemetry.ftz_restores.store(0, Ordering::Relaxed);
        telemetry.retired_leaks.store(0, Ordering::Relaxed);
        telemetry.set_model_state(ModelState::Active);
        telemetry.model_path.write(b"/models/wavenet_small.nam");
        telemetry.model_arch.write(b"WaveNet");
        telemetry.model_topology.write(b"A1 small");
        telemetry.model_profile.write(b"specialized");
        telemetry.model_message.write(b"wavenet_small loaded");
        telemetry.rt_reason.write(b"isolated core");
        telemetry.rt_housekeeping.write(b"0-1");
        telemetry.blocks.store(1000, Ordering::Relaxed);
        telemetry
            .process_total_ns
            .store(2_000_000_000, Ordering::Relaxed);
    }
    publish_wavenet_facts(&app);
    app.load_meter.update(1000, 2_000_000_000, 128, 48_000);
    app.engine.telemetry.blocks.store(1001, Ordering::Relaxed);
    app.engine
        .telemetry
        .process_total_ns
        .store(2_000_266_000, Ordering::Relaxed);

    app.device = "hw:CARD=U192k,DEV=0".to_string();
    app.cab_path = Some(PathBuf::from("/irs/cab-4x12.wav"));
    app.cab_latency = 64;
    app.cab_shape.normalize = IrNormalize::Peak;
    app.preset_dir = Some(PathBuf::from("/presets"));
    app.presets = vec!["clean".to_string(), "crunch".to_string()];
    app.dsp_history = (0..60u64).map(|index| (index % 10) * 10).collect();

    let controls = &app.engine.controls;
    controls.set_input_db(-6.0);
    controls.set_output_db(3.0);
    controls.set_quality(1.0);
    controls.set_bypass(false);
    controls.set_gate(&GateSettings {
        enabled: true,
        kind: GateKind::NamTui,
        threshold_db: -40.0,
        ..GateSettings::default()
    });
    app.engine.telemetry.set_gate_state(GateState::Open);
    controls.set_activation_fast(false);
    controls.set_oversample(2);
    controls.set_adaptive_mode(AdaptiveComputeMode::Conservative);
    controls.set_slim_override(SlimOverride::Auto);
    controls.set_cab_enabled(true);

    app
}

/// Builds a fresh App for one screen so no render state leaks between sizes.
fn fill_model_selector(app: &mut App) {
    let dir = TempDir::new("ui-snapshot-models");
    for name in ["amp.nam", "bass.nam", "clean.namb"] {
        std::fs::write(dir.path().join(name), b"model").expect("model fixture");
    }
    let metadata = std::fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models/metadata_full.nam"),
    )
    .expect("metadata fixture");
    std::fs::write(dir.path().join("amp.nam"), metadata).expect("selected model fixture");
    app.models_dirs = vec![dir.path().to_path_buf()];
    app.reload_models(false);
    app.open_selector();
    app.model_selector_guard = Some(dir);
}

fn fill_ir_selector(app: &mut App) {
    app.page = Page::Cabinet;
    app.ir_dirs = vec![PathBuf::from("/irs")];
    app.ir_files = vec![
        PathBuf::from("/irs/cab-4x12.wav"),
        PathBuf::from("/irs/cab-1x12.wav"),
    ];
    app.selected_ir = 0;
    app.ir_open = true;
}

fn fill_long_model_selector(app: &mut App) {
    let dir = TempDir::new("ui-long-model-list");
    for index in 0..30 {
        std::fs::write(dir.path().join(format!("model-{index:02}.nam")), b"model")
            .expect("model fixture");
    }
    app.models_dirs = vec![dir.path().to_path_buf()];
    app.reload_models(false);
    app.open_selector();
    app.selected_model = app.filtered.len() - 1;
}

fn fill_device_selector(app: &mut App) {
    let mut named = test_device(4, "Test card A");
    named.card_id = "U192k".to_string();
    app.devices = vec![named, test_device(1, "Test card B")];
    app.selected_device = 0;
    app.device_open = true;
}

fn browser_entry(path: &str, kind: BrowserEntryKind) -> BrowserEntry {
    BrowserEntry {
        path: PathBuf::from(path),
        kind,
    }
}

fn fill_file_browser_model(app: &mut App) {
    app.file_browser = Some(FileBrowser {
        kind: BrowserKind::Model,
        dir: PathBuf::from("/home/user/captures"),
        entries: vec![
            browser_entry("/home/user", BrowserEntryKind::Parent),
            browser_entry("/home/user/captures/Fender", BrowserEntryKind::Directory),
            browser_entry("/home/user/captures/Marshall", BrowserEntryKind::Directory),
            browser_entry(
                "/home/user/captures/Plexi crunch.nam",
                BrowserEntryKind::File,
            ),
            browser_entry("/home/user/captures/Twin clean.nam", BrowserEntryKind::File),
        ],
        selected: 3,
        show_hidden: false,
        truncated: false,
    });
}

fn fill_file_browser_ir(app: &mut App) {
    app.file_browser = Some(FileBrowser {
        kind: BrowserKind::Ir,
        dir: PathBuf::from("/home/user/captures"),
        entries: vec![
            browser_entry("/home/user", BrowserEntryKind::Parent),
            browser_entry("/home/user/captures/Cabinets", BrowserEntryKind::Directory),
            browser_entry("/home/user/captures/4x12.wav", BrowserEntryKind::File),
        ],
        selected: 2,
        show_hidden: false,
        truncated: false,
    });
}

fn fill_file_browser_long_path(app: &mut App) {
    app.file_browser = Some(FileBrowser {
        kind: BrowserKind::Model,
        dir: PathBuf::from(
            "/home/user/recordings/studio/session-2026/very-long-folder-name/another-long-folder/captures",
        ),
        entries: vec![
            browser_entry(
                "/home/user/recordings/studio/session-2026/very-long-folder-name/another-long-folder",
                BrowserEntryKind::Parent,
            ),
            browser_entry(
                "/home/user/recordings/studio/session-2026/very-long-folder-name/another-long-folder/captures/Plexi crunch.nam",
                BrowserEntryKind::File,
            ),
        ],
        selected: 1,
        show_hidden: false,
        truncated: false,
    });
}

fn fill_file_browser_empty(app: &mut App) {
    app.file_browser = Some(FileBrowser {
        kind: BrowserKind::Ir,
        dir: PathBuf::from("/home/user/captures"),
        entries: vec![browser_entry("/home/user", BrowserEntryKind::Parent)],
        selected: 0,
        show_hidden: false,
        truncated: false,
    });
}

fn fill_file_browser_truncated(app: &mut App) {
    app.file_browser = Some(FileBrowser {
        kind: BrowserKind::Model,
        dir: PathBuf::from("/home/user/captures"),
        entries: vec![
            browser_entry("/home/user", BrowserEntryKind::Parent),
            browser_entry("/home/user/captures/Fender", BrowserEntryKind::Directory),
            browser_entry(
                "/home/user/captures/Plexi crunch.nam",
                BrowserEntryKind::File,
            ),
        ],
        selected: 2,
        show_hidden: false,
        truncated: true,
    });
}

fn screen_app(screen: &str) -> App {
    let mut app = snapshot_app();
    match screen {
        "amp" => app.page = Page::Amp,
        "dsp" => app.page = Page::Dsp,
        "cabinet" => app.page = Page::Cabinet,
        "audio" => {
            app.page = Page::Audio;
            app.selected_control = 1;
        }
        "model" => app.page = Page::Model,
        "model-details" => {
            app.page = Page::Model;
            app.details_open = true;
            app.details_scroll = 0;
        }
        "model-details-nometa" => {
            app.page = Page::Model;
            app.details_open = true;
            app.details_scroll = 0;
            publish_fixture_facts(&app, "linear.nam");
            app.engine
                .telemetry
                .model_path
                .write(b"tests/fixtures/models/linear.nam");
            app.engine.telemetry.model_arch.write(b"Linear");
            app.engine.telemetry.model_topology.write(b"identity");
            app.engine.telemetry.model_profile.write(b"specialized");
        }
        "presets" => app.page = Page::Presets,
        "system" => {
            app.page = Page::System;
            app.collect_system();
        }
        "model-selector" => fill_model_selector(&mut app),
        "ir-selector" => fill_ir_selector(&mut app),
        "file-browser-model" => fill_file_browser_model(&mut app),
        "file-browser-ir" => fill_file_browser_ir(&mut app),
        "file-browser-width-threshold" => fill_file_browser_model(&mut app),
        "file-browser-long-path" => fill_file_browser_long_path(&mut app),
        "file-browser-empty" => fill_file_browser_empty(&mut app),
        "file-browser-truncated" => fill_file_browser_truncated(&mut app),
        "preset-name" => {
            app.page = Page::Presets;
            app.open_preset_save();
            app.preset_input = "my tone".to_string();
        }
        "help" => app.help_open = true,
        "log" | "log-width-threshold" | "log-height-threshold" => {
            for message in [
                "wavenet_small loaded",
                "Preset loaded: test (press a to apply the audio settings)",
                "Audio restart: negotiating the new configuration…",
                "Applied: THP/PM QoS/affinity  •  CPU 1023 / TID 4194304  •  err sched -1 aff -1",
                "RT selection: isolated no  •  housekeeping -  •  reason least loaded",
                "Memory not locked: the memlock limit is 65536 KiB; set it to unlimited to lock memory.",
                "Configuration refused: restored the previous audio configuration.",
                "Bypass: on",
                "Bypass: off",
                "No cabinet loaded: choose an IR.",
                "Command queue full: try again.",
                "Audio engine stopped: restart nam-tui.",
                "wavenet_small loaded",
                "Audio alloc 0/0",
            ] {
                app.engine.log(message);
            }
            app.log_open = true;
            app.log_scroll = usize::MAX;
        }
        "log-empty" => {
            app.log_open = true;
            app.log_scroll = usize::MAX;
        }
        // States that the baseline snapshots never rendered.
        "amp-clip" => app.engine.telemetry.set_levels(1.0, 3, 1.0, 5),
        "amp-peak-boundary" => app.engine.telemetry.set_levels(1.0e-5, 0, 0.0, 0),
        "engine-starting" => app.engine.telemetry.set_engine_state(EngineState::Starting),
        "engine-recovering" => app
            .engine
            .telemetry
            .set_engine_state(EngineState::Recovering),
        "engine-stopped" => app.engine.telemetry.set_engine_state(EngineState::Stopped),
        "engine-error" => app.engine.telemetry.set_engine_state(EngineState::Error),
        "amp-fatal" => app.engine.set_fatal("amplifier fault"),
        "amp-log" => {
            app.status.clear();
            app.engine.log("last diagnostic line");
        }
        "amp-notices" => {
            let telemetry = &app.engine.telemetry;
            telemetry.notice.write(b"engine notice");
            telemetry.alsa_message.write(b"alsa note");
            telemetry.loader_message.write(b"loader note");
            telemetry.model_message.write(b"model note");
        }
        "model-failed-adaptive-reduced" => {
            app.page = Page::Model;
            app.engine.telemetry.set_model_state(ModelState::Failed);
            app.engine
                .telemetry
                .adaptive_state
                .store(1, Ordering::Relaxed);
        }
        "model-loading-adaptive-minimal" => {
            app.page = Page::Model;
            app.engine.telemetry.set_model_state(ModelState::Loading);
            app.engine
                .telemetry
                .adaptive_state
                .store(2, Ordering::Relaxed);
        }
        "model-none-adaptive-off" => {
            app.page = Page::Model;
            app.engine.telemetry.set_model_state(ModelState::None);
            app.engine
                .telemetry
                .adaptive_state
                .store(255, Ordering::Relaxed);
        }
        "amp-percentiles" | "amp-percentiles-narrow" => {
            for _ in 0..64 {
                app.engine.telemetry.record_cycle(90_000);
            }
        }
        // Layout thresholds: the page is Amp unless a popup is opened.
        "threshold-too-small-width"
        | "threshold-minimum-width"
        | "threshold-too-small-height"
        | "threshold-minimum-height"
        | "threshold-compact-width"
        | "threshold-wide-width"
        | "threshold-compact-height"
        | "threshold-wide-height"
        | "threshold-narrow"
        | "threshold-not-narrow"
        | "threshold-page-info" => {}
        "help-width-threshold" | "help-height-threshold" => app.help_open = true,
        "amp-clip-in" => app.engine.telemetry.set_levels(1.0, 3, 0.37, 0),
        "amp-clip-out" => app.engine.telemetry.set_levels(0.37, 0, 1.0, 5),
        "footer-model-notice" => {
            let telemetry = &app.engine.telemetry;
            telemetry.notice.write(b"engine notice");
        }
        "footer-loader-alsa" => {
            let telemetry = &app.engine.telemetry;
            telemetry.model_message.write(b"");
            telemetry.loader_message.write(b"loader note");
            telemetry.alsa_message.write(b"alsa note");
        }
        "model-selector-long" => fill_long_model_selector(&mut app),
        "signal-empty-histogram" => app.dsp_history.clear(),
        "header-zero-period" => {
            app.engine
                .telemetry
                .period_frames
                .store(0, Ordering::Relaxed);
        }
        "header-rt-zero" => {
            app.engine.telemetry.rt_priority.store(0, Ordering::Relaxed);
        }
        "model-selector-width-threshold" => fill_model_selector(&mut app),
        "ir-selector-width-threshold" => fill_ir_selector(&mut app),
        "device-selector-compact" | "device-selector-wide" => fill_device_selector(&mut app),
        other => panic!("unknown snapshot screen {other}"),
    }
    app
}

/// Renders the whole TestBackend buffer: one line per row, trailing "|".
fn snapshot_text(app: &mut App, width: u16, height: u16) -> String {
    let backend = TestBackend::new(width, height);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    let row_width = buffer.area.width as usize;
    let mut text = String::new();
    for row in buffer.content().chunks(row_width) {
        for cell in row {
            text.push_str(cell.symbol());
        }
        text.push('|');
        text.push('\n');
    }
    text
}

fn snapshot_path(screen: &str, width: u16, height: u16) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ui")
        .join(format!("{screen}-{width}x{height}.txt"))
}

fn compare_snapshot(screen: &str, width: u16, height: u16, expected: &str, actual: &str) {
    let expected_rows: Vec<&str> = expected.lines().collect();
    let actual_rows: Vec<&str> = actual.lines().collect();
    assert_eq!(
        expected_rows.len(),
        actual_rows.len(),
        "screen {screen} at {width}x{height}: row count differs"
    );
    for (index, (want, got)) in expected_rows.iter().zip(actual_rows.iter()).enumerate() {
        assert_eq!(
            want, got,
            "screen {screen} at {width}x{height}: row {index} differs\n\
             expected: {want:?}\n\
             actual:   {got:?}"
        );
    }
}

#[test]
fn ui_snapshots_match() {
    for &(screen, sizes) in SNAPSHOTS {
        for &(width, height) in sizes {
            let mut app = screen_app(screen);
            let actual = snapshot_text(&mut app, width, height);
            let path = snapshot_path(screen, width, height);
            let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
                panic!(
                    "missing snapshot {} ({error}); run \
                     `cargo test --lib regenerate_ui_snapshots -- --ignored`",
                    path.display()
                )
            });
            compare_snapshot(screen, width, height, &expected, &actual);
        }
    }
}

/// Rewrites the committed UI snapshots.  Never run this to make a failing test
/// pass: regenerate only in a change that intentionally alters the rendered
/// screen, and justify it in the report (AGENTS.md).
#[test]
#[ignore = "rewrites the committed UI snapshot fixtures"]
fn regenerate_ui_snapshots() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ui");
    std::fs::create_dir_all(&dir).expect("snapshot directory");
    for &(screen, sizes) in SNAPSHOTS {
        for &(width, height) in sizes {
            let mut app = screen_app(screen);
            let text = snapshot_text(&mut app, width, height);
            std::fs::write(snapshot_path(screen, width, height), text).expect("write snapshot");
        }
    }
}

// ---------------------------------------------------------------------------
// Style snapshots
// ---------------------------------------------------------------------------

/// Screens captured as style grids.  Each one reuses the exact `screen_app`
/// state of its text snapshot at 120x40.
const STYLE_SCREENS: &[&str] = &[
    "amp",
    "dsp",
    "cabinet",
    "audio",
    "model",
    "presets",
    "system",
    "model-selector",
];

/// Fixed table: one letter per concrete style (fg, bg, modifiers).  A cell
/// whose style is absent fails with its screen, column, row and full style.
fn style_table() -> Vec<(char, Color, Color, Modifier)> {
    vec![
        ('.', Color::Reset, Color::Reset, Modifier::empty()),
        ('L', Color::Cyan, Color::Reset, Modifier::empty()),
        ('V', Color::Reset, Color::Reset, Modifier::BOLD),
        ('M', Color::DarkGray, Color::Reset, Modifier::empty()),
        ('m', Color::DarkGray, Color::Reset, Modifier::BOLD),
        ('K', Color::Green, Color::Reset, Modifier::BOLD),
        ('k', Color::Green, Color::Reset, Modifier::empty()),
        ('g', Color::Reset, Color::Green, Modifier::empty()),
        ('W', Color::Yellow, Color::Reset, Modifier::empty()),
        ('Y', Color::Yellow, Color::Reset, Modifier::BOLD),
        ('E', Color::Red, Color::Reset, Modifier::BOLD),
        ('e', Color::Red, Color::Reset, Modifier::empty()),
        ('A', Color::Cyan, Color::Reset, Modifier::BOLD),
        (
            'T',
            Color::Cyan,
            Color::Reset,
            Modifier::BOLD | Modifier::UNDERLINED,
        ),
        (
            'U',
            Color::Reset,
            Color::Reset,
            Modifier::BOLD | Modifier::UNDERLINED,
        ),
        ('S', Color::White, Color::DarkGray, Modifier::BOLD),
        ('F', Color::Blue, Color::Reset, Modifier::empty()),
    ]
}

fn style_letter(
    table: &[(char, Color, Color, Modifier)],
    fg: Color,
    bg: Color,
    modifier: Modifier,
) -> Option<char> {
    table
        .iter()
        .find(|(_, table_fg, table_bg, table_modifier)| {
            *table_fg == fg && *table_bg == bg && *table_modifier == modifier
        })
        .map(|(letter, ..)| *letter)
}

fn style_snapshot(app: &mut App, screen: &str) -> String {
    app.no_color = false;
    let backend = TestBackend::new(120, 40);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    let table = style_table();
    let mut grid = String::with_capacity(40 * 121);
    let mut used = Vec::new();
    for (index, cell) in buffer.content().iter().enumerate() {
        let letter = style_letter(&table, cell.fg, cell.bg, cell.modifier).unwrap_or_else(|| {
            panic!(
                "screen {screen}: style not in table at column {} row {}: \
                 fg={:?} bg={:?} modifier={:?}",
                index % 120,
                index / 120,
                cell.fg,
                cell.bg,
                cell.modifier
            )
        });
        if !used.contains(&letter) {
            used.push(letter);
        }
        grid.push(letter);
    }
    let legend = table
        .iter()
        .map(|(letter, ..)| *letter)
        .filter(|letter| used.contains(letter))
        .map(|letter| letter.to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let mut text = format!("# styles: {screen} 120x40\n# legend: {legend}\n");
    for row in grid.chars().collect::<Vec<_>>().chunks(120) {
        text.extend(row);
        text.push('\n');
    }
    text
}

fn style_path(screen: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/ui/styles")
        .join(format!("{screen}-120x40.styles.txt"))
}

fn compare_style_snapshot(screen: &str, expected: &str, actual: &str) {
    let expected_rows: Vec<&str> = expected.lines().collect();
    let actual_rows: Vec<&str> = actual.lines().collect();
    assert_eq!(
        expected_rows.len(),
        actual_rows.len(),
        "screen {screen}: row count differs"
    );
    for (index, (want, got)) in expected_rows.iter().zip(actual_rows.iter()).enumerate() {
        assert_eq!(
            want, got,
            "screen {screen}: row {index} differs\n\
             expected: {want:?}\n\
             actual:   {got:?}"
        );
    }
}

#[test]
fn style_snapshots_match() {
    for &screen in STYLE_SCREENS {
        let path = style_path(screen);
        let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
            panic!(
                "missing style snapshot {} ({error}); run \
                 `cargo test --lib ui::tests::regenerate_style_snapshots -- --ignored --exact`",
                path.display()
            )
        });
        let mut app = screen_app(screen);
        let actual = style_snapshot(&mut app, screen);
        compare_style_snapshot(screen, &expected, &actual);
    }
}

#[test]
#[ignore = "rewrites the committed style fixtures"]
fn regenerate_style_snapshots() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ui/styles");
    std::fs::create_dir_all(&dir).expect("style snapshot directory");
    for &screen in STYLE_SCREENS {
        let mut app = screen_app(screen);
        let text = style_snapshot(&mut app, screen);
        std::fs::write(style_path(screen), text).expect("write style snapshot");
    }
}

fn model_selector_selected_cell(app: &mut App) -> (Color, Color, Modifier) {
    let backend = TestBackend::new(120, 40);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    let width = buffer.area.width as usize;
    for row in buffer.content().chunks(width) {
        let text: String = row.iter().map(|cell| cell.symbol()).collect();
        if let Some(column) = text.find("> amp").map(|index| index + 2) {
            let cell = &row[column];
            return (cell.fg, cell.bg, cell.modifier);
        }
    }
    panic!("selected model row not found");
}

#[test]
fn no_color_follows_the_no_color_org_rule() {
    assert!(!theme::no_color(None));
    assert!(!theme::no_color(Some("")));
    assert!(theme::no_color(Some("1")));
    assert!(theme::no_color(Some("0")));
}

#[test]
fn selected_row_uses_reverse_video_with_no_color() {
    let mut app = screen_app("model-selector");
    app.no_color = true;
    let (_, _, modifier) = model_selector_selected_cell(&mut app);
    assert!(modifier.contains(Modifier::REVERSED));
    assert!(modifier.contains(Modifier::BOLD));

    app.no_color = false;
    let (fg, bg, modifier) = model_selector_selected_cell(&mut app);
    assert_eq!(fg, Color::White);
    assert_eq!(bg, Color::DarkGray);
    assert_eq!(modifier, Modifier::BOLD);
}

fn system_selected_cell(app: &mut App) -> (Color, Color, Modifier) {
    let backend = TestBackend::new(120, 40);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    let width = buffer.area.width as usize;
    for row in buffer.content().chunks(width) {
        let text: String = row.iter().map(|cell| cell.symbol()).collect();
        if !text.contains("> ") {
            continue;
        }
        if let Some(column) = text.find("Kernel:") {
            let cell = &row[column];
            return (cell.fg, cell.bg, cell.modifier);
        }
    }
    panic!("selected System row not found");
}

#[test]
fn system_selected_row_uses_reverse_video_with_no_color() {
    let mut app = screen_app("system");
    app.no_color = true;
    let (_, _, modifier) = system_selected_cell(&mut app);
    assert!(modifier.contains(Modifier::REVERSED));
    assert!(modifier.contains(Modifier::BOLD));

    app.no_color = false;
    let (fg, bg, modifier) = system_selected_cell(&mut app);
    assert_eq!(fg, Color::White);
    assert_eq!(bg, Color::DarkGray);
    assert_eq!(modifier, Modifier::BOLD);
}

// Key handling.  Every expected value comes from the code; no value here
// was captured from a run.

// `handle_key` handles Ctrl-C before the help; `handle_main_key` handles `q`,
// which calls `request_quit`.
#[test]
fn reconnect_is_logged_once_when_the_counter_advances() {
    let (mut app, _audio) = test_app_with_queues();
    app.engine
        .telemetry
        .waiting_for
        .write(b"hw:CARD=U192k,DEV=0");
    app.engine.telemetry.reconnects.store(1, Ordering::Relaxed);
    app.update();
    let messages = crate::shared::lock(&app.engine.logs).messages();
    let line = "audio device back: hw:CARD=U192k,DEV=0";
    assert_eq!(
        messages.iter().filter(|message| *message == line).count(),
        1,
        "{messages:?}"
    );
    app.update();
    let messages = crate::shared::lock(&app.engine.logs).messages();
    assert_eq!(
        messages.iter().filter(|message| *message == line).count(),
        1,
        "{messages:?}"
    );
}

#[test]
fn quit_from_q_and_ctrl_c() {
    let (mut app, mut audio) = test_app_with_queues();
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(app.quit);
    assert!(matches!(audio.commands.pop(), Some(AudioCommand::Quit)));
    assert!(audio.commands.pop().is_none());

    let (mut app, mut audio) = test_app_with_queues();
    app.help_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));
    assert!(app.quit);
    assert!(app.help_open);
    assert!(matches!(audio.commands.pop(), Some(AudioCommand::Quit)));

    let (mut app, mut audio) = test_app_with_queues();
    app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL));
    assert!(!app.quit);
    assert!(audio.commands.pop().is_none());
}

// `handle_key`'s help-open branch: with the help open, `q` closes it like
// Esc/Enter/? and must not quit; once the help is closed, `handle_main_key`
// handles `q`, which calls `request_quit`.
#[test]
fn help_q_closes_help_without_quitting() {
    let (mut app, mut audio) = test_app_with_queues();
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(app.help_open);

    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(!app.help_open, "q closes the help");
    assert!(!app.quit, "q must not quit while the help is open");
    assert!(audio.commands.pop().is_none());

    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(app.quit, "q quits once the help is closed");
}

// `handle_key`'s help-open branch closes on Esc/Enter/?; `handle_main_key`
// opens the help on `?`.
#[test]
fn help_toggles_with_question_and_escape() {
    let (mut app, mut audio) = test_app_with_queues();
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(app.help_open);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.help_open);
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(app.help_open);
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    assert!(!app.help_open);
    assert!(audio.commands.pop().is_none());
}

/// The inner rows of the help popup at 60 × 18.
fn help_rows(app: &mut App) -> Vec<String> {
    let text = render_size(app, 60, 18);
    let rows: Vec<String> = text
        .chars()
        .collect::<Vec<_>>()
        .chunks(60)
        .map(|row| row.iter().collect())
        .collect();
    let popup = centered_rect(Rect::new(0, 0, 60, 18), 90, 92);
    let inner = Rect {
        x: popup.x + 1,
        y: popup.y + 1,
        width: popup.width - 2,
        height: popup.height - 2,
    };
    rows[inner.y as usize..(inner.y + inner.height) as usize]
        .iter()
        .map(|row| {
            row.chars()
                .skip(inner.x as usize)
                .take(inner.width as usize)
                .collect()
        })
        .collect()
}

#[test]
fn help_scrolls_to_its_last_line_at_sixty_by_eighteen() {
    let mut app = screen_app("amp");
    app.help_open = true;
    let _ = render_size(&mut app, 60, 18);
    app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    let text = render_size(&mut app, 60, 18);
    assert!(
        text.contains("(should be 0)"),
        "the last help line is cut off:\n{text}"
    );
}

#[test]
fn help_up_moves_the_view_by_one_line_after_the_end() {
    let mut app = screen_app("amp");
    app.help_open = true;
    let _ = render_size(&mut app, 60, 18);
    app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    let before = help_rows(&mut app);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    let after = help_rows(&mut app);
    assert_ne!(before, after, "Up did not move the help");
    assert_eq!(
        &after[1..],
        &before[..before.len() - 1],
        "the help did not move by exactly one line"
    );
}

#[test]
fn help_scroll_keys_move_as_in_the_log() {
    let mut app = screen_app("amp");
    app.help_open = true;
    let _ = render_size(&mut app, 60, 18);
    let page = app.help_page_height;
    assert!(page > 1, "the help must scroll at 60x18");

    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.help_scroll, 1, "Down must move one line");
    let _ = render_size(&mut app, 60, 18);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.help_scroll, 2);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.help_scroll, 1, "Up must move one line");

    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(app.help_scroll, 1 + page, "PageDown must move one page");
    let _ = render_size(&mut app, 60, 18);
    let bottom = app.help_scroll;
    assert!(bottom > 0);
    app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(
        app.help_scroll,
        bottom.saturating_sub(page),
        "PageUp must move one page back"
    );

    let _ = render_size(&mut app, 60, 18);
    app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    assert_eq!(app.help_scroll, 0, "Home must go back to the top");
    let rows = help_rows(&mut app);
    assert!(rows[0].contains("Tab/Shift-Tab: pages;"), "{rows:?}");

    app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    let _ = render_size(&mut app, 60, 18);
    let bottom = app.help_scroll;
    assert!(bottom > 0);
    app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    assert_eq!(app.help_scroll, 0);
    let _ = render_size(&mut app, 60, 18);
}

#[test]
fn help_fits_at_eighty_by_twenty_four_and_ignores_scroll_keys() {
    let mut app = screen_app("amp");
    app.help_open = true;
    let before = render_size(&mut app, 80, 24);
    assert!(before.contains("Tab/Shift-Tab: pages;"), "{before}");
    assert!(before.contains("(should be 0)"), "{before}");
    for key in [KeyCode::End, KeyCode::Down, KeyCode::PageDown] {
        app.handle_key(KeyEvent::new(key, KeyModifiers::NONE));
        assert_eq!(
            render_size(&mut app, 80, 24),
            before,
            "{key:?} moved a help that fits"
        );
    }
}

#[test]
fn opening_the_help_starts_at_the_top() {
    let mut app = screen_app("amp");
    app.help_open = true;
    let _ = render_size(&mut app, 60, 18);
    app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    let _ = render_size(&mut app, 60, 18);
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('?'), KeyModifiers::NONE));
    let rows = help_rows(&mut app);
    assert!(
        rows[0].contains("Tab/Shift-Tab: pages;"),
        "the help did not reopen at the top: {rows:?}"
    );
}

fn selector_app() -> (App, AudioQueues, TempDir) {
    let dir = TempDir::new("selector-keys");
    for name in ["amp.nam", "bass.nam", "clean.namb"] {
        std::fs::write(dir.path().join(name), b"model").expect("model fixture");
    }
    let engine = Arc::new(EngineShared::new());
    engine.telemetry.set_engine_state(EngineState::Running);
    let (ui, audio, _) = split_queues();
    let mut app = App::new(
        engine,
        ui,
        Config {
            ir_dirs: isolated_ir_dirs(),
            ..Config::default()
        },
        vec![dir.path().to_path_buf()],
        None,
        Settings::default(),
    );
    app.open_selector();
    (app, audio, dir)
}

// `handle_selector_key` and `move_selection` (filter, Backspace, Ctrl-U, navigation, length cap).
#[test]
fn selector_filter_editing_and_navigation() {
    let (mut app, _audio, _dir) = selector_app();
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('m'), KeyModifiers::NONE));
    assert_eq!(app.filter, "am");
    assert_eq!(app.filtered.len(), 1);
    assert_eq!(app.models[app.filtered[0]].name, "amp");

    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.filter, "a");
    assert_eq!(app.filtered.len(), 3);
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    assert_eq!(app.filter, "");
    assert_eq!(app.filtered.len(), 3);

    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 1);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 2);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 2);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 1);
    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 2);
    app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 0);
    app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 2);
    app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 0);

    app.filter = "x".repeat(128);
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.filter.len(), 128);
    app.filter = "x".repeat(127);
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.filter.len(), 128);
}

#[test]
fn model_filter_limit_counts_characters() {
    let (mut app, _audio, _dir) = selector_app();
    for _ in 0..128 {
        app.handle_key(KeyEvent::new(KeyCode::Char('名'), KeyModifiers::NONE));
    }
    assert_eq!(app.filter.chars().count(), 128);
    assert_eq!(app.filter.len(), 384, "128 CJK characters are 384 bytes");
    app.handle_key(KeyEvent::new(KeyCode::Char('名'), KeyModifiers::NONE));
    assert_eq!(
        app.filter.chars().count(),
        128,
        "the 129th character is refused"
    );
    assert_eq!(app.filter.len(), 384);
}

// `handle_selector_key`, `move_selection` and `load_selected_model`.
#[test]
fn selector_enter_escape_and_empty_list() {
    let (mut app, mut audio, _dir) = selector_app();
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.selector_open);
    assert_eq!(app.status, "Load requested: amp");
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::LoadModel(_))
    ));
    assert!(audio.commands.pop().is_none());

    app.selector_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.selector_open);
    assert!(audio.commands.pop().is_none());

    app.models.clear();
    app.filtered.clear();
    app.selected_model = 0;
    app.selector_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    assert_eq!(app.selected_model, 0);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.status, "No model selected.");
    assert!(app.selector_open);
    assert!(audio.commands.pop().is_none());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.selector_open);
}

fn ctrl_o() -> KeyEvent {
    KeyEvent::new(KeyCode::Char('o'), KeyModifiers::CONTROL)
}

#[test]
fn ctrl_o_opens_the_model_browser_over_the_model_list() {
    let (mut app, _audio, dir) = selector_app();
    app.handle_key(ctrl_o());
    let browser = app.file_browser.as_ref().expect("model browser");
    assert_eq!(browser.kind, BrowserKind::Model);
    assert_eq!(browser.dir, dir.path());
    assert!(app.selector_open, "the model list stays open below");
}

#[test]
fn ctrl_o_opens_the_ir_browser_over_the_ir_list() {
    let (mut app, _audio) = test_app_with_queues();
    let dir = TempDir::new("fb-ir-open");
    std::fs::write(dir.path().join("cab.wav"), b"x").expect("wav");
    app.ir_dirs = vec![dir.path().to_path_buf()];
    app.ir_open = true;
    app.handle_key(ctrl_o());
    let browser = app.file_browser.as_ref().expect("IR browser");
    assert_eq!(browser.kind, BrowserKind::Ir);
    assert_eq!(browser.dir, dir.path());
    assert!(app.ir_open, "the IR list stays open below");
}

#[test]
fn browser_enters_a_folder_and_remembers_it_when_going_back() {
    let dir = TempDir::new("fb-navigate");
    let sub = dir.path().join("Sub");
    std::fs::create_dir(&sub).expect("sub");
    std::fs::write(sub.join("inner.nam"), b"x").expect("inner");
    std::fs::write(dir.path().join("root.nam"), b"x").expect("root");
    let mut app = test_app();
    app.models_dirs = vec![dir.path().to_path_buf()];
    app.open_selector();
    app.handle_key(ctrl_o());
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    {
        let browser = app.file_browser.as_ref().expect("browser");
        assert_eq!(browser.dir, sub);
        assert_eq!(browser.selected, 0);
    }
    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    {
        let browser = app.file_browser.as_ref().expect("browser");
        assert_eq!(browser.dir, dir.path());
        assert_eq!(browser.selected, 1);
        assert_eq!(browser.entries[browser.selected].path, sub);
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    {
        let browser = app.file_browser.as_ref().expect("browser");
        assert_eq!(browser.dir, dir.path());
        assert_eq!(browser.entries[browser.selected].path, sub);
    }
}

fn path_relative_to_current_dir(target: &Path) -> PathBuf {
    let current = std::env::current_dir().expect("current directory");
    let current_components: Vec<_> = current.components().collect();
    let target_components: Vec<_> = target.components().collect();
    let common = current_components
        .iter()
        .zip(target_components.iter())
        .take_while(|(left, right)| left == right)
        .count();
    let mut relative = PathBuf::new();
    for _ in common..current_components.len() {
        relative.push("..");
    }
    for component in &target_components[common..] {
        relative.push(component.as_os_str());
    }
    relative
}

#[test]
fn browser_opened_folder_is_canonical() {
    let dir = TempDir::new("fb-open-canonical");
    let sub = dir.path().join("Sub");
    std::fs::create_dir(&sub).expect("sub");
    std::fs::write(sub.join("inner.nam"), b"x").expect("inner");
    let relative = path_relative_to_current_dir(&sub);
    assert!(relative.is_relative(), "{relative:?}");
    let mut app = test_app();
    app.file_browser = Some(FileBrowser {
        kind: BrowserKind::Model,
        dir: dir.path().to_path_buf(),
        entries: vec![BrowserEntry {
            path: relative,
            kind: BrowserEntryKind::Directory,
        }],
        selected: 0,
        show_hidden: false,
        truncated: false,
    });
    app.handle_file_browser_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let browser = app.file_browser.as_ref().expect("browser stays open");
    assert_eq!(
        browser.dir,
        std::fs::canonicalize(&sub).expect("canonical subfolder")
    );
}

#[test]
fn browser_dot_toggles_hidden_files_and_keeps_a_visible_selection() {
    let dir = TempDir::new("fb-dot");
    std::fs::write(dir.path().join("visible.nam"), b"x").expect("visible");
    std::fs::write(dir.path().join(".hidden.nam"), b"x").expect("hidden");
    let mut app = test_app();
    app.models_dirs = vec![dir.path().to_path_buf()];
    app.open_selector();
    app.handle_key(ctrl_o());
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE));
    {
        let browser = app.file_browser.as_ref().expect("browser");
        assert!(browser.show_hidden);
        let selected = &browser.entries[browser.selected];
        assert_eq!(selected.path, dir.path().join("visible.nam"));
    }
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::NONE));
    {
        let browser = app.file_browser.as_ref().expect("browser");
        assert!(!browser.show_hidden);
        assert_eq!(
            browser.selected, 0,
            "a hidden entry that disappears selects the head"
        );
    }
}

#[test]
fn browser_esc_returns_to_the_list() {
    let (mut app, _audio, _dir) = selector_app();
    app.handle_key(ctrl_o());
    assert!(app.file_browser.is_some());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.file_browser.is_none());
    assert!(app.selector_open);

    let (mut app, _audio) = test_app_with_queues();
    let dir = TempDir::new("fb-ir-esc");
    app.ir_dirs = vec![dir.path().to_path_buf()];
    app.ir_open = true;
    app.handle_key(ctrl_o());
    assert!(app.file_browser.is_some());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.file_browser.is_none());
    assert!(app.ir_open);
}

#[test]
fn browser_enter_on_a_model_pushes_its_absolute_path_and_closes_both() {
    let dir = TempDir::new("fb-model-load");
    let model = dir.path().join("Amp.nam");
    std::fs::write(&model, b"x").expect("model");
    let (mut app, mut audio) = test_app_with_queues();
    app.models_dirs = vec![dir.path().to_path_buf()];
    app.open_selector();
    app.handle_key(ctrl_o());
    {
        let browser = app.file_browser.as_ref().expect("model browser");
        assert_eq!(browser.kind, BrowserKind::Model);
        assert_eq!(browser.entries[1].path, model);
    }
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    {
        let browser = app.file_browser.as_ref().expect("model browser");
        assert_eq!(browser.entries[browser.selected].path, model);
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.selector_open);
    assert!(app.file_browser.is_none());
    assert_eq!(app.status, "Load requested: Amp");
    let Some(AudioCommand::LoadModel(loaded)) = audio.commands.pop() else {
        panic!("LoadModel command expected");
    };
    assert_eq!(
        loaded.to_path_buf(),
        std::fs::canonicalize(&model).expect("canonical model")
    );
    assert!(audio.commands.pop().is_none());
}

#[test]
fn browser_enter_on_an_ir_loads_it_and_closes_both() {
    let dir = TempDir::new("fb-ir-load");
    let wav = dir.path().join("cab.wav");
    write_test_wav(&wav);
    let (mut app, mut audio) = test_app_with_queues();
    app.ir_dirs = vec![dir.path().to_path_buf()];
    app.ir_open = true;
    app.handle_key(ctrl_o());
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.ir_open);
    assert!(app.file_browser.is_none());
    assert_eq!(app.cab_path.as_deref(), Some(wav.as_path()));
    assert!(app.status.starts_with("Cabinet: cab.wav"));
    assert!(matches!(
        audio.cab_requests.pop(),
        Some(CabCommand::Set { .. })
    ));
}

#[test]
fn browser_unreadable_folder_sets_the_error_and_stays() {
    use std::os::unix::fs::PermissionsExt;
    let dir = TempDir::new("fb-denied");
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).expect("locked");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).expect("chmod");
    let locked_error = match std::fs::read_dir(&locked) {
        Ok(_) => {
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755))
                .expect("restore");
            return;
        }
        Err(error) => error,
    };
    let mut app = test_app();
    app.models_dirs = vec![dir.path().to_path_buf()];
    app.open_selector();
    app.handle_key(ctrl_o());
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore");
    let browser = app.file_browser.as_ref().expect("browser stays open");
    assert_eq!(browser.dir, dir.path());
    assert_eq!(
        app.status,
        format!(
            "Cannot open {}: {}",
            crate::text::clean_text(&locked.display().to_string(), usize::MAX),
            locked_error
        )
    );
}

#[test]
fn browser_q_does_not_quit() {
    let (mut app, mut audio, _dir) = selector_app();
    app.handle_key(ctrl_o());
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(!app.quit);
    assert!(app.file_browser.is_some());
    assert!(app.selector_open);
    assert!(audio.commands.pop().is_none());
}

#[test]
fn plain_o_in_the_model_list_is_a_filter_character() {
    let (mut app, _audio, _dir) = selector_app();
    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
    assert_eq!(app.filter, "o");
    assert!(app.selector_open);
    assert!(app.file_browser.is_none());
}

#[test]
fn plain_o_in_the_ir_list_does_nothing() {
    let (mut app, _audio) = test_app_with_queues();
    let dir = TempDir::new("fb-ir-o");
    app.ir_dirs = vec![dir.path().to_path_buf()];
    app.ir_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
    assert!(app.ir_open);
    assert!(app.file_browser.is_none());
}

#[test]
fn browser_navigation_keys_move_like_the_model_list() {
    let dir = TempDir::new("fb-navigation");
    let mut app = test_app();
    app.status = "Ready.".to_string();
    app.file_browser = Some(FileBrowser {
        kind: BrowserKind::Model,
        dir: dir.path().to_path_buf(),
        entries: (0..15)
            .map(|index| {
                browser_entry(
                    &dir.path()
                        .join(format!("file-{index:02}.nam"))
                        .display()
                        .to_string(),
                    BrowserEntryKind::File,
                )
            })
            .collect(),
        selected: 0,
        show_hidden: false,
        truncated: false,
    });

    let mut press = |code: KeyCode| {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
        app.file_browser.as_ref().expect("browser").selected
    };
    assert_eq!(press(KeyCode::Down), 1);
    assert_eq!(press(KeyCode::Up), 0);
    assert_eq!(press(KeyCode::PageDown), 10);
    assert_eq!(press(KeyCode::PageDown), 14);
    assert_eq!(press(KeyCode::PageUp), 4);
    assert_eq!(press(KeyCode::PageUp), 0);
    assert_eq!(press(KeyCode::End), 14);
    assert_eq!(press(KeyCode::Home), 0);

    app.handle_key(KeyEvent::new(KeyCode::Char('.'), KeyModifiers::CONTROL));
    let browser = app.file_browser.as_ref().expect("browser");
    assert!(!browser.show_hidden);
    assert_eq!(browser.entries.len(), 15);
    assert_eq!(app.status, "Ready.");
}

#[test]
fn browser_remembers_the_last_folder_per_kind() {
    let model_config = TempDir::new("fb-history-model-config");
    let model_current = TempDir::new("fb-history-model-current");
    let current_file = model_current.path().join("current.nam");
    std::fs::write(&current_file, b"x").expect("current model");
    let sub = model_current.path().join("sub");
    std::fs::create_dir(&sub).expect("sub");
    let ir_dir = TempDir::new("fb-history-ir");
    std::fs::write(ir_dir.path().join("cab.wav"), b"x").expect("wav");

    let (mut app, _audio) = test_app_with_queues();
    app.models_dirs = vec![model_config.path().to_path_buf()];
    app.ir_dirs = vec![ir_dir.path().to_path_buf()];
    *lock(&app.engine.desired_model) = Some(current_file.clone());
    app.open_selector();
    app.handle_key(ctrl_o());
    assert_eq!(
        app.file_browser.as_ref().expect("model browser").dir,
        model_current.path()
    );
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.file_browser.as_ref().expect("browser").dir, sub);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(app.selector_open);

    app.handle_key(ctrl_o());
    assert_eq!(app.file_browser.as_ref().expect("model browser").dir, sub);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    app.selector_open = false;
    app.ir_open = true;
    app.handle_key(ctrl_o());
    let ir_browser = app.file_browser.as_ref().expect("IR browser");
    assert_eq!(ir_browser.kind, BrowserKind::Ir);
    assert_eq!(ir_browser.dir, ir_dir.path());
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));

    app.ir_open = false;
    app.selector_open = true;
    app.handle_key(ctrl_o());
    assert_eq!(app.file_browser.as_ref().expect("model browser").dir, sub);
}

// `handle_ir_key` (IR selector keys and empty list).
#[test]
fn ir_selector_key_handling() {
    let (mut app, mut audio) = test_app_with_queues();
    app.ir_open = true;
    app.ir_files = vec![PathBuf::from("/ir/a.wav"), PathBuf::from("/ir/b.wav")];
    app.selected_ir = 0;
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.ir_open);

    app.ir_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.selected_ir, 1);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_ir, 0);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_ir, 1);

    // Three files: +1 and -1 are no longer equal modulo 3, so the Up wrap in
    // `KeyCode::Up` must land on 2 and the Down wrap in `KeyCode::Down` on 0.
    app.ir_files = (0..3)
        .map(|index| PathBuf::from(format!("/ir/{index}.wav")))
        .collect();
    app.selected_ir = 0;
    app.ir_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.selected_ir, 2);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_ir, 0);

    app.ir_files.clear();
    app.selected_ir = 0;
    app.ir_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.selected_ir, 0);
    assert!(app.ir_open);
    assert!(audio.commands.pop().is_none());

    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(app.quit);
    assert!(matches!(audio.commands.pop(), Some(AudioCommand::Quit)));

    let dir = TempDir::new("ir-keys");
    let wav = dir.path().join("test.wav");
    write_test_wav(&wav);
    let (mut app, mut audio) = test_app_with_queues();
    app.ir_files = vec![wav.clone()];
    app.selected_ir = 0;
    app.ir_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.ir_open);
    assert_eq!(app.cab_path.as_deref(), Some(wav.as_path()));
    assert!(app.status.starts_with("Cabinet: "));
    assert!(app.engine.controls.cab_enabled());
    assert!(matches!(
        audio.cab_requests.pop(),
        Some(CabCommand::Set { .. })
    ));
}

fn test_device(card: i32, name: &str) -> DeviceInfo {
    DeviceInfo {
        card,
        card_id: String::new(),
        device: 0,
        name: name.to_string(),
        playback: true,
        capture: true,
    }
}

// `handle_device_key`.  The list is set directly from public DeviceInfo fields;
// `r` is not tested because it calls the real ALSA enumeration.
#[test]
fn device_selector_key_handling() {
    let (mut app, mut audio) = test_app_with_queues();
    app.devices = vec![test_device(0, "A"), test_device(1, "B")];
    app.selected_device = 0;
    app.device_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.device_open);

    app.device_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.selected_device, 1);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_device, 0);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_device, 1);

    // Three devices: Up from 0 wraps to 2 and Down from 2 wraps to 0
    // (`KeyCode::Up` and `KeyCode::Down`).  With two entries both wraps give the same index.
    app.devices = vec![
        test_device(0, "A"),
        test_device(1, "B"),
        test_device(2, "C"),
    ];
    app.selected_device = 0;
    app.device_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.selected_device, 2);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_device, 0);

    app.devices.clear();
    app.selected_device = 0;
    app.device_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_device, 0);

    app.devices = vec![test_device(2, "C")];
    app.selected_device = 0;
    app.device_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.device, "hw:2,0");
    assert!(app.audio_dirty);
    assert_eq!(app.status, "Target device: hw:2,0 (press a to apply)");
    assert!(!app.device_open);
    assert!(audio.commands.pop().is_none());

    app.device_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(app.quit);
    assert!(matches!(audio.commands.pop(), Some(AudioCommand::Quit)));
}

#[test]
fn saves_the_card_of_a_session_that_ran() {
    let mut app = test_app();
    app.stored_device = "hw:CARD=Z,DEV=0".to_string();
    *lock(&app.engine.active_device) = "hw:4,0".to_string();
    app.engine.telemetry.set_engine_state(EngineState::Running);
    assert_eq!(app.current_settings().device, "hw:4,0");
}

#[test]
fn failed_open_keeps_the_stored_card() {
    let mut app = test_app();
    app.stored_device = "hw:CARD=Z,DEV=0".to_string();
    app.engine.telemetry.set_engine_state(EngineState::Error);
    *lock(&app.engine.active_device) = String::new();
    app.device = "hw:CARD=Y,DEV=0".to_string();
    assert_eq!(app.current_settings().device, "hw:CARD=Z,DEV=0");
}

#[test]
fn failed_open_without_settings_keeps_the_default_card() {
    let mut app = test_app();
    app.engine.telemetry.set_engine_state(EngineState::Error);
    *lock(&app.engine.active_device) = String::new();
    app.device = "hw:CARD=Y,DEV=0".to_string();
    assert_eq!(app.current_settings().device, "hw:0,0");
}

#[test]
fn keeps_the_last_card_that_ran_when_a_later_open_fails() {
    let mut app = test_app();
    app.stored_device = "hw:CARD=Z,DEV=0".to_string();
    *lock(&app.engine.active_device) = "hw:4,0".to_string();
    app.engine.telemetry.set_engine_state(EngineState::Running);
    let _ = render_size(&mut app, 120, 40);

    // The next session opened Y but never reached Running, then stopped.
    *lock(&app.engine.active_device) = "hw:CARD=Y,DEV=0".to_string();
    app.engine.telemetry.set_engine_state(EngineState::Error);
    app.device = "hw:CARD=Y,DEV=0".to_string();
    assert_eq!(app.current_settings().device, "hw:4,0");
}

#[test]
fn saves_the_latest_successful_reconfiguration() {
    let mut app = test_app();
    *lock(&app.engine.active_device) = "hw:4,0".to_string();
    app.engine.telemetry.set_engine_state(EngineState::Running);
    assert_eq!(app.current_settings().device, "hw:4,0");

    *lock(&app.engine.active_device) = "hw:CARD=Y,DEV=0".to_string();
    assert_eq!(app.current_settings().device, "hw:CARD=Y,DEV=0");
}

#[test]
fn preset_saved_while_the_engine_is_in_error_keeps_the_stored_card() {
    let preset_dir = TempDir::new("q6b-preset");
    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.stored_device = "hw:CARD=Z,DEV=0".to_string();
    app.engine.telemetry.set_engine_state(EngineState::Error);
    *lock(&app.engine.active_device) = String::new();
    app.device = "hw:CARD=Y,DEV=0".to_string();

    app.page = Page::Presets;
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    for character in "q6b".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    let saved = Settings::load_preset(Some(preset_dir.path()), "q6b")
        .expect("load preset")
        .expect("present");
    assert_eq!(saved.device, "hw:CARD=Z,DEV=0");
    assert_eq!(app.status, "Preset saved: q6b");
}

#[test]
fn no_rt_from_the_command_line_keeps_the_saved_value() {
    let stored = Settings {
        no_rt: false,
        ..Settings::default()
    };
    let config = Config {
        no_rt: true,
        cli_overrides: CliOverrides {
            no_rt: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(stored, config);
    assert!(app.no_rt, "the session must run with --no-rt");
    assert!(
        !app.current_settings().no_rt,
        "the saved no_rt=false must survive a --no-rt session"
    );
}

#[test]
fn each_command_line_field_keeps_the_saved_value() {
    let stored = Settings {
        period: 256,
        buffer: 1024,
        input_channel: 3,
        rt_priority: 80,
        no_rt: false,
        hardening: Some(Hardening::Off),
        ..Settings::default()
    };
    let config = Config {
        period: 64,
        buffer: 256,
        input_channel: 1,
        rt_priority: 55,
        no_rt: true,
        rt_hardening: Hardening::On,
        cli_overrides: CliOverrides {
            period: true,
            buffer: true,
            input_channel: true,
            rt_priority: true,
            no_rt: true,
            rt_hardening: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(stored, config);
    let telemetry = &app.engine.telemetry;
    telemetry.period_frames.store(64, Ordering::Relaxed);
    telemetry.buffer_frames.store(256, Ordering::Relaxed);
    telemetry.input_channel.store(1, Ordering::Relaxed);
    telemetry.rt_priority.store(55, Ordering::Relaxed);
    let saved = app.current_settings();
    assert_eq!(saved.period, 256, "period");
    assert_eq!(saved.buffer, 1024, "buffer");
    assert_eq!(saved.input_channel, 3, "input channel");
    assert_eq!(saved.rt_priority, 80, "RT priority");
    assert!(!saved.rt_hardening, "RT hardening");
    assert_eq!(saved.hardening, Some(Hardening::Off), "hardening");
    assert!(!saved.no_rt, "no RT");
}

#[test]
fn a_real_time_change_in_the_interface_is_saved() {
    let stored = Settings {
        no_rt: true,
        ..Settings::default()
    };
    let config = Config {
        no_rt: true,
        cli_overrides: CliOverrides {
            no_rt: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(stored, config);
    assert!(app.no_rt);
    for _ in 0..3 {
        app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    }
    assert_eq!(app.page, Page::Audio);
    app.selected_control = audio_line(audio::Row::RealTime);
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.no_rt, "Real-time must be on after the toggle");
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(
        !app.current_settings().no_rt,
        "the interface change must be saved"
    );
}

#[test]
fn without_a_session_the_pending_audio_values_are_saved() {
    let mut app = test_app();
    let telemetry = &app.engine.telemetry;
    telemetry.period_frames.store(0, Ordering::Relaxed);
    telemetry.buffer_frames.store(0, Ordering::Relaxed);
    telemetry.input_channel.store(0, Ordering::Relaxed);
    telemetry.rt_priority.store(0, Ordering::Relaxed);
    app.period = 192;
    app.buffer = 768;
    app.input_channel = 2;
    app.rt_priority = 75;
    let saved = app.current_settings();
    assert_eq!(saved.period, 192, "pending period");
    assert_eq!(saved.buffer, 768, "pending buffer");
    assert_eq!(saved.input_channel, 2, "pending input channel");
    assert_eq!(saved.rt_priority, 75, "pending RT priority");
}

#[test]
fn a_running_session_saves_the_negotiated_audio_values() {
    let mut app = test_app();
    let telemetry = &app.engine.telemetry;
    telemetry.period_frames.store(192, Ordering::Relaxed);
    telemetry.buffer_frames.store(768, Ordering::Relaxed);
    telemetry.input_channel.store(2, Ordering::Relaxed);
    telemetry.rt_priority.store(75, Ordering::Relaxed);
    app.period = 128;
    app.buffer = 256;
    app.input_channel = 0;
    app.rt_priority = 70;
    *lock(&app.engine.active_config) = Some(running_switches());
    let saved = app.current_settings();
    assert!(saved.no_rt && saved.rt_hardening, "running switches");
    assert_eq!(saved.hardening, Some(Hardening::On), "running hardening");
    assert_eq!(saved.cpu_sleep, Some(CpuSleep::Deep), "running CPU sleep");
    assert_eq!(saved.transfer, Some(Transfer::Mmap), "running transfer");
    assert_eq!(saved.period, 192, "negotiated period");
    assert_eq!(saved.buffer, 768, "negotiated buffer");
    assert_eq!(saved.input_channel, 2, "negotiated input channel");
    assert_eq!(saved.rt_priority, 75, "negotiated RT priority");
}

#[test]
fn the_channel_control_changes_the_pending_channel() {
    let mut app = test_app();
    let before = app.input_channel;
    app.change_channel(1.0);
    assert_eq!(app.input_channel, before + 1);
    assert!(app.audio_dirty);
}

const SAVED_MODEL_HASH: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[test]
fn a_model_from_the_command_line_keeps_the_saved_model() {
    let saved_model = PathBuf::from("/saved/a.nam");
    let command_model = PathBuf::from("/command/b.nam");
    let stored = Settings {
        model: Some(saved_model.clone()),
        model_basename: Some("a.nam".to_string()),
        model_hash: Some(SAVED_MODEL_HASH.to_string()),
        ..Settings::default()
    };
    let config = Config {
        model: Some(command_model.clone()),
        cli_overrides: CliOverrides {
            model: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(stored, config);
    *lock(&app.engine.desired_model) = Some(command_model);
    let saved = app.current_settings();
    assert_eq!(saved.model, Some(saved_model));
    assert_eq!(saved.model_basename.as_deref(), Some("a.nam"));
    assert_eq!(saved.model_hash.as_deref(), Some(SAVED_MODEL_HASH));
}

#[test]
fn a_model_chosen_in_the_interface_is_saved() {
    let dir = TempDir::new("m2-model");
    let chosen = dir.path().join("c.nam");
    std::fs::write(&chosen, b"model C").expect("model C");
    let stored = Settings {
        model: Some(PathBuf::from("/saved/a.nam")),
        model_basename: Some("a.nam".to_string()),
        model_hash: Some(SAVED_MODEL_HASH.to_string()),
        ..Settings::default()
    };
    let config = Config {
        model: Some(PathBuf::from("/command/b.nam")),
        cli_overrides: CliOverrides {
            model: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli_and_models(stored, config, vec![dir.path().to_path_buf()]);
    app.open_selector();
    app.load_selected_model();
    *lock(&app.engine.desired_model) = Some(chosen.clone());
    let saved = app.current_settings();
    assert_eq!(saved.model, Some(chosen.clone()));
    assert_eq!(saved.model_basename.as_deref(), Some("c.nam"));
    assert_eq!(saved.model_hash, crate::settings::file_hash(&chosen));
}

#[test]
fn model_directories_from_the_command_line_keep_the_saved_paths() {
    let stored_paths = vec![PathBuf::from("/saved/models")];
    let command_paths = vec![PathBuf::from("/command/models")];
    let stored = Settings {
        model_search_paths: stored_paths.clone(),
        ..Settings::default()
    };
    let config = Config {
        models_dirs: command_paths.clone(),
        cli_overrides: CliOverrides {
            model_search_paths: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli_and_models(stored, config, command_paths);
    assert_eq!(app.current_settings().model_search_paths, stored_paths);
}

#[test]
fn without_settings_the_command_line_model_and_directories_are_not_saved() {
    let stored = Settings::default();
    let config = Config {
        model: Some(PathBuf::from("/command/b.nam")),
        models_dirs: vec![PathBuf::from("/command/models")],
        cli_overrides: CliOverrides {
            model: true,
            model_search_paths: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let command_paths = config.resolved_models_dirs();
    let mut app = app_with_cli_and_models(stored, config, command_paths);
    *lock(&app.engine.desired_model) = Some(PathBuf::from("/command/b.nam"));
    let saved = app.current_settings();
    assert_eq!(saved.model, None);
    assert_eq!(saved.model_basename, None);
    assert_eq!(saved.model_hash, None);
    assert!(saved.model_search_paths.is_empty());
}

/// The IR of the command line plays, and the settings keep theirs until the
/// user picks another one.
#[test]
fn an_ir_given_on_the_command_line_is_not_saved() {
    let dir = TempDir::new("cli-ir");
    for name in ["given.wav", "other.wav"] {
        write_test_wav(&dir.path().join(name));
    }
    let given = dir.path().join("given.wav");
    let start = || {
        let stored = Settings {
            ir: Some(PathBuf::from("/saved/cab.wav")),
            cab_enabled: false,
            ..Settings::default()
        };
        let config = Config {
            initial_ir: Some(given.clone()),
            cli_overrides: CliOverrides {
                ir: true,
                ..CliOverrides::default()
            },
            ..Config::default()
        };
        let app = app_with_cli(stored, config);
        app.engine.controls.set_cab_enabled(true);
        app
    };
    let saved_ir = Some(PathBuf::from("/saved/cab.wav"));

    let mut app = start();
    assert_eq!(cab_name(&app), "given.wav");
    let saved = app.current_settings();
    assert_eq!(saved.ir, saved_ir);
    assert!(!saved.cab_enabled);
    // A preset saved now holds what plays.
    assert_eq!(app.playing_settings().ir, app.cab_path);

    // Another IR, or none, replaces it for good.
    app.cab_path = Some(dir.path().join("other.wav"));
    let saved = app.current_settings();
    assert_eq!(saved.ir, Some(dir.path().join("other.wav")));
    assert!(saved.cab_enabled);
    app.cab_path = app.command_line_ir.clone();
    assert_eq!(app.current_settings().ir, app.cab_path);

    // The cabinet switched off: the switch is saved, not the IR.
    let mut app = start();
    app.engine.controls.set_cab_enabled(false);
    app.current_settings();
    app.engine.controls.set_cab_enabled(true);
    let saved = app.current_settings();
    assert_eq!(saved.ir, saved_ir);
    assert!(saved.cab_enabled);
}

#[test]
fn cli_values_stay_out_of_settings_until_another_value_is_applied() {
    let stored = Settings {
        period: 256,
        rt_priority: 80,
        ..Settings::default()
    };
    let config = Config {
        period: 64,
        rt_priority: 55,
        cli_overrides: CliOverrides {
            period: true,
            buffer: true,
            rt_priority: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(stored, config);
    app.engine
        .telemetry
        .period_frames
        .store(64, Ordering::Relaxed);
    app.engine
        .telemetry
        .buffer_frames
        .store(256, Ordering::Relaxed);
    app.engine
        .telemetry
        .rt_priority
        .store(55, Ordering::Relaxed);

    app.change_period(1.0, false);
    assert_eq!(app.period, 96);
    app.page = Page::Audio;
    app.selected_control = audio_line(audio::Row::RtPriority);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.rt_priority, 60);

    let saved = app.current_settings();
    assert_eq!(saved.period, 256, "period");
    assert_eq!(saved.rt_priority, 80, "RT priority");
}

#[test]
fn an_applied_value_replaces_the_cli_value_in_settings() {
    let stored = Settings {
        period: 256,
        rt_priority: 80,
        ..Settings::default()
    };
    let config = Config {
        period: 64,
        rt_priority: 55,
        cli_overrides: CliOverrides {
            period: true,
            buffer: true,
            rt_priority: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(stored, config);
    app.engine
        .telemetry
        .period_frames
        .store(64, Ordering::Relaxed);
    app.engine
        .telemetry
        .buffer_frames
        .store(256, Ordering::Relaxed);
    app.engine
        .telemetry
        .rt_priority
        .store(55, Ordering::Relaxed);
    app.period = 96;
    app.buffer = 384;
    app.audio_dirty = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(!app.audio_dirty);
    app.engine
        .telemetry
        .period_frames
        .store(96, Ordering::Relaxed);

    let saved = app.current_settings();
    assert_eq!(saved.period, 96, "period");
}

#[test]
fn a_failed_model_choice_keeps_the_stored_model() {
    let dir = TempDir::new("lv4-model");
    let chosen = dir.path().join("chosen.nam");
    std::fs::write(&chosen, b"model").expect("model");
    let stored_model = PathBuf::from("/saved/old.nam");
    let stored = Settings {
        model: Some(stored_model.clone()),
        model_basename: Some("old.nam".to_string()),
        model_hash: Some(SAVED_MODEL_HASH.to_string()),
        ..Settings::default()
    };
    let command_model = PathBuf::from("/command/playing.nam");
    let config = Config {
        model: Some(command_model.clone()),
        cli_overrides: CliOverrides {
            model: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli_and_models(stored, config, vec![dir.path().to_path_buf()]);
    *lock(&app.engine.desired_model) = Some(command_model);
    app.open_selector();
    app.load_selected_model();

    let saved = app.current_settings();
    assert_eq!(saved.model, Some(stored_model));
    assert_eq!(saved.model_basename.as_deref(), Some("old.nam"));
    assert_eq!(saved.model_hash.as_deref(), Some(SAVED_MODEL_HASH));
}

#[test]
fn a_preset_saves_what_plays() {
    let preset_dir = TempDir::new("lv4-preset");
    let stored = Settings {
        model: Some(PathBuf::from("/saved/old.nam")),
        period: 256,
        ..Settings::default()
    };
    let playing = PathBuf::from("playing.nam");
    let config = Config {
        model: Some(playing.clone()),
        period: 64,
        buffer: 128,
        cli_overrides: CliOverrides {
            model: true,
            period: true,
            buffer: true,
            ..CliOverrides::default()
        },
        ir_dirs: isolated_ir_dirs(),
        ..Config::default()
    };
    let engine = Arc::new(EngineShared::new());
    engine.telemetry.set_engine_state(EngineState::Running);
    let (ui, _audio, _) = split_queues();
    let mut app = App::new(
        engine,
        ui,
        config,
        Vec::new(),
        Some(preset_dir.path().to_path_buf()),
        stored,
    );
    *lock(&app.engine.desired_model) = Some(playing.clone());
    app.engine
        .telemetry
        .period_frames
        .store(64, Ordering::Relaxed);
    app.page = Page::Presets;
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    for character in "playing".chars() {
        app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
    }
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

    let saved = Settings::load_preset(Some(preset_dir.path()), "playing")
        .expect("load preset")
        .expect("present");
    assert_eq!(saved.model, Some(playing));
    assert_eq!(saved.period, 64);
}

#[test]
fn a_value_applied_then_set_back_to_the_cli_value_is_saved() {
    let stored = Settings {
        period: 256,
        rt_priority: 80,
        ..Settings::default()
    };
    let config = Config {
        period: 64,
        rt_priority: 55,
        cli_overrides: CliOverrides {
            period: true,
            buffer: true,
            rt_priority: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(stored, config);
    app.engine
        .telemetry
        .period_frames
        .store(64, Ordering::Relaxed);
    app.engine
        .telemetry
        .buffer_frames
        .store(256, Ordering::Relaxed);
    app.engine
        .telemetry
        .rt_priority
        .store(55, Ordering::Relaxed);

    app.audio_dirty = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(!app.audio_dirty);
    let saved = app.current_settings();
    assert_eq!(saved.period, 256, "period before another value is applied");
    assert_eq!(
        saved.rt_priority, 80,
        "RT priority before another value is applied"
    );

    app.period = 96;
    app.rt_priority = 60;
    app.audio_dirty = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(!app.audio_dirty);
    app.engine
        .telemetry
        .period_frames
        .store(96, Ordering::Relaxed);
    app.engine
        .telemetry
        .rt_priority
        .store(60, Ordering::Relaxed);

    app.period = 64;
    app.rt_priority = 55;
    app.audio_dirty = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    assert!(!app.audio_dirty);
    app.engine
        .telemetry
        .period_frames
        .store(64, Ordering::Relaxed);
    app.engine
        .telemetry
        .rt_priority
        .store(55, Ordering::Relaxed);

    let saved = app.current_settings();
    assert_eq!(saved.period, 64, "period");
    assert_eq!(saved.rt_priority, 55, "RT priority");
}

#[test]
fn a_model_loaded_then_the_cli_model_again_is_saved() {
    let dir = TempDir::new("lv5-model");
    let cli = dir.path().join("cli.nam");
    let other = dir.path().join("other.nam");
    std::fs::write(&cli, b"model cli").expect("model cli");
    std::fs::write(&other, b"model other").expect("model other");
    let resolved_cli = crate::models::absolute_model_path(&cli).expect("resolved cli");
    let resolved_other = crate::models::absolute_model_path(&other).expect("resolved other");
    let stored = Settings {
        model: Some(PathBuf::from("/saved/stored.nam")),
        model_basename: Some("stored.nam".to_string()),
        model_hash: Some(SAVED_MODEL_HASH.to_string()),
        ..Settings::default()
    };
    let config = Config {
        model: Some(cli.clone()),
        cli_overrides: CliOverrides {
            model: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli_and_models(stored, config, vec![dir.path().to_path_buf()]);
    *lock(&app.engine.desired_model) = Some(resolved_cli.clone());
    *lock(&app.engine.desired_model) = Some(resolved_other);
    let _ = app.playing_settings();
    *lock(&app.engine.desired_model) = Some(resolved_cli.clone());
    let saved = app.current_settings();
    assert_eq!(saved.model, Some(resolved_cli));
    assert_eq!(saved.model_basename.as_deref(), Some("cli.nam"));
    assert_eq!(saved.model_hash, crate::settings::file_hash(&cli));
}

#[test]
fn the_cli_model_stays_out_when_its_path_no_longer_resolves() {
    let dir = TempDir::new("lv5-moved");
    let target = dir.path().join("real.nam");
    let cli = dir.path().join("cli.nam");
    std::fs::write(&target, b"model").expect("model");
    std::os::unix::fs::symlink(&target, &cli).expect("symlink");
    let resolved = crate::models::absolute_model_path(&cli).expect("resolved cli");
    let stored = Settings {
        model: Some(PathBuf::from("/saved/stored.nam")),
        model_basename: Some("stored.nam".to_string()),
        model_hash: Some(SAVED_MODEL_HASH.to_string()),
        ..Settings::default()
    };
    let config = Config {
        model: Some(cli.clone()),
        cli_overrides: CliOverrides {
            model: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli_and_models(stored, config, vec![dir.path().to_path_buf()]);
    *lock(&app.engine.desired_model) = Some(resolved);
    std::fs::remove_file(&cli).expect("remove cli");
    let saved = app.current_settings();
    assert_eq!(saved.model, Some(PathBuf::from("/saved/stored.nam")));
    assert_eq!(saved.model_basename.as_deref(), Some("stored.nam"));
    assert_eq!(saved.model_hash.as_deref(), Some(SAVED_MODEL_HASH));
}

#[test]
fn device_selector_finds_the_active_card_by_number_or_name() {
    let mut named = test_device(4, "A");
    named.card_id = "U192k".to_string();
    let devices = vec![named, test_device(1, "B")];

    for active in ["hw:4,0", "hw:CARD=U192k,DEV=0", "hw:U192k,0", "4"] {
        assert_eq!(
            active_device_index(&devices, active),
            Some(0),
            "active {active:?}"
        );
    }
    assert_eq!(active_device_index(&devices, "hw:1,0"), Some(1));
    assert_eq!(active_device_index(&devices, "hw:9,0"), None);
    assert_eq!(active_device_index(&devices, "not a device"), None);
}

#[test]
fn device_selector_selects_the_active_card_when_it_opens() {
    let mut app = test_app();
    let mut named = test_device(4, "A");
    named.card_id = "U192k".to_string();
    app.devices = vec![named, test_device(1, "B")];

    app.device = "hw:CARD=U192k,DEV=0".to_string();
    app.sync_selected_device();
    assert_eq!(app.selected_device, 0);

    app.device = "hw:1,0".to_string();
    app.sync_selected_device();
    assert_eq!(app.selected_device, 1);

    app.device = "hw:9,0".to_string();
    app.selected_device = 1;
    app.sync_selected_device();
    assert_eq!(app.selected_device, 0);
}

#[test]
fn device_selector_saves_the_card_name() {
    let (mut app, _audio) = test_app_with_queues();
    let mut named = test_device(4, "A");
    named.card_id = "U192k".to_string();
    app.devices = vec![named, test_device(1, "B")];
    app.selected_device = 0;
    app.device_open = true;

    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.device, "hw:CARD=U192k,DEV=0");
    assert!(app.audio_dirty);
    assert_eq!(
        app.status,
        "Target device: hw:CARD=U192k,DEV=0 (press a to apply)"
    );
    assert!(!app.device_open);
}

#[test]
fn device_selector_shows_the_form_it_will_save() {
    let mut app = screen_app("device-selector-wide");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("hw:CARD=U192k,DEV=0  Test card A"), "{text}");
    assert!(text.contains("hw:1,0  Test card B"), "{text}");
}

// `handle_preset_key`: the length cap counts characters, not bytes.
#[test]
fn preset_name_counts_characters() {
    let dir = TempDir::new("preset-chars");
    let (mut app, _audio, _ir) = app_with_presets(dir.path());
    app.page = Page::Presets;
    app.open_preset_save();
    for _ in 0..64 {
        app.handle_key(KeyEvent::new(KeyCode::Char('é'), KeyModifiers::NONE));
    }
    assert_eq!(app.preset_input.chars().count(), 64);
    assert_eq!(app.preset_input.len(), 128);
    app.handle_key(KeyEvent::new(KeyCode::Char('é'), KeyModifiers::NONE));
    assert_eq!(app.preset_input.chars().count(), 64);
}

// `handle_preset_key` (Backspace, Enter, Esc) and `Settings::preset_path`
// (empty and invalid preset names).
#[test]
fn preset_key_handling() {
    let dir = TempDir::new("preset-keys");
    let (mut app, mut audio, _ir) = app_with_presets(dir.path());
    app.page = Page::Presets;
    app.open_preset_save();
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Char('b'), KeyModifiers::NONE));
    assert_eq!(app.preset_input, "ab");
    app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
    assert_eq!(app.preset_input, "a");
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.preset_open);
    assert!(app.preset_input.is_empty());

    app.open_preset_save();
    app.preset_input = "   ".to_string();
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.status, "Preset name is empty.");
    assert!(app.preset_open);

    app.preset_input = "clean".to_string();
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.preset_open);
    assert_eq!(app.status, "Preset saved: clean");
    assert!(app.presets.contains(&"clean".to_string()));
    assert!(dir.path().join("clean.json").is_file());

    app.open_preset_save();
    app.preset_input = "bad/name".to_string();
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.status.starts_with("Preset: "));
    assert!(app.preset_open);
    assert!(!dir.path().join("bad").exists());

    app.open_preset_save();
    app.preset_input = "x".repeat(64);
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.preset_input.len(), 64);
    app.preset_input = "x".repeat(63);
    app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE));
    assert_eq!(app.preset_input.len(), 64);
    app.preset_input.clear();
    app.handle_key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::CONTROL));
    assert!(app.preset_input.is_empty());
    assert!(audio.commands.pop().is_none());
}

#[test]
fn saving_a_preset_logs_a_non_utf8_path_once() {
    use std::os::unix::ffi::OsStrExt;
    let dir = TempDir::new("preset-non-utf8");
    let (mut app, _audio, _ir) = app_with_presets(dir.path());
    app.page = Page::Presets;
    app.cab_path = Some(PathBuf::from(std::ffi::OsStr::from_bytes(
        b"/irs/i-\xff.wav",
    )));
    app.open_preset_save();
    app.preset_input = "non-utf8".to_string();
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert_eq!(app.status, "Preset saved: non-utf8");
    let message = "IR not remembered: its path is not UTF-8";
    let logs = lock(&app.engine.logs).messages();
    assert_eq!(
        logs.iter().filter(|log| log.as_str() == message).count(),
        1,
        "{logs:?}"
    );
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("non-utf8.json")).expect("read"))
            .expect("json");
    assert!(
        !json.as_object().expect("object").contains_key("ir"),
        "{json}"
    );
}

// `draw_tabs` applies fg(Cyan) + BOLD|UNDERLINED to the active title cells
// (see `Tabs::render`).  The `|` -> `^` mutant is
// equivalent here: BOLD and UNDERLINED are disjoint bits, so XOR equals OR.
#[test]
fn active_tab_style_is_cyan_with_bold_and_underline() {
    let mut app = test_app();
    let backend = TestBackend::new(120, 40);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();

    let y = 6;
    let start = (0..120)
        .find(|&x| buffer[(x, y)].symbol() == "A")
        .expect("Amp tab title");
    assert_eq!(buffer[(start, y)].symbol(), "A");
    assert_eq!(buffer[(start + 1, y)].symbol(), "m");
    assert_eq!(buffer[(start + 2, y)].symbol(), "p");
    for x in start..start + 3 {
        let style = buffer[(x, y)].style();
        assert_eq!(style.fg, Some(Color::Cyan));
        assert!(style.add_modifier.contains(Modifier::BOLD));
        assert!(style.add_modifier.contains(Modifier::UNDERLINED));
    }
    let dsp = (start + 3..120)
        .find(|&x| buffer[(x, y)].symbol() == "D")
        .expect("DSP tab title");
    let dsp_style = buffer[(dsp, y)].style();
    assert!(!dsp_style.add_modifier.contains(Modifier::BOLD));
    assert!(!dsp_style.add_modifier.contains(Modifier::UNDERLINED));
}

// centered_rect(120x40, 60, 30): margins (100-60)/2 = 20% and
// (100-30)/2 = 35%, so the popup is Rect(24, 14, 72, 12).
//
// The END margins are `centered_rect`'s third vertical and horizontal
// `Percentage` constraints.  In ratatui 0.29.0 a
// `Percentage(p)` constraint is an independent strong equality
// `segment.size == area.size * p / 100`
// (see `Constraint::Percentage`); the default flex is
// `Flex::Start`, which pins the
// first spacer to zero and lets the *last spacer* absorb the leftover
// (see `Flex::Start`).  The rect returned here is
// the middle segment, so it depends only on the first two constraints.  A
// mutant that merely shrinks the END margin (`/` -> `%` gives 0, `-` -> `/`
// gives 0 or 1 for the percentages actually passed) leaves the total at or
// below 100 % and therefore does not move the popup: equivalent, no case can
// see it.  Mutants that enlarge it (e.g. `/` -> `*`, `-` -> `+`) push the
// middle segment up/left and are already killed by this assertion.
#[test]
fn centered_rect_places_the_preset_popup() {
    assert_eq!(
        centered_rect(Rect::new(0, 0, 120, 40), 60, 30),
        Rect::new(24, 14, 72, 12)
    );
}

/// The inner rows of the "Save preset" popup, its top border row and its
/// bottom border row.
fn preset_popup_rows(app: &mut App, width: u16, height: u16) -> (Vec<String>, usize, usize) {
    let text = render_size(app, width, height);
    let rows: Vec<Vec<char>> = text
        .chars()
        .collect::<Vec<_>>()
        .chunks(width as usize)
        .map(|row| row.to_vec())
        .collect();
    let top = rows
        .iter()
        .position(|row| row.iter().collect::<String>().contains(" Save preset "))
        .expect("preset popup");
    let title = rows[top]
        .windows(" Save preset ".len())
        .position(|window| window.iter().collect::<String>() == " Save preset ")
        .expect("preset title");
    let x = rows[top][..title]
        .iter()
        .rposition(|character| *character == '┌')
        .expect("popup left border");
    let popup_width = centered_rect(Rect::new(0, 0, width, height), 60, 30).width as usize;
    let bottom = (top + 1..rows.len())
        .find(|&row| rows[row].get(x) == Some(&'└'))
        .expect("popup bottom border");
    let inner = rows[top + 1..bottom]
        .iter()
        .map(|row| {
            row[x + 1..x + popup_width - 1]
                .iter()
                .collect::<String>()
                .trim()
                .to_string()
        })
        .collect();
    (inner, top, bottom)
}

#[test]
fn save_preset_window_shows_every_line_at_sixty_by_eighteen_and_eighty_by_twenty_four() {
    for &(width, height, popup_height) in &[(60u16, 18u16, 8usize), (80, 24, 7)] {
        let mut app = screen_app("preset-name");
        let (rows, top, bottom) = preset_popup_rows(&mut app, width, height);
        assert_eq!(
            bottom - top + 1,
            popup_height,
            "{width}x{height}: the popup must be its wrapped content plus two borders"
        );
        assert_eq!(
            top,
            (height as usize - popup_height) / 2,
            "{width}x{height}: the popup must stay centered"
        );
        let joined = rows.join(" ");
        for line in [
            "Preset name:",
            "my tone_",
            "Enter: save  •  Esc: cancel",
            "Letters, digits, space, '-', '_' and '.'",
        ] {
            assert!(
                joined.contains(line),
                "{width}x{height}: missing {line:?} in {rows:?}"
            );
        }
        let input = rows
            .iter()
            .position(|row| row.contains("my tone_"))
            .expect("preset input line");
        assert_eq!(
            rows[input + 1],
            "",
            "{width}x{height}: the blank line is not visible"
        );
    }
}

// `handle_main_key`'s Up/Down arms walk the page control list and wrap at
// both ends; its `s` arm guards `self.page == Page::Presets`.
#[test]
fn main_control_list_wraps_and_preset_save_is_page_scoped() {
    let mut app = test_app();
    app.page = Page::Amp;
    assert_eq!(app.page_len(), 8);

    app.selected_control = 0;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(
        app.selected_control, 7,
        "Up from the first row wraps to the last"
    );
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(
        app.selected_control, 0,
        "Down from the last row wraps to the first"
    );
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.selected_control, 3);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.selected_control, 2);

    app.page = Page::Presets;
    app.selected_control = 0;
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    assert!(
        app.preset_open,
        "'s' opens the preset popup on the Presets page"
    );

    app.preset_open = false;
    app.page = Page::Amp;
    let status = app.status.clone();
    app.handle_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
    assert!(
        !app.preset_open,
        "'s' must do nothing outside the Presets page"
    );
    assert_eq!(app.status, status);
}

/// `page_len` drives Up/Down wrapping and the selection clamp.  Cover every
/// page: the length must be the one the page's own control list has.
#[test]
fn every_page_reports_the_controls_it_draws() {
    let mut app = test_app();
    app.system_report = Some(snapshot_system_report());
    for page in Page::ALL {
        app.page = page;
        let drawn = match page {
            Page::Amp => super::pages::amp::items(&app).len(),
            Page::Dsp => super::pages::dsp::items(&app).len(),
            Page::Cabinet => super::pages::cabinet::items(&app).len(),
            Page::Audio => super::pages::audio::items(&app).len(),
            Page::Model => super::pages::model::items().len(),
            Page::Presets => super::pages::presets::items(&app).len(),
            Page::System => super::pages::system::selectable_count(app.system_report.as_ref()),
        };
        assert_eq!(app.page_len(), drawn, "{}", page.label());
        assert!(drawn > 0, "{} has no control", page.label());
        if page != Page::System {
            app.selected_control = 0;
            app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
            assert_eq!(app.selected_control, drawn - 1, "{}", page.label());
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
            assert_eq!(app.selected_control, 0, "{}", page.label());
        }
    }
}

// `handle_ir_key`'s `r` arm calls `open_ir_selector`, which rescans
// `ir_dirs` and refills `ir_files`.
#[test]
fn ir_selector_r_rescans_the_ir_directories() {
    let dir = TempDir::new("ir-rescan");
    let wav = dir.path().join("cab.wav");
    write_test_wav(&wav);
    std::fs::write(dir.path().join("notes.txt"), b"not an IR").expect("non-wav fixture");

    let mut app = test_app();
    app.ir_dirs = vec![dir.path().to_path_buf()];
    app.ir_files.clear();
    app.selected_ir = 0;
    app.ir_open = true;
    app.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));

    assert!(app.ir_open);
    assert_eq!(app.ir_files, vec![wav]);
}

// `handle_selector_key`'s Delete arm clears the filter, its F5 arm rescans
// `models_dirs`, and its plain-character arm keeps `u` as a filter character,
// not the Ctrl-U clear.
#[test]
fn selector_delete_f5_and_plain_u() {
    let (mut app, _audio, dir) = selector_app();
    app.filter = "amp".to_string();
    app.apply_filter();
    assert_eq!(app.filtered.len(), 1);

    app.handle_key(KeyEvent::new(KeyCode::Delete, KeyModifiers::NONE));
    assert_eq!(app.filter, "");
    assert_eq!(app.filtered.len(), 3);

    std::fs::write(dir.path().join("delta.nam"), b"model").expect("new model fixture");
    app.handle_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE));
    assert_eq!(app.models.len(), 4);
    assert!(app.models.iter().any(|entry| entry.name == "delta"));
    assert_eq!(app.status, "4 models found.");

    app.filter.clear();
    app.apply_filter();
    app.handle_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::NONE));
    assert_eq!(app.filter, "u", "plain 'u' must be appended to the filter");
    assert_eq!(app.filtered.len(), 0);
}

#[test]
fn model_selector_footer_names_ctrl_u_and_f5() {
    let mut app = screen_app("model-selector");
    let text = render_size(&mut app, 120, 40);
    assert!(
        text.contains("↑↓ select  •  Enter load  •  Ctrl-U clear  •  F5 rescan"),
        "{text}"
    );
    assert!(!text.contains("Backspace clear"), "{text}");
}

#[test]
fn device_selector_footer_says_choose() {
    let mut app = screen_app("device-selector-wide");
    let text = render_size(&mut app, 120, 40);
    assert!(
        text.contains("↑↓ select  Enter choose  r rescan  Esc close"),
        "{text}"
    );
    assert!(!text.contains("Enter apply"), "{text}");
}

#[test]
fn footer_keeps_the_help_line_when_messages_overflow() {
    let mut app = screen_app("footer-loader-alsa");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("? help"), "{text}");
    assert!(text.contains("ALSA: alsa note"), "{text}");
    assert!(!text.contains("Loader: loader note"), "{text}");
}

#[test]
fn selector_footers_fit_at_sixty_by_eighteen() {
    let mut app = screen_app("model-selector");
    let text = render_size(&mut app, 60, 18);
    assert!(text.contains("Ctrl-U") && text.contains("rescan"), "{text}");
    let mut app = screen_app("device-selector-wide");
    let text = render_size(&mut app, 60, 18);
    assert!(
        text.contains("choose") && text.contains("Esc close"),
        "{text}"
    );
}

#[test]
fn system_footer_matches_the_system_keys() {
    let mut app = test_app();
    app.page = Page::System;
    let text = render_size(&mut app, 120, 40);
    assert!(
        text.contains(
            "Tab page  ↑↓  a apply  b bypass  m models  r refresh  l log  ? help  q quit"
        ),
        "{text}"
    );
    assert!(!text.contains("↑↓/←→"), "{text}");
}

#[test]
fn footer_names_the_log_key() {
    let mut app = screen_app("amp");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("l log"), "{text}");
}

#[test]
fn footer_keeps_the_help_line_at_sixty_by_eighteen() {
    let mut app = screen_app("footer-loader-alsa");
    let text = render_size(&mut app, 60, 18);
    assert!(text.contains("l log") && text.contains("q quit"), "{text}");
}

#[test]
fn log_opens_and_closes_with_each_key_without_quitting() {
    for close in [
        KeyCode::Esc,
        KeyCode::Char('l'),
        KeyCode::Char('q'),
        KeyCode::Enter,
    ] {
        let mut app = test_app();
        app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
        assert!(app.log_open);
        app.handle_key(KeyEvent::new(close, KeyModifiers::NONE));
        assert!(!app.log_open);
        assert!(!app.quit);
    }
}

#[test]
fn log_cleans_control_and_escape_characters_before_display() {
    let mut app = test_app();
    app.engine
        .log("model \u{1b}[31mred\u{1b}[0m \u{7} bell \u{202e} bidi");
    app.log_open = true;
    app.log_scroll = usize::MAX;
    let text = render_size(&mut app, 100, 30);
    assert!(
        !text.contains('\u{1b}'),
        "escape reached the log cells: {text:?}"
    );
    assert!(
        !text.contains('\u{7}'),
        "bell reached the log cells: {text:?}"
    );
    assert!(
        !text.contains('\u{202e}'),
        "bidi control reached the log cells: {text:?}"
    );
    assert!(
        text.contains("model red bell bidi"),
        "cleaned message missing: {text}"
    );
}

#[test]
fn log_shows_messages_oldest_to_newest_and_opens_at_recent() {
    let mut app = test_app();
    app.engine.log("message one");
    app.engine.log("message two");
    app.engine.log("message three");
    app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    let text = render_size(&mut app, 120, 40);
    let first = text.find("message one").expect("first message");
    let second = text.find("message two").expect("second message");
    let third = text.find("message three").expect("third message");
    assert!(first < second && second < third, "{text}");
    assert_eq!(app.log_scroll, 0, "three messages fit");

    let mut app = test_app();
    for index in 0..30 {
        app.engine.log(format!("message {index}"));
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("message 29"), "{text}");
    assert!(!text.contains("message 0"), "{text}");
    assert!(app.log_scroll > 0, "{text}");
}

#[test]
fn log_scroll_stops_at_both_ends() {
    let mut app = test_app();
    for index in 0..40 {
        app.engine.log(format!("message {index}"));
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    let bottom = app.log_scroll;
    assert!(bottom > 0);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    assert_eq!(app.log_scroll, bottom);
    app.handle_key(KeyEvent::new(KeyCode::Home, KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    assert_eq!(app.log_scroll, 0);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    assert_eq!(app.log_scroll, 0);
    app.handle_key(KeyEvent::new(KeyCode::End, KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    assert_eq!(app.log_scroll, bottom);
    app.handle_key(KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    assert!(app.log_scroll < bottom);
}

#[test]
fn log_arrow_keys_move_one_line_from_the_middle() {
    let mut app = test_app();
    for index in 0..40 {
        app.engine.log(format!("message {index}"));
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    app.log_scroll = 5;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.log_scroll, 4);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.log_scroll, 5);
}

#[test]
fn log_page_down_from_the_top_advances_one_page() {
    let mut app = test_app();
    for index in 0..40 {
        app.engine.log(format!("message {index}"));
    }
    app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    let page = app.log_page_height;
    let bottom = app.log_scroll;
    assert!(page > 0 && bottom > page);
    app.log_scroll = 0;
    app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    assert_eq!(app.log_scroll, page.min(bottom));
}

#[test]
fn log_wraps_long_messages_and_words() {
    let mut app = test_app();
    app.engine.log("word ".repeat(30));
    app.engine.log("x".repeat(600));
    app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    let _ = render_size(&mut app, 60, 18);
    assert!(app.log_page_height > 0);
    assert!(app.log_scroll > 0);
    assert_eq!(wrapped_lines(&"word ".repeat(30), 20), 8);
    assert_eq!(wrapped_lines(&"x".repeat(600), 20), 30);
}

#[test]
fn log_empty_says_no_messages() {
    let mut app = test_app();
    app.handle_key(KeyEvent::new(KeyCode::Char('l'), KeyModifiers::NONE));
    let text = render_size(&mut app, 80, 24);
    assert!(text.contains("No messages yet."), "{text}");
    assert_eq!(app.log_scroll, 0);
}

#[test]
fn header_counters_have_one_name_in_every_layout() {
    for &(width, height, mode) in &[
        (120u16, 40u16, "large"),
        (80, 24, "compact"),
        (77, 24, "narrow"),
    ] {
        let mut app = screen_app("amp");
        let text = render_size(&mut app, width, height);
        let expected: &[&str] = match mode {
            "large" => &[
                "Lat 12.0 ms",
                "Xruns 0/0",
                "Loads 4/0",
                "Audio alloc 0/0",
                "Clip 0/0",
            ],
            "compact" => &[
                "Lat 12.0 ms",
                "Xruns 0/0",
                "Loads 4/0",
                "Audio alloc 0/0",
                "Clip 0/0",
            ],
            "narrow" => &["Lat 12.0 ms", "Xruns 0/0", "Loads 4/0"],
            _ => unreachable!(),
        };
        for line in expected {
            assert!(text.contains(line), "{mode}: missing {line:?}\n{text}");
        }
        let old: &[&str] = match mode {
            "large" => &[
                "lat 12.0",
                "xr 0/0",
                "models 4/0",
                "  alloc 0/0",
                "clip in/out",
            ],
            "compact" => &[
                "xruns 0/0",
                "models 4/0",
                "alloc/dealloc 0/0",
                "clip in/out",
            ],
            "narrow" => &["mod 4/0", "xr 0/0"],
            _ => unreachable!(),
        };
        for line in old {
            assert!(!text.contains(line), "{mode}: still has {line:?}");
        }
    }
}

// The real version and codename make the title 60 columns wide, two more than
// the 58 that a 60-column block leaves between its corners.  The tagline must
// be left out rather than truncated, and the head must stay centered.
#[test]
fn narrow_title_leaves_out_the_tagline_instead_of_truncating_it() {
    let mut app = screen_app("amp");
    app.version = "0.3.0-dev.3".to_string();
    app.codename = "Finländaren".to_string();
    let text = render_size(&mut app, 60, 18);
    let top: String = text.chars().take(60).collect();
    assert_eq!(
        top,
        "┌─────────── nam-tui 0.3.0-dev.3 \"Finländaren\" ────────────┐"
    );
}

fn trace_app(path: &str) -> App {
    let mut app = test_app();
    app.config.trace = Some(PathBuf::from(path));
    app
}

fn trace_log(app: &App) -> Vec<String> {
    lock(&app.engine.logs)
        .messages()
        .into_iter()
        .filter(|message| message.starts_with("Trace:"))
        .collect()
}

fn title_row(app: &mut App, width: u16, height: u16) -> String {
    render_size(app, width, height)
        .chars()
        .take(width as usize)
        .collect()
}

#[test]
fn trace_badge_matches_the_state_at_both_sizes() {
    for &(state, badge) in &[
        (TraceState::Off, None),
        (TraceState::Recording, Some("TRACE")),
        (TraceState::Full, Some("TRACE full")),
        (TraceState::Restarted, Some("TRACE stopped")),
    ] {
        for &(width, height) in &[(80u16, 24u16), (60, 18)] {
            let mut app = trace_app("trace.tsv");
            app.engine.trace_state.set(state);
            let top = title_row(&mut app, width, height);
            match badge {
                Some(badge) => {
                    assert!(
                        top.contains(badge),
                        "{state:?} at {width}x{height}: missing {badge:?} in {top:?}"
                    );
                }
                None => assert!(
                    !top.contains("TRACE"),
                    "{state:?} at {width}x{height}: unexpected badge in {top:?}"
                ),
            }
        }
    }
}

#[test]
fn trace_log_gets_one_line_per_transition() {
    let mut app = trace_app("trace.tsv");
    app.engine.trace_state.set(TraceState::Recording);
    render_size(&mut app, 80, 24);
    render_size(&mut app, 80, 24);
    assert_eq!(
        trace_log(&app),
        vec!["Trace: recording to trace.tsv; the file is written when nam-tui quits."]
    );

    app.engine.trace_state.set(TraceState::Full);
    render_size(&mut app, 80, 24);
    render_size(&mut app, 80, 24);
    assert_eq!(
        trace_log(&app),
        vec![
            "Trace: recording to trace.tsv; the file is written when nam-tui quits.",
            "Trace: buffer full, recording stopped; the file is written when nam-tui quits.",
        ]
    );
}

#[test]
fn trace_log_replays_a_missed_recording_line() {
    let mut app = trace_app("trace.tsv");
    app.engine.trace_state.set(TraceState::Full);
    render_size(&mut app, 80, 24);
    render_size(&mut app, 80, 24);
    assert_eq!(
        trace_log(&app),
        vec![
            "Trace: recording to trace.tsv; the file is written when nam-tui quits.",
            "Trace: buffer full, recording stopped; the file is written when nam-tui quits.",
        ]
    );
}

#[test]
fn trace_log_reports_a_restart_after_a_missed_recording_line() {
    let mut app = trace_app("trace.tsv");
    app.engine.trace_state.set(TraceState::Restarted);
    render_size(&mut app, 80, 24);
    assert_eq!(
        trace_log(&app),
        vec![
            "Trace: recording to trace.tsv; the file is written when nam-tui quits.",
            "Trace: stopped by an audio restart; the file is written when nam-tui quits.",
        ]
    );
}

#[test]
fn without_trace_the_title_has_no_badge_and_the_log_no_trace_line() {
    let mut app = test_app();
    let top = title_row(&mut app, 80, 24);
    assert!(!top.contains("TRACE"), "unexpected badge in {top:?}");
    assert!(trace_log(&app).is_empty());
}

#[test]
fn help_explains_header_counters() {
    let mut app = screen_app("amp");
    app.help_open = true;
    for &(width, height) in &[(120u16, 40u16), (80, 24)] {
        let text = render_size(&mut app, width, height);
        for line in [
            "Xruns 0/0        capture / playback xruns",
            "Clip 0/0         input / output clips",
            "Loads 4/0        model loads started / failed",
            "Audio alloc 0/0  audio thread allocations / frees (should be 0)",
        ] {
            assert!(
                text.contains(line),
                "{width}x{height}: missing help line {line:?}\n{text}"
            );
        }
    }
}

fn signal_line(app: &mut App, label: &str) -> String {
    let backend = TestBackend::new(120, 40);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    let width = buffer.area.width as usize;
    for cells in buffer.content().chunks(width) {
        let left: String = cells[..46].iter().map(|cell| cell.symbol()).collect();
        if let Some(start) = left.find(&format!("{label} ")) {
            let end = left.rfind('│').expect("Signal right border");
            return left[start..end].trim_end().to_string();
        }
    }
    panic!("signal line {label} not found");
}

#[test]
fn signal_level_bar_is_beside_the_label() {
    let mut app = screen_app("amp");
    let peak = app.engine.telemetry.input_peak();
    let line = signal_line(&mut app, "Input");
    let prefix = format!("Input  {:>6} dB  ", level_db(peak));
    assert!(line.starts_with(&prefix), "{line:?}");
    let bar = &line[prefix.len()..];
    assert!(!bar.is_empty());
    assert!(bar.chars().all(|c| c == '█' || c == '░'), "{bar:?}");
    let width = bar.chars().count();
    let filled = bar.chars().filter(|c| *c == '█').count();
    assert_eq!(
        filled,
        (peak_ratio(peak) * width as f64).round() as usize,
        "{line:?}"
    );
    assert_eq!(filled + bar.chars().filter(|c| *c == '░').count(), width);
}

#[test]
fn signal_level_bar_extremes() {
    let mut app = screen_app("amp");
    app.engine.telemetry.set_levels(1.0, 0, 1.0, 0);
    let line = signal_line(&mut app, "Input");
    let bar = &line[line.find("dB  ").expect("prefix") + 4..];
    assert!(!bar.is_empty());
    assert!(bar.chars().all(|c| c == '█'), "{bar:?}");

    app.engine.telemetry.set_levels(0.0, 0, 0.0, 0);
    let line = signal_line(&mut app, "Input");
    let bar = &line[line.find("dB  ").expect("prefix") + 4..];
    assert!(!bar.is_empty());
    assert!(bar.chars().all(|c| c == '░'), "{bar:?}");
}

#[test]
fn signal_panel_has_no_gauge_label_style() {
    let mut app = screen_app("amp");
    let backend = TestBackend::new(120, 40);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    for (index, cell) in buffer.content().iter().enumerate() {
        assert!(
            !(cell.fg == Color::Reset && cell.bg == Color::Green),
            "gauge label style at column {} row {}",
            index % 120,
            index / 120
        );
    }
}

#[test]
fn control_sequences_do_not_reach_model_and_ir_names() {
    let dir = TempDir::new("control-names");
    let model_path = dir.path().join("amp\x1b[31m\u{202e}.nam");
    std::fs::write(&model_path, b"model").expect("model");

    let mut app = screen_app("amp");
    app.models_dirs = vec![dir.path().to_path_buf()];
    app.reload_models(false);
    app.open_selector();
    let selector = render_size(&mut app, 120, 40);
    assert!(!selector.contains("[31m"), "{selector}");
    assert!(!selector.contains('\u{202e}'));

    app.selector_open = false;
    app.engine
        .telemetry
        .model_path
        .write(model_path.to_string_lossy().as_bytes());
    let header = render_size(&mut app, 120, 40);
    assert!(!header.contains("[31m"), "{header}");
    assert!(!header.contains('\u{202e}'));

    let ir_path = PathBuf::from("/irs/cab\x1b[31m\u{202e}.wav");
    app.ir_files = vec![ir_path.clone()];
    app.ir_open = true;
    let ir_selector = render_size(&mut app, 120, 40);
    assert!(!ir_selector.contains("[31m"), "{ir_selector}");
    assert!(!ir_selector.contains('\u{202e}'));

    app.ir_open = false;
    app.cab_path = Some(ir_path);
    app.page = Page::Cabinet;
    let cabinet = render_size(&mut app, 120, 40);
    assert!(!cabinet.contains("[31m"), "{cabinet}");
    assert!(!cabinet.contains('\u{202e}'));

    app.page = Page::Model;
    let model_page = render_size(&mut app, 120, 40);
    assert!(!model_page.contains("[31m"), "{model_page}");
    assert!(!model_page.contains('\u{202e}'));

    app.engine
        .telemetry
        .model_message
        .write("amp\x1b[31m\u{202e} loaded".as_bytes());
    let footer = render_size(&mut app, 120, 40);
    assert!(!footer.contains("[31m"), "{footer}");
    assert!(!footer.contains('\u{202e}'));
}

#[test]
fn model_summary_lines_match_the_snapshot_state() {
    let mut app = screen_app("model");
    let text = render_size(&mut app, 120, 40);
    for line in [
        "Model: Test Model — Steve",
        "Gear: Darkglass Electronics Microtubes 900 v2  •  amp, clean",
        "Architecture: WaveNet / A1 small, specialized  •  48000 Hz",
        "Cost: 120 ns/sample (~61 µs/block at 4x)  •  2% of a P128 block",
    ] {
        assert!(text.contains(line), "missing {line:?} in\n{text}");
    }
}

#[test]
fn model_summary_without_metadata_uses_the_file_name_and_unknown_gear() {
    let mut app = screen_app("model");
    let telemetry = &app.engine.telemetry;
    telemetry.model_has_metadata.store(false, Ordering::Relaxed);
    telemetry.model_name.clear();
    telemetry.model_author.clear();
    telemetry.model_gear.clear();
    telemetry.model_kind.clear();
    telemetry.model_file_name.write(b"linear.nam");
    telemetry.model_arch.write(b"Linear");
    telemetry.model_topology.write(b"identity");
    telemetry.model_profile.write(b"specialized");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Model: linear.nam"), "{text}");
    assert!(text.contains("Gear: unknown"), "{text}");
    assert!(!text.contains("Model: linear.nam — "), "{text}");
}

#[test]
fn model_summary_is_one_line_without_a_model() {
    let mut app = screen_app("model-none-adaptive-off");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Model: none"), "{text}");
    assert!(!text.contains("Gear:"), "{text}");
}

#[test]
fn model_summary_fits_the_six_lines_at_100x30() {
    let mut app = screen_app("model");
    let text = render_size(&mut app, 100, 30);
    for line in [
        "Model: Test Model — Steve",
        "Gear: Darkglass Electronics Microtubes 900 v2",
        "  •  amp, clean",
        "Architecture: WaveNet / A1 small, specialized  •  48000 Hz",
        "Cost: 120 ns/sample (~61 µs/block at 4x)",
        "  •  2% of a P128 block",
    ] {
        assert!(text.contains(line), "missing {line:?} in\n{text}");
    }
}

#[test]
fn model_summary_is_hidden_at_80x24() {
    let mut app = screen_app("model");
    let text = render_size(&mut app, 80, 24);
    assert!(!text.contains("Model: Test Model"), "{text}");
    assert!(!text.contains("Gear:"), "{text}");
}

#[test]
fn model_details_show_the_fixture_facts() {
    let (_, input_mult, output_mult, arch, topology, rate) = fixture_facts("metadata_full.nam");
    let mut app = screen_app("model");
    publish_fixture_facts(&app, "metadata_full.nam");
    app.engine.telemetry.model_arch.write(arch.as_bytes());
    app.engine
        .telemetry
        .model_topology
        .write(topology.as_bytes());
    app.engine.telemetry.model_profile.write(b"specialized");
    app.engine
        .telemetry
        .model_sample_rate
        .store(rate, Ordering::Relaxed);
    app.page = Page::Model;
    app.details_open = true;
    let text = render_size(&mut app, 120, 40);
    let input_db = 20.0 * input_mult.log10();
    let output_db = 20.0 * output_mult.log10();
    for line in [
        "Declared by the creator".to_string(),
        "  Name          Fixture Full".to_string(),
        "  Author        nam-tui tests".to_string(),
        "  Gear          Test Make Test Model 1".to_string(),
        "  Type          amp, clean".to_string(),
        "  Date          2026-12-03".to_string(),
        "  Levels        in 12.0 dBu, out 8.0 dBu".to_string(),
        "  Loudness      -18.5 dB".to_string(),
        "  Validation ESR 0.1250".to_string(),
        "  Training delay not declared".to_string(),
        "Read from the file".to_string(),
        "  File          metadata_full.nam".to_string(),
        "  Format        .nam".to_string(),
        format!("  Architecture  {arch} / {topology}, specialized"),
        format!("  Rate          {rate} Hz"),
        "  Quality       fixed".to_string(),
        "Measured at load".to_string(),
        "  Cost          120 ns/sample (~61 µs/block at 4x)".to_string(),
        "  Budget        2% of a P128 block".to_string(),
        "Applied".to_string(),
        format!("  Calibration   input {input_db:+.1} dB, output {output_db:+.1} dB"),
    ] {
        assert!(text.contains(&line), "missing {line:?} in\n{text}");
    }
}

/// Two figures, each where it comes from: the file, then nam-tui.
#[test]
fn model_details_show_the_measured_loudness_only_when_there_is_one() {
    let mut app = screen_app("model");
    app.page = Page::Model;
    app.details_open = true;
    for (measured, rows) in [(f32::NAN, 1), (-17.2, 2)] {
        publish_fixture_facts(&app, "metadata_full.nam");
        let level = &app.engine.telemetry.model_measured_loudness;
        level.store(measured.to_bits(), Ordering::Relaxed);
        let text = render_size(&mut app, 120, 40);
        assert_eq!(text.matches("  Loudness      -").count(), rows, "{text}");
        assert_eq!(text.contains("  Loudness      -17.2 dB"), rows == 2);
    }
}

#[test]
fn model_details_show_the_calibrated_training_delay() {
    let mut app = screen_app("model");
    publish_fixture_facts(&app, "lstm_small.nam");
    app.page = Page::Model;
    app.details_open = true;
    let text = render_size(&mut app, 120, 40);
    assert!(
        text.contains("  Training delay -17 samples, calibrated"),
        "{text}"
    );
    assert!(!text.contains("peaks disagree"), "{text}");
    assert!(!text.contains("at the search limit"), "{text}");
}

#[test]
fn model_details_show_a_manual_training_delay_with_both_warnings() {
    use crate::nam::model::{TrainingDelay, TrainingDelayWarnings};

    let (mut facts, ..) = fixture_facts("metadata_full.nam");
    facts.training_delay = TrainingDelay::Manual(12);
    facts.training_delay_warnings = TrainingDelayWarnings {
        disagreement_too_high: true,
        matches_lookahead: true,
    };
    let mut app = screen_app("model");
    publish_facts(&app.engine.telemetry, &facts);
    app.page = Page::Model;
    app.details_open = true;
    let text = render_size(&mut app, 168, 40);
    assert!(
        text.contains(
            "  Training delay 12 samples, set by hand (peaks disagree, at the search limit)"
        ),
        "{text}"
    );
}

#[test]
fn model_details_show_a_calibrated_training_delay_with_both_warnings() {
    use crate::nam::model::{TrainingDelay, TrainingDelayWarnings};

    let (mut facts, ..) = fixture_facts("metadata_full.nam");
    facts.training_delay = TrainingDelay::Calibrated(5);
    facts.training_delay_warnings = TrainingDelayWarnings {
        disagreement_too_high: true,
        matches_lookahead: true,
    };
    let mut app = screen_app("model");
    publish_facts(&app.engine.telemetry, &facts);
    app.page = Page::Model;
    app.details_open = true;
    let text = render_size(&mut app, 168, 40);
    assert!(
        text.contains(
            "  Training delay 5 samples, calibrated (peaks disagree, at the search limit)"
        ),
        "{text}"
    );
}

#[test]
fn model_details_show_a_not_detected_training_delay() {
    use crate::nam::model::TrainingDelay;

    let (mut facts, ..) = fixture_facts("metadata_full.nam");
    facts.training_delay = TrainingDelay::NotDetected;
    let mut app = screen_app("model");
    publish_facts(&app.engine.telemetry, &facts);
    app.page = Page::Model;
    app.details_open = true;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("  Training delay not detected"), "{text}");
}

#[test]
fn model_details_show_three_qualities_for_the_container() {
    let mut app = screen_app("model");
    publish_fixture_facts(&app, "slimmable_container.nam");
    app.engine.telemetry.model_arch.write(b"LSTM");
    app.engine.telemetry.model_topology.write(b"3 tiers");
    app.engine.telemetry.model_profile.write(b"specialized");
    app.page = Page::Model;
    app.details_open = true;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("  Quality       3 steps"), "{text}");
}

#[test]
fn model_details_without_metadata_say_so() {
    let mut app = screen_app("model");
    publish_fixture_facts(&app, "linear.nam");
    app.engine.telemetry.model_arch.write(b"Linear");
    app.engine.telemetry.model_topology.write(b"identity");
    app.engine.telemetry.model_profile.write(b"specialized");
    app.engine
        .telemetry
        .model_sample_rate
        .store(48_000, Ordering::Relaxed);
    app.page = Page::Model;
    app.details_open = true;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("  No metadata in this file."), "{text}");
    assert!(text.contains("  File          linear.nam"), "{text}");
    assert!(text.contains("  Format        .nam"), "{text}");
    assert!(text.contains("  Quality       fixed"), "{text}");
    assert!(!text.contains("  Name          "), "{text}");
}

#[test]
fn the_model_page_says_when_the_rate_is_assumed() {
    let mut app = screen_app("model");
    let telemetry = &app.engine.telemetry;
    telemetry.model_rate_assumed.store(true, Ordering::Relaxed);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("•  48000 Hz, assumed"), "{text}");

    app.details_open = true;
    let line = "  Rate          48000 Hz, assumed: the file does not say";
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains(line), "{text}");

    // No rate at all: nothing was assumed.
    let telemetry = &app.engine.telemetry;
    telemetry.model_sample_rate.store(0, Ordering::Relaxed);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("  Rate          unknown"), "{text}");
}

#[test]
fn model_info_says_gear_unknown_when_either_operand_is_missing() {
    let mut app = screen_app("model");
    let (mut facts, ..) = fixture_facts("metadata_full.nam");
    facts.has_metadata = false;
    publish_facts(&app.engine.telemetry, &facts);
    app.engine.telemetry.set_model_state(ModelState::Active);
    app.page = Page::Model;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Gear: unknown"), "{text}");

    let mut app = screen_app("model");
    let (mut facts, ..) = fixture_facts("metadata_full.nam");
    facts.gear = crate::nam::model::FixedText::from_text("");
    publish_facts(&app.engine.telemetry, &facts);
    app.engine.telemetry.set_model_state(ModelState::Active);
    app.page = Page::Model;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Gear: unknown"), "{text}");
}

#[test]
fn model_details_levels_show_one_unknown_side() {
    let mut app = screen_app("model");
    publish_fixture_facts(&app, "metadata_full.nam");
    app.engine
        .telemetry
        .model_input_dbu
        .store(f32::NAN.to_bits(), Ordering::Relaxed);
    app.page = Page::Model;
    app.details_open = true;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("in unknown, out 8.0 dBu"), "{text}");
}

#[test]
fn model_details_open_scroll_and_close() {
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.details_open);
    let _ = render_size(&mut app, 80, 24);
    let before = app.details_scroll;
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.details_scroll, before + 1);
    app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.details_open);
    assert!(!app.quit);
}

#[test]
fn model_details_up_scrolls_back_and_stops_at_zero() {
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.details_open);
    let _ = render_size(&mut app, 80, 24);
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    assert_eq!(app.details_scroll, 2);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.details_scroll, 1);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.details_scroll, 0);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(app.details_scroll, 0);
}

#[test]
fn model_details_backtab_closes_and_moves_to_the_previous_page() {
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    for _ in 0..4 {
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    assert_eq!(app.details_scroll, 4);
    let previous = app.page.previous();
    app.handle_key(KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT));
    assert!(!app.details_open);
    assert_eq!(app.details_scroll, 0);
    assert_eq!(app.page, previous);
}

#[test]
fn details_scroll_stops_at_its_last_line() {
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.details_open);
    let _ = render_size(&mut app, 80, 24);
    for _ in 0..100 {
        app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    assert_eq!(
        app.details_scroll, app.details_max_scroll,
        "Down must stop at the last line"
    );
    let bottom = render_size(&mut app, 80, 24);
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(
        app.details_scroll + 1,
        app.details_max_scroll,
        "one Up must move one line back"
    );
    let after = render_size(&mut app, 80, 24);
    assert_ne!(
        bottom, after,
        "one Up after scrolling past the bottom must move the view"
    );
}

#[test]
fn details_draw_clamps_a_scroll_past_the_end() {
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let _ = render_size(&mut app, 80, 24);
    let bottom = app.details_max_scroll;
    app.details_scroll = usize::MAX;
    let _ = render_size(&mut app, 80, 24);
    assert_eq!(app.details_scroll, bottom);
}

#[test]
fn model_details_q_quits() {
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.details_open);
    app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
    assert!(app.quit);
}

#[test]
fn model_details_hint_is_a_single_line() {
    // A taller hint Rect is clipped: Paragraph draws its one line at y.
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let text = render_size(&mut app, 120, 40);
    assert_eq!(text.matches("↑↓ scroll  •  Esc close").count(), 1, "{text}");
}

#[test]
fn model_details_hint_does_not_style_the_page_border() {
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    let backend = TestBackend::new(120, 40);
    let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| app.draw(frame)).expect("draw");
    let buffer = terminal.backend().buffer();
    let border = &buffer[(60, 34)];
    assert_eq!(border.symbol(), "─", "page block bottom border");
    assert_eq!(
        border.fg,
        Color::Blue,
        "the hint paragraph must not style the page border"
    );
}

#[test]
fn model_details_rate_is_unknown_at_zero_and_shown_at_one() {
    let mut app = screen_app("model");
    publish_fixture_facts(&app, "metadata_full.nam");
    app.engine.telemetry.set_model_state(ModelState::Active);
    app.page = Page::Model;
    app.details_open = true;

    app.engine
        .telemetry
        .model_sample_rate
        .store(0, Ordering::Relaxed);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("  Rate          unknown"), "{text}");
    assert!(!text.contains("Rate          0 Hz"), "{text}");

    app.engine
        .telemetry
        .model_sample_rate
        .store(1, Ordering::Relaxed);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("  Rate          1 Hz"), "{text}");
}

#[test]
fn model_details_close_when_the_page_changes() {
    let mut app = screen_app("model");
    app.selected_control = 2;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.details_open);
    app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
    assert!(!app.details_open);
    assert_ne!(app.page, Page::Model);
}

#[test]
fn adaptive_quality_line_is_visible_at_120x40() {
    let mut app = screen_app("model");
    let text = render_size(&mut app, 120, 40);
    assert!(
        text.contains("Quality: effective 85% / ceiling 100%  •  state Full"),
        "{text}"
    );
}

#[test]
fn adaptive_quality_line_is_visible_at_100x30() {
    let mut app = screen_app("model");
    let text = render_size(&mut app, 100, 30);
    assert!(
        text.contains("Quality: effective 85% / ceiling 100%  •  state Full"),
        "{text}"
    );
}

#[test]
fn adaptive_quality_line_tracks_the_adaptive_state() {
    for (screen, state) in [
        ("model-failed-adaptive-reduced", "Reduced"),
        ("model-loading-adaptive-minimal", "Minimal"),
    ] {
        let mut app = screen_app(screen);
        let text = render_size(&mut app, 120, 40);
        let line = format!("Quality: effective 85% / ceiling 100%  •  state {state}");
        assert!(
            text.contains(&line),
            "{screen}: missing {line:?} in\n{text}"
        );
    }
}

#[test]
fn adaptive_quality_line_is_hidden_at_80x24() {
    let mut app = screen_app("model");
    let text = render_size(&mut app, 80, 24);
    assert!(!text.contains("Quality: effective"), "{text}");
}

fn preview_app(dir: &Path) -> App {
    let mut app = screen_app("amp");
    app.models_dirs = vec![dir.to_path_buf()];
    app.reload_models(false);
    app.open_selector();
    app
}

fn select_model(app: &mut App, name: &str) {
    let index = app
        .filtered
        .iter()
        .copied()
        .find(|index| app.models[*index].name == name)
        .unwrap_or_else(|| panic!("model {name} not found"));
    app.selected_model = index;
}

fn copy_fixture(dir: &Path, name: &str) {
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name),
        dir.join(name),
    )
    .expect("copy fixture");
}

#[test]
fn model_preview_failed_file_is_not_read_again_every_frame() {
    let dir = TempDir::new("preview-unreadable");
    std::fs::write(dir.path().join("gone.nam"), b"model").expect("model fixture");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "gone");
    std::fs::remove_file(dir.path().join("gone.nam")).expect("remove model");
    let first = render_size(&mut app, 120, 40);
    assert!(first.contains("Cannot read this file."), "{first}");
    let second = render_size(&mut app, 120, 40);
    assert!(second.contains("Cannot read this file."), "{second}");
    assert_eq!(
        app.preview_metadata_reads, 1,
        "two frames on an unreadable file must read its metadata once"
    );
}

#[test]
fn model_preview_shows_declared_metadata() {
    let dir = TempDir::new("preview-meta");
    copy_fixture(dir.path(), "metadata_full.nam");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "metadata_full");
    let text = render_size(&mut app, 120, 40);
    for line in [
        "Declared by the creator",
        "  Name          Fixture Full",
        "  Author        nam-tui tests",
        "  Gear          Test Make Test Model 1",
        "  Type          amp, clean",
        "  Date          2026-12-03",
        "  Levels        in 12.0 dBu, out 8.0 dBu",
        "  Loudness      -18.5 dB",
        "  Validation ESR 0.1250",
    ] {
        assert!(text.contains(line), "missing {line:?} in\n{text}");
    }
}

#[test]
fn model_preview_does_not_show_the_training_delay() {
    let dir = TempDir::new("preview-delay");
    copy_fixture(dir.path(), "lstm_small.nam");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "lstm_small");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("  Validation ESR unknown"), "{text}");
    assert!(!text.contains("Training delay"), "{text}");
    assert!(!text.contains("samples, calibrated"), "{text}");
}

#[test]
fn model_preview_without_metadata_says_so() {
    let dir = TempDir::new("preview-nometa");
    copy_fixture(dir.path(), "linear.nam");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "linear");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("  No metadata in this file."), "{text}");
}

#[test]
fn model_preview_reports_invalid_json() {
    let dir = TempDir::new("preview-invalid");
    std::fs::write(dir.path().join("invalid.nam"), b"{not json").expect("invalid file");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "invalid");
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Cannot read this file."), "{text}");
}

#[test]
fn model_preview_skips_files_over_eight_mib() {
    let dir = TempDir::new("preview-large");
    let path = dir.path().join("large.nam");
    let file = std::fs::File::create(&path).expect("large file");
    file.set_len(crate::ui::model_preview::PREVIEW_MAX_BYTES + 1)
        .expect("set length");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "large");
    let before = app.preview_reads;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Too large to preview."), "{text}");
    assert_eq!(
        app.preview_reads, before,
        "peek must not run for a large file"
    );
}

#[test]
fn model_preview_cache_avoids_rereads_and_clears_on_rescan() {
    let dir = TempDir::new("preview-cache");
    copy_fixture(dir.path(), "metadata_full.nam");
    copy_fixture(dir.path(), "linear.nam");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "metadata_full");
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.preview_reads, 1);
    select_model(&mut app, "linear");
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.preview_reads, 2);
    select_model(&mut app, "metadata_full");
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.preview_reads, 2, "cached selection must not reread");

    app.reload_models(true);
    select_model(&mut app, "metadata_full");
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.preview_reads, 3, "rescan must clear the cache");

    use std::io::Write;
    let path = dir.path().join("metadata_full.nam");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .expect("open for append");
    file.write_all(b" ").expect("append");
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.preview_reads, 4, "a size change must reread");
}

#[test]
fn model_preview_reads_a_file_at_exactly_eight_mib() {
    // The literal pins the limit; PREVIEW_MAX_BYTES would follow the mutant.
    let dir = TempDir::new("preview-exact-limit");
    let path = dir.path().join("exact.nam");
    let file = std::fs::File::create(&path).expect("exact file");
    file.set_len(8_388_608).expect("set length");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "exact");
    let before = app.preview_reads;
    let text = render_size(&mut app, 120, 40);
    assert!(!text.contains("Too large to preview."), "{text}");
    assert_eq!(app.preview_reads, before + 1, "a file at the limit is read");
}

#[test]
fn model_preview_rejects_one_byte_over_eight_mib() {
    let dir = TempDir::new("preview-over-limit");
    let path = dir.path().join("over.nam");
    let file = std::fs::File::create(&path).expect("over file");
    file.set_len(8_388_609).expect("set length");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "over");
    let before = app.preview_reads;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Too large to preview."), "{text}");
    assert_eq!(app.preview_reads, before, "over the limit must not be read");
}

#[test]
fn model_preview_cache_rereads_when_only_the_modification_time_changes() {
    let dir = TempDir::new("preview-mtime");
    copy_fixture(dir.path(), "metadata_full.nam");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "metadata_full");
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.preview_reads, 1);

    let path = dir.path().join("metadata_full.nam");
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open");
    let later = SystemTime::now() + Duration::from_secs(60);
    file.set_times(std::fs::FileTimes::new().set_modified(later))
        .expect("set mtime");
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(
        app.preview_reads, 2,
        "a changed modification time must reread"
    );
}

#[test]
fn model_preview_cache_rereads_when_only_the_size_changes() {
    let dir = TempDir::new("preview-size");
    copy_fixture(dir.path(), "metadata_full.nam");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "metadata_full");
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(app.preview_reads, 1);

    let path = dir.path().join("metadata_full.nam");
    let original = std::fs::metadata(&path)
        .expect("metadata")
        .modified()
        .expect("modified");
    let length = std::fs::metadata(&path).expect("metadata").len();
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open");
    file.set_len(length + 1).expect("grow");
    file.set_times(std::fs::FileTimes::new().set_modified(original))
        .expect("restore mtime");
    assert_eq!(
        std::fs::metadata(&path)
            .expect("metadata")
            .modified()
            .expect("modified"),
        original,
        "the restored mtime must be exact"
    );
    let _ = render_size(&mut app, 120, 40);
    assert_eq!(
        app.preview_reads, 2,
        "a size change must reread even with the same mtime"
    );
}

#[test]
fn model_preview_lines_are_drawn_once_in_the_preview_area() {
    // A taller preview Rect is clipped: Paragraph draws the same lines at y.
    let dir = TempDir::new("preview-area-height");
    copy_fixture(dir.path(), "metadata_full.nam");
    let mut app = preview_app(dir.path());
    select_model(&mut app, "metadata_full");
    let text = render_size(&mut app, 120, 40);
    assert_eq!(text.matches("Declared by the creator").count(), 1, "{text}");
    let declared = text.find("Declared by the creator").expect("declared");
    let last = text
        .find("Validation ESR 0.1250")
        .expect("last declared line");
    assert!(declared < last, "{text}");
}

#[test]
fn model_preview_is_hidden_when_the_list_is_empty() {
    let dir = TempDir::new("preview-empty");
    let mut app = preview_app(dir.path());
    assert!(app.filtered.is_empty());
    let text = render_size(&mut app, 120, 40);
    assert!(!text.contains("Declared by the creator"), "{text}");
}

#[test]
fn model_preview_below_keeps_ten_list_rows() {
    assert_eq!(
        crate::ui::model_preview::table_height_with_preview(30, 9),
        Some(16)
    );
    assert_eq!(
        crate::ui::model_preview::table_height_with_preview(17, 9),
        None
    );
    assert_eq!(
        crate::ui::model_preview::table_height_without_preview(17),
        13
    );
}

#[test]
fn preview_table_height_keeps_ten_rows_at_the_boundary() {
    use crate::ui::model_preview::{table_height_with_preview, table_height_without_preview};

    // 24 - (2 + 2 + 1 + 9) = 10 rows: not enough, the preview is dropped.
    assert_eq!(table_height_with_preview(24, 9), None);
    assert_eq!(table_height_with_preview(25, 9), Some(11));
    // 2 + 2 == 2 * 2, so the `+` -> `*` mutant on the two heights is equivalent.
    assert_eq!(table_height_without_preview(3), 0);
    assert_eq!(table_height_without_preview(4), 0);
    assert_eq!(table_height_without_preview(5), 1);
}

#[test]
fn model_selector_keeps_its_model_column_width_and_puts_preview_below() {
    let mut app = screen_app("model-selector");
    let text = snapshot_text(&mut app, 120, 40);
    let rows: Vec<&str> = text.lines().collect();
    let header = rows
        .iter()
        .find(|row| row.contains("Model") && row.contains("Path"))
        .expect("table header");
    let model = header.find("Model").expect("Model header");
    let path = header.find("Path").expect("Path header");
    assert_eq!(path - model, 36, "Model column width");
    let preview = rows
        .iter()
        .position(|row| row.contains("Declared by the creator"))
        .expect("preview");
    let last_model = rows
        .iter()
        .position(|row| row.contains("clean") && row.contains("clean.namb"))
        .expect("last model row");
    assert!(preview > last_model, "preview is not below the table");
}

// The selector needs 39 rows for a full nine-line preview: the popup is 80 %
// of the terminal height, its inner height is T*80/100 - 2, the filter and help
// rows take 4 more, and the table must keep more than the 10 MIN_LIST_ROWS:
// T*80/100 - 6 - (2 + 2 + 1 + 9) > 10, so T*80/100 >= 31 and T >= 38.75.
#[test]
fn model_preview_appears_from_thirty_nine_rows() {
    let mut app = screen_app("model-selector");
    let text = snapshot_text(&mut app, 60, 39);
    assert!(
        text.contains("Declared by the creator"),
        "39 rows:
{text}"
    );

    let mut app = screen_app("model-selector");
    let text = snapshot_text(&mut app, 60, 38);
    assert!(
        !text.contains("Declared by the creator"),
        "38 rows must not show the preview:
{text}"
    );
}

#[test]
fn model_preview_below_is_visible_at_100x40_and_hidden_at_80x24() {
    let mut app = screen_app("model-selector");
    let text = snapshot_text(&mut app, 100, 40);
    assert!(text.contains("Declared by the creator"), "{text}");

    let mut app = screen_app("model-selector");
    let text = snapshot_text(&mut app, 80, 24);
    assert!(!text.contains("Declared by the creator"), "{text}");
    assert!(text.contains("clean.namb"), "{text}");
}

#[test]
fn model_selector_without_preview_keeps_four_rows_for_filter_and_help() {
    let dir = TempDir::new("selector-no-preview");
    for index in 0..30 {
        std::fs::write(dir.path().join(format!("m{index:02}.nam")), b"").expect("model file");
    }
    let mut app = preview_app(dir.path());
    let text = render_size(&mut app, 80, 24);
    let visible = text.matches(".nam").count();
    assert_eq!(visible, 9, "{text}");
}

#[test]
fn model_selector_temp_dir_is_removed_when_its_guard_drops() {
    let mut app = screen_app("model-selector");
    let path = app.models_dirs[0].clone();
    assert!(
        path.exists(),
        "fixture directory must exist during the render"
    );
    let _ = snapshot_text(&mut app, 120, 40);
    drop(app);
    assert!(!path.exists(), "fixture directory survived the app guard");
}

// `draw_header`: the compact In/Out line is Yellow when EITHER channel clips
// (`input_peak >= 1.0 || output_peak >= 1.0`).  Only the style changes, so the
// assertion reads cell colours: at 80x24 the compact header draws the line, at
// 120x40 it is not drawn at all (`draw_header` receives `compact` as its
// `show_levels` argument).
#[test]
fn header_clip_line_is_yellow_when_one_channel_clips() {
    for &(input, output, input_clips, output_clips, clipped) in &[
        (1.0_f32, 0.37_f32, 3_u32, 0_u32, true),
        (0.37, 1.0, 0, 5, true),
        (0.37, 0.37, 0, 0, false),
    ] {
        let mut app = snapshot_app();
        app.engine
            .telemetry
            .set_levels(input, input_clips, output, output_clips);
        let backend = TestBackend::new(80, 24);
        let mut terminal = ratatui::Terminal::new(backend).expect("terminal");
        terminal.draw(|frame| app.draw(frame)).expect("draw");
        let buffer = terminal.backend().buffer();
        let width = buffer.area.width as usize;
        let row = buffer
            .content()
            .chunks(width)
            .position(|cells| {
                let text: String = cells.iter().map(|cell| cell.symbol()).collect();
                text.contains("In ") && text.contains("Out ")
            })
            .expect("In/Out level line");
        let yellow = (0..buffer.area.width)
            .any(|x| buffer[(x, row as u16)].style().fg == Some(Color::Yellow));
        assert_eq!(
            yellow, clipped,
            "row {row}: input={input} output={output} clip in/out={input_clips}/{output_clips}"
        );
    }
}

// load_preset must take period, buffer, input_channel and
// rt_priority from the Config built by `Settings::apply_to_config`, so the UI
// shows what the engine will apply.
#[test]
fn load_preset_bounds_values_too_high() {
    let preset_dir = TempDir::new("a4-preset");
    Settings {
        period: 4096,
        buffer: 1,
        input_channel: 99,
        rt_priority: 150,
        model: None,
        ir: None,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "high")
    .expect("save preset");

    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.load_preset(0);

    assert_eq!(app.period, 1024);
    assert_eq!(app.buffer, 2048);
    assert_eq!(app.periods, 2);
    assert_eq!(app.input_channel, 31);
    assert_eq!(app.rt_priority, 99);
}

#[test]
fn load_preset_bounds_values_too_low() {
    let preset_dir = TempDir::new("a5-preset");
    Settings {
        period: 4,
        buffer: 1000,
        input_channel: 5,
        rt_priority: 0,
        model: None,
        ir: None,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "low")
    .expect("save preset");

    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.load_preset(0);

    assert_eq!(app.period, 8);
    assert_eq!(app.buffer, 64);
    assert_eq!(app.periods, 8);
    assert_eq!(app.input_channel, 5);
    assert_eq!(app.rt_priority, 1);
}

#[test]
fn load_preset_keeps_the_device_when_the_preset_one_is_invalid() {
    let preset_dir = TempDir::new("a6-preset");
    Settings {
        device: "default".to_string(),
        model: None,
        ir: None,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "bad")
    .expect("save preset");
    Settings {
        device: "hw:2,0".to_string(),
        model: None,
        ir: None,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "good")
    .expect("save preset");

    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    assert_eq!(app.presets, vec!["bad".to_string(), "good".to_string()]);
    app.device = "hw:5,0".to_string();

    app.load_preset(0);
    assert_eq!(app.device, "hw:5,0");

    app.load_preset(1);
    assert_eq!(app.device, "hw:2,0");
}

#[test]
fn load_preset_canonicalizes_a_short_device() {
    let preset_dir = TempDir::new("a7-preset");
    Settings {
        device: "U192k".to_string(),
        model: None,
        ir: None,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "named")
    .expect("save preset");

    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.device = "hw:5,0".to_string();

    app.load_preset(0);
    assert_eq!(app.device, "hw:CARD=U192k,DEV=0");
}

#[test]
fn engine_state_is_written_in_every_layout() {
    let mut failures = Vec::new();
    for &(screen, state) in &[
        ("engine-starting", "starting"),
        ("amp", "running"),
        ("engine-recovering", "recovering"),
        ("engine-error", "error"),
    ] {
        for &(width, height) in &[(60u16, 18u16), (100, 40), (80, 24), (120, 40)] {
            let mut app = screen_app(screen);
            let text = render_size(&mut app, width, height);
            let expected = format!("engine {state}");
            let count = text.matches(&expected).count();
            if count != 1 {
                failures.push(format!(
                    "{state} at {width}x{height}: {count} occurrences of {expected:?}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn amp_input_and_output_arrows_scale_by_direction_and_clamp() {
    let mut app = test_app();
    app.page = Page::Amp;
    app.selected_control = 0;
    app.adjust_page(2.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.input_db(), 2.0);
    app.adjust_page(-2.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.input_db(), 0.0);
    app.engine.controls.set_input_db(20.0);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.input_db(), 20.0);
    app.engine.controls.set_input_db(-20.0);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.input_db(), -20.0);

    app.selected_control = 1;
    app.adjust_page(2.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.output_db(), 2.0);
    app.adjust_page(-2.0, KeyModifiers::SHIFT);
    assert!((app.engine.controls.output_db() - 1.8).abs() < 1.0e-6);
    app.engine.controls.set_output_db(20.0);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.output_db(), 20.0);
    app.engine.controls.set_output_db(-20.0);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.output_db(), -20.0);
}

#[test]
fn amp_quality_and_bypass_arrows_step_and_clamp() {
    let mut app = test_app();
    app.page = Page::Amp;
    app.selected_control = 2;
    app.engine.controls.set_quality(0.4);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.quality(), 1.0);
    app.engine.controls.set_quality(0.5);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.quality(), 0.0);
    app.engine.controls.set_quality(0.4);
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert!((app.engine.controls.quality() - 0.5).abs() < 1.0e-6);
    app.engine.controls.set_quality(0.4);
    app.adjust_page(2.0, KeyModifiers::SHIFT);
    assert!((app.engine.controls.quality() - 0.6).abs() < 1.0e-6);
    app.engine.controls.set_quality(0.05);
    app.adjust_page(-1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.quality(), 0.0);
    app.engine.controls.set_quality(0.95);
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.quality(), 1.0);

    app.selected_control = 3;
    app.engine.controls.set_bypass(false);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert!(app.engine.controls.bypass());
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert!(!app.engine.controls.bypass());
}

#[test]
fn bypass_toggles_from_activate_and_arrows() {
    let mut app = test_app();
    app.page = Page::Amp;
    app.selected_control = 3;
    app.engine.controls.set_bypass(false);
    app.activate_page();
    assert!(app.engine.controls.bypass());
    app.activate_page();
    assert!(!app.engine.controls.bypass());
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert!(app.engine.controls.bypass());
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert!(!app.engine.controls.bypass());
}

#[test]
fn amp_gain_switches_toggle_with_exact_statuses() {
    let mut app = test_app();
    app.page = Page::Amp;
    app.selected_control = 4;
    assert!(app.engine.controls.calibrate_input());
    app.activate_page();
    assert!(!app.engine.controls.calibrate_input());
    assert_eq!(app.status, "Calibrate input: off");
    app.activate_page();
    assert!(app.engine.controls.calibrate_input());
    assert_eq!(app.status, "Calibrate input: on");
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert!(!app.engine.controls.calibrate_input());
    assert_eq!(app.status, "Calibrate input: off");
    app.adjust_page(-1.0, KeyModifiers::SHIFT);
    assert!(app.engine.controls.calibrate_input());
    assert_eq!(app.status, "Calibrate input: on");

    app.engine.controls.set_output_mode(OutputMode::Measured);
    app.selected_control = 5;
    let step = |app: &mut App, key: KeyCode, expected: OutputMode| {
        press(app, key);
        assert_eq!(app.engine.controls.output_mode(), expected);
        assert_eq!(app.status, format!("Output mode: {}", expected.as_str()));
    };
    use OutputMode::{Calibrated, Measured, Normalized, Raw};
    for expected in [Normalized, Calibrated, Raw, Measured] {
        step(&mut app, KeyCode::Right, expected);
    }
    for expected in [Raw, Calibrated, Normalized, Measured] {
        step(&mut app, KeyCode::Left, expected);
    }
    step(&mut app, KeyCode::Enter, Normalized);
    assert!(app.engine.controls.calibrate_input());
}

#[test]
fn amp_page_shows_both_gain_switch_rows_with_on_and_off() {
    let mut app = test_app();
    app.page = Page::Amp;
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Calibrate input  ON"), "{text}");
    assert!(text.contains("Output mode      NORMALIZED"), "{text}");

    app.engine.controls.set_calibrate_input(false);
    app.engine.controls.set_output_mode(OutputMode::Raw);
    set_applied_gain_switches(&app, false, OutputMode::Raw);
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Calibrate input  OFF"), "{text}");
    assert!(text.contains("Output mode      RAW"), "{text}");
}

#[test]
fn amp_page_shows_the_interface_level_row() {
    let mut app = test_app();
    app.page = Page::Amp;
    let text = render_size(&mut app, 120, 40);
    assert!(text.contains("Interface level  12.0 dBu"), "{text}");
}

#[test]
fn amp_interface_level_arrows_step_round_clamp_and_report_the_status() {
    let mut app = test_app();
    app.page = Page::Amp;
    app.selected_control = 6;
    assert_eq!(app.engine.controls.interface_dbu(), 12.0);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.engine.controls.interface_dbu(), 13.0);
    assert_eq!(app.status, "Interface level: 13.0 dBu");
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    assert_eq!(app.engine.controls.interface_dbu(), 13.1);
    assert_eq!(app.status, "Interface level: 13.1 dBu");
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    assert_eq!(app.engine.controls.interface_dbu(), 13.0);

    app.engine.controls.set_interface_dbu(12.0);
    app.adjust_page(2.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.interface_dbu(), 14.0);
    app.engine.controls.set_interface_dbu(12.0);
    for _ in 0..10 {
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    }
    assert_eq!(app.engine.controls.interface_dbu(), 13.0);
    for _ in 0..10 {
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::SHIFT));
    }
    assert_eq!(
        app.engine.controls.interface_dbu().to_bits(),
        12.0f32.to_bits()
    );
    assert_eq!(app.status, "Interface level: 12.0 dBu");

    app.engine.controls.set_interface_dbu(60.0);
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.engine.controls.interface_dbu(), 60.0);
    assert_eq!(app.status, "Interface level: 60.0 dBu");
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::SHIFT));
    assert_eq!(app.engine.controls.interface_dbu(), 60.0);
    app.engine.controls.set_interface_dbu(-60.0);
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    assert_eq!(app.engine.controls.interface_dbu(), -60.0);
    assert_eq!(app.status, "Interface level: -60.0 dBu");
}

#[test]
fn interface_level_reloads_only_when_calibration_is_on_and_a_level_is_declared() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    set_applied_interface_level(&app, 12.0);
    set_declared_input_level(&app, 18.3);
    app.engine.controls.set_interface_dbu(18.0);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    assert!(audio.commands.pop().is_none());

    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, false, OutputMode::Normalized);
    set_applied_interface_level(&app, 12.0);
    set_declared_input_level(&app, 18.3);
    app.engine.controls.set_calibrate_input(false);
    app.engine.controls.set_interface_dbu(18.0);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());
    assert_eq!(app.current_settings().interface_dbu, 18.0);

    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    set_applied_interface_level(&app, 12.0);
    set_declared_input_level(&app, f32::NAN);
    app.engine.controls.set_interface_dbu(18.0);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());
    assert_eq!(app.current_settings().interface_dbu, 18.0);
}

#[test]
fn held_interface_changes_coalesce_into_one_reload_with_the_current_value() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    set_applied_interface_level(&app, 12.0);
    set_declared_input_level(&app, 18.3);
    app.page = Page::Amp;
    app.selected_control = 6;
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    assert!(audio.commands.pop().is_none());

    app.selected_control = 5;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    render_size(&mut app, 120, 40);
    assert_eq!(app.engine.controls.output_mode(), OutputMode::Calibrated);
    assert!(
        audio.commands.pop().is_none(),
        "a second change while a reload is pending must coalesce"
    );

    app.engine.telemetry.set_model_state(ModelState::Loading);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());
    app.selected_control = 6;
    for _ in 0..10 {
        app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
        render_size(&mut app, 120, 40);
        assert!(audio.commands.pop().is_none());
    }
    assert_eq!(app.engine.controls.interface_dbu(), 23.0);

    set_applied_gain_switches(&app, true, OutputMode::Raw);
    set_applied_interface_level(&app, 13.0);
    app.engine.telemetry.set_model_state(ModelState::Active);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    assert!(audio.commands.pop().is_none());

    app.engine.telemetry.set_model_state(ModelState::Loading);
    render_size(&mut app, 120, 40);
    set_applied_gain_switches(&app, true, OutputMode::Raw);
    set_applied_interface_level(&app, 23.0);
    app.engine.telemetry.set_model_state(ModelState::Active);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());
}

#[test]
fn a_coalesced_change_is_not_retried_after_a_failed_reload() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    set_applied_interface_level(&app, 12.0);
    set_declared_input_level(&app, 18.3);
    app.page = Page::Amp;
    app.selected_control = 6;
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));

    app.selected_control = 5;
    app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());

    app.engine.telemetry.set_model_state(ModelState::Loading);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());
    app.engine.telemetry.set_model_state(ModelState::Active);
    render_size(&mut app, 120, 40);
    assert!(
        audio.commands.pop().is_none(),
        "a failed reload must not retry until a control changes again"
    );

    app.selected_control = 6;
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    assert!(audio.commands.pop().is_none());
}

/// A small model can load between two refreshes: the interface then never
/// sees `Loading`, only the load counter.
#[test]
fn a_reload_too_fast_to_be_seen_does_not_block_the_next_one() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    set_applied_interface_level(&app, 12.0);
    set_declared_input_level(&app, 18.3);
    app.engine.controls.set_interface_dbu(13.0);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));

    app.engine
        .telemetry
        .model_loads
        .fetch_add(1, Ordering::Relaxed);
    set_applied_interface_level(&app, 13.0);
    app.engine.controls.set_interface_dbu(14.0);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    assert!(audio.commands.pop().is_none());
}

#[test]
fn interface_level_is_saved_and_a_command_line_value_stays_out() {
    let stored = Settings {
        interface_dbu: 15.0,
        ..Settings::default()
    };
    let config = Config {
        interface_dbu: 18.0,
        cli_overrides: CliOverrides {
            interface_dbu: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(stored, config);
    app.engine.controls.set_interface_dbu(18.0);
    assert_eq!(app.current_settings().interface_dbu, 15.0);
    app.page = Page::Amp;
    app.selected_control = 6;
    app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
    assert_eq!(app.current_settings().interface_dbu, 19.0);
    app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
    let settings = app.current_settings();
    assert_eq!(settings.interface_dbu, 18.0);
    let value = serde_json::to_value(&settings).expect("settings JSON");
    assert_eq!(value["interface_dbu"], 18.0);
}

#[test]
fn a_preset_leaves_the_interface_level_alone() {
    let preset_dir = TempDir::new("interface-preset");
    Settings {
        interface_dbu: 18.5,
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "level")
    .expect("save preset");
    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.engine.controls.set_interface_dbu(-3.0);
    app.load_preset(0);
    assert_eq!(app.engine.controls.interface_dbu(), -3.0);
    assert_eq!(app.current_settings().interface_dbu, -3.0);
}

/// One layer less or more, up to all of them, and the model is loaded again.
#[test]
fn the_layers_line_follows_the_model() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    app.page = Page::Dsp;
    select_dsp(&mut app, Row::Layers);
    press(&mut app, KeyCode::Left);
    assert_eq!(app.engine.controls.layers(), 0);
    assert_eq!(
        app.status,
        "This model plays whole: only a WaveNet can skip layers."
    );

    let count = &app.engine.telemetry.model_layer_count;
    count.store(3, Ordering::Relaxed);
    let mut seen = Vec::new();
    for key in [
        KeyCode::Right,
        KeyCode::Left,
        KeyCode::Left,
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Right,
        KeyCode::Left,
        KeyCode::Enter,
    ] {
        press(&mut app, key);
        seen.push(app.engine.controls.layers());
    }
    assert_eq!(seen, [0, 2, 1, 1, 2, 0, 2, 0]);
    assert_eq!(app.status, "Layers: all");
    assert!(render_size(&mut app, 120, 40).contains("Layers           ALL"));
    assert!(audio.commands.pop().is_none(), "nothing to load");

    press(&mut app, KeyCode::Left);
    assert_eq!(app.status, "Layers: 2 of 3");
    assert!(render_size(&mut app, 120, 40).contains("Layers           2 of 3"));
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    assert_eq!(app.current_settings().layers, 2);

    app.engine
        .telemetry
        .model_layer_count
        .store(0, Ordering::Relaxed);
    assert!(render_size(&mut app, 120, 40).contains("Layers           2, not on this model"));
    // A model with fewer layers than asked for plays them all.
    app.engine.controls.set_layers(9);
    app.engine
        .telemetry
        .model_layer_count
        .store(3, Ordering::Relaxed);
    assert!(render_size(&mut app, 120, 40).contains("Layers           3 of 3"));
    press(&mut app, KeyCode::Left);
    assert_eq!(app.engine.controls.layers(), 2);
}

#[test]
fn layers_from_the_command_line_are_not_saved_until_changed() {
    let config = Config {
        layers: 5,
        cli_overrides: CliOverrides {
            layers: true,
            ..CliOverrides::default()
        },
        ..Config::default()
    };
    let mut app = app_with_cli(Settings::default(), config);
    app.engine.controls.set_layers(5);
    assert_eq!(app.current_settings().layers, 0);
    app.engine.controls.set_layers(4);
    assert_eq!(app.current_settings().layers, 4);
}

#[test]
fn the_model_page_saves_the_model_as_namb() {
    let folder = TempDir::new("namb");
    let source = folder.path().join("lstm_small.nam");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models");
    std::fs::copy(fixture.join("lstm_small.nam"), &source).expect("copy");
    let mut app = test_app();
    app.page = Page::Model;
    app.selected_control = 3;
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status, "No model to convert.");
    app.models_dirs = vec![folder.path().to_path_buf()];
    *lock(&app.engine.desired_model) = Some(source.clone());
    press(&mut app, KeyCode::Enter);
    assert!(
        app.status.starts_with("Saved: lstm_small.namb, "),
        "{}",
        app.status
    );
    assert!(source.with_extension("namb").is_file());
    assert_eq!(app.models.len(), 2, "the list has the new file");
    press(&mut app, KeyCode::Enter);
    assert!(app.status.starts_with("Not converted: "), "{}", app.status);

    app.engine.telemetry.set_model_state(ModelState::Active);
    for (bytes, text) in [
        (71_001, "Memory: 72 kB"),
        (999_999, "Memory: 1000 kB"),
        (1_000_000, "Memory: 1.0 MB"),
        (21_340_000, "Memory: 21.3 MB"),
    ] {
        let memory = &app.engine.telemetry.model_memory_bytes;
        memory.store(bytes, Ordering::Relaxed);
        assert!(render_size(&mut app, 120, 40).contains(text), "{text}");
    }
}

#[test]
fn the_output_lines_change_their_setting_and_a_preset_does_not() {
    let preset_dir = TempDir::new("output-preset");
    Settings::default()
        .save_preset(Some(preset_dir.path()), "sound")
        .expect("save preset");
    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.page = Page::Dsp;
    select_dsp(&mut app, Row::DcFilter);
    assert!(render_size(&mut app, 120, 40).contains("For use without an IR."));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status, "DC filter: on");
    assert!(render_size(&mut app, 120, 40).contains("DC filter        ON "));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status, "DC filter: off");
    press(&mut app, KeyCode::Enter);

    select_dsp(&mut app, Row::Limiter);
    let mut seen = Vec::new();
    for key in [
        KeyCode::Left,
        KeyCode::Right,
        KeyCode::Enter,
        KeyCode::Right,
    ] {
        press(&mut app, key);
        seen.push(app.engine.controls.limiter());
        let label = app.engine.controls.limiter().label();
        assert_eq!(app.status, format!("Limiter: {label}"));
    }
    use LimiterKind::{Off, Soft, TruePeak};
    assert_eq!(seen, [TruePeak, Off, Soft, TruePeak]);
    assert!(render_size(&mut app, 120, 40).contains("Adds 1.5 ms."));

    app.load_preset(0);
    let saved = app.current_settings();
    assert_eq!((saved.dc_filter, saved.limiter()), (true, TruePeak));
}

#[test]
fn changing_either_gain_switch_reloads_the_playing_model_once() {
    for (calibrate_input, output_mode) in [
        (false, OutputMode::Normalized),
        (true, OutputMode::Raw),
        (true, OutputMode::Calibrated),
    ] {
        let (mut app, mut audio) = test_app_with_queues();
        set_applied_gain_switches(&app, true, OutputMode::Normalized);
        app.engine.controls.set_calibrate_input(calibrate_input);
        app.engine.controls.set_output_mode(output_mode);
        render_size(&mut app, 120, 40);
        match audio.commands.pop() {
            Some(AudioCommand::ReloadModel) => {}
            _ => panic!("expected one ReloadModel for switch ({calibrate_input}, {output_mode})"),
        }
        assert!(audio.commands.pop().is_none());
        render_size(&mut app, 120, 40);
        assert!(audio.commands.pop().is_none(), "no second reload");
    }
}

/// The loader prepares the copies of the model.  A model that is not oversampled
/// was still loaded for that factor: it is not loaded again and again.
#[test]
fn changing_the_oversampling_reloads_the_playing_model_once() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    app.engine.controls.set_oversample(1);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none(), "no second reload");
    let telemetry = &app.engine.telemetry;
    telemetry.model_oversample.store(1, Ordering::Relaxed);
    telemetry.set_oversample(0, 0);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none(), "the factor is applied");
    let without_effect = "no effect on this linear model";
    app.page = Page::Dsp;
    assert!(render_size(&mut app, 120, 40).contains(without_effect));
    app.engine.telemetry.set_oversample(1, 12);
    assert!(!render_size(&mut app, 120, 40).contains(without_effect));
}

#[test]
fn quality_change_and_warm_up_toggle_and_are_saved() {
    let mut app = test_app();
    let controls = Arc::clone(&app.engine);
    for (row, statuses, hints) in [
        (
            Row::QualityChange,
            ["Quality change: LIVE", "Quality change: RELOAD"],
            ["LIVE: at once", "RELOAD: loads the model again"],
        ),
        (
            Row::WarmUp,
            [
                "Warm-up: off, from the next model on",
                "Warm-up: on, from the next model on",
            ],
            ["LOUD thump", "ON: a model settles"],
        ),
    ] {
        select_dsp(&mut app, row);
        for (key, turn) in [(KeyCode::Enter, 0), (KeyCode::Left, 1)] {
            press(&mut app, key);
            assert_eq!(app.status, statuses[turn]);
            let changed = turn == 0;
            let saved = app.current_settings();
            let (live, cold) = (
                saved.quality_live == Some(true),
                saved.warm_up == Some(false),
            );
            let expected = match row {
                Row::QualityChange => (changed, false),
                _ => (false, changed),
            };
            assert_eq!((live, cold), expected);
            assert_eq!(controls.controls.load_choices().warm_up, !cold);
            let screen = render_size(&mut app, 120, 40);
            assert!(screen.contains(hints[turn]), "{screen}");
            let line = match (row, changed) {
                (Row::QualityChange, true) => "Quality change   LIVE ",
                (Row::QualityChange, false) => "Quality change   RELOAD ",
                (_, true) => "Warm-up          OFF ",
                (_, false) => "Warm-up          ON ",
            };
            assert!(screen.contains(line), "{screen}");
        }
    }
}

/// The resampler changes nothing to a model at the session rate.
#[test]
fn changing_the_resampler_only_reloads_a_resampled_model() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    app.page = Page::Dsp;
    let rows = rows(&app.engine.controls);
    let line = rows.iter().position(|row| *row == Row::Resampler);
    app.selected_control = line.expect("the line");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.status, "Resampler: LINEAR PHASE");
    assert!(app.current_settings().resampler_linear);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none(), "48 kHz");
    let telemetry = &app.engine.telemetry;
    telemetry.model_sample_rate.store(44_100, Ordering::Relaxed);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    let applied = &app.engine.telemetry.model_linear_resampler;
    applied.store(true, Ordering::Relaxed);
    let screen = render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none(), "applied");
    assert!(screen.contains("rings before attacks"), "{screen}");
    press(&mut app, KeyCode::Left);
    assert_eq!(app.status, "Resampler: MINIMUM PHASE");
    let screen = render_size(&mut app, 120, 40);
    assert!(screen.contains("MINIMUM: sooner"), "{screen}");
}

#[test]
fn gain_switch_reload_is_not_requested_without_a_playing_model() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    app.engine.controls.set_calibrate_input(false);
    app.engine.telemetry.set_model_state(ModelState::None);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());

    app.engine.telemetry.set_model_state(ModelState::Failed);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());
}

#[test]
fn gain_switch_reload_waits_for_a_load_in_progress_to_finish() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    app.engine.controls.set_calibrate_input(false);
    app.engine.telemetry.set_model_state(ModelState::Loading);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());

    app.engine.telemetry.set_model_state(ModelState::Active);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    assert!(audio.commands.pop().is_none());
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());
}

#[test]
fn failed_gain_switch_reload_is_retried_only_after_a_switch_changes() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    app.engine.controls.set_calibrate_input(false);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));

    // The reload failed: the old model keeps playing with the old flags.
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());

    app.engine.controls.set_calibrate_input(true);
    render_size(&mut app, 120, 40);
    assert!(audio.commands.pop().is_none());

    app.engine.controls.set_calibrate_input(false);
    render_size(&mut app, 120, 40);
    assert!(matches!(
        audio.commands.pop(),
        Some(AudioCommand::ReloadModel)
    ));
    assert!(audio.commands.pop().is_none());
}

#[test]
fn gain_switch_reload_is_retried_when_the_command_queue_is_full() {
    let (mut app, mut audio) = test_app_with_queues();
    set_applied_gain_switches(&app, true, OutputMode::Normalized);
    app.engine.controls.set_calibrate_input(false);
    while app.commands.push(AudioCommand::Quit).is_ok() {}
    render_size(&mut app, 120, 40);
    assert!(matches!(audio.commands.pop(), Some(AudioCommand::Quit)));

    render_size(&mut app, 120, 40);
    render_size(&mut app, 120, 40);
    let mut load_requests = 0;
    while let Some(command) = audio.commands.pop() {
        match command {
            AudioCommand::ReloadModel => {
                load_requests += 1;
            }
            AudioCommand::Quit => {}
            _ => panic!("unexpected command"),
        }
    }
    assert_eq!(load_requests, 1);
}

/// The interface level only reloads the model when a gain in use needs it and
/// the file declares the level it is compared to.
#[test]
fn the_interface_level_reloads_a_model_whose_gains_use_it() {
    for (calibrate_input, output_mode, input, output, reload) in [
        (false, OutputMode::Calibrated, f32::NAN, 8.0, true),
        (false, OutputMode::Calibrated, 12.0, f32::NAN, false),
        (false, OutputMode::Normalized, 12.0, 8.0, false),
        (true, OutputMode::Normalized, 12.0, 8.0, true),
        (true, OutputMode::Normalized, f32::NAN, 8.0, false),
        (true, OutputMode::Calibrated, f32::NAN, f32::NAN, false),
    ] {
        let (mut app, mut audio) = test_app_with_queues();
        let telemetry = &app.engine.telemetry;
        telemetry
            .model_input_dbu
            .store(f32::to_bits(input), Ordering::Relaxed);
        telemetry
            .model_output_dbu
            .store(f32::to_bits(output), Ordering::Relaxed);
        telemetry.set_model_state(ModelState::Active);
        set_applied_interface_level(&app, 12.0);
        set_applied_gain_switches(&app, calibrate_input, output_mode);
        app.engine.controls.set_calibrate_input(calibrate_input);
        app.engine.controls.set_output_mode(output_mode);
        app.engine.controls.set_interface_dbu(18.0);
        render_size(&mut app, 120, 40);
        assert_eq!(
            matches!(audio.commands.pop(), Some(AudioCommand::ReloadModel)),
            reload,
            "{calibrate_input} {output_mode} {input} {output}"
        );
    }
}

#[test]
fn the_output_mode_says_when_the_file_lacks_its_level() {
    const MISSING: &str = "(not in file)";
    let mut app = test_app();
    app.page = Page::Amp;
    let mut shown = |state: ModelState, mode: OutputMode, loudness: f32, output: f32| {
        let telemetry = &app.engine.telemetry;
        telemetry
            .model_loudness
            .store(loudness.to_bits(), Ordering::Relaxed);
        telemetry
            .model_output_dbu
            .store(output.to_bits(), Ordering::Relaxed);
        telemetry.set_model_state(state);
        app.engine.controls.set_output_mode(mode);
        render_size(&mut app, 60, 40)
    };
    use OutputMode::{Calibrated, Normalized, Raw};
    let active = ModelState::Active;
    assert!(shown(active, Normalized, f32::NAN, 8.0).contains("(NAM-RS) (not in file)"));
    assert!(shown(active, Calibrated, -18.0, f32::NAN).contains("CALIBRATED (not in file)"));
    assert!(!shown(active, Normalized, -18.0, f32::NAN).contains(MISSING));
    assert!(!shown(active, Calibrated, f32::NAN, 8.0).contains(MISSING));
    assert!(!shown(active, Raw, f32::NAN, f32::NAN).contains(MISSING));
    assert!(!shown(ModelState::None, Normalized, f32::NAN, f32::NAN).contains(MISSING));
}

/// Until the model is loaded again, there is no measurement to miss.
#[test]
fn the_output_mode_says_when_the_model_was_not_measured() {
    let mut app = test_app();
    app.page = Page::Amp;
    app.engine.controls.set_output_mode(OutputMode::Measured);
    app.engine.telemetry.set_model_state(ModelState::Active);
    for (applied, loudness, expected) in [
        (OutputMode::Normalized, f32::NAN, "NORMALIZED (NAM-TUI)"),
        (OutputMode::Measured, -17.2, "NORMALIZED (NAM-TUI)"),
        (
            OutputMode::Measured,
            f32::NAN,
            "NORMALIZED (NAM-TUI) (not measured)",
        ),
    ] {
        set_applied_gain_switches(&app, true, applied);
        let measured = &app.engine.telemetry.model_measured_loudness;
        measured.store(loudness.to_bits(), Ordering::Relaxed);
        let text = render_size(&mut app, 120, 40);
        let row = text.split('│').find(|cell| cell.contains("Output mode"));
        assert_eq!(
            row.expect("the row").trim(),
            format!("Output mode      {expected}")
        );
    }
}

#[test]
fn the_guitar_peak_row_follows_the_chain_and_enter_resets_it() {
    let mut app = test_app();
    app.page = Page::Amp;
    app.selected_control = 7;
    let row = |app: &mut App| {
        render_size(app, 120, 40)
            .split('│')
            .find(|cell| cell.contains("Guitar peak  "))
            .expect("the row")
            .trim_start_matches([' ', '>'])
            .trim_end()
            .to_string()
    };
    assert_eq!(row(&mut app), "Guitar peak      none yet");

    // Half of full scale is -6.0 dBFS.
    app.engine.telemetry.raise_guitar_peak(0.5);
    app.engine.controls.set_interface_dbu(-3.0);
    app.engine.telemetry.set_model_state(ModelState::None);
    assert_eq!(row(&mut app), "Guitar peak      -9.0 dBu, -6.0 dBFS");

    // A calibration of -12.0 dB, then 2 dB of Input gain.
    app.engine.telemetry.set_model_state(ModelState::Active);
    app.engine
        .telemetry
        .model_input_mult_adj
        .store(0.25f32.to_bits(), Ordering::Relaxed);
    app.engine.controls.set_input_db(2.0);
    assert_eq!(
        row(&mut app),
        "Guitar peak      -9.0 dBu, -6.0 dBFS, -16.1 at the model"
    );
    assert!(render_size(&mut app, 120, 40).contains("Before the model: -10.0 dB"));
    app.engine.controls.set_input_db(19.0);
    assert_eq!(
        row(&mut app),
        "Guitar peak      -9.0 dBu, -6.0 dBFS, +0.9 at the model: OVER"
    );

    app.engine.telemetry.raise_guitar_peak(0.995);
    assert_eq!(
        row(&mut app),
        "Guitar peak      CLIPS: turn down your interface, then Enter"
    );
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.engine.telemetry.guitar_peak(), 0.0);
    assert_eq!(
        app.status,
        "Guitar peak: play your loudest for a few seconds, then read it."
    );
    // The arrows have nothing to adjust.
    app.engine.telemetry.raise_guitar_peak(0.5);
    press(&mut app, KeyCode::Right);
    assert_eq!(app.engine.telemetry.guitar_peak(), 0.5);
}

#[test]
fn load_preset_sets_both_model_gain_switches() {
    let preset_dir = TempDir::new("gain-preset");
    Settings {
        calibrate_input: false,
        output_mode: Some(OutputMode::Raw.into()),
        ..Settings::default()
    }
    .save_preset(Some(preset_dir.path()), "gains")
    .expect("save preset");
    let (mut app, _audio, _ir_dir) = app_with_presets(preset_dir.path());
    app.load_preset(0);
    assert!(!app.engine.controls.calibrate_input());
    assert_eq!(app.engine.controls.output_mode(), OutputMode::Raw);
}

#[test]
fn saved_settings_include_both_model_gain_switches() {
    let mut app = test_app();
    app.engine.controls.set_calibrate_input(false);
    app.engine.controls.set_output_mode(OutputMode::Normalized);
    let settings = app.current_settings();
    assert!(!settings.calibrate_input);
    assert!(settings.normalise_output);
    app.engine.controls.set_output_mode(OutputMode::Raw);
    let settings = app.current_settings();
    assert!(!settings.calibrate_input);
    assert!(!settings.normalise_output);
    let value = serde_json::to_value(&settings).expect("settings JSON");
    assert_eq!(value["calibrate_input"], false);
    assert_eq!(value["normalise_output"], false);
    assert_eq!(value["output_mode"], "raw");
    app.engine.controls.set_output_mode(OutputMode::Calibrated);
    let settings = app.current_settings();
    assert_eq!(settings.output_mode(), OutputMode::Calibrated);
    assert!(settings.normalise_output);
}

#[test]
fn model_details_calibration_line_shows_each_gain_combination() {
    const INPUT_ADJ: f32 = f32::from_bits(0x3f80_000c);
    const OUTPUT_ADJ: f32 = f32::from_bits(0x3f87_95a1);
    for (calibrate_input, output_mode, expected) in [
        (
            true,
            OutputMode::Normalized,
            "input +0.0 dB, output +0.5 dB",
        ),
        (true, OutputMode::Raw, "input +0.0 dB, output off"),
        (false, OutputMode::Normalized, "input off, output +0.5 dB"),
        (false, OutputMode::Raw, "input off, output off"),
    ] {
        let mut app = screen_app("model-details");
        app.engine
            .telemetry
            .model_input_mult_adj
            .store(INPUT_ADJ.to_bits(), Ordering::Relaxed);
        app.engine
            .telemetry
            .model_output_mult_adj
            .store(OUTPUT_ADJ.to_bits(), Ordering::Relaxed);
        set_applied_gain_switches(&app, calibrate_input, output_mode);
        app.engine.controls.set_calibrate_input(calibrate_input);
        app.engine.controls.set_output_mode(output_mode);
        let text = snapshot_text(&mut app, 120, 40);
        assert!(
            text.contains(&format!("Calibration   {expected}")),
            "switches ({calibrate_input}, {output_mode}): {text}"
        );
    }
}

#[test]
fn dsp_gate_arrows_toggle_and_report_the_new_state() {
    let mut app = test_app();
    app.page = Page::Dsp;
    app.selected_control = 0;
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert!(app.engine.controls.gate_enabled());
    assert_eq!(app.status, "Gate: on");
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert!(!app.engine.controls.gate_enabled());
    assert_eq!(app.status, "Gate: off");
}

#[test]
fn dsp_gate_threshold_arrows_use_fine_steps_direction_and_bounds() {
    let mut app = our_gate_app(Row::Threshold);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_threshold_db(), -59.0);
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert!((app.engine.controls.gate_threshold_db() + 58.5).abs() < 1.0e-6);
    app.engine.controls.set_gate_threshold_db(-58.5);
    app.adjust_page(2.0, KeyModifiers::NONE);
    assert!((app.engine.controls.gate_threshold_db() + 56.5).abs() < 1.0e-6);
    app.engine.controls.set_gate_threshold_db(0.0);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_threshold_db(), 0.0);
    app.engine.controls.set_gate_threshold_db(-100.0);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_threshold_db(), -100.0);
}

#[test]
fn dsp_gate_hysteresis_arrows_use_fine_steps_direction_and_bounds() {
    let mut app = our_gate_app(Row::Hysteresis);
    app.engine.controls.set_gate_hysteresis_db(10.0);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_hysteresis_db(), 11.0);
    app.adjust_page(-1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.gate_hysteresis_db(), 10.5);
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.gate_hysteresis_db(), 11.0);
    app.engine.controls.set_gate_hysteresis_db(10.5);
    app.adjust_page(2.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.gate_hysteresis_db(), 11.5);
    app.engine.controls.set_gate_hysteresis_db(40.0);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_hysteresis_db(), 40.0);
    app.engine.controls.set_gate_hysteresis_db(0.0);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_hysteresis_db(), 0.0);
}

#[test]
fn dsp_gate_hold_arrows_use_ten_ms_fine_steps_direction_and_bounds() {
    let mut app = our_gate_app(Row::Hold);
    app.engine.controls.set_gate_hold_ms(100);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_hold_ms(), 110);
    app.adjust_page(-1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.gate_hold_ms(), 109);
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.gate_hold_ms(), 110);
    app.engine.controls.set_gate_hold_ms(100);
    app.adjust_page(2.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_hold_ms(), 120);
    app.engine.controls.set_gate_hold_ms(0);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_hold_ms(), 0);
    app.engine.controls.set_gate_hold_ms(500);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_hold_ms(), 500);
    app.engine.controls.set_gate_hold_ms(5);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_hold_ms(), 0);
}

#[test]
fn dsp_gate_release_arrows_use_five_ms_fine_steps_direction_and_bounds() {
    let mut app = our_gate_app(Row::Release);
    app.engine.controls.set_gate_release_ms(30);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_release_ms(), 35);
    app.adjust_page(-1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.gate_release_ms(), 34);
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.gate_release_ms(), 35);
    app.engine.controls.set_gate_release_ms(30);
    app.adjust_page(2.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_release_ms(), 40);
    app.engine.controls.set_gate_release_ms(1);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_release_ms(), 1);
    app.engine.controls.set_gate_release_ms(95);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_release_ms(), 100);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_release_ms(), 120);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_release_ms(), 80);
    app.engine.controls.set_gate_release_ms(1_000);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_release_ms(), 1_000);
    app.engine.controls.set_gate_release_ms(3);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_release_ms(), 1);
}

#[test]
fn dsp_attack_arrows_go_through_the_list_and_shift_through_the_rest() {
    let mut app = our_gate_app(Row::Attack);
    let mut step = |direction: f32, modifiers| {
        app.adjust_page(direction, modifiers);
        app.engine.controls.gate_attack_ms()
    };
    let (none, shift) = (KeyModifiers::NONE, KeyModifiers::SHIFT);
    assert_eq!(step(1.0, none), 2.0);
    assert_eq!(step(1.0, shift), 2.1);
    assert_eq!(step(-1.0, none), 2.0);
    assert_eq!(step(-1.0, shift), 1.9);
    assert_eq!(step(1.0, none), 2.0);
    for expected in [1.0, 0.5, 0.2, 0.1, 0.1] {
        assert_eq!(step(-1.0, none), expected);
    }
    assert_eq!(step(-1.0, shift), 0.1);
    for _ in 0..8 {
        step(1.0, none);
    }
    assert_eq!(step(1.0, shift), 11.0);
    assert_eq!(step(-1.0, shift), 10.0);
    for _ in 0..9 {
        step(1.0, none);
    }
    assert_eq!(step(1.0, none), 500.0);
    assert_eq!(step(1.0, shift), 500.0);
}

#[test]
fn dsp_auto_max_arrows_step_and_stop_at_the_bounds() {
    let mut app = our_gate_app(Row::Release);
    app.engine.controls.set_gate_release_auto(true);
    select_dsp(&mut app, Row::AutoMax);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_auto_max_ms(), 450);
    app.adjust_page(-1.0, KeyModifiers::SHIFT);
    assert_eq!(app.engine.controls.gate_auto_max_ms(), 440);
    app.engine.controls.set_gate_auto_max_ms(1_000);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_auto_max_ms(), 1_000);
    app.engine.controls.set_gate_auto_max_ms(60);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.gate_auto_max_ms(), 50);
}

#[test]
fn dsp_depth_and_low_cut_arrows_have_an_end_that_means_off() {
    let mut app = our_gate_app(Row::Depth);
    let mut depth = |direction: f32, modifiers| {
        app.adjust_page(direction, modifiers);
        app.engine.controls.gate_depth_db()
    };
    let (none, shift) = (KeyModifiers::NONE, KeyModifiers::SHIFT);
    assert_eq!(depth(-1.0, none), None);
    assert_eq!(depth(1.0, none), Some(-80.0));
    assert_eq!(depth(1.0, none), Some(-79.0));
    assert_eq!(depth(-1.0, shift), Some(-79.5));
    assert_eq!(depth(-1.0, shift), Some(-80.0));
    assert_eq!(depth(-1.0, shift), None);
    for _ in 0..75 {
        depth(1.0, none);
    }
    assert_eq!(depth(1.0, none), Some(-6.0));

    let mut app = our_gate_app(Row::LowCut);
    let mut low_cut = |direction: f32, modifiers| {
        app.adjust_page(direction, modifiers);
        app.engine.controls.gate_low_cut_hz()
    };
    assert_eq!(low_cut(-1.0, none), 0);
    assert_eq!(low_cut(1.0, none), 40);
    assert_eq!(low_cut(1.0, none), 50);
    assert_eq!(low_cut(-1.0, shift), 49);
    assert_eq!(low_cut(-1.0, none), 0);
    for _ in 0..17 {
        low_cut(1.0, none);
    }
    assert_eq!(low_cut(1.0, none), 200);
}

#[test]
fn dsp_position_and_type_toggle_both_ways() {
    let mut app = our_gate_app(Row::Position);
    for (key, position, status) in [
        (
            KeyCode::Right,
            GatePosition::AfterAmp,
            "Gate position: AFTER AMP",
        ),
        (
            KeyCode::Left,
            GatePosition::BeforeAmp,
            "Gate position: BEFORE AMP",
        ),
        (
            KeyCode::Enter,
            GatePosition::AfterAmp,
            "Gate position: AFTER AMP",
        ),
    ] {
        press(&mut app, key);
        assert_eq!(app.engine.controls.gate_position(), position);
        assert_eq!(app.status, status);
    }
    // Enter changes nothing on a line that holds a number.
    for row in [
        Row::Hysteresis,
        Row::Attack,
        Row::Hold,
        Row::Depth,
        Row::LowCut,
    ] {
        select_dsp(&mut app, row);
        let before = app.engine.controls.gate();
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.engine.controls.gate(), before, "{row:?}");
    }
}

#[test]
fn the_saved_settings_hold_the_whole_gate() {
    let mut app = test_app();
    let gate = GateSettings {
        enabled: true,
        kind: GateKind::NamTui,
        nam_threshold_db: -51.0,
        threshold_db: -52.0,
        position: GatePosition::AfterAmp,
        hysteresis_db: 4.5,
        attack_ms: 0.5,
        hold_ms: 12,
        release_ms: 340,
        release_auto: true,
        auto_max_ms: 750,
        depth_db: Some(-33.0),
        low_cut_hz: 70,
        expander_threshold_db: -47.5,
        expander_ratio: 4.2,
        eco_threshold_db: -63.0,
        classic_threshold_db: -64.0,
        classic_hysteresis_db: 7.5,
        classic_hold_ms: 80,
        classic_fade_ms: 15,
        after_input: true,
    };
    app.engine.controls.set_gate(&gate);
    let settings = app.current_settings();
    assert_eq!(settings.gate(), gate);
    let value = serde_json::to_value(&settings).expect("settings JSON");
    assert_eq!(value["gate_type"], "nam-tui");
    for (kind, name) in [
        (GateKind::NamRs, "nam-rs"),
        (GateKind::Expander, "expander"),
        (GateKind::Eco, "eco"),
        (GateKind::Classic, "classic"),
    ] {
        app.engine.controls.set_gate_kind(kind);
        let settings = app.current_settings();
        assert_eq!(settings.gate().kind, kind);
        let value = serde_json::to_value(&settings).expect("settings JSON");
        assert_eq!(value["gate_type"], name);
    }
    assert_eq!(value["gate_position"], "after-amp");
}

#[test]
fn dsp_activation_arrows_toggle_and_report_the_new_state() {
    let mut app = test_app();
    select_dsp(&mut app, Row::Activation);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert!(app.engine.controls.activation_fast());
    assert_eq!(app.status, "Activation: Fast");
    app.adjust_page(-1.0, KeyModifiers::SHIFT);
    assert!(!app.engine.controls.activation_fast());
    assert_eq!(app.status, "Activation: Standard");
}

#[test]
fn dsp_oversampling_arrows_cycle_through_every_factor() {
    let mut app = test_app();
    select_dsp(&mut app, Row::Oversampling);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.oversample(), 1);
    assert_eq!(app.status, "Oversampling: 2x");
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.oversample(), 2);
    assert_eq!(app.status, "Oversampling: 4x");
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.oversample(), 0);
    assert_eq!(app.status, "Oversampling: off");
}

#[test]
fn dsp_adaptive_quality_arrows_cycle_through_every_mode() {
    let mut app = test_app();
    select_dsp(&mut app, Row::AdaptiveQuality);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(
        app.engine.controls.adaptive_mode(),
        AdaptiveComputeMode::Conservative
    );
    assert_eq!(app.status, "Adaptive quality: Conservative");
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(
        app.engine.controls.adaptive_mode(),
        AdaptiveComputeMode::Aggressive
    );
    assert_eq!(app.status, "Adaptive quality: Aggressive");
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(
        app.engine.controls.adaptive_mode(),
        AdaptiveComputeMode::Off
    );
    assert_eq!(app.status, "Adaptive quality: Off");
}

#[test]
fn dsp_quality_lock_arrows_cycle_through_every_override() {
    let mut app = test_app();
    select_dsp(&mut app, Row::QualityLock);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.slim_override(), SlimOverride::ForceFull);
    assert_eq!(app.status, "Quality lock: Full");
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.slim_override(), SlimOverride::ForceLite);
    assert_eq!(app.status, "Quality lock: Lite");
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.engine.controls.slim_override(), SlimOverride::Auto);
    assert_eq!(app.status, "Quality lock: Auto");
}

#[test]
fn audio_channel_arrows_step_by_one_and_clamp() {
    let mut app = test_app();
    app.page = Page::Audio;
    app.selected_control = 4;
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.input_channel, 1);
    assert!(app.audio_dirty);
    assert_eq!(app.status, "Pending channel: 1 (press a to apply)");
    app.adjust_page(1.0, KeyModifiers::SHIFT);
    assert_eq!(app.input_channel, 2);
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.input_channel, 1);
    app.input_channel = 31;
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.input_channel, 31);
    app.input_channel = 0;
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.input_channel, 0);
}

#[test]
fn audio_rt_priority_arrows_use_steps_direction_and_bounds() {
    let mut app = test_app();
    app.page = Page::Audio;
    app.selected_control = audio_line(audio::Row::RtPriority);
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.rt_priority, 75);
    assert!(app.audio_dirty);
    assert_eq!(app.status, "Target RT priority: 75 (press a to apply)");
    app.adjust_page(-1.0, KeyModifiers::SHIFT);
    assert_eq!(app.rt_priority, 74);
    app.rt_priority = 70;
    app.adjust_page(2.0, KeyModifiers::SHIFT);
    assert_eq!(app.rt_priority, 72);
    app.rt_priority = 99;
    app.adjust_page(1.0, KeyModifiers::NONE);
    assert_eq!(app.rt_priority, 99);
    app.rt_priority = 1;
    app.adjust_page(-1.0, KeyModifiers::NONE);
    assert_eq!(app.rt_priority, 1);
}

#[test]
fn model_page_activate_opens_the_selector_and_rescans() {
    let mut app = test_app();
    app.page = Page::Model;
    app.selected_control = 0;
    app.activate_page();
    assert!(app.selector_open);
    app.selector_open = false;
    app.status = "stale".to_string();
    app.selected_control = 1;
    app.activate_page();
    assert_eq!(app.status, "No .nam/.namb model found.");
}

#[test]
fn presets_activate_loads_the_selected_preset_and_saves_when_out_of_range() {
    let dir = TempDir::new("mt1-presets");
    Settings {
        input_db: -6.0,
        ..Settings::default()
    }
    .save_preset(Some(dir.path()), "one")
    .expect("save one");
    Settings {
        input_db: -12.0,
        ..Settings::default()
    }
    .save_preset(Some(dir.path()), "two")
    .expect("save two");
    let (mut app, _audio, _ir) = app_with_presets(dir.path());
    assert_eq!(app.presets, vec!["one".to_string(), "two".to_string()]);
    app.page = Page::Presets;
    app.selected_control = 1;
    app.activate_page();
    assert_eq!(app.engine.controls.input_db(), -12.0);
    assert!(!app.preset_open);
    assert_eq!(
        app.status,
        "Preset loaded: two (press a to apply the audio settings)"
    );
    app.selected_control = 0;
    app.activate_page();
    assert_eq!(app.engine.controls.input_db(), -6.0);
    assert!(!app.preset_open);
    assert_eq!(
        app.status,
        "Preset loaded: one (press a to apply the audio settings)"
    );
    app.selected_control = 2;
    app.activate_page();
    assert!(app.preset_open);
    app.preset_open = false;
    app.presets.clear();
    app.selected_control = 0;
    app.activate_page();
    assert!(app.preset_open);
}

#[test]
fn app_publishes_the_rate_the_card_really_runs_at() {
    let mut app = test_app();
    let base = Instant::now() + Duration::from_secs(10);
    app.engine.telemetry.running_since_ns.store(
        crate::audio::rate_check::monotonic_ns(base),
        Ordering::Relaxed,
    );
    app.engine.telemetry.blocks.store(0, Ordering::Relaxed);
    app.engine
        .telemetry
        .period_frames
        .store(16, Ordering::Relaxed);
    app.engine
        .telemetry
        .sample_rate
        .store(48_000, Ordering::Relaxed);
    app.update_at(base);
    app.engine.telemetry.blocks.store(4_544, Ordering::Relaxed);
    app.update_at(base + Duration::from_secs(2));
    app.engine.telemetry.blocks.store(9_088, Ordering::Relaxed);
    app.update_at(base + Duration::from_secs(4));
    assert_eq!(
        app.engine
            .telemetry
            .measured_rate_hz
            .load(Ordering::Relaxed),
        36_352
    );
}

fn drive_rate_session(app: &mut App, base: Instant, blocks_per_second: u64) {
    app.engine.telemetry.blocks.store(0, Ordering::Relaxed);
    app.engine
        .telemetry
        .period_frames
        .store(16, Ordering::Relaxed);
    app.engine
        .telemetry
        .sample_rate
        .store(48_000, Ordering::Relaxed);
    app.engine.telemetry.running_since_ns.store(
        crate::audio::rate_check::monotonic_ns(base),
        Ordering::Relaxed,
    );
    app.update_at(base);
    for second in 1..=4 {
        app.engine
            .telemetry
            .blocks
            .store(blocks_per_second * second * 2 / 16, Ordering::Relaxed);
        app.update_at(base + Duration::from_secs(second * 2));
    }
}

#[test]
fn app_warns_once_when_the_card_runs_slow() {
    let mut app = test_app();
    let base = Instant::now() + Duration::from_secs(20);
    drive_rate_session(&mut app, base, 36_352);
    assert_eq!(
        app.engine.telemetry.rate_warning_hz.load(Ordering::Relaxed),
        36_352
    );
    assert_eq!(
        app.engine
            .telemetry
            .measured_rate_hz
            .load(Ordering::Relaxed),
        36_352
    );
    let messages = crate::shared::lock(&app.engine.logs).messages();
    let line = "card rate: 36352 Hz measured for 48000 Hz requested, period 16";
    assert_eq!(
        messages.iter().filter(|message| *message == line).count(),
        1,
        "{messages:?}"
    );
    let text = render_size(&mut app, 120, 40);
    let footer =
        "the card runs at 36352 Hz instead of 48000 Hz at this period: use a larger period";
    assert!(text.contains(footer), "{text}");
    app.update_at(base + Duration::from_secs(10));
    let messages = crate::shared::lock(&app.engine.logs).messages();
    assert_eq!(
        messages.iter().filter(|message| *message == line).count(),
        1,
        "{messages:?}"
    );
}

#[test]
fn app_does_not_warn_on_a_normal_session() {
    let mut app = test_app();
    let base = Instant::now() + Duration::from_secs(30);
    drive_rate_session(&mut app, base, 48_000);
    assert_eq!(
        app.engine.telemetry.rate_warning_hz.load(Ordering::Relaxed),
        0
    );
    assert_eq!(
        app.engine
            .telemetry
            .measured_rate_hz
            .load(Ordering::Relaxed),
        48_000
    );
    let messages = crate::shared::lock(&app.engine.logs).messages();
    assert!(
        !messages
            .iter()
            .any(|message| message.starts_with("card rate:")),
        "{messages:?}"
    );
    let text = render_size(&mut app, 120, 40);
    assert!(!text.contains("the card runs at"), "{text}");
}
