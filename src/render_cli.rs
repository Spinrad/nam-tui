//! Command-line execution of `--render-wav`: settings and preset precedence,
//! warnings, the output WAV and the summary.

use std::path::{Path, PathBuf};

use neural_amp_modeler_rs::common::params::AdaptiveComputeMode;

use crate::audio::output::LimiterKind;
use crate::cli::Config;
use crate::error::{AppError, Result};
use crate::nam::manager::quality_lock_ceiling;
use crate::nam::OutputMode;
use crate::render::{render_wav, RenderOptions, RenderReport};
use crate::settings::Settings;
use crate::ui::calibration_text;
use crate::wav;

const RATE: u32 = 48_000;
const NO_MODEL: &str =
    "--render-wav: no model; give --model, or save one in the settings or a preset";

/// Resolves one saved model the way `Settings::apply_to_config` does: a
/// usable direct path wins, otherwise the basename is looked up in the search
/// folders, preferring the saved hash.
fn resolve_settings_model(settings: &Settings, model_dirs: &[PathBuf]) -> Option<PathBuf> {
    if let Some(path) = settings
        .model
        .as_ref()
        .filter(|path| crate::models::validate_model_path(path).is_ok())
    {
        return Some(path.clone());
    }
    let name = settings.model_basename.as_deref()?;
    let mut roots = model_dirs.to_vec();
    for root in &settings.model_search_paths {
        if !roots.contains(root) {
            roots.push(root.clone());
        }
    }
    let candidates = crate::models::find_all_by_basename(&roots, name);
    if let Some(hash) = &settings.model_hash {
        if let Some(matching) = candidates
            .iter()
            .find(|path| crate::settings::file_hash(path).as_deref() == Some(hash.as_str()))
        {
            return Some(matching.clone());
        }
    }
    candidates.into_iter().next()
}

#[derive(Debug)]
struct PreparedRender {
    output: PathBuf,
    options: RenderOptions,
    adaptive_active: bool,
}

/// Loads a named preset for the render mode, using the messages the preset
/// page already shows when the name is missing or the file is unreadable.
pub fn load_render_preset(name: &str) -> Result<Settings> {
    let root = Settings::config_root();
    match Settings::load_preset(Settings::presets_dir(root.as_deref()).as_deref(), name) {
        Ok(Some(settings)) => Ok(settings),
        Ok(None) => Err(AppError::cli(format!("Preset not found: {name}"))),
        Err(error) => Err(AppError::cli(format!("Preset: {error}"))),
    }
}

/// What the command line starts from: the preset over the settings, except the
/// level of the interface, which is no part of a sound.
pub fn render_base(settings: &Settings, preset: &Settings) -> Config {
    let mut base = Config::default();
    settings.apply_to_config(&mut base);
    let interface_dbu = base.interface_dbu;
    preset.apply_to_config(&mut base);
    base.interface_dbu = interface_dbu;
    base
}

