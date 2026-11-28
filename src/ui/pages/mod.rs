//! Per-page content of the settings panel (`App::draw_page`).
//!
//! Mechanical split of the former `draw_page` match arms (R4-01).  The frame,
//! title, list widget and paragraph widget stay in `ui::App`.

pub(crate) mod amp;
pub(crate) mod audio;
pub(crate) mod cabinet;
pub(crate) mod dsp;
pub(crate) mod model;
pub(crate) mod presets;

use std::sync::atomic::Ordering;

use crate::ui::App;

/// Values shared by several page descriptions, computed once per draw exactly
/// like the former `draw_page` body.
pub(super) struct PageData {
    pub(super) cost_block: String,
    pub(super) model_rate: u32,
    pub(super) model_details: String,
    pub(super) rt_cpu: i32,
    pub(super) rt_tid: i64,
    pub(super) rt_sched_err: i32,
    pub(super) rt_affinity_err: i32,
    pub(super) quality: bool,
    pub(super) audio_dirty: &'static str,
}

impl PageData {
    pub(super) fn new(app: &App) -> Self {
        let cost = app.engine.telemetry.model_cost_ns();
        let model_rate = app
            .engine
            .telemetry
            .model_sample_rate
            .load(Ordering::Relaxed);
        let model_details = app.engine.telemetry.model_details.read();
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
        let os_factor = if model_rate != 0 && model_rate != 48_000 {
            1
        } else {
            match app.engine.controls.oversample() {
                0 => 1,
                1 => 2,
                _ => 4,
            }
        };
        let rate_factor = if model_rate == 0 {
            1.0
        } else {
            model_rate as f32 / 48_000.0
        };
        let cost_block = if cost > 0.0 {
            format!(
                "{:.0} ns/éch. (~{:.0} µs/bloc à {}×)",
                cost,
                cost * block_frames as f32 * os_factor as f32 * rate_factor / 1000.0,
                os_factor
            )
        } else {
            "—".to_string()
        };
        let quality = app
            .engine
            .telemetry
            .quality_supported
            .load(Ordering::Relaxed);
        let audio_dirty = if app.audio_dirty {
            "  [a appliquer]"
        } else {
            ""
        };
        Self {
            cost_block,
            model_rate,
            model_details,
            rt_cpu,
            rt_tid,
            rt_sched_err,
            rt_affinity_err,
            quality,
            audio_dirty,
        }
    }
}
