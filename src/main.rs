//! nam-tui entry point: CLI, terminal lifecycle, thread startup.

#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::io::{self, Write};
use std::panic;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use crossterm::cursor::{Hide, Show};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;

use nam_tui::alsa::devices;
use nam_tui::audio::{self, EngineConfig};
use nam_tui::cli::{self, ParseOutcome};
use nam_tui::error::{AppError, Result};
use nam_tui::models;
use nam_tui::rt;
use nam_tui::settings::Settings;
use nam_tui::shared::{lock, split_queues, EngineShared};
use nam_tui::telemetry::EngineState;
use nam_tui::ui;

fn main() -> ExitCode {
    rt::remember_original_affinity();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let settings = match Settings::load(Settings::config_root().as_deref()) {
        Ok(Some(settings)) => settings,
        Ok(None) => Settings::default(),
        Err(error) => {
            eprintln!("Settings ignored: {error}");
            Settings::default()
        }
    };
    let mut base = nam_tui::cli::Config::default();
    settings.apply_to_config(&mut base);
    let outcome = cli::parse_env_with_base(base)?;
    let config = match outcome {
        ParseOutcome::Help => {
            print!("{}", cli::help_text());
            return Ok(());
        }
        ParseOutcome::Version => {
            println!("nam-tui {}", nam_tui::version::display());
            return Ok(());
        }
        ParseOutcome::Run(config) => config,
    };

    cli::validate_rt_cpu_flags(config.rt_cpu, config.rt_hardening, config.no_rt)
        .map_err(AppError::cli)?;
    if let Some(cpu) = config.rt_cpu {
        rt::validate_rt_cpu(cpu, &rt::allowed_cpus()).map_err(AppError::cli)?;
    }

    if config.check {
        if !nam_tui::check::run(&config) {
            std::process::exit(1);
        }
        return Ok(());
    }

    if config.list_devices {
        let cards = devices::enumerate_cards();
        print!("{}", devices::format_listing(&cards));
        return Ok(());
    }

    if config.bench {
        return nam_tui::bench::run(&config);
    }

    let metrics_config = config.clone();
    let models_dirs = config.resolved_models_dirs();
    let mut initial_model = config
        .model
        .as_ref()
        .map(|path| models::absolute_model_path(path))
        .transpose()?;
    if initial_model.is_none() {
        initial_model = models::first_available_model(&models_dirs);
    }

    let engine = Arc::new(EngineShared::new());
    engine
        .telemetry
        .metrics_enabled
        .store(config.metrics, Ordering::Relaxed);
    settings.apply_to_controls(&engine.controls);
    *lock(&engine.desired_model) = initial_model.clone();
    // The guard must be installed before any thread that calls ALSA and dropped
    // only after all of them are joined; this ordering is required by the
    // callback's safety invariant.
    let _alsa_guard = nam_tui::alsa::install_error_handler(&engine);
    let engine_config = EngineConfig {
        device: config.device.clone(),
        period: config.period,
        buffer: config.buffer,
        rate: config.rate,
        input_channel: config.input_channel,
        rt_priority: config.rt_priority,
        no_rt: config.no_rt,
        rt_hardening: config.rt_hardening,
        rt_cpu: config.rt_cpu,
        initial_model,
    };
    let (ui_queues, audio_queues, loader_queues) = split_queues();
    let engine_for_thread = Arc::clone(&engine);
    let panic_engine = Arc::clone(&engine);
    let audio_thread = thread::Builder::new()
        .name("nam-audio".to_string())
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
                audio::run_engine(
                    engine_for_thread,
                    engine_config,
                    audio_queues,
                    loader_queues,
                );
            }));
            if result.is_err() {
                panic_engine.loader_running.store(false, Ordering::Release);
                panic_engine.telemetry.set_engine_state(EngineState::Error);
                panic_engine.set_fatal("the audio thread stopped on a panic");
            }
        })
        .map_err(|error| AppError::Audio(format!("creating the audio thread: {error}")))?;

    install_panic_hook();
    let mut terminal = init_terminal().map_err(|error| AppError::io("terminal", error))?;
    let ui_result = ui::run(
        &mut terminal,
        Arc::clone(&engine),
        ui_queues,
        config,
        models_dirs,
    );
    restore_terminal();

    engine.shutdown.store(true, Ordering::Release);
    let audio_result = audio_thread.join();

    if let Some(path) = metrics_config.metrics_json.as_deref() {
        if let Err(error) = nam_tui::metrics::write_snapshot(&engine, &metrics_config, path) {
            eprintln!("Metrics not written: {error}");
        }
    }
    if let Some(fatal) = engine.fatal() {
        eprintln!("Audio engine error: {fatal}");
    }
    if audio_result.is_err() {
        eprintln!("The audio thread ended abnormally.");
    }
    if let Err(error) = ui_result {
        return Err(AppError::io("terminal interface", error));
    }
    Ok(())
}

fn init_terminal() -> io::Result<Terminal<CrosstermBackend<io::Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    if let Err(error) = execute!(stdout, EnterAlternateScreen, Hide) {
        let _ = disable_raw_mode();
        return Err(error);
    }
    let backend = CrosstermBackend::new(stdout);
    match Terminal::new(backend) {
        Ok(terminal) => Ok(terminal),
        Err(error) => {
            restore_terminal();
            Err(error)
        }
    }
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = execute!(stdout, LeaveAlternateScreen, Show);
    let _ = stdout.flush();
}

fn install_panic_hook() {
    let original = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        restore_terminal();
        original(info);
    }));
}
