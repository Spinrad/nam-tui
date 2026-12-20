//! nam-tui entry point: CLI, terminal lifecycle, thread startup.

#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::OsString;
use std::io::{self, Write};
use std::panic;
use std::path::Path;
use std::process::ExitCode;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread;

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::Terminal;

use nam_tui::{
    absolute_model_path, allowed_cpus, detect_help_or_version, detect_standalone, display,
    enumerate_cards, first_available_model, format_listing, help_text, install_error_handler,
    install_panic_hook, load_render_preset, lock, parse_from_with_base, parse_trace, perfetto_json,
    print_captured_panic, remember_original_affinity, run_bench, run_check, run_engine,
    run_render_wav, run_ui, split_queues, trace_capacity, trace_summary, validate_rt_cpu,
    validate_rt_cpu_flags, write_snapshot, write_tsv, AppError, AudioQueues, CheckInputs, Config,
    EngineConfig, EngineShared, EngineState, LoaderQueues, Mode, MonotonicClock, NoTrace,
    ParseOutcome, Result, RingTrace, Settings, StageStats, StopReason, TraceHeader, TraceRow,
    TraceStateCell,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct RunFailures {
    check_failed: bool,
    metrics_not_written: bool,
    trace_not_written: bool,
    engine_fatal: bool,
    audio_thread_abnormal: bool,
    list_devices_empty: bool,
}

impl RunFailures {
    fn any(&self) -> bool {
        self.check_failed
            || self.metrics_not_written
            || self.trace_not_written
            || self.engine_fatal
            || self.audio_thread_abnormal
            || self.list_devices_empty
    }
}

/// The tracer the audio thread runs for this session, chosen once before the
/// thread starts.  `Ring` is built here, on the main thread, so its slots are
/// allocated and touched before the audio thread exists.
enum TracePlan {
    None,
    Stats,
    Ring(RingTrace<MonotonicClock>),
}

/// What the audio thread hands back through `join`.
enum TraceOutput {
    Stats(StageStats<MonotonicClock>),
    Ring(RingTrace<MonotonicClock>),
}

fn kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|text| text.trim().to_string())
        .unwrap_or_default()
}

/// Chooses the tracer once.  The ring is reserved and touched here, on the
/// main thread, before the audio thread exists.
fn trace_plan(config: &Config, trace_state: Arc<TraceStateCell>) -> TracePlan {
    if config.trace.is_some() {
        let capacity = trace_capacity(config.trace_seconds, config.rate, config.period);
        let blocks = u32::try_from(capacity.blocks).unwrap_or(u32::MAX);
        TracePlan::Ring(RingTrace::new(MonotonicClock, blocks, trace_state))
    } else if config.metrics {
        TracePlan::Stats
    } else {
        TracePlan::None
    }
}

/// Runs the engine with the tracer chosen for this session.  Three call sites
/// keep three `process` monomorphizations: `NoTrace`, `StageStats` and
/// `RingTrace`.
fn run_audio_thread(
    plan: TracePlan,
    engine: Arc<EngineShared>,
    config: EngineConfig,
    audio_queues: AudioQueues,
    loader_queues: LoaderQueues,
) -> Option<TraceOutput> {
    match plan {
        TracePlan::Ring(ring) => Some(TraceOutput::Ring(run_engine(
            engine,
            config,
            audio_queues,
            loader_queues,
            ring,
        ))),
        TracePlan::Stats => Some(TraceOutput::Stats(run_engine(
            engine,
            config,
            audio_queues,
            loader_queues,
            StageStats::new(MonotonicClock),
        ))),
        TracePlan::None => {
            run_engine(engine, config, audio_queues, loader_queues, NoTrace);
            None
        }
    }
}

/// Writes the TSV and prints the summary, both on the main thread after the
/// join.  Returns true when the file could not be written.
fn write_trace(engine: &EngineShared, config: &Config, output: Option<&TraceOutput>) -> bool {
    let Some(path) = config.trace.as_deref() else {
        return false;
    };
    let Some(TraceOutput::Ring(ring)) = output else {
        return false;
    };
    let header = TraceHeader {
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        device: Some(config.device.clone()),
        rate: config.rate,
        period: config.period,
        periods: Some(config.buffer / config.period.max(1)),
        pid: std::process::id(),
        tid: engine.telemetry.rt_tid.load(Ordering::Relaxed),
        kernel: Some(kernel_release()),
        blocks: None,
        stop: StopReason::End,
    };
    let (header, rows) = ring.rows(header);
    let mut failed = false;
    if let Err(error) = write_tsv(&header, &rows, path) {
        eprintln!("Trace not written: {error}");
        failed = true;
    }
    eprint!("{}", trace_summary(&header, &rows));
    failed
}

