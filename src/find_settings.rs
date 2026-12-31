//! Finding the smallest audio period the card keeps.

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use neural_amp_modeler_rs::common::params::AdaptiveComputeMode;

use crate::audio::cab::{build_cab_convolver, CabCommand};
use crate::audio::gate::GateKind;
use crate::audio::rate_check::RateMonitor;
use crate::cli::Config;
use crate::cli::DEFAULT_RATE;
use crate::headless::wait_for_signal;
use crate::ipc::AudioCommand;
use crate::settings::Settings;
use crate::shared::{lock, Controls, EngineConfig, EngineShared, UiQueues};
use crate::telemetry::{EngineState, ModelState, Telemetry};

/// Periods tried, safest first, in frames.
pub const PERIODS: [u32; 5] = [256, 128, 64, 32, 16];
/// Length of a short search trial, in seconds.
pub const TRIAL_SECONDS: u64 = 30;
/// Length of the confirmation trial, in seconds.
pub const CONFIRM_SECONDS: u64 = 180;
/// A block that uses at least this share of its budget fails the trial.
pub const BUDGET_LIMIT_PERCENT: f32 = 70.0;
/// Allowed relative error between the requested and measured rate.
pub const RATE_TOLERANCE: f64 = 0.01;

/// Slice of the search loops: it bounds the wait for a signal, like headless.
const SEARCH_SLICE: Duration = Duration::from_millis(16);
/// How long to wait for the engine to open its streams for a trial.
const SESSION_START_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for the model and its quality to settle before searching.
const READY_TIMEOUT: Duration = Duration::from_secs(120);

/// The two processing scenarios, from the lightest to the heaviest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scenario {
    ModelOnly,
    ModelAndIr,
}

impl Scenario {
    pub fn label(self) -> &'static str {
        match self {
            Self::ModelOnly => "Model only:",
            Self::ModelAndIr => "Model and IR:",
        }
    }
}

/// One measured trial.
#[derive(Clone, Debug, PartialEq)]
pub struct TrialResult {
    pub capture_xruns: u64,
    pub playback_xruns: u64,
    pub playback_timeouts: u64,
    pub discarded_frames: u64,
    pub late_cycles: u64,
    pub measured_rate_hz: u32,
    pub worst_block_percent: f32,
    pub estimated_latency_us: u32,
    pub session_failure: Option<Failure>,
}

/// The first reason a trial fails, in report order.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    SessionStopped(String),
    ConfigurationRefused { period: u32, periods: u32 },
    Xruns(u64),
    Rate(u32),
    WorstBlock(f32),
    LateCycles(u64),
    PlaybackTimeouts(u64),
    DroppedFrames(u64),
}

impl TrialResult {
    pub fn failure(&self, requested_rate_hz: u32) -> Option<Failure> {
        if let Some(failure) = &self.session_failure {
            return Some(failure.clone());
        }
        // The session reasons come before every measured reason.
        let xruns = self.capture_xruns.saturating_add(self.playback_xruns);
        if xruns > 0 {
            return Some(Failure::Xruns(xruns));
        }
        let requested = f64::from(requested_rate_hz);
        let measured = f64::from(self.measured_rate_hz);
        if requested <= 0.0 || (measured - requested).abs() > requested * RATE_TOLERANCE {
            return Some(Failure::Rate(self.measured_rate_hz));
        }
        if self.worst_block_percent >= BUDGET_LIMIT_PERCENT {
            return Some(Failure::WorstBlock(self.worst_block_percent));
        }
        if self.late_cycles > 0 {
            return Some(Failure::LateCycles(self.late_cycles));
        }
        if self.playback_timeouts > 0 {
            return Some(Failure::PlaybackTimeouts(self.playback_timeouts));
        }
        if self.discarded_frames > 0 {
            return Some(Failure::DroppedFrames(self.discarded_frames));
        }
        None
    }
}

/// One config the orchestrator asks the caller to try.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attempt {
    pub scenario: Scenario,
    pub period: u32,
    pub periods: u32,
    pub confirmation: bool,
}

/// What an injected attempt returns.
#[derive(Clone, Debug, PartialEq)]
pub enum AttemptResult {
    Measured(TrialResult),
    Interrupted,
    EngineStopped {
        result: TrialResult,
        message: String,
    },
    SessionNotStarted(String),
}

/// What a scenario concludes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScenarioOutcome {
    Stable { period: u32, periods: u32 },
    NothingHolds,
}

/// A scenario's result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ScenarioReport {
    pub scenario: Scenario,
    pub outcome: ScenarioOutcome,
}

/// The whole search result.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchReport {
    pub scenarios: Vec<ScenarioReport>,
    pub interrupted: bool,
    pub error: Option<SearchError>,
}

/// A search that could not continue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchError {
    EngineStopped(String),
    SessionNotStarted(String),
}

/// The setting selected for the final offer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChosenSetting {
    pub scenario: Scenario,
    pub period: u32,
    pub periods: u32,
}

impl SearchReport {
    pub fn chosen(&self) -> Option<ChosenSetting> {
        if self.interrupted || self.error.is_some() {
            return None;
        }
        // Model and IR is the more demanding scenario when it exists and
        // succeeded; otherwise the model-only result is the one to offer.
        let mut model_only = None;
        let mut saw_ir_scenario = false;
        for report in &self.scenarios {
            if report.scenario == Scenario::ModelAndIr {
                saw_ir_scenario = true;
            }
            let ScenarioOutcome::Stable { period, periods } = report.outcome else {
                continue;
            };
            let chosen = ChosenSetting {
                scenario: report.scenario,
                period,
                periods,
            };
            match report.scenario {
                Scenario::ModelAndIr => return Some(chosen),
                Scenario::ModelOnly => model_only = Some(chosen),
            }
        }
        if saw_ir_scenario {
            None
        } else {
            model_only
        }
    }

    fn ir_nothing_holds(&self) -> bool {
        self.scenarios.iter().any(|report| {
            report.scenario == Scenario::ModelAndIr
                && report.outcome == ScenarioOutcome::NothingHolds
        })
    }
}

/// What the live search reports while it runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Scenario(Scenario),
    Attempt {
        attempt: Attempt,
        result: TrialResult,
    },
    Outcome {
        scenario: Scenario,
        outcome: ScenarioOutcome,
        estimated_latency_us: u32,
    },
}

/// Confirmation candidates in order: each success, then the same period at
/// three periods after a two-period failure unless that already failed in
/// the descent.
fn confirmation_candidates(successes: &[(u32, u32)], failed_three: &[u32]) -> Vec<(u32, u32)> {
    let mut candidates = Vec::new();
    for &(period, periods) in successes.iter().rev() {
        candidates.push((period, periods));
        if periods == 2 && !failed_three.contains(&period) {
            candidates.push((period, 3));
        }
    }
    candidates
}

/// The pure orchestration: descent, confirmations and fallback.
pub fn search<F, O>(scenarios: &[Scenario], attempt: F, observe: O) -> SearchReport
where
    F: FnMut(Attempt) -> AttemptResult,
    O: FnMut(Event),
{
    let mut attempt = attempt;
    let mut observe = observe;
    let mut reports = Vec::new();
    for &scenario in scenarios {
        observe(Event::Scenario(scenario));
        // Successful short trials, largest period first.  The last one is the
        // smallest period that held, and walking backwards from it is the
        // confirmation fallback.
        let mut successes: Vec<(u32, u32)> = Vec::new();
        let mut failed_three: Vec<u32> = Vec::new();
        let mut interrupted = false;
        for &period in &PERIODS {
            let mut chosen = None;
            for &periods in &[2u32, 3u32] {
                let candidate = Attempt {
                    scenario,
                    period,
                    periods,
                    confirmation: false,
                };
                match attempt(candidate) {
                    AttemptResult::Interrupted => {
                        interrupted = true;
                        break;
                    }
                    AttemptResult::EngineStopped { result, message } => {
                        observe(Event::Attempt {
                            attempt: candidate,
                            result,
                        });
                        return SearchReport {
                            scenarios: reports,
                            interrupted: false,
                            error: Some(SearchError::EngineStopped(message)),
                        };
                    }
                    AttemptResult::SessionNotStarted(message) => {
                        return SearchReport {
                            scenarios: reports,
                            interrupted: false,
                            error: Some(SearchError::SessionNotStarted(message)),
                        };
                    }
                    AttemptResult::Measured(result) => {
                        let failed = result.failure(DEFAULT_RATE).is_some();
                        observe(Event::Attempt {
                            attempt: candidate,
                            result,
                        });
                        if !failed {
                            chosen = Some((period, periods));
                            break;
                        }
                        // Equivalent mutant: marking two-period failures too changes no candidate, because a failure at three periods ends the descent and a success at three is never confirmed again at three.
                        if periods == 3 {
                            failed_three.push(period);
                        }
                    }
                }
            }
            if interrupted {
                break;
            }
            match chosen {
                Some(config) => successes.push(config),
                None => break,
            }
        }
        if interrupted {
            return SearchReport {
                scenarios: reports,
                interrupted: true,
                error: None,
            };
        }
        let mut outcome = ScenarioOutcome::NothingHolds;
        let mut estimated_latency_us = 0;
        let candidates = confirmation_candidates(&successes, &failed_three);
        for &(period, periods) in &candidates {
            let candidate = Attempt {
                scenario,
                period,
                periods,
                confirmation: true,
            };
            match attempt(candidate) {
                AttemptResult::Interrupted => {
                    return SearchReport {
                        scenarios: reports,
                        interrupted: true,
                        error: None,
                    };
                }
                AttemptResult::EngineStopped { result, message } => {
                    observe(Event::Attempt {
                        attempt: candidate,
                        result,
                    });
                    return SearchReport {
                        scenarios: reports,
                        interrupted: false,
                        error: Some(SearchError::EngineStopped(message)),
                    };
                }
                AttemptResult::SessionNotStarted(message) => {
                    return SearchReport {
                        scenarios: reports,
                        interrupted: false,
                        error: Some(SearchError::SessionNotStarted(message)),
                    };
                }
                AttemptResult::Measured(result) => {
                    let failed = result.failure(DEFAULT_RATE).is_some();
                    let latency = result.estimated_latency_us;
                    observe(Event::Attempt {
                        attempt: candidate,
                        result,
                    });
                    if !failed {
                        outcome = ScenarioOutcome::Stable { period, periods };
                        estimated_latency_us = latency;
                        break;
                    }
                }
            }
        }
        observe(Event::Outcome {
            scenario,
            outcome,
            estimated_latency_us,
        });
        reports.push(ScenarioReport { scenario, outcome });
    }
    SearchReport {
        scenarios: reports,
        interrupted: false,
        error: None,
    }
}

/// The first line: the card, the model and the active IR.
pub fn head_line(device: &str, model: Option<&Path>, ir: Option<&Path>) -> String {
    format!(
        "find-settings: {device}, model {}, IR {}",
        file_name(model),
        file_name(ir)
    )
}

fn file_name(path: Option<&Path>) -> String {
    path.and_then(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "none".to_string())
}

pub const INSTRUCTION: &str =
    "This takes 5 to 15 minutes, twice as long with an IR. The card plays silence. Keep the machine idle: other programs cause xruns. Ctrl-C stops without saving.";

