//! Off-RT NAM model loading.
//!
//! The audio thread never parses a model, allocates model buffers, or drops a
//! model.  A single loader thread owns those operations and transfers ready
//! models through bounded queues.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use neural_amp_modeler_rs::dsp::oversample::{OversampleEngine, OversampleFactor};
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::loader::nam_json::NamMetadata;
use neural_amp_modeler_rs::loader::{peek_metadata, DEFAULT_METADATA_PEEK_BYTES};
use neural_amp_modeler_rs::models::slimmable::slicing::try_slimmable_rebuild_from_pending;
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use neural_amp_modeler_rs::prelude::*;

use crate::models;
use crate::nam::model::{
    DeclaredFacts, FixedText, LoadOutcome, LoadRequest, LoadedNam, ModelFacts,
};
use crate::shared::{lock, EngineShared, LoaderQueues};
use crate::text::clean_text;

const LOADER_IDLE_SLEEP: Duration = Duration::from_millis(10);
const LOADER_RETRY_SLEEP: Duration = Duration::from_millis(10);

pub fn spawn_loader(
    engine: Arc<EngineShared>,
    rate: u32,
    max_block: u32,
    mut queues: LoaderQueues,
) -> Result<JoinHandle<()>, std::io::Error> {
    engine.loader_running.store(true, Ordering::Release);
    engine.loader_alive.store(true, Ordering::Release);
    let thread_engine = Arc::clone(&engine);
    let result = thread::Builder::new()
        .name("nam-loader".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            // The audio thread may be SCHED_FIFO when it spawns us; do not
            // inherit real-time scheduling in the loader.
            crate::rt::set_normal_scheduling();
            // Model prewarm and cost measurement also execute DSP code.
            // SAFETY: the loader thread owns its MXCSR; only DAZ/FTZ bits are set.
            unsafe {
                neural_amp_modeler_rs::math::common::set_daz_ftz();
            }
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                let system = SystemSnapshot::capture();
                let mut housekeeping_pinned = false;
                let mut pin_attempts = 0u32;
                while thread_engine.loader_running.load(Ordering::Acquire) {
                    if !housekeeping_pinned && pin_attempts < 100 {
                        housekeeping_pinned = crate::rt::pin_housekeeping(&thread_engine);
                        pin_attempts += 1;
                    }
                    drain_retired(
                        &thread_engine,
                        &mut queues.model_retired,
                        &mut queues.cab_retired,
                    );
                    let Some(request) = queues.model_requests.pop() else {
                        thread::sleep(LOADER_IDLE_SLEEP);
                        continue;
                    };
                    let precision = if thread_engine.controls.activation_fast() {
                        neural_amp_modeler_rs::ActivationPrecision::Fast
                    } else {
                        neural_amp_modeler_rs::ActivationPrecision::Standard
                    };
                    neural_amp_modeler_rs::math::activations::set_activation_tls(precision);
                    let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
                        load_one(&system, &thread_engine, request, rate, max_block)
                    }))
                    .unwrap_or_else(|_| {
                        LoadOutcome::failed(request.kind, "panic while loading the model")
                    });
                    deliver(&thread_engine, &mut queues.model_outcomes, outcome);
                }
                drain_retired(
                    &thread_engine,
                    &mut queues.model_retired,
                    &mut queues.cab_retired,
                );
            }));
            if result.is_err() {
                thread_engine.log("the loader thread stopped after a panic");
            }
            thread_engine.loader_alive.store(false, Ordering::Release);
        });
    if result.is_err() {
        engine.loader_running.store(false, Ordering::Release);
        engine.loader_alive.store(false, Ordering::Release);
    }
    result
}

pub fn stop_loader(engine: &EngineShared, handle: JoinHandle<()>) {
    engine.loader_running.store(false, Ordering::Release);
    if let Err(error) = handle.join() {
        engine.log(format!("Loader thread ended abnormally: {error:?}"));
    }
}

fn drain_retired(
    _engine: &EngineShared,
    model_retired: &mut crate::ipc::Consumer<Box<LoadedNam>, 8>,
    cab_retired: &mut crate::ipc::Consumer<
        Box<neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter>,
        4,
    >,
) {
    while let Some(old) = model_retired.pop() {
        drop(old);
    }
    while let Some(old) = cab_retired.pop() {
        drop(old);
    }
}