fn exit_code(outcome: &Result<RunFailures>) -> u8 {
    match outcome {
        Ok(failures) => u8::from(failures.any()),
        Err(_) => 1,
    }
}

fn save_settings_at_exit(settings: &Settings, root: Option<&Path>) -> Option<String> {
    settings
        .save(root)
        .err()
        .map(|error| format!("Settings not saved: {error}"))
}

fn check_failed(success: bool) -> bool {
    !success
}

fn main() -> ExitCode {
    remember_original_affinity();
    let outcome = run();
    print_captured_panic();
    if let Err(error) = &outcome {
        eprintln!("{error}");
    }
    ExitCode::from(exit_code(&outcome))
}

fn print_help_or_version(outcome: ParseOutcome) -> Option<Config> {
    match outcome {
        ParseOutcome::Help => {
            print!("{}", help_text());
            None
        }
        ParseOutcome::Version => {
            println!("nam-tui {}", display());
            None
        }
        ParseOutcome::Run(config) => Some(config),
    }
}

/// Reads a trace file and prefixes a parse error with its path and line.
fn read_trace(path: &Path) -> Result<(TraceHeader, Vec<TraceRow>)> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| AppError::cli(format!("reading {}: {error}", path.display())))?;
    parse_trace(&text).map_err(|error| {
        AppError::cli(format!(
            "{}: line {}: {error}",
            path.display(),
            error.line()
        ))
    })
}

/// The two modes that read a trace again.  They use no settings, no ALSA and
/// no terminal.
fn run_trace_mode(config: &Config) -> Result<RunFailures> {
    match config.mode()? {
        Mode::TraceReport => {
            let path = config
                .trace_report
                .as_deref()
                .expect("the report mode has a path");
            let (header, rows) = read_trace(path)?;
            print!("{}", trace_summary(&header, &rows));
        }
        Mode::TraceExport => {
            let path = config
                .trace_export
                .as_deref()
                .expect("the export mode has a path");
            let (header, rows) = read_trace(path)?;
            print!("{}", perfetto_json(&header, &rows));
        }
        _ => unreachable!("only the trace-reading modes are standalone"),
    }
    Ok(RunFailures::default())
}

