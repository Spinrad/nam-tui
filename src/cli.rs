//! Command-line parsing.
//!
//! The parser is deliberately hand-written: the option set is small, and a
//! large CLI framework would add dependencies without a user-facing benefit.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::alsa::pcm::Transfer;
use crate::audio::trace::{trace_capacity, TRACE_LIMIT_BYTES};
use crate::cli_options;
use crate::error::{AppError, Result};
use crate::models;
use crate::nam::convert::{layout_from_name, WeightsLayout};
use crate::nam::{DEFAULT_INTERFACE_DBU, MAX_INTERFACE_DBU, MIN_INTERFACE_DBU};
use crate::rt::{CpuSleep, Hardening};

pub const DEFAULT_DEVICE: &str = "hw:0,0";
pub const DEFAULT_PERIOD: u32 = 128;
pub const DEFAULT_PERIODS: u32 = 2;
pub const DEFAULT_BUFFER: u32 = DEFAULT_PERIOD * DEFAULT_PERIODS;
pub const DEFAULT_RATE: u32 = 48_000;
pub const DEFAULT_RT_PRIORITY: i32 = 70;
pub const MAX_BLOCK_LENGTH: u32 = 1024;

/// Command-line options that also exist as saved settings.  A `true` flag
/// means the option was given for this session only: the saved value stays
/// unless the interface changes that field during the session.  The device is
/// deliberately absent; it keeps its own `device_to_save` rule.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CliOverrides {
    pub period: bool,
    pub buffer: bool,
    pub input_channel: bool,
    pub rt_priority: bool,
    pub no_rt: bool,
    pub rt_hardening: bool,
    pub cpu_sleep: bool,
    pub transfer: bool,
    pub model: bool,
    pub model_search_paths: bool,
    pub interface_dbu: bool,
    pub layers: bool,
    pub ir: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub device: String,
    pub period: u32,
    pub buffer: u32,
    pub rate: u32,
    pub model: Option<PathBuf>,
    pub initial_ir: Option<PathBuf>,
    pub ir_shape: crate::irs::IrShape,
    pub models_dirs: Vec<PathBuf>,
    pub ir_dirs: Vec<PathBuf>,
    pub input_channel: u32,
    pub interface_dbu: f32,
    /// 0 is all of them.
    pub layers: u8,
    pub list_devices: bool,
    pub check: bool,
    pub json: bool,
    pub no_rt: bool,
    pub rt_hardening: Hardening,
    pub cpu_sleep: CpuSleep,
    pub transfer: Transfer,
    pub rt_cpu: Option<usize>,
    pub rt_priority: i32,
    pub metrics: bool,
    pub metrics_json: Option<PathBuf>,
    pub trace: Option<PathBuf>,
    pub trace_seconds: u32,
    /// True when `--trace-seconds` was given on this command line.  The
    /// options are session-only and have no saved-settings counterpart.
    pub trace_seconds_given: bool,
    pub trace_report: Option<PathBuf>,
    pub trace_export: Option<PathBuf>,
    pub convert_namb: Option<PathBuf>,
    /// The order of the weights in that file.
    pub namb_layout: Option<WeightsLayout>,
    pub bench: bool,
    pub bench_json: Option<PathBuf>,
    pub bench_cpu: Option<usize>,
    pub headless: bool,
    pub find_settings: bool,
    pub measure_latency: bool,
    pub duration: Option<u32>,
    pub render_wav: Option<(PathBuf, PathBuf)>,
    pub preset: Option<String>,
    pub raw_model_gains: bool,
    pub engine_log: Option<log::LevelFilter>,
    /// Option names seen by the last parse, in command-line order.  Only the
    /// render mode needs them: every option it does not accept is refused by
    /// name rather than ignored.
    pub given_options: Vec<String>,
    pub cli_overrides: CliOverrides,
    /// Why the saved settings could not be read, for the interface to say it.
    pub settings_ignored: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            device: DEFAULT_DEVICE.to_string(),
            period: DEFAULT_PERIOD,
            buffer: DEFAULT_BUFFER,
            rate: DEFAULT_RATE,
            model: None,
            initial_ir: None,
            ir_shape: crate::irs::IrShape::default(),
            models_dirs: Vec::new(),
            ir_dirs: Vec::new(),
            input_channel: 0,
            interface_dbu: DEFAULT_INTERFACE_DBU,
            layers: 0,
            list_devices: false,
            check: false,
            json: false,
            no_rt: false,
            rt_hardening: Hardening::Auto,
            cpu_sleep: CpuSleep::Light,
            transfer: Transfer::Rw,
            rt_cpu: None,
            rt_priority: DEFAULT_RT_PRIORITY,
            metrics: false,
            metrics_json: None,
            trace: None,
            trace_seconds: 10,
            trace_seconds_given: false,
            trace_report: None,
            trace_export: None,
            convert_namb: None,
            namb_layout: None,
            bench: false,
            bench_json: None,
            bench_cpu: None,
            headless: false,
            find_settings: false,
            measure_latency: false,
            duration: None,
            render_wav: None,
            preset: None,
            raw_model_gains: false,
            engine_log: None,
            given_options: Vec::new(),
            cli_overrides: CliOverrides::default(),
            settings_ignored: None,
        }
    }
}

impl Config {
    #[cfg(test)]
    pub fn buffer_frames(&self) -> u32 {
        self.buffer
    }

    /// Directories to scan for models.  When no `--models-dir` was given, the
    /// XDG-style default is used if `HOME` is set.
    pub fn resolved_ir_dirs(&self) -> Vec<PathBuf> {
        if !self.ir_dirs.is_empty() {
            return self.ir_dirs.clone();
        }
        crate::irs::default_irs_dir().into_iter().collect()
    }

    pub fn resolved_models_dirs(&self) -> Vec<PathBuf> {
        if !self.models_dirs.is_empty() {
            return self.models_dirs.clone();
        }
        models::default_models_dir().into_iter().collect()
    }

    /// Selects the one mode requested by the flags.  Combining modes is a
    /// usage error, never a silent priority choice.
    pub fn mode(&self) -> Result<Mode> {
        let asked = [
            (self.check, Mode::Check),
            (self.list_devices, Mode::ListDevices),
            (self.bench, Mode::Bench),
            (self.trace_report.is_some(), Mode::TraceReport),
            (self.trace_export.is_some(), Mode::TraceExport),
            (self.render_wav.is_some(), Mode::RenderWav),
            (self.convert_namb.is_some(), Mode::ConvertNamb),
            (self.headless, Mode::Headless),
            (self.find_settings, Mode::FindSettings),
            (self.measure_latency, Mode::MeasureLatency),
        ];
        let mut modes = asked.iter().filter(|(asked, _)| *asked);
        match (modes.next(), modes.next()) {
            (None, _) => Ok(Mode::Run),
            (Some((_, mode)), None) => Ok(*mode),
            _ => Err(AppError::usage(
                "choose one of --check, --list-devices, --bench, --trace-report, --trace-export, --render-wav, --convert-namb, --headless, --find-settings and --measure-latency",
            )),
        }
    }