fn deliver(
    engine: &EngineShared,
    outcomes: &mut crate::ipc::Producer<LoadOutcome, 4>,
    mut outcome: LoadOutcome,
) {
    if let LoadOutcome::Loaded(model) = &outcome {
        *lock(&engine.desired_model) = Some(model.path.to_path_buf());
    }
    engine.telemetry.loader_message.clear();
    loop {
        match outcomes.push(outcome) {
            Ok(()) => return,
            Err(returned) => {
                if !engine.loader_running.load(Ordering::Acquire) {
                    drop(returned);
                    return;
                }
                outcome = returned;
                thread::sleep(LOADER_RETRY_SLEEP);
            }
        }
    }
}

fn clean_field(value: &str) -> FixedText {
    FixedText::from_text(&clean_text(value, 64))
}

pub(crate) fn declared_facts(metadata: Option<&NamMetadata>) -> DeclaredFacts {
    let has_metadata = metadata.is_some();
    let clean = |value: Option<&String>| {
        value
            .map(|value| clean_field(value))
            .unwrap_or_else(|| FixedText::from_text(""))
    };
    let make = clean(metadata.and_then(|metadata| metadata.gear_make.as_ref()));
    let model = clean(metadata.and_then(|metadata| metadata.gear_model.as_ref()));
    let mut gear = String::new();
    for part in [&make, &model] {
        let value = part.display();
        if value.is_empty() {
            continue;
        }
        if !gear.is_empty() {
            gear.push(' ');
        }
        gear.push_str(&value);
    }
    let mut kind = String::new();
    for part in [
        metadata.and_then(|metadata| metadata.gear_type.as_deref()),
        metadata.and_then(|metadata| metadata.tone_type.as_deref()),
    ]
    .into_iter()
    .flatten()
    {
        let value = clean_text(part, 64);
        if value.is_empty() {
            continue;
        }
        if !kind.is_empty() {
            kind.push_str(", ");
        }
        kind.push_str(&value);
    }
    let date = metadata
        .and_then(|metadata| metadata.date.as_ref())
        .and_then(|date| match (date.year, date.month, date.day) {
            (Some(year), Some(month), Some(day)) => {
                Some(clean_field(&format!("{year:04}-{month:02}-{day:02}")))
            }
            _ => None,
        })
        .unwrap_or_else(|| FixedText::from_text(""));
    let training_esr = metadata
        .and_then(|metadata| metadata.training.as_ref())
        .and_then(|training| training.get("validation_esr"))
        .and_then(serde_json::Value::as_f64)
        .map(|value| value as f32);

    DeclaredFacts {
        has_metadata,
        name: clean(metadata.and_then(|metadata| metadata.name.as_ref())),
        author: clean(metadata.and_then(|metadata| metadata.modeled_by.as_ref())),
        gear: FixedText::from_text(&gear),
        kind: FixedText::from_text(&kind),
        date,
        input_dbu: metadata.and_then(|metadata| metadata.input_level_dbu),
        output_dbu: metadata.and_then(|metadata| metadata.output_level_dbu),
        loudness: metadata.and_then(|metadata| metadata.loudness),
        training_esr,
    }
}

pub(crate) fn build_model_facts(
    pair: &LoadedModelPair,
    path: &Path,
    quality_steps: usize,
) -> ModelFacts {
    let is_namb = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("namb"));
    let has_metadata = if is_namb {
        peek_metadata(path, DEFAULT_METADATA_PEEK_BYTES).is_ok()
    } else {
        pair.metadata.is_some()
    };
    let declared = declared_facts(if has_metadata {
        pair.metadata.as_ref()
    } else {
        None
    });
    let file_name = path
        .file_name()
        .map(|name| clean_field(&name.to_string_lossy()))
        .unwrap_or_else(|| FixedText::from_text(""));
    let format = if is_namb {
        FixedText::from_text(".namb")
    } else if path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("nam"))
    {
        FixedText::from_text(".nam")
    } else {
        FixedText::from_text("")
    };
    ModelFacts {
        has_metadata: declared.has_metadata,
        name: declared.name,
        author: declared.author,
        gear: declared.gear,
        kind: declared.kind,
        date: declared.date,
        input_dbu: declared.input_dbu,
        output_dbu: declared.output_dbu,
        loudness: declared.loudness,
        training_esr: declared.training_esr,
        file_name,
        format,
        quality_steps: quality_steps.min(u8::MAX as usize) as u8,
        quality_count: if quality_steps == 0 {
            0
        } else {
            (quality_steps + 1).min(u8::MAX as usize) as u8
        },
        memory_bytes: pair.model_memory_bytes().unwrap_or(0) as u64,
        input_mult_adj: pair.input_mult_adj,
        output_mult_adj: pair.output_mult_adj,
    }
}

