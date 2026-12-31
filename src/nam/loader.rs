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

use neural_amp_modeler_rs::dsp::oversample::{OversampleFactor, SriModelBank};
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::loader::nam_json::NamMetadata;
use neural_amp_modeler_rs::loader::{peek_metadata, DEFAULT_METADATA_PEEK_BYTES};
use neural_amp_modeler_rs::models::slimmable::slicing::try_slimmable_rebuild_from_pending;
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use neural_amp_modeler_rs::prelude::*;

use crate::models;
use crate::nam::convert::Fillers;
use crate::nam::layers;
use crate::nam::model::{
    size_at, DeclaredFacts, FixedText, LoadOutcome, LoadRequest, LoadedNam, ModelFacts,
    TrainingDelay, TrainingDelayWarnings,
};
use crate::nam::{loudness, OutputMode, DEFAULT_INTERFACE_DBU};
use crate::shared::{lock, EngineShared, LoaderQueues};
use crate::text::clean_text;

const LOADER_IDLE_SLEEP: Duration = Duration::from_millis(10);
const LOADER_RETRY_SLEEP: Duration = Duration::from_millis(10);

pub fn spawn_loader(
    engine: Arc<EngineShared>,
    rate: u32,
    max_block: u32,
    queues: LoaderQueues,
) -> Result<JoinHandle<()>, std::io::Error> {
    spawn_loader_with(engine, rate, max_block, queues, load_one)
}

fn spawn_loader_with<F>(
    engine: Arc<EngineShared>,
    rate: u32,
    max_block: u32,
    mut queues: LoaderQueues,
    mut load: F,
) -> Result<JoinHandle<()>, std::io::Error>
where
    F: FnMut(&SystemSnapshot, &EngineShared, LoadRequest, u32, u32) -> LoadOutcome + Send + 'static,
{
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
                let mut housekeeping = crate::rt::Housekeeping::default();
                while thread_engine.loader_running.load(Ordering::Acquire) {
                    housekeeping.follow(&thread_engine);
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
                        load(&system, &thread_engine, request, rate, max_block)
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
    cab_retired: &mut crate::ipc::Consumer<Box<crate::audio::cab::CabConvolver>, 4>,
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

fn json_object(value: Option<&serde_json::Value>) -> Option<&serde_json::Value> {
    value.filter(|value| value.is_object())
}

/// Reads the training delay and the trainer's warnings from the raw
/// `training` JSON.  A missing or unexpected value is simply not declared.
fn declared_training_delay(
    training: Option<&serde_json::Value>,
) -> (TrainingDelay, TrainingDelayWarnings) {
    let latency = json_object(
        training
            .and_then(|training| training.get("data"))
            .and_then(|data| data.get("latency")),
    );
    let Some(latency) = latency else {
        return (TrainingDelay::NotDeclared, TrainingDelayWarnings::default());
    };
    let calibration = json_object(latency.get("calibration"));
    let manual = latency.get("manual").and_then(serde_json::Value::as_i64);
    let recommended = calibration
        .and_then(|calibration| calibration.get("recommended"))
        .and_then(serde_json::Value::as_i64);
    let warnings_value = calibration.and_then(|calibration| calibration.get("warnings"));
    let warning = |name: &str| {
        warnings_value
            .and_then(|warnings| warnings.get(name))
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false)
    };
    let warnings = TrainingDelayWarnings {
        disagreement_too_high: warning("disagreement_too_high"),
        matches_lookahead: warning("matches_lookahead"),
    };
    let delay = if let Some(manual) = manual {
        TrainingDelay::Manual(manual)
    } else if let Some(recommended) = recommended {
        TrainingDelay::Calibrated(recommended)
    } else if calibration.is_none() || warning("not_detected") {
        TrainingDelay::NotDetected
    } else {
        TrainingDelay::NotDeclared
    };
    (delay, warnings)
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
    let training = metadata.and_then(|metadata| metadata.training.as_ref());
    let training_esr = training
        .and_then(|training| training.get("validation_esr"))
        .and_then(serde_json::Value::as_f64)
        .map(|value| value as f32);
    let (training_delay, training_delay_warnings) = declared_training_delay(training);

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
        training_delay,
        training_delay_warnings,
    }
}

/// The part of a `.nam` file that can declare a sample rate, nested models
/// included. Everything else, weights first, is skipped while reading.
#[derive(serde::Deserialize)]
struct RateNode {
    #[serde(default)]
    sample_rate: Option<f64>,
    #[serde(default)]
    config: RateConfig,
}

#[derive(Default, serde::Deserialize)]
struct RateConfig {
    #[serde(default)]
    models: Option<Vec<RateNode>>,
    #[serde(default)]
    submodels: Option<Vec<RateSubmodel>>,
}

#[derive(serde::Deserialize)]
struct RateSubmodel {
    model: RateNode,
}

impl RateNode {
    /// Zero and negative rates mean "not declared", as in NeuralAmpModeler-rs.
    fn declares_a_rate(&self) -> bool {
        let models = self.config.models.iter().flatten();
        let submodels = self.config.submodels.iter().flatten().map(|sub| &sub.model);
        self.sample_rate.is_some_and(|rate| rate > 0.0)
            || models.chain(submodels).any(Self::declares_a_rate)
    }
}

