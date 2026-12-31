//! Persistent host settings.
//!
//! The file is JSON: it is easy to inspect, versioned, and serde is already in
//! the dependency graph through the NAM engine.  Settings never contain audio
//! buffers; they are only restored at startup or when the user asks for it.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::alsa::pcm::Transfer;
use crate::audio::gate::{GateKind, GatePosition, GateSettings};
use crate::audio::output::LimiterKind;
use crate::cli::Config;
use crate::irs::{is_cabinet_file, IrCuts, IrEngine, IrNormalize, IrShape};
use crate::models;
use crate::nam::{OutputMode, DEFAULT_INTERFACE_DBU, MAX_INTERFACE_DBU, MIN_INTERFACE_DBU};
use crate::rt::{CpuSleep, Hardening};
use crate::shared::Controls;
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};

pub const SETTINGS_VERSION: u32 = 1;

/// A saved interface level outside NeuralAmpModeler-rs's bounds falls back to its default.
pub(crate) fn sanitize_interface_dbu(value: f32) -> f32 {
    if value.is_finite() && (MIN_INTERFACE_DBU..=MAX_INTERFACE_DBU).contains(&value) {
        value
    } else {
        DEFAULT_INTERFACE_DBU
    }
}

/// The card to persist: the one from the last session that really ran, or the
/// one already stored before this run when no session ran.
pub(crate) fn device_to_save(last_running: Option<&str>, stored: &str) -> String {
    last_running.unwrap_or(stored).to_string()
}

/// Per-process sequence that keeps concurrent temporary file names distinct.
static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Builds the unique temporary name used by [`Settings::save_to`].  The
/// sequence comes from the process-wide [`TEMP_FILE_COUNTER`].
fn temporary_file_name(name: &str) -> String {
    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(".{name}.{}-{sequence}.tmp", std::process::id())
}

/// [`OutputMode`] as written in the settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SavedOutputMode {
    Raw,
    Calibrated,
    Measured,
    /// Any other name too: a file from a later version still loads.
    #[serde(other)]
    Normalized,
}

