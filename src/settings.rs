//! Persistent host settings.
//!
//! The file is JSON: it is easy to inspect, versioned, and serde is already in
//! the dependency graph through the NAM engine.  Settings never contain audio
//! buffers; they are only restored at startup or when the user asks for it.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::cli::Config;
use crate::models;
use crate::shared::Controls;
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};

pub const SETTINGS_VERSION: u32 = 1;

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
    pub rt_hardening: bool,
    pub model: Option<PathBuf>,
    /// Portable fallback when the absolute model path no longer exists.
    pub model_basename: Option<String>,
    pub model_hash: Option<String>,
    pub model_search_paths: Vec<PathBuf>,
    pub ir: Option<PathBuf>,
    pub ir_normalize: bool,
    pub cab_enabled: bool,
    pub input_db: f32,
    pub output_db: f32,
    pub quality: f32,
    pub bypass: bool,
    pub gate_enabled: bool,
    pub gate_threshold_db: f32,
    pub gate_hysteresis_db: f32,
    pub gate_hold_ms: u32,
    pub gate_release_ms: u32,
    pub activation_fast: bool,
    pub oversample: u8,
    /// Legacy boolean from older settings; `adaptive_mode` wins when set.
    pub adaptive: bool,
    pub adaptive_mode: u8,
    pub slim_override: u8,
}

impl Default for Settings {
    fn default() -> Self {
        let config = Config::default();
        Self {
            version: SETTINGS_VERSION,
            device: config.device,
            period: config.period,
            buffer: config.buffer,
            input_channel: config.input_channel,
            rt_priority: config.rt_priority,
            no_rt: config.no_rt,
            rt_hardening: config.rt_hardening,
            model: None,
            model_basename: None,
            model_hash: None,
            model_search_paths: Vec::new(),
            ir: None,
            ir_normalize: true,
            cab_enabled: false,
            input_db: 0.0,
            output_db: 0.0,
            quality: 1.0,
            bypass: false,
            gate_enabled: false,
            gate_threshold_db: -60.0,
            gate_hysteresis_db: 10.0,
            gate_hold_ms: 100,
            gate_release_ms: 30,
            activation_fast: false,
            oversample: 0,
            adaptive: false,
            adaptive_mode: 0,
            slim_override: 0,
        }
    }
}

impl Settings {
    pub fn path() -> Option<PathBuf> {
        let root = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
        Some(root.join("nam-tui/settings.json"))
    }

    pub fn load() -> Result<Option<Self>, String> {
        let Some(path) = Self::path() else {
            return Ok(None);
        };
        Self::load_from(&path)
    }