/// True when no part of this `.nam` file declares a sample rate, so NeuralAmpModeler-rs
/// assumed 48 kHz. NeuralAmpModeler-rs does not report it, hence this second read of the
/// file. A file that cannot be read this way gives no warning.
pub(super) fn rate_is_assumed(json: &[u8]) -> bool {
    serde_json::from_slice::<RateNode>(json).is_ok_and(|node| !node.declares_a_rate())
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
    let rate_assumed = if is_namb {
        Fillers::read(path).rate
    } else {
        std::fs::read(path).is_ok_and(|bytes| rate_is_assumed(&bytes))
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
        training_delay: declared.training_delay,
        training_delay_warnings: declared.training_delay_warnings,
        file_name,
        format,
        rate_assumed,
        quality_steps: quality_steps.min(u8::MAX as usize) as u8,
        quality_count: if quality_steps == 0 {
            0
        } else {
            (quality_steps + 1).min(u8::MAX as usize) as u8
        },
        input_mult_adj: pair.input_mult_adj,
        output_mult_adj: pair.output_mult_adj,
        // Standalone snapshots report the metadata gains as applied;
        // `load_model_blocking` clears the flags a request turned off.
        calibrate_input: true,
        output_mode: OutputMode::Normalized,
        measured_loudness: None,
        oversample: 0,
        layers: 0,
        linear_resampler: false,
        layer_count: 0,
        memory_bytes: 0,
        interface_dbu: DEFAULT_INTERFACE_DBU,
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
    reset.map_err(|error| format!("model initialization: {error}"))?;

    model.prewarm_reset();
    let total = model.prewarm_samples().max(1);
    let mut pending = total;
    let mut last_pending = usize::MAX;
    while pending != 0 {
        if !engine.loader_running.load(Ordering::Acquire) {
            return Err("loading cancelled".to_string());
        }
        pending = model.prewarm_step(1024);
        let percent = prewarm_percent(total, pending);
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
    Ok(())
}

/// Puts a model in its first state: settled on silence, or cold.  It then
/// changes size in the same way.
fn make_ready(
    model: &mut Box<StaticModel>,
    rate: u32,
    max_block: usize,
    engine: &EngineShared,
    warm_up: bool,
) -> Result<(), String> {
    if warm_up {
        return split_prewarm(model, rate, max_block, engine);
    }
    model.set_prewarm_on_reset(false);
    model
        .reset(rate, max_block)
        .map_err(|error| format!("model initialization: {error}"))
}

/// The sizes of a model that holds several, with the quality each one ends
/// below, and its cost if `measure` asks for it: that takes as long again as
/// the rest of the load.  Leaves the model at any size, to be set again.
fn size_costs(
    model: &mut StaticModel,
    max_block: usize,
    engine: &EngineShared,
    measure: bool,
) -> Result<Vec<(f64, f32)>, String> {
    if !matches!(model, StaticModel::Container(_)) {
        return Ok(Vec::new());
    }
    let ends = model.slimmable_breakpoints();
    let starts = [0.0].into_iter().chain(ends.iter().copied());
    let ends = ends.iter().copied().chain([f64::INFINITY]);
    starts
        .zip(ends)
        .map(|(start, end)| {
            if !measure {
                return Ok((end, 0.0));
            }
            if !engine.loader_running.load(Ordering::Acquire) {
                return Err("loading cancelled".to_string());
            }
            model
                .set_slimmable_size_immediate(start as f32)
                .map_err(|error| format!("measuring the sizes: {error}"))?;
            Ok((end, measured_cost(model, max_block)))
        })
        .collect()
}

fn measured_cost(model: &mut StaticModel, max_block: usize) -> f32 {
    let measured = model.measure_cost_ns_per_sample(max_block); // The `||` and `>=` mutations are equivalent: this returns a nonnegative finite f32, and measured == 0.0 gives 0.0 either way.
    if measured.is_finite() && measured > 0.0 {
        measured
    } else {
        0.0
    }
}

fn prewarm_percent(total: usize, pending: usize) -> u8 {
    if pending == 0 {
        100
    } else {
        ((total.saturating_sub(pending) * 100) / total).min(99) as u8
    }
}

fn load_one(
    system: &SystemSnapshot,
    engine: &EngineShared,
    request: LoadRequest,
    rate: u32,
    max_block: u32,
) -> LoadOutcome {
    load_model_blocking(system, engine, request, rate, max_block)
}

/// Applies the quality to a slimmable model, off real time.
fn at_quality(
    mut model: Box<StaticModel>,
    quality: f32,
    max_block: usize,
) -> Result<Box<StaticModel>, String> {
    // At once: a container would otherwise fade to its new size while it plays,
    // and the reset that comes next would cancel that.
    model
        .set_slimmable_size_immediate(quality)
        .map_err(|error| format!("applying the quality: {error}"))?;
    if matches!(model.as_ref(), StaticModel::WavenetDyn(_)) {
        // WavenetDyn stages the request; the off-RT rebuild applies it.
        let mut slot = Some(model);
        // `false` means that no rebuild was needed: the model already has the
        // widths of the requested quality.  For a model that loaded, the engine's
        // failure paths cannot be reached (NeuralAmpModeler-rs 5.0.0,
        // models/slicing.rs, try_slimmable_rebuild_single); the test
        // `slimmable_wavenet_plays_the_widths_of_the_requested_quality` checks the widths the delivered model plays.
        let rebuilt = try_slimmable_rebuild_from_pending(
            &mut slot,
            Some(max_block),
            &mut |old| drop(old),
            &mut || {},
        );
        debug_assert!(
            rebuilt
                || slot.as_ref().is_some_and(|model| matches!(
                    model.as_ref(),
                    StaticModel::WavenetDyn(w) if w.pending_slim_channel().is_some()
                )),
            "a WavenetDyn that did not rebuild keeps its staged request"
        );
        model = slot.expect("model should still be present");
    }
    Ok(model)
}

/// Loads a model synchronously, with the same prewarm, resampler, slimmable
/// quality, cost measurement and oversampled copies the loader thread
/// delivers.  The loader thread calls this through [`load_one`]; the offline
/// renderer calls it directly on the thread that processes the file.
#[expect(
    clippy::too_many_lines,
    reason = "one model load, step by step, in the order the steps depend on each other"
)]
pub(crate) fn load_model_blocking(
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

    let layers = request.layers;
    let layers::Layered {
        mut pair,
        total: layer_count,
    } = match layers::load(&path, system, layers, PrewarmPolicy::SkipInitial) {
        Ok(layered) => layered,
        Err(error) => {
            return LoadOutcome::failed(request.kind, &format!("loading failed: {error}"))
        }
    };

    let calibrate_input = request.calibrate_input;
    let output_mode = request.output_mode;
    let interface_dbu = request.interface_dbu;
    if !calibrate_input {
        pair.input_mult_adj = 1.0;
    } else if interface_dbu != DEFAULT_INTERFACE_DBU {
        pair.input_mult_adj = compute_calibration_gains(
            ModelCalibrationMeta::from_loaded_model(&pair),
            true,
            interface_dbu,
            OutputMode::Raw.engine(),
        )
        .input_mult;
    }
    match output_mode {
        // `Measured` waits for a model that is ready to play.
        OutputMode::Raw | OutputMode::Measured => pair.output_mult_adj = 1.0,
        OutputMode::Calibrated => {
            pair.output_mult_adj = compute_calibration_gains(
                ModelCalibrationMeta::from_loaded_model(&pair),
                calibrate_input,
                interface_dbu,
                output_mode.engine(),
            )
            .output_mult;
        }
        // The multiplier NeuralAmpModeler-rs computed.
        OutputMode::Normalized => {}
    }
    // The `||` mutation is equivalent: the pair multipliers are finite for every model that reaches this check, so the branch is unreachable.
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

    layers::limit(&mut model, layers);
    let max_block = max_block as usize;
    if let Err(error) = model.set_max_buffer_size(max_block) {
        return LoadOutcome::failed(
            request.kind,
            &format!("allocating the model buffer: {error}"),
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
    let mut resampler = if pair.sample_rate == rate {
        None
    } else {
        let build = if request.choices.linear_resampler {
            NamResampler::new_linear
        } else {
            NamResampler::new
        };
        match build(rate, pair.sample_rate) {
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
    // Measured on the loader thread, off real time, through the resampler
    // round trip with an identity model. The resampler is reset afterwards so
    // the delivered model starts from a clean state.
    let resampler_latency_frames = if let Some(resampler) = resampler.as_mut() {
        let measured = crate::audio::align::measure_resampler_delay(resampler, rate);
        resampler.reset();
        let fallback = resampler.latency_samples();
        crate::audio::align::resampler_latency_or_log(engine, measured, fallback)
    } else {
        0
    };

    // The loudness is that of a settled model.
    let settle = request.choices.warm_up || output_mode == OutputMode::Measured;
    if let Err(error) = make_ready(&mut model, pair.sample_rate, max_block, engine, settle) {
        return LoadOutcome::failed(request.kind, &error);
    }

    // Before the quality is applied: a model keeps its gain at every quality.
    // The reset that follows the cost measurement clears what this one leaves.
    let measured_loudness = if output_mode == OutputMode::Measured {
        let input_gain = pair.input_mult_adj;
        let known = &engine.measured_loudness;
        let loudness = known.get_or(&path, input_gain, layers, || {
            loudness::measure(&mut model, resampler.as_mut(), input_gain)
        });
        if let Some(resampler) = resampler.as_mut() {
            resampler.reset();
        }
        pair.output_mult_adj = loudness.map_or(1.0, |loudness| loudness.gain);
        loudness.map(|loudness| loudness.db)
    } else {
        None
    };

    let breakpoints = model.slimmable_breakpoints();
    let supports_quality = !breakpoints.is_empty()
        && matches!(
            model.as_ref(),
            StaticModel::Container(_) | StaticModel::WavenetDyn(_)
        );
    let quality_steps = breakpoints.len();
    let quality = request.quality.clamp(0.0, 1.0);
    let live = request.choices.live_quality;
    let mut size_costs = match size_costs(&mut model, max_block, engine, live) {
        Ok(costs) => costs,
        Err(error) => return LoadOutcome::failed(request.kind, &error),
    };
    if supports_quality {
        model = match at_quality(model, quality, max_block) {
            Ok(model) => model,
            Err(error) => return LoadOutcome::failed(request.kind, &error),
        };
        layers::limit(&mut model, layers);
    }

    // Off-RT cost estimate used by the UI.  The measurement restores the
    // model state, but a final reset keeps Container quality transitions and
    // prewarm bookkeeping in a known state before the model reaches audio.
    let size = size_at(&size_costs, quality).map(|size| &mut size_costs[size].1);
    let cost_ns_per_sample = match size {
        Some(cost) if live => *cost,
        Some(cost) => {
            *cost = measured_cost(&mut model, max_block);
            *cost
        }
        None => measured_cost(&mut model, max_block),
    };
    let warm_up = request.choices.warm_up;
    if let Err(error) = make_ready(&mut model, pair.sample_rate, max_block, engine, warm_up) {
        return LoadOutcome::failed(request.kind, &error);
    }

    let (resample_carry, resample_carry_len) = if resampler.is_some() {
        (vec![0.0; max_block + 512], 0)
    } else {
        (Vec::new(), 0)
    };
    // Aliasing comes from the distortion: a linear model has none.
    let factor = match request.oversample {
        1 => OversampleFactor::X2,
        2 => OversampleFactor::X4,
        _ => OversampleFactor::Off,
    };
    let oversampled = if factor == OversampleFactor::Off
        || resampler.is_some()
        || matches!(model.as_ref(), StaticModel::Linear(_))
    {
        None
    } else {
        let copy = || {
            let mut model = layers::load(&path, system, layers, PrewarmPolicy::SkipInitial)?
                .pair
                .model_l
                .take()
                .ok_or("the model has no channels")?;
            model
                .set_max_buffer_size(max_block)
                .map_err(|error| error.to_string())?;
            if supports_quality {
                model = at_quality(model, quality, max_block)?;
            }
            layers::limit(&mut model, layers);
            make_ready(&mut model, pair.sample_rate, max_block, engine, warm_up)?;
            Ok(*model)
        };
        let bank = (0..factor.multiplier())
            .map(|_| copy())
            .collect::<Result<Vec<_>, String>>()
            .and_then(|copies| {
                SriModelBank::from_models(factor, crate::audio::MAX_BLOCK as usize, copies)
                    .map_err(|error| error.to_string())
            });
        match bank {
            Ok(bank) => Some(Box::new(bank)),
            Err(error) => {
                return LoadOutcome::failed(request.kind, &format!("oversampling: {error}"))
            }
        }
    };
    let dispatch_profile = crate::nam::model::dispatch_profile(&model);
    let mut facts = build_model_facts(&pair, &path, quality_steps);
    facts.calibrate_input = calibrate_input;
    facts.output_mode = output_mode;
    facts.measured_loudness = measured_loudness;
    facts.oversample = request.oversample;
    facts.layers = layers;
    facts.linear_resampler = request.choices.linear_resampler;
    facts.layer_count = layer_count;
    // The heap, and the model itself, which holds the weights of an LSTM.
    let copies = oversampled.as_ref().map_or(0, |bank| {
        bank.memory_bytes() + factor.multiplier() * model.memory_footprint()
    });
    facts.memory_bytes = (model.memory_footprint() + model.memory_bytes() + copies) as u64;
    facts.interface_dbu = interface_dbu;
    LoadOutcome::Loaded(Box::new(LoadedNam {
        model,
        sample_rate: pair.sample_rate,
        resampler,
        resampler_latency_frames,
        oversampled,
        resample_carry,
        resample_carry_len,
        path: request.path,
        quality: if supports_quality { quality } else { 1.0 },
        input_mult_adj: pair.input_mult_adj,
        output_mult_adj: pair.output_mult_adj,
        calibrate_input,
        output_mode,
        architecture: clean_text(&pair.architecture, 32),
        topology: clean_text(&pair.topology, 32),
        dispatch_profile,
        supports_quality,
        cost_ns_per_sample,
        size_costs,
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

    fn load_oversampled(name: &str, quality: f32, oversample: u8) -> Box<LoadedNam> {
        load_with(name, quality, oversample, 0)
    }

    fn request_for(name: &str, quality: f32, oversample: u8, layers: u8) -> LoadRequest {
        LoadRequest {
            choices: Default::default(),
            path: crate::ipc::ModelPath::from_path(&fixture(name)).expect("path"),
            quality,
            kind: crate::nam::LoadKind::User,
            calibrate_input: true,
            output_mode: OutputMode::Raw,
            interface_dbu: 12.0,
            oversample,
            layers,
        }
    }

    fn load_request(request: LoadRequest) -> Box<LoadedNam> {
        let engine = EngineShared::new();
        engine.loader_running.store(true, Ordering::Release);
        let block = crate::audio::MAX_MODEL_BLOCK;
        match load_model_blocking(&SystemSnapshot::capture(), &engine, request, 48_000, block) {
            LoadOutcome::Loaded(loaded) => loaded,
            LoadOutcome::Failed { message, .. } => {
                panic!("{}: {}", request.path.display(), message.display())
            }
        }
    }

    fn load_with(name: &str, quality: f32, oversample: u8, layers: u8) -> Box<LoadedNam> {
        load_request(request_for(name, quality, oversample, layers))
    }

    #[test]
    fn only_a_model_that_can_alias_is_oversampled() {
        let resampled =
            std::env::temp_dir().join(format!("nam-tui-lstm-44100-{}.nam", std::process::id()));
        let lstm = std::fs::read_to_string(fixture("lstm_small.nam")).expect("model");
        let at_44100 = lstm.replace("\"sample_rate\": 48000", "\"sample_rate\": 44100");
        assert_ne!(lstm, at_44100);
        std::fs::write(&resampled, at_44100).expect("temp model");
        for (name, asked, plays, latency) in [
            ("wavenet_small.nam", 0, 0, 0),
            ("wavenet_small.nam", 1, 1, 12),
            ("wavenet_small.nam", 2, 2, 18),
            ("lstm_small.nam", 1, 1, 12),
            ("linear.nam", 2, 0, 0),
            (resampled.to_str().expect("path"), 2, 0, 0),
        ] {
            let model = load_oversampled(name, 1.0, asked);
            assert_eq!(model.oversample(), plays, "{name} at {asked}");
            assert_eq!(model.oversampled.is_some(), plays != 0, "{name} at {asked}");
            assert_eq!(model.oversample_latency(), latency, "{name} at {asked}");
            // What was asked for, or the interface would load it again forever.
            assert_eq!(model.facts.oversample, asked, "{name} at {asked}");
        }
        std::fs::remove_file(resampled).expect("cleanup");
    }

    /// The model of this fixture leaves the sound as it is: what is heard is the
    /// resampler.
    #[test]
    fn the_resampler_rings_before_a_click_only_with_linear_phase() {
        let ringing = |name: &str, linear_resampler: bool| {
            let mut request = request_for(name, 1.0, 0, 0);
            request.choices.linear_resampler = linear_resampler;
            let mut model = load_request(request);
            assert_eq!(model.facts.linear_resampler, linear_resampler);
            let latency = model.resampler_latency_frames as usize;
            let Some(resampler) = model.resampler.as_mut() else {
                return (latency, None);
            };
            let mut click = vec![0.0f32; 512];
            click[128] = 1.0;
            let out = crate::audio::align::through_resampler(resampler, &click, |i, o| {
                o.copy_from_slice(i);
            })
            .expect("resampled");
            let peak = (0..512).max_by(|a, b| out[*a].abs().total_cmp(&out[*b].abs()));
            let peak = peak.expect("a peak");
            assert!(peak.abs_diff(128 + latency) <= 1, "{peak}, {latency}");
            let before: f32 = out[..peak - 2].iter().map(|x| x * x).sum();
            let after: f32 = out[peak + 3..].iter().map(|x| x * x).sum();
            (latency, Some(before / after))
        };
        let model = "linear_delay_0_pos_44100.nam";
        let (latency, balance) = ringing(model, true);
        assert_eq!(latency, 67);
        let balance = balance.expect("a resampler");
        assert!((0.5..2.0).contains(&balance), "{balance}");
        let (latency, balance) = ringing(model, false);
        assert_eq!(latency, 7);
        assert!(balance.expect("a resampler") < 0.1, "{balance:?}");
        // At the session rate, there is nothing to choose.
        assert_eq!(ringing("linear_delay_0_pos.nam", true), (0, None));
    }

    fn play(model: &mut LoadedNam, input: &[f32]) -> Vec<f32> {
        let mut output = vec![0.0; input.len()];
        for (input, output) in input.chunks(480).zip(output.chunks_mut(480)) {
            match model.oversampled.as_mut() {
                Some(bank) => {
                    bank.process(input, output, None);
                }
                None => model.model.process(input, output),
            }
        }
        output
    }

    fn tone(frames: usize) -> Vec<f32> {
        (0..frames).map(|n| 0.2 * (n as f32 * 0.03).sin()).collect()
    }

    /// Changed while it plays, a model ends up as if it had been loaded at that
    /// quality, without a jump on the way and without an allocation.
    #[test]
    fn a_quality_changed_live_plays_the_same_as_one_loaded() {
        use crate::alloc_audit;
        use crate::nam::model::LiveChange;
        use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
        let rt_status = RtStatusFlags::new();
        let input = tone(32_000);
        let steepest = |sound: &[f32]| {
            let steps = sound.windows(2).map(|pair| (pair[1] - pair[0]).abs());
            steps.fold(0.0f32, f32::max)
        };
        for (warm_up, oversample) in [(true, 0), (true, 1), (false, 0)] {
            let name = "a2.nam";
            let mut request = request_for(name, 1.0, oversample, 0);
            request.choices.warm_up = warm_up;
            request.choices.live_quality = true;
            let mut model = load_request(request);
            let mut small = load_oversampled(name, 0.0, oversample);
            assert_eq!(model.size_costs.len(), 2);
            assert!(model.size_costs.iter().all(|(_, cost)| *cost > 1.0));
            assert_eq!(model.cost_ns_per_sample, model.size_costs[1].1);

            let mut full = load_oversampled(name, 1.0, oversample);
            let (sound_full, sound_small) = (play(&mut full, &input), play(&mut small, &input));
            assert_ne!(sound_full[28_000..], sound_small[28_000..]);

            let mut sound = play(&mut model, &input[..7_200]);
            let mut rest = vec![0.0; input.len() - 7_200];
            let before = (alloc_audit::allocations(), alloc_audit::deallocations());
            alloc_audit::enter_audio();
            let change = model.change_quality(0.0, &rt_status);
            for (input, output) in input[7_200..].chunks(480).zip(rest.chunks_mut(480)) {
                match model.oversampled.as_mut() {
                    Some(bank) => {
                        bank.process(input, output, Some(&rt_status));
                    }
                    None => model.model.process(input, output),
                }
            }
            alloc_audit::leave_audio();
            let after = (alloc_audit::allocations(), alloc_audit::deallocations());
            assert_eq!(before, after, "{name} at {oversample}");
            assert_eq!(change, LiveChange::Started);
            sound.extend_from_slice(&rest);

            assert_eq!(model.quality, 0.0);
            assert_eq!(model.cost_ns_per_sample, model.size_costs[0].1);
            let over = 7_200 + model.quality_change_frames(48_000);
            let settling = if warm_up { 6_346 } else { 0 };
            assert_eq!(model.quality_change_frames(48_000), settling + 1_536);
            // By then, it has forgotten where it started.
            for n in 28_000..32_000 {
                let error = (sound[n] - sound_small[n]).abs();
                assert!(error < 1.0e-6, "{name} at {oversample}, {n}: {error}");
            }
            let natural = steepest(&sound_full[4_800..]).max(steepest(&sound_small[4_800..]));
            let changing = steepest(&sound[7_000..over]);
            assert!(changing < 1.5 * natural, "{changing}, {natural}");
        }
        // One network cut to size: the engine has to build it again.
        let mut one = load_oversampled("slimmable_wavenet.nam", 1.0, 0);
        assert!(one.size_costs.is_empty() && one.supports_quality);
        assert_eq!(one.change_quality(0.0, &rt_status), LiveChange::NeedsLoad);
        assert_eq!(one.quality, 1.0);

        // At the very quality where the first size ends, the engine plays the
        // second one: so must the figures say.
        let half = load_oversampled("a2.nam", 0.5, 0);
        assert_eq!(half.size_costs[0], (0.5, 0.0));
        assert!(half.size_costs[1].1 > 1.0);
        match half.model.as_ref() {
            StaticModel::Container(sizes) => assert_eq!(sizes.active_index(), 1),
            _ => panic!("a container"),
        }

        // Measured or not, the sizes are known.
        let mut unmeasured = load_oversampled("a2.nam", 1.0, 0);
        let costs = unmeasured.size_costs.clone();
        assert_eq!((costs.len(), costs[0].1), (2, 0.0));
        assert!(costs[1].1 > 0.0 && unmeasured.cost_ns_per_sample == costs[1].1);
        let same = unmeasured.change_quality(0.8, &rt_status);
        assert_eq!((same, unmeasured.quality), (LiveChange::SameSize, 0.8));
        assert_eq!(unmeasured.cost_ns_per_sample, costs[1].1);
    }

    /// The sizes of this one are of different kinds, and the small one takes
    /// longest to settle: the wait has to cover it, whichever plays.
    #[test]
    fn a_live_change_ends_within_the_time_announced() {
        use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
        let rt_status = RtStatusFlags::new();
        let mut model = load_oversampled("slimmable_container.nam", 1.0, 0);
        let announced = model.quality_change_frames(48_000);
        model.change_quality(0.1, &rt_status);
        let (input, mut output) = ([0.0f32; 128], [0.0f32; 128]);
        let mut frames = 0;
        let changing = |model: &LoadedNam| match model.model.as_ref() {
            StaticModel::Container(sizes) => sizes.is_preparing() || sizes.is_crossfading(),
            _ => panic!("a container"),
        };
        while changing(&model) {
            model.model.process(&input, &mut output);
            frames += 128;
            assert!(frames < 100_000);
        }
        assert!(frames > 20_000, "{frames}");
        assert!(frames <= announced + 256, "{frames}, {announced}");
    }

    /// Cold, a model starts from the silence it never heard, and joins the
    /// other one once its memory is full.
    #[test]
    fn a_model_without_warm_up_starts_cold() {
        let input = tone(24_000);
        for (name, oversample) in [("a2.nam", 0), ("a2.nam", 1), ("wavenet_small.nam", 0)] {
            let mut warm = load_oversampled(name, 1.0, oversample);
            let mut request = request_for(name, 1.0, oversample, 0);
            request.choices.warm_up = false;
            let mut cold = load_request(request);
            assert!(!cold.model.prewarm_on_reset() && warm.model.prewarm_on_reset());
            let (warm, cold) = (play(&mut warm, &input), play(&mut cold, &input));
            assert_ne!(warm[..480], cold[..480], "{name}");
            for n in 20_000..24_000 {
                let error = (warm[n] - cold[n]).abs();
                assert!(error < 1.0e-6, "{name} at {oversample}, {n}: {error}");
            }
        }
        // The loudness does not depend on it.
        let measured = |warm_up| {
            let mut request = request_for("a2.nam", 1.0, 0, 0);
            request.output_mode = OutputMode::Measured;
            request.choices.warm_up = warm_up;
            load_request(request).facts.measured_loudness
        };
        assert!(measured(true).is_some());
        assert_eq!(measured(true), measured(false));
    }

    /// The weights of an LSTM are in the model itself, not on the heap.
    #[test]
    fn an_lstm_takes_memory_too() {
        let [plain, copies] = [0, 1].map(|x| {
            load_oversampled("lstm_small.nam", 1.0, x)
                .facts
                .memory_bytes
        });
        assert!(plain > 100, "{plain}");
        assert!(copies > 3 * plain, "{copies}");
    }

    /// The quality builds some models again, with all their layers: the number
    /// asked for must still hold, in the model and in its oversampled copies.
    #[test]
    fn the_layers_hold_at_every_quality_and_when_oversampled() {
        for name in ["slimmable_wavenet.nam", "wavenet_small.nam", "a2.nam"] {
            let play = |quality: f32, oversample: u8, layers: u8| {
                let mut model = load_with(name, quality, oversample, layers);
                assert_eq!(model.facts.layers, layers, "{name}");
                assert!(model.facts.layer_count >= 2, "{name}");
                let copies = u64::from([1u8, 3, 5][usize::from(oversample)]);
                assert!(model.facts.memory_bytes > copies * 10_000, "{name}");
                let input: Vec<f32> = (0..9_600).map(|n| 0.2 * (n as f32 * 0.03).sin()).collect();
                let mut output = vec![0.0; input.len()];
                for (input, output) in input.chunks(480).zip(output.chunks_mut(480)) {
                    match model.oversampled.as_mut() {
                        Some(bank) => {
                            bank.process(input, output, None);
                        }
                        None => model.model.process(input, output),
                    }
                }
                output
            };
            let distance = |a: &[f32], b: &[f32], lag: usize| {
                let both = a[4_800..9_500].iter().zip(&b[4_800 + lag..]);
                both.map(|(a, b)| (a - b).powi(2)).sum::<f32>()
            };
            for quality in [0.0, 1.0] {
                let (one, all) = (play(quality, 0, 1), play(quality, 0, 0));
                assert_ne!(one, all, "{name} at {quality}");
                let copies = play(quality, 1, 1);
                let (same, other) = (distance(&one, &copies, 12), distance(&all, &copies, 12));
                assert!(
                    same < 0.01 * other,
                    "{name} at {quality}: {same} vs {other}"
                );
            }
        }
    }

    /// Every copy plays at the quality of the request.
    #[test]
    fn the_quality_reaches_the_oversampled_copies() {
        for name in ["slimmable_container.nam", "slimmable_wavenet.nam"] {
            let play = |quality: f32, oversample: u8| {
                let mut model = load_oversampled(name, quality, oversample);
                let input: Vec<f32> = (0..4_800).map(|n| 0.2 * (n as f32 * 0.03).sin()).collect();
                let mut output = vec![0.0; input.len()];
                for (input, output) in input.chunks(480).zip(output.chunks_mut(480)) {
                    match model.oversampled.as_mut() {
                        Some(bank) => {
                            bank.process(input, output, None);
                        }
                        None => model.model.process(input, output),
                    }
                }
                output
            };
            let distance = |a: &[f32], b: &[f32], lag: usize| {
                a[2_400..4_700]
                    .iter()
                    .zip(&b[2_400 + lag..])
                    .map(|(a, b)| (a - b).powi(2))
                    .sum::<f32>()
            };
            let [low, high] = [0.0, 1.0].map(|quality| play(quality, 0));
            let copies = play(0.0, 1);
            let (same, other) = (distance(&low, &copies, 12), distance(&high, &copies, 12));
            assert!(same < 0.01 * other, "{name}: {same} vs {other}");
        }
    }

    #[test]
    fn split_prewarm_stops_when_the_loader_is_cancelled() {
        let (mut pair, _) = load_pair("wavenet_small.nam");
        let mut model = pair.model_l.take().expect("model");
        model.set_max_buffer_size(1024).expect("max block");
        let engine = EngineShared::new();
        assert!(!engine.loader_running.load(Ordering::Acquire));
        assert_eq!(
            split_prewarm(&mut model, pair.sample_rate, 1024, &engine),
            Err("loading cancelled".to_string())
        );
    }

    #[test]
    fn split_prewarm_completes_when_the_model_declares_zero_samples() {
        let (mut pair, _) = load_pair("linear.nam");
        let mut model = pair.model_l.take().expect("model");
        match model.as_mut() {
            StaticModel::Linear(linear) => linear.receptive_field = 0,
            _ => panic!("linear.nam did not load as a Linear model"),
        }
        let engine = EngineShared::new();
        engine.loader_running.store(true, Ordering::Release);
        assert_eq!(split_prewarm(&mut model, 48_000, 1024, &engine), Ok(()));
        assert_eq!(
            engine.telemetry.loader_message.read(),
            "Prewarming model: 100%"
        );
    }

    #[test]
    fn split_prewarm_completes_when_the_model_declares_one_sample() {
        let (mut pair, _) = load_pair("linear.nam");
        let mut model = pair.model_l.take().expect("model");
        let engine = EngineShared::new();
        engine.loader_running.store(true, Ordering::Release);
        assert_eq!(split_prewarm(&mut model, 48_000, 1024, &engine), Ok(()));
        assert_eq!(
            engine.telemetry.loader_message.read(),
            "Prewarming model: 100%"
        );
    }

    #[test]
    fn prewarm_percent_matches_the_literal_progress_values() {
        for (total, pending, expected) in [
            (1, 0, 100),
            (1, 1, 0),
            (2050, 2050, 0),
            (2050, 1026, 49),
            (2050, 2, 99),
            (2050, 0, 100),
            (100, 1, 99),
            (100, 150, 0),
        ] {
            assert_eq!(
                prewarm_percent(total, pending),
                expected,
                "total {total}, pending {pending}"
            );
        }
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
        assert_eq!(facts.input_mult_adj, pair.input_mult_adj);
        assert_eq!(facts.output_mult_adj, pair.output_mult_adj);
    }

    #[test]
    fn model_gain_switches_choose_each_calibration_multiplier() {
        // The file declares 18.3 dBu at the input, 12.3 dBu at the output and a
        // loudness of -20.02 dB: with an interface at 12 dBu, no gain is 0 dB,
        // so a gain left out shows.
        let gain = |db: f64| 10.0f64.powf(db / 20.0) as f32;
        let path = fixture("wavenet_small.nam");
        let system = SystemSnapshot::capture();
        for (calibrate_input, output_mode) in [
            (true, OutputMode::Normalized),
            (true, OutputMode::Raw),
            (true, OutputMode::Calibrated),
            (false, OutputMode::Normalized),
            (false, OutputMode::Raw),
            (false, OutputMode::Calibrated),
        ] {
            let engine = EngineShared::new();
            engine.loader_running.store(true, Ordering::Release);
            let request = LoadRequest {
                choices: Default::default(),
                path: crate::ipc::ModelPath::from_path(&path).expect("path"),
                quality: 1.0,
                kind: crate::nam::LoadKind::User,
                calibrate_input,
                output_mode,
                interface_dbu: 12.0,
                oversample: 0,
                layers: 0,
            };
            let outcome = load_model_blocking(
                &system,
                &engine,
                request,
                48_000,
                crate::audio::MAX_MODEL_BLOCK,
            );
            let LoadOutcome::Loaded(loaded) = outcome else {
                panic!("wavenet_small.nam did not load");
            };
            let expected_input = if calibrate_input {
                gain(12.0 - 18.3)
            } else {
                1.0
            };
            let expected_output = match output_mode {
                OutputMode::Raw => 1.0,
                OutputMode::Calibrated => gain(12.3 - 12.0),
                _ => gain(-18.0 + 20.020_729_064_941_406),
            };
            let context = format!("calibrate {calibrate_input}, output {output_mode}");
            for (name, actual, expected) in [
                ("input", loaded.input_mult_adj, expected_input),
                ("output", loaded.output_mult_adj, expected_output),
            ] {
                assert!(
                    (actual - expected).abs() <= 5.0e-7 * expected,
                    "{context}: {name} {actual} != {expected}"
                );
            }
            assert_eq!(loaded.calibrate_input, calibrate_input, "{context}: flag");
            assert_eq!(loaded.output_mode, output_mode, "{context}: flag");
            assert_eq!(
                loaded.facts.input_mult_adj.to_bits(),
                loaded.input_mult_adj.to_bits(),
                "{context}: facts input"
            );
            assert_eq!(
                loaded.facts.output_mult_adj.to_bits(),
                loaded.output_mult_adj.to_bits(),
                "{context}: facts output"
            );
            assert_eq!(
                loaded.facts.calibrate_input, calibrate_input,
                "{context}: facts flag"
            );
            assert_eq!(
                loaded.facts.output_mode, output_mode,
                "{context}: facts flag"
            );
        }
    }

    /// The calibrated output follows the interface level, with or without the
    /// input calibration, and leaves alone a file that declares no level.
    #[test]
    fn calibrated_output_is_the_declared_level_seen_by_the_interface() {
        let system = SystemSnapshot::capture();
        // (file, input calibration, interface, gain in dB)
        for (name, calibrate_input, interface_dbu, expected) in [
            ("metadata_full.nam", true, 18.0, 8.0 - 18.0),
            ("metadata_full.nam", false, 18.0, 8.0 - 18.0),
            ("metadata_full.nam", true, -3.0, 8.0 + 3.0),
            ("linear.nam", true, 18.0, 0.0),
        ] {
            let engine = EngineShared::new();
            engine.loader_running.store(true, Ordering::Release);
            let request = LoadRequest {
                choices: Default::default(),
                path: crate::ipc::ModelPath::from_path(&fixture(name)).expect("path"),
                quality: 1.0,
                kind: crate::nam::LoadKind::User,
                calibrate_input,
                output_mode: OutputMode::Calibrated,
                interface_dbu,
                oversample: 0,
                layers: 0,
            };
            let max_block = crate::audio::MAX_MODEL_BLOCK;
            let LoadOutcome::Loaded(loaded) =
                load_model_blocking(&system, &engine, request, 48_000, max_block)
            else {
                panic!("{name} did not load");
            };
            let gain = 20.0 * loaded.output_mult_adj.log10();
            assert!((gain - expected).abs() < 1.0e-3, "{name}: {gain} dB");
        }
    }

    #[test]
    fn interface_level_recomputes_input_calibration_and_keeps_output() {
        const INPUT_AT_18_DBU: f32 = f32::from_bits(0x3f77_4f1e);
        let system = SystemSnapshot::capture();
        let load = |name: &str, calibrate_input: bool, interface_dbu: f32| {
            let path = fixture(name);
            let engine = EngineShared::new();
            engine.loader_running.store(true, Ordering::Release);
            let request = LoadRequest {
                choices: Default::default(),
                path: crate::ipc::ModelPath::from_path(&path).expect("path"),
                quality: 1.0,
                kind: crate::nam::LoadKind::User,
                calibrate_input,
                output_mode: OutputMode::Normalized,
                interface_dbu,
                oversample: 0,
                layers: 0,
            };
            match load_model_blocking(
                &system,
                &engine,
                request,
                48_000,
                crate::audio::MAX_MODEL_BLOCK,
            ) {
                LoadOutcome::Loaded(loaded) => loaded,
                LoadOutcome::Failed { message, .. } => {
                    panic!("{name} did not load: {}", message.display())
                }
            }
        };

        let (pair, _) = load_pair("wavenet_small.nam");
        let at_default = load("wavenet_small.nam", true, 12.0);
        assert_eq!(
            at_default.input_mult_adj.to_bits(),
            pair.input_mult_adj.to_bits(),
            "at 12 dBu the NeuralAmpModeler-rs multiplier must be kept bit for bit"
        );
        assert_eq!(
            at_default.output_mult_adj.to_bits(),
            pair.output_mult_adj.to_bits()
        );

        let at_18 = load("wavenet_small.nam", true, 18.0);
        assert_eq!(at_18.input_mult_adj.to_bits(), INPUT_AT_18_DBU.to_bits());
        assert_eq!(
            at_18.output_mult_adj.to_bits(),
            pair.output_mult_adj.to_bits(),
            "the interface level must not change the output multiplier"
        );
        assert_eq!(at_18.facts.interface_dbu.to_bits(), 18.0f32.to_bits());

        let linear = load("linear.nam", true, 18.0);
        assert_eq!(linear.input_mult_adj.to_bits(), 1.0f32.to_bits());

        let off = load("wavenet_small.nam", false, 18.0);
        assert_eq!(off.input_mult_adj.to_bits(), 1.0f32.to_bits());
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

    fn delay_from(json: &str) -> (TrainingDelay, TrainingDelayWarnings) {
        let training: serde_json::Value = serde_json::from_str(json).expect("training JSON");
        declared_training_delay(Some(&training))
    }

    #[test]
    fn lstm_small_declares_the_calibrated_training_delay() {
        let (_, facts) = facts_for("lstm_small.nam");
        assert_eq!(facts.training_delay, TrainingDelay::Calibrated(-17));
        assert_eq!(
            facts.training_delay_warnings,
            TrainingDelayWarnings::default()
        );
    }

    #[test]
    fn metadata_full_does_not_declare_a_training_delay() {
        let (_, facts) = facts_for("metadata_full.nam");
        assert_eq!(facts.training_delay, TrainingDelay::NotDeclared);
        assert_eq!(
            facts.training_delay_warnings,
            TrainingDelayWarnings::default()
        );
    }

    #[test]
    fn a_manual_delay_wins_over_the_calibrated_one() {
        let (delay, warnings) =
            delay_from(r#"{"data":{"latency":{"manual":12,"calibration":{"recommended":-17}}}}"#);
        assert_eq!(delay, TrainingDelay::Manual(12));
        assert_eq!(warnings, TrainingDelayWarnings::default());
    }

    #[test]
    fn a_not_detected_warning_without_a_recommended_delay_is_not_detected() {
        let (delay, _) = delay_from(
            r#"{"data":{"latency":{"calibration":{"warnings":{"not_detected":true}}}}}"#,
        );
        assert_eq!(delay, TrainingDelay::NotDetected);
    }

    #[test]
    fn a_latency_object_without_calibration_is_not_detected() {
        let (delay, _) = delay_from(r#"{"data":{"latency":{}}}"#);
        assert_eq!(delay, TrainingDelay::NotDetected);
    }

    #[test]
    fn both_trainer_warnings_are_read_in_order_independently() {
        let (delay, warnings) = delay_from(
            r#"{"data":{"latency":{"calibration":{"recommended":5,
                "warnings":{"disagreement_too_high":true,
                           "matches_lookahead":true}}}}}"#,
        );
        assert_eq!(delay, TrainingDelay::Calibrated(5));
        assert_eq!(
            warnings,
            TrainingDelayWarnings {
                disagreement_too_high: true,
                matches_lookahead: true,
            }
        );
    }

    #[test]
    fn a_recommended_delay_of_the_wrong_type_is_not_declared() {
        for json in [
            r#"{"data":{"latency":{"calibration":{"recommended":5.5}}}}"#,
            r#"{"data":{"latency":{"calibration":{"recommended":"5"}}}}"#,
            r#"{"data":{"latency":{"calibration":{"recommended":[5]}}}}"#,
        ] {
            let (delay, warnings) = delay_from(json);
            assert_eq!(delay, TrainingDelay::NotDeclared, "{json}");
            assert_eq!(warnings, TrainingDelayWarnings::default(), "{json}");
        }
    }

    #[test]
    fn a_missing_training_section_is_not_declared() {
        assert_eq!(
            declared_training_delay(None),
            (TrainingDelay::NotDeclared, TrainingDelayWarnings::default())
        );
    }

    #[test]
    fn an_unexpected_manual_type_counts_as_absent() {
        let (delay, _) =
            delay_from(r#"{"data":{"latency":{"manual":1.5,"calibration":{"recommended":7}}}}"#);
        assert_eq!(delay, TrainingDelay::Calibrated(7));
    }

    #[test]
    fn an_unexpected_latency_type_is_not_declared() {
        let (delay, _) = delay_from(r#"{"data":{"latency":[1,2]}}"#);
        assert_eq!(delay, TrainingDelay::NotDeclared);
    }

    #[test]
    fn unexpected_warning_types_read_as_false() {
        let (_, warnings) = delay_from(
            r#"{"data":{"latency":{"calibration":{"recommended":5,
                "warnings":{"disagreement_too_high":1,
                           "matches_lookahead":"yes"}}}}}"#,
        );
        assert_eq!(warnings, TrainingDelayWarnings::default());
    }

    /// Writes a fixture with other rates, loads it, and returns the rate NeuralAmpModeler-rs
    /// settled on with what nam-tui says of it.
    fn rate_facts(source: &str, root: Option<f64>, children: Option<f64>) -> (u32, bool) {
        fn set(node: &mut serde_json::Value, rate: Option<f64>) {
            let node = node.as_object_mut().expect("a model node");
            match rate {
                Some(rate) => node.insert("sample_rate".into(), rate.into()),
                None => node.remove("sample_rate"),
            };
        }
        let json = std::fs::read(fixture(source)).expect("fixture json");
        let mut value: serde_json::Value = serde_json::from_slice(&json).expect("parse fixture");
        set(&mut value, root);
        if let Some(submodels) = value["config"]["submodels"].as_array_mut() {
            for submodel in submodels {
                set(&mut submodel["model"], children);
            }
        }
        let path = std::env::temp_dir().join(format!(
            "nam-tui-rate-{}-{root:?}-{children:?}-{source}",
            std::process::id()
        ));
        std::fs::write(&path, value.to_string()).expect("write model");
        let system = SystemSnapshot::capture();
        let pair = load_and_build_model(&path, &system, false, LoadOptions::default())
            .expect("load the rewritten fixture");
        let facts = build_model_facts(&pair, &path, 0);
        let _ = std::fs::remove_file(&path);
        (pair.sample_rate, facts.rate_assumed)
    }

    #[test]
    fn a_rate_is_assumed_only_when_no_part_of_the_file_declares_one() {
        let lstm = "lstm_small.nam";
        assert_eq!(rate_facts(lstm, Some(48_000.0), None), (48_000, false));
        assert_eq!(rate_facts(lstm, Some(44_100.0), None), (44_100, false));
        assert_eq!(rate_facts(lstm, None, None), (48_000, true));
        // The value NAM writes for "unknown", and zero.
        assert_eq!(rate_facts(lstm, Some(-1.0), None), (48_000, true));
        assert_eq!(rate_facts(lstm, Some(0.0), None), (48_000, true));

        let container = "slimmable_container.nam";
        let rate = Some(44_100.0);
        assert_eq!(rate_facts(container, None, rate), (44_100, false));
        assert_eq!(rate_facts(container, rate, None), (44_100, false));
        assert_eq!(rate_facts(container, None, None), (48_000, true));
    }

    #[test]
    fn a_rate_is_read_in_the_models_of_a_chain() {
        let chain = r#"{"architecture":"Sequential","config":{"models":[
            {"architecture":"LSTM","config":{},"weights":[]},
            {"architecture":"LSTM","config":{},"weights":[],"sample_rate":48000}]}}"#;
        assert!(!rate_is_assumed(chain.as_bytes()));
        let silent = chain.replace(r#","sample_rate":48000"#, "");
        assert!(rate_is_assumed(silent.as_bytes()));
    }

    #[test]
    fn an_unreadable_file_gives_no_rate_warning() {
        assert!(!rate_is_assumed(b""));
        assert!(!rate_is_assumed(b"{\"config\":1}"));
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
        assert!(!full.rate_assumed);
        assert_eq!(text(&full.name), "Fixture Full");
        assert_eq!(text(&full.format), ".namb");
        assert_eq!(full.loudness, Some(-18.5));

        let linear_path = dir.join("linear.namb");
        let linear_pair =
            load_and_build_model(&linear_path, &system, false, LoadOptions::default())
                .expect("load linear namb");
        assert!(
            linear_pair.metadata.is_some(),
            "NeuralAmpModeler-rs synthesizes metadata"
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

#[cfg(test)]
mod loader_thread_tests {
    use super::*;
    use crate::ipc::ModelPath;
    use crate::nam::LoadKind;
    use crate::shared::split_queues;
    use std::sync::atomic::AtomicUsize;
    use std::sync::mpsc;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name)
    }

    fn request(path: &Path, kind: LoadKind) -> LoadRequest {
        LoadRequest {
            choices: Default::default(),
            path: ModelPath::from_path(path).expect("path fits"),
            quality: 1.0,
            kind,
            calibrate_input: true,
            output_mode: OutputMode::Normalized,
            interface_dbu: 12.0,
            oversample: 0,
            layers: 0,
        }
    }

    #[test]
    fn the_loader_thread_delivers_a_loaded_linear_model() {
        let path = fixture("linear.nam");
        let engine = Arc::new(EngineShared::new());
        let (_ui, mut audio, loader_queues) = split_queues();
        let (finished_tx, finished_rx) = mpsc::channel();
        let handle = spawn_loader_with(
            Arc::clone(&engine),
            48_000,
            1024,
            loader_queues,
            move |system, engine, request, rate, max_block| {
                let outcome = load_one(system, engine, request, rate, max_block);
                finished_tx.send(()).expect("the test waits for the load");
                outcome
            },
        )
        .expect("spawn loader");
        assert!(audio
            .model_requests
            .push(request(&path, LoadKind::User))
            .is_ok());

        // The seam signals before deliver runs; stopping after the signal lets
        // the thread join once it has pushed the outcome.
        finished_rx.recv().expect("the loader finished the request");
        stop_loader(&engine, handle);

        let outcome = audio.model_outcomes.pop().expect("a delivered outcome");
        let LoadOutcome::Loaded(loaded) = outcome else {
            panic!("linear.nam did not load");
        };
        assert_eq!(loaded.path.display(), path.display().to_string());
        assert_eq!(loaded.sample_rate, 48_000);
        assert_eq!(loaded.architecture, "Linear");
        assert!(!engine.loader_alive.load(Ordering::Acquire));
    }

    #[test]
    fn a_panicking_load_fails_with_the_exact_message_and_the_loader_serves_the_next_request() {
        let path = fixture("linear.nam");
        let engine = Arc::new(EngineShared::new());
        let (_ui, mut audio, loader_queues) = split_queues();
        let (finished_tx, finished_rx) = mpsc::channel();
        let calls = Arc::new(AtomicUsize::new(0));
        let load_calls = Arc::clone(&calls);
        let handle = spawn_loader_with(
            Arc::clone(&engine),
            48_000,
            1024,
            loader_queues,
            move |system, engine, request, rate, max_block| {
                if load_calls.fetch_add(1, Ordering::AcqRel) == 0 {
                    panic!("injected load panic");
                }
                let outcome = load_one(system, engine, request, rate, max_block);
                finished_tx.send(()).expect("the test waits for the load");
                outcome
            },
        )
        .expect("spawn loader");
        assert!(audio
            .model_requests
            .push(request(&path, LoadKind::Quality))
            .is_ok());
        assert!(audio
            .model_requests
            .push(request(&path, LoadKind::User))
            .is_ok());

        finished_rx.recv().expect("the second load finished");
        stop_loader(&engine, handle);

        match audio.model_outcomes.pop().expect("the failed outcome") {
            LoadOutcome::Failed { kind, message } => {
                assert_eq!(kind, LoadKind::Quality);
                assert_eq!(message.display(), "panic while loading the model");
            }
            LoadOutcome::Loaded(_) => panic!("the panicking load reported success"),
        }
        assert!(
            matches!(
                audio.model_outcomes.pop().expect("the second outcome"),
                LoadOutcome::Loaded(_)
            ),
            "the loader thread did not serve the request after the panic"
        );
    }

    #[test]
    fn stopping_the_loader_without_a_request_ends_the_thread_and_clears_alive() {
        let engine = Arc::new(EngineShared::new());
        let (_ui, _audio, loader_queues) = split_queues();
        let handle =
            spawn_loader(Arc::clone(&engine), 48_000, 1024, loader_queues).expect("spawn loader");
        assert!(engine.loader_alive.load(Ordering::Acquire));

        stop_loader(&engine, handle);

        assert!(!engine.loader_alive.load(Ordering::Acquire));
    }

    #[test]
    fn stopping_the_loader_during_a_wavenet_load_delivers_the_cancelled_outcome() {
        let path = fixture("wavenet_small.nam");
        let engine = Arc::new(EngineShared::new());
        let (_ui, mut audio, loader_queues) = split_queues();
        let (started_tx, started_rx) = mpsc::channel();
        let handle = spawn_loader_with(
            Arc::clone(&engine),
            48_000,
            1024,
            loader_queues,
            move |system, engine, request, rate, max_block| {
                started_tx.send(()).expect("the test waits for the load");
                // stop_loader clears the running flag before it joins this
                // thread, so wait for that store and then enter the real load.
                // split_prewarm rechecks the flag on its first step and
                // returns loading cancelled for the wavenet model.
                while engine.loader_running.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                load_one(system, engine, request, rate, max_block)
            },
        )
        .expect("spawn loader");
        assert!(audio
            .model_requests
            .push(request(&path, LoadKind::User))
            .is_ok());

        started_rx.recv().expect("the loader started the request");
        stop_loader(&engine, handle);

        match audio.model_outcomes.pop().expect("the cancelled outcome") {
            LoadOutcome::Failed { kind, message } => {
                assert_eq!(kind, LoadKind::User);
                assert_eq!(message.display(), "loading cancelled");
            }
            LoadOutcome::Loaded(_) => panic!("the cancelled wavenet load was delivered as loaded"),
        }
        assert!(!engine.loader_alive.load(Ordering::Acquire));
    }

    #[test]
    fn stopping_the_loader_drains_retired_models_queued_during_a_load() {
        let path = fixture("linear.nam");
        let system = SystemSnapshot::capture();
        let build_engine = EngineShared::new();
        build_engine.loader_running.store(true, Ordering::Release);
        let retired = match load_one(
            &system,
            &build_engine,
            request(&path, LoadKind::User),
            48_000,
            1024,
        ) {
            LoadOutcome::Loaded(model) => model,
            LoadOutcome::Failed { message, .. } => {
                panic!("building the retired model failed: {}", message.display())
            }
        };

        let engine = Arc::new(EngineShared::new());
        let (_ui, mut audio, loader_queues) = split_queues();
        let (started_tx, started_rx) = mpsc::channel();
        let handle = spawn_loader_with(
            Arc::clone(&engine),
            48_000,
            1024,
            loader_queues,
            move |system, engine, request, rate, max_block| {
                started_tx.send(()).expect("the test waits for the load");
                while engine.loader_running.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                load_one(system, engine, request, rate, max_block)
            },
        )
        .expect("spawn loader");
        assert!(audio
            .model_requests
            .push(request(&path, LoadKind::User))
            .is_ok());

        // The loader is inside the request, past its loop-top drain, so only
        // the final drain at shutdown can consume this retired model.
        started_rx.recv().expect("the loader started the request");
        assert!(audio.model_retired.push(retired).is_ok());
        stop_loader(&engine, handle);

        assert_eq!(
            audio.model_retired.len(),
            0,
            "the final drain must pop every retired model"
        );
    }

    extern "C" {
        fn pthread_getattr_np(
            thread: libc::pthread_t,
            attr: *mut libc::pthread_attr_t,
        ) -> libc::c_int;
        fn pthread_attr_getstack(
            attr: *const libc::pthread_attr_t,
            stackaddr: *mut *mut libc::c_void,
            stacksize: *mut usize,
        ) -> libc::c_int;
        fn pthread_attr_destroy(attr: *mut libc::pthread_attr_t) -> libc::c_int;
    }

    fn current_thread_stack_size() -> usize {
        // SAFETY: zeroed pthread_attr_t is a valid output buffer for
        // pthread_getattr_np, and it is destroyed before returning.
        let mut attr: libc::pthread_attr_t = unsafe { std::mem::zeroed() };
        let mut addr: *mut libc::c_void = std::ptr::null_mut();
        let mut size = 0usize;
        // SAFETY: pthread_getattr_np fills attr for the calling thread;
        // pthread_attr_getstack reads it into local pointers; both return 0.
        unsafe {
            assert_eq!(pthread_getattr_np(libc::pthread_self(), &mut attr), 0);
            assert_eq!(pthread_attr_getstack(&attr, &mut addr, &mut size), 0);
            pthread_attr_destroy(&mut attr);
        }
        size
    }

    #[test]
    fn the_loader_thread_runs_with_an_eight_megabyte_stack() {
        let engine = Arc::new(EngineShared::new());
        let (_ui, mut audio, loader_queues) = split_queues();
        let (stack_tx, stack_rx) = mpsc::channel();
        let handle = spawn_loader_with(
            Arc::clone(&engine),
            48_000,
            1024,
            loader_queues,
            move |_system, _engine, _request, _rate, _max_block| {
                let size = current_thread_stack_size();
                stack_tx
                    .send(size)
                    .expect("the test receives the stack size");
                LoadOutcome::failed(LoadKind::User, "stack probe")
            },
        )
        .expect("spawn loader");
        assert!(audio
            .model_requests
            .push(request(&fixture("linear.nam"), LoadKind::User))
            .is_ok());

        let size = stack_rx.recv().expect("the loader ran the stack probe");
        stop_loader(&engine, handle);

        assert_eq!(size, 8 * 1024 * 1024);
    }

    #[test]
    fn a_multichannel_model_is_rejected_with_the_channel_counts() {
        let dir =
            std::env::temp_dir().join(format!("nam-tui-loader-channels-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("multichannel.nam");
        let json = r#"{
            "version": "0.5.4",
            "architecture": "Linear",
            "config": {
                "in_channels": 1,
                "out_channels": 2,
                "receptive_field": 3,
                "bias": true
            },
            "weights": [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 0.1, 0.2]
        }"#;
        std::fs::write(&path, json).expect("write model");
        let engine = EngineShared::new();
        engine.loader_running.store(true, Ordering::Release);
        let system = SystemSnapshot::capture();
        let outcome = load_model_blocking(
            &system,
            &engine,
            request(&path, LoadKind::User),
            48_000,
            1024,
        );
        match outcome {
            LoadOutcome::Failed { kind, message } => {
                assert_eq!(kind, LoadKind::User);
                assert_eq!(
                    message.display(),
                    "1-in/2-out models are not supported: nam-tui processes a mono signal"
                );
            }
            LoadOutcome::Loaded(_) => panic!("the multichannel model loaded"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
