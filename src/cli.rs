//! Command-line parsing.
//!
//! The parser is deliberately hand-written: the option set is small, and a
//! large CLI framework would add dependencies without a user-facing benefit.

use std::ffi::OsString;
use std::path::PathBuf;

use crate::error::{AppError, Result};
use crate::models;

pub const DEFAULT_DEVICE: &str = "hw:0,0";
pub const DEFAULT_PERIOD: u32 = 128;
pub const DEFAULT_PERIODS: u32 = 2;
pub const DEFAULT_BUFFER: u32 = DEFAULT_PERIOD * DEFAULT_PERIODS;
pub const DEFAULT_RATE: u32 = 48_000;
pub const DEFAULT_RT_PRIORITY: i32 = 70;
pub const MAX_BLOCK_LENGTH: u32 = 1024;

#[derive(Debug, Clone)]
pub struct Config {
    pub device: String,
    pub period: u32,
    pub buffer: u32,
    pub rate: u32,
    pub model: Option<PathBuf>,
    pub initial_ir: Option<PathBuf>,
    pub ir_normalize: bool,
    pub models_dirs: Vec<PathBuf>,
    pub ir_dirs: Vec<PathBuf>,
    pub input_channel: u32,
    pub list_devices: bool,
    pub check: bool,
    pub json: bool,
    pub no_rt: bool,
    pub rt_hardening: bool,
    pub rt_cpu: Option<usize>,
    pub rt_priority: i32,
    pub metrics: bool,
    pub metrics_json: Option<PathBuf>,
    pub bench: bool,
    pub bench_json: Option<PathBuf>,
    pub bench_cpu: Option<usize>,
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
            ir_normalize: true,
            models_dirs: Vec::new(),
            ir_dirs: Vec::new(),
            input_channel: 0,
            list_devices: false,
            check: false,
            json: false,
            no_rt: false,
            rt_hardening: false,
            rt_cpu: None,
            rt_priority: DEFAULT_RT_PRIORITY,
            metrics: false,
            metrics_json: None,
            bench: false,
            bench_json: None,
            bench_cpu: None,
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
        match (self.check, self.list_devices, self.bench) {
            (false, false, false) => Ok(Mode::Run),
            (true, false, false) => Ok(Mode::Check),
            (false, true, false) => Ok(Mode::ListDevices),
            (false, false, true) => Ok(Mode::Bench),
            _ => Err(AppError::usage(
                "choose one of --check, --list-devices and --bench",
            )),
        }
    }

    pub fn validate(&mut self) -> Result<()> {
        self.mode()?;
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
        if !(1..=99).contains(&self.rt_priority) {
            return Err(AppError::config(
                "the real-time priority must be between 1 and 99",
            ));
        }
        if let Some(path) = &self.model {
            models::validate_model_path(path)?;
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

fn parse_args<I>(args: I, mut config: Config) -> Result<ParseOutcome>
where
    I: IntoIterator<Item = OsString>,
{
    let args: Vec<OsString> = args.into_iter().collect();
    let base_periods = (config.buffer / config.period.max(1)).clamp(2, 8);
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

        let (name, inline_value) = match text.split_once('=') {
            Some((name, value)) => (name, Some(OsString::from(value))),
            None => (text, None),
        };

        let mut take_value = |what: &str| -> Result<OsString> {
            if let Some(value) = inline_value.clone() {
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
                period_override = true;
            }
            "--buffer" => {
                let value = take_value("--buffer")?;
                buffer_override = Some(parse_u32(&value, "--buffer")?);
            }
            "--periods" => {
                let value = take_value("--periods")?;
                periods_override = Some(parse_u32(&value, "--periods")?);
            }
            "--rate" => {
                let value = take_value("--rate")?;
                config.rate = parse_u32(&value, "--rate")?;
            }
            "--input-channel" => {
                let value = take_value("--input-channel")?;
                config.input_channel = parse_u32(&value, "--input-channel")?;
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
            }
            "--model" => {
                let value = take_value("--model")?;
                config.model = Some(PathBuf::from(value));
            }
            "--models-dir" => {
                let value = take_value("--models-dir")?;
                config.models_dirs.push(PathBuf::from(value));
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
            }
            "--rt-hardening" => {
                config.rt_hardening = true;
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
            "--bench" => config.bench = true,
            "--bench-json" => {
                config.bench = true;
                config.bench_json = Some(PathBuf::from(take_value("--bench-json")?));
            }
            "--bench-cpu" => {
                let value = take_value("--bench-cpu")?;
                config.bench_cpu = Some(parse_u32(&value, "--bench-cpu")? as usize);
            }
            other => {
                return Err(AppError::usage(format!(
                    "unknown option \"{other}\" (see --help)"
                )));
            }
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

fn parse_u32(value: &OsString, option: &str) -> Result<u32> {
    value
        .to_str()
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| AppError::usage(format!("{option} expects a non-negative integer")))
}

/// Rejects `--rt-cpu` combinations that cannot pin the audio thread.
pub fn validate_rt_cpu_flags(
    rt_cpu: Option<usize>,
    rt_hardening: bool,
    no_rt: bool,
) -> std::result::Result<(), String> {
    if rt_cpu.is_none() {
        return Ok(());
    }
    if no_rt {
        return Err("--rt-cpu cannot be used with --no-rt.".to_string());
    }
    if !rt_hardening {
        return Err("--rt-cpu requires --rt-hardening.".to_string());
    }
    Ok(())
}

pub fn help_text() -> String {
    format!(
        "\
nam-tui {version} — minimal TUI for nam-rs, straight to ALSA

USAGE: nam-tui [--device <CARD>] [OPTIONS]

OPTIONS:
  --device <CARD>     Sound card: a name (U192k) or number (4), optionally with
                      a device (U192k,1), or a full hw: PCM (default: hw:0,0;
                      see --list-devices)
  --period N          Period in frames (default: {period}, max {max_block});
                      the buffer keeps its number of periods
  --buffer N          Buffer in frames (default: {buffer}, 2-8 periods)
  --periods N         Shortcut: buffer = period x N (2-8)
  --rate N            Sample rate; only 48000 is supported
                      (models at other rates are resampled)
  --model PATH        Initial model (default: first model found)
  --models-dir DIR    Model directory (repeatable)
  --ir-dir DIR        Cabinet IR directory (repeatable)
  --input-channel N   Captured input channel, 0-31 (default: 0)
  --list-devices      List ALSA cards and hw: PCMs
  --check             Startup check (does not start the UI)
  --json              With --check, print the report as JSON on stdout
  --no-rt             Run without real-time scheduling (SCHED_FIFO)
  --rt-hardening      Real-time hardening through nam-rs: audio core
                      selection and pinning, PM QoS, transparent huge pages off
  --rt-cpu N          Pin the audio thread to CPU N instead of letting nam-rs
                      choose one (requires --rt-hardening)
  --rt-priority N     SCHED_FIFO priority (1-99, default: {priority})
  --metrics           Enable per-stage timers
  --metrics-json PATH Enable timers and write a JSON snapshot
                      (implies --metrics)
  --bench             Offline benchmark, no audio device needed
  --bench-json PATH   Write the benchmark result as JSON (implies --bench)
  --bench-cpu N       Pin the benchmark thread to CPU N
  -h, --help          Show this help
  -V, --version       Show the version

Saved settings (settings.json) replace these defaults; options given on the
command line replace both.

Default models: ~/.local/share/nam/models
Default IRs: ~/.local/share/nam/irs
Settings: $XDG_CONFIG_HOME/nam-tui/settings.json
          (or ~/.config/nam-tui/settings.json)
Presets: $XDG_CONFIG_HOME/nam-tui/presets
         (or ~/.config/nam-tui/presets)
nam-tui talks to ALSA directly; no sound server
(JACK, PipeWire, PulseAudio) is involved.
",
        version = crate::version::display(),
        period = DEFAULT_PERIOD,
        buffer = DEFAULT_BUFFER,
        max_block = MAX_BLOCK_LENGTH,
        priority = DEFAULT_RT_PRIORITY,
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
    fn parses_rt_hardening_flag() {
        let config = parse(&["--rt-hardening"]).expect("hardening");
        assert!(config.rt_hardening);
        assert!(!config.no_rt);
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
    fn rt_cpu_flag_combinations() {
        assert_eq!(validate_rt_cpu_flags(None, false, false), Ok(()));
        assert_eq!(
            validate_rt_cpu_flags(Some(3), false, false),
            Err("--rt-cpu requires --rt-hardening.".to_string())
        );
        assert_eq!(validate_rt_cpu_flags(Some(3), true, false), Ok(()));
        assert_eq!(
            validate_rt_cpu_flags(Some(3), false, true),
            Err("--rt-cpu cannot be used with --no-rt.".to_string())
        );
    }

    #[test]
    fn help_documents_rt_cpu() {
        let help = help_text();
        assert!(help.contains("--rt-cpu N"));
        assert!(help.contains(
            "Pin the audio thread to CPU N instead of letting nam-rs\n                      choose one (requires --rt-hardening)"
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
    }

    #[test]
    fn combined_modes_are_rejected() {
        for arguments in [
            &["--check", "--bench"][..],
            &["--list-devices", "--bench"][..],
            &["--check", "--list-devices"][..],
            &["--check", "--list-devices", "--bench"][..],
        ] {
            let error = parse(arguments).expect_err("combined modes");
            assert_eq!(
                error.to_string(),
                "Invalid option: choose one of --check, --list-devices and --bench"
            );
        }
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
            "Saved settings (settings.json) replace these defaults; options given on the\ncommand line replace both.\n\nDefault models:"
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
}