    pub fn validate(&mut self) -> Result<()> {
        if self.render_wav.is_some() {
            self.validate_render()?;
            self.mode()?;
        } else {
            let mode = self.mode()?;
            if self.preset.is_some() || self.raw_model_gains {
                return Err(AppError::cli(
                    "--preset and --raw-model-gains only work with --render-wav",
                ));
            }
            let plays = matches!(
                mode,
                Mode::Run | Mode::Headless | Mode::FindSettings | Mode::MeasureLatency
            );
            if self.cli_overrides.ir && !plays {
                return Err(AppError::cli(
                    "--ir only works with a session or --render-wav",
                ));
            }
            if self.cli_overrides.layers && !plays && mode != Mode::Bench {
                return Err(AppError::cli(
                    "--layers only works with a session, --render-wav or --bench",
                ));
            }
            if self.duration.is_some() && !self.headless {
                return Err(AppError::cli("--duration only works with --headless"));
            }
        }
        if self.json && !self.check {
            return Err(AppError::cli("--json is only valid with --check"));
        }
        if self.bench_cpu.is_some() && !self.bench {
            return Err(AppError::cli("--bench-cpu is only valid with --bench"));
        }
        self.device =
            crate::device_spec::canonical_device(&self.device).map_err(AppError::config)?;
        if self.period < 8 {
            return Err(AppError::config("the period must be at least 8 frames"));
        }
        if self.period > MAX_BLOCK_LENGTH {
            return Err(AppError::config(format!(
                "the period exceeds the maximum block size ({MAX_BLOCK_LENGTH} frames)"
            )));
        }
        if self.buffer < self.period.saturating_mul(2) {
            return Err(AppError::config(
                "the buffer must contain at least two periods",
            ));
        }
        if self.buffer > self.period.saturating_mul(8) {
            return Err(AppError::config("the buffer must not exceed eight periods"));
        }
        if self.rate != DEFAULT_RATE {
            return Err(AppError::config(
                "the host rate is fixed at 48000 Hz; models at other rates are resampled",
            ));
        }
        if self.input_channel > 31 {
            return Err(AppError::config(
                "the input channel must be between 0 and 31",
            ));
        }
        if !self.interface_dbu.is_finite()
            || self.interface_dbu < MIN_INTERFACE_DBU
            || self.interface_dbu > MAX_INTERFACE_DBU
        {
            return Err(AppError::config(
                "the interface level must be between -60 and 60 dBu",
            ));
        }
        if !(1..=99).contains(&self.rt_priority) {
            return Err(AppError::config(
                "the real-time priority must be between 1 and 99",
            ));
        }
        if self.trace_seconds_given && !(1..=300).contains(&self.trace_seconds) {
            return Err(AppError::config(
                "--trace-seconds must be between 1 and 300",
            ));
        }
        if let Some(duration) = self.duration {
            if !(1..=86400).contains(&duration) {
                return Err(AppError::config("--duration must be between 1 and 86400"));
            }
        }
        if self.trace.is_none() {
            if self.trace_seconds_given {
                return Err(AppError::cli("--trace-seconds needs --trace"));
            }
        } else {
            if self.metrics {
                return Err(AppError::cli(
                    "--trace cannot be combined with --metrics or --metrics-json",
                ));
            }
            if self.check
                || self.list_devices
                || self.bench
                || self.find_settings
                || self.measure_latency
                || self.trace_report.is_some()
                || self.trace_export.is_some()
                || self.convert_namb.is_some()
            {
                return Err(AppError::cli(
                    "--trace needs a live session: it cannot be combined with --check, --list-devices, --bench, --trace-report, --trace-export, --convert-namb, --find-settings or --measure-latency",
                ));
            }
            let capacity = trace_capacity(self.trace_seconds, self.rate, self.period);
            // `capacity.bytes` is always a multiple of 16 * 11 = 176, while
            // 67,108,864 is not a multiple of 176, so equality never happens
            // and `>` is equivalent to `>=`.
            if capacity.bytes > TRACE_LIMIT_BYTES {
                let mib = capacity.bytes.div_ceil(1024 * 1024);
                let max_seconds = (1..=self.trace_seconds)
                    .rev()
                    .find(|seconds| {
                        trace_capacity(*seconds, self.rate, self.period).bytes <= TRACE_LIMIT_BYTES
                    })
                    .unwrap_or(0);
                return Err(AppError::config(format!(
                    "--trace: {} seconds at period {} need {} MiB; the limit is 64 MiB, so use at most {} seconds",
                    self.trace_seconds, self.period, mib, max_seconds
                )));
            }
        }
        if self.namb_layout.is_some() && self.convert_namb.is_none() {
            return Err(AppError::cli("--namb-layout needs --convert-namb"));
        }
        if self.measure_latency {
            for option in &self.given_options {
                if matches!(
                    option.as_str(),
                    "--metrics" | "--metrics-json" | "--input-channel"
                ) {
                    return Err(AppError::cli(format!(
                        "{option} has no effect with --measure-latency"
                    )));
                }
            }
        }
        if let Some(path) = &self.model {
            models::validate_model_path(path)?;
        }
        Ok(())
    }