    pub fn load_from(path: &Path) -> Result<Option<Self>, String> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("lecture de {} : {error}", path.display())),
        };
        let settings: Self = serde_json::from_slice(&bytes)
            .map_err(|error| format!("{} corrompu : {error}", path.display()))?;
        if settings.version > SETTINGS_VERSION {
            return Err(format!(
                "{} utilise la version {} (supportée : {})",
                path.display(),
                settings.version,
                SETTINGS_VERSION
            ));
        }
        Ok(Some(settings))
    }

    pub fn presets_dir() -> Option<PathBuf> {
        Self::path().and_then(|path| path.parent().map(|parent| parent.join("presets")))
    }

    pub fn preset_names() -> Vec<String> {
        let Some(dir) = Self::presets_dir() else {
            return Vec::new();
        };
        let mut names = std::fs::read_dir(dir)
            .ok()
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                (path.extension().and_then(|ext| ext.to_str()) == Some("json"))
                    .then(|| path.file_stem()?.to_str().map(ToOwned::to_owned))
                    .flatten()
            })
            .collect::<Vec<_>>();
        names.sort_by_key(|name| name.to_ascii_lowercase());
        names
    }

    pub fn save_preset(&self, name: &str) -> Result<(), String> {
        let path = Self::preset_path(name)?;
        self.save_to(&path)
    }

    pub fn load_preset(name: &str) -> Result<Option<Self>, String> {
        let path = Self::preset_path(name)?;
        Self::load_from(&path)
    }

    fn preset_path(name: &str) -> Result<PathBuf, String> {
        let name = name.trim();
        if name.is_empty() || name.len() > 64 {
            return Err("nom de preset vide ou trop long (64 caractères max)".to_string());
        }
        if !name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_' | '.'))
        {
            return Err("nom de preset : lettres, chiffres, espace, '-', '_' et '.'".to_string());
        }
        let dir =
            Self::presets_dir().ok_or_else(|| "répertoire de presets introuvable".to_string())?;
        Ok(dir.join(format!("{name}.json")))
    }

    pub fn save(&self) -> Result<(), String> {
        let Some(path) = Self::path() else {
            return Err("répertoire de configuration introuvable".to_string());
        };
        self.save_to(&path)
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let parent = path
            .parent()
            .ok_or_else(|| format!("chemin invalide : {}", path.display()))?;
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("création de {} : {error}", parent.display()))?;
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|error| format!("sérialisation des réglages : {error}"))?;
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, bytes)
            .map_err(|error| format!("écriture de {} : {error}", temp.display()))?;
        std::fs::rename(&temp, path)
            .map_err(|error| format!("renommage de {} : {error}", temp.display()))?;
        Ok(())
    }

    /// Applies only values that are syntactically valid.  CLI arguments are
    /// parsed after this base, so they always win.
    pub fn apply_to_config(&self, config: &mut Config) {
        if self.device.starts_with("hw:") && self.device.len() > 3 {
            config.device = self.device.clone();
        }
        let period = self.period.clamp(8, crate::cli::MAX_BLOCK_LENGTH);
        config.period = period;
        config.buffer = self
            .buffer
            .clamp(period.saturating_mul(2), period.saturating_mul(8));
        config.input_channel = self.input_channel.min(31);
        config.rt_priority = self.rt_priority.clamp(1, 99);
        config.no_rt = self.no_rt;
        config.rt_hardening = self.rt_hardening;
        let mut model_roots = config.resolved_models_dirs();
        for root in &self.model_search_paths {
            if !model_roots.contains(root) {
                model_roots.push(root.clone());
            }
        }
        let direct = self
            .model
            .as_ref()
            .filter(|path| models::validate_model_path(path).is_ok())
            .cloned();
        config.model = direct.or_else(|| {
            let name = self.model_basename.as_deref()?;
            let candidates = models::find_all_by_basename(&model_roots, name);
            if let Some(hash) = &self.model_hash {
                if let Some(matching) = candidates
                    .iter()
                    .find(|path| file_hash(path).as_deref() == Some(hash.as_str()))
                {
                    return Some(matching.clone());
                }
            }
            candidates.into_iter().next()
        });
        config.initial_ir = self
            .ir
            .as_ref()
            .filter(|path| path.is_file() && is_wav(path))
            .cloned();
        config.ir_normalize = self.ir_normalize;
    }

    pub fn apply_to_controls(&self, controls: &Controls) {
        controls.set_input_db(self.input_db);
        controls.set_output_db(self.output_db);
        controls.set_quality(self.quality);
        controls.set_bypass(self.bypass);
        controls.set_gate_enabled(self.gate_enabled);
        controls.set_gate_threshold_db(self.gate_threshold_db);
        controls.set_gate_hysteresis_db(self.gate_hysteresis_db);
        controls.set_gate_hold_ms(self.gate_hold_ms);
        controls.set_gate_release_ms(self.gate_release_ms);
        controls.set_activation_fast(self.activation_fast);
        controls.set_oversample(self.oversample);
        let mode = if self.adaptive_mode == 0 && self.adaptive {
            AdaptiveComputeMode::Conservative
        } else {
            AdaptiveComputeMode::from_f32(self.adaptive_mode as f32)
        };
        controls.set_adaptive_mode(mode);
        controls.set_slim_override(match self.slim_override {
            1 => SlimOverride::ForceFull,
            2 => SlimOverride::ForceLite,
            _ => SlimOverride::Auto,
        });
        controls.set_cab_enabled(self.cab_enabled);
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

fn is_wav(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut config = Config::default();
        settings.apply_to_config(&mut config);
        assert_eq!(config.model.as_deref(), Some(model.as_path()));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn preset_names_are_sanitized() {
        assert!(Settings::preset_path("ok preset").is_ok());
        assert!(Settings::preset_path("bad/name").is_err());
        assert!(Settings::preset_path("bad\\name").is_err());
        assert!(Settings::preset_path("").is_err());
        assert!(Settings::preset_path(&"x".repeat(65)).is_err());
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
        assert!(is_wav(Path::new("a.WAV")));
        assert!(!is_wav(Path::new("a.nam")));
        std::fs::remove_dir_all(&root).expect("cleanup");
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
}