fn split_prewarm(
    model: &mut Box<StaticModel>,
    rate: u32,
    max_block: usize,
    engine: &EngineShared,
) -> Result<(), String> {
    let previous = model.prewarm_on_reset();
    model.set_prewarm_on_reset(false);
    let reset = model.reset(rate, max_block);
    model.set_prewarm_on_reset(previous);
    reset.map_err(|error| format!("model initialization: {error:#}"))?;

    model.prewarm_reset();
    let total = model.prewarm_samples().max(1);
    let mut pending = total;
    let mut last_pending = usize::MAX;
    while pending != 0 {
        if !engine.loader_running.load(Ordering::Acquire) {
            return Err("loading cancelled".to_string());
        }
        pending = model.prewarm_step(1024);
        let percent = if pending == 0 {
            100
        } else {
            ((total.saturating_sub(pending) * 100) / total).min(99) as u8
        };
        engine
            .telemetry
            .loader_progress
            .store(percent, Ordering::Relaxed);
        engine
            .telemetry
            .loader_message
            .write(format!("Prewarming model: {percent}%").as_bytes());
        if pending >= last_pending {
            return Err("prewarm blocked without progress".to_string());
        }
        last_pending = pending;
    }
    if !model.prewarm_complete() {
        return Err("incomplete prewarm".to_string());
    }
    engine
        .telemetry
        .loader_progress
        .store(100, Ordering::Relaxed);
    Ok(())
}

#[expect(clippy::too_many_lines, reason = "long function, split planned")]
fn load_one(
    system: &SystemSnapshot,
    engine: &EngineShared,
    request: LoadRequest,
    rate: u32,
    max_block: u32,
) -> LoadOutcome {
    let path = PathBuf::from(OsString::from_vec(request.path.as_bytes().to_vec()));
    let path = match models::absolute_model_path(&path) {
        Ok(path) => path,
        Err(error) => return LoadOutcome::failed(request.kind, &error.to_string()),
    };

    let mut pair = match load_and_build_model(
        &path,
        system,
        false,
        LoadOptions::new().with_prewarm(Some(false)),
    ) {
        Ok(pair) => pair,
        Err(error) => {
            return LoadOutcome::failed(request.kind, &format!("loading failed: {error:#}"))
        }
    };

    if !pair.input_mult_adj.is_finite() || !pair.output_mult_adj.is_finite() {
        return LoadOutcome::failed(request.kind, "non-finite calibration multipliers");
    }

    if !(8_000..=176_400).contains(&pair.sample_rate) {
        return LoadOutcome::failed(
            request.kind,
            &format!(
                "model rate {} Hz is outside the supported range (8000-176400 Hz)",
                pair.sample_rate
            ),
        );
    }
    if pair.model_r.is_some() {
        return LoadOutcome::failed(
            request.kind,
            "stereo/multichannel models are not supported: nam-tui processes a mono signal",
        );
    }
    let Some(mut model) = pair.model_l.take() else {
        return LoadOutcome::failed(request.kind, "the model has no channels");
    };
    if model.num_input_channels() != 1 || model.num_output_channels() != 1 {
        return LoadOutcome::failed(
            request.kind,
            &format!(
                "{}-in/{}-out models are not supported: nam-tui processes a mono signal",
                model.num_input_channels(),
                model.num_output_channels()
            ),
        );
    }

    let max_block = max_block as usize;
    if let Err(error) = model.set_max_buffer_size(max_block) {
        return LoadOutcome::failed(
            request.kind,
            &format!("allocating the model buffer: {error:#}"),
        );
    }
    let resampled_capacity =
        NamResampler::min_output_samples(crate::audio::MAX_BLOCK as usize, rate, pair.sample_rate);
    if resampled_capacity > max_block {
        return LoadOutcome::failed(
            request.kind,
            &format!(
                "resampling capacity too small: {} > {} samples",
                resampled_capacity, max_block
            ),
        );
    }
    let resampler = if pair.sample_rate == rate {
        None
    } else {
        match NamResampler::new_simple(rate, pair.sample_rate) {
            Ok(resampler) => Some(resampler),
            Err(error) => {
                return LoadOutcome::failed(
                    request.kind,
                    &format!(
                        "resampling {} -> {} Hz failed: {error}",
                        pair.sample_rate, rate
                    ),
                )
            }
        }
    };
    if let Err(error) = split_prewarm(&mut model, pair.sample_rate, max_block, engine) {
        return LoadOutcome::failed(request.kind, &error);
    }

    let breakpoints = model.slimmable_breakpoints();
    let supports_quality = !breakpoints.is_empty()
        && matches!(
            model.as_ref(),
            StaticModel::Container(_) | StaticModel::WavenetDyn(_)
        );
    let quality_steps = breakpoints.len();
    let quality = request.quality.clamp(0.0, 1.0);
    if supports_quality {
        model.set_slimmable_size(quality, None);
        if matches!(model.as_ref(), StaticModel::WavenetDyn(_)) {
            // WavenetDyn stages the request; the off-RT rebuild applies it.
            let mut slot = Some(model);
            let _ = try_slimmable_rebuild_from_pending(
                &mut slot,
                Some(max_block),
                &mut |old| drop(old),
                &mut || {},
            );
            model = slot.expect("model should still be present");
        }
    }

    // Off-RT cost estimate used by the UI.  The measurement restores the
    // model state, but a final reset keeps Container quality transitions and
    // prewarm bookkeeping in a known state before the model reaches audio.
    let measured = model.measure_cost_ns_per_sample(max_block);
    let cost_ns_per_sample = if measured.is_finite() && measured > 0.0 {
        measured
    } else {
        0.0
    };
    if let Err(error) = split_prewarm(&mut model, pair.sample_rate, max_block, engine) {
        return LoadOutcome::failed(request.kind, &error);
    }

    let (resample_carry, resample_carry_len) = if resampler.is_some() {
        (vec![0.0; max_block + 512], 0)
    } else {
        (Vec::new(), 0)
    };
    let os_x2 = match OversampleEngine::new(OversampleFactor::X2, crate::audio::MAX_BLOCK as usize)
    {
        Ok(engine) => Box::new(engine),
        Err(error) => {
            return LoadOutcome::failed(request.kind, &format!("oversampling 2x: {error}"))
        }
    };
    let os_x4 = match OversampleEngine::new(OversampleFactor::X4, crate::audio::MAX_BLOCK as usize)
    {
        Ok(engine) => Box::new(engine),
        Err(error) => {
            return LoadOutcome::failed(request.kind, &format!("oversampling 4x: {error}"))
        }
    };
    let dispatch_profile = crate::nam::model::dispatch_profile(&model);
    let facts = build_model_facts(&pair, &path, quality_steps);
    LoadOutcome::Loaded(Box::new(LoadedNam {
        model,
        sample_rate: pair.sample_rate,
        resampler,
        os_x2,
        os_x4,
        os_factor: 0,
        resample_carry,
        resample_carry_len,
        path: request.path,
        quality: if supports_quality { quality } else { 1.0 },
        input_mult_adj: pair.input_mult_adj,
        output_mult_adj: pair.output_mult_adj,
        architecture: clean_text(&pair.architecture, 32),
        topology: clean_text(&pair.topology, 32),
        dispatch_profile,
        supports_quality,
        cost_ns_per_sample,
        facts,
    }))
}

