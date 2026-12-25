//! Session without the interface: same engine and update cycle, no terminal.
//!
//! SIGINT and SIGTERM are blocked before the first thread and waited on with
//! `sigtimedwait`, so a script can stop the session cleanly and a second
//! signal during shutdown stays blocked.

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::cli::Config;
use crate::settings::Settings;
use crate::shared::{EngineShared, UiQueues};
use crate::telemetry::EngineState;
use crate::ui::{self, REFRESH};

/// Wait between two checks of the signal mask; the session still updates on
/// every [`REFRESH`].
const WAIT_SLICE: Duration = Duration::from_millis(16);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadlessStop {
    Signal,
    Duration,
    EngineFatal,
}

pub fn stop_reason(
    signal: bool,
    elapsed: Duration,
    duration: Option<Duration>,
    fatal: bool,
) -> Option<HeadlessStop> {
    if signal {
        Some(HeadlessStop::Signal)
    } else if fatal {
        Some(HeadlessStop::EngineFatal)
    } else if duration.is_some_and(|duration| elapsed >= duration) {
        Some(HeadlessStop::Duration)
    } else {
        None
    }
}

pub fn start_line(device: &str, period: u32, buffer: u32, duration: Option<u32>) -> String {
    if let Some(seconds) = duration {
        format!("headless: {device}, period {period}, buffer {buffer}; stops after {seconds} s")
    } else {
        format!("headless: {device}, period {period}, buffer {buffer}; Ctrl-C to stop")
    }
}

pub fn end_line(
    seconds: f64,
    capture_xruns: u64,
    playback_xruns: u64,
    allocs: u64,
    frees: u64,
) -> String {
    format!(
        "headless: {seconds:.1} s, xruns {capture_xruns}/{playback_xruns}, audio alloc {allocs}/{frees}"
    )
}

