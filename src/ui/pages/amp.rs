//! Amp page: gains, quality and bypass.

use std::sync::atomic::Ordering;

use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::nam::OutputMode;
use crate::telemetry::ModelState;
use crate::ui::{control_item, meter_bar, theme, App};

use super::PageData;

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    let controls = &app.engine.controls;
    vec![
        control_item(
            "Input",
            format!("{:+.1} dB", controls.input_db()),
            theme::VALUE,
            None,
        ),
        control_item(
            "Output",
            format!("{:+.1} dB", controls.output_db()),
            theme::VALUE,
            None,
        ),
        control_item(
            "Quality",
            if app
                .engine
                .telemetry
                .quality_supported
                .load(Ordering::Relaxed)
            {
                format!("{:.2}", controls.quality())
            } else {
                "fixed".to_string()
            },
            theme::VALUE,
            if app
                .engine
                .telemetry
                .quality_supported
                .load(Ordering::Relaxed)
            {
                Some(meter_bar(controls.quality(), 0.0, 1.0, 8))
            } else {
                None
            },
        ),
        control_item(
            "Bypass",
            if controls.bypass() { "ON" } else { "OFF" }.to_string(),
            if controls.bypass() {
                theme::ON
            } else {
                theme::OFF
            },
            None,
        ),
        control_item(
            "Calibrate input",
            if controls.calibrate_input() {
                "ON"
            } else {
                "OFF"
            }
            .to_string(),
            if controls.calibrate_input() {
                theme::ON
            } else {
                theme::OFF
            },
            None,
        ),
        control_item("Output mode", output_mode_text(app), theme::VALUE, None),
        control_item(
            "Interface level",
            format!("{:.1} dBu", controls.interface_dbu()),
            theme::VALUE,
            None,
        ),
        guitar_peak_item(app),
    ]
}

/// Closer than this to full scale, the interface has clipped or is about to.
const INTERFACE_CLIP: f32 = 0.99;

/// The loudest the guitar has been: at the interface, then where the model gets
/// it, after the calibration and the Input gain.  A model was trained on a
/// signal that never went over full scale.
fn guitar_peak_item(app: &App) -> ListItem<'static> {
    let telemetry = &app.engine.telemetry;
    let peak = telemetry.guitar_peak();
    let full_scale = 20.0 * peak.log10();
    let (text, style) = if peak < 1.0e-5 {
        ("none yet".to_string(), theme::MUTED)
    } else if peak >= INTERFACE_CLIP {
        (
            "CLIPS: turn down your interface, then Enter".to_string(),
            theme::ERROR,
        )
    } else {
        let mut text = format!(
            "{:+.1} dBu, {full_scale:+.1} dBFS",
            full_scale + app.engine.controls.interface_dbu()
        );
        let model = full_scale + input_gain_db(app);
        let mut style = theme::VALUE;
        if telemetry.model_state() == ModelState::Active {
            text.push_str(&format!(", {model:+.1} at the model"));
            if model > 0.0 {
                text.push_str(": OVER");
                style = theme::WARNING;
            }
        }
        (text, style)
    };
    control_item("Guitar peak", text, style, None)
}

/// The gain between the interface and the model.
fn input_gain_db(app: &App) -> f32 {
    let calibration = f32::from_bits(
        app.engine
            .telemetry
            .model_input_mult_adj
            .load(Ordering::Relaxed),
    );
    app.engine.controls.input_db() + 20.0 * calibration.log10()
}

/// The output mode, and whether the playing model lacks what it needs: its
/// output gain is then 0 dB.
fn output_mode_text(app: &App) -> String {
    let telemetry = &app.engine.telemetry;
    let mode = app.engine.controls.output_mode();
    let level = match mode {
        OutputMode::Raw => None,
        OutputMode::Normalized => Some(&telemetry.model_loudness),
        OutputMode::Calibrated => Some(&telemetry.model_output_dbu),
    };
    let missing = telemetry.model_state() == ModelState::Active
        && level.is_some_and(|level| !f32::from_bits(level.load(Ordering::Relaxed)).is_finite());
    format!(
        "{}{}",
        mode.as_str().to_uppercase(),
        if missing { " (not in this file)" } else { "" }
    )
}

pub(crate) fn info(app: &App, data: &PageData) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "Before the model: {:+.1} dB  •  Enter resets the peak",
            input_gain_db(app)
        )),
        Line::from(format!("Model cost: {}", data.cost_block)),
        Line::from(format!(
            "Quality: {}",
            if data.quality {
                "adjustable (reload)"
            } else {
                "not adjustable"
            }
        )),
        Line::from("Bypass: 10 ms dry/wet crossfade."),
    ]
}