fn prepare_render(
    settings: &Settings,
    preset: Option<&Settings>,
    config: &Config,
) -> Result<PreparedRender> {
    let effective = preset.unwrap_or(settings);
    let adaptive_mode = if effective.adaptive_mode == 0 && effective.adaptive {
        AdaptiveComputeMode::Conservative
    } else {
        AdaptiveComputeMode::from_f32(effective.adaptive_mode as f32)
    };
    let adaptive_active = adaptive_mode != AdaptiveComputeMode::Off;

    let model_dirs = if config.cli_overrides.model_search_paths {
        config.models_dirs.clone()
    } else if !effective.model_search_paths.is_empty() {
        effective.model_search_paths.clone()
    } else {
        crate::models::default_models_dir().into_iter().collect()
    };
    let model = if config.cli_overrides.model {
        config.model.clone()
    } else {
        preset
            .and_then(|preset| resolve_settings_model(preset, &model_dirs))
            .or_else(|| resolve_settings_model(settings, &model_dirs))
    }
    .or_else(|| crate::models::first_available_model(&model_dirs))
    .ok_or_else(|| AppError::cli(NO_MODEL))?;

    let ir = if config.cli_overrides.ir {
        config.initial_ir.clone()
    } else if let Some(preset) = preset {
        if preset.cab_enabled {
            config.initial_ir.clone().or_else(|| preset.ir.clone())
        } else {
            None
        }
    } else if settings.cab_enabled {
        config.initial_ir.clone()
    } else {
        None
    };
    let (input, output) = config
        .render_wav
        .clone()
        .expect("the render mode has its input and output paths");
    let options = RenderOptions {
        model,
        input,
        period: config.period,
        input_channel: config.input_channel,
        ir,
        ir_shape: config.ir_shape,
        oversample: effective.oversample,
        layers: if config.cli_overrides.layers {
            config.layers
        } else {
            effective.layers
        },
        input_db: effective.input_db,
        output_db: effective.output_db,
        quality: quality_lock_ceiling(effective.quality, effective.quality_lock()),
        bypass: effective.bypass,
        gate: effective.gate(),
        activation_fast: effective.activation_fast,
        dc_filter: settings.dc_filter,
        limiter: settings.limiter(),
        calibrate_input: effective.calibrate_input && !config.raw_model_gains,
        output_mode: if config.raw_model_gains {
            OutputMode::Raw
        } else {
            effective.output_mode()
        },
        interface_dbu: config.interface_dbu,
        raw_model_gains: config.raw_model_gains,
    };
    Ok(PreparedRender {
        output,
        options,
        adaptive_active,
    })
}

fn same_file(input: &Path, output: &Path) -> bool {
    if let (Ok(input), Ok(output)) = (std::fs::canonicalize(input), std::fs::canonicalize(output)) {
        return input == output;
    }
    match (std::path::absolute(input), std::path::absolute(output)) {
        (Ok(input), Ok(output)) => input == output,
        _ => false,
    }
}

/// Runs the render mode: loads no device, writes no settings and returns an
/// error on any failure so the binary exits with 1.
pub fn run(config: &Config, settings: &Settings, preset: Option<&Settings>) -> Result<()> {
    let (input, output) = config
        .render_wav
        .as_ref()
        .expect("the render mode has its input and output paths");
    if same_file(input, output) {
        return Err(AppError::cli(
            "--render-wav: the output must not be the input file",
        ));
    }
    let prepared = prepare_render(settings, preset, config)?;
    if prepared.adaptive_active {
        eprintln!("warning: adaptive compute is off for --render-wav: it depends on timing");
    }
    if prepared.options.raw_model_gains {
        eprintln!(
            "warning: the model's input calibration and output normalization are left out (--raw-model-gains)"
        );
    }
    if prepared.options.bypass {
        eprintln!(
            "warning: bypass is on in the settings or the preset: the model and the cabinet are not heard"
        );
    }
    let report = render_wav(&prepared.options)?;
    if report.clipped > 0 {
        eprintln!(
            "warning: {} output samples were {}, as the live output would be",
            report.clipped,
            match prepared.options.limiter {
                LimiterKind::Off => "clipped to ±1.0",
                _ => "above ±1.0 in front of the limiter",
            }
        );
    }
    wav::write_float32_mono(&prepared.output, &report.output, RATE)
        .map_err(|error| AppError::cli(error.to_string()))?;
    print_summary(&prepared, &report);
    Ok(())
}