pub fn block_signals() -> io::Result<()> {
    let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: set is a valid, writable local sigset_t that sigemptyset initializes.
    if unsafe { libc::sigemptyset(set.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: signal is a valid signal number and set was initialized by sigemptyset.
        if unsafe { libc::sigaddset(set.as_mut_ptr(), signal) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: set is a valid signal set built by sigemptyset and sigaddset,
    // and null oldset asks not to read the previous mask.
    let result =
        unsafe { libc::pthread_sigmask(libc::SIG_BLOCK, set.as_ptr(), std::ptr::null_mut()) };
    if result != 0 {
        return Err(io::Error::from_raw_os_error(result));
    }
    Ok(())
}

/// Waits up to `timeout` for a blocked SIGINT or SIGTERM.  Returns true when
/// one arrived, false on timeout or when the wait was interrupted.
pub fn wait_for_signal(timeout: Duration) -> bool {
    let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: set is a valid, writable local sigset_t that sigemptyset initializes.
    if unsafe { libc::sigemptyset(set.as_mut_ptr()) } != 0 {
        return false;
    }
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: signal is a valid signal number and set was initialized by sigemptyset.
        if unsafe { libc::sigaddset(set.as_mut_ptr(), signal) } != 0 {
            return false;
        }
    }
    let timespec = libc::timespec {
        tv_sec: timeout.as_secs() as libc::time_t,
        tv_nsec: timeout.subsec_nanos() as libc::c_long,
    };
    // SAFETY: set is the valid blocked signal set, null info discards the
    // siginfo, and timespec is a valid local timeout.
    let result = unsafe { libc::sigtimedwait(set.as_ptr(), std::ptr::null_mut(), &timespec) };
    // sigtimedwait returns -1 on timeout or error, or a signal number above
    // zero, never 0; `>` and `>=` are equivalent here.
    result > 0
}

struct SessionInfo {
    device: String,
    period: u32,
    buffer: u32,
    duration_seconds: Option<u32>,
}

/// Prints the waiting transitions of the headless loop exactly once each.
struct HeadlessTransitions {
    waiting_announced: bool,
    seen_reconnects: u64,
    rate_warning_announced: bool,
}

impl HeadlessTransitions {
    fn new() -> Self {
        Self {
            waiting_announced: false,
            seen_reconnects: 0,
            rate_warning_announced: false,
        }
    }

    fn messages(&mut self, state: EngineState, reconnects: u64, waiting_for: &str) -> Vec<String> {
        let mut messages = Vec::new();
        if reconnects > self.seen_reconnects {
            self.seen_reconnects = reconnects;
            self.waiting_announced = false;
            messages.push("headless: device back".to_string());
        }
        if state == EngineState::Waiting && !self.waiting_announced {
            self.waiting_announced = true;
            messages.push(format!(
                "headless: device disconnected, waiting for {waiting_for}"
            ));
        }
        if state == EngineState::Running {
            self.waiting_announced = false;
        }
        messages
    }

    fn rate_warning(&mut self, warning_hz: u32, requested_hz: u32, period: u32) -> Option<String> {
        if warning_hz == 0 {
            self.rate_warning_announced = false;
            return None;
        }
        if self.rate_warning_announced {
            return None;
        }
        self.rate_warning_announced = true;
        Some(crate::audio::rate_check::headless_message(
            warning_hz,
            requested_hz,
            period,
        ))
    }
}

struct Inputs {
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    models_dirs: Vec<PathBuf>,
    preset_dir: Option<PathBuf>,
    stored_device: String,
    stored_settings: Settings,
}

/// Announces the session once, the first time the engine runs.
fn start_announcement(already_printed: bool, running: bool) -> (bool, bool) {
    (!already_printed && running, already_printed || running)
}

fn accumulate_signal(signal: bool, arrived: bool) -> bool {
    signal || arrived
}

fn run_loop<F, W>(
    engine: &EngineShared,
    session: &SessionInfo,
    duration: Option<Duration>,
    mut update: F,
    output: &mut W,
) -> io::Result<HeadlessStop>
where
    F: FnMut(),
    W: Write,
{
    let started = Instant::now();
    let mut last_update = started - REFRESH;
    let mut signal = false;
    let mut start_printed = false;
    let mut transitions = HeadlessTransitions::new();
    let reason = loop {
        let telemetry = &engine.telemetry;
        let state = telemetry.engine_state();
        for message in transitions.messages(
            state,
            telemetry.reconnects.load(Ordering::Relaxed),
            &telemetry.waiting_for.read(),
        ) {
            writeln!(output, "{message}")?;
        }
        if let Some(message) = transitions.rate_warning(
            telemetry.rate_warning_hz.load(Ordering::Relaxed),
            telemetry.sample_rate.load(Ordering::Relaxed),
            telemetry.period_frames.load(Ordering::Relaxed),
        ) {
            writeln!(output, "{message}")?;
        }
        let (announce, printed) = start_announcement(start_printed, state == EngineState::Running);
        start_printed = printed;
        if announce {
            writeln!(
                output,
                "{}",
                start_line(
                    &session.device,
                    session.period,
                    session.buffer,
                    session.duration_seconds,
                )
            )?;
        }
        if last_update.elapsed() >= REFRESH {
            update();
            last_update = Instant::now();
        }
        signal = accumulate_signal(signal, wait_for_signal(WAIT_SLICE));
        if let Some(reason) = stop_reason(
            signal,
            started.elapsed(),
            duration,
            engine.fatal().is_some(),
        ) {
            break reason;
        }
    };
    let telemetry = &engine.telemetry;
    writeln!(
        output,
        "{}",
        end_line(
            started.elapsed().as_secs_f64(),
            telemetry.capture_xruns.load(Ordering::Relaxed),
            telemetry.playback_xruns.load(Ordering::Relaxed),
            telemetry.audio_allocations.load(Ordering::Relaxed),
            telemetry.audio_deallocations.load(Ordering::Relaxed),
        )
    )?;
    Ok(reason)
}

fn run_session<W: Write>(inputs: Inputs, output: &mut W) -> io::Result<()> {
    let Inputs {
        engine,
        queues,
        config,
        models_dirs,
        preset_dir,
        stored_device,
        stored_settings,
    } = inputs;
    let session = SessionInfo {
        device: config.device.clone(),
        period: config.period,
        buffer: config.buffer,
        duration_seconds: config.duration,
    };
    let duration = session
        .duration_seconds
        .map(|seconds| Duration::from_secs(u64::from(seconds)));
    let mut app = ui::new_app(
        Arc::clone(&engine),
        queues,
        config,
        models_dirs,
        preset_dir,
        stored_device,
        stored_settings,
    );
    run_loop(&engine, &session, duration, || app.update(), output)?;
    app.request_quit();
    engine.shutdown.store(true, Ordering::Release);
    Ok(())
}

/// Runs a full session without the interface and returns after pushing Quit
/// and setting shutdown, exactly as the interface does on exit.
pub fn run(
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    models_dirs: Vec<PathBuf>,
    preset_dir: Option<PathBuf>,
    stored_device: String,
    stored_settings: Settings,
) {
    let _ = run_session(
        Inputs {
            engine,
            queues,
            config,
            models_dirs,
            preset_dir,
            stored_device,
            stored_settings,
        },
        &mut io::stderr(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::AudioCommand;
    use crate::shared::split_queues;

    fn temporary_root(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "nam-tui-headless-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("temporary directory");
        path
    }

    fn session_inputs(
        engine: Arc<EngineShared>,
        root: &std::path::Path,
    ) -> (Inputs, crate::shared::AudioQueues) {
        let config = Config {
            device: "hw:Loopback,0,0".to_string(),
            period: 128,
            buffer: 256,
            ir_dirs: vec![root.to_path_buf()],
            ..Config::default()
        };
        let (queues, audio, _loader) = split_queues();
        (
            Inputs {
                engine,
                queues,
                config,
                models_dirs: vec![root.to_path_buf()],
                preset_dir: Some(root.to_path_buf()),
                stored_device: "hw:Loopback,0,0".to_string(),
                stored_settings: Settings::default(),
            },
            audio,
        )
    }

    #[test]
    fn stop_decision_names_each_reason() {
        let start = Duration::from_secs(0);
        assert_eq!(
            stop_reason(
                false,
                start + Duration::from_secs(5),
                Some(Duration::from_secs(6)),
                false
            ),
            None
        );
        assert_eq!(
            stop_reason(true, start, Some(Duration::from_secs(6)), false),
            Some(HeadlessStop::Signal)
        );
        assert_eq!(
            stop_reason(
                false,
                start + Duration::from_secs(6),
                Some(Duration::from_secs(6)),
                false
            ),
            Some(HeadlessStop::Duration)
        );
        assert_eq!(
            stop_reason(false, start, Some(Duration::from_secs(6)), true),
            Some(HeadlessStop::EngineFatal)
        );
    }

    #[test]
    fn stop_decision_without_duration_waits_forever() {
        assert_eq!(
            stop_reason(false, Duration::from_secs(86_400), None, false),
            None
        );
        assert_eq!(
            stop_reason(false, Duration::from_secs(86_400), None, true),
            Some(HeadlessStop::EngineFatal)
        );
    }

    #[test]
    fn start_line_names_the_session_and_how_it_stops() {
        assert_eq!(
            start_line("hw:Loopback,0,0", 128, 256, None),
            "headless: hw:Loopback,0,0, period 128, buffer 256; Ctrl-C to stop"
        );
        assert_eq!(
            start_line("hw:Loopback,0,0", 64, 512, Some(15)),
            "headless: hw:Loopback,0,0, period 64, buffer 512; stops after 15 s"
        );
    }

    #[test]
    fn end_line_reports_seconds_xruns_and_audio_allocations() {
        assert_eq!(
            end_line(6.0, 0, 0, 0, 0),
            "headless: 6.0 s, xruns 0/0, audio alloc 0/0"
        );
        assert_eq!(
            end_line(63.25, 2, 3, 1, 2),
            "headless: 63.2 s, xruns 2/3, audio alloc 1/2"
        );
    }

    #[test]
    fn block_signals_blocks_sigint_and_sigterm_in_the_calling_thread() {
        let mask = std::thread::spawn(|| {
            block_signals().expect("block signals");
            let status = std::fs::read_to_string("/proc/thread-self/status").expect("status");
            let line = status
                .lines()
                .find(|line| line.starts_with("SigBlk:"))
                .expect("SigBlk line");
            let bits = u64::from_str_radix(line["SigBlk:".len()..].trim(), 16).expect("mask");
            (
                bits & (1u64 << (libc::SIGINT - 1)) != 0,
                bits & (1u64 << (libc::SIGTERM - 1)) != 0,
            )
        })
        .join()
        .expect("signal thread");
        assert_eq!(mask, (true, true));
    }

    #[test]
    fn a_signal_keeps_accumulating_until_the_loop_stops() {
        assert!(!accumulate_signal(false, false));
        assert!(accumulate_signal(false, true));
        assert!(accumulate_signal(true, false));
        assert!(accumulate_signal(true, true));
    }

    #[test]
    fn start_is_announced_once_when_the_engine_runs() {
        assert_eq!(start_announcement(false, false), (false, false));
        assert_eq!(start_announcement(false, true), (true, true));
        assert_eq!(start_announcement(true, false), (false, true));
        assert_eq!(start_announcement(true, true), (false, true));
    }

    #[test]
    fn session_ends_on_a_fatal_engine_error_and_quits() {
        let root = temporary_root("session");
        let engine = Arc::new(EngineShared::new());
        engine.telemetry.set_engine_state(EngineState::Starting);
        engine.set_fatal("device gone");
        engine.telemetry.capture_xruns.store(2, Ordering::Relaxed);
        engine.telemetry.playback_xruns.store(3, Ordering::Relaxed);
        engine
            .telemetry
            .audio_allocations
            .store(1, Ordering::Relaxed);
        engine
            .telemetry
            .audio_deallocations
            .store(2, Ordering::Relaxed);
        let (inputs, mut audio) = session_inputs(Arc::clone(&engine), &root);
        let mut output = Vec::new();
        run_session(inputs, &mut output).expect("run the session");
        let text = String::from_utf8(output).expect("utf8");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1, "{text}");
        assert!(lines[0].starts_with("headless: "), "{text}");
        assert!(lines[0].contains("xruns 2/3, audio alloc 1/2"), "{text}");
        assert!(engine.shutdown.load(Ordering::Acquire));
        assert!(matches!(audio.commands.pop(), Some(AudioCommand::Quit)));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn the_loop_announces_a_running_engine_and_updates_immediately() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Running);
        engine.set_fatal("test end");
        let session = SessionInfo {
            device: "hw:Loopback,0,0".to_string(),
            period: 128,
            buffer: 256,
            duration_seconds: None,
        };
        let mut output = Vec::new();
        let mut updates = 0;
        let reason =
            run_loop(&engine, &session, None, || updates += 1, &mut output).expect("run the loop");
        assert_eq!(reason, HeadlessStop::EngineFatal);
        assert_eq!(updates, 1);
        let text = String::from_utf8(output).expect("utf8");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert_eq!(
            lines[0],
            "headless: hw:Loopback,0,0, period 128, buffer 256; Ctrl-C to stop"
        );
        assert!(lines[1].starts_with("headless: "), "{text}");
        assert!(lines[1].contains("audio alloc 0/0"), "{text}");
    }

    #[test]
    fn the_loop_stays_silent_until_the_engine_runs() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Starting);
        engine.set_fatal("test end");
        let session = SessionInfo {
            device: "hw:Loopback,0,0".to_string(),
            period: 128,
            buffer: 256,
            duration_seconds: None,
        };
        let mut output = Vec::new();
        let reason = run_loop(&engine, &session, None, || {}, &mut output).expect("loop");
        assert_eq!(reason, HeadlessStop::EngineFatal);
        let text = String::from_utf8(output).expect("utf8");
        assert_eq!(text.lines().count(), 1, "{text}");
        assert!(text.starts_with("headless: "), "{text}");
    }

    #[test]
    fn a_zero_duration_stops_the_loop_with_duration() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Starting);
        let session = SessionInfo {
            device: "hw:Loopback,0,0".to_string(),
            period: 128,
            buffer: 256,
            duration_seconds: Some(1),
        };
        let mut output = Vec::new();
        let reason = run_loop(&engine, &session, Some(Duration::ZERO), || {}, &mut output)
            .expect("run the loop");
        assert_eq!(reason, HeadlessStop::Duration);
    }

    #[test]
    fn waiting_lines_are_announced_once_and_back_after_reconnect() {
        let mut transitions = HeadlessTransitions::new();
        let card = "hw:CARD=U192k,DEV=0";
        assert_eq!(
            transitions.messages(EngineState::Waiting, 0, card),
            vec!["headless: device disconnected, waiting for hw:CARD=U192k,DEV=0"]
        );
        assert!(transitions
            .messages(EngineState::Waiting, 0, card)
            .is_empty());
        assert!(transitions
            .messages(EngineState::Starting, 0, card)
            .is_empty());
        assert!(transitions
            .messages(EngineState::Waiting, 0, card)
            .is_empty());
        assert_eq!(
            transitions.messages(EngineState::Running, 1, card),
            vec!["headless: device back"]
        );
        assert!(transitions
            .messages(EngineState::Running, 1, card)
            .is_empty());
        assert_eq!(
            transitions.messages(EngineState::Waiting, 1, card),
            vec!["headless: device disconnected, waiting for hw:CARD=U192k,DEV=0"]
        );
        assert!(transitions
            .messages(EngineState::Starting, 1, card)
            .is_empty());
        assert!(transitions
            .messages(EngineState::Running, 1, card)
            .is_empty());
        assert_eq!(
            transitions.messages(EngineState::Waiting, 1, card),
            vec!["headless: device disconnected, waiting for hw:CARD=U192k,DEV=0"]
        );
    }

    #[test]
    fn the_rate_warning_is_announced_once_per_session() {
        let mut transitions = HeadlessTransitions::new();
        assert_eq!(transitions.rate_warning(0, 48_000, 16), None);
        assert_eq!(
            transitions.rate_warning(36_352, 48_000, 16),
            Some(
                "headless: the card runs at 36352 Hz instead of 48000 Hz at period 16".to_string()
            )
        );
        assert_eq!(transitions.rate_warning(36_352, 48_000, 16), None);
        assert_eq!(transitions.rate_warning(0, 48_000, 16), None);
        assert_eq!(
            transitions.rate_warning(36_352, 48_000, 16),
            Some(
                "headless: the card runs at 36352 Hz instead of 48000 Hz at period 16".to_string()
            )
        );
    }

    #[test]
    fn the_loop_prints_the_rate_warning_line() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Running);
        engine
            .telemetry
            .sample_rate
            .store(48_000, Ordering::Relaxed);
        engine.telemetry.period_frames.store(16, Ordering::Relaxed);
        engine
            .telemetry
            .rate_warning_hz
            .store(36_352, Ordering::Relaxed);
        engine.set_fatal("test end");
        let session = SessionInfo {
            device: "hw:Loopback,0,0".to_string(),
            period: 16,
            buffer: 32,
            duration_seconds: None,
        };
        let mut output = Vec::new();
        let reason = run_loop(&engine, &session, None, || {}, &mut output).expect("loop");
        assert_eq!(reason, HeadlessStop::EngineFatal);
        let text = String::from_utf8(output).expect("utf8");
        assert!(
            text.contains("headless: the card runs at 36352 Hz instead of 48000 Hz at period 16\n"),
            "{text}"
        );
    }

    #[test]
    fn the_loop_waits_without_stopping_and_prints_the_waiting_line() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Waiting);
        engine.telemetry.waiting_for.write(b"hw:CARD=U192k,DEV=0");
        let session = SessionInfo {
            device: "hw:Loopback,0,0".to_string(),
            period: 128,
            buffer: 256,
            duration_seconds: Some(1),
        };
        let mut output = Vec::new();
        let reason = run_loop(&engine, &session, Some(Duration::ZERO), || {}, &mut output)
            .expect("run the loop");
        assert_eq!(reason, HeadlessStop::Duration);
        let text = String::from_utf8(output).expect("utf8");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert_eq!(
            lines[0],
            "headless: device disconnected, waiting for hw:CARD=U192k,DEV=0"
        );
        assert!(lines[1].starts_with("headless: "), "{text}");
    }
}