pub const NOTHING_TO_SAVE_WITH_IR: &str = "Nothing to save: no setting holds with your IR.";

const NO_MODEL_MESSAGE: &str =
    "find-settings: no model to test: give --model or put one in the model folders";

fn nothing_to_save_line(report: &SearchReport) -> Option<&'static str> {
    (!report.interrupted && report.error.is_none() && report.ir_nothing_holds())
        .then_some(NOTHING_TO_SAVE_WITH_IR)
}

fn check_model(initial_model: Option<&Path>) -> std::result::Result<(), String> {
    if initial_model.is_some() {
        Ok(())
    } else {
        Err(NO_MODEL_MESSAGE.to_string())
    }
}

pub fn failure_reason(failure: Failure) -> String {
    match failure {
        Failure::SessionStopped(detail) => format!("the session stopped ({detail})"),
        Failure::ConfigurationRefused { period, periods } => {
            format!("the card refused {period} x {periods}")
        }
        Failure::Xruns(count) => format!("{count} xruns"),
        Failure::Rate(hz) => format!("the card runs at {hz} Hz"),
        Failure::WorstBlock(percent) => {
            format!("worst block {percent:.0}% of the budget")
        }
        Failure::LateCycles(count) => format!("{count} late cycles"),
        Failure::PlaybackTimeouts(count) => format!("{count} playback timeouts"),
        Failure::DroppedFrames(count) => format!("{count} dropped frames"),
    }
}

pub fn trial_line(period: u32, periods: u32, result: TrialResult) -> String {
    match result.failure(DEFAULT_RATE) {
        Some(failure) => format!("  {period} x {periods}  fails: {}", failure_reason(failure)),
        None => format!(
            "  {period} x {periods}  ok, worst block {:.0}% of the budget, {} Hz",
            result.worst_block_percent, result.measured_rate_hz
        ),
    }
}

pub fn confirmation_line(period: u32, periods: u32, result: TrialResult) -> String {
    match result.failure(DEFAULT_RATE) {
        Some(failure) => format!(
            "  confirming {period} x {periods} for 3 minutes: fails ({})",
            failure_reason(failure)
        ),
        None => format!("  confirming {period} x {periods} for 3 minutes: ok"),
    }
}

pub fn outcome_line(outcome: ScenarioOutcome, estimated_latency_us: u32) -> String {
    match outcome {
        ScenarioOutcome::Stable { period, periods } => {
            let latency_ms = estimated_latency_us as f32 / 1000.0;
            format!(
                "  Smallest stable setting: period {period}, {periods} periods, {latency_ms:.1} ms estimated latency."
            )
        }
        ScenarioOutcome::NothingHolds => {
            "  Nothing holds, not even period 256: see the System page.".to_string()
        }
    }
}

/// Writes one search event as its report line.
fn write_event<W: Write>(output: &mut W, event: Event) {
    let line = match event {
        Event::Scenario(scenario) => scenario.label().to_string(),
        Event::Attempt { attempt, result } if attempt.confirmation => {
            confirmation_line(attempt.period, attempt.periods, result)
        }
        Event::Attempt { attempt, result } => trial_line(attempt.period, attempt.periods, result),
        Event::Outcome {
            outcome,
            estimated_latency_us,
            ..
        } => outcome_line(outcome, estimated_latency_us),
    };
    let _ = writeln!(output, "{line}");
    let _ = output.flush();
}

/// Asks to save the chosen setting when standard input is a terminal, reads
/// the answer and saves only the period and its period count.
pub fn finish<W, R, S>(
    report: &SearchReport,
    terminal: bool,
    mut read_answer: R,
    mut save: S,
    output: &mut W,
) -> Option<String>
where
    W: Write,
    R: FnMut() -> Option<String>,
    S: FnMut(u32, u32) -> std::result::Result<(), String>,
{
    if !terminal {
        return None;
    }
    let chosen = report.chosen()?;
    let _ = write!(
        output,
        "Save period {} x {} to your settings? [y/N] ",
        chosen.period, chosen.periods
    );
    let _ = output.flush();
    let answer = read_answer().unwrap_or_default();
    let answer = answer.trim();
    if answer == "y" || answer == "Y" {
        match save(chosen.period, chosen.periods) {
            Ok(()) => {
                let _ = writeln!(output, "Saved.");
                None
            }
            Err(message) => {
                let _ = writeln!(output, "Not saved.");
                Some(message)
            }
        }
    } else {
        let _ = writeln!(output, "Not saved.");
        None
    }
}

fn finish_with_signals<W, R, S, P, U>(
    report: &SearchReport,
    terminal: bool,
    mut signal_pending: P,
    mut unblock: U,
    read_answer: R,
    save: S,
    output: &mut W,
) -> Option<String>
where
    W: Write,
    R: FnMut() -> Option<String>,
    S: FnMut(u32, u32) -> std::result::Result<(), String>,
    P: FnMut() -> bool,
    U: FnMut(),
{
    if !terminal {
        return None;
    }
    report.chosen()?;
    if signal_pending() {
        let _ = writeln!(output, "Not saved.");
        return None;
    }
    unblock();
    finish(report, terminal, read_answer, save, output)
}

fn ask_and_save<W, R, S, P, U>(
    report: &SearchReport,
    terminal: bool,
    signal_pending: P,
    unblock: U,
    read_answer: R,
    save: S,
    output: &mut W,
) -> std::result::Result<(), String>
where
    W: Write,
    R: FnMut() -> Option<String>,
    S: FnMut(u32, u32) -> std::result::Result<(), String>,
    P: FnMut() -> bool,
    U: FnMut(),
{
    match finish_with_signals(
        report,
        terminal,
        signal_pending,
        unblock,
        read_answer,
        save,
        output,
    ) {
        Some(message) => Err(message),
        None => Ok(()),
    }
}

