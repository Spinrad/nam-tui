//! Per-page content of the settings panel (`App::draw_page`).
//!
//! Split out of the former `draw_page` match, one module per page.  The frame,
//! title, list widget and paragraph widget stay in `ui::App`.

pub(crate) mod amp;
pub(crate) mod audio;
pub(crate) mod cabinet;
pub(crate) mod dsp;
pub(crate) mod model;
pub(crate) mod presets;
pub(crate) mod system;

use std::sync::atomic::Ordering;

use crate::nam::model::{DeclaredFacts, FixedText, TrainingDelay, TrainingDelayWarnings};
use crate::nam::OutputMode;
use crate::ui::App;

/// What the selected line does, then what it is on a new installation.  The two
/// fit on one line each at 100 columns.
pub(crate) type Help = [String; 2];

/// Our default, and that of NeuralAmpModeler-rs if it has the same setting.
fn defaults(ours: &str, engine: Option<&str>) -> String {
    match engine {
        None => format!("Default: {ours}"),
        Some(engine) if engine == ours => format!("Default: {ours}, as in NAM-RS"),
        Some(engine) => format!("Default: {ours}  •  in NAM-RS: {engine}"),
    }
}

fn optional_f32(bits: u32) -> Option<f32> {
    let value = f32::from_bits(bits);
    value.is_finite().then_some(value)
}

fn training_delay(
    telemetry: &crate::telemetry::Telemetry,
) -> (TrainingDelay, TrainingDelayWarnings) {
    let delay = TrainingDelay::from_telemetry(
        telemetry.model_training_delay.load(Ordering::Relaxed),
        telemetry
            .model_training_delay_samples
            .load(Ordering::Relaxed),
    );
    let warnings = TrainingDelayWarnings {
        disagreement_too_high: telemetry
            .model_training_delay_disagreement
            .load(Ordering::Relaxed),
        matches_lookahead: telemetry
            .model_training_delay_lookahead
            .load(Ordering::Relaxed),
    };
    (delay, warnings)
}

/// Values shared by several page descriptions, computed once per draw exactly
/// like the former `draw_page` body.
pub(super) struct PageData {
    pub(super) cost_block: String,
    pub(super) cost_us_per_block: f32,
    pub(super) period_frames: u32,
    pub(super) sample_rate: u32,
    pub(super) model_rate: u32,
    pub(super) model_rate_assumed: bool,
    pub(super) model_has_metadata: bool,
    pub(super) declared: DeclaredFacts,
    pub(super) model_name: String,
    pub(super) model_author: String,
    pub(super) model_gear: String,
    pub(super) model_kind: String,
    pub(super) model_file_name: String,
    pub(super) model_format: String,
    pub(super) model_quality_count: u8,
    pub(super) model_input_mult_adj: f32,
    pub(super) model_output_mult_adj: f32,
    pub(super) model_calibrate_input: bool,
    pub(super) model_output_mode: OutputMode,
    pub(super) rt_cpu: i32,
    pub(super) rt_tid: i64,
    pub(super) rt_sched_err: i32,
    pub(super) rt_affinity_err: i32,
    pub(super) audio_dirty: &'static str,
}