fn print_summary(prepared: &PreparedRender, report: &RenderReport) {
    let seconds = report.frames as f64 / f64::from(RATE);
    let cabinet = prepared
        .options
        .ir
        .as_ref()
        .map_or_else(|| "off".to_string(), |path| path.display().to_string());
    println!(
        "render: {} frames ({:.2} s), period {}, input channel {}",
        report.frames, seconds, prepared.options.period, prepared.options.input_channel
    );
    println!("model: {}", prepared.options.model.display());
    match (prepared.options.layers, report.layer_count) {
        (0, _) => {}
        (_, 0) => println!("layers: all, this model plays whole"),
        (layers, count) => println!("layers: {} of {count}", layers.min(count)),
    }
    println!("cabinet: {cabinet}");
    if prepared.options.raw_model_gains {
        println!("model gains: left out (--raw-model-gains)");
    } else {
        println!(
            "model gains: {}",
            calibration_text(
                report.input_mult_adj,
                report.calibrate_input,
                report.output_mult_adj,
                report.output_mode,
            )
        );
    }
    println!(
        "latency: {} frames, not compensated (the model's own delay is not counted)",
        report.latency_frames()
    );
    // `>` and `>=` are equivalent here: peak is never negative, and at zero
    // `20 * log10(0.0)` is already -inf, the value the else branch returns.
    let peak_db = if report.peak > 0.0 {
        20.0 * f64::from(report.peak).log10()
    } else {
        f64::NEG_INFINITY
    };
    println!(
        "output: {}, peak {:.1} dBFS, {} {}",
        prepared.output.display(),
        peak_db,
        report.clipped,
        match prepared.options.limiter {
            LimiterKind::Off => "clipped samples",
            _ => "samples above 0 dBFS in front of the limiter",
        }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::ffi::OsString;

    use crate::cli::{parse_from_with_base, ParseOutcome};

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name)
    }

    fn copy_fixture(root: &Path, name: &str, target: &str) -> PathBuf {
        let path = root.join(target);
        std::fs::copy(fixture(name), &path).expect("copy fixture model");
        path
    }

    fn fallback_models_dir(root: &Path) -> PathBuf {
        let dir = root.join("fallback-models");
        std::fs::create_dir_all(&dir).expect("fallback models dir");
        std::fs::copy(fixture("linear.nam"), dir.join("fallback.nam"))
            .expect("copy fallback model");
        dir
    }

    fn temp_directory(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "nam-tui-render-cli-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("create temp directory");
        path
    }

    fn parsed(settings: &Settings, preset: Option<&Settings>, args: Vec<String>) -> Config {
        let mut base = Config::default();
        settings.apply_to_config(&mut base);
        if let Some(preset) = preset {
            base = render_base(settings, preset);
        }
        match parse_from_with_base(args.into_iter().map(OsString::from), base).expect("parse") {
            ParseOutcome::Run(config) => config,
            other => panic!("unexpected parse outcome: {other:?}"),
        }
    }

    fn parsed_in_home(
        settings: &Settings,
        preset: Option<&Settings>,
        args: Vec<String>,
        home: &Path,
    ) -> Config {
        let mut base = Config::default();
        settings.apply_to_config_in_home(&mut base, home);
        if let Some(preset) = preset {
            preset.apply_to_config_in_home(&mut base, home);
        }
        match parse_from_with_base(args.into_iter().map(OsString::from), base).expect("parse") {
            ParseOutcome::Run(config) => config,
            other => panic!("unexpected parse outcome: {other:?}"),
        }
    }

    fn render_args(extra: &[&str]) -> Vec<String> {
        let mut args = vec![
            "--render-wav".to_string(),
            "in.wav".to_string(),
            "out.wav".to_string(),
        ];
        args.extend(extra.iter().map(|value| value.to_string()));
        args
    }

    fn render_args_for(input: &Path) -> Vec<String> {
        vec![
            "--render-wav".to_string(),
            input.to_string_lossy().into_owned(),
            "out.wav".to_string(),
        ]
    }

    fn synthetic_input(frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|step| {
                let value = (step.wrapping_mul(2_654_435_761) % 2001) as f32 / 1000.0 - 1.0;
                0.3 * value
            })
            .collect()
    }

    fn render_quality(root: &Path) -> (PathBuf, PathBuf) {
        let model = copy_fixture(root, "slimmable_wavenet.nam", "slimmable.nam");
        let input = root.join("input.wav");
        wav::write_float32_mono(&input, &synthetic_input(512), 48_000).expect("write input");
        (model, input)
    }

    fn render_options_with_quality(
        model: &Path,
        input: &Path,
        quality: f32,
        slim_override: u8,
        preset: Option<&Settings>,
    ) -> RenderOptions {
        let settings = Settings {
            model: Some(model.to_path_buf()),
            quality,
            slim_override,
            ..Settings::default()
        };
        let config = parsed(&settings, preset, render_args_for(input));
        prepare_render(&settings, preset, &config)
            .expect("prepared render")
            .options
    }

    fn assert_same_bits(actual: &[f32], expected: &[f32], context: &str) {
        assert_eq!(actual.len(), expected.len(), "{context}: length");
        for (index, (actual, expected)) in actual.iter().zip(expected).enumerate() {
            assert_eq!(
                actual.to_bits(),
                expected.to_bits(),
                "{context}: sample {index}: {actual:?} != {expected:?}"
            );
        }
    }

    #[test]
    fn the_settings_quality_lock_applies_as_in_a_session() {
        let root = temp_directory("settings-quality-lock");
        let (model, input) = render_quality(&root);
        for (slim_override, expected_quality) in [(2u8, 0.25f32), (1, 1.0), (0, 1.0)] {
            let actual_options =
                render_options_with_quality(&model, &input, 1.0, slim_override, None);
            let mut expected_options = actual_options.clone();
            expected_options.quality = expected_quality;
            assert_eq!(
                actual_options.quality.to_bits(),
                expected_quality.to_bits(),
                "lock {slim_override}"
            );
            let actual = render_wav(&actual_options).expect("actual render").output;
            let expected = render_wav(&expected_options)
                .expect("expected render")
                .output;
            assert_same_bits(&actual, &expected, &format!("lock {slim_override}"));
        }
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn the_preset_quality_lock_applies_as_in_a_session() {
        let root = temp_directory("preset-quality-lock");
        let (model, input) = render_quality(&root);
        let settings = Settings {
            model: Some(model.clone()),
            quality: 1.0,
            ..Settings::default()
        };
        let preset = Settings {
            model: Some(model.clone()),
            quality: 1.0,
            slim_override: 2,
            ..Settings::default()
        };
        let actual_options = render_options_with_quality(&model, &input, 1.0, 0, Some(&preset));
        let mut expected_options = actual_options.clone();
        expected_options.quality = 0.25;
        assert_eq!(
            actual_options.quality.to_bits(),
            0.25f32.to_bits(),
            "preset lock"
        );
        assert_eq!(settings.quality.to_bits(), 1.0f32.to_bits());
        let actual = render_wav(&actual_options).expect("actual render").output;
        let expected = render_wav(&expected_options)
            .expect("expected render")
            .output;
        assert_same_bits(&actual, &expected, "preset lock");
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn settings_then_preset_then_command_line_decide_the_options() {
        let settings = Settings {
            model: Some(fixture("linear.nam")),
            period: 64,
            buffer: 128,
            input_channel: 1,
            input_db: -3.0,
            output_db: 1.0,
            ..Settings::default()
        };
        let preset = Settings {
            model: Some(fixture("wavenet_small.nam")),
            period: 128,
            buffer: 256,
            input_channel: 2,
            input_db: -6.0,
            output_db: 2.0,
            gate_enabled: true,
            gate_threshold_db: -45.0,
            oversample: 1,
            ..Settings::default()
        };
        let lstm = fixture("lstm_small.nam");
        let lstm_text = lstm.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&[
                "--period",
                "256",
                "--input-channel",
                "3",
                "--model",
                &lstm_text,
            ]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("prepared render");
        assert_eq!(prepared.options.model, lstm);
        assert_eq!(prepared.options.period, 256);
        assert_eq!(prepared.options.input_channel, 3);
        assert_eq!(prepared.options.input_db, -6.0);
        assert_eq!(prepared.options.output_db, 2.0);
        assert!(prepared.options.gate.enabled);
        assert_eq!(prepared.options.gate.threshold_db, -45.0);
        assert_eq!(prepared.options.oversample, 1);
        assert!(!prepared.adaptive_active);

        let config = parsed(&settings, Some(&preset), render_args(&[]));
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("preset render");
        assert_eq!(prepared.options.model, fixture("wavenet_small.nam"));
        assert_eq!(prepared.options.period, 128);
        assert_eq!(prepared.options.input_channel, 2);
        assert_eq!(prepared.options.input_db, -6.0);
    }

    #[test]
    fn no_model_names_the_model_options_in_the_refusal() {
        let root = temp_directory("no-model");
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).expect("empty dir");
        let empty_text = empty.to_string_lossy().into_owned();
        let config = parsed(
            &Settings::default(),
            None,
            render_args(&["--models-dir", &empty_text]),
        );
        let error = prepare_render(&Settings::default(), None, &config).expect_err("no model");
        assert_eq!(
            error.to_string(),
            "--render-wav: no model; give --model, or save one in the settings or a preset"
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn first_model_found_in_the_requested_models_directory_is_used() {
        let root = temp_directory("first-model");
        let dir = root.join("models");
        std::fs::create_dir_all(&dir).expect("models dir");
        let model = dir.join("chosen.nam");
        std::fs::copy(fixture("linear.nam"), &model).expect("copy model");
        let dir_text = dir.to_string_lossy().into_owned();
        let config = parsed(
            &Settings::default(),
            None,
            render_args(&["--models-dir", &dir_text]),
        );
        let prepared = prepare_render(&Settings::default(), None, &config).expect("model");
        assert_eq!(
            prepared.options.model,
            std::fs::canonicalize(&model).expect("canonical model")
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn the_preset_ir_is_used_unless_the_command_line_gives_one() {
        let root = temp_directory("ir");
        let first = root.join("first.wav");
        let second = root.join("second.wav");
        let third = root.join("third.wav");
        let models = fallback_models_dir(&root);
        let saved_model = copy_fixture(&root, "linear.nam", "saved.nam");
        wav::write_float32_mono(&first, &[1.0], 48_000).expect("first ir");
        wav::write_float32_mono(&second, &[1.0], 48_000).expect("second ir");
        wav::write_float32_mono(&third, &[1.0], 48_000).expect("third ir");
        let settings = Settings {
            model: Some(saved_model),
            ir: Some(first),
            cab_enabled: true,
            ir_normalize: false,
            ..Settings::default()
        };
        let preset = Settings {
            ir: Some(second.clone()),
            model_search_paths: vec![models],
            cab_enabled: true,
            ..Settings::default()
        };
        let config = parsed(&settings, Some(&preset), render_args(&[]));
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("preset ir");
        assert_eq!(prepared.options.ir.as_deref(), Some(second.as_path()));

        let third_text = third.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--ir", &third_text]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("command line ir");
        assert_eq!(prepared.options.ir.as_deref(), Some(third.as_path()));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_preset_without_model_uses_the_saved_model() {
        let root = temp_directory("preset-no-model");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "wavenet_small.nam", "saved.nam");
        let settings = Settings {
            model: Some(saved.clone()),
            ..Settings::default()
        };
        let preset = Settings::default();
        let fallback_text = fallback.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--models-dir", &fallback_text]),
        );
        let prepared =
            prepare_render(&settings, Some(&preset), &config).expect("saved model fallback");
        assert_eq!(prepared.options.model, saved);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_preset_with_a_missing_model_uses_the_saved_model() {
        let root = temp_directory("preset-missing-model");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "wavenet_small.nam", "saved.nam");
        let settings = Settings {
            model: Some(saved.clone()),
            ..Settings::default()
        };
        let preset = Settings {
            model: Some(root.join("missing.nam")),
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--models-dir", &fallback_text]),
        );
        let prepared =
            prepare_render(&settings, Some(&preset), &config).expect("saved model fallback");
        assert_eq!(prepared.options.model, saved);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_preset_model_is_used_before_the_saved_model() {
        let root = temp_directory("preset-model");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "linear.nam", "saved.nam");
        let preset_model = copy_fixture(&root, "wavenet_small.nam", "preset.nam");
        let settings = Settings {
            model: Some(saved),
            ..Settings::default()
        };
        let preset = Settings {
            model: Some(preset_model.clone()),
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--models-dir", &fallback_text]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("preset model");
        assert_eq!(prepared.options.model, preset_model);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn the_command_line_model_wins_over_preset_and_saved_models() {
        let root = temp_directory("command-model");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "linear.nam", "saved.nam");
        let preset_model = copy_fixture(&root, "wavenet_small.nam", "preset.nam");
        let command_model = copy_fixture(&root, "lstm_small.nam", "command.nam");
        let settings = Settings {
            model: Some(saved),
            ..Settings::default()
        };
        let preset = Settings {
            model: Some(preset_model),
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let command_text = command_model.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--models-dir", &fallback_text, "--model", &command_text]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("command model");
        assert_eq!(prepared.options.model, command_model);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_saved_basename_resolves_in_the_saved_search_paths() {
        let root = temp_directory("saved-basename");
        let fallback = fallback_models_dir(&root);
        let search = root.join("saved-models");
        std::fs::create_dir_all(&search).expect("saved models dir");
        let saved = search.join("saved.nam");
        std::fs::copy(fixture("wavenet_small.nam"), &saved).expect("copy saved model");
        let settings = Settings {
            model: None,
            model_basename: Some("saved.nam".to_string()),
            model_search_paths: vec![search],
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let config = parsed_in_home(
            &settings,
            None,
            render_args(&["--models-dir", &fallback_text]),
            &root,
        );
        let prepared = prepare_render(&settings, None, &config).expect("saved basename");
        assert_eq!(prepared.options.model, saved);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn the_saved_model_hash_chooses_between_same_named_models() {
        let root = temp_directory("model-hash");
        let first_dir = root.join("a-models");
        let second_dir = root.join("b-models");
        std::fs::create_dir_all(&first_dir).expect("first models dir");
        std::fs::create_dir_all(&second_dir).expect("second models dir");
        std::fs::copy(fixture("linear.nam"), first_dir.join("amp.nam")).expect("copy first");
        let expected = second_dir.join("amp.nam");
        std::fs::copy(fixture("wavenet_small.nam"), &expected).expect("copy second");
        let hash = crate::settings::file_hash(&expected).expect("hash");
        let settings = Settings {
            model: None,
            model_basename: Some("amp.nam".to_string()),
            model_hash: Some(hash),
            model_search_paths: vec![first_dir, second_dir],
            ..Settings::default()
        };
        let config = parsed_in_home(&settings, None, render_args(&[]), &root);
        let prepared = prepare_render(&settings, None, &config).expect("hashed model");
        assert_eq!(prepared.options.model, expected);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_preset_without_ir_uses_no_ir_even_when_settings_have_one() {
        let root = temp_directory("preset-no-ir");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "linear.nam", "saved.nam");
        let first = root.join("first.wav");
        wav::write_float32_mono(&first, &[1.0], 48_000).expect("settings ir");
        let settings = Settings {
            model: Some(saved),
            ir: Some(first),
            cab_enabled: true,
            ..Settings::default()
        };
        let preset = Settings {
            cab_enabled: true,
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--models-dir", &fallback_text]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("preset no ir");
        assert_eq!(prepared.options.ir, None);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_preset_ir_is_used_without_the_command_line() {
        let root = temp_directory("preset-ir");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "linear.nam", "saved.nam");
        let first = root.join("first.wav");
        let second = root.join("second.wav");
        wav::write_float32_mono(&first, &[1.0], 48_000).expect("settings ir");
        wav::write_float32_mono(&second, &[1.0], 48_000).expect("preset ir");
        let settings = Settings {
            model: Some(saved),
            ir: Some(first),
            cab_enabled: true,
            ..Settings::default()
        };
        let preset = Settings {
            ir: Some(second.clone()),
            cab_enabled: true,
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--models-dir", &fallback_text]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("preset ir");
        assert_eq!(prepared.options.ir.as_deref(), Some(second.as_path()));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_missing_preset_ir_is_kept_for_the_render_to_refuse() {
        let root = temp_directory("preset-missing-ir");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "linear.nam", "saved.nam");
        let missing = root.join("missing.wav");
        let settings = Settings {
            model: Some(saved),
            ..Settings::default()
        };
        let preset = Settings {
            ir: Some(missing.clone()),
            cab_enabled: true,
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--models-dir", &fallback_text]),
        );
        let prepared =
            prepare_render(&settings, Some(&preset), &config).expect("missing preset ir");
        assert_eq!(prepared.options.ir, Some(missing));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn without_a_preset_the_saved_ir_is_used() {
        let root = temp_directory("saved-ir");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "linear.nam", "saved.nam");
        let first = root.join("first.wav");
        wav::write_float32_mono(&first, &[1.0], 48_000).expect("settings ir");
        let settings = Settings {
            model: Some(saved),
            ir: Some(first.clone()),
            cab_enabled: true,
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            None,
            render_args(&["--models-dir", &fallback_text]),
        );
        let prepared = prepare_render(&settings, None, &config).expect("saved ir");
        assert_eq!(prepared.options.ir.as_deref(), Some(first.as_path()));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn the_command_line_ir_wins_over_preset_and_saved_irs() {
        let root = temp_directory("command-ir");
        let fallback = fallback_models_dir(&root);
        let saved = copy_fixture(&root, "linear.nam", "saved.nam");
        let first = root.join("first.wav");
        let second = root.join("second.wav");
        let third = root.join("third.wav");
        wav::write_float32_mono(&first, &[1.0], 48_000).expect("settings ir");
        wav::write_float32_mono(&second, &[1.0], 48_000).expect("preset ir");
        wav::write_float32_mono(&third, &[1.0], 48_000).expect("command ir");
        let settings = Settings {
            model: Some(saved),
            ir: Some(first),
            cab_enabled: true,
            ..Settings::default()
        };
        let preset = Settings {
            ir: Some(second),
            cab_enabled: true,
            ..Settings::default()
        };
        let fallback_text = fallback.to_string_lossy().into_owned();
        let third_text = third.to_string_lossy().into_owned();
        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--models-dir", &fallback_text, "--ir", &third_text]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("command ir");
        assert_eq!(prepared.options.ir.as_deref(), Some(third.as_path()));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn adaptive_compute_active_in_the_effective_settings_is_reported() {
        let mut config = parsed(
            &Settings {
                model: Some(fixture("linear.nam")),
                adaptive: true,
                ..Settings::default()
            },
            None,
            render_args(&[]),
        );
        assert!(
            prepare_render(
                &Settings {
                    model: Some(fixture("linear.nam")),
                    adaptive: true,
                    ..Settings::default()
                },
                None,
                &config
            )
            .expect("legacy adaptive")
            .adaptive_active
        );
        let settings = Settings {
            model: Some(fixture("linear.nam")),
            adaptive_mode: 1,
            ..Settings::default()
        };
        config = parsed(&settings, None, render_args(&[]));
        assert!(
            prepare_render(&settings, None, &config)
                .expect("mode adaptive")
                .adaptive_active
        );
        let settings = Settings {
            model: Some(fixture("linear.nam")),
            ..Settings::default()
        };
        let config = parsed(&settings, None, render_args(&[]));
        assert!(
            !prepare_render(&settings, None, &config)
                .expect("adaptive off")
                .adaptive_active
        );
    }

    #[test]
    fn gain_switches_come_from_settings_preset_and_raw_flag() {
        let settings = Settings {
            model: Some(fixture("metadata_control.nam")),
            calibrate_input: false,
            ..Settings::default()
        };
        let config = parsed(&settings, None, render_args(&[]));
        let prepared = prepare_render(&settings, None, &config).expect("settings switches");
        assert!(!prepared.options.calibrate_input);
        assert_eq!(prepared.options.output_mode, OutputMode::Measured);

        let preset = Settings {
            model: Some(fixture("metadata_control.nam")),
            calibrate_input: true,
            output_mode: Some(OutputMode::Raw.into()),
            ..Settings::default()
        };
        let config = parsed(&settings, Some(&preset), render_args(&[]));
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("preset switches");
        assert!(prepared.options.calibrate_input);
        assert_eq!(prepared.options.output_mode, OutputMode::Raw);

        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--raw-model-gains"]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("raw switches");
        assert!(prepared.options.raw_model_gains);
        assert!(!prepared.options.calibrate_input);
        assert_eq!(prepared.options.output_mode, OutputMode::Raw);
    }

    #[test]
    fn the_output_steps_come_from_the_settings_not_from_the_preset() {
        let preset = Settings {
            model: Some(fixture("metadata_control.nam")),
            ..Settings::default()
        };
        let settings = Settings {
            dc_filter: true,
            limiter: LimiterKind::Soft.into(),
            ..preset.clone()
        };
        for (settings, preset, expected) in [
            (&settings, None, (true, LimiterKind::Soft)),
            (&settings, Some(&preset), (true, LimiterKind::Soft)),
            (&preset, Some(&settings), (false, LimiterKind::Off)),
        ] {
            let config = parsed(settings, preset, render_args(&[]));
            let options = prepare_render(settings, preset, &config)
                .expect("prepared")
                .options;
            assert_eq!((options.dc_filter, options.limiter), expected);
        }
    }

    #[test]
    fn layers_come_from_the_command_line_then_from_the_sound() {
        let with = |layers| Settings {
            model: Some(fixture("a2.nam")),
            layers,
            ..Settings::default()
        };
        let (settings, preset) = (with(4), with(9));
        for (preset, arguments, expected) in [
            (None, &[][..], 4),
            (Some(&preset), &[][..], 9),
            (Some(&preset), &["--layers", "2"][..], 2),
            (Some(&preset), &["--layers", "all"][..], 0),
        ] {
            let config = parsed(&settings, preset, render_args(arguments));
            let prepared = prepare_render(&settings, preset, &config).expect("prepared");
            assert_eq!(prepared.options.layers, expected, "{arguments:?}");
        }
    }

    #[test]
    fn interface_level_comes_from_the_settings_or_the_command_line() {
        let settings = Settings {
            model: Some(fixture("metadata_control.nam")),
            interface_dbu: 15.0,
            ..Settings::default()
        };
        let config = parsed(&settings, None, render_args(&[]));
        let prepared = prepare_render(&settings, None, &config).expect("settings level");
        assert_eq!(prepared.options.interface_dbu, 15.0);

        let preset = Settings {
            model: Some(fixture("metadata_control.nam")),
            interface_dbu: 18.5,
            ..Settings::default()
        };
        let config = parsed(&settings, Some(&preset), render_args(&[]));
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("preset level");
        assert_eq!(prepared.options.interface_dbu, 15.0);

        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--interface-dbu", "20"]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("CLI level");
        assert_eq!(prepared.options.interface_dbu, 20.0);

        let config = parsed(
            &settings,
            Some(&preset),
            render_args(&["--interface-dbu", "20", "--raw-model-gains"]),
        );
        let prepared = prepare_render(&settings, Some(&preset), &config).expect("raw gains");
        assert!(!prepared.options.calibrate_input);
        assert_eq!(prepared.options.output_mode, OutputMode::Raw);
    }

    #[test]
    fn same_file_compares_resolved_and_absolute_paths() {
        let root = temp_directory("same-file");
        let existing = root.join("exists.wav");
        std::fs::write(&existing, b"x").expect("write existing");
        assert!(same_file(&existing, &existing));
        assert!(same_file(&existing, &root.join(".").join("exists.wav")));
        let missing = root.join("missing.wav");
        let other = root.join("other.wav");
        assert!(same_file(&missing, &missing));
        assert!(!same_file(&missing, &other));
        assert!(!same_file(&existing, &missing));
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn the_saved_model_search_paths_are_scanned_without_a_command_line_dir() {
        let root = temp_directory("search-paths");
        let dir = root.join("models");
        std::fs::create_dir_all(&dir).expect("models dir");
        let model = dir.join("chosen.nam");
        std::fs::copy(fixture("linear.nam"), &model).expect("copy model");
        let settings = Settings {
            model_search_paths: vec![dir],
            ..Settings::default()
        };
        let config = parsed(&settings, None, render_args(&[]));
        let prepared = prepare_render(&settings, None, &config).expect("model");
        assert_eq!(
            prepared.options.model,
            std::fs::canonicalize(&model).expect("canonical model")
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }
}
