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
    pub no_rt: bool,
    pub rt_hardening: bool,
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
            no_rt: false,
            rt_hardening: false,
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

    pub fn validate(&self) -> Result<()> {
        if !self.device.starts_with("hw:") || self.device.len() <= 3 {
            return Err(AppError::config(
                "le périphérique doit être un PCM matériel de la forme hw:CARTE,DEV \
                 (les plugins default/plughw/dmix ne sont pas acceptés)",
            ));
        }
        if self.period < 8 {
            return Err(AppError::config(
                "la période doit être au moins de 8 frames",
            ));
        }
        if self.period > MAX_BLOCK_LENGTH {
            return Err(AppError::config(format!(
                "la période dépasse la taille de bloc maximale ({MAX_BLOCK_LENGTH} frames)"
            )));
        }
        if self.buffer < self.period.saturating_mul(2) {
            return Err(AppError::config(
                "le tampon doit contenir au moins deux périodes",
            ));
        }
        if self.buffer > self.period.saturating_mul(8) {
            return Err(AppError::config(
                "le tampon ne peut pas dépasser huit périodes",
            ));
        }
        if self.rate != DEFAULT_RATE {
            return Err(AppError::config(
                "seul le taux 48000 Hz est pris en charge en v0 (aucun rééchantillonnage)",
            ));
        }
        if self.input_channel > 31 {
            return Err(AppError::config(
                "le canal d'entrée doit être compris entre 0 et 31",
            ));
        }
        if !(1..=99).contains(&self.rt_priority) {
            return Err(AppError::config(
                "la priorité temps réel doit être comprise entre 1 et 99",
            ));
        }
        if let Some(path) = &self.model {
            models::validate_model_path(path)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone)]
#[allow(clippy::large_enum_variant)]
pub enum ParseOutcome {
    Run(Config),
    Help,
    Version,
}

pub fn parse_env_with_base(base: Config) -> Result<ParseOutcome> {
    parse_from_with_base(std::env::args_os().skip(1), base)
}

pub fn parse_from<I>(args: I) -> Result<ParseOutcome>
where
    I: IntoIterator<Item = OsString>,
{
    parse_from_with_base(args, Config::default())
}

pub fn parse_from_with_base<I>(args: I, mut config: Config) -> Result<ParseOutcome>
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
        let text = raw.to_str().ok_or_else(|| {
            AppError::usage(
                "les noms d'options doivent être en UTF-8 (les chemins peuvent être bruts)",
            )
        })?;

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
                    return Err(AppError::usage(format!("valeur vide pour {what}")));
                }
                return Ok(value);
            }
            index += 1;
            args.get(index)
                .cloned()
                .ok_or_else(|| AppError::usage(format!("valeur manquante pour {what}")))
        };

        match name {
            "--device" => {
                let value = take_value("--device")?;
                config.device = value
                    .to_str()
                    .ok_or_else(|| AppError::usage("le nom du périphérique doit être en UTF-8"))?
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
                        AppError::usage("--rt-priority attend un entier entre 1 et 99")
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
            "--no-rt" => {
                config.no_rt = true;
            }
            "--rt-hardening" => {
                config.rt_hardening = true;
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
            "-h" | "--help" | "-V" | "--version" => unreachable!("handled above"),
            other => {
                return Err(AppError::usage(format!(
                    "option inconnue « {other} » (voir --help)"
                )));
            }
        }

        index += 1;
    }

    match (buffer_override, periods_override) {
        (Some(_), Some(_)) => {
            return Err(AppError::usage(
                "utilisez --buffer ou --periods, pas les deux",
            ))
        }
        (Some(buffer), None) => config.buffer = buffer,
        (None, Some(periods)) => {
            if !(2..=8).contains(&periods) {
                return Err(AppError::config(
                    "le nombre de périodes doit être compris entre 2 et 8",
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
    config.validate()?;
    Ok(ParseOutcome::Run(config))
}

fn parse_u32(value: &OsString, option: &str) -> Result<u32> {
    value
        .to_str()
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| AppError::usage(format!("{option} attend un entier positif")))
}

pub fn help_text() -> String {
    format!(
        "\
nam-tui {version} — processeur guitare NAM minimal (ALSA + NeuralAmpModeler-rs)

UTILISATION :
  nam-tui --device hw:1,0 [OPTIONS]

OPTIONS :
  --device hw:CARTE,DEV  Périphérique ALSA matériel (défaut : {device})
  --period N             Période en frames (défaut : {period}, max {max_block})
  --buffer N             Tampon en frames (défaut : {buffer}, 2-8 périodes)
  --periods N            Raccourci : tampon = période x N (2-8)
  --rate N               Taux d'échantillonnage (v0 : 48000 uniquement)
  --model CHEMIN         Modèle initial (défaut : premier modèle trouvé)
  --models-dir DIR       Répertoire de modèles (option répétable)
  --ir-dir DIR           Répertoire d'IR .wav (option répétable)
  --input-channel N      Canal d'entrée capturé (défaut : 0)
  --list-devices         Liste les cartes et PCM hw: disponibles
  --check                Diagnostic de lancement (sans démarrer l'UI)
  --no-rt                N'essaie pas SCHED_FIFO
  --rt-hardening         Active THP/PM QoS/affinité via nam-rs
  --rt-priority N        Priorité SCHED_FIFO (1-99, défaut : {priority})
  --metrics              Active les timers par étage
  --metrics-json CHEMIN  Active les timers et écrit un snapshot JSON
  --bench                Benchmark hors ALSA (signal déterministe)
  --bench-json CHEMIN    Écrit le résultat du bench en JSON
  --bench-cpu N          Épingle le thread de bench sur le CPU N
  -h, --help             Affiche cette aide
  -V, --version          Affiche la version

Le répertoire par défaut des modèles est ~/.local/share/nam/models.
Aucun serveur de son (JACK, PipeWire, PulseAudio) n'est utilisé.
",
        version = crate::version::display(),
        device = DEFAULT_DEVICE,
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
    fn parses_check_flag() {
        let config = parse(&["--check"]).expect("check");
        assert!(config.check);
        assert!(!config.list_devices);
    }

    #[test]
    fn parses_buffer_and_keeps_two_periods_with_period_only() {
        let config = parse(&["--buffer", "512"]).expect("buffer");
        assert_eq!(config.buffer, 512);
        let config = parse(&["--period", "256"]).expect("period");
        assert_eq!(config.buffer, 512);
        let error = parse(&["--buffer", "512", "--periods", "2"]).expect_err("conflict");
        assert!(error.to_string().contains("pas les deux"));
        let error = parse(&["--period", "256", "--buffer", "256"]).expect_err("too small");
        assert!(error.to_string().contains("deux périodes"));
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