#[expect(
    clippy::too_many_lines,
    reason = "the program's start in order: arguments, settings, the audio thread, the interface, then what is left to report"
)]
fn run() -> Result<RunFailures> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if let Some(outcome) = detect_help_or_version(args.clone())? {
        print_help_or_version(outcome);
        return Ok(RunFailures::default());
    }
    if let Some(config) = detect_standalone(args.clone())? {
        return run_trace_mode(&config);
    }

    let settings = match Settings::load(Settings::config_root().as_deref()) {
        Ok(Some(settings)) => settings,
        Ok(None) => Settings::default(),
        Err(error) => {
            eprintln!("Settings ignored: {error}");
            Settings::default()
        }
    };
    let mut base = Config::default();
    settings.apply_to_config(&mut base);
    // The card already stored before this run.  The command line may replace it
    // for the session, but must not replace it in the saved settings unless a
    // session with that card really ran.
    let stored_device = base.device.clone();
    let Some(mut config) = print_help_or_version(parse_from_with_base(args.clone(), base)?) else {
        return Ok(RunFailures::default());
    };
    let mut render_preset: Option<Settings> = None;
    if config.render_wav.is_some() {
        if let Some(name) = config.preset.clone() {
            let preset = load_render_preset(&name)?;
            let mut base = Config::default();
            settings.apply_to_config(&mut base);
            preset.apply_to_config(&mut base);
            let Some(reparsed) = print_help_or_version(parse_from_with_base(args, base)?) else {
                return Ok(RunFailures::default());
            };
            config = reparsed;
            render_preset = Some(preset);
        }
    }

    validate_rt_cpu_flags(config.rt_cpu, config.rt_hardening, config.no_rt)
        .map_err(AppError::cli)?;
    if let Some(cpu) = config.rt_cpu {
        validate_rt_cpu(cpu, &allowed_cpus()).map_err(AppError::cli)?;
    }

    let mut failures = RunFailures::default();
    match config.mode()? {
        Mode::Check => {
            let inputs = CheckInputs::detect(&config);
            failures.check_failed = check_failed(run_check(&config, &inputs));
            return Ok(failures);
        }
        Mode::ListDevices => {
            let cards = enumerate_cards();
            print!("{}", format_listing(&cards));
            failures.list_devices_empty = cards.is_empty();
            return Ok(failures);
        }
        Mode::Bench => {
            run_bench(&config)?;
            return Ok(failures);
        }
        Mode::RenderWav => {
            run_render_wav(&config, &settings, render_preset.as_ref())?;
            return Ok(failures);
        }
        Mode::TraceReport | Mode::TraceExport => {
            unreachable!("the trace-reading modes run before settings are loaded")
        }
        Mode::Run => {}
    }

    let metrics_config = config.clone();
    let models_dirs = config.resolved_models_dirs();
    let mut initial_model = config
        .model
        .as_ref()
        .map(|path| absolute_model_path(path))
        .transpose()?;
    if initial_model.is_none() {
        initial_model = first_available_model(&models_dirs);
    }

    let engine = Arc::new(EngineShared::new());
    settings.apply_to_controls(&engine.controls);
    *lock(&engine.desired_model) = initial_model.clone();
    // The guard must be installed before any thread that calls ALSA and dropped
    // only after all of them are joined; this ordering is required by the
    // callback's safety invariant.
    let _alsa_guard = install_error_handler(&engine);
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
    let trace_plan = trace_plan(&metrics_config, Arc::clone(&engine.trace_state));
    let audio_thread = thread::Builder::new()
        .name("nam-audio".to_string())
        .stack_size(2 * 1024 * 1024)
        .spawn(move || {
            let result = panic::catch_unwind(panic::AssertUnwindSafe(|| {
                run_audio_thread(
                    trace_plan,
                    engine_for_thread,
                    engine_config,
                    audio_queues,
                    loader_queues,
                )
            }));
            match result {
                Ok(output) => output,
                Err(_) => {
                    panic_engine.loader_running.store(false, Ordering::Release);
                    panic_engine.telemetry.set_engine_state(EngineState::Error);
                    panic_engine.set_fatal("the audio thread stopped on a panic");
                    None
                }
            }
        })
        .map_err(|error| AppError::Audio(format!("creating the audio thread: {error}")))?;

    install_panic_hook(restore_terminal);
    let mut terminal = init_terminal().map_err(|error| AppError::io("terminal", error))?;
    let session = run_ui(
        &mut terminal,
        Arc::clone(&engine),
        ui_queues,
        config,
        models_dirs,
        stored_device,
        settings,
    );
    restore_terminal();
    if let Some(message) =
        save_settings_at_exit(&session.settings, Settings::config_root().as_deref())
    {
        eprintln!("{message}");
    }

    engine.shutdown.store(true, Ordering::Release);
    let audio_result = audio_thread.join();
    let trace_output = match &audio_result {
        Ok(output) => output.as_ref(),
        Err(_) => None,
    };
    let stage_stats = match trace_output {
        Some(TraceOutput::Stats(stats)) => Some(stats),
        _ => None,
    };

    if let Some(path) = metrics_config.metrics_json.as_deref() {
        if let Err(error) = write_snapshot(&engine, &metrics_config, stage_stats, path) {
            eprintln!("Metrics not written: {error}");
            failures.metrics_not_written = true;
        }
    }
    if write_trace(&engine, &metrics_config, trace_output) {
        failures.trace_not_written = true;
    }
    if let Some(fatal) = engine.fatal() {
        eprintln!("Audio engine error: {fatal}");
        failures.engine_fatal = true;
    }
    if audio_result.is_err() {
        eprintln!("The audio thread ended abnormally.");
        failures.audio_thread_abnormal = true;
    }
    if let Err(error) = session.result {
        return Err(AppError::io("terminal interface", error));
    }
    Ok(failures)
}

fn init_terminal() -> io::Result<Terminal<CrosstermBackend<io::Stdout>>> {
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    if let Err(error) = execute!(stdout, EnterAlternateScreen, Hide) {
        restore_terminal();
        return Err(error);
    }
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = match Terminal::new(backend) {
        Ok(terminal) => terminal,
        Err(error) => {
            restore_terminal();
            return Err(error);
        }
    };
    if let Err(error) = prepare_terminal(&mut terminal) {
        restore_terminal();
        return Err(error);
    }
    Ok(terminal)
}

fn prepare_terminal<B: Backend>(terminal: &mut Terminal<B>) -> io::Result<()> {
    terminal.clear()
}

fn write_restore_sequences(writer: &mut impl Write) -> io::Result<()> {
    execute!(
        writer,
        Clear(ClearType::All),
        MoveTo(0, 0),
        LeaveAlternateScreen,
        Show
    )
}