    fn validate_render(&self) -> Result<()> {
        for option in &self.given_options {
            if cli_options::find(option).is_none_or(|option| !option.renders) {
                return Err(AppError::cli(format!(
                    "{option} has no effect with --render-wav"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Run,
    Check,
    ListDevices,
    Bench,
    RenderWav,
    ConvertNamb,
    TraceReport,
    TraceExport,
    Headless,
    FindSettings,
    MeasureLatency,
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum ParseOutcome {
    Run(Config),
    Help,
    Version,
}

#[cfg(test)]
pub fn parse_from<I>(args: I) -> Result<ParseOutcome>
where
    I: IntoIterator<Item = OsString>,
{
    parse_from_with_base(args, Config::default())
}

#[expect(
    clippy::too_many_lines,
    reason = "one arm per command-line option, kept in one place"
)]
fn parse_args<I>(args: I, mut config: Config) -> Result<ParseOutcome>
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    let base_periods = (config.buffer / config.period.max(1)).clamp(2, 8);
    config.given_options.clear();
    let mut buffer_override: Option<u32> = None;
    let mut periods_override: Option<u32> = None;
    let mut period_override = false;
    let mut index = 0;

    while index < args.len() {
        let raw = &args[index];
        let text = raw
            .to_str()
            .ok_or_else(|| AppError::usage("option names must be UTF-8 (paths may be raw)"))?;

        if text == "-h" || text == "--help" {
            return Ok(ParseOutcome::Help);
        }
        if text == "-V" || text == "--version" {
            return Ok(ParseOutcome::Version);
        }

        let (name, mut inline_value) = match text.split_once('=') {
            Some((name, value)) => (name, Some(OsString::from(value))),
            None => (text, None),
        };

        let Some(option) = cli_options::find(name) else {
            return Err(unknown_option(name));
        };
        if option.value.is_empty() && inline_value.is_some() {
            return Err(AppError::usage(format!("{name} takes no value")));
        }

        let mut take_value = |what: &str| -> Result<OsString> {
            if let Some(value) = inline_value.take() {
                if value.is_empty() {
                    return Err(AppError::usage(format!("empty value for {what}")));
                }
                return Ok(value);
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| AppError::usage(format!("missing value for {what}")))
        };
        config.given_options.push(name.to_string());

        match name {
            "--device" => {
                let value = take_value("--device")?;
                config.device = value
                    .to_str()
                    .ok_or_else(|| AppError::usage("the device name must be UTF-8"))?
                    .to_string();
            }
            "--period" => {
                let value = take_value("--period")?;
                config.period = parse_u32(&value, "--period")?;
                config.cli_overrides.period = true;
                config.cli_overrides.buffer = true;
                period_override = true;
            }
            "--buffer" => {
                let value = take_value("--buffer")?;
                buffer_override = Some(parse_u32(&value, "--buffer")?);
                config.cli_overrides.buffer = true;
            }
            "--periods" => {
                let value = take_value("--periods")?;
                periods_override = Some(parse_u32(&value, "--periods")?);
                config.cli_overrides.buffer = true;
            }
            "--rate" => {
                let value = take_value("--rate")?;
                config.rate = parse_u32(&value, "--rate")?;
            }
            "--input-channel" => {
                let value = take_value("--input-channel")?;
                config.input_channel = parse_u32(&value, "--input-channel")?;
                config.cli_overrides.input_channel = true;
            }
            "--interface-dbu" => {
                let value = take_value("--interface-dbu")?;
                let parsed = value
                    .to_str()
                    .and_then(|v| v.parse::<f32>().ok())
                    .ok_or_else(|| {
                        AppError::usage("--interface-dbu expects a number between -60 and 60")
                    })?;
                config.interface_dbu = parsed;
                config.cli_overrides.interface_dbu = true;
            }
            "--layers" => {
                let value = take_value("--layers")?;
                config.layers = match value.to_str() {
                    Some("all") => 0,
                    text => text
                        .and_then(|text| text.parse().ok())
                        .filter(|layers| *layers != 0)
                        .ok_or_else(|| {
                            AppError::usage("--layers expects a number from 1 to 255, or all")
                        })?,
                };
                config.cli_overrides.layers = true;
            }
            "--rt-priority" => {
                let value = take_value("--rt-priority")?;
                let parsed = value
                    .to_str()
                    .and_then(|v| v.parse::<i32>().ok())
                    .ok_or_else(|| {
                        AppError::usage("--rt-priority expects an integer between 1 and 99")
                    })?;
                config.rt_priority = parsed;
                config.cli_overrides.rt_priority = true;
            }
            "--model" => {
                let value = take_value("--model")?;
                config.model = Some(PathBuf::from(value));
                config.cli_overrides.model = true;
            }
            "--models-dir" => {
                let value = take_value("--models-dir")?;
                config.models_dirs.push(PathBuf::from(value));
                config.cli_overrides.model_search_paths = true;
            }
            "--ir-dir" => {
                let value = take_value("--ir-dir")?;
                config.ir_dirs.push(PathBuf::from(value));
            }
            "--list-devices" => {
                config.list_devices = true;
            }
            "--check" => {
                config.check = true;
            }
            "--json" => {
                config.json = true;
            }
            "--no-rt" => {
                config.no_rt = true;
                config.cli_overrides.no_rt = true;
            }
            "--rt-hardening" => {
                config.rt_hardening = Hardening::On;
                config.cli_overrides.rt_hardening = true;
            }
            "--hardening" => {
                let value = take_value("--hardening")?;
                let parsed = value.to_str().and_then(Hardening::from_name);
                config.rt_hardening =
                    parsed.ok_or_else(|| AppError::usage("--hardening expects auto, on or off"))?;
                config.cli_overrides.rt_hardening = true;
            }
            "--cpu-sleep" => {
                let value = take_value("--cpu-sleep")?;
                let parsed = value.to_str().and_then(CpuSleep::from_name);
                config.cpu_sleep = parsed
                    .ok_or_else(|| AppError::usage("--cpu-sleep expects none, light or deep"))?;
                config.cli_overrides.cpu_sleep = true;
            }
            "--transfer" => {
                let value = take_value("--transfer")?;
                let parsed = value.to_str().and_then(Transfer::from_name);
                config.transfer =
                    parsed.ok_or_else(|| AppError::usage("--transfer expects rw or mmap"))?;
                config.cli_overrides.transfer = true;
            }
            "--engine-log" => {
                let value = take_value("--engine-log")?;
                let level = value.to_str().and_then(crate::engine_log::level_from_name);
                config.engine_log = Some(level.ok_or_else(|| {
                    AppError::usage("--engine-log expects error, warn, info or debug")
                })?);
            }
            "--rt-cpu" => {
                let value = take_value("--rt-cpu")?;
                config.rt_cpu = Some(parse_u32(&value, "--rt-cpu")? as usize);
            }
            "--metrics" => config.metrics = true,
            "--metrics-json" => {
                config.metrics = true;
                config.metrics_json = Some(PathBuf::from(take_value("--metrics-json")?));
            }
            "--trace" => {
                config.trace = Some(PathBuf::from(take_value("--trace")?));
            }
            "--trace-seconds" => {
                let value = take_value("--trace-seconds")?;
                config.trace_seconds = parse_u32(&value, "--trace-seconds")?;
                config.trace_seconds_given = true;
            }
            "--trace-report" => {
                config.trace_report = Some(PathBuf::from(take_value("--trace-report")?));
            }
            "--trace-export" => {
                config.trace_export = Some(PathBuf::from(take_value("--trace-export")?));
            }
            "--convert-namb" => {
                config.convert_namb = Some(PathBuf::from(take_value("--convert-namb")?));
            }
            "--namb-layout" => {
                let value = take_value("--namb-layout")?;
                let layout = value.to_str().and_then(layout_from_name);
                config.namb_layout = Some(layout.ok_or_else(|| {
                    AppError::usage("--namb-layout expects original, lstm or wavenet")
                })?);
            }
            "--bench" => config.bench = true,
            "--bench-json" => {
                config.bench = true;
                config.bench_json = Some(PathBuf::from(take_value("--bench-json")?));
            }
            "--bench-cpu" => {
                let value = take_value("--bench-cpu")?;
                config.bench_cpu = Some(parse_u32(&value, "--bench-cpu")? as usize);
            }
            "--headless" => {
                config.headless = true;
            }
            "--find-settings" => {
                config.find_settings = true;
            }
            "--measure-latency" => {
                config.measure_latency = true;
            }
            "--duration" => {
                let value = take_value("--duration")?;
                config.duration = Some(
                    value
                        .to_str()
                        .and_then(|text| text.parse::<u32>().ok())
                        .ok_or_else(|| {
                            AppError::config("--duration must be between 1 and 86400")
                        })?,
                );
            }
            "--render-wav" => {
                let input = take_value("--render-wav")?;
                let output = take_value("--render-wav")?;
                config.render_wav = Some((PathBuf::from(input), PathBuf::from(output)));
            }
            "--preset" => {
                let value = take_value("--preset")?;
                config.preset = Some(value.to_string_lossy().into_owned());
            }
            "--ir" => {
                let value = take_value("--ir")?;
                config.initial_ir = Some(PathBuf::from(value));
                config.cli_overrides.ir = true;
            }
            "--raw-model-gains" => {
                config.raw_model_gains = true;
            }
            other => return Err(unknown_option(other)),
        }

        index += 1;
    }

    match (buffer_override, periods_override) {
        (Some(_), Some(_)) => return Err(AppError::usage("use --buffer or --periods, not both")),
        (Some(buffer), None) => config.buffer = buffer,
        (None, Some(periods)) => {
            if !(2..=8).contains(&periods) {
                return Err(AppError::config(
                    "the number of periods must be between 2 and 8",
                ));
            }
            config.buffer = config.period.saturating_mul(periods);
        }
        (None, None) => {
            // Keep the historical default of two periods when --period is
            // supplied.  Without it, retain the buffer loaded from settings.
            if period_override {
                config.buffer = config.period.saturating_mul(base_periods);
            }
        }
    }
    Ok(ParseOutcome::Run(config))
}

pub fn parse_from_with_base<I>(args: I, config: Config) -> Result<ParseOutcome>
where
    I: IntoIterator<Item = OsString>,
{
    let mut outcome = parse_args(args, config)?;
    if let ParseOutcome::Run(config) = &mut outcome {
        config.validate()?;
    }
    Ok(outcome)
}

/// Detects help and version using the default configuration, so that callers
/// can answer them without reading settings.  Invalid arguments keep their
/// existing precedence because the same parser runs here.
pub fn detect_help_or_version<I>(args: I) -> Result<Option<ParseOutcome>>
where
    I: IntoIterator<Item = OsString>,
{
    match parse_args(args, Config::default())? {
        ParseOutcome::Help => Ok(Some(ParseOutcome::Help)),
        ParseOutcome::Version => Ok(Some(ParseOutcome::Version)),
        ParseOutcome::Run(_) => Ok(None),
    }
}

/// Detects the modes that only read a file, before settings are loaded.  Those modes
/// use no saved setting, do not open ALSA and do not start the interface, so
/// they must not read `settings.json`.
pub fn detect_standalone<I>(args: I) -> Result<Option<Config>>
where
    I: IntoIterator<Item = OsString>,
{
    match parse_args(args, Config::default())? {
        ParseOutcome::Run(mut config) => {
            if config.render_wav.is_some() {
                // The render mode reads the saved settings and reports its own
                // option conflicts there, so it is not a standalone mode.
                return Ok(None);
            }
            match config.mode()? {
                Mode::TraceReport | Mode::TraceExport | Mode::ConvertNamb => {
                    config.validate()?;
                    Ok(Some(config))
                }
                _ => Ok(None),
            }
        }
        ParseOutcome::Help | ParseOutcome::Version => Ok(None),
    }
}

fn unknown_option(name: &str) -> AppError {
    AppError::usage(format!("unknown option \"{name}\" (see --help)"))
}

fn parse_u32(value: &OsString, option: &str) -> Result<u32> {
    value
        .to_str()
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| AppError::usage(format!("{option} expects a non-negative integer")))
}

/// Rejects `--rt-cpu` combinations that cannot pin the audio thread.
pub fn validate_rt_cpu_flags(
    rt_cpu: Option<usize>,
    rt_hardening: Hardening,
    no_rt: bool,
) -> std::result::Result<(), String> {
    if rt_cpu.is_none() {
        return Ok(());
    }
    if no_rt {
        return Err("--rt-cpu cannot be used with --no-rt.".to_string());
    }
    if rt_hardening == Hardening::Off {
        return Err("--rt-cpu requires --rt-hardening.".to_string());
    }
    Ok(())
}

/// Rejects `--cpu-sleep` where it would do nothing.
pub fn validate_cpu_sleep_flag(
    overrides: CliOverrides,
    hardened: bool,
) -> std::result::Result<(), String> {
    if overrides.cpu_sleep && !hardened {
        return Err("--cpu-sleep requires --rt-hardening.".to_string());
    }
    Ok(())
}

pub fn help_text() -> String {
    format!(
        "\
nam-tui {version} — NAM guitar processor, straight to ALSA

USAGE: nam-tui [--device <CARD>] [OPTIONS]

OPTIONS:
{options}
Saved settings (settings.json) replace these defaults; options given on the
command line replace both for this session and are not saved, except --device.

Default models: ~/.local/share/nam/models
Default IRs: $XDG_DATA_HOME/nam/irs (by default ~/.local/share/nam/irs)
Settings: $XDG_CONFIG_HOME/nam-tui/settings.json
          (or ~/.config/nam-tui/settings.json)
Presets: $XDG_CONFIG_HOME/nam-tui/presets
         (or ~/.config/nam-tui/presets)
nam-tui talks to ALSA directly; no sound server
(JACK, PipeWire, PulseAudio) is involved.
",
        version = crate::version::display(),
        options = cli_options::options_help(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Config> {
        match parse_from(args.iter().map(OsString::from))? {
            ParseOutcome::Run(config) => Ok(config),
            other => panic!("unexpected parse outcome: {other:?}"),
        }
    }

    #[test]
    fn defaults_are_valid() {
        let config = parse(&[]).expect("defaults");
        assert_eq!(config.device, DEFAULT_DEVICE);
        assert_eq!(config.period, DEFAULT_PERIOD);
        assert_eq!(config.buffer, DEFAULT_BUFFER);
        assert_eq!(config.rate, DEFAULT_RATE);
        assert_eq!(config.buffer_frames(), 256);
    }

    #[test]
    fn parses_values_and_repeated_dirs() {
        let model_path = std::env::temp_dir().join(format!(
            "nam-tui-cli-test-{}-{}.nam",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::write(&model_path, b"x").expect("write model placeholder");
        let model_text = model_path.to_string_lossy().into_owned();
        let config = parse(&[
            "--device",
            "hw:1,0",
            "--period=64",
            "--periods",
            "3",
            "--model",
            &model_text,
            "--models-dir",
            "/models/a",
            "--models-dir=/models/b",
            "--ir-dir",
            "/irs/a",
            "--input-channel",
            "1",
            "--no-rt",
            "--rt-priority",
            "55",
        ])
        .expect("config");
        assert_eq!(config.device, "hw:1,0");
        assert_eq!(config.period, 64);
        assert_eq!(config.buffer, 192);
        assert_eq!(config.buffer_frames(), 192);
        assert_eq!(config.model.as_deref(), Some(model_path.as_path()));
        assert_eq!(config.models_dirs.len(), 2);
        assert_eq!(config.ir_dirs, vec![PathBuf::from("/irs/a")]);
        assert_eq!(config.input_channel, 1);
        assert!(config.no_rt);
        assert_eq!(config.rt_priority, 55);
        std::fs::remove_file(&model_path).expect("cleanup");
    }

    #[test]
    fn settings_base_keeps_buffer_unless_cli_overrides_it() {
        let base = Config {
            period: 128,
            buffer: 384,
            ..Config::default()
        };
        let config = match parse_from_with_base(std::iter::empty::<OsString>(), base).expect("base")
        {
            ParseOutcome::Run(config) => config,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(config.buffer, 384);
        let base = Config {
            period: 128,
            buffer: 384,
            ..Config::default()
        };
        let config =
            match parse_from_with_base([OsString::from("--period"), OsString::from("256")], base)
                .expect("period")
            {
                ParseOutcome::Run(config) => config,
                other => panic!("unexpected {other:?}"),
            };
        assert_eq!(config.buffer, 768);
    }

    #[test]
    fn engine_log_takes_four_names() {
        use log::LevelFilter::{Debug, Error, Info, Warn};
        assert_eq!(parse(&[]).expect("defaults").engine_log, None);
        for (name, level) in [
            ("error", Error),
            ("warn", Warn),
            ("info", Info),
            ("debug", Debug),
        ] {
            let config = parse(&["--engine-log", name]).expect(name);
            assert_eq!(config.engine_log, Some(level));
        }
        for other in ["off", "INFO", "trace"] {
            let error = parse(&["--engine-log", other]).expect_err(other);
            let expected = "--engine-log expects error, warn, info or debug";
            assert!(error.to_string().contains(expected), "{error}");
        }
    }

    #[test]
    fn cpu_sleep_takes_three_names_and_needs_hardening() {
        for (name, sleep) in [
            ("none", CpuSleep::None),
            ("light", CpuSleep::Light),
            ("deep", CpuSleep::Deep),
        ] {
            let config = parse(&["--cpu-sleep", name]).expect(name);
            assert_eq!(config.cpu_sleep, sleep);
            assert!(config.cli_overrides.cpu_sleep);
            assert_eq!(validate_cpu_sleep_flag(config.cli_overrides, true), Ok(()));
            let refused = Err("--cpu-sleep requires --rt-hardening.".to_string());
            assert_eq!(
                validate_cpu_sleep_flag(config.cli_overrides, false),
                refused
            );
        }
        assert_eq!(
            validate_cpu_sleep_flag(CliOverrides::default(), false),
            Ok(())
        );
        let error = parse(&["--cpu-sleep", "C1"]).expect_err("C1");
        assert!(error
            .to_string()
            .contains("--cpu-sleep expects none, light or deep"));
    }

    #[test]
    fn transfer_takes_rw_or_mmap() {
        for (name, transfer) in [("rw", Transfer::Rw), ("mmap", Transfer::Mmap)] {
            let config = parse(&["--transfer", name]).expect(name);
            assert_eq!(config.transfer, transfer);
            assert!(config.cli_overrides.transfer);
        }
        let error = parse(&["--transfer", "dma"]).expect_err("dma");
        assert!(error.to_string().contains("--transfer expects rw or mmap"));
    }

    #[test]
    fn parses_rt_hardening_flag() {
        let config = parse(&["--rt-hardening"]).expect("hardening");
        assert_eq!(config.rt_hardening, Hardening::On);
        assert!(config.cli_overrides.rt_hardening);
        assert!(!config.no_rt);
    }

    #[test]
    fn hardening_takes_auto_on_or_off_and_is_automatic_by_default() {
        let config = parse(&[]).expect("no option");
        assert_eq!(config.rt_hardening, Hardening::Auto);
        assert!(!config.cli_overrides.rt_hardening);
        for mode in [Hardening::Auto, Hardening::On, Hardening::Off] {
            let config = parse(&["--hardening", &mode.label().to_lowercase()]).expect("mode");
            assert_eq!(config.rt_hardening, mode);
            assert!(config.cli_overrides.rt_hardening);
        }
        let error = parse(&["--hardening", "maybe"]).expect_err("maybe");
        assert!(error
            .to_string()
            .contains("--hardening expects auto, on or off"));
    }

    #[test]
    fn parses_rt_cpu() {
        let config = parse(&["--rt-cpu", "3"]).expect("rt cpu");
        assert_eq!(config.rt_cpu, Some(3));
        let config = parse(&["--rt-cpu=0"]).expect("rt cpu zero");
        assert_eq!(config.rt_cpu, Some(0));
        let error = parse(&["--rt-cpu", "-1"]).expect_err("negative cpu");
        assert!(error.to_string().contains("--rt-cpu"));
    }

    #[test]
    fn layers_are_a_number_or_all_of_them() {
        for (value, layers) in [("1", 1), ("255", 255), ("all", 0)] {
            let config = parse(&["--layers", value]).expect(value);
            assert_eq!(config.layers, layers);
            assert!(config.cli_overrides.layers);
        }
        for value in ["0", "256", "-1", "few"] {
            let error = parse(&["--layers", value]).expect_err(value);
            assert_eq!(
                error.to_string(),
                "Invalid option: --layers expects a number from 1 to 255, or all"
            );
        }
        for mode in ["--bench", "--headless", "--measure-latency"] {
            parse(&["--layers", "3", mode]).expect(mode);
        }
        parse(&["--layers", "3", "--render-wav", "in.wav", "out.wav"]).expect("render");
        assert_eq!(
            parse(&["--layers", "3", "--check"])
                .expect_err("no model plays")
                .to_string(),
            "--layers only works with a session, --render-wav or --bench"
        );
    }

    #[test]
    fn converting_a_model_is_a_mode_of_its_own() {
        let config = parse(&["--convert-namb", "amp.nam"]).expect("conversion");
        assert_eq!(config.mode().expect("mode"), Mode::ConvertNamb);
        assert_eq!(config.convert_namb, Some(PathBuf::from("amp.nam")));
        parse(&["--convert-namb", "amp.nam", "--bench"]).expect_err("two modes");
        assert_eq!(config.namb_layout, None);
        for (name, layout) in [
            ("original", WeightsLayout::Original),
            ("lstm", WeightsLayout::GateMajorLstm),
            ("wavenet", WeightsLayout::Interleaved4WaveNet),
        ] {
            let config = parse(&["--convert-namb", "amp.nam", "--namb-layout", name]);
            assert_eq!(config.expect("layout").namb_layout, Some(layout));
        }
        for (arguments, expected) in [
            (
                &["--convert-namb", "amp.nam", "--namb-layout", "fast"][..],
                "--namb-layout expects original, lstm or wavenet",
            ),
            (
                &["--namb-layout", "lstm"][..],
                "--namb-layout needs --convert-namb",
            ),
        ] {
            let error = parse(arguments).expect_err("refused").to_string();
            assert!(error.contains(expected), "{error}");
        }
        let arguments = ["--convert-namb", "amp.nam"].map(OsString::from);
        let standalone = detect_standalone(arguments).expect("arguments");
        assert!(standalone.is_some(), "it does not need the settings");
    }

    #[test]
    fn parses_interface_dbu_and_marks_the_override() {
        let config = parse(&["--interface-dbu", "18.5"]).expect("interface level");
        assert_eq!(config.interface_dbu, 18.5);
        assert!(config.cli_overrides.interface_dbu);
        for (value, expected) in [("-60", -60.0), ("60", 60.0), ("0", 0.0)] {
            let config = parse(&["--interface-dbu", value]).expect(value);
            assert_eq!(config.interface_dbu, expected, "{value}");
        }
        let error = parse(&["--interface-dbu", "abc"]).expect_err("unreadable level");
        assert_eq!(
            error.to_string(),
            "Invalid option: --interface-dbu expects a number between -60 and 60"
        );
        for value in ["-60.1", "60.1", "NaN", "inf", "-inf"] {
            let error = parse(&["--interface-dbu", value]).expect_err(value);
            assert_eq!(
                error.to_string(),
                "Invalid configuration: the interface level must be between -60 and 60 dBu",
                "{value}"
            );
        }
    }

    #[test]
    fn rt_cpu_flag_combinations() {
        use Hardening::{Auto, Off, On};
        assert_eq!(validate_rt_cpu_flags(None, Off, false), Ok(()));
        assert_eq!(
            validate_rt_cpu_flags(Some(3), Off, false),
            Err("--rt-cpu requires --rt-hardening.".to_string())
        );
        assert_eq!(validate_rt_cpu_flags(Some(3), On, false), Ok(()));
        assert_eq!(validate_rt_cpu_flags(Some(3), Auto, false), Ok(()));
        for hardening in [Off, On, Auto] {
            assert_eq!(
                validate_rt_cpu_flags(Some(3), hardening, true),
                Err("--rt-cpu cannot be used with --no-rt.".to_string())
            );
        }
    }

    #[test]
    fn help_documents_rt_cpu() {
        let help = help_text();
        assert!(help.contains("--rt-cpu N"));
        assert!(help.contains(
            "Pin the audio thread to CPU N instead of letting the\n                      engine choose one (not with --hardening off)"
        ));
    }

    #[test]
    fn help_and_version_inline_values_are_unknown_options() {
        for argument in ["--help=1", "-h=x", "--version=1", "-V=x"] {
            let error = parse_from([OsString::from(argument)]).expect_err(argument);
            assert!(
                error.to_string().contains("unknown option"),
                "{argument}: {error}"
            );
        }
    }

    #[test]
    fn options_without_values_refuse_an_inline_value() {
        for (argument, option) in [
            ("--raw-model-gains=no", "--raw-model-gains"),
            ("--no-rt=yes", "--no-rt"),
            ("--check=1", "--check"),
            ("--list-devices=1", "--list-devices"),
            ("--json=1", "--json"),
            ("--rt-hardening=1", "--rt-hardening"),
            ("--metrics=1", "--metrics"),
            ("--bench=1", "--bench"),
        ] {
            let error = parse(&[argument]).expect_err(argument);
            assert_eq!(
                error.to_string(),
                format!("Invalid option: {option} takes no value")
            );
        }
        let config = parse(&["--period=64"]).expect("period");
        assert_eq!(config.period, 64);
    }

    #[test]
    fn one_mode_is_selected() {
        assert_eq!(parse(&[]).expect("run").mode().expect("mode"), Mode::Run);
        assert_eq!(
            parse(&["--check"]).expect("check").mode().expect("mode"),
            Mode::Check
        );
        assert_eq!(
            parse(&["--list-devices"])
                .expect("list")
                .mode()
                .expect("mode"),
            Mode::ListDevices
        );
        assert_eq!(
            parse(&["--bench"]).expect("bench").mode().expect("mode"),
            Mode::Bench
        );
        assert_eq!(
            parse(&["--trace-report", "t.tsv"])
                .expect("report")
                .mode()
                .expect("mode"),
            Mode::TraceReport
        );
        assert_eq!(
            parse(&["--trace-export", "t.tsv"])
                .expect("export")
                .mode()
                .expect("mode"),
            Mode::TraceExport
        );
    }

    #[test]
    fn combined_modes_are_rejected() {
        for arguments in [
            &["--check", "--bench"][..],
            &["--list-devices", "--bench"][..],
            &["--check", "--list-devices"][..],
            &["--check", "--list-devices", "--bench"][..],
            &["--trace-report", "t.tsv", "--trace-export", "t.tsv"][..],
            &["--check", "--trace-report", "t.tsv"][..],
            &["--list-devices", "--trace-report", "t.tsv"][..],
            &["--bench", "--trace-report", "t.tsv"][..],
            &["--check", "--trace-export", "t.tsv"][..],
            &["--list-devices", "--trace-export", "t.tsv"][..],
            &["--bench", "--trace-export", "t.tsv"][..],
        ] {
            let error = parse(arguments).expect_err("combined modes");
            assert_eq!(
                error.to_string(),
                "Invalid option: choose one of --check, --list-devices, --bench, --trace-report, --trace-export, --render-wav, --convert-namb, --headless, --find-settings and --measure-latency"
            );
        }
    }

    #[test]
    fn headless_is_a_mode_of_its_own() {
        let config = parse(&["--headless"]).expect("headless");
        assert_eq!(format!("{:?}", config.mode().expect("mode")), "Headless");
    }

    #[test]
    fn headless_excludes_every_other_mode() {
        for arguments in [
            &["--headless", "--check"][..],
            &["--headless", "--list-devices"][..],
            &["--headless", "--bench"][..],
            &["--headless", "--trace-report", "t.tsv"][..],
            &["--headless", "--trace-export", "t.tsv"][..],
            &["--check", "--headless"][..],
        ] {
            let error = parse(arguments).expect_err("combined modes");
            assert_eq!(
                error.to_string(),
                "Invalid option: choose one of --check, --list-devices, --bench, --trace-report, --trace-export, --render-wav, --convert-namb, --headless, --find-settings and --measure-latency"
            );
        }
        let error = parse(&["--headless", "--render-wav", "in.wav", "out.wav"])
            .expect_err("headless with render");
        assert_eq!(
            error.to_string(),
            "--headless has no effect with --render-wav"
        );
    }

    #[test]
    fn duration_needs_headless() {
        let error = parse(&["--duration", "5"]).expect_err("duration alone");
        assert_eq!(error.to_string(), "--duration only works with --headless");
    }

    #[test]
    fn duration_bounds_are_checked() {
        for value in ["1", "86400"] {
            let config = parse(&["--headless", "--duration", value]).expect(value);
            assert_eq!(format!("{:?}", config.mode().expect("mode")), "Headless");
        }
        for value in ["0", "86401", "abc", "-1"] {
            let error = parse(&["--headless", "--duration", value]).expect_err(value);
            assert_eq!(
                error.to_string(),
                "Invalid configuration: --duration must be between 1 and 86400"
            );
        }
    }

    #[test]
    fn headless_accepts_metrics_json_and_trace() {
        let config = parse(&["--headless", "--metrics-json", "m.json"]).expect("metrics");
        assert_eq!(format!("{:?}", config.mode().expect("mode")), "Headless");
        let config = parse(&["--headless", "--trace", "t.tsv"]).expect("trace");
        assert_eq!(format!("{:?}", config.mode().expect("mode")), "Headless");
    }

    #[test]
    fn help_documents_headless_after_rt_cpu() {
        let help = help_text();
        let expected = concat!(
            "  --rt-cpu N          Pin the audio thread to CPU N instead of letting the\n",
            "                      engine choose one (not with --hardening off)\n",
            "  --headless          Run the session without the interface; stop with Ctrl-C\n",
            "  --duration N        With --headless, stop after N seconds (1-86400)\n",
            "  --find-settings     Find the smallest period your card keeps, then offer to\n",
            "                      save it (needs the card, 5 to 15 minutes)\n",
            "  --measure-latency   Measure the latency from input 1 to output 1, with two\n",
            "                      cables (needs the card, about a minute)\n",
        );
        assert!(help.contains(expected), "{help}");
        let position = help.find(expected).expect("headless help block");
        assert!(
            help[position + expected.len()..].starts_with("  --rt-priority N"),
            "{help}"
        );
    }

    #[test]
    fn find_settings_is_a_mode_of_its_own() {
        let config = parse(&["--find-settings"]).expect("find settings");
        assert!(config.find_settings);
        assert_eq!(
            format!("{:?}", config.mode().expect("mode")),
            "FindSettings"
        );
    }

    #[test]
    fn find_settings_excludes_every_other_mode() {
        for arguments in [
            &["--find-settings", "--check"][..],
            &["--find-settings", "--list-devices"][..],
            &["--find-settings", "--bench"][..],
            &["--find-settings", "--trace-report", "t.tsv"][..],
            &["--find-settings", "--trace-export", "t.tsv"][..],
            &["--find-settings", "--headless"][..],
            &["--check", "--find-settings"][..],
        ] {
            let error = parse(arguments).expect_err("combined modes");
            assert_eq!(
                error.to_string(),
                "Invalid option: choose one of --check, --list-devices, --bench, --trace-report, --trace-export, --render-wav, --convert-namb, --headless, --find-settings and --measure-latency"
            );
        }
    }

    #[test]
    fn find_settings_refuses_trace_with_the_existing_message() {
        let error = parse(&["--find-settings", "--trace", "t.tsv"]).expect_err("trace");
        assert_eq!(
            error.to_string(),
            "--trace needs a live session: it cannot be combined with --check, --list-devices, --bench, --trace-report, --trace-export, --convert-namb, --find-settings or --measure-latency"
        );
    }

    #[test]
    fn find_settings_takes_no_inline_value() {
        let error = parse(&["--find-settings=1"]).expect_err("inline value");
        assert_eq!(
            error.to_string(),
            "Invalid option: --find-settings takes no value"
        );
    }

    #[test]
    fn find_settings_takes_the_session_options() {
        let config = parse(&[
            "--find-settings",
            "--device",
            "hw:1,0",
            "--interface-dbu",
            "18",
        ])
        .expect("find settings options");
        assert_eq!(config.device, "hw:1,0");
        assert_eq!(config.interface_dbu, 18.0);
        assert_eq!(
            format!("{:?}", config.mode().expect("mode")),
            "FindSettings"
        );
    }

    #[test]
    fn measure_latency_is_a_mode_of_its_own() {
        let config = parse(&["--measure-latency"]).expect("measure latency");
        assert!(config.measure_latency);
        assert_eq!(
            format!("{:?}", config.mode().expect("mode")),
            "MeasureLatency"
        );
    }

    #[test]
    fn measure_latency_excludes_every_other_mode() {
        for arguments in [
            &["--measure-latency", "--check"][..],
            &["--measure-latency", "--list-devices"][..],
            &["--measure-latency", "--bench"][..],
            &["--measure-latency", "--trace-report", "t.tsv"][..],
            &["--measure-latency", "--trace-export", "t.tsv"][..],
            &["--measure-latency", "--headless"][..],
            &["--measure-latency", "--find-settings"][..],
            &["--check", "--measure-latency"][..],
        ] {
            let error = parse(arguments).expect_err("combined modes");
            assert_eq!(
                error.to_string(),
                "Invalid option: choose one of --check, --list-devices, --bench, --trace-report, --trace-export, --render-wav, --convert-namb, --headless, --find-settings and --measure-latency"
            );
        }
        let error = parse(&["--measure-latency", "--render-wav", "in.wav", "out.wav"])
            .expect_err("measure latency with render");
        assert_eq!(
            error.to_string(),
            "--measure-latency has no effect with --render-wav"
        );
    }

    #[test]
    fn measure_latency_refuses_trace_with_the_existing_message() {
        let error = parse(&["--measure-latency", "--trace", "t.tsv"]).expect_err("trace");
        assert_eq!(
            error.to_string(),
            "--trace needs a live session: it cannot be combined with --check, --list-devices, --bench, --trace-report, --trace-export, --convert-namb, --find-settings or --measure-latency"
        );
    }

    #[test]
    fn measure_latency_refuses_options_it_ignores() {
        for (arguments, option) in [
            (&["--measure-latency", "--metrics"][..], "--metrics"),
            (
                &["--measure-latency", "--metrics-json", "m.json"][..],
                "--metrics-json",
            ),
            (
                &["--measure-latency", "--input-channel", "1"][..],
                "--input-channel",
            ),
        ] {
            let error = parse(arguments).expect_err(option);
            assert_eq!(
                error.to_string(),
                format!("{option} has no effect with --measure-latency")
            );
        }
    }

    #[test]
    fn measure_latency_accepts_a_saved_input_channel() {
        let base = Config {
            input_channel: 1,
            ..Config::default()
        };
        let config = match parse_from_with_base([OsString::from("--measure-latency")], base)
            .expect("measure latency with a saved input channel")
        {
            ParseOutcome::Run(config) => config,
            other => panic!("unexpected {other:?}"),
        };
        assert!(config.measure_latency);
        assert_eq!(config.input_channel, 1);
    }

    #[test]
    fn measure_latency_takes_no_inline_value() {
        let error = parse(&["--measure-latency=1"]).expect_err("inline value");
        assert_eq!(
            error.to_string(),
            "Invalid option: --measure-latency takes no value"
        );
    }

    #[test]
    fn help_documents_measure_latency_after_find_settings() {
        let help = help_text();
        let expected = concat!(
            "  --find-settings     Find the smallest period your card keeps, then offer to\n",
            "                      save it (needs the card, 5 to 15 minutes)\n",
            "  --measure-latency   Measure the latency from input 1 to output 1, with two\n",
            "                      cables (needs the card, about a minute)\n",
        );
        assert!(help.contains(expected), "{help}");
        let position = help.find(expected).expect("measure latency help block");
        assert!(
            help[position + expected.len()..].starts_with("  --rt-priority N"),
            "{help}"
        );
    }

    #[test]
    fn help_documents_find_settings_between_duration_and_rt_priority() {
        let help = help_text();
        assert!(help.contains(
            "  --duration N        With --headless, stop after N seconds (1-86400)\n  --find-settings     Find the smallest period your card keeps, then offer to\n                      save it (needs the card, 5 to 15 minutes)\n  --measure-latency   Measure the latency from input 1 to output 1, with two\n                      cables (needs the card, about a minute)\n  --rt-priority N"
        ), "{help}");
    }

    #[test]
    fn messages_are_honest() {
        let error = parse(&["--period", "x"]).expect_err("bad period");
        assert_eq!(
            error.to_string(),
            "Invalid option: --period expects a non-negative integer"
        );
        let error = parse(&["--device", "default"]).expect_err("bad device");
        assert_eq!(
            error.to_string(),
            "Invalid configuration: the device must be an ALSA hardware PCM, such as hw:CARD=U192k,DEV=0 or hw:1,0 (see --list-devices)"
        );
        let error = parse(&["--json"]).expect_err("json without check");
        assert_eq!(error.to_string(), "--json is only valid with --check");
    }

    #[test]
    fn help_documents_new_option_text() {
        let help = help_text();
        assert!(help.contains(
            "  --period N          Period in frames (default: 128, max 1024);\n                      the buffer keeps its number of periods"
        ));
        assert!(help.contains("  --input-channel N   Captured input channel, 0-31 (default: 0)"));
        assert!(help.contains(
            "  --metrics-json PATH Enable timers and write a JSON snapshot\n                      (implies --metrics)"
        ));
        assert!(help.contains(
            "  --bench-json PATH   Write the benchmark result as JSON (implies --bench)"
        ));
        assert!(help.contains(
            "Saved settings (settings.json) replace these defaults; options given on the\ncommand line replace both for this session and are not saved, except --device.\n\nDefault models:"
        ));
    }

    #[test]
    fn help_documents_interface_level_after_input_channel() {
        let help = help_text();
        assert!(help.contains(
            "  --input-channel N   Captured input channel, 0-31 (default: 0)\n  --interface-dbu DB  Your interface's input level at 0 dBFS, in dBu, for the\n                      model's input calibration (-60 to 60, default: 12)\n"
        ));
    }

    #[test]
    fn help_lines_fit_eighty_columns() {
        for line in help_text().lines() {
            assert!(
                line.chars().count() <= 80,
                "{} columns: {line}",
                line.chars().count()
            );
        }
    }

    #[test]
    fn json_options_imply_their_modes() {
        let config = parse(&["--metrics-json", "/tmp/metrics.json"]).expect("metrics json");
        assert!(config.metrics);
        let config = parse(&["--bench-json", "/tmp/bench.json"]).expect("bench json");
        assert!(config.bench);
    }

    #[test]
    fn parses_trace_options() {
        let config = parse(&["--trace", "trace.tsv"]).expect("trace");
        assert_eq!(config.trace, Some(PathBuf::from("trace.tsv")));
        assert_eq!(config.trace_seconds, 10);
        assert!(!config.trace_seconds_given);
        let config =
            parse(&["--trace", "trace.tsv", "--trace-seconds", "5"]).expect("trace seconds");
        assert_eq!(config.trace_seconds, 5);
        assert!(config.trace_seconds_given);
    }

    #[test]
    fn trace_options_are_validated() {
        let error = parse(&["--trace", "t.tsv", "--trace-seconds", "0"]).expect_err("range low");
        assert_eq!(
            error.to_string(),
            "Invalid configuration: --trace-seconds must be between 1 and 300"
        );
        let error = parse(&["--trace", "t.tsv", "--trace-seconds", "301"]).expect_err("range high");
        assert_eq!(
            error.to_string(),
            "Invalid configuration: --trace-seconds must be between 1 and 300"
        );
        let error = parse(&["--trace-seconds", "5"]).expect_err("needs trace");
        assert_eq!(error.to_string(), "--trace-seconds needs --trace");
        let error = parse(&["--trace", "t.tsv", "--metrics"]).expect_err("metrics");
        assert_eq!(
            error.to_string(),
            "--trace cannot be combined with --metrics or --metrics-json"
        );
        for argument in ["--check", "--list-devices", "--bench", "--find-settings"] {
            let error = parse(&["--trace", "t.tsv", argument]).expect_err(argument);
            assert_eq!(
                error.to_string(),
                "--trace needs a live session: it cannot be combined with --check, --list-devices, --bench, --trace-report, --trace-export, --convert-namb, --find-settings or --measure-latency"
            );
        }
        for argument in ["--trace-report", "--trace-export"] {
            let error = parse(&["--trace", "t.tsv", argument, "t.tsv"]).expect_err(argument);
            assert_eq!(
                error.to_string(),
                "--trace needs a live session: it cannot be combined with --check, --list-devices, --bench, --trace-report, --trace-export, --convert-namb, --find-settings or --measure-latency"
            );
        }
        let error = parse(&[
            "--trace",
            "t.tsv",
            "--period",
            "8",
            "--trace-seconds",
            "300",
        ])
        .expect_err("capacity");
        assert_eq!(
            error.to_string(),
            "Invalid configuration: --trace: 300 seconds at period 8 need 303 MiB; the limit is 64 MiB, so use at most 63 seconds"
        );
    }

    #[test]
    fn help_documents_trace() {
        let help = help_text();
        assert!(help
            .contains("  --trace PATH        Record when each stage of each block ends, as TSV"));
        assert!(help.contains(
            "  --trace-seconds N   How long --trace records (1-300, default: 10); at most\n                      64 MiB of trace: longer is refused at small periods"
        ));
        assert!(help.contains("  --trace-report PATH Print the summary of a --trace file"));
        assert!(
            help.contains("  --trace-export PATH Write a --trace file as Perfetto JSON to stdout")
        );
    }

    #[test]
    fn parses_trace_reading_options() {
        let config = parse(&["--trace-report", "trace.tsv"]).expect("report");
        assert_eq!(config.trace_report, Some(PathBuf::from("trace.tsv")));
        assert_eq!(config.trace_export, None);
        let config = parse(&["--trace-export=trace.tsv"]).expect("export");
        assert_eq!(config.trace_export, Some(PathBuf::from("trace.tsv")));
        assert_eq!(config.trace_report, None);
    }

    #[test]
    fn parses_check_flag() {
        let config = parse(&["--check"]).expect("check");
        assert!(config.check);
        assert!(!config.list_devices);
    }

    #[test]
    fn json_requires_check() {
        let error = parse(&["--json"]).expect_err("json without check");
        assert_eq!(error.to_string(), "--json is only valid with --check");
        let config = parse(&["--check", "--json"]).expect("json with check");
        assert!(config.check);
        assert!(config.json);
    }

    #[test]
    fn help_documents_json() {
        assert!(help_text().contains("With --check, print the report as JSON on stdout"));
    }

    #[test]
    fn bench_cpu_requires_bench() {
        let error = parse(&["--bench-cpu", "2"]).expect_err("bench cpu without bench");
        assert_eq!(error.to_string(), "--bench-cpu is only valid with --bench");
    }

    #[test]
    fn parses_buffer_and_keeps_two_periods_with_period_only() {
        let config = parse(&["--buffer", "512"]).expect("buffer");
        assert_eq!(config.buffer, 512);
        let config = parse(&["--period", "256"]).expect("period");
        assert_eq!(config.buffer, 512);
        let error = parse(&["--buffer", "512", "--periods", "2"]).expect_err("conflict");
        assert!(error.to_string().contains("buffer"));
        let error = parse(&["--period", "256", "--buffer", "256"]).expect_err("too small");
        assert!(error.to_string().contains("two periods"));
    }

    #[test]
    fn rejects_software_devices() {
        let error = parse(&["--device", "default"]).expect_err("must fail");
        assert!(error.to_string().contains("hw:"));
    }

    #[test]
    fn rejects_unsupported_rate() {
        let error = parse(&["--rate", "44100"]).expect_err("must fail");
        assert!(error.to_string().contains("48000"));
    }

    #[test]
    fn rejects_excessive_period() {
        let error = parse(&["--period", "2048"]).expect_err("must fail");
        assert!(error.to_string().contains("1024"));
    }

    #[test]
    fn rejects_single_period() {
        let error = parse(&["--periods", "1"]).expect_err("must fail");
        assert!(error.to_string().contains('2'));
    }

    #[test]
    fn validate_accepts_1024_frames_and_rejects_1025() {
        let mut config = Config {
            period: 1024,
            buffer: 2048,
            ..Config::default()
        };
        config.validate().expect("period 1024 is accepted");
        config.period = 1025;
        let error = config.validate().expect_err("period 1025 is rejected");
        assert!(error.to_string().contains("maximum block size"), "{error}");
    }

    #[test]
    fn validate_accepts_eight_periods_and_rejects_the_next_frame() {
        let mut config = Config {
            period: 128,
            buffer: 1024,
            ..Config::default()
        };
        config.validate().expect("buffer 1024 is accepted");
        config.buffer = 1025;
        let error = config.validate().expect_err("buffer 1025 is rejected");
        assert!(
            error.to_string().contains("must not exceed eight periods"),
            "{error}"
        );
    }

    #[test]
    fn validate_accepts_channel_31_and_rejects_32() {
        let mut config = Config {
            input_channel: 31,
            ..Config::default()
        };
        config.validate().expect("channel 31 is accepted");
        config.input_channel = 32;
        let error = config.validate().expect_err("channel 32 is rejected");
        assert!(error.to_string().contains("between 0 and 31"), "{error}");
    }

    #[test]
    fn validate_accepts_63_trace_seconds_at_period_8_and_rejects_64() {
        let mut config = Config {
            period: 8,
            buffer: 16,
            trace: Some(PathBuf::from("trace.tsv")),
            trace_seconds: 63,
            trace_seconds_given: true,
            ..Config::default()
        };
        config.validate().expect("63 seconds fit the limit");
        config.trace_seconds = 64;
        let error = config.validate().expect_err("64 seconds exceed the limit");
        assert!(error.to_string().contains("at most 63 seconds"), "{error}");
    }

    #[test]
    fn validate_canonicalizes_every_device_form() {
        for (input, expected) in [
            ("4", "hw:4,0"),
            ("4,1", "hw:4,1"),
            ("U192k", "hw:CARD=U192k,DEV=0"),
            ("hw:U192k,1", "hw:CARD=U192k,DEV=1"),
            ("hw:4", "hw:4,0"),
            ("hw:CARD=U192k,DEV=0", "hw:CARD=U192k,DEV=0"),
            ("hw:1,0,0", "hw:1,0,0"),
        ] {
            let mut config = Config {
                device: input.to_string(),
                ..Config::default()
            };
            config.validate().unwrap_or_else(|error| {
                panic!("{input:?} was refused: {error}");
            });
            assert_eq!(config.device, expected, "input {input:?}");
        }
    }

    #[test]
    fn help_and_version() {
        assert!(matches!(
            parse_from([OsString::from("--help")]).expect("help"),
            ParseOutcome::Help
        ));
        assert!(matches!(
            parse_from([OsString::from("-V")]).expect("version"),
            ParseOutcome::Version
        ));
    }

    #[test]
    fn render_wav_is_a_mode_of_its_own() {
        let config = parse(&["--render-wav", "in.wav", "out.wav"]).expect("render mode");
        assert_eq!(config.mode().expect("mode"), Mode::RenderWav);
        assert_eq!(
            config.render_wav,
            Some((PathBuf::from("in.wav"), PathBuf::from("out.wav")))
        );
        let config = parse(&["--render-wav=in.wav", "out.wav"]).expect("inline input");
        assert_eq!(
            config.render_wav,
            Some((PathBuf::from("in.wav"), PathBuf::from("out.wav")))
        );
    }

    #[test]
    fn render_wav_refuses_every_option_that_does_not_apply() {
        for arguments in [
            &["--device", "hw:0,0"][..],
            &["--buffer", "512"][..],
            &["--periods", "3"][..],
            &["--no-rt"][..],
            &["--rt-hardening"][..],
            &["--rt-cpu", "3"][..],
            &["--rt-priority", "55"][..],
            &["--metrics"][..],
            &["--metrics-json", "/tmp/metrics.json"][..],
            &["--trace", "/tmp/trace.tsv"][..],
            &["--trace-seconds", "5"][..],
            &["--bench"][..],
            &["--bench-json", "/tmp/bench.json"][..],
            &["--bench-cpu", "2"][..],
            &["--check"][..],
            &["--list-devices"][..],
            &["--trace-report", "t.tsv"][..],
            &["--trace-export", "t.tsv"][..],
            &["--json"][..],
        ] {
            let option = arguments[0];
            let mut args = vec!["--render-wav", "in.wav", "out.wav"];
            args.extend_from_slice(arguments);
            let error = parse(&args).expect_err(option);
            assert_eq!(
                error.to_string(),
                format!("{option} has no effect with --render-wav")
            );
        }
    }

    #[test]
    fn ir_is_for_the_modes_that_play() {
        for args in [
            &[][..],
            &["--headless"][..],
            &["--find-settings"][..],
            &["--measure-latency"][..],
        ] {
            let mut args = args.to_vec();
            args.extend(["--ir", "/tmp/ir.wav"]);
            let config = parse(&args).expect("--ir");
            assert_eq!(config.initial_ir, Some(PathBuf::from("/tmp/ir.wav")));
            assert!(config.cli_overrides.ir);
        }
        for mode in ["--check", "--list-devices", "--bench"] {
            let error = parse(&[mode, "--ir", "/tmp/ir.wav"]).expect_err(mode);
            assert_eq!(
                error.to_string(),
                "--ir only works with a session or --render-wav"
            );
        }
    }

    #[test]
    fn preset_and_raw_gains_need_render_wav() {
        for args in [&["--preset", "clean"][..], &["--raw-model-gains"][..]] {
            let error = parse(args).expect_err(args[0]);
            assert_eq!(
                error.to_string(),
                "--preset and --raw-model-gains only work with --render-wav"
            );
        }
    }

    #[test]
    fn render_wav_accepts_its_own_options_and_the_host_rate() {
        let config = parse(&[
            "--render-wav",
            "in.wav",
            "out.wav",
            "--rate",
            "48000",
            "--preset",
            "clean",
            "--ir",
            "/tmp/ir.wav",
            "--raw-model-gains",
            "--models-dir",
            "/tmp/models",
            "--period",
            "64",
            "--input-channel",
            "2",
        ])
        .expect("render options");
        assert_eq!(config.mode().expect("mode"), Mode::RenderWav);
        assert_eq!(config.preset.as_deref(), Some("clean"));
        assert_eq!(config.initial_ir, Some(PathBuf::from("/tmp/ir.wav")));
        assert!(config.cli_overrides.ir);
        assert!(config.raw_model_gains);
        assert_eq!(config.models_dirs, vec![PathBuf::from("/tmp/models")]);
        assert_eq!(config.period, 64);
        assert_eq!(config.input_channel, 2);
        assert_eq!(config.rate, 48_000);
    }

    #[test]
    fn render_wav_help_lines_are_exact_and_fit() {
        let help = help_text();
        let expected = concat!(
            "  --render-wav IN OUT Process the WAV file IN through the same chain as a\n",
            "                      session and write OUT (32-bit float, mono); no audio\n",
            "                      device needed\n",
            "  --preset NAME       With --render-wav, start from a saved preset\n",
            "  --raw-model-gains   With --render-wav, leave out the model's input\n",
            "                      calibration and output normalization\n",
        );
        assert!(help.contains(expected), "{help}");
        let bench = "  --bench-cpu N       Run the benchmark on CPU N instead of the audio core\n";
        let position = help.find(bench).expect("bench lines");
        assert_eq!(
            &help[position + bench.len()..position + bench.len() + expected.len()],
            expected
        );
    }
}