fn unblock_signals() -> std::io::Result<()> {
    let mut set = std::mem::MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: set is a valid, writable local sigset_t that sigemptyset initializes.
    if unsafe { libc::sigemptyset(set.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: signal is a valid signal number and set was initialized by sigemptyset.
        if unsafe { libc::sigaddset(set.as_mut_ptr(), signal) } != 0 {
            return Err(std::io::Error::last_os_error());
        }
    }
    // SAFETY: set is a valid signal set built by sigemptyset and sigaddset,
    // and null oldset asks not to read the previous mask.
    let result =
        unsafe { libc::pthread_sigmask(libc::SIG_UNBLOCK, set.as_ptr(), std::ptr::null_mut()) };
    if result != 0 {
        return Err(std::io::Error::from_raw_os_error(result));
    }
    Ok(())
}

/// Writes the chosen period and period count into the saved settings, leaving
/// every other field as it was on disk.
pub fn save_period_and_periods(
    root: Option<&Path>,
    period: u32,
    periods: u32,
) -> std::result::Result<(), String> {
    let mut settings = Settings::load(root)?.unwrap_or_default();
    settings.period = period;
    settings.buffer = period.saturating_mul(periods);
    settings.save(root)
}

/// Puts the controls in the state the search needs before the audio thread
/// starts: no adaptive governor, no dry bypass, no cabinet for the first
/// scenario, and an exact silent output.  Nobody plays during the search, and
/// a gate that stops the amp would hide what it costs: that of the engine takes
/// its place.
pub fn prepare_controls(controls: &Controls) {
    if matches!(controls.gate_kind(), GateKind::Eco | GateKind::Classic) {
        controls.set_gate_kind(GateKind::NamRs);
    }
    controls.set_adaptive_mode(AdaptiveComputeMode::Off);
    controls.set_bypass(false);
    controls.set_cab_enabled(false);
    controls.set_output_muted();
}

/// Runs the live search on a started engine and stops it at the end.
pub fn run(
    engine: Arc<EngineShared>,
    queues: UiQueues,
    config: Config,
    initial_model: Option<PathBuf>,
    stored_settings: Settings,
    settings_root: Option<PathBuf>,
) -> std::result::Result<(), String> {
    let UiQueues {
        mut commands,
        mut cab_requests,
    } = queues;
    let active_ir = load_ir(&engine, &mut cab_requests, &config, &stored_settings);
    let scenarios = if active_ir.is_some() {
        vec![Scenario::ModelOnly, Scenario::ModelAndIr]
    } else {
        vec![Scenario::ModelOnly]
    };
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let _ = writeln!(
        output,
        "{}",
        head_line(
            &config.device,
            initial_model.as_deref(),
            active_ir.as_deref()
        )
    );
    let _ = writeln!(output, "{INSTRUCTION}");
    let _ = output.flush();
    let report = match wait_until_ready_checked(&engine, initial_model.is_some()) {
        Ok(()) => {
            if let Err(message) = check_model(initial_model.as_deref()) {
                stop(&engine, &mut commands);
                return Err(message);
            }
            let report = search(
                &scenarios,
                |request| live_attempt(&engine, &mut commands, &config, request),
                |event| write_event(&mut output, event),
            );
            if let Some(line) = nothing_to_save_line(&report) {
                let _ = writeln!(output, "{line}");
                let _ = output.flush();
            }
            report
        }
        Err(ReadyError::Interrupted) => SearchReport {
            scenarios: Vec::new(),
            interrupted: true,
            error: None,
        },
        Err(error) => {
            stop(&engine, &mut commands);
            return Err(ready_error_message(&error).expect("a ready error has a message"));
        }
    };
    if let Some(error) = &report.error {
        stop(&engine, &mut commands);
        return Err(search_error_message(error));
    }
    stop(&engine, &mut commands);
    if should_offer(&report, false) {
        ask_and_save(
            &report,
            std::io::stdin().is_terminal(),
            || wait_for_signal(Duration::ZERO),
            || {
                let _ = unblock_signals();
            },
            || {
                let mut line = String::new();
                match std::io::stdin().read_line(&mut line) {
                    Ok(_) => Some(line),
                    Err(_) => None,
                }
            },
            |period, periods| save_period_and_periods(settings_root.as_deref(), period, periods),
            &mut output,
        )?;
    }
    Ok(())
}

fn search_error_message(error: &SearchError) -> String {
    match error {
        SearchError::EngineStopped(message) => {
            format!("find-settings: the engine stopped: {message}")
        }
        SearchError::SessionNotStarted(message) => {
            format!("find-settings: the session did not start: {message}")
        }
    }
}

/// Whether the search may ask to save: it finished on its own and no stop
/// signal is waiting.
fn should_offer(report: &SearchReport, signal_pending: bool) -> bool {
    !report.interrupted && report.error.is_none() && !signal_pending
}

fn stop(engine: &EngineShared, commands: &mut crate::ipc::Producer<AudioCommand, 32>) {
    let _ = commands.push(AudioCommand::Quit);
    engine.shutdown.store(true, Ordering::Release);
}

/// Refuses an IR given on the command line that does not load, before the card
/// opens: a session that started anyway would play the bare amp.
pub fn check_command_line_ir(config: &Config) -> Result<(), String> {
    match &config.initial_ir {
        Some(path) if config.cli_overrides.ir => {
            build_cab_convolver(path, config.ir_shape, config.rate, &EngineShared::new())?;
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Installs the initial IR for the model-and-IR scenario, when it is active or
/// given on the command line.
pub fn load_ir(
    engine: &EngineShared,
    cab_requests: &mut crate::ipc::Producer<CabCommand, 2>,
    config: &Config,
    settings: &Settings,
) -> Option<PathBuf> {
    if !settings.cab_enabled && !config.cli_overrides.ir {
        return None;
    }
    let path = config.initial_ir.as_deref()?;
    match build_cab_convolver(path, config.ir_shape, config.rate, engine) {
        Ok((convolver, ir_align_samples)) => {
            if cab_requests
                .push(CabCommand::Set {
                    convolver,
                    ir_align_samples,
                })
                .is_ok()
            {
                Some(path.to_path_buf())
            } else {
                None
            }
        }
        Err(message) => {
            eprintln!("{message}");
            None
        }
    }
}

/// Waits for the engine and the loaded model, at the quality it will keep,
/// before any measurement starts.  A signal or a fatal error ends the wait.
#[cfg(test)]
fn wait_until_ready(engine: &EngineShared, expect_model: bool) -> bool {
    wait_until_ready_checked(engine, expect_model).is_ok()
}

#[cfg(test)]
fn wait_until_ready_with<W, F, R, T>(
    mut signal: W,
    mut fatal: F,
    mut readiness: R,
    mut timed_out: T,
) -> bool
where
    W: FnMut() -> bool,
    F: FnMut() -> bool,
    R: FnMut() -> Readiness,
    T: FnMut() -> bool,
{
    loop {
        if signal() || fatal() {
            return false;
        }
        match readiness() {
            Readiness::Ready => return true,
            Readiness::Failed => return false,
            Readiness::Waiting => {}
        }
        if timed_out() {
            return false;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Readiness {
    Ready,
    Failed,
    Waiting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ReadyError {
    Interrupted,
    ModelDidNotLoad(String),
    ModelTimeout,
    SessionNotStarted(String),
}

fn ready_error_message(error: &ReadyError) -> Option<String> {
    match error {
        ReadyError::Interrupted => None,
        ReadyError::ModelDidNotLoad(message) => {
            Some(format!("find-settings: the model did not load: {message}"))
        }
        ReadyError::ModelTimeout => {
            Some("find-settings: the model took too long to load".to_string())
        }
        ReadyError::SessionNotStarted(message) => Some(format!(
            "find-settings: the session did not start: {message}"
        )),
    }
}

fn wait_until_ready_status<W, F, R, M, E, T>(
    mut signal: W,
    mut fatal: F,
    mut readiness: R,
    mut model_message: M,
    mut engine_running: E,
    mut timed_out: T,
) -> std::result::Result<(), ReadyError>
where
    W: FnMut() -> bool,
    F: FnMut() -> Option<String>,
    R: FnMut() -> Readiness,
    M: FnMut() -> String,
    E: FnMut() -> bool,
    T: FnMut() -> bool,
{
    loop {
        if signal() {
            return Err(ReadyError::Interrupted);
        }
        if let Some(message) = fatal() {
            return Err(ReadyError::SessionNotStarted(message));
        }
        match readiness() {
            Readiness::Ready => return Ok(()),
            Readiness::Failed => return Err(ReadyError::ModelDidNotLoad(model_message())),
            Readiness::Waiting => {}
        }
        if timed_out() {
            return Err(if engine_running() {
                ReadyError::ModelTimeout
            } else {
                ReadyError::SessionNotStarted("no answer".to_string())
            });
        }
    }
}

/// Waits for the engine and the loaded model, at the quality it will keep,
/// before any measurement starts.  A signal, a fatal error, a model failure or
/// a timeout ends the wait with its own reason.
fn wait_until_ready_checked(
    engine: &EngineShared,
    expect_model: bool,
) -> std::result::Result<(), ReadyError> {
    let started = Instant::now();
    wait_until_ready_status(
        || wait_for_signal(SEARCH_SLICE),
        || engine.fatal(),
        || readiness(&engine.telemetry, expect_model),
        || engine.telemetry.model_message.read(),
        || engine.telemetry.engine_state() == EngineState::Running,
        || wait_timed_out(started.elapsed(), ready_timeout()),
    )
}

fn readiness(telemetry: &Telemetry, expect_model: bool) -> Readiness {
    if telemetry.engine_state() != EngineState::Running {
        return Readiness::Waiting;
    }
    if !expect_model {
        return Readiness::Ready;
    }
    match telemetry.model_state() {
        ModelState::Failed => Readiness::Failed,
        ModelState::Active
            if !telemetry.quality_supported.load(Ordering::Relaxed)
                || telemetry.applied_quality.load(Ordering::Relaxed)
                    == telemetry.effective_quality.load(Ordering::Relaxed) =>
        {
            Readiness::Ready
        }
        _ => Readiness::Waiting,
    }
}

fn wait_timed_out(elapsed: Duration, timeout: Duration) -> bool {
    elapsed >= timeout
}

struct SessionWatch {
    running_since_ns: u64,
    reconnects: u64,
    other_state: Option<EngineState>,
    restarted: bool,
}

impl SessionWatch {
    fn start(engine: &EngineShared) -> Self {
        let telemetry = &engine.telemetry;
        let state = telemetry.engine_state();
        Self {
            running_since_ns: telemetry.running_since_ns.load(Ordering::Acquire),
            reconnects: telemetry.reconnects.load(Ordering::Relaxed),
            other_state: (state != EngineState::Running).then_some(state),
            restarted: false,
        }
    }

    fn observe(&mut self, engine: &EngineShared) {
        let telemetry = &engine.telemetry;
        let state = telemetry.engine_state();
        if state != EngineState::Running && self.other_state.is_none() {
            self.other_state = Some(state);
        }
        let start = telemetry.running_since_ns.load(Ordering::Acquire);
        if state == EngineState::Running && start != 0 && start != self.running_since_ns {
            self.restarted = true;
        }
    }

    fn failure(&self, engine: &EngineShared, request: Attempt) -> Option<Failure> {
        let telemetry = &engine.telemetry;
        if let Some(message) = engine.fatal() {
            return Some(Failure::SessionStopped(message));
        }
        if let Some(state) = self.other_state {
            return Some(Failure::SessionStopped(state_label(state).to_string()));
        }
        let final_state = telemetry.engine_state();
        if final_state != EngineState::Running {
            return Some(Failure::SessionStopped(
                state_label(final_state).to_string(),
            ));
        }
        if self.restarted {
            return Some(Failure::SessionStopped("restarted".to_string()));
        }
        if telemetry.reconnects.load(Ordering::Relaxed) > self.reconnects {
            return Some(Failure::SessionStopped("card unplugged".to_string()));
        }
        if configuration_refused(
            telemetry.period_frames.load(Ordering::Relaxed),
            telemetry.buffer_frames.load(Ordering::Relaxed),
            request,
        ) {
            return Some(Failure::ConfigurationRefused {
                period: request.period,
                periods: request.periods,
            });
        }
        None
    }

    fn stopped_message(&self, engine: &EngineShared) -> Option<String> {
        if let Some(message) = engine.fatal() {
            return Some(message);
        }
        let state = self
            .other_state
            .unwrap_or_else(|| engine.telemetry.engine_state());
        if matches!(state, EngineState::Error | EngineState::Stopped) {
            return Some(state_label(state).to_string());
        }
        let final_state = engine.telemetry.engine_state();
        if matches!(final_state, EngineState::Error | EngineState::Stopped) {
            return Some(state_label(final_state).to_string());
        }
        None
    }
}

fn state_label(state: EngineState) -> &'static str {
    match state {
        EngineState::Starting => "Starting",
        EngineState::Running => "Running",
        EngineState::Recovering => "Recovering",
        EngineState::Stopped => "Stopped",
        EngineState::Error => "Error",
        EngineState::Waiting => "Waiting",
    }
}

fn failed_trial(failure: Failure) -> TrialResult {
    TrialResult {
        capture_xruns: 0,
        playback_xruns: 0,
        playback_timeouts: 0,
        discarded_frames: 0,
        late_cycles: 0,
        measured_rate_hz: 0,
        worst_block_percent: 0.0,
        estimated_latency_us: 0,
        session_failure: Some(failure),
    }
}

/// One live trial: reconfigure, wait for the new session, then measure.
fn live_attempt(
    engine: &Arc<EngineShared>,
    commands: &mut crate::ipc::Producer<AudioCommand, 32>,
    config: &Config,
    request: Attempt,
) -> AttemptResult {
    engine
        .controls
        .set_cab_enabled(scenario_uses_cab(request.scenario));
    let previous_start = engine.telemetry.running_since_ns.load(Ordering::Acquire);
    let reconnects_before = engine.telemetry.reconnects.load(Ordering::Relaxed);
    let next = EngineConfig {
        device: config.device.clone(),
        period: request.period,
        buffer: request.period.saturating_mul(request.periods),
        rate: config.rate,
        input_channel: config.input_channel,
        rt_priority: config.rt_priority,
        no_rt: config.no_rt,
        rt_hardening: config.rt_hardening,
        cpu_sleep: config.cpu_sleep,
        transfer: config.transfer,
        rt_cpu: config.rt_cpu,
        initial_model: None,
    };
    *lock(&engine.pending_config) = Some(next);
    if commands.push(AudioCommand::Reconfigure).is_err() {
        *lock(&engine.pending_config) = None;
        return AttemptResult::Interrupted;
    }
    match wait_for_new_session(engine, previous_start) {
        SessionStart::Started => {}
        SessionStart::Interrupted => return AttemptResult::Interrupted,
        SessionStart::Failed => {
            if let Some(message) = engine.fatal() {
                return AttemptResult::EngineStopped {
                    result: failed_trial(Failure::SessionStopped(message.clone())),
                    message,
                };
            }
            return AttemptResult::SessionNotStarted("no answer".to_string());
        }
    }
    let mut watch = SessionWatch::start(engine);
    watch.reconnects = reconnects_before;
    if let Some(failure) = watch.failure(engine, request) {
        // The engine refused the configuration and fell back to the previous
        // session; there is no measurement to take for this period.
        let result = failed_trial(failure);
        if let Some(message) = watch.stopped_message(engine) {
            return AttemptResult::EngineStopped { result, message };
        }
        return AttemptResult::Measured(result);
    }
    let before = EventCounts::read(&engine.telemetry);
    let duration = trial_duration(request.confirmation);
    let started = Instant::now();
    let mut monitor = RateMonitor::new();
    loop {
        let now = Instant::now();
        monitor.observe(&engine.telemetry, now);
        watch.observe(engine);
        if let Some(failure) = watch.failure(engine, request) {
            let result = failed_trial(failure);
            if let Some(message) = watch.stopped_message(engine) {
                return AttemptResult::EngineStopped { result, message };
            }
            return AttemptResult::Measured(result);
        }
        if trial_finished(now.duration_since(started), duration) {
            break;
        }
        if wait_for_signal(SEARCH_SLICE) {
            return AttemptResult::Interrupted;
        }
    }
    monitor.observe(&engine.telemetry, Instant::now());
    watch.observe(engine);
    let after = EventCounts::read(&engine.telemetry);
    let telemetry = &engine.telemetry;
    let rate = nonzero_or(telemetry.sample_rate.load(Ordering::Relaxed), config.rate);
    let period = nonzero_or(
        telemetry.period_frames.load(Ordering::Relaxed),
        request.period,
    );
    let budget_ns = block_budget_ns(period, rate);
    let max_ns = telemetry.process_max_ns.load(Ordering::Relaxed);
    let worst_block_percent = worst_block_percent(max_ns, budget_ns);
    let result = TrialResult {
        capture_xruns: after.capture_xruns.saturating_sub(before.capture_xruns),
        playback_xruns: after.playback_xruns.saturating_sub(before.playback_xruns),
        playback_timeouts: after
            .playback_timeouts
            .saturating_sub(before.playback_timeouts),
        discarded_frames: after
            .discarded_frames
            .saturating_sub(before.discarded_frames),
        late_cycles: after.late_cycles.saturating_sub(before.late_cycles),
        measured_rate_hz: telemetry.measured_rate_hz.load(Ordering::Relaxed),
        worst_block_percent,
        estimated_latency_us: telemetry.estimated_latency_us.load(Ordering::Relaxed),
        session_failure: watch.failure(engine, request),
    };
    if let Some(message) = watch.stopped_message(engine) {
        return AttemptResult::EngineStopped { result, message };
    }
    AttemptResult::Measured(result)
}

fn scenario_uses_cab(scenario: Scenario) -> bool {
    scenario == Scenario::ModelAndIr
}

fn configuration_refused(actual_period: u32, actual_buffer: u32, request: Attempt) -> bool {
    actual_period != request.period
        || actual_buffer != request.period.saturating_mul(request.periods)
}

/// The ready timeout, with a test override so the timeout paths need no wait.
static READY_TIMEOUT_OVERRIDE_NS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(u64::MAX);

fn ready_timeout() -> Duration {
    let override_ns = READY_TIMEOUT_OVERRIDE_NS.load(Ordering::Relaxed);
    if override_ns == u64::MAX {
        READY_TIMEOUT
    } else {
        Duration::from_nanos(override_ns)
    }
}

fn trial_duration(confirmation: bool) -> Duration {
    Duration::from_secs(if confirmation {
        CONFIRM_SECONDS
    } else {
        TRIAL_SECONDS
    })
}

fn trial_finished(elapsed: Duration, duration: Duration) -> bool {
    elapsed >= duration
}

fn nonzero_or(value: u32, fallback: u32) -> u32 {
    if value == 0 {
        fallback
    } else {
        value
    }
}

fn block_budget_ns(period: u32, rate: u32) -> f64 {
    f64::from(period) * 1.0e9 / f64::from(rate.max(1))
}

fn worst_block_percent(max_ns: u64, budget_ns: f64) -> f32 {
    if budget_ns > 0.0 {
        (max_ns as f64 / budget_ns * 100.0) as f32
    } else {
        0.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionStart {
    Started,
    Interrupted,
    Failed,
}

fn wait_for_new_session(engine: &EngineShared, previous_start: u64) -> SessionStart {
    let started = Instant::now();
    wait_for_new_session_with(
        || wait_for_signal(SEARCH_SLICE),
        || engine.fatal().is_some(),
        || {
            let telemetry = &engine.telemetry;
            session_restarted(
                telemetry.engine_state(),
                telemetry.running_since_ns.load(Ordering::Acquire),
                previous_start,
            )
        },
        || wait_timed_out(started.elapsed(), SESSION_START_TIMEOUT),
    )
}

fn wait_for_new_session_with<W, F, R, T>(
    mut signal: W,
    mut fatal: F,
    mut restarted: R,
    mut timed_out: T,
) -> SessionStart
where
    W: FnMut() -> bool,
    F: FnMut() -> bool,
    R: FnMut() -> bool,
    T: FnMut() -> bool,
{
    loop {
        if signal() {
            return SessionStart::Interrupted;
        }
        if fatal() {
            return SessionStart::Failed;
        }
        if restarted() {
            return SessionStart::Started;
        }
        if timed_out() {
            return SessionStart::Failed;
        }
    }
}

fn session_restarted(state: EngineState, start: u64, previous_start: u64) -> bool {
    state == EngineState::Running && start != 0 && start != previous_start
}

#[derive(Clone, Copy, Default)]
struct EventCounts {
    capture_xruns: u64,
    playback_xruns: u64,
    playback_timeouts: u64,
    discarded_frames: u64,
    late_cycles: u64,
}

impl EventCounts {
    fn read(telemetry: &Telemetry) -> Self {
        Self {
            capture_xruns: telemetry.capture_xruns.load(Ordering::Relaxed),
            playback_xruns: telemetry.playback_xruns.load(Ordering::Relaxed),
            playback_timeouts: telemetry.playback_timeouts.load(Ordering::Relaxed),
            discarded_frames: telemetry.discarded_frames.load(Ordering::Relaxed),
            late_cycles: telemetry.late_cycles.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shared::split_queues;

    fn passing() -> TrialResult {
        TrialResult {
            capture_xruns: 0,
            playback_xruns: 0,
            playback_timeouts: 0,
            discarded_frames: 0,
            late_cycles: 0,
            measured_rate_hz: DEFAULT_RATE,
            worst_block_percent: 10.0,
            estimated_latency_us: 0,
            session_failure: None,
        }
    }

    fn session_attempt(period: u32, periods: u32, confirmation: bool) -> Attempt {
        Attempt {
            scenario: Scenario::ModelOnly,
            period,
            periods,
            confirmation,
        }
    }

    fn running_engine() -> (EngineShared, SessionWatch) {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Running);
        engine
            .telemetry
            .running_since_ns
            .store(10, Ordering::Release);
        let watch = SessionWatch::start(&engine);
        (engine, watch)
    }

    fn assert_no_ok_or_saved(failure: Failure) {
        let result = TrialResult {
            session_failure: Some(failure),
            ..passing()
        };
        let mut output = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |_| AttemptResult::Measured(result.clone()),
            |event| write_event(&mut output, event),
        );
        assert_eq!(report.chosen(), None);
        let text = String::from_utf8(output).expect("utf8");
        assert!(!text.contains(" ok"), "{text}");
        assert!(!text.contains("Saved."), "{text}");

        let mut saved = 0;
        let mut output = Vec::new();
        let error = finish(
            &report,
            true,
            || Some("y\n".to_string()),
            |_, _| {
                saved += 1;
                Ok(())
            },
            &mut output,
        );
        assert!(error.is_none());
        assert_eq!(saved, 0);
        let text = String::from_utf8(output).expect("utf8");
        assert!(!text.contains("Saved."), "{text}");
    }

    #[test]
    fn a_dead_engine_fails_the_confirmation_with_its_message() {
        let (engine, mut watch) = running_engine();
        engine.set_fatal("device gone");
        engine.telemetry.set_engine_state(EngineState::Error);
        watch.observe(&engine);
        let request = session_attempt(64, 2, true);
        let failure = watch.failure(&engine, request).expect("dead engine");
        assert_eq!(failure, Failure::SessionStopped("device gone".to_string()));
        assert_eq!(
            failure_reason(failure.clone()),
            "the session stopped (device gone)"
        );
        assert_no_ok_or_saved(failure);
    }

    #[test]
    fn a_session_that_leaves_running_fails_the_trial() {
        let (engine, mut watch) = running_engine();
        engine.telemetry.set_engine_state(EngineState::Waiting);
        watch.observe(&engine);
        let request = session_attempt(64, 2, false);
        let failure = watch.failure(&engine, request).expect("waiting session");
        assert_eq!(failure, Failure::SessionStopped("Waiting".to_string()));
        assert_eq!(
            failure_reason(failure.clone()),
            "the session stopped (Waiting)"
        );
        assert_no_ok_or_saved(failure);
    }

    #[test]
    fn a_reconnect_fails_the_trial_as_a_card_unplugged() {
        let (engine, mut watch) = running_engine();
        engine.telemetry.reconnects.store(1, Ordering::Relaxed);
        watch.observe(&engine);
        let request = session_attempt(64, 2, false);
        let failure = watch.failure(&engine, request).expect("reconnect");
        assert_eq!(
            failure,
            Failure::SessionStopped("card unplugged".to_string())
        );
        assert_eq!(
            failure_reason(failure.clone()),
            "the session stopped (card unplugged)"
        );
        assert_no_ok_or_saved(failure);
    }

    #[test]
    fn a_card_that_changes_the_buffer_refuses_the_configuration_at_the_same_period() {
        let (engine, mut watch) = running_engine();
        engine.telemetry.period_frames.store(64, Ordering::Relaxed);
        engine.telemetry.buffer_frames.store(256, Ordering::Relaxed);
        watch.observe(&engine);
        let request = session_attempt(64, 2, false);
        let failure = watch.failure(&engine, request).expect("refused buffer");
        assert_eq!(
            failure,
            Failure::ConfigurationRefused {
                period: 64,
                periods: 2
            }
        );
        assert_eq!(failure_reason(failure.clone()), "the card refused 64 x 2");
        assert_no_ok_or_saved(failure);

        engine.telemetry.buffer_frames.store(128, Ordering::Relaxed);
        assert_eq!(watch.failure(&engine, request), None);
    }

    #[test]
    fn session_failures_come_before_the_measured_reasons() {
        let result = TrialResult {
            capture_xruns: 5,
            session_failure: Some(Failure::SessionStopped("Waiting".to_string())),
            ..passing()
        };
        assert_eq!(
            result.failure(DEFAULT_RATE),
            Some(Failure::SessionStopped("Waiting".to_string()))
        );
        let mut attempts = 0;
        let report = search(
            &[Scenario::ModelOnly, Scenario::ModelAndIr],
            |_| {
                attempts += 1;
                AttemptResult::EngineStopped {
                    result: result.clone(),
                    message: "device gone".to_string(),
                }
            },
            |_| {},
        );
        assert_eq!(attempts, 1);
        assert_eq!(report.chosen(), None);
        assert_eq!(
            report.error,
            Some(SearchError::EngineStopped("device gone".to_string()))
        );
        assert!(!should_offer(&report, false));
        assert_eq!(
            search_error_message(&SearchError::EngineStopped("device gone".to_string())),
            "find-settings: the engine stopped: device gone"
        );
        assert_eq!(
            search_error_message(&SearchError::SessionNotStarted("no answer".to_string())),
            "find-settings: the session did not start: no answer"
        );
    }

    #[test]
    fn a_restart_fails_the_trial_as_restarted() {
        let (engine, mut watch) = running_engine();
        engine
            .telemetry
            .running_since_ns
            .store(20, Ordering::Release);
        engine.telemetry.period_frames.store(64, Ordering::Relaxed);
        engine.telemetry.buffer_frames.store(128, Ordering::Relaxed);
        watch.observe(&engine);
        let failure = watch
            .failure(&engine, session_attempt(64, 2, false))
            .expect("restarted session");
        assert_eq!(failure, Failure::SessionStopped("restarted".to_string()));
    }

    #[test]
    fn a_state_passed_through_still_fails_after_returning_to_running() {
        let (engine, mut watch) = running_engine();
        engine.telemetry.set_engine_state(EngineState::Waiting);
        watch.observe(&engine);
        engine.telemetry.set_engine_state(EngineState::Running);
        watch.observe(&engine);
        let failure = watch
            .failure(&engine, session_attempt(64, 2, false))
            .expect("state passed through");
        assert_eq!(failure, Failure::SessionStopped("Waiting".to_string()));
    }

    #[test]
    fn a_state_change_after_the_last_observation_still_fails_the_trial() {
        let (engine, watch) = running_engine();
        engine.telemetry.set_engine_state(EngineState::Stopped);
        let failure = watch
            .failure(&engine, session_attempt(64, 2, false))
            .expect("final state");
        assert_eq!(failure, Failure::SessionStopped("Stopped".to_string()));
    }

    #[test]
    fn every_other_state_names_the_stop_and_only_dead_states_have_a_message() {
        for (state, label, dead) in [
            (EngineState::Waiting, "Waiting", false),
            (EngineState::Recovering, "Recovering", false),
            (EngineState::Error, "Error", true),
            (EngineState::Stopped, "Stopped", true),
        ] {
            let (engine, mut watch) = running_engine();
            engine.telemetry.set_engine_state(state);
            watch.observe(&engine);
            let failure = watch
                .failure(&engine, session_attempt(64, 2, false))
                .expect("state change");
            assert_eq!(failure, Failure::SessionStopped(label.to_string()));
            assert_eq!(
                watch.stopped_message(&engine),
                dead.then(|| label.to_string())
            );
        }
        let (engine, watch) = running_engine();
        assert_eq!(watch.stopped_message(&engine), None);
        engine.set_fatal("device gone");
        assert_eq!(
            watch.stopped_message(&engine),
            Some("device gone".to_string())
        );
        let (engine, watch) = running_engine();
        engine.telemetry.set_engine_state(EngineState::Stopped);
        assert_eq!(watch.stopped_message(&engine), Some("Stopped".to_string()));
    }

    #[test]
    fn an_error_hides_a_stable_scenario_when_choosing() {
        let report = search(
            &[Scenario::ModelOnly, Scenario::ModelAndIr],
            |attempt| match attempt.scenario {
                Scenario::ModelOnly => AttemptResult::Measured(passing()),
                Scenario::ModelAndIr => AttemptResult::EngineStopped {
                    result: TrialResult {
                        session_failure: Some(Failure::SessionStopped("device gone".to_string())),
                        ..passing()
                    },
                    message: "device gone".to_string(),
                },
            },
            |_| {},
        );
        assert_eq!(report.scenarios.len(), 1);
        assert_eq!(
            report.error,
            Some(SearchError::EngineStopped("device gone".to_string()))
        );
        assert_eq!(report.chosen(), None);
        assert!(!should_offer(&report, false));
    }

    fn with_rate(hz: u32) -> TrialResult {
        TrialResult {
            measured_rate_hz: hz,
            ..passing()
        }
    }

    fn with_xruns(xruns: u64) -> TrialResult {
        TrialResult {
            capture_xruns: xruns,
            ..passing()
        }
    }

    fn with_playback_xruns(xruns: u64) -> TrialResult {
        TrialResult {
            playback_xruns: xruns,
            ..passing()
        }
    }

    fn with_worst(percent: f32) -> TrialResult {
        TrialResult {
            worst_block_percent: percent,
            ..passing()
        }
    }

    fn with_late(late: u64) -> TrialResult {
        TrialResult {
            late_cycles: late,
            ..passing()
        }
    }

    fn record(
        attempts: &mut Vec<Attempt>,
        attempt: Attempt,
        result: AttemptResult,
    ) -> AttemptResult {
        attempts.push(attempt);
        result
    }

    #[test]
    fn descent_uses_two_periods_and_confirms_the_smallest() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| record(&mut attempts, attempt, AttemptResult::Measured(passing())),
            |_| {},
        );
        assert_eq!(
            report.scenarios,
            vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 16,
                    periods: 2
                },
            }]
        );
        assert_eq!(
            attempts,
            vec![
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 256,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 128,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 64,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 32,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 16,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 16,
                    periods: 2,
                    confirmation: true
                },
            ]
        );
    }

    #[test]
    fn a_failure_at_two_periods_retries_at_three_then_stops_the_descent() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| {
                let result = match (attempt.period, attempt.periods, attempt.confirmation) {
                    (64, 2, false) => AttemptResult::Measured(with_xruns(1)),
                    (32, _, false) => AttemptResult::Measured(with_xruns(1)),
                    _ => AttemptResult::Measured(passing()),
                };
                record(&mut attempts, attempt, result)
            },
            |_| {},
        );
        assert_eq!(
            report.scenarios,
            vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 64,
                    periods: 3
                },
            }]
        );
        assert_eq!(
            attempts,
            vec![
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 256,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 128,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 64,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 64,
                    periods: 3,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 32,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 32,
                    periods: 3,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 64,
                    periods: 3,
                    confirmation: true
                },
            ]
        );
        assert!(!attempts.iter().any(|attempt| attempt.period == 16));
    }

    #[test]
    fn a_failed_confirmation_tries_three_periods_at_the_same_period_before_moving_up() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| {
                let result = if attempt.confirmation && attempt.period == 16 && attempt.periods == 2
                {
                    AttemptResult::Measured(with_xruns(2))
                } else {
                    AttemptResult::Measured(passing())
                };
                record(&mut attempts, attempt, result)
            },
            |_| {},
        );
        assert_eq!(
            report.scenarios,
            vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 16,
                    periods: 3
                },
            }]
        );
        let confirmations: Vec<(u32, u32)> = attempts
            .iter()
            .filter(|attempt| attempt.confirmation)
            .map(|attempt| (attempt.period, attempt.periods))
            .collect();
        assert_eq!(confirmations, vec![(16, 2), (16, 3)]);
    }

    #[test]
    fn a_failed_confirmation_at_32_by_2_tries_32_by_3_before_going_up() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| {
                let result = match (attempt.period, attempt.periods, attempt.confirmation) {
                    (16, _, false) => AttemptResult::Measured(with_xruns(1)),
                    (32, 2, true) => AttemptResult::Measured(with_xruns(2)),
                    _ => AttemptResult::Measured(passing()),
                };
                record(&mut attempts, attempt, result)
            },
            |_| {},
        );
        assert_eq!(
            report.scenarios,
            vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 32,
                    periods: 3
                },
            }]
        );
        let confirmations: Vec<(u32, u32)> = attempts
            .iter()
            .filter(|attempt| attempt.confirmation)
            .map(|attempt| (attempt.period, attempt.periods))
            .collect();
        assert_eq!(confirmations, vec![(32, 2), (32, 3)]);
    }

    #[test]
    fn a_failed_confirmation_at_two_and_three_periods_moves_up_one_rung() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| {
                let result = match (attempt.period, attempt.periods, attempt.confirmation) {
                    (16, _, false) => AttemptResult::Measured(with_xruns(1)),
                    (32, 2, true) | (32, 3, true) => AttemptResult::Measured(with_xruns(2)),
                    _ => AttemptResult::Measured(passing()),
                };
                record(&mut attempts, attempt, result)
            },
            |_| {},
        );
        assert_eq!(
            report.scenarios,
            vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 64,
                    periods: 2
                },
            }]
        );
        let confirmations: Vec<(u32, u32)> = attempts
            .iter()
            .filter(|attempt| attempt.confirmation)
            .map(|attempt| (attempt.period, attempt.periods))
            .collect();
        assert_eq!(confirmations, vec![(32, 2), (32, 3), (64, 2)]);
    }

    #[test]
    fn a_three_period_failure_already_seen_moves_up_without_retrying_it() {
        assert_eq!(
            confirmation_candidates(&[(64, 2), (32, 2)], &[]),
            vec![(32, 2), (32, 3), (64, 2), (64, 3)]
        );
        assert_eq!(
            confirmation_candidates(&[(64, 2), (32, 2)], &[32]),
            vec![(32, 2), (64, 2), (64, 3)]
        );
    }

    #[test]
    fn the_outcome_uses_the_latency_of_the_confirmation_trial() {
        let mut outcomes = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| {
                let estimated_latency_us = if attempt.confirmation { 12_345 } else { 1_000 };
                AttemptResult::Measured(TrialResult {
                    estimated_latency_us,
                    ..passing()
                })
            },
            |event| {
                if let Event::Outcome {
                    outcome,
                    estimated_latency_us,
                    ..
                } = event
                {
                    outcomes.push((outcome, estimated_latency_us));
                }
            },
        );
        assert_eq!(
            report.scenarios,
            vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 16,
                    periods: 2
                },
            }]
        );
        assert_eq!(
            outcomes,
            vec![(
                ScenarioOutcome::Stable {
                    period: 16,
                    periods: 2
                },
                12_345
            )]
        );
    }

    #[test]
    fn nothing_holds_when_even_period_256_fails() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| {
                record(
                    &mut attempts,
                    attempt,
                    AttemptResult::Measured(with_xruns(1)),
                )
            },
            |_| {},
        );
        assert_eq!(
            report.scenarios,
            vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::NothingHolds,
            }]
        );
        assert_eq!(
            attempts,
            vec![
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 256,
                    periods: 2,
                    confirmation: false
                },
                Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 256,
                    periods: 3,
                    confirmation: false
                },
            ]
        );
        assert_eq!(report.chosen(), None);
    }

    #[test]
    fn a_wrong_rate_counts_as_a_failure() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| {
                let result = if attempt.period == 16 {
                    AttemptResult::Measured(with_rate(36_000))
                } else {
                    AttemptResult::Measured(passing())
                };
                record(&mut attempts, attempt, result)
            },
            |_| {},
        );
        assert_eq!(
            report.scenarios,
            vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 32,
                    periods: 2
                },
            }]
        );
        assert_eq!(
            attempts.last(),
            Some(&Attempt {
                scenario: Scenario::ModelOnly,
                period: 32,
                periods: 2,
                confirmation: true
            })
        );
        assert_eq!(
            with_rate(36_000).failure(DEFAULT_RATE),
            Some(Failure::Rate(36_000))
        );
    }

    #[test]
    fn two_scenarios_run_and_the_harder_one_is_chosen() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly, Scenario::ModelAndIr],
            |attempt| record(&mut attempts, attempt, AttemptResult::Measured(passing())),
            |_| {},
        );
        assert_eq!(report.scenarios.len(), 2);
        assert_eq!(report.scenarios[0].scenario, Scenario::ModelOnly);
        assert_eq!(report.scenarios[1].scenario, Scenario::ModelAndIr);
        assert_eq!(
            report.chosen(),
            Some(ChosenSetting {
                scenario: Scenario::ModelAndIr,
                period: 16,
                periods: 2
            })
        );
        assert!(attempts
            .iter()
            .any(|attempt| attempt.scenario == Scenario::ModelOnly));
        assert!(attempts
            .iter()
            .any(|attempt| attempt.scenario == Scenario::ModelAndIr));
    }

    #[test]
    fn a_model_only_result_is_not_chosen_when_the_ir_scenario_holds_nothing() {
        let report = search(
            &[Scenario::ModelOnly, Scenario::ModelAndIr],
            |attempt| match attempt.scenario {
                Scenario::ModelOnly => AttemptResult::Measured(passing()),
                Scenario::ModelAndIr => AttemptResult::Measured(with_xruns(1)),
            },
            |_| {},
        );
        assert_eq!(report.chosen(), None);
        assert_eq!(nothing_to_save_line(&report), Some(NOTHING_TO_SAVE_WITH_IR));
        assert_eq!(
            NOTHING_TO_SAVE_WITH_IR,
            "Nothing to save: no setting holds with your IR."
        );
        let model_only = search(
            &[Scenario::ModelOnly],
            |_| AttemptResult::Measured(passing()),
            |_| {},
        );
        assert_eq!(nothing_to_save_line(&model_only), None);
        let nothing_holds = search(
            &[Scenario::ModelOnly],
            |_| AttemptResult::Measured(with_xruns(1)),
            |_| {},
        );
        assert_eq!(nothing_to_save_line(&nothing_holds), None);
    }

    #[test]
    fn an_interruption_stops_the_search_without_a_choice() {
        let mut attempts = Vec::new();
        let report = search(
            &[Scenario::ModelOnly],
            |attempt| {
                attempts.push(attempt);
                if attempt.period == 128 {
                    AttemptResult::Interrupted
                } else {
                    AttemptResult::Measured(passing())
                }
            },
            |_| {},
        );
        assert!(report.interrupted);
        assert_eq!(report.chosen(), None);
        assert_eq!(attempts.len(), 2);
        assert_eq!(report.scenarios, Vec::new());
    }

    #[test]
    fn a_trial_fails_on_interruptions_above_their_limit_or_late_cycles() {
        let base = passing();
        assert_eq!(base.failure(DEFAULT_RATE), None);
        assert_eq!(with_xruns(3).failure(DEFAULT_RATE), Some(Failure::Xruns(3)));
        assert_eq!(
            with_playback_xruns(2).failure(DEFAULT_RATE),
            Some(Failure::Xruns(2))
        );
        let both_xruns = TrialResult {
            capture_xruns: 1,
            playback_xruns: 2,
            ..base.clone()
        };
        assert_eq!(both_xruns.failure(DEFAULT_RATE), Some(Failure::Xruns(3)));
        let timeout = TrialResult {
            playback_timeouts: 1,
            ..base.clone()
        };
        assert_eq!(
            timeout.failure(DEFAULT_RATE),
            Some(Failure::PlaybackTimeouts(1))
        );
        let discarded = TrialResult {
            discarded_frames: 4,
            ..base
        };
        assert_eq!(
            discarded.failure(DEFAULT_RATE),
            Some(Failure::DroppedFrames(4))
        );
        assert_eq!(
            with_rate(35_999).failure(DEFAULT_RATE),
            Some(Failure::Rate(35_999))
        );
        assert_eq!(
            with_rate(47_519).failure(DEFAULT_RATE),
            Some(Failure::Rate(47_519))
        );
        assert_eq!(with_rate(47_520).failure(DEFAULT_RATE), None);
        assert_eq!(
            with_rate(48_481).failure(DEFAULT_RATE),
            Some(Failure::Rate(48_481))
        );
        assert_eq!(with_rate(48_480).failure(DEFAULT_RATE), None);
        assert_eq!(
            with_worst(70.0).failure(DEFAULT_RATE),
            Some(Failure::WorstBlock(70.0))
        );
        assert_eq!(with_worst(69.9).failure(DEFAULT_RATE), None);
        assert_eq!(
            with_late(5).failure(DEFAULT_RATE),
            Some(Failure::LateCycles(5))
        );
    }

    #[test]
    fn the_first_failure_in_report_order_wins() {
        let everything = TrialResult {
            capture_xruns: 1,
            playback_xruns: 1,
            playback_timeouts: 1,
            discarded_frames: 1,
            measured_rate_hz: 36_000,
            worst_block_percent: 90.0,
            late_cycles: 2,
            ..passing()
        };
        assert_eq!(everything.failure(DEFAULT_RATE), Some(Failure::Xruns(2)));
        let rate_and_block_and_late = TrialResult {
            capture_xruns: 0,
            playback_xruns: 0,
            ..everything
        };
        assert_eq!(
            rate_and_block_and_late.failure(DEFAULT_RATE),
            Some(Failure::Rate(36_000))
        );
        let block_and_late = TrialResult {
            measured_rate_hz: DEFAULT_RATE,
            ..rate_and_block_and_late
        };
        assert_eq!(
            block_and_late.failure(DEFAULT_RATE),
            Some(Failure::WorstBlock(90.0))
        );
        let late = TrialResult {
            worst_block_percent: 10.0,
            ..block_and_late
        };
        assert_eq!(late.failure(DEFAULT_RATE), Some(Failure::LateCycles(2)));
        let timeouts_and_dropped = TrialResult {
            late_cycles: 0,
            ..late
        };
        assert_eq!(
            timeouts_and_dropped.failure(DEFAULT_RATE),
            Some(Failure::PlaybackTimeouts(1))
        );
        let dropped = TrialResult {
            playback_timeouts: 0,
            ..timeouts_and_dropped
        };
        assert_eq!(
            dropped.failure(DEFAULT_RATE),
            Some(Failure::DroppedFrames(1))
        );
    }

    #[test]
    fn report_lines_are_exact() {
        assert_eq!(
            head_line(
                "hw:Loopback,0,0",
                Some(Path::new("/models/wavenet_small.nam")),
                Some(Path::new("/irs/dirac_48000.wav")),
            ),
            "find-settings: hw:Loopback,0,0, model wavenet_small.nam, IR dirac_48000.wav"
        );
        assert_eq!(
            head_line("hw:0,0", None, None),
            "find-settings: hw:0,0, model none, IR none"
        );
        assert_eq!(
            head_line("hw:0,0", Some(Path::new("/")), Some(Path::new("/"))),
            "find-settings: hw:0,0, model none, IR none"
        );
        assert_eq!(
            INSTRUCTION,
            "This takes 5 to 15 minutes, twice as long with an IR. The card plays silence. Keep the machine idle: other programs cause xruns. Ctrl-C stops without saving."
        );
        assert_eq!(Scenario::ModelOnly.label(), "Model only:");
        assert_eq!(Scenario::ModelAndIr.label(), "Model and IR:");
        assert_eq!(
            trial_line(
                256,
                2,
                TrialResult {
                    worst_block_percent: 12.6,
                    ..passing()
                }
            ),
            "  256 x 2  ok, worst block 13% of the budget, 48000 Hz"
        );
        assert_eq!(trial_line(16, 2, with_xruns(3)), "  16 x 2  fails: 3 xruns");
        assert_eq!(
            trial_line(16, 2, with_rate(36_000)),
            "  16 x 2  fails: the card runs at 36000 Hz"
        );
        assert_eq!(
            trial_line(128, 2, with_worst(70.0)),
            "  128 x 2  fails: worst block 70% of the budget"
        );
        assert_eq!(
            trial_line(128, 2, with_late(5)),
            "  128 x 2  fails: 5 late cycles"
        );
        assert_eq!(
            trial_line(
                16,
                2,
                TrialResult {
                    playback_timeouts: 1,
                    ..passing()
                }
            ),
            "  16 x 2  fails: 1 playback timeouts"
        );
        assert_eq!(
            trial_line(
                16,
                2,
                TrialResult {
                    discarded_frames: 4,
                    ..passing()
                }
            ),
            "  16 x 2  fails: 4 dropped frames"
        );
        assert_eq!(
            confirmation_line(64, 3, passing()),
            "  confirming 64 x 3 for 3 minutes: ok"
        );
        assert_eq!(
            confirmation_line(64, 3, with_xruns(2)),
            "  confirming 64 x 3 for 3 minutes: fails (2 xruns)"
        );
        assert_eq!(
            outcome_line(
                ScenarioOutcome::Stable {
                    period: 64,
                    periods: 3
                },
                6_789
            ),
            "  Smallest stable setting: period 64, 3 periods, 6.8 ms estimated latency."
        );
        assert_eq!(
            outcome_line(
                ScenarioOutcome::Stable {
                    period: 256,
                    periods: 2
                },
                7_654
            ),
            "  Smallest stable setting: period 256, 2 periods, 7.7 ms estimated latency."
        );
        assert_eq!(
            outcome_line(ScenarioOutcome::NothingHolds, 0),
            "  Nothing holds, not even period 256: see the System page."
        );
    }

    #[test]
    fn every_search_event_writes_its_own_line() {
        let mut output = Vec::new();
        write_event(&mut output, Event::Scenario(Scenario::ModelOnly));
        write_event(
            &mut output,
            Event::Attempt {
                attempt: Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 256,
                    periods: 2,
                    confirmation: false,
                },
                result: passing(),
            },
        );
        write_event(
            &mut output,
            Event::Attempt {
                attempt: Attempt {
                    scenario: Scenario::ModelOnly,
                    period: 64,
                    periods: 3,
                    confirmation: true,
                },
                result: passing(),
            },
        );
        write_event(
            &mut output,
            Event::Outcome {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 64,
                    periods: 3,
                },
                estimated_latency_us: 4_000,
            },
        );
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            concat!(
                "Model only:\n",
                "  256 x 2  ok, worst block 10% of the budget, 48000 Hz\n",
                "  confirming 64 x 3 for 3 minutes: ok\n",
                "  Smallest stable setting: period 64, 3 periods, 4.0 ms estimated latency.\n",
            )
        );
    }

    fn stable_report() -> SearchReport {
        SearchReport {
            scenarios: vec![ScenarioReport {
                scenario: Scenario::ModelOnly,
                outcome: ScenarioOutcome::Stable {
                    period: 64,
                    periods: 3,
                },
            }],
            interrupted: false,
            error: None,
        }
    }

    #[test]
    fn the_question_is_asked_only_at_a_terminal() {
        let report = stable_report();
        let mut output = Vec::new();
        let mut asked = 0;
        let mut saved = Vec::new();
        let error = finish(
            &report,
            false,
            || {
                asked += 1;
                Some("y\n".to_string())
            },
            |period, periods| {
                saved.push((period, periods));
                Ok(())
            },
            &mut output,
        );
        assert!(error.is_none());
        assert_eq!(asked, 0);
        assert!(saved.is_empty());
        assert!(output.is_empty());

        let mut output = Vec::new();
        let mut asked = 0;
        let error = finish(
            &report,
            true,
            || {
                asked += 1;
                Some("y\n".to_string())
            },
            |period, periods| {
                saved.push((period, periods));
                Ok(())
            },
            &mut output,
        );
        assert!(error.is_none());
        assert_eq!(asked, 1);
        assert_eq!(saved, vec![(64, 3)]);
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            "Save period 64 x 3 to your settings? [y/N] Saved.\n"
        );
    }

    #[test]
    fn only_y_or_upper_y_saves_and_every_other_answer_does_not() {
        for (answer, saves, tail) in [
            ("Y\n", true, "Saved.\n"),
            ("n\n", false, "Not saved.\n"),
            ("\n", false, "Not saved.\n"),
            ("yes\n", false, "Not saved.\n"),
        ] {
            let report = stable_report();
            let mut output = Vec::new();
            let mut saved = Vec::new();
            let error = finish(
                &report,
                true,
                || Some(answer.to_string()),
                |period, periods| {
                    saved.push((period, periods));
                    Ok(())
                },
                &mut output,
            );
            assert!(error.is_none(), "{answer:?}");
            assert_eq!(saved.len(), usize::from(saves), "{answer:?}");
            if saves {
                assert_eq!(saved, vec![(64, 3)], "{answer:?}");
            }
            let text = String::from_utf8(output).expect("utf8");
            assert_eq!(
                text,
                format!("Save period 64 x 3 to your settings? [y/N] {tail}"),
                "{answer:?}"
            );
        }
    }

    #[test]
    fn a_pending_signal_before_the_question_saves_nothing_and_says_not_saved() {
        let report = stable_report();
        let mut output = Vec::new();
        let mut asked = 0;
        let mut saved = 0;
        let mut unblocked = 0;
        let error = finish_with_signals(
            &report,
            true,
            || true,
            || unblocked += 1,
            || {
                asked += 1;
                Some("y\n".to_string())
            },
            |_, _| {
                saved += 1;
                Ok(())
            },
            &mut output,
        );
        assert!(error.is_none());
        assert_eq!(asked, 0);
        assert_eq!(saved, 0);
        assert_eq!(unblocked, 0);
        assert_eq!(String::from_utf8(output).expect("utf8"), "Not saved.\n");
    }

    #[test]
    fn the_question_unblocks_signals_before_reading_the_answer() {
        let report = stable_report();
        let unblocked = std::cell::Cell::new(false);
        let mut output = Vec::new();
        let mut reads = 0;
        let mut saves = 0;
        let error = finish_with_signals(
            &report,
            true,
            || false,
            || unblocked.set(true),
            || {
                reads += 1;
                assert!(
                    unblocked.get(),
                    "the answer was read behind a blocked signal mask"
                );
                Some("y\n".to_string())
            },
            |_, _| {
                saves += 1;
                Ok(())
            },
            &mut output,
        );
        assert!(error.is_none());
        assert_eq!(reads, 1);
        assert_eq!(saves, 1);
        assert!(unblocked.get());
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            "Save period 64 x 3 to your settings? [y/N] Saved.\n"
        );
    }

    #[test]
    fn unblock_signals_clears_sigint_and_sigterm_in_the_calling_thread() {
        let mask = std::thread::spawn(|| {
            crate::headless::block_signals().expect("block signals");
            unblock_signals().expect("unblock signals");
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
        assert_eq!(mask, (false, false));
    }

    #[test]
    fn finish_with_signals_is_silent_without_a_terminal_or_a_choice() {
        let report = stable_report();
        let mut output = Vec::new();
        let mut pending = 0;
        let mut unblocked = 0;
        let mut reads = 0;
        let mut saves = 0;
        let error = finish_with_signals(
            &report,
            false,
            || {
                pending += 1;
                true
            },
            || unblocked += 1,
            || {
                reads += 1;
                Some("y\n".to_string())
            },
            |_, _| {
                saves += 1;
                Ok(())
            },
            &mut output,
        );
        assert!(error.is_none());
        assert_eq!((pending, unblocked, reads, saves), (0, 0, 0, 0));
        assert!(output.is_empty());

        let empty = SearchReport {
            scenarios: Vec::new(),
            interrupted: false,
            error: None,
        };
        let error = finish_with_signals(
            &empty,
            true,
            || {
                pending += 1;
                true
            },
            || unblocked += 1,
            || {
                reads += 1;
                Some("y\n".to_string())
            },
            |_, _| {
                saves += 1;
                Ok(())
            },
            &mut output,
        );
        assert!(error.is_none());
        assert_eq!((pending, unblocked, reads, saves), (0, 0, 0, 0));
        assert!(output.is_empty());
    }

    #[test]
    fn a_failed_save_after_yes_is_an_error_and_saves_nothing() {
        let report = stable_report();
        let mut output = Vec::new();
        let error = ask_and_save(
            &report,
            true,
            || false,
            || {},
            || Some("y\n".to_string()),
            |_, _| Err("save failed".to_string()),
            &mut output,
        );
        assert_eq!(error, Err("save failed".to_string()));
        assert_eq!(
            String::from_utf8(output).expect("utf8"),
            "Save period 64 x 3 to your settings? [y/N] Not saved.\n"
        );

        let root = temporary_root("save-failure");
        std::fs::write(root.join("nam-tui"), b"x").expect("block the config dir");
        let expected = save_period_and_periods(Some(&root), 64, 2).expect_err("save must fail");
        let mut output = Vec::new();
        let error = ask_and_save(
            &report,
            true,
            || false,
            || {},
            || Some("y\n".to_string()),
            |period, periods| save_period_and_periods(Some(&root), period, periods),
            &mut output,
        );
        assert_eq!(error, Err(expected));
        let text = String::from_utf8(output).expect("utf8");
        assert!(text.ends_with("Not saved.\n"), "{text}");
        assert!(!text.contains("Saved.\n"), "{text}");
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn find_settings_refuses_without_a_model_before_any_measure() {
        assert_eq!(check_model(None), Err(NO_MODEL_MESSAGE.to_string()));
        assert_eq!(check_model(Some(Path::new("/models/amp.nam"))), Ok(()));
        assert_eq!(
            NO_MODEL_MESSAGE,
            "find-settings: no model to test: give --model or put one in the model folders"
        );
    }

    #[test]
    fn run_refuses_without_a_model_before_searching() {
        let engine = Arc::new(EngineShared::new());
        engine.telemetry.set_engine_state(EngineState::Running);
        let (ui, mut audio, _loader) = split_queues();
        let error = run(
            Arc::clone(&engine),
            ui,
            Config::default(),
            None,
            Settings::default(),
            None,
        )
        .expect_err("no model");
        assert_eq!(error, NO_MODEL_MESSAGE);
        assert!(engine.shutdown.load(Ordering::Acquire));
        assert!(matches!(audio.commands.pop(), Some(AudioCommand::Quit)));
    }

    fn temporary_root(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "nam-tui-find-settings-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&root).expect("create temporary root");
        root
    }

    #[test]
    fn saving_changes_only_period_and_buffer_in_a_temporary_root() {
        let root = temporary_root("save");
        let original = Settings {
            device: "hw:7,1".to_string(),
            period: 128,
            buffer: 256,
            input_channel: 1,
            rt_priority: 55,
            no_rt: true,
            model: Some(PathBuf::from("/nonexistent/model.nam")),
            ir: Some(PathBuf::from("/nonexistent/ir.wav")),
            cab_enabled: true,
            output_db: 2.5,
            quality: 0.5,
            adaptive: true,
            adaptive_mode: 2,
            slim_override: 1,
            ..Settings::default()
        };
        original.save(Some(&root)).expect("save original");
        save_period_and_periods(Some(&root), 32, 3).expect("save choice");
        let loaded = Settings::load(Some(&root))
            .expect("load settings")
            .expect("settings file");
        assert_eq!(loaded.period, 32);
        assert_eq!(loaded.buffer, 96);
        let mut expected = serde_json::to_value(&original).expect("original json");
        expected["period"] = serde_json::json!(32);
        expected["buffer"] = serde_json::json!(96);
        assert_eq!(
            serde_json::to_value(&loaded).expect("loaded json"),
            expected
        );
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn an_interrupted_or_empty_search_is_never_offered_or_saved() {
        let interrupted = search(
            &[Scenario::ModelOnly],
            |_| AttemptResult::Interrupted,
            |_| {},
        );
        assert_interrupted_or_empty_never_saves(&interrupted);
        let empty = search(
            &[Scenario::ModelOnly],
            |_| AttemptResult::Measured(with_xruns(1)),
            |_| {},
        );
        assert_interrupted_or_empty_never_saves(&empty);
    }

    fn assert_interrupted_or_empty_never_saves(report: &SearchReport) {
        let mut output = Vec::new();
        let mut reads = 0;
        let mut saves = 0;
        let error = finish(
            report,
            true,
            || {
                reads += 1;
                Some("y\n".to_string())
            },
            |_, _| {
                saves += 1;
                Ok(())
            },
            &mut output,
        );
        assert!(error.is_none());
        assert_eq!(reads, 0);
        assert_eq!(saves, 0);
        assert!(output.is_empty());
    }

    #[test]
    fn a_choice_is_offered_only_after_a_finished_search_without_a_signal() {
        let finished = stable_report();
        let interrupted = SearchReport {
            interrupted: true,
            ..finished.clone()
        };
        assert!(should_offer(&finished, false));
        assert!(!should_offer(&finished, true));
        assert!(!should_offer(&interrupted, false));
        assert!(!should_offer(&interrupted, true));
    }

    #[test]
    fn prepare_controls_cuts_the_governor_and_silences_the_search() {
        let controls = Controls::new();
        controls.set_adaptive_mode(AdaptiveComputeMode::Conservative);
        controls.set_gate_kind(GateKind::NamTui);
        controls.set_bypass(true);
        controls.set_cab_enabled(true);
        controls.set_output_db(3.0);
        prepare_controls(&controls);
        assert_eq!(controls.gate_kind(), GateKind::NamTui);
        for kind in [GateKind::Eco, GateKind::Classic] {
            controls.set_gate_kind(kind);
            prepare_controls(&controls);
            assert_eq!(controls.gate_kind(), GateKind::NamRs);
        }
        assert_eq!(controls.adaptive_mode(), AdaptiveComputeMode::Off);
        assert!(!controls.bypass());
        assert!(!controls.cab_enabled());
        assert_eq!(controls.output_db(), f32::NEG_INFINITY);
    }

    #[test]
    fn the_live_trial_helpers_are_literal() {
        assert!(scenario_uses_cab(Scenario::ModelAndIr));
        assert!(!scenario_uses_cab(Scenario::ModelOnly));
        let request = session_attempt(64, 2, false);
        assert!(!configuration_refused(64, 128, request));
        assert!(configuration_refused(32, 128, request));
        assert!(configuration_refused(64, 256, request));
        assert_eq!(trial_duration(false), Duration::from_secs(30));
        assert_eq!(trial_duration(true), Duration::from_secs(180));
        assert!(!trial_finished(
            Duration::from_secs(29),
            Duration::from_secs(30)
        ));
        assert!(trial_finished(
            Duration::from_secs(30),
            Duration::from_secs(30)
        ));
        assert!(trial_finished(
            Duration::from_secs(31),
            Duration::from_secs(30)
        ));
        assert_eq!(nonzero_or(0, 48_000), 48_000);
        assert_eq!(nonzero_or(48_000, 1), 48_000);
        assert_eq!(block_budget_ns(48, 48_000), 1_000_000.0);
        assert_eq!(block_budget_ns(1, 0), 1.0e9);
        assert_eq!(worst_block_percent(500_000, 1_000_000.0), 50.0);
        assert_eq!(worst_block_percent(5, 0.0), 0.0);
    }

    #[test]
    fn readiness_covers_engine_model_and_quality_conditions() {
        let telemetry = Telemetry::new();
        assert_eq!(readiness(&telemetry, false), Readiness::Waiting);
        telemetry.set_engine_state(EngineState::Running);
        assert_eq!(readiness(&telemetry, false), Readiness::Ready);
        assert_eq!(readiness(&telemetry, true), Readiness::Waiting);
        telemetry.set_model_state(ModelState::Failed);
        assert_eq!(readiness(&telemetry, true), Readiness::Failed);
        assert_eq!(readiness(&telemetry, false), Readiness::Ready);
        telemetry.set_model_state(ModelState::Active);
        telemetry.quality_supported.store(false, Ordering::Relaxed);
        assert_eq!(readiness(&telemetry, true), Readiness::Ready);
        telemetry.quality_supported.store(true, Ordering::Relaxed);
        telemetry
            .applied_quality
            .store(1.0f32.to_bits(), Ordering::Relaxed);
        telemetry
            .effective_quality
            .store(1.0f32.to_bits(), Ordering::Relaxed);
        assert_eq!(readiness(&telemetry, true), Readiness::Ready);
        telemetry
            .effective_quality
            .store(0.5f32.to_bits(), Ordering::Relaxed);
        assert_eq!(readiness(&telemetry, true), Readiness::Waiting);
    }

    fn ready_status(
        readiness_state: Readiness,
        model_message: &str,
        engine_running: bool,
        timed_out: bool,
        fatal: Option<&str>,
        signal: bool,
    ) -> std::result::Result<(), ReadyError> {
        wait_until_ready_status(
            || signal,
            || fatal.map(str::to_string),
            || readiness_state,
            || model_message.to_string(),
            || engine_running,
            || timed_out,
        )
    }

    #[test]
    fn a_model_failure_reports_the_model_and_why_it_did_not_load() {
        let error = ready_status(
            Readiness::Failed,
            "failed: bad model",
            true,
            false,
            None,
            false,
        )
        .expect_err("model failure");
        assert_eq!(
            error,
            ReadyError::ModelDidNotLoad("failed: bad model".to_string())
        );
        assert_eq!(
            ready_error_message(&error).as_deref(),
            Some("find-settings: the model did not load: failed: bad model")
        );
    }

    #[test]
    fn a_model_that_never_settles_reports_the_timeout() {
        let error = ready_status(Readiness::Waiting, "", true, true, None, false)
            .expect_err("model timeout");
        assert_eq!(error, ReadyError::ModelTimeout);
        assert_eq!(
            ready_error_message(&error).as_deref(),
            Some("find-settings: the model took too long to load")
        );
        assert_eq!(
            ready_status(Readiness::Waiting, "", false, true, None, false).expect_err("no session"),
            ReadyError::SessionNotStarted("no answer".to_string())
        );
    }

    #[test]
    fn a_session_that_does_not_start_reports_its_error_or_no_answer() {
        let error =
            ready_status(Readiness::Waiting, "", false, true, None, false).expect_err("no session");
        assert_eq!(
            error,
            ReadyError::SessionNotStarted("no answer".to_string())
        );
        assert_eq!(
            ready_error_message(&error).as_deref(),
            Some("find-settings: the session did not start: no answer")
        );
        let fatal = ready_status(
            Readiness::Waiting,
            "",
            false,
            false,
            Some("device gone"),
            false,
        )
        .expect_err("fatal session");
        assert_eq!(
            fatal,
            ReadyError::SessionNotStarted("device gone".to_string())
        );
        assert_eq!(
            ready_error_message(&fatal).as_deref(),
            Some("find-settings: the session did not start: device gone")
        );
    }

    #[test]
    fn a_signal_during_ready_stays_an_interruption_without_a_message() {
        let error =
            ready_status(Readiness::Ready, "", true, false, None, true).expect_err("signal");
        assert_eq!(error, ReadyError::Interrupted);
        assert_eq!(ready_error_message(&error), None);
        assert_eq!(
            ready_status(Readiness::Ready, "", true, false, None, false),
            Ok(())
        );
    }

    #[test]
    fn wait_until_ready_checked_reports_a_failed_model_and_its_timeouts() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Running);
        engine.telemetry.set_model_state(ModelState::Failed);
        engine.telemetry.model_message.write(b"failed: bad model");
        assert_eq!(
            wait_until_ready_checked(&engine, true),
            Err(ReadyError::ModelDidNotLoad("failed: bad model".to_string()))
        );

        READY_TIMEOUT_OVERRIDE_NS.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(ready_timeout(), READY_TIMEOUT);
        READY_TIMEOUT_OVERRIDE_NS.store(0, Ordering::Relaxed);
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Running);
        engine.telemetry.set_model_state(ModelState::Loading);
        assert_eq!(
            wait_until_ready_checked(&engine, true),
            Err(ReadyError::ModelTimeout)
        );
        let engine = EngineShared::new();
        assert_eq!(
            wait_until_ready_checked(&engine, false),
            Err(ReadyError::SessionNotStarted("no answer".to_string()))
        );
        READY_TIMEOUT_OVERRIDE_NS.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(ready_timeout(), READY_TIMEOUT);
    }

    #[test]
    fn waiting_times_out_only_at_or_after_its_limit() {
        assert!(!wait_timed_out(
            Duration::from_secs(29),
            Duration::from_secs(30)
        ));
        assert!(wait_timed_out(
            Duration::from_secs(30),
            Duration::from_secs(30)
        ));
        assert!(wait_timed_out(
            Duration::from_secs(31),
            Duration::from_secs(30)
        ));
    }

    #[test]
    fn the_ready_wait_stops_on_signal_fatal_readiness_or_timeout() {
        assert!(!wait_until_ready_with(
            || true,
            || false,
            || Readiness::Ready,
            || false
        ));
        assert!(!wait_until_ready_with(
            || false,
            || true,
            || Readiness::Ready,
            || false
        ));
        assert!(wait_until_ready_with(
            || false,
            || false,
            || Readiness::Ready,
            || false
        ));
        assert!(!wait_until_ready_with(
            || false,
            || false,
            || Readiness::Failed,
            || false
        ));
        let mut states = [Readiness::Waiting, Readiness::Ready].into_iter();
        let mut timeouts = [false, false].into_iter();
        assert!(wait_until_ready_with(
            || false,
            || false,
            || states.next().expect("state"),
            || timeouts.next().unwrap_or(false)
        ));
        assert!(!wait_until_ready_with(
            || false,
            || false,
            || Readiness::Waiting,
            || true
        ));
    }

    #[test]
    fn wait_until_ready_returns_true_when_ready_and_false_on_a_fatal_engine() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Running);
        assert!(wait_until_ready(&engine, false));
        let engine = EngineShared::new();
        engine.set_fatal("test");
        assert!(!wait_until_ready(&engine, false));
    }

    #[test]
    fn a_session_restart_needs_running_a_start_and_a_new_instant() {
        assert!(session_restarted(EngineState::Running, 5, 4));
        assert!(!session_restarted(EngineState::Running, 0, 4));
        assert!(!session_restarted(EngineState::Running, 4, 4));
        assert!(!session_restarted(EngineState::Starting, 5, 4));
        assert!(!session_restarted(EngineState::Starting, 0, 4));
    }

    #[test]
    fn the_new_session_wait_reports_signal_fatal_restart_and_timeout() {
        assert_eq!(
            wait_for_new_session_with(|| true, || false, || true, || false),
            SessionStart::Interrupted
        );
        assert_eq!(
            wait_for_new_session_with(|| false, || true, || true, || false),
            SessionStart::Failed
        );
        assert_eq!(
            wait_for_new_session_with(|| false, || false, || true, || false),
            SessionStart::Started
        );
        assert_eq!(
            wait_for_new_session_with(|| false, || false, || false, || true),
            SessionStart::Failed
        );
        let mut restarted = [false, true].into_iter();
        let mut timeouts = [false, false].into_iter();
        assert_eq!(
            wait_for_new_session_with(
                || false,
                || false,
                || restarted.next().expect("restart"),
                || timeouts.next().unwrap_or(false)
            ),
            SessionStart::Started
        );
    }

    #[test]
    fn stopping_sends_quit_and_asks_the_engine_to_shut_down() {
        let engine = EngineShared::new();
        let (ui, mut audio, _loader) = split_queues();
        let mut commands = ui.commands;
        stop(&engine, &mut commands);
        assert!(engine.shutdown.load(Ordering::Acquire));
        assert!(matches!(audio.commands.pop(), Some(AudioCommand::Quit)));
    }

    fn fixture_ir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/irs/dirac_48000.wav")
    }

    /// A saved IR that does not load is reported by the session, as before.
    #[test]
    fn only_an_ir_given_on_the_command_line_stops_the_start() {
        let mut config = Config {
            initial_ir: Some(PathBuf::from("/nonexistent/ir.wav")),
            ..Config::default()
        };
        assert_eq!(check_command_line_ir(&config), Ok(()));
        config.cli_overrides.ir = true;
        let error = check_command_line_ir(&config).expect_err("a missing IR");
        assert!(error.starts_with("IR loading: ir.wav: "), "{error}");
        config.initial_ir = Some(fixture_ir());
        assert_eq!(check_command_line_ir(&config), Ok(()));
    }

    #[test]
    fn load_ir_reports_only_a_loaded_active_ir() {
        let engine = EngineShared::new();
        let (ui, _audio, _loader) = split_queues();
        let crate::shared::UiQueues {
            mut cab_requests, ..
        } = ui;
        let ir = fixture_ir();
        let config = Config {
            initial_ir: Some(ir.clone()),
            ..Config::default()
        };
        assert_eq!(
            load_ir(&engine, &mut cab_requests, &config, &Settings::default()),
            None
        );
        // Given on the command line, it plays whatever the saved switch says.
        let given = Config {
            cli_overrides: crate::cli::CliOverrides {
                ir: true,
                ..Default::default()
            },
            ..config.clone()
        };
        assert_eq!(
            load_ir(&engine, &mut cab_requests, &given, &Settings::default()),
            Some(ir.clone())
        );
        let (ui, _audio, _loader) = split_queues();
        let mut cab_requests = ui.cab_requests;
        let settings = Settings {
            cab_enabled: true,
            ..Settings::default()
        };
        assert_eq!(
            load_ir(&engine, &mut cab_requests, &config, &settings),
            Some(ir)
        );
        let no_ir = Config::default();
        assert_eq!(load_ir(&engine, &mut cab_requests, &no_ir, &settings), None);
    }

    #[test]
    fn event_counts_read_every_telemetry_counter() {
        let telemetry = Telemetry::new();
        telemetry.capture_xruns.store(1, Ordering::Relaxed);
        telemetry.playback_xruns.store(2, Ordering::Relaxed);
        telemetry.playback_timeouts.store(3, Ordering::Relaxed);
        telemetry.discarded_frames.store(4, Ordering::Relaxed);
        telemetry.late_cycles.store(5, Ordering::Relaxed);
        let counts = EventCounts::read(&telemetry);
        assert_eq!(counts.capture_xruns, 1);
        assert_eq!(counts.playback_xruns, 2);
        assert_eq!(counts.playback_timeouts, 3);
        assert_eq!(counts.discarded_frames, 4);
        assert_eq!(counts.late_cycles, 5);
    }
}