fn restore_terminal() {
    let _ = disable_raw_mode();
    let mut stdout = io::stdout();
    let _ = write_restore_sequences(&mut stdout);
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    #[test]
    fn startup_clears_every_cell() {
        let backend = TestBackend::with_lines(["aaaa", "bbbb"]);
        let mut terminal = Terminal::new(backend).expect("terminal");
        prepare_terminal(&mut terminal).expect("prepare");
        for cell in terminal.backend().buffer().content() {
            assert_eq!(cell.symbol(), " ");
        }
    }

    #[test]
    fn exit_codes_follow_failures() {
        assert_eq!(exit_code(&Ok(RunFailures::default())), 0);
        let failures = [
            RunFailures {
                check_failed: true,
                ..RunFailures::default()
            },
            RunFailures {
                metrics_not_written: true,
                ..RunFailures::default()
            },
            RunFailures {
                trace_not_written: true,
                ..RunFailures::default()
            },
            RunFailures {
                engine_fatal: true,
                ..RunFailures::default()
            },
            RunFailures {
                audio_thread_abnormal: true,
                ..RunFailures::default()
            },
            RunFailures {
                list_devices_empty: true,
                ..RunFailures::default()
            },
        ];
        for failure in failures {
            assert_eq!(exit_code(&Ok(failure)), 1);
        }
        assert_eq!(exit_code(&Err(AppError::usage("failure"))), 1);
    }

    #[test]
    fn empty_device_list_is_a_failure() {
        let failures = RunFailures {
            list_devices_empty: true,
            ..RunFailures::default()
        };
        assert_eq!(exit_code(&Ok(failures)), 1);
    }

    #[test]
    fn check_failure_is_the_inverse_of_success() {
        assert!(!check_failed(true));
        assert!(check_failed(false));
    }

    #[test]
    fn settings_save_failure_keeps_its_message() {
        let message = save_settings_at_exit(&Settings::default(), None).expect("save failure");
        assert_eq!(
            message,
            "Settings not saved: configuration directory not found"
        );
    }

    #[test]
    fn kernel_release_reads_the_osrelease_file() {
        let expected = std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .expect("osrelease")
            .trim()
            .to_string();
        assert_eq!(kernel_release(), expected);
    }

    fn missing_device_config() -> EngineConfig {
        EngineConfig {
            device: "hw:CARD=__nam_tui_missing__,DEV=0".to_string(),
            period: 128,
            buffer: 256,
            rate: 48_000,
            input_channel: 0,
            rt_priority: 70,
            no_rt: true,
            rt_hardening: false,
            rt_cpu: None,
            initial_model: None,
        }
    }

    #[test]
    fn run_audio_thread_returns_the_chosen_tracer() {
        let engine = Arc::new(EngineShared::new());
        let (_ui, audio, loader) = split_queues();
        let output = run_audio_thread(
            TracePlan::Stats,
            Arc::clone(&engine),
            missing_device_config(),
            audio,
            loader,
        );
        assert!(matches!(output, Some(TraceOutput::Stats(_))));

        let (_ui, audio, loader) = split_queues();
        let output = run_audio_thread(
            TracePlan::Ring(RingTrace::new(
                MonotonicClock,
                1,
                Arc::new(TraceStateCell::new()),
            )),
            Arc::clone(&engine),
            missing_device_config(),
            audio,
            loader,
        );
        assert!(matches!(output, Some(TraceOutput::Ring(_))));

        let (_ui, audio, loader) = split_queues();
        let output = run_audio_thread(
            TracePlan::None,
            engine,
            missing_device_config(),
            audio,
            loader,
        );
        assert!(output.is_none());
    }

    #[test]
    fn write_trace_writes_periods_and_reports_write_failures() {
        let engine = EngineShared::new();
        let root = std::env::temp_dir().join(format!(
            "nam-tui-trace-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("temp directory");
        let output = TraceOutput::Ring(RingTrace::new(
            MonotonicClock,
            1,
            Arc::new(TraceStateCell::new()),
        ));

        // A missing nested parent is created, and the header uses the
        // requested buffer and period.
        let path = root.join("nested").join("trace.tsv");
        let config = Config {
            trace: Some(path.clone()),
            period: 128,
            buffer: 384,
            ..Config::default()
        };
        assert!(!write_trace(&engine, &config, Some(&output)));
        let text = std::fs::read_to_string(&path).expect("trace file");
        assert!(text.contains("# rate=48000\n"), "{text}");
        assert!(text.contains("# period=128\n"), "{text}");
        assert!(text.contains("# periods=3\n"), "{text}");

        // No trace path: no failure.
        assert!(!write_trace(&engine, &Config::default(), Some(&output)));

        // A parent that is a regular file cannot be created.
        let blocked = root.join("blocked");
        std::fs::write(&blocked, b"x").expect("blocked parent");
        let config = Config {
            trace: Some(blocked.join("trace.tsv")),
            ..Config::default()
        };
        assert!(write_trace(&engine, &config, Some(&output)));

        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn exit_clears_before_leaving_the_alternate_screen() {
        let mut bytes = Vec::new();
        write_restore_sequences(&mut bytes).expect("restore");
        let clear = bytes
            .windows(4)
            .position(|window| window == b"\x1b[2J")
            .expect("clear sequence");
        let leave = bytes
            .windows(8)
            .position(|window| window == b"\x1b[?1049l")
            .expect("leave alternate screen sequence");
        assert!(
            clear < leave,
            "the screen must be cleared before leaving the alternate screen"
        );
    }
}