impl PageData {
    pub(super) fn new(app: &App) -> Self {
        let cost = app.engine.telemetry.model_cost_ns();
        let telemetry = &app.engine.telemetry;
        let model_rate = telemetry.model_sample_rate.load(Ordering::Relaxed);
        let model_rate_assumed = telemetry.model_rate_assumed.load(Ordering::Relaxed);
        let period_frames = app.engine.telemetry.period_frames.load(Ordering::Relaxed);
        let sample_rate = app.engine.telemetry.sample_rate.load(Ordering::Relaxed);
        let model_has_metadata = app
            .engine
            .telemetry
            .model_has_metadata
            .load(Ordering::Relaxed);
        let model_name = app.engine.telemetry.model_name.read();
        let model_author = app.engine.telemetry.model_author.read();
        let model_gear = app.engine.telemetry.model_gear.read();
        let model_kind = app.engine.telemetry.model_kind.read();
        let model_file_name = app.engine.telemetry.model_file_name.read();
        let model_date = app.engine.telemetry.model_date.read();
        let model_input_dbu =
            optional_f32(app.engine.telemetry.model_input_dbu.load(Ordering::Relaxed));
        let model_output_dbu = optional_f32(
            app.engine
                .telemetry
                .model_output_dbu
                .load(Ordering::Relaxed),
        );
        let model_loudness =
            optional_f32(app.engine.telemetry.model_loudness.load(Ordering::Relaxed));
        let model_training_esr = optional_f32(
            app.engine
                .telemetry
                .model_training_esr
                .load(Ordering::Relaxed),
        );
        let (model_training_delay, model_training_delay_warnings) =
            training_delay(&app.engine.telemetry);
        let declared = DeclaredFacts {
            has_metadata: model_has_metadata,
            name: FixedText::from_text(&model_name),
            author: FixedText::from_text(&model_author),
            gear: FixedText::from_text(&model_gear),
            kind: FixedText::from_text(&model_kind),
            date: FixedText::from_text(&model_date),
            input_dbu: model_input_dbu,
            output_dbu: model_output_dbu,
            loudness: model_loudness,
            training_esr: model_training_esr,
            training_delay: model_training_delay,
            training_delay_warnings: model_training_delay_warnings,
        };
        let model_format = app.engine.telemetry.model_format.read();
        let model_quality_count = app
            .engine
            .telemetry
            .model_quality_count
            .load(Ordering::Relaxed);
        let model_input_mult_adj = f32::from_bits(
            app.engine
                .telemetry
                .model_input_mult_adj
                .load(Ordering::Relaxed),
        );
        let model_output_mult_adj = f32::from_bits(
            app.engine
                .telemetry
                .model_output_mult_adj
                .load(Ordering::Relaxed),
        );
        let model_calibrate_input = app
            .engine
            .telemetry
            .model_calibrate_input
            .load(Ordering::Relaxed);
        let mode = &app.engine.telemetry.model_output_mode;
        let model_output_mode = OutputMode::from_u32(mode.load(Ordering::Relaxed));
        let rt_cpu = app.engine.telemetry.rt_cpu.load(Ordering::Relaxed);
        let rt_tid = app.engine.telemetry.rt_tid.load(Ordering::Relaxed);
        let rt_sched_err = app.engine.telemetry.rt_sched_err.load(Ordering::Relaxed);
        let rt_affinity_err = app.engine.telemetry.rt_affinity_err.load(Ordering::Relaxed);
        let block_frames = {
            let actual = app.engine.telemetry.period_frames.load(Ordering::Relaxed);
            if actual > 0 {
                actual
            } else {
                app.period
            }
        };
        let os_factor = 1u32 << app.engine.telemetry.oversample_factor();
        let rate_factor = if model_rate == 0 {
            1.0
        } else {
            model_rate as f32 / 48_000.0
        };
        let cost_us_per_block = if cost > 0.0 {
            cost * block_frames as f32 * os_factor as f32 * rate_factor / 1000.0
        } else {
            0.0
        };
        let cost_block = if cost > 0.0 {
            format!(
                "{:.0} ns/sample (~{:.0} µs/block at {}x)",
                cost, cost_us_per_block, os_factor
            )
        } else {
            "—".to_string()
        };
        let audio_dirty = if app.audio_dirty { "  [press a]" } else { "" };
        Self {
            cost_block,
            cost_us_per_block,
            period_frames,
            sample_rate,
            model_rate,
            model_rate_assumed,
            model_has_metadata,
            declared,
            model_name,
            model_author,
            model_gear,
            model_kind,
            model_file_name,
            model_format,
            model_quality_count,
            model_input_mult_adj,
            model_output_mult_adj,
            model_calibrate_input,
            model_output_mode,
            rt_cpu,
            rt_tid,
            rt_sched_err,
            rt_affinity_err,
            audio_dirty,
        }
    }
}