impl From<OutputMode> for SavedOutputMode {
    fn from(mode: OutputMode) -> Self {
        match mode {
            OutputMode::Raw => Self::Raw,
            OutputMode::Calibrated => Self::Calibrated,
            OutputMode::Measured => Self::Measured,
            OutputMode::Normalized => Self::Normalized,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IrNormalizeBy {
    Loudness,
    LoudnessNamRs,
    Rms,
    Legacy,
    /// Any other name too: a file from a later version still loads.
    #[default]
    #[serde(other)]
    Peak,
}

impl From<IrNormalize> for IrNormalizeBy {
    fn from(normalize: IrNormalize) -> Self {
        match normalize {
            IrNormalize::Loudness => Self::Loudness,
            IrNormalize::LoudnessNamRs => Self::LoudnessNamRs,
            IrNormalize::Rms => Self::Rms,
            IrNormalize::Legacy => Self::Legacy,
            IrNormalize::Off | IrNormalize::Peak => Self::Peak,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SavedIrEngine {
    Auto,
    Direct,
    #[serde(rename = "blocks-32")]
    Blocks32,
    #[serde(rename = "blocks-64")]
    Blocks64,
    #[serde(rename = "blocks-128")]
    Blocks128,
    #[serde(rename = "blocks-256")]
    Blocks256,
    /// Any other name too: a file from a later version still loads.
    #[default]
    #[serde(other)]
    NamTui,
}

impl From<IrEngine> for SavedIrEngine {
    fn from(engine: IrEngine) -> Self {
        match engine {
            IrEngine::NamTui => Self::NamTui,
            IrEngine::Auto => Self::Auto,
            IrEngine::Direct => Self::Direct,
            IrEngine::Blocks32 => Self::Blocks32,
            IrEngine::Blocks64 => Self::Blocks64,
            IrEngine::Blocks128 => Self::Blocks128,
            IrEngine::Blocks256 => Self::Blocks256,
        }
    }
}

/// Any other name, in a file from a later version, is the gate 0.3 had.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SavedGateType {
    NamRs,
    Expander,
    Eco,
    Classic,
    #[default]
    #[serde(other)]
    NamTui,
}

impl From<GateKind> for SavedGateType {
    fn from(kind: GateKind) -> Self {
        match kind {
            GateKind::NamRs => Self::NamRs,
            GateKind::NamTui => Self::NamTui,
            GateKind::Expander => Self::Expander,
            GateKind::Eco => Self::Eco,
            GateKind::Classic => Self::Classic,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SavedGatePosition {
    AfterAmp,
    #[default]
    #[serde(other)]
    BeforeAmp,
}

impl From<GatePosition> for SavedGatePosition {
    fn from(position: GatePosition) -> Self {
        match position {
            GatePosition::BeforeAmp => Self::BeforeAmp,
            GatePosition::AfterAmp => Self::AfterAmp,
        }
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SavedLimiter {
    Soft,
    TruePeak,
    #[default]
    #[serde(other)]
    Off,
}

impl From<LimiterKind> for SavedLimiter {
    fn from(kind: LimiterKind) -> Self {
        match kind {
            LimiterKind::Off => Self::Off,
            LimiterKind::Soft => Self::Soft,
            LimiterKind::TruePeak => Self::TruePeak,
        }
    }
}

/// The gate of a file from 0.3, where a field is missing: a new installation
/// starts from other values, but a saved sound keeps its gate.
mod gate_of_0_3 {
    pub fn hysteresis_db() -> f32 {
        10.0
    }

    pub fn hold_ms() -> u32 {
        100
    }

    pub fn release_ms() -> u32 {
        30
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub device: String,
    pub period: u32,
    pub buffer: u32,
    pub input_channel: u32,
    pub rt_priority: i32,
    pub no_rt: bool,
    /// Read when `hardening` is absent, as in a file from 0.3.
    pub rt_hardening: bool,
    #[serde(default)]
    pub hardening: Option<Hardening>,
    /// These two are absent from the files of 0.3; a preset without them
    /// changes nothing.
    #[serde(default)]
    pub cpu_sleep: Option<CpuSleep>,
    #[serde(default)]
    pub transfer: Option<Transfer>,
    pub model: Option<PathBuf>,
    /// Portable fallback when the absolute model path no longer exists.
    pub model_basename: Option<String>,
    pub model_hash: Option<String>,
    pub model_search_paths: Vec<PathBuf>,
    pub ir: Option<PathBuf>,
    /// Finds the IR again after its file has moved.
    pub ir_hash: Option<String>,
    pub ir_normalize: bool,
    /// How, when `ir_normalize` is true.  Apart, so that 0.3 still reads the
    /// file.  A file without it keeps the only way 0.3 knew, not the default of
    /// a new installation.
    #[serde(default)]
    pub ir_normalize_by: IrNormalizeBy,
    /// 0 is off.
    pub ir_low_cut_hz: u32,
    /// 0 is off.
    pub ir_high_cut_hz: u32,
    /// Like the next two that may be absent: a preset from before them keeps
    /// what the user chose since.
    #[serde(default)]
    pub ir_engine: Option<SavedIrEngine>,
    pub cab_enabled: bool,
    pub input_db: f32,
    pub output_db: f32,
    pub quality: f32,
    pub bypass: bool,
    pub calibrate_input: bool,
    /// Read when `output_mode` is absent, as in a file from 0.3.
    pub normalise_output: bool,
    /// Absent, it does not take the default of a new installation.
    #[serde(default)]
    pub output_mode: Option<SavedOutputMode>,
    pub interface_dbu: f32,
    pub gate_enabled: bool,
    #[serde(default)]
    pub gate_type: SavedGateType,
    pub gate_nam_threshold_db: f32,
    pub gate_threshold_db: f32,
    pub gate_position: SavedGatePosition,
    #[serde(default = "gate_of_0_3::hysteresis_db")]
    pub gate_hysteresis_db: f32,
    pub gate_attack_ms: f32,
    #[serde(default = "gate_of_0_3::hold_ms")]
    pub gate_hold_ms: u32,
    /// Used when `gate_release_auto` is false; the only release 0.3 knows.
    #[serde(default = "gate_of_0_3::release_ms")]
    pub gate_release_ms: u32,
    #[serde(default)]
    pub gate_release_auto: bool,
    pub gate_auto_max_ms: u32,
    /// `null` is silence.
    pub gate_depth_db: Option<f32>,
    /// 0 is off.
    pub gate_low_cut_hz: u32,
    pub gate_expander_threshold_db: f32,
    pub gate_expander_ratio: f32,
    pub gate_eco_threshold_db: f32,
    pub gate_classic_threshold_db: f32,
    pub gate_classic_hysteresis_db: f32,
    pub gate_classic_hold_ms: u32,
    pub gate_classic_fade_ms: u32,
    /// The gates of the engine hear the guitar after the Input gain.
    pub gate_after_input: bool,
    pub activation_fast: bool,
    pub oversample: u8,
    /// Linear phase instead of minimum phase.
    pub resampler_linear: bool,
    /// Without a load, for a model that holds several sizes.
    #[serde(default)]
    pub quality_live: Option<bool>,
    #[serde(default)]
    pub warm_up: Option<bool>,
    /// 0 is all of them.
    pub layers: u8,
    pub dc_filter: bool,
    pub limiter: SavedLimiter,
    /// Legacy boolean from older settings; `adaptive_mode` wins when set.
    pub adaptive: bool,
    pub adaptive_mode: u8,
    pub slim_override: u8,
}

impl Default for Settings {
    fn default() -> Self {
        let config = Config::default();
        let gate = GateSettings::default();
        Self {
            version: SETTINGS_VERSION,
            device: config.device,
            period: config.period,
            buffer: config.buffer,
            input_channel: config.input_channel,
            rt_priority: config.rt_priority,
            no_rt: config.no_rt,
            rt_hardening: config.rt_hardening == Hardening::On,
            hardening: Some(config.rt_hardening),
            cpu_sleep: Some(config.cpu_sleep),
            transfer: Some(config.transfer),
            model: None,
            model_basename: None,
            model_hash: None,
            model_search_paths: Vec::new(),
            ir: None,
            ir_hash: None,
            ir_normalize: true,
            ir_normalize_by: config.ir_shape.normalize.into(),
            ir_low_cut_hz: 0,
            ir_high_cut_hz: 0,
            ir_engine: Some(SavedIrEngine::NamTui),
            cab_enabled: false,
            input_db: 0.0,
            output_db: 0.0,
            quality: 1.0,
            bypass: false,
            calibrate_input: true,
            normalise_output: true,
            output_mode: Some(SavedOutputMode::Measured),
            interface_dbu: DEFAULT_INTERFACE_DBU,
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
            activation_fast: false,
            oversample: 0,
            resampler_linear: false,
            quality_live: Some(false),
            warm_up: Some(true),
            layers: 0,
            dc_filter: false,
            limiter: SavedLimiter::Off,
            adaptive: false,
            adaptive_mode: 0,
            slim_override: 0,
        }
    }
}

impl Settings {
    pub fn config_root() -> Option<PathBuf> {
        Self::config_root_from(
            std::env::var_os("XDG_CONFIG_HOME"),
            std::env::var_os("HOME"),
        )
    }

    fn config_root_from(xdg: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
        fn absolute(value: OsString) -> Option<PathBuf> {
            let path = PathBuf::from(value);
            (!path.as_os_str().is_empty() && path.is_absolute()).then_some(path)
        }
        xdg.and_then(absolute)
            .or_else(|| home.and_then(absolute).map(|home| home.join(".config")))
    }

    pub fn load(root: Option<&Path>) -> Result<Option<Self>, String> {
        let Some(root) = root else {
            return Ok(None);
        };
        Self::load_from(&root.join("nam-tui/settings.json"))
    }

    pub fn load_from(path: &Path) -> Result<Option<Self>, String> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("reading {}: {error}", path.display())),
        };
        let mut settings: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{} is corrupted: {error}", path.display()))?;
        settings.interface_dbu = sanitize_interface_dbu(settings.interface_dbu);
        if settings.version > SETTINGS_VERSION {
            return Err(format!(
                "{} uses version {} (supported: {})",
                path.display(),
                settings.version,
                SETTINGS_VERSION
            ));
        }
        Ok(Some(settings))
    }

    /// Puts a file that could not be read aside, before another takes its name:
    /// a comma too many must not cost every setting.  Returns its new name.
    pub fn keep_unreadable(root: Option<&Path>) -> Result<Option<PathBuf>, String> {
        let Some(path) = root.map(|root| root.join("nam-tui/settings.json")) else {
            return Ok(None);
        };
        if !path.exists() {
            return Ok(None);
        }
        let kept = (1..)
            .map(|number| match number {
                1 => path.with_extension("json.bad"),
                _ => path.with_extension(format!("json.bad{number}")),
            })
            .find(|kept| kept.symlink_metadata().is_err())
            .expect("a free name");
        std::fs::rename(&path, &kept)
            .map_err(|error| format!("renaming {}: {error}", path.display()))?;
        Ok(Some(kept))
    }

    pub fn presets_dir(root: Option<&Path>) -> Option<PathBuf> {
        root.map(|root| root.join("nam-tui/presets"))
    }

    pub fn preset_names(dir: &Path) -> Vec<String> {
        let mut names = std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                (path.is_file() && path.extension().and_then(|ext| ext.to_str()) == Some("json"))
                    .then(|| path.file_stem()?.to_str().map(ToOwned::to_owned))
                    .flatten()
            })
            .collect::<Vec<_>>();
        names.sort_by_key(|name| name.to_ascii_lowercase());
        names
    }

    pub fn save_preset(&self, dir: Option<&Path>, name: &str) -> Result<(), String> {
        self.save_preset_with_notices(dir, name).map(|_| ())
    }

    pub fn save_preset_with_notices(
        &self,
        dir: Option<&Path>,
        name: &str,
    ) -> Result<Vec<String>, String> {
        let path = Self::preset_path(dir, name)?;
        self.save_to_with_notices(&path)
    }

    pub fn load_preset(dir: Option<&Path>, name: &str) -> Result<Option<Self>, String> {
        let path = Self::preset_path(dir, name)?;
        Self::load_from(&path)
    }

    fn preset_path(dir: Option<&Path>, name: &str) -> Result<PathBuf, String> {
        let name = name.trim();
        let name = name.strip_suffix(".json").unwrap_or(name);
        if name.is_empty() || name.chars().count() > 64 {
            return Err("preset name is empty or too long (64 characters max)".to_string());
        }
        if !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
        {
            return Err("preset name: letters, digits, space, '-', '_' and '.'".to_string());
        }
        let dir = dir.ok_or_else(|| "preset directory not found".to_string())?;
        Ok(dir.join(format!("{name}.json")))
    }

    pub fn save(&self, root: Option<&Path>) -> Result<(), String> {
        self.save_with_notices(root).map(|_| ())
    }

    pub fn save_with_notices(&self, root: Option<&Path>) -> Result<Vec<String>, String> {
        let Some(root) = root else {
            return Err("configuration directory not found".to_string());
        };
        self.save_to_with_notices(&root.join("nam-tui/settings.json"))
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        self.save_to_with_notices(path).map(|_| ())
    }

    pub fn save_to_with_notices(&self, path: &Path) -> Result<Vec<String>, String> {
        let parent = path
            .parent()
            .ok_or_else(|| format!("invalid path: {}", path.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("creating {}: {error}", parent.display()))?;
        let model_invalid = self
            .model
            .as_ref()
            .is_some_and(|path| path.to_str().is_none());
        let ir_invalid = self.ir.as_ref().is_some_and(|path| path.to_str().is_none());
        let folders_invalid = self
            .model_search_paths
            .iter()
            .any(|path| path.to_str().is_none());
        let mut notices = Vec::new();
        if model_invalid {
            notices.push("model not remembered: its path is not UTF-8".to_string());
        }
        if ir_invalid {
            notices.push("IR not remembered: its path is not UTF-8".to_string());
        }
        if folders_invalid {
            notices.push("model folders not remembered: a path is not UTF-8".to_string());
        }
        let bytes = self.serialized_bytes(path, model_invalid, ir_invalid, folders_invalid)?;
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("invalid path: {}", path.display()))?;
        let temp = parent.join(temporary_file_name(name));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)
            .map_err(|error| format!("writing {}: {error}", temp.display()))?;
        let written = (|| -> Result<(), String> {
            file.write_all(&bytes)
                .map_err(|error| format!("writing {}: {error}", temp.display()))?;
            file.sync_all()
                .map_err(|error| format!("writing {}: {error}", temp.display()))?;
            Ok(())
        })();
        drop(file);
        let result = written.and_then(|()| {
            std::fs::rename(&temp, path)
                .map_err(|error| format!("renaming {}: {error}", temp.display()))
        });
        if let Err(error) = result {
            let _ = std::fs::remove_file(&temp);
            return Err(error);
        }
        let directory = std::fs::File::open(parent)
            .map_err(|error| format!("syncing {}: {error}", parent.display()))?;
        directory
            .sync_all()
            .map_err(|error| format!("syncing {}: {error}", parent.display()))?;
        Ok(notices)
    }

    fn serialized_bytes(
        &self,
        path: &Path,
        model_invalid: bool,
        ir_invalid: bool,
        folders_invalid: bool,
    ) -> Result<Vec<u8>, String> {
        if !model_invalid && !ir_invalid && !folders_invalid {
            return serde_json::to_vec_pretty(self)
                .map_err(|error| format!("serializing settings: {error}"));
        }
        let previous: Option<serde_json::Value> = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let previous_object = previous.as_ref().and_then(serde_json::Value::as_object);
        let mut sanitized = self.clone();
        let mut preserved = Vec::new();
        let mut removed = Vec::new();
        if model_invalid {
            sanitized.model = None;
            sanitized.model_basename = None;
            sanitized.model_hash = None;
            for key in ["model", "model_basename", "model_hash"] {
                if let Some(value) = previous_object.and_then(|object| object.get(key)) {
                    preserved.push((key, value.clone()));
                } else {
                    removed.push(key);
                }
            }
        }
        if ir_invalid {
            sanitized.ir = None;
            sanitized.ir_hash = None;
            for key in ["ir", "ir_hash"] {
                if let Some(value) = previous_object.and_then(|object| object.get(key)) {
                    preserved.push((key, value.clone()));
                } else {
                    removed.push(key);
                }
            }
        }
        if folders_invalid {
            sanitized.model_search_paths = Vec::new();
            if let Some(value) = previous_object.and_then(|object| object.get("model_search_paths"))
            {
                preserved.push(("model_search_paths", value.clone()));
            } else {
                removed.push("model_search_paths");
            }
        }
        let mut value = serde_json::to_value(&sanitized)
            .map_err(|error| format!("serializing settings: {error}"))?;
        if let Some(object) = value.as_object_mut() {
            for key in removed {
                object.remove(key);
            }
            for (key, previous) in preserved {
                object.insert(key.to_string(), previous);
            }
        }
        serde_json::to_vec_pretty(&value).map_err(|error| format!("serializing settings: {error}"))
    }

    /// Applies only values that are syntactically valid.  CLI arguments are
    /// parsed after this base, so they always win.
    ///
    /// A model or an IR whose file is not in its place is left out: see
    /// [`Self::find_model`] and [`Self::find_ir`], which take the folders of the
    /// session.
    pub fn apply_to_config(&self, config: &mut Config) {
        if let Ok(device) = crate::device_spec::canonical_device(&self.device) {
            config.device = device;
        }
        let period = self.period.clamp(8, crate::cli::MAX_BLOCK_LENGTH);
        config.period = period;
        config.buffer = self
            .buffer
            .clamp(period.saturating_mul(2), period.saturating_mul(8));
        config.input_channel = self.input_channel.min(31);
        config.rt_priority = self.rt_priority.clamp(1, 99);
        config.no_rt = self.no_rt;
        config.rt_hardening = self.hardening();
        config.cpu_sleep = self.cpu_sleep.unwrap_or(config.cpu_sleep);
        config.transfer = self.transfer.unwrap_or(config.transfer);
        config.model = self.model_in_place();
        config.initial_ir = self.ir_in_place();
        config.ir_shape = IrShape {
            engine: self.ir_engine().unwrap_or(config.ir_shape.engine),
            ..self.ir_shape()
        };
        config.interface_dbu = sanitize_interface_dbu(self.interface_dbu);
    }

    fn model_in_place(&self) -> Option<PathBuf> {
        self.model
            .as_ref()
            .filter(|path| models::validate_model_path(path).is_ok())
            .cloned()
    }

    /// The saved model, looked for when its file has moved: in these folders,
    /// then in those of the session that saved it.
    pub fn find_model(&self, dirs: &[PathBuf]) -> Option<PathBuf> {
        self.model_in_place().or_else(|| {
            let mut dirs = dirs.to_vec();
            for dir in &self.model_search_paths {
                if !dirs.contains(dir) {
                    dirs.push(dir.clone());
                }
            }
            let name = self.model_basename.as_deref()?;
            models::find_moved(&dirs, name, self.model_hash.as_deref())
        })
    }

    fn ir_in_place(&self) -> Option<PathBuf> {
        self.ir
            .as_ref()
            .filter(|path| path.is_file() && is_cabinet_file(path))
            .cloned()
    }

    /// The saved IR, looked for in these folders when its file has moved.
    pub fn find_ir(&self, dirs: &[PathBuf]) -> Option<PathBuf> {
        self.ir_in_place()
            .or_else(|| crate::irs::find_moved(dirs, self.ir.as_ref()?, self.ir_hash.as_deref()))
    }

    pub fn ir_shape(&self) -> IrShape {
        IrShape {
            normalize: self.ir_normalization(),
            cuts: IrCuts::new(self.ir_low_cut_hz, self.ir_high_cut_hz),
            engine: self.ir_engine().unwrap_or_default(),
        }
    }

    /// Absent from a file from before it.
    pub fn ir_engine(&self) -> Option<IrEngine> {
        self.ir_engine.map(|engine| match engine {
            SavedIrEngine::NamTui => IrEngine::NamTui,
            SavedIrEngine::Auto => IrEngine::Auto,
            SavedIrEngine::Direct => IrEngine::Direct,
            SavedIrEngine::Blocks32 => IrEngine::Blocks32,
            SavedIrEngine::Blocks64 => IrEngine::Blocks64,
            SavedIrEngine::Blocks128 => IrEngine::Blocks128,
            SavedIrEngine::Blocks256 => IrEngine::Blocks256,
        })
    }

    pub fn hardening(&self) -> Hardening {
        match self.hardening {
            Some(hardening) => hardening,
            None if self.rt_hardening => Hardening::On,
            None => Hardening::Off,
        }
    }

    pub fn output_mode(&self) -> OutputMode {
        match self.output_mode {
            Some(SavedOutputMode::Raw) => OutputMode::Raw,
            Some(SavedOutputMode::Normalized) => OutputMode::Normalized,
            Some(SavedOutputMode::Calibrated) => OutputMode::Calibrated,
            Some(SavedOutputMode::Measured) => OutputMode::Measured,
            None if self.normalise_output => OutputMode::Normalized,
            None => OutputMode::Raw,
        }
    }

    pub fn gate(&self) -> GateSettings {
        GateSettings {
            enabled: self.gate_enabled,
            kind: match self.gate_type {
                SavedGateType::NamRs => GateKind::NamRs,
                SavedGateType::NamTui => GateKind::NamTui,
                SavedGateType::Expander => GateKind::Expander,
                SavedGateType::Eco => GateKind::Eco,
                SavedGateType::Classic => GateKind::Classic,
            },
            nam_threshold_db: self.gate_nam_threshold_db,
            threshold_db: self.gate_threshold_db,
            position: match self.gate_position {
                SavedGatePosition::BeforeAmp => GatePosition::BeforeAmp,
                SavedGatePosition::AfterAmp => GatePosition::AfterAmp,
            },
            hysteresis_db: self.gate_hysteresis_db,
            attack_ms: self.gate_attack_ms,
            hold_ms: self.gate_hold_ms,
            release_ms: self.gate_release_ms,
            release_auto: self.gate_release_auto,
            auto_max_ms: self.gate_auto_max_ms,
            depth_db: self.gate_depth_db,
            low_cut_hz: self.gate_low_cut_hz,
            expander_threshold_db: self.gate_expander_threshold_db,
            expander_ratio: self.gate_expander_ratio,
            eco_threshold_db: self.gate_eco_threshold_db,
            classic_threshold_db: self.gate_classic_threshold_db,
            classic_hysteresis_db: self.gate_classic_hysteresis_db,
            classic_hold_ms: self.gate_classic_hold_ms,
            classic_fade_ms: self.gate_classic_fade_ms,
            after_input: self.gate_after_input,
        }
    }

    pub fn ir_normalization(&self) -> IrNormalize {
        match (self.ir_normalize, self.ir_normalize_by) {
            (false, _) => IrNormalize::Off,
            (true, IrNormalizeBy::Peak) => IrNormalize::Peak,
            (true, IrNormalizeBy::Loudness) => IrNormalize::Loudness,
            (true, IrNormalizeBy::LoudnessNamRs) => IrNormalize::LoudnessNamRs,
            (true, IrNormalizeBy::Rms) => IrNormalize::Rms,
            (true, IrNormalizeBy::Legacy) => IrNormalize::Legacy,
        }
    }

    pub fn limiter(&self) -> LimiterKind {
        match self.limiter {
            SavedLimiter::Off => LimiterKind::Off,
            SavedLimiter::Soft => LimiterKind::Soft,
            SavedLimiter::TruePeak => LimiterKind::TruePeak,
        }
    }

    /// The end of the chain, whatever is played through it.  It is read from
    /// the settings only: a preset does not change it.
    pub fn apply_output_to_controls(&self, controls: &Controls) {
        controls.set_dc_filter(self.dc_filter);
        controls.set_limiter(self.limiter());
    }

    /// Everything that makes the sound of a preset.  The interface level is not
    /// part of it: it describes the interface, whatever is played through it.
    pub fn apply_to_controls(&self, controls: &Controls) {
        controls.set_input_db(self.input_db);
        controls.set_output_db(self.output_db);
        controls.set_quality(self.quality);
        controls.set_bypass(self.bypass);
        controls.set_calibrate_input(self.calibrate_input);
        controls.set_output_mode(self.output_mode());
        controls.set_gate(&self.gate());
        controls.set_activation_fast(self.activation_fast);
        controls.set_oversample(self.oversample);
        controls.set_linear_resampler(self.resampler_linear);
        if let Some(live) = self.quality_live {
            controls.set_quality_live(live);
        }
        if let Some(warm_up) = self.warm_up {
            controls.set_warm_up(warm_up);
        }
        controls.set_layers(self.layers);
        let mode = if self.adaptive_mode == 0 && self.adaptive {
            AdaptiveComputeMode::Conservative
        } else {
            AdaptiveComputeMode::from_f32(self.adaptive_mode as f32)
        };
        controls.set_adaptive_mode(mode);
        controls.set_slim_override(self.quality_lock());
        controls.set_cab_enabled(self.cab_enabled);
    }

    /// The saved quality lock as the engine's slim override.
    pub fn quality_lock(&self) -> SlimOverride {
        match self.slim_override {
            1 => SlimOverride::ForceFull,
            2 => SlimOverride::ForceLite,
            _ => SlimOverride::Auto,
        }
    }
}

pub fn file_hash(path: &Path) -> Option<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).ok()?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        write!(&mut hex, "{byte:02x}").ok()?;
    }
    Some(hex)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    fn non_utf8_path(bytes: &[u8]) -> PathBuf {
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }

    #[test]
    fn device_to_save_prefers_a_session_that_ran() {
        assert_eq!(device_to_save(Some("hw:4,0"), "hw:CARD=Z,DEV=0"), "hw:4,0");
    }

    #[test]
    fn device_to_save_keeps_the_stored_device_without_a_session() {
        assert_eq!(device_to_save(None, "hw:CARD=Z,DEV=0"), "hw:CARD=Z,DEV=0");
    }

    #[test]
    fn defaults_are_valid() {
        let settings = Settings::default();
        let mut config = Config::default();
        settings.apply_to_config(&mut config);
        config.validate().expect("settings defaults");
    }

    #[test]
    fn round_trip_and_atomic_file() {
        let path =
            std::env::temp_dir().join(format!("nam-tui-settings-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let settings = Settings {
            period: 256,
            gate_threshold_db: -42.0,
            ir: Some(PathBuf::from("/tmp/test.wav")),
            ..Settings::default()
        };
        settings.save_to(&path).expect("save");
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert_eq!(loaded.period, 256);
        assert_eq!(loaded.gate_threshold_db, -42.0);
        assert_eq!(loaded.ir, Some(PathBuf::from("/tmp/test.wav")));
        std::fs::remove_file(&path).expect("cleanup");
    }

    #[test]
    fn applies_controls_and_audio_values() {
        let settings = Settings {
            period: 256,
            buffer: 768,
            input_channel: 2,
            input_db: -3.0,
            quality: 0.4,
            gate_enabled: true,
            gate_threshold_db: -45.0,
            oversample: 2,
            ..Settings::default()
        };
        let mut config = Config::default();
        settings.apply_to_config(&mut config);
        assert_eq!(config.period, 256);
        assert_eq!(config.buffer, 768);
        assert_eq!(config.input_channel, 2);
        let controls = Controls::new();
        settings.apply_to_controls(&controls);
        assert_eq!(controls.input_db(), -3.0);
        assert_eq!(controls.quality(), 0.4);
        assert!(controls.gate_enabled());
        assert_eq!(controls.gate_threshold_db(), -45.0);
        assert_eq!(controls.oversample(), 2);
    }

    #[test]
    fn portable_basename_recovers_a_missing_absolute_path() {
        let root = std::env::temp_dir().join(format!("nam-tui-portable-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("dir");
        let model = root.join("portable.nam");
        std::fs::write(&model, b"x").expect("model");
        let hash = file_hash(&model).expect("hash");
        assert_eq!(hash.len(), 64);
        let settings = Settings {
            model: Some(PathBuf::from("/missing/portable.nam")),
            model_basename: Some("portable.nam".to_string()),
            model_hash: Some(hash),
            model_search_paths: vec![root.clone()],
            ..Settings::default()
        };
        assert_eq!(settings.find_model(&[]), Some(model));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn preset_names_are_sanitized() {
        let dir = Some(Path::new("presets"));
        assert!(Settings::preset_path(dir, "ok preset").is_ok());
        assert!(Settings::preset_path(dir, "bad/name").is_err());
        assert!(Settings::preset_path(dir, "bad\\name").is_err());
        assert!(Settings::preset_path(dir, "").is_err());
        assert!(Settings::preset_path(dir, &"x".repeat(65)).is_err());
    }

    #[test]
    fn legacy_settings_load_with_missing_fields() {
        let path = std::env::temp_dir().join(format!(
            "nam-tui-settings-legacy-{}.json",
            std::process::id()
        ));
        std::fs::write(
            &path,
            br#"{"version":1,"device":"hw:1,0","input_db":-3.0,"adaptive":true}"#,
        )
        .expect("write");
        let settings = Settings::load_from(&path).expect("load").expect("present");
        assert_eq!(settings.device, "hw:1,0");
        assert_eq!(settings.input_db, -3.0);
        let controls = Controls::new();
        settings.apply_to_controls(&controls);
        assert_eq!(controls.input_db(), -3.0);
        assert_eq!(
            controls.adaptive_mode(),
            neural_amp_modeler_rs::common::params::AdaptiveComputeMode::Conservative
        );
        std::fs::remove_file(&path).expect("cleanup");
    }

    #[test]
    fn model_gain_switches_default_to_on_for_new_and_old_files() {
        let defaults = Settings::default();
        assert!(defaults.calibrate_input);
        assert!(defaults.normalise_output);
        let controls = Controls::new();
        assert!(controls.calibrate_input());
        assert_eq!(controls.output_mode(), OutputMode::Normalized);

        let path =
            std::env::temp_dir().join(format!("nam-tui-gain-old-{}.json", std::process::id()));
        std::fs::write(&path, br#"{"version":1,"device":"hw:1,0","input_db":-3.0}"#)
            .expect("write");
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert!(loaded.calibrate_input);
        assert!(loaded.normalise_output);
        loaded.apply_to_controls(&controls);
        assert!(controls.calibrate_input());
        assert_eq!(controls.output_mode(), OutputMode::Normalized);
        std::fs::remove_file(&path).expect("cleanup");
    }

    #[test]
    fn model_gain_switches_round_trip_through_settings_and_presets() {
        let root =
            std::env::temp_dir().join(format!("nam-tui-gain-round-trip-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("dir");
        let settings = Settings {
            calibrate_input: false,
            normalise_output: false,
            output_mode: None,
            ..Settings::default()
        };
        let path = root.join("settings.json");
        settings.save_to(&path).expect("save settings");
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert!(!loaded.calibrate_input);
        assert!(!loaded.normalise_output);
        let controls = Controls::new();
        loaded.apply_to_controls(&controls);
        assert!(!controls.calibrate_input());
        assert_eq!(controls.output_mode(), OutputMode::Raw);

        settings
            .save_preset(Some(&root), "gains")
            .expect("save preset");
        let preset = Settings::load_preset(Some(&root), "gains")
            .expect("load preset")
            .expect("present");
        assert!(!preset.calibrate_input);
        assert!(!preset.normalise_output);
        let preset_controls = Controls::new();
        preset.apply_to_controls(&preset_controls);
        assert!(!preset_controls.calibrate_input());
        assert_eq!(preset_controls.output_mode(), OutputMode::Raw);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn save_load_and_file_hash_edge_cases() {
        let root =
            std::env::temp_dir().join(format!("nam-tui-settings-edge-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("dir");
        let path = root.join("settings.json");
        let settings = Settings {
            device: "hw:9,0".to_string(),
            input_db: -4.5,
            ..Settings::default()
        };
        settings.save_to(&path).expect("save");
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert_eq!(loaded.device, "hw:9,0");
        assert_eq!(loaded.input_db, -4.5);
        assert!(Settings::load_from(&root.join("missing.json"))
            .expect("missing")
            .is_none());
        assert!(file_hash(&root.join("missing.nam")).is_none());
        assert!(file_hash(&path).expect("hash").len() == 64);
        assert!(is_cabinet_file(Path::new("a.WAV")));
        assert!(is_cabinet_file(Path::new("a.nam")));
        assert!(!is_cabinet_file(Path::new("a.txt")));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn the_saved_ir_is_the_file_in_place_or_the_one_that_moved() {
        let dir = TempDir::new("find-ir");
        let (old, new) = (dir.path().join("cab.wav"), dir.path().join("pack/cab.wav"));
        std::fs::create_dir_all(dir.path().join("pack")).expect("mkdir");
        std::fs::write(&old, b"here").expect("write");
        std::fs::write(&new, b"other").expect("write");
        let settings = Settings {
            ir: Some(old.clone()),
            ir_hash: file_hash(&new),
            ..Settings::default()
        };
        let dirs = [dir.path().join("pack")];
        assert_eq!(settings.find_ir(&dirs), Some(old.clone()));
        std::fs::remove_file(&old).expect("remove");
        assert_eq!(settings.find_ir(&dirs), Some(new));
        assert_eq!(settings.find_ir(&[]), None);
        assert_eq!(Settings::default().find_ir(&dirs), None);
    }

    #[test]
    fn the_ir_cuts_reach_the_configuration_within_their_bounds() {
        let mut config = Config::default();
        assert_eq!(config.ir_shape.cuts, IrCuts::default());
        let settings = Settings {
            ir_low_cut_hz: 90,
            ir_high_cut_hz: 99_999,
            ..Settings::default()
        };
        settings.apply_to_config(&mut config);
        assert_eq!(config.ir_shape.cuts.low_hz, 90);
        assert_eq!(config.ir_shape.cuts.high_hz, 20_000);
    }

    #[test]
    fn a_non_utf8_model_path_is_not_remembered_but_the_rest_saves() {
        let dir = TempDir::new("non-utf8-model");
        let path = dir.path().join("settings.json");
        let previous = Settings {
            model: Some(PathBuf::from("/saved/previous.nam")),
            model_basename: Some("previous.nam".to_string()),
            model_hash: Some("previoushash".to_string()),
            ir: Some(PathBuf::from("/saved/previous.wav")),
            period: 128,
            input_db: -3.0,
            ..Settings::default()
        };
        previous.save_to(&path).expect("save previous");
        let settings = Settings {
            model: Some(non_utf8_path(b"/models/bad-\xff.nam")),
            model_basename: Some("bad.nam".to_string()),
            model_hash: Some("newhash".to_string()),
            ir: Some(PathBuf::from("/saved/new.wav")),
            period: 256,
            input_db: -6.0,
            ..Settings::default()
        };
        settings
            .save_to(&path)
            .expect("save a non-UTF-8 model path");
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert_eq!(loaded.period, 256);
        assert_eq!(loaded.input_db, -6.0);
        assert_eq!(loaded.model, previous.model);
        assert_eq!(loaded.model_basename, previous.model_basename);
        assert_eq!(loaded.model_hash, previous.model_hash);
        assert_eq!(loaded.ir, Some(PathBuf::from("/saved/new.wav")));
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        assert_eq!(json["model"], serde_json::json!("/saved/previous.nam"));
    }

    #[test]
    fn a_non_utf8_ir_without_a_previous_file_leaves_the_field_absent() {
        let dir = TempDir::new("non-utf8-ir");
        let path = dir.path().join("settings.json");
        let settings = Settings {
            ir: Some(non_utf8_path(b"/irs/cab-\xff.wav")),
            period: 256,
            ..Settings::default()
        };
        settings.save_to(&path).expect("save a non-UTF-8 IR path");
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        assert!(
            !json.as_object().expect("object").contains_key("ir"),
            "{json}"
        );
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert_eq!(loaded.ir, None);
        assert_eq!(loaded.period, 256);
    }

    #[test]
    fn a_non_utf8_preset_path_keeps_the_previous_preset_paths_and_saves_the_rest() {
        let dir = TempDir::new("non-utf8-preset");
        let previous = Settings {
            model: Some(PathBuf::from("/saved/preset.nam")),
            model_basename: Some("preset.nam".to_string()),
            model_hash: Some("previoushash".to_string()),
            ir: Some(PathBuf::from("/saved/preset.wav")),
            ir_hash: Some("previousir".to_string()),
            input_db: -1.0,
            ..Settings::default()
        };
        previous
            .save_preset(Some(dir.path()), "amp")
            .expect("save previous preset");
        let settings = Settings {
            model: Some(non_utf8_path(b"/models/p-\xff.nam")),
            model_basename: Some("p.nam".to_string()),
            model_hash: Some("newhash".to_string()),
            ir: Some(non_utf8_path(b"/irs/i-\xff.wav")),
            ir_hash: Some("newir".to_string()),
            input_db: -4.0,
            ..Settings::default()
        };
        settings
            .save_preset(Some(dir.path()), "amp")
            .expect("save a preset with non-UTF-8 paths");
        let loaded = Settings::load_preset(Some(dir.path()), "amp")
            .expect("load")
            .expect("present");
        assert_eq!(loaded.input_db, -4.0);
        assert_eq!(loaded.model, previous.model);
        assert_eq!(loaded.model_basename, previous.model_basename);
        assert_eq!(loaded.model_hash, previous.model_hash);
        assert_eq!(loaded.ir, previous.ir);
        assert_eq!(loaded.ir_hash, previous.ir_hash);
    }

    #[test]
    fn saving_reports_each_non_utf8_path_once() {
        let dir = TempDir::new("non-utf8-notices");
        let path = dir.path().join("settings.json");
        let settings = Settings {
            model: Some(non_utf8_path(b"/models/m-\xff.nam")),
            ir: Some(non_utf8_path(b"/irs/i-\xff.wav")),
            period: 256,
            ..Settings::default()
        };
        let notices = settings
            .save_to_with_notices(&path)
            .expect("save with notices");
        assert_eq!(
            notices,
            vec![
                "model not remembered: its path is not UTF-8".to_string(),
                "IR not remembered: its path is not UTF-8".to_string(),
            ]
        );
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert_eq!(loaded.model, None);
        assert_eq!(loaded.ir, None);
        assert_eq!(loaded.period, 256);
    }

    #[test]
    fn a_non_utf8_model_folder_is_not_remembered_but_the_rest_saves() {
        let dir = TempDir::new("non-utf8-folder");
        let path = dir.path().join("settings.json");
        let previous = Settings {
            model_search_paths: vec![PathBuf::from("/saved/models")],
            period: 128,
            input_db: -3.0,
            ..Settings::default()
        };
        previous.save_to(&path).expect("save previous");
        let settings = Settings {
            model_search_paths: vec![
                PathBuf::from("/saved/models"),
                non_utf8_path(b"/models/bad-\xff"),
            ],
            period: 256,
            input_db: -6.0,
            ..Settings::default()
        };
        let notices = settings
            .save_to_with_notices(&path)
            .expect("save a non-UTF-8 model folder");
        assert_eq!(
            notices,
            vec!["model folders not remembered: a path is not UTF-8".to_string()]
        );
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert_eq!(loaded.period, 256);
        assert_eq!(loaded.input_db, -6.0);
        assert_eq!(loaded.model_search_paths, previous.model_search_paths);
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).expect("read")).expect("json");
        assert_eq!(
            json["model_search_paths"],
            serde_json::json!(["/saved/models"])
        );

        let absent = dir.path().join("absent.json");
        let settings = Settings {
            model_search_paths: vec![non_utf8_path(b"/models/bad-\xff")],
            period: 256,
            ..Settings::default()
        };
        let notices = settings
            .save_to_with_notices(&absent)
            .expect("save an absent non-UTF-8 model folder");
        assert_eq!(
            notices,
            vec!["model folders not remembered: a path is not UTF-8".to_string()]
        );
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&absent).expect("read")).expect("json");
        assert!(
            !json
                .as_object()
                .expect("object")
                .contains_key("model_search_paths"),
            "{json}"
        );
    }

    #[test]
    fn corrupt_or_newer_file_is_rejected() {
        let path =
            std::env::temp_dir().join(format!("nam-tui-settings-bad-{}.json", std::process::id()));
        std::fs::write(&path, b"not json").expect("write");
        assert!(Settings::load_from(&path).is_err());
        std::fs::write(&path, br#"{"version":999}"#).expect("write");
        assert!(Settings::load_from(&path).is_err());
        std::fs::remove_file(&path).expect("cleanup");
    }
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn temp_file_names_are_unique_without_touching_disk() {
        let names = |count: usize| -> Vec<String> {
            (0..count)
                .map(|_| temporary_file_name("settings.json"))
                .collect()
        };
        let check = |batch: &[String]| {
            let prefix = format!(".settings.json.{}-", std::process::id());
            let mut unique = std::collections::HashSet::new();
            for name in batch {
                assert!(name.starts_with(&prefix), "{name}");
                assert!(name.ends_with(".tmp"), "{name}");
                let sequence = &name[prefix.len()..name.len() - 4];
                sequence
                    .parse::<u64>()
                    .unwrap_or_else(|error| panic!("{name}: {error}"));
                assert!(unique.insert(name.clone()), "duplicate {name}");
            }
            assert_eq!(unique.len(), batch.len());
        };

        let single = names(1_000);
        check(&single);

        let mut all = Vec::new();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..4).map(|_| scope.spawn(|| names(250))).collect();
            for handle in handles {
                all.extend(handle.join().expect("name thread"));
            }
        });
        check(&all);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "nam-tui-t3-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).expect("temp dir");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }

        fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, bytes).expect("temp file");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn fixture_path() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/settings-0.3.0-dev.json")
    }

    fn fixture_settings() -> Settings {
        Settings {
            version: 1,
            device: "hw:CARD=U192k,DEV=0".to_string(),
            period: 24,
            buffer: 48,
            input_channel: 0,
            rt_priority: 70,
            no_rt: false,
            rt_hardening: true,
            hardening: None,
            cpu_sleep: None,
            transfer: None,
            model: Some(PathBuf::from(
                "/nonexistent/nam-tui-fixture/models/Fender Deluxe Reverb 67 Nomal.nam",
            )),
            model_basename: Some("Fender Deluxe Reverb 67 Nomal.nam".to_string()),
            model_hash: Some(
                "130212e3c92b41b8bb3ae560f15c1912be45d5cef6188f5d69d1cc499d61a359".to_string(),
            ),
            model_search_paths: vec![PathBuf::from("/nonexistent/nam-tui-fixture/models")],
            ir: None,
            ir_hash: None,
            ir_normalize: true,
            ir_normalize_by: IrNormalizeBy::Peak,
            ir_low_cut_hz: 0,
            ir_high_cut_hz: 0,
            ir_engine: None,
            cab_enabled: false,
            input_db: 2.0,
            output_db: 1.0,
            quality: 1.0,
            bypass: false,
            calibrate_input: true,
            normalise_output: true,
            output_mode: None,
            interface_dbu: 12.0,
            gate_enabled: true,
            // The file is older than the choice of a gate.
            gate_type: SavedGateType::NamTui,
            gate_nam_threshold_db: -60.0,
            gate_threshold_db: -58.0,
            gate_position: SavedGatePosition::BeforeAmp,
            gate_hysteresis_db: 10.0,
            gate_attack_ms: 1.0,
            gate_hold_ms: 100,
            gate_release_ms: 30,
            gate_release_auto: false,
            gate_auto_max_ms: 400,
            gate_depth_db: None,
            gate_low_cut_hz: 0,
            gate_expander_threshold_db: -60.0,
            gate_expander_ratio: 2.0,
            gate_eco_threshold_db: -60.0,
            gate_classic_threshold_db: -60.0,
            gate_classic_hysteresis_db: 10.0,
            gate_classic_hold_ms: 43,
            gate_classic_fade_ms: 5,
            gate_after_input: false,
            activation_fast: false,
            oversample: 2,
            resampler_linear: false,
            quality_live: None,
            warm_up: None,
            layers: 0,
            dc_filter: false,
            limiter: SavedLimiter::Off,
            adaptive: true,
            adaptive_mode: 2,
            slim_override: 0,
        }
    }

    fn sample_settings(root: &Path) -> Settings {
        Settings {
            version: SETTINGS_VERSION,
            device: "hw:9,0".to_string(),
            period: 256,
            buffer: 1024,
            input_channel: 3,
            rt_priority: 80,
            no_rt: true,
            rt_hardening: true,
            hardening: None,
            cpu_sleep: None,
            transfer: None,
            model: Some(root.join("model.nam")),
            model_basename: Some("model.nam".to_string()),
            model_hash: Some("ab".repeat(32)),
            model_search_paths: vec![root.join("models"), root.join("other")],
            ir: Some(root.join("cab.wav")),
            ir_hash: Some("ef".repeat(32)),
            ir_normalize: false,
            ir_normalize_by: IrNormalizeBy::Loudness,
            ir_low_cut_hz: 95,
            ir_high_cut_hz: 6_500,
            ir_engine: Some(SavedIrEngine::Blocks64),
            cab_enabled: true,
            input_db: -3.5,
            output_db: 2.5,
            quality: 0.5,
            bypass: true,
            calibrate_input: false,
            normalise_output: false,
            output_mode: Some(SavedOutputMode::Calibrated),
            interface_dbu: 18.5,
            gate_enabled: true,
            gate_type: SavedGateType::NamRs,
            gate_nam_threshold_db: -52.0,
            gate_threshold_db: -45.0,
            gate_position: SavedGatePosition::AfterAmp,
            gate_hysteresis_db: 6.0,
            gate_attack_ms: 2.5,
            gate_hold_ms: 150,
            gate_release_ms: 40,
            gate_release_auto: true,
            gate_auto_max_ms: 650,
            gate_depth_db: Some(-24.0),
            gate_low_cut_hz: 90,
            gate_expander_threshold_db: -48.0,
            gate_expander_ratio: 3.5,
            gate_eco_threshold_db: -66.0,
            gate_classic_threshold_db: -57.0,
            gate_classic_hysteresis_db: 8.0,
            gate_classic_hold_ms: 90,
            gate_classic_fade_ms: 12,
            gate_after_input: true,
            activation_fast: true,
            oversample: 2,
            resampler_linear: true,
            quality_live: Some(true),
            warm_up: Some(false),
            layers: 7,
            dc_filter: true,
            limiter: SavedLimiter::TruePeak,
            adaptive: true,
            adaptive_mode: 2,
            slim_override: 2,
        }
    }

    fn assert_settings_eq(actual: &Settings, expected: &Settings) {
        assert_eq!(actual.version, expected.version);
        assert_eq!(actual.device, expected.device);
        assert_eq!(actual.period, expected.period);
        assert_eq!(actual.buffer, expected.buffer);
        assert_eq!(actual.input_channel, expected.input_channel);
        assert_eq!(actual.rt_priority, expected.rt_priority);
        assert_eq!(actual.no_rt, expected.no_rt);
        assert_eq!(actual.rt_hardening, expected.rt_hardening);
        assert_eq!(actual.hardening, expected.hardening);
        assert_eq!(actual.cpu_sleep, expected.cpu_sleep);
        assert_eq!(actual.transfer, expected.transfer);
        assert_eq!(actual.model, expected.model);
        assert_eq!(actual.model_basename, expected.model_basename);
        assert_eq!(actual.model_hash, expected.model_hash);
        assert_eq!(actual.model_search_paths, expected.model_search_paths);
        assert_eq!(actual.ir, expected.ir);
        assert_eq!(actual.ir_normalize, expected.ir_normalize);
        assert_eq!(actual.ir_normalize_by, expected.ir_normalize_by);
        assert_eq!(actual.ir_hash, expected.ir_hash);
        assert_eq!(actual.ir_low_cut_hz, expected.ir_low_cut_hz);
        assert_eq!(actual.ir_high_cut_hz, expected.ir_high_cut_hz);
        assert_eq!(actual.ir_engine, expected.ir_engine);
        assert_eq!(actual.cab_enabled, expected.cab_enabled);
        assert_eq!(actual.input_db, expected.input_db);
        assert_eq!(actual.output_db, expected.output_db);
        assert_eq!(actual.quality, expected.quality);
        assert_eq!(actual.bypass, expected.bypass);
        assert_eq!(actual.calibrate_input, expected.calibrate_input);
        assert_eq!(actual.normalise_output, expected.normalise_output);
        assert_eq!(actual.output_mode, expected.output_mode);
        assert_eq!(actual.interface_dbu, expected.interface_dbu);
        assert_eq!(actual.gate(), expected.gate());
        assert_eq!(actual.activation_fast, expected.activation_fast);
        assert_eq!(actual.oversample, expected.oversample);
        assert_eq!(actual.resampler_linear, expected.resampler_linear);
        assert_eq!(actual.quality_live, expected.quality_live);
        assert_eq!(actual.warm_up, expected.warm_up);
        assert_eq!(actual.layers, expected.layers);
        assert_eq!(actual.dc_filter, expected.dc_filter);
        assert_eq!(actual.limiter, expected.limiter);
        assert_eq!(actual.adaptive, expected.adaptive);
        assert_eq!(actual.adaptive_mode, expected.adaptive_mode);
        assert_eq!(actual.slim_override, expected.slim_override);
    }

    #[test]
    fn config_root_prefers_xdg_and_ignores_empty_and_relative_values() {
        let root = Settings::config_root_from(
            Some(std::ffi::OsString::from("/xdg")),
            Some(std::ffi::OsString::from("/nonexistent/nam-tui-home")),
        )
        .expect("root");
        assert_eq!(root, PathBuf::from("/xdg"));
        assert_eq!(
            root.join("nam-tui/settings.json"),
            PathBuf::from("/xdg/nam-tui/settings.json")
        );

        // An empty XDG value is ignored: HOME/.config wins.
        assert_eq!(
            Settings::config_root_from(
                Some(std::ffi::OsString::new()),
                Some(std::ffi::OsString::from("/nonexistent/nam-tui-home")),
            ),
            Some(PathBuf::from("/nonexistent/nam-tui-home/.config"))
        );
        // A relative XDG value is ignored too.
        assert_eq!(
            Settings::config_root_from(
                Some(std::ffi::OsString::from("rel")),
                Some(std::ffi::OsString::from("/nonexistent/nam-tui-home")),
            ),
            Some(PathBuf::from("/nonexistent/nam-tui-home/.config"))
        );
    }

    #[test]
    fn config_root_needs_an_absolute_home() {
        assert_eq!(
            Settings::config_root_from(None, Some(std::ffi::OsString::new())),
            None
        );
        assert_eq!(
            Settings::config_root_from(None, Some(std::ffi::OsString::from("rel"))),
            None
        );
        assert_eq!(
            Settings::config_root_from(None, Some(std::ffi::OsString::from("/h"))),
            Some(PathBuf::from("/h/.config"))
        );
    }

    #[test]
    fn config_root_falls_back_to_home_dot_config() {
        assert_eq!(
            Settings::config_root_from(
                None,
                Some(std::ffi::OsString::from("/nonexistent/nam-tui-home"))
            ),
            Some(PathBuf::from("/nonexistent/nam-tui-home/.config"))
        );
    }

    #[test]
    fn config_root_is_none_without_xdg_or_home() {
        assert_eq!(Settings::config_root_from(None, None), None);
    }

    #[test]
    fn missing_settings_file_is_none() {
        let dir = TempDir::new("l1");
        let loaded = Settings::load_from(&dir.path().join("missing.json")).expect("load");
        assert!(loaded.is_none());
    }

    #[test]
    fn load_reads_from_the_given_root() {
        let dir = TempDir::new("l2");
        let config_dir = dir.path().join("nam-tui");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        std::fs::write(
            config_dir.join("settings.json"),
            br#"{"version":1,"input_db":-2.0}"#,
        )
        .expect("settings");
        let loaded = Settings::load(Some(dir.path()))
            .expect("load")
            .expect("present");
        assert_eq!(loaded.input_db, -2.0);
    }

    #[test]
    fn corrupt_settings_file_is_an_error() {
        let dir = TempDir::new("l3");
        let path = dir.file("bad.json", b"not json");
        let error = Settings::load_from(&path).expect_err("corrupt");
        assert!(error.contains("is corrupted"), "{error}");
    }

    #[test]
    fn newer_settings_version_is_an_error() {
        let dir = TempDir::new("l4");
        let path = dir.file("newer.json", br#"{"version":2}"#);
        let error = Settings::load_from(&path).expect_err("version");
        assert!(error.contains("uses version 2 (supported: 1)"), "{error}");
    }

    #[test]
    fn partial_settings_use_field_defaults() {
        let dir = TempDir::new("l5");
        let path = dir.file(
            "partial.json",
            br#"{"version":1,"device":"hw:1,0","period":256,"buffer":512,"input_db":-3.0,"gate_enabled":true,"gate_threshold_db":-45.0,"adaptive":true}"#,
        );
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        let defaults = Settings::default();
        assert_eq!(loaded.version, 1);
        assert_eq!(loaded.device, "hw:1,0");
        assert_eq!(loaded.period, 256);
        assert_eq!(loaded.buffer, 512);
        assert_eq!(loaded.input_channel, defaults.input_channel);
        assert_eq!(loaded.rt_priority, defaults.rt_priority);
        assert_eq!(loaded.no_rt, defaults.no_rt);
        assert_eq!(loaded.rt_hardening, defaults.rt_hardening);
        assert_eq!(loaded.cpu_sleep, None);
        assert_eq!(loaded.transfer, None);
        assert_eq!(loaded.model, defaults.model);
        assert_eq!(loaded.model_basename, defaults.model_basename);
        assert_eq!(loaded.model_hash, defaults.model_hash);
        assert_eq!(loaded.model_search_paths, defaults.model_search_paths);
        assert_eq!(loaded.ir, defaults.ir);
        assert_eq!(loaded.ir_normalize, defaults.ir_normalize);
        assert_eq!(loaded.cab_enabled, defaults.cab_enabled);
        assert_eq!(loaded.input_db, -3.0);
        assert_eq!(loaded.output_db, defaults.output_db);
        assert_eq!(loaded.quality, defaults.quality);
        assert_eq!(loaded.bypass, defaults.bypass);
        assert!(loaded.gate_enabled);
        assert_eq!(loaded.gate_threshold_db, -45.0);
        // A file without a gate type has the gate of 0.3.
        assert_eq!(loaded.gate_type, SavedGateType::NamTui);
        assert_eq!(loaded.gate_hysteresis_db, 10.0);
        assert_eq!(loaded.gate_hold_ms, 100);
        assert_eq!(loaded.gate_release_ms, 30);
        assert!(!loaded.gate_release_auto);
        assert_eq!(loaded.activation_fast, defaults.activation_fast);
        assert_eq!(loaded.oversample, defaults.oversample);
        assert!(loaded.adaptive);
        assert_eq!(loaded.adaptive_mode, defaults.adaptive_mode);
        assert_eq!(loaded.slim_override, defaults.slim_override);
    }

    #[test]
    fn read_error_other_than_not_found_is_an_error() {
        let dir = TempDir::new("l6");
        let error =
            Settings::load_from(dir.path()).expect_err("a directory is not a settings file");
        assert_eq!(
            error,
            format!(
                "reading {}: Is a directory (os error 21)",
                dir.path().display()
            )
        );
    }

    #[test]
    fn save_then_load_round_trips_every_field() {
        let dir = TempDir::new("s1");
        let settings = sample_settings(dir.path());
        settings.save(Some(dir.path())).expect("save");
        let loaded = Settings::load(Some(dir.path()))
            .expect("load")
            .expect("present");
        assert_settings_eq(&loaded, &settings);
    }

    #[test]
    fn save_creates_parents_and_leaves_no_temp_file() {
        let dir = TempDir::new("s2");
        let settings = sample_settings(dir.path());
        let path = dir.path().join("a/b/settings.json");
        settings.save_to(&path).expect("save");
        assert!(path.is_file());
        assert!(!dir.path().join("a/b/settings.json.tmp").exists());
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        assert_settings_eq(&loaded, &settings);
    }

    #[test]
    fn save_reports_a_parent_that_is_a_file() {
        let dir = TempDir::new("s3");
        let parent = dir.file("parent", b"x");
        let error = Settings::default()
            .save_to(&parent.join("settings.json"))
            .expect_err("parent is a file");
        assert!(error.starts_with("creating"), "{error}");
    }

    #[test]
    fn save_without_a_root_is_an_error() {
        let error = Settings::default().save(None).expect_err("no root");
        assert_eq!(error, "configuration directory not found");
    }

    #[test]
    fn save_leaves_only_the_target_file() {
        let dir = TempDir::new("s3-only");
        let path = dir.path().join("settings.json");
        Settings::default().save_to(&path).expect("save");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("settings.json")]);
    }

    #[test]
    fn failed_rename_leaves_no_temporary_file() {
        let dir = TempDir::new("s4-rename");
        let target = dir.path().join("settings.json");
        std::fs::create_dir(&target).expect("target dir");
        let error = Settings::default()
            .save_to(&target)
            .expect_err("rename onto a directory fails");
        assert!(error.starts_with("renaming "), "{error}");
        let names: Vec<_> = std::fs::read_dir(dir.path())
            .expect("read dir")
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("settings.json")]);
    }

    #[test]
    fn concurrent_saves_do_not_collide() {
        let dir = TempDir::new("s5-concurrent");
        let target = dir.path().join("settings.json");
        let first_target = target.clone();
        let second_target = target.clone();
        let first = std::thread::spawn(move || {
            for _ in 0..5 {
                Settings::default()
                    .save_to(&first_target)
                    .expect("first save");
            }
        });
        let second = std::thread::spawn(move || {
            for _ in 0..5 {
                Settings::default()
                    .save_to(&second_target)
                    .expect("second save");
            }
        });
        first.join().expect("first thread");
        second.join().expect("second thread");
        Settings::load_from(&target)
            .expect("load")
            .expect("present");
        let temporaries = std::fs::read_dir(dir.path())
            .expect("read dir")
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(temporaries, 0, "temporary files left behind");
    }

    #[test]
    fn preset_round_trips_every_field() {
        let dir = TempDir::new("p1");
        let settings = sample_settings(dir.path());
        settings
            .save_preset(Some(dir.path()), "round trip")
            .expect("save preset");
        assert!(dir.path().join("round trip.json").is_file());
        let loaded = Settings::load_preset(Some(dir.path()), "round trip")
            .expect("load preset")
            .expect("present");
        assert_settings_eq(&loaded, &settings);
    }

    #[test]
    fn preset_name_length_limit_is_sixty_four_characters() {
        let dir = TempDir::new("p2");
        let settings = Settings::default();
        let name = "x".repeat(64);
        settings
            .save_preset(Some(dir.path()), &name)
            .expect("64 bytes");
        assert!(dir.path().join(format!("{name}.json")).is_file());
        let error = settings
            .save_preset(Some(dir.path()), &"x".repeat(65))
            .expect_err("65 bytes");
        assert!(error.contains("64 characters max"), "{error}");
    }

    #[test]
    fn preset_names_are_validated_and_trimmed() {
        let dir = TempDir::new("p3");
        let settings = Settings::default();
        for name in ["", "bad/name", "bad\\name"] {
            assert!(
                settings.save_preset(Some(dir.path()), name).is_err(),
                "name {name:?} must be rejected"
            );
        }
        settings
            .save_preset(Some(dir.path()), "  ok  ")
            .expect("trimmed name");
        assert!(dir.path().join("ok.json").is_file());
    }

    #[test]
    fn preset_names_lists_json_files_sorted() {
        let dir = TempDir::new("p4");
        dir.file("b.json", b"{}");
        dir.file("A.json", b"{}");
        dir.file("notes.txt", b"x");
        assert_eq!(
            Settings::preset_names(dir.path()),
            vec!["A".to_string(), "b".to_string()]
        );
    }

    // The 64 limit counts characters, not bytes (`Settings::preset_path`).
    #[test]
    fn preset_name_limit_counts_characters() {
        let dir = TempDir::new("p8");
        let settings = Settings::default();
        let name = "é".repeat(64);
        settings
            .save_preset(Some(dir.path()), &name)
            .expect("64 characters");
        assert!(dir.path().join(format!("{name}.json")).is_file());
        let error = settings
            .save_preset(Some(dir.path()), &"é".repeat(65))
            .expect_err("65 characters");
        assert!(error.contains("64 characters max"), "{error}");
    }

    // One trailing ".json" is stripped before building the path
    // (`Settings::preset_path`), so "x.json" is neither doubled nor missing.
    #[test]
    fn json_suffix_is_not_doubled() {
        let dir = TempDir::new("p9");
        let settings = Settings::default();
        settings.save_preset(Some(dir.path()), "x").expect("save x");
        assert!(dir.path().join("x.json").is_file());
        assert!(Settings::load_preset(Some(dir.path()), "x.json")
            .expect("load x.json")
            .is_some());
        settings
            .save_preset(Some(dir.path()), "y.json")
            .expect("save y.json");
        assert!(dir.path().join("y.json").is_file());
        assert!(!dir.path().join("y.json.json").exists());
    }

    // `Settings::preset_names` keeps regular files only; the extension check
    // stays case-sensitive, so "U.JSON" is not listed.
    #[test]
    fn preset_names_lists_regular_files_only() {
        let dir = TempDir::new("p10");
        dir.file("a.json", b"{}");
        std::fs::create_dir(dir.path().join("d.json")).expect("directory");
        dir.file("U.JSON", b"{}");
        dir.file("notes.txt", b"x");
        assert_eq!(Settings::preset_names(dir.path()), vec!["a".to_string()]);
    }

    #[test]
    fn presets_dir_is_root_slash_nam_tui_slash_presets() {
        assert_eq!(
            Settings::presets_dir(Some(Path::new("/cfg"))),
            Some(PathBuf::from("/cfg/nam-tui/presets"))
        );
        assert_eq!(Settings::presets_dir(None), None);
    }

    #[test]
    fn existing_preset_round_trips_every_field() {
        let dir = TempDir::new("q1");
        let settings = sample_settings(dir.path());
        settings
            .save_preset(Some(dir.path()), "round trip")
            .expect("save preset");
        let loaded = Settings::load_preset(Some(dir.path()), "round trip")
            .expect("load preset")
            .expect("present");
        assert_settings_eq(&loaded, &settings);
    }

    #[test]
    fn missing_preset_is_none() {
        let dir = TempDir::new("q2");
        let loaded = Settings::load_preset(Some(dir.path()), "missing").expect("load");
        assert!(loaded.is_none());
    }

    #[test]
    fn corrupt_preset_is_an_error() {
        let dir = TempDir::new("q3");
        dir.file("bad.json", b"not json");
        let error = Settings::load_preset(Some(dir.path()), "bad").expect_err("corrupt");
        assert!(error.contains("is corrupted"), "{error}");
    }

    #[test]
    fn apply_to_config_copies_every_config_field() {
        let dir = TempDir::new("c1");
        let model = dir.file("amp.nam", b"x");
        let ir = dir.file("cab.wav", b"x");
        let settings = Settings {
            device: "hw:9,0".to_string(),
            period: 256,
            buffer: 1024,
            input_channel: 3,
            rt_priority: 80,
            no_rt: true,
            hardening: Some(Hardening::On),
            cpu_sleep: Some(CpuSleep::Deep),
            transfer: Some(Transfer::Mmap),
            model: Some(model.clone()),
            ir: Some(ir.clone()),
            ir_normalize: false,
            ..Settings::default()
        };
        let mut config = Config {
            models_dirs: vec![dir.path().to_path_buf()],
            ir_dirs: vec![dir.path().to_path_buf()],
            ..Config::default()
        };
        settings.apply_to_config(&mut config);
        assert_eq!(config.device, "hw:9,0");
        assert_eq!(config.period, 256);
        assert_eq!(config.buffer, 1024);
        assert_eq!(config.input_channel, 3);
        assert_eq!(config.rt_priority, 80);
        assert!(config.no_rt);
        assert_eq!(config.rt_hardening, Hardening::On);
        assert_eq!(config.model.as_deref(), Some(model.as_path()));
        assert_eq!(config.initial_ir.as_deref(), Some(ir.as_path()));
        assert_eq!(config.ir_shape.normalize, IrNormalize::Off);
    }

    #[test]
    fn a_new_installation_starts_with_the_gate_of_the_engine() {
        assert_eq!(Settings::default().gate(), GateSettings::default());
        assert_eq!(GateSettings::default().kind, GateKind::NamRs);
        let controls = Controls::new();
        assert_eq!(controls.gate(), GateSettings::default());
    }

    #[test]
    fn the_gate_type_and_position_survive_unknown_names() {
        let gate = |json: &str| {
            serde_json::from_str::<Settings>(json)
                .expect("settings")
                .gate()
        };
        let known = gate(r#"{"gate_type":"nam-rs","gate_position":"after-amp"}"#);
        assert_eq!(known.kind, GateKind::NamRs);
        assert_eq!(known.position, GatePosition::AfterAmp);
        let known = gate(r#"{"gate_type":"nam-tui","gate_position":"before-amp"}"#);
        assert_eq!(known.kind, GateKind::NamTui);
        assert_eq!(known.position, GatePosition::BeforeAmp);
        let later = gate(r#"{"gate_type":"later","gate_position":"later"}"#);
        assert_eq!(later.kind, GateKind::NamTui);
        assert_eq!(later.position, GatePosition::BeforeAmp);
        assert_eq!(gate("{}").depth_db, None);
        assert_eq!(gate(r#"{"gate_depth_db":-12.0}"#).depth_db, Some(-12.0));
    }

    /// 0.3 knows `normalise_output` alone, and its files have no `output_mode`.
    #[test]
    fn the_output_mode_reads_the_files_of_0_3() {
        // Without a file, nam-tui measures; with one, it does as before.
        assert_eq!(Settings::default().output_mode(), OutputMode::Measured);
        let read = |json: &str| {
            serde_json::from_str::<Settings>(json)
                .expect("settings")
                .output_mode()
        };
        for (json, expected) in [
            ("{}", OutputMode::Normalized),
            (r#"{"normalise_output":true}"#, OutputMode::Normalized),
            (r#"{"normalise_output":false}"#, OutputMode::Raw),
            (
                r#"{"normalise_output":true,"output_mode":"raw"}"#,
                OutputMode::Raw,
            ),
            (
                r#"{"normalise_output":true,"output_mode":"calibrated"}"#,
                OutputMode::Calibrated,
            ),
            (
                r#"{"normalise_output":false,"output_mode":"normalized"}"#,
                OutputMode::Normalized,
            ),
            (r#"{"output_mode":"measured"}"#, OutputMode::Measured),
            (r#"{"output_mode":"later"}"#, OutputMode::Normalized),
        ] {
            assert_eq!(read(json), expected, "{json}");
        }
        for (mode, name) in [
            (OutputMode::Raw, "raw"),
            (OutputMode::Normalized, "normalized"),
            (OutputMode::Calibrated, "calibrated"),
            (OutputMode::Measured, "measured"),
        ] {
            let settings = Settings {
                output_mode: Some(mode.into()),
                ..Settings::default()
            };
            let value = serde_json::to_value(&settings).expect("json");
            assert_eq!(value["output_mode"], name);
            assert_eq!(settings.output_mode(), mode);
        }
    }

    /// 0.3 knows `rt_hardening` alone, and its files have no `hardening`.
    /// Without a file at all, hardening is automatic.
    #[test]
    fn the_hardening_reads_the_files_of_0_3() {
        assert_eq!(Settings::default().hardening(), Hardening::Auto);
        for (json, expected) in [
            (r#"{"rt_hardening":true}"#, Hardening::On),
            (r#"{"rt_hardening":false}"#, Hardening::Off),
            (r#"{"rt_hardening":true,"hardening":"off"}"#, Hardening::Off),
            (
                r#"{"rt_hardening":false,"hardening":"auto"}"#,
                Hardening::Auto,
            ),
            (r#"{"hardening":"later"}"#, Hardening::Auto),
        ] {
            let settings = serde_json::from_str::<Settings>(json).expect("settings");
            assert_eq!(settings.hardening(), expected, "{json}");
            let mut config = Config::default();
            settings.apply_to_config(&mut config);
            assert_eq!(config.rt_hardening, expected, "{json}");
        }
        for hardening in [Hardening::Off, Hardening::On, Hardening::Auto] {
            let settings = Settings {
                hardening: Some(hardening),
                ..Settings::default()
            };
            let value = serde_json::to_value(&settings).expect("json");
            assert_eq!(value["hardening"], hardening.label().to_lowercase());
        }
    }

    /// 0.3 reads `ir_normalize` alone, and only knew the peak: a file without a
    /// method, or with one this version does not know, keeps it.  A new
    /// installation starts from the loudness.
    #[test]
    fn the_ir_normalization_has_its_switch_and_its_method() {
        let read = |json: &str| {
            serde_json::from_str::<Settings>(json)
                .expect("settings")
                .ir_normalization()
        };
        assert_eq!(
            Settings::default().ir_normalization(),
            IrNormalize::Loudness
        );
        assert_eq!(read("{}"), IrNormalize::Peak);
        assert_eq!(read(r#"{"ir_normalize":true}"#), IrNormalize::Peak);
        for (method, expected) in [
            ("peak", IrNormalize::Peak),
            ("loudness", IrNormalize::Loudness),
            ("loudness-nam-rs", IrNormalize::LoudnessNamRs),
            ("rms", IrNormalize::Rms),
            ("legacy", IrNormalize::Legacy),
            ("later", IrNormalize::Peak),
        ] {
            let json =
                |on: bool| format!(r#"{{"ir_normalize":{on},"ir_normalize_by":"{method}"}}"#);
            assert_eq!(read(&json(true)), expected, "{method}");
            assert_eq!(read(&json(false)), IrNormalize::Off, "{method}");
            let saved = serde_json::to_value(IrNormalizeBy::from(expected)).expect("json");
            assert_eq!(saved == method, method != "later");
        }
        let value = serde_json::to_value(Settings {
            ir_normalize_by: IrNormalize::Loudness.into(),
            ..Settings::default()
        })
        .expect("json");
        assert_eq!(value["ir_normalize"], true);
        assert_eq!(value["ir_normalize_by"], "loudness");
    }

    #[test]
    fn trace_options_stay_out_of_the_settings() {
        // `CliOverrides` only names options that also have a saved
        // setting.  `--trace` and `--trace-seconds` have none, so the settings
        // never serialize them and `apply_to_config` never touches them.
        let json = serde_json::to_value(Settings::default()).expect("settings json");
        let object = json.as_object().expect("settings object");
        assert!(!object.contains_key("trace"));
        assert!(!object.contains_key("trace_seconds"));
        let mut config = Config {
            trace: Some(std::path::PathBuf::from("trace.tsv")),
            trace_seconds: 42,
            trace_seconds_given: true,
            ..Config::default()
        };
        Settings::default().apply_to_config(&mut config);
        assert_eq!(config.trace, Some(std::path::PathBuf::from("trace.tsv")));
        assert_eq!(config.trace_seconds, 42);
        assert!(config.trace_seconds_given);
    }

    #[test]
    fn apply_to_config_clamps_period_buffer_channel_and_priority() {
        let dir = TempDir::new("c2");
        let mut config = Config {
            models_dirs: vec![dir.path().to_path_buf()],
            ir_dirs: vec![dir.path().to_path_buf()],
            ..Config::default()
        };

        Settings {
            period: 4,
            buffer: 100,
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.period, 8);
        assert_eq!(config.buffer, 64);

        Settings {
            period: 4,
            buffer: 10,
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.period, 8);
        assert_eq!(config.buffer, 16);

        Settings {
            period: 5000,
            buffer: 60000,
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.period, 1024);
        assert_eq!(config.buffer, 8192);

        Settings {
            input_channel: 99,
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.input_channel, 31);

        Settings {
            rt_priority: 0,
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.rt_priority, 1);

        Settings {
            rt_priority: 200,
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.rt_priority, 99);
    }

    #[test]
    fn apply_to_config_guards_the_device_string() {
        let dir = TempDir::new("c3");
        let base = Config {
            models_dirs: vec![dir.path().to_path_buf()],
            ir_dirs: vec![dir.path().to_path_buf()],
            ..Config::default()
        };

        for device in ["hw:", "plughw:0"] {
            let mut config = base.clone();
            Settings {
                device: device.to_string(),
                ..Settings::default()
            }
            .apply_to_config(&mut config);
            assert_eq!(config.device, "hw:0,0", "device {device:?}");
        }

        let mut config = base;
        Settings {
            device: "hw:1,0".to_string(),
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.device, "hw:1,0");
    }

    #[test]
    fn apply_to_config_canonicalizes_every_device_form() {
        for (device, expected) in [
            ("4", "hw:4,0"),
            ("4,1", "hw:4,1"),
            ("U192k", "hw:CARD=U192k,DEV=0"),
            ("hw:U192k,1", "hw:CARD=U192k,DEV=1"),
            ("hw:4", "hw:4,0"),
        ] {
            let mut config = Config::default();
            Settings {
                device: device.to_string(),
                ..Settings::default()
            }
            .apply_to_config(&mut config);
            assert_eq!(config.device, expected, "device {device:?}");
        }
    }

    /// The content decides, wherever the file is; another amp of the same name
    /// is not the one that was saved.
    #[test]
    fn a_model_that_moved_is_known_by_its_content() {
        // Longer than the buffer the file is read with.
        const HASH: &str = "66915c0872933db504e7578828dd85b7e74a4e0a061f9756793b89c4151bd4b5";
        let dir = TempDir::new("c4");
        let place = |folder: &str, bytes: &[u8]| {
            let path = dir.path().join(folder).join("amp.nam");
            std::fs::create_dir_all(path.parent().expect("folder")).expect("folder");
            std::fs::write(&path, bytes).expect("model");
            path
        };
        let other = place("a", b"x");
        let mine = place("z", &vec![b'a'; 70_000]);
        assert_eq!(file_hash(&mine).as_deref(), Some(HASH));
        let folder = |path: &Path| path.parent().expect("folder").to_path_buf();
        let (others, all) = ([folder(&other)], [dir.path().to_path_buf()]);

        let saved = |hash: Option<&str>, dirs: &[PathBuf]| Settings {
            model: Some(PathBuf::from("/missing/amp.nam")),
            model_basename: Some("AMP.nam".to_string()),
            model_hash: hash.map(str::to_string),
            model_search_paths: dirs.to_vec(),
            ..Settings::default()
        };
        // In the folders of this session, then in those of the one that saved it.
        let found = saved(Some(HASH), &[]).find_model(&all);
        assert_eq!(found.as_ref(), Some(&mine));
        let found = saved(Some(HASH), &all).find_model(&others);
        assert_eq!(found.as_ref(), Some(&mine));
        assert_eq!(saved(Some(HASH), &[]).find_model(&others), None);
        // Without a hash, only a name that is alone tells.
        assert_eq!(saved(None, &[]).find_model(&others), Some(other));
        assert_eq!(saved(None, &[]).find_model(&all), None);
        // A file in its place needs no search.
        let mut here = saved(Some("0"), &[]);
        here.model = Some(mine.clone());
        assert_eq!(here.find_model(&[]), Some(mine));

        let mut config = Config::default();
        saved(Some(HASH), &all).apply_to_config(&mut config);
        assert_eq!(config.model, None);
    }

    #[test]
    fn an_unreadable_file_is_put_aside_under_a_free_name() {
        let root = TempDir::new("aside");
        assert_eq!(Settings::keep_unreadable(None), Ok(None));
        assert_eq!(Settings::keep_unreadable(Some(root.path())), Ok(None));
        let folder = root.path().join("nam-tui");
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join("settings.json");
        for name in [
            "settings.json.bad",
            "settings.json.bad2",
            "settings.json.bad3",
        ] {
            std::fs::write(&path, name).expect("file");
            let kept = Settings::keep_unreadable(Some(root.path())).expect("kept");
            assert_eq!(kept, Some(folder.join(name)));
            assert!(!path.exists());
        }
        for name in [
            "settings.json.bad",
            "settings.json.bad2",
            "settings.json.bad3",
        ] {
            let kept = std::fs::read_to_string(folder.join(name)).expect("kept");
            assert_eq!(kept, name);
        }
    }

    #[test]
    fn apply_to_config_drops_ir_files_that_are_not_wav_or_missing() {
        let dir = TempDir::new("c5");
        let existing_txt = dir.file("cab.txt", b"x");
        let existing_wav = dir.file("cab.wav", b"x");
        let mut config = Config {
            models_dirs: vec![dir.path().to_path_buf()],
            ir_dirs: vec![dir.path().to_path_buf()],
            ..Config::default()
        };

        Settings {
            ir: Some(existing_txt),
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.initial_ir, None);

        Settings {
            ir: Some(dir.path().join("missing.wav")),
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.initial_ir, None);

        Settings {
            ir: Some(existing_wav.clone()),
            ir_normalize: false,
            ..Settings::default()
        }
        .apply_to_config(&mut config);
        assert_eq!(config.initial_ir.as_deref(), Some(existing_wav.as_path()));
        assert_eq!(config.ir_shape.normalize, IrNormalize::Off);
    }

    #[test]
    fn apply_to_controls_copies_every_field_in_range() {
        let settings = Settings {
            input_db: -3.5,
            output_db: 2.5,
            quality: 0.5,
            bypass: true,
            gate_enabled: true,
            gate_threshold_db: -45.0,
            gate_hysteresis_db: 6.0,
            gate_hold_ms: 150,
            gate_release_ms: 40,
            activation_fast: true,
            oversample: 2,
            resampler_linear: true,
            quality_live: Some(true),
            warm_up: Some(false),
            adaptive_mode: 2,
            adaptive: false,
            slim_override: 2,
            cab_enabled: true,
            ..Settings::default()
        };
        let controls = Controls::new();
        settings.apply_to_controls(&controls);
        assert_eq!(controls.input_db(), -3.5);
        assert_eq!(controls.output_db(), 2.5);
        assert_eq!(controls.quality(), 0.5);
        assert!(controls.linear_resampler() && controls.quality_live() && !controls.warm_up());
        assert!(controls.bypass());
        assert!(controls.gate_enabled());
        assert_eq!(controls.gate_threshold_db(), -45.0);
        assert_eq!(controls.gate_hysteresis_db(), 6.0);
        assert_eq!(controls.gate_hold_ms(), 150);
        assert_eq!(controls.gate_release_ms(), 40);
        assert!(controls.activation_fast());
        assert_eq!(controls.oversample(), 2);
        assert_eq!(controls.adaptive_mode(), AdaptiveComputeMode::Aggressive);
        assert_eq!(controls.slim_override(), SlimOverride::ForceLite);
        assert!(controls.cab_enabled());
    }

    #[test]
    fn apply_to_controls_clamps_and_keeps_non_finite_values() {
        let settings = Settings {
            input_db: 25.0,
            output_db: -25.0,
            quality: 1.5,
            gate_threshold_db: -100.0,
            gate_hysteresis_db: 50.0,
            gate_hold_ms: 1_000,
            gate_release_ms: 0,
            oversample: 3,
            ..Settings::default()
        };
        let controls = Controls::new();
        settings.apply_to_controls(&controls);
        assert_eq!(controls.input_db(), 20.0);
        assert_eq!(controls.output_db(), -20.0);
        assert_eq!(controls.quality(), 1.0);
        assert_eq!(controls.gate_threshold_db(), -100.0);
        assert_eq!(controls.gate_hysteresis_db(), 40.0);
        assert_eq!(controls.gate_hold_ms(), 500);
        assert_eq!(controls.gate_release_ms(), 1);
        assert_eq!(controls.oversample(), 2);

        let controls = Controls::new();
        controls.set_input_db(1.5);
        controls.set_output_db(-1.5);
        controls.set_quality(0.25);
        controls.set_gate_threshold_db(-45.0);
        controls.set_gate_hysteresis_db(5.0);
        Settings {
            input_db: f32::NAN,
            output_db: f32::NAN,
            quality: f32::NAN,
            gate_threshold_db: f32::NAN,
            gate_hysteresis_db: f32::NAN,
            ..Settings::default()
        }
        .apply_to_controls(&controls);
        assert_eq!(controls.input_db(), 1.5);
        assert_eq!(controls.output_db(), -1.5);
        assert_eq!(controls.quality(), 0.25);
        assert_eq!(controls.gate_threshold_db(), -45.0);
        assert_eq!(controls.gate_hysteresis_db(), 5.0);
    }

    #[test]
    fn apply_to_controls_maps_adaptive_mode() {
        for (mode, adaptive, expected) in [
            (0u8, false, AdaptiveComputeMode::Off),
            (0, true, AdaptiveComputeMode::Conservative),
            (1, false, AdaptiveComputeMode::Conservative),
            (2, true, AdaptiveComputeMode::Aggressive),
            (3, false, AdaptiveComputeMode::Off),
        ] {
            let settings = Settings {
                adaptive_mode: mode,
                adaptive,
                ..Settings::default()
            };
            let controls = Controls::new();
            settings.apply_to_controls(&controls);
            assert_eq!(
                controls.adaptive_mode(),
                expected,
                "mode {mode}, adaptive {adaptive}"
            );
        }
    }

    #[test]
    fn the_ir_engine_is_read_by_name() {
        for (saved, engine) in [
            ("nam-tui", IrEngine::NamTui),
            ("auto", IrEngine::Auto),
            ("direct", IrEngine::Direct),
            ("blocks-32", IrEngine::Blocks32),
            ("blocks-64", IrEngine::Blocks64),
            ("blocks-128", IrEngine::Blocks128),
            ("blocks-256", IrEngine::Blocks256),
        ] {
            let json = format!(r#"{{"ir_engine":"{saved}"}}"#);
            let settings: Settings = serde_json::from_str(&json).expect("settings");
            assert_eq!(settings.ir_shape().engine, engine);
            let written = serde_json::to_value(SavedIrEngine::from(engine)).expect("name");
            assert_eq!(written, saved);
        }
        for other in ["{}", r#"{"ir_engine":"from a later version"}"#] {
            let settings: Settings = serde_json::from_str(other).expect("settings");
            assert_eq!(settings.ir_shape().engine, IrEngine::NamTui);
        }
    }

    #[test]
    fn the_output_steps_are_read_by_name_and_apart_from_the_sound() {
        for (saved, kind) in [
            ("off", LimiterKind::Off),
            ("soft", LimiterKind::Soft),
            ("true-peak", LimiterKind::TruePeak),
            ("from a later version", LimiterKind::Off),
        ] {
            let json = format!(r#"{{"dc_filter":true,"limiter":"{saved}"}}"#);
            let settings: Settings = serde_json::from_str(&json).expect("settings");
            let controls = Controls::default();
            controls.set_limiter(LimiterKind::Soft);
            settings.apply_to_controls(&controls);
            assert_eq!(
                (controls.dc_filter(), controls.limiter()),
                (false, LimiterKind::Soft),
                "a preset leaves them alone"
            );
            settings.apply_output_to_controls(&controls);
            assert_eq!((controls.dc_filter(), controls.limiter()), (true, kind));
        }
        for kind in LimiterKind::ALL {
            let settings = Settings {
                limiter: kind.into(),
                ..Settings::default()
            };
            assert_eq!(settings.limiter(), kind);
        }
        // A file from before them.
        let old: Settings = serde_json::from_str("{}").expect("settings");
        assert_eq!((old.dc_filter, old.limiter()), (false, LimiterKind::Off));
    }

    #[test]
    fn apply_to_controls_maps_slim_override() {
        for (value, expected) in [
            (0u8, SlimOverride::Auto),
            (1, SlimOverride::ForceFull),
            (2, SlimOverride::ForceLite),
            (3, SlimOverride::Auto),
        ] {
            let settings = Settings {
                slim_override: value,
                ..Settings::default()
            };
            let controls = Controls::new();
            settings.apply_to_controls(&controls);
            assert_eq!(controls.slim_override(), expected, "slim {value}");
        }
    }

    #[test]
    fn interface_level_defaults_to_twelve_and_sanitizes_invalid_values() {
        assert_eq!(Settings::default().interface_dbu, 12.0);
        let dir = TempDir::new("interface");
        for (index, (bytes, expected)) in [
            (&br#"{"version":1}"#[..], 12.0),
            (&br#"{"version":1,"interface_dbu":-60.0}"#[..], -60.0),
            (&br#"{"version":1,"interface_dbu":60.0}"#[..], 60.0),
            (&br#"{"version":1,"interface_dbu":61.0}"#[..], 12.0),
            (&br#"{"version":1,"interface_dbu":-61.0}"#[..], 12.0),
        ]
        .into_iter()
        .enumerate()
        {
            let path = dir.file(&format!("settings-{index}.json"), bytes);
            let loaded = Settings::load_from(&path).expect("load").expect("present");
            assert_eq!(loaded.interface_dbu, expected, "case {index}");
        }

        let missing = dir.file("empty-preset.json", b"{}");
        let preset = Settings::load_preset(Some(dir.path()), "empty-preset")
            .expect("load preset")
            .expect("present");
        assert_eq!(preset.interface_dbu, 12.0);
        assert!(missing.is_file());

        let invalid = dir.file(
            "invalid-preset.json",
            br#"{"version":1,"interface_dbu":100.0}"#,
        );
        let preset = Settings::load_preset(Some(dir.path()), "invalid-preset")
            .expect("load preset")
            .expect("present");
        assert_eq!(preset.interface_dbu, 12.0);
        assert!(invalid.is_file());

        for value in [f32::NAN, f32::INFINITY, 100.0, -100.0] {
            let settings = Settings {
                interface_dbu: value,
                ..Settings::default()
            };
            let mut config = Config::default();
            settings.apply_to_config(&mut config);
            assert_eq!(config.interface_dbu, 12.0, "value {value}");
        }
    }

    #[test]
    fn fixture_loads_all_fields() {
        let loaded = Settings::load_from(&fixture_path())
            .expect("load fixture")
            .expect("present");
        assert_settings_eq(&loaded, &fixture_settings());
    }

    #[test]
    fn fixture_without_six_fields_uses_their_defaults() {
        let bytes = std::fs::read(fixture_path()).expect("fixture");
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        let object = value.as_object_mut().expect("object");
        for key in [
            "period",
            "input_db",
            "gate_threshold_db",
            "oversample",
            "adaptive_mode",
            "model_hash",
        ] {
            assert!(object.remove(key).is_some(), "fixture must contain {key}");
        }
        let dir = TempDir::new("f2");
        let path = dir.file("partial.json", &serde_json::to_vec(&value).expect("json"));
        let loaded = Settings::load_from(&path).expect("load").expect("present");
        let mut expected = fixture_settings();
        expected.period = 128;
        expected.input_db = 0.0;
        expected.gate_threshold_db = -60.0;
        expected.oversample = 0;
        expected.adaptive_mode = 0;
        expected.model_hash = None;
        assert_settings_eq(&loaded, &expected);
    }

    #[test]
    fn fixture_applies_to_config_and_controls() {
        let loaded = Settings::load_from(&fixture_path())
            .expect("load")
            .expect("present");
        let dir = TempDir::new("f3");
        let mut config = Config {
            models_dirs: vec![dir.path().to_path_buf()],
            ir_dirs: vec![dir.path().to_path_buf()],
            ..Config::default()
        };
        loaded.apply_to_config(&mut config);
        assert_eq!(config.device, "hw:CARD=U192k,DEV=0");
        assert_eq!(config.period, 24);
        assert_eq!(config.buffer, 48);
        assert_eq!(config.input_channel, 0);
        assert_eq!(config.rt_priority, 70);
        assert!(!config.no_rt);
        assert_eq!(config.rt_hardening, Hardening::On);
        assert_eq!(config.model, None);
        assert_eq!(config.initial_ir, None);
        assert_eq!(config.ir_shape.normalize, IrNormalize::Peak);

        let controls = Controls::new();
        loaded.apply_to_controls(&controls);
        assert_eq!(controls.input_db(), 2.0);
        assert_eq!(controls.output_db(), 1.0);
        assert_eq!(controls.quality(), 1.0);
        assert!(!controls.bypass());
        assert!(controls.gate_enabled());
        assert_eq!(controls.gate_threshold_db(), -58.0);
        assert_eq!(controls.gate_hysteresis_db(), 10.0);
        assert_eq!(controls.gate_hold_ms(), 100);
        assert_eq!(controls.gate_release_ms(), 30);
        assert!(!controls.activation_fast());
        assert_eq!(controls.oversample(), 2);
        assert!(!controls.cab_enabled());
        assert_eq!(controls.adaptive_mode(), AdaptiveComputeMode::Aggressive);
        assert_eq!(controls.slim_override(), SlimOverride::Auto);
    }
}
