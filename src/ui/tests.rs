use super::*;
use crate::alsa::devices::DeviceInfo;
use crate::shared::{split_queues, AudioQueues};
use crate::system::{Permission, Scope, Status, SystemCheck};
use ratatui::backend::TestBackend;
use std::path::{Path, PathBuf};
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
    let mut app = App::new(engine, ui, Config::default(), Vec::new(), None);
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
    app.models_dirs =
        vec![std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models")];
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
    let mut text = String::new();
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
// -60 dB and -120 dB both clamp to an empty meter_bar (widgets.rs:107-113).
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
    assert_eq!(app.page, Page::Dsp);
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
    let mut app = App::new(engine, ui, config, Vec::new(), None);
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
    let mut app = App::new(engine, ui, config, Vec::new(), None);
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
    assert_eq!(app.page, Page::Audio);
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

// dialogs.rs:10-32: emptying draw_preset_name keeps `preset_open` true but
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
    let mut app = App::new(engine, ui, Config::default(), vec![root.clone()], None);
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
    let mut app = App::new(engine, ui, Config::default(), vec![root.clone()], None);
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

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "nam-tui-t3-ui-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("temp dir");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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
    );
    (app, audio, ir_dir)
}

#[test]
fn a1_load_preset_applies_every_field() {
    let preset_dir = TempDir::new("a1-preset");
    Settings {
        period: 256,
        buffer: 1024,
        input_channel: 3,
        rt_priority: 80,
        no_rt: true,
        rt_hardening: true,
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
    assert!(app.rt_hardening);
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
fn a2_load_preset_computes_periods_from_the_preset() {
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
fn a3_load_preset_queues_the_model_and_clears_the_cab() {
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
    ("presets", &[(120, 40), (80, 24)]),
    ("system", &[(120, 40), (80, 24)]),
    ("model-selector", &[(120, 40), (80, 24)]),
    ("ir-selector", &[(120, 40), (80, 24)]),
    ("preset-name", &[(120, 40), (80, 24)]),
    ("help", &[(120, 40), (80, 24)]),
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
    // header.rs:281-285 chooses the header border colour from the engine state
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
fn snapshot_system_report() -> SystemReport {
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
    SystemReport::new(vec![
        check("kernel.release", "kernel", Status::Info, "6.8.0-31-generic"),
        check("kernel.preempt", "kernel", Status::Ok, "PREEMPT voluntary"),
        check(
            "cpu.governor",
            "cpu",
            Status::Warn,
            "powersave (epp performance)",
        ),
        check("irq.threadirqs", "irq", Status::Hint, "not enabled"),
        check("rt.priority", "rt", Status::Ok, "70 (SCHED_FIFO)"),
        check("sound.pcm", "sound", Status::Unknown, "hw:CARD=U192k,DEV=0"),
    ])
}

/// Deterministic App state shared by every snapshot: fixed telemetry, fixed
/// device/model/IR/preset names and a fixed DSP-load history.
fn snapshot_app() -> App {
    let engine = Arc::new(EngineShared::new());
    engine.telemetry.set_engine_state(EngineState::Running);
    let config = Config {
        ir_dirs: vec![PathBuf::from("/snapshot/ir")],
        ..Config::default()
    };
    let (ui, _audio, _loader) = split_queues();
    let mut app = App::new(engine, ui, config, Vec::new(), None);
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
        telemetry.model_details.write(b"48 kHz, 2 channels");
        telemetry.rt_reason.write(b"isolated core selected");
        telemetry.rt_housekeeping.write(b"Housekeeping CPUs: 0-1.");
        telemetry.blocks.store(1000, Ordering::Relaxed);
        telemetry
            .process_total_ns
            .store(2_000_000_000, Ordering::Relaxed);
    }
    app.load_meter.update(1000, 2_000_000_000, 128, 48_000);
    app.engine.telemetry.blocks.store(1001, Ordering::Relaxed);
    app.engine
        .telemetry
        .process_total_ns
        .store(2_000_266_000, Ordering::Relaxed);

    app.device = "hw:CARD=U192k,DEV=0".to_string();
    app.cab_path = Some(PathBuf::from("/irs/cab-4x12.wav"));
    app.cab_latency = 64;
    app.cab_normalize = true;
    app.preset_dir = Some(PathBuf::from("/presets"));
    app.presets = vec!["clean".to_string(), "crunch".to_string()];
    app.dsp_history = (0..60u64).map(|index| (index % 10) * 10).collect();

    let controls = &app.engine.controls;
    controls.set_input_db(-6.0);
    controls.set_output_db(3.0);
    controls.set_quality(1.0);
    controls.set_bypass(false);
    controls.set_gate_enabled(true);
    controls.set_gate_threshold_db(-40.0);
    controls.set_gate_hysteresis_db(3.0);
    controls.set_gate_hold_ms(50);
    controls.set_gate_release_ms(200);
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
    app.models_dirs = vec![dir.path().to_path_buf()];
    app.reload_models(false);
    app.open_selector();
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
    app.devices = vec![test_device(0, "Test card A"), test_device(1, "Test card B")];
    app.selected_device = 0;
    app.device_open = true;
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
        "presets" => app.page = Page::Presets,
        "system" => {
            app.page = Page::System;
            app.collect_system();
        }
        "model-selector" => fill_model_selector(&mut app),
        "ir-selector" => fill_ir_selector(&mut app),
        "preset-name" => {
            app.page = Page::Presets;
            app.open_preset_save();
            app.preset_input = "my tone".to_string();
        }
        "help" => app.help_open = true,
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
        "signal-empty-histogram" => {}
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

// T5 key handling.  Every expected value comes from the cited code; no value
// here was captured from a run.

// mod.rs:375-378 (Ctrl-C before help), 406 (q), 477-480 (request_quit).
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

// mod.rs:379-384: with the help open, `q` closes it like Esc/Enter/? and must
// not quit; once the help is closed, `q` quits as usual (mod.rs:406, 477-480).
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

// mod.rs:379-383 (help closes on Esc/Enter/?), 414 (? opens).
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
        Config::default(),
        vec![dir.path().to_path_buf()],
        None,
    );
    app.open_selector();
    (app, audio, dir)
}

// model_select.rs:38-81 (filter, Backspace, Ctrl-U, navigation, length cap).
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

// model_select.rs:40, 49, 73-77, 93-115.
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

// cabinet.rs:30-48 (IR selector keys and empty list).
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

    // Three files: +1 and -1 are no longer equal modulo 3, so the Up wrap at
    // cabinet.rs:35 must land on 2 and the Down wrap at cabinet.rs:40 on 0.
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
    assert!(matches!(audio.cab_requests.pop(), Some(CabCommand::Set(_))));
}

fn test_device(card: i32, name: &str) -> DeviceInfo {
    DeviceInfo {
        card,
        device: 0,
        name: name.to_string(),
        playback: true,
        capture: true,
    }
}

// devices.rs:37-58.  The list is set directly from public DeviceInfo fields;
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
    // (devices.rs:39-49).  With two entries both wraps give the same index.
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

// presets.rs:15-46 (typing, Backspace, Enter, Esc, length cap) and
// settings.rs:157-177 (preset name validation).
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

// draw_tabs applies fg(Cyan) + BOLD|UNDERLINED to the active title cells
// (mod.rs:557-568; ratatui tabs.rs:403-414).  The `|` -> `^` mutant is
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
// (100-30)/2 = 35%, so the popup is Rect(24, 14, 72, 12) (widgets.rs:50-64).
//
// widgets.rs:54 and 60 are the END margins.  In ratatui 0.29.0 a
// `Percentage(p)` constraint is an independent strong equality
// `segment.size == area.size * p / 100`
// (ratatui-0.29.0/src/layout/layout.rs:836-838); the default flex is
// `Flex::Start` (ratatui-0.29.0/src/layout/flex.rs:88-89), which pins the
// first spacer to zero and lets the *last spacer* absorb the leftover
// (ratatui-0.29.0/src/layout/layout.rs:899-907).  The rect returned here is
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

// mod.rs:422-445: Up/Down walk the page control list and wrap at both ends;
// mod.rs:409 guards `s` with `self.page == Page::Presets`.
#[test]
fn main_control_list_wraps_and_preset_save_is_page_scoped() {
    let mut app = test_app();
    app.page = Page::Amp;
    assert_eq!(app.page_len(), 4);

    app.selected_control = 0;
    app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE));
    assert_eq!(
        app.selected_control, 3,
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

// cabinet.rs:43: `r` calls open_ir_selector (cabinet.rs:15-26), which rescans
// ir_dirs and refills ir_files.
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

// model_select.rs:54 (Delete clears the filter), 58 (F5 rescans models_dirs)
// and 59-68 (`u` without Ctrl is a filter character, not the Ctrl-U clear).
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

// header.rs:181: the compact In/Out line is Yellow when EITHER channel clips
// (`input_peak >= 1.0 || output_peak >= 1.0`).  Only the style changes, so the
// assertion reads cell colours: at 80x24 the compact header draws the line, at
// 120x40 it is not drawn at all (show_levels = compact, mod.rs:527).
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

// presets.rs:62-103: load_preset must take period, buffer, input_channel and
// rt_priority from the Config built by Settings::apply_to_config
// (settings.rs:207-216), so the UI shows what the engine will apply.
#[test]
fn a4_load_preset_bounds_values_too_high() {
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
fn a5_load_preset_bounds_values_too_low() {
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
fn a6_load_preset_keeps_the_device_when_the_preset_one_is_invalid() {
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
