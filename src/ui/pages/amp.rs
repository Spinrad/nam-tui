//! Amp page: gains, quality and bypass.

use std::sync::atomic::Ordering;

use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::nam::OutputMode;
use crate::telemetry::ModelState;
use crate::ui::{control_item, meter_bar, theme, App};

use super::{defaults, Help, PageData};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    Input,
    Output,
    Quality,
    Bypass,
    CalibrateInput,
    OutputMode,
    InterfaceLevel,
    GuitarPeak,
}

/// The lines of the page, from top to bottom.
pub(crate) const ROWS: [Row; 8] = [
    Row::Input,
    Row::Output,
    Row::Quality,
    Row::Bypass,
    Row::CalibrateInput,
    Row::OutputMode,
    Row::InterfaceLevel,
    Row::GuitarPeak,
];

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    ROWS.into_iter().map(|row| item(app, row)).collect()
}

fn item(app: &App, row: Row) -> ListItem<'static> {
    let controls = &app.engine.controls;
    let (label, value, style) = match row {
        Row::Input => (
            "Input",
            format!("{:+.1} dB", controls.input_db()),
            theme::VALUE,
        ),
        Row::Output => (
            "Output",
            format!("{:+.1} dB", controls.output_db()),
            theme::VALUE,
        ),
        Row::Quality => return quality_item(app),
        Row::Bypass => switch("Bypass", controls.bypass()),
        Row::CalibrateInput => switch("Calibrate input", controls.calibrate_input()),
        Row::OutputMode => ("Output mode", output_mode_text(app), theme::VALUE),
        Row::InterfaceLevel => (
            "Interface level",
            format!("{:.1} dBu", controls.interface_dbu()),
            theme::VALUE,
        ),
        Row::GuitarPeak => return guitar_peak_item(app),
    };
    control_item(label, value, style, None)
}

fn switch(label: &'static str, on: bool) -> (&'static str, String, Style) {
    if on {
        (label, "ON".to_string(), theme::ON)
    } else {
        (label, "OFF".to_string(), theme::OFF)
    }
}

fn quality_item(app: &App) -> ListItem<'static> {
    let supported = &app.engine.telemetry.quality_supported;
    if !supported.load(Ordering::Relaxed) {
        return control_item("Quality", "fixed".to_string(), theme::VALUE, None);
    }
    let quality = app.engine.controls.quality();
    control_item(
        "Quality",
        format!("{quality:.2}"),
        theme::VALUE,
        Some(meter_bar(quality, 0.0, 1.0, 8)),
    )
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

/// The output mode, and why the playing model gets no gain from it, if it does
/// not.
fn output_mode_text(app: &App) -> String {
    let telemetry = &app.engine.telemetry;
    let mode = app.engine.controls.output_mode();
    let (level, without) = match mode {
        OutputMode::Raw => (None, ""),
        OutputMode::Calibrated => (Some(&telemetry.model_output_dbu), " (not in file)"),
        OutputMode::Normalized => (Some(&telemetry.model_loudness), " (not in file)"),
        OutputMode::Measured => (Some(&telemetry.model_measured_loudness), " (not measured)"),
    };
    // The measurement comes with the reload that the change of mode asks for.
    let applied = telemetry.model_output_mode.load(Ordering::Relaxed);
    let known = telemetry.model_state() == ModelState::Active
        && (mode != OutputMode::Measured || applied == mode.to_u32());
    let missing =
        level.is_some_and(|level| !f32::from_bits(level.load(Ordering::Relaxed)).is_finite());
    format!(
        "{}{}",
        mode.as_str().to_uppercase(),
        if known && missing { without } else { "" }
    )
}

/// The help of a line of the page.
pub(crate) fn help(app: &App, row: Row) -> Help {
    let controls = &app.engine.controls;
    let supported = &app.engine.telemetry.quality_supported;
    let (what, ours, engine) = match row {
        Row::Input => (
            "The level into the amp: more of it, more distortion.",
            "+0.0 dB",
            Some("+0.0 dB"),
        ),
        Row::Output => (
            "The level after the amp. The tone stays the same.",
            "+0.0 dB",
            Some("+0.0 dB"),
        ),
        Row::Quality => (
            if supported.load(Ordering::Relaxed) {
                "Smaller sizes of the model take less CPU."
            } else {
                "This model has one size: Quality changes nothing."
            },
            "1.00",
            None,
        ),
        Row::Bypass => (
            "The guitar without the amp. Also with b.",
            "OFF",
            Some("OFF"),
        ),
        Row::CalibrateInput => (
            "Gives the model the level it was captured at, if known.",
            "ON",
            Some("OFF"),
        ),
        Row::OutputMode => (
            match controls.output_mode() {
                OutputMode::Raw => "RAW: the model as it comes, loud or not.",
                OutputMode::Calibrated => "CALIBRATED: as loud as the real amp was, if known.",
                OutputMode::Normalized => "As loud as the others, as written in the file.",
                OutputMode::Measured => "As loud as the others, as nam-tui measures it.",
            },
            "NORMALIZED (NAM-TUI)",
            Some("NORMALIZED"),
        ),
        Row::InterfaceLevel => (
            "The most your interface takes. Gain or pad moved? Redo it.",
            "12.0 dBu",
            Some("12.0 dBu"),
        ),
        Row::GuitarPeak => {
            return [
                "The loudest your guitar has been. Enter resets it.".to_string(),
                "OVER: turn Input down, the model distorts by itself.".to_string(),
            ]
        }
    };
    [what.to_string(), defaults(ours, engine)]
}

pub(crate) fn info(app: &App, data: &PageData) -> Vec<Line<'static>> {
    let [what, default] = help(app, ROWS[app.selected_control.min(ROWS.len() - 1)]);
    vec![
        Line::from(what),
        Line::from(default),
        Line::from(format!("Before the model: {:+.1} dB", input_gain_db(app))),
        Line::from(format!("Model cost: {}", data.cost_block)),
    ]
}