#[cfg(test)]
mod facts_tests {
    use super::*;
    use neural_amp_modeler_rs::loader::nam_json::{parse_nam_json, WeightsLayout};
    use neural_amp_modeler_rs::loader::namb_encoder::encode_namb;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name)
    }

    fn load_pair(name: &str) -> (LoadedModelPair, PathBuf) {
        let path = fixture(name);
        let system = SystemSnapshot::capture();
        let pair = load_and_build_model(&path, &system, false, LoadOptions::default())
            .unwrap_or_else(|error| panic!("{name}: {error:#}"));
        (pair, path)
    }

    fn facts_for(name: &str) -> (LoadedModelPair, ModelFacts) {
        let (pair, path) = load_pair(name);
        let quality_steps = pair
            .model_l
            .as_ref()
            .map(|model| model.slimmable_breakpoints().len())
            .unwrap_or(0);
        let facts = build_model_facts(&pair, &path, quality_steps);
        (pair, facts)
    }

    fn text(value: &FixedText) -> String {
        value.display()
    }

    #[test]
    fn metadata_full_facts_are_exact() {
        let (pair, facts) = facts_for("metadata_full.nam");
        assert!(facts.has_metadata);
        assert_eq!(text(&facts.name), "Fixture Full");
        assert_eq!(text(&facts.author), "nam-tui tests");
        assert_eq!(text(&facts.gear), "Test Make Test Model 1");
        assert_eq!(text(&facts.kind), "amp, clean");
        assert_eq!(text(&facts.date), "2026-12-03");
        assert_eq!(facts.input_dbu, Some(12.0));
        assert_eq!(facts.output_dbu, Some(8.0));
        assert_eq!(facts.loudness, Some(-18.5));
        assert_eq!(facts.training_esr, Some(0.125));
        assert_eq!(text(&facts.file_name), "metadata_full.nam");
        assert_eq!(text(&facts.format), ".nam");
        assert_eq!(facts.quality_steps, 0);
        assert_eq!(facts.quality_count, 0);
        assert!(facts.memory_bytes > 0);
        assert_eq!(facts.input_mult_adj, pair.input_mult_adj);
        assert_eq!(facts.output_mult_adj, pair.output_mult_adj);
    }

    #[test]
    fn metadata_control_facts_are_cleaned() {
        let (_, facts) = facts_for("metadata_control.nam");
        assert!(facts.has_metadata);
        let name = text(&facts.name);
        assert!(name.chars().count() <= 64);
        assert!(!name.chars().any(char::is_control));
        assert!(!name.contains("[31m"));
        assert!(!name.contains('\u{202e}'));
        assert!(!name.contains('\u{200b}'));
        assert_eq!(text(&facts.author), "author");
        assert_eq!(text(&facts.gear), "make model");
        assert_eq!(text(&facts.kind), "amp, clean");
        assert_eq!(text(&facts.date), "2026-12-03");
        assert_eq!(facts.input_dbu, Some(12.0));
        assert_eq!(facts.output_dbu, Some(8.0));
        assert_eq!(facts.loudness, Some(-18.5));
        assert_eq!(facts.training_esr, Some(0.25));
        assert_eq!(text(&facts.file_name), "metadata_control.nam");
        assert_eq!(text(&facts.format), ".nam");
    }

    #[test]
    fn models_without_metadata_have_no_declared_facts() {
        for (name, steps) in [("linear.nam", 0), ("slimmable_container.nam", 2)] {
            let (_, facts) = facts_for(name);
            assert!(!facts.has_metadata, "{name}");
            assert_eq!(text(&facts.name), "", "{name}");
            assert_eq!(text(&facts.author), "", "{name}");
            assert_eq!(text(&facts.gear), "", "{name}");
            assert_eq!(text(&facts.kind), "", "{name}");
            assert_eq!(text(&facts.date), "", "{name}");
            assert_eq!(facts.input_dbu, None, "{name}");
            assert_eq!(facts.output_dbu, None, "{name}");
            assert_eq!(facts.loudness, None, "{name}");
            assert_eq!(facts.training_esr, None, "{name}");
            assert_eq!(facts.quality_steps, steps, "{name}");
        }
    }

    #[test]
    fn container_has_three_qualities_from_two_breakpoints() {
        let (_, facts) = facts_for("slimmable_container.nam");
        assert_eq!(facts.quality_steps, 2);
        assert_eq!(facts.quality_count, 3);
    }

    #[test]
    fn namb_facts_use_the_json_metadata_section_not_the_synthesized_fallback() {
        let dir = std::env::temp_dir().join(format!("nam-tui-facts-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        for (source, target) in [
            ("metadata_full.nam", "metadata_full.namb"),
            ("linear.nam", "linear.namb"),
        ] {
            let json = std::fs::read_to_string(fixture(source)).expect("fixture json");
            let data = parse_nam_json(&json).expect("parse fixture");
            let bytes = encode_namb(&data, 2, WeightsLayout::Original).expect("encode namb");
            std::fs::write(dir.join(target), bytes).expect("write namb");
        }

        let system = SystemSnapshot::capture();
        let full_path = dir.join("metadata_full.namb");
        let full_pair = load_and_build_model(&full_path, &system, false, LoadOptions::default())
            .expect("load full namb");
        let full = build_model_facts(&full_pair, &full_path, 0);
        assert!(full.has_metadata);
        assert_eq!(text(&full.name), "Fixture Full");
        assert_eq!(text(&full.format), ".namb");
        assert_eq!(full.loudness, Some(-18.5));

        let linear_path = dir.join("linear.namb");
        let linear_pair =
            load_and_build_model(&linear_path, &system, false, LoadOptions::default())
                .expect("load linear namb");
        assert!(
            linear_pair.metadata.is_some(),
            "nam-rs synthesizes metadata"
        );
        let linear = build_model_facts(&linear_pair, &linear_path, 0);
        assert!(!linear.has_metadata);
        assert_eq!(text(&linear.name), "");
        assert_eq!(
            linear.loudness, None,
            "the -18 dB fallback must stay undeclared"
        );
        assert_eq!(text(&linear.format), ".namb");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
