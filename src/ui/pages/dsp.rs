//! DSP page: gate, activation, oversampling and adaptive modes.

use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::audio::gate::{GateKind, GatePosition, GateState};
use crate::shared::Controls;
use crate::ui::{adaptive_label, control_item, os_label, slim_label, theme, App};

use super::PageData;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    Gate,
    GateType,
    Threshold,
    Position,
    Hysteresis,
    Attack,
    Hold,
    Release,
    AutoMax,
    Depth,
    LowCut,
    Activation,
    Oversampling,
    AdaptiveQuality,
    QualityLock,
}

/// The lines of the page: those of the gate depend on its type.
pub(crate) fn rows(controls: &Controls) -> Vec<Row> {
    let mut rows = vec![Row::Gate, Row::GateType, Row::Threshold];
    if controls.gate_kind() == GateKind::NamTui {
        rows.extend([
            Row::Position,
            Row::Hysteresis,
            Row::Attack,
            Row::Hold,
            Row::Release,
        ]);
        if controls.gate_release_auto() {
            rows.push(Row::AutoMax);
        }
        rows.extend([Row::Depth, Row::LowCut]);
    }
    rows.extend([
        Row::Activation,
        Row::Oversampling,
        Row::AdaptiveQuality,
        Row::QualityLock,
    ]);
    rows
}

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    rows(&app.engine.controls)
        .into_iter()
        .map(|row| item(app, row))
        .collect()
}

fn item(app: &App, row: Row) -> ListItem<'static> {
    let controls = &app.engine.controls;
    let (label, value, style) = match row {
        Row::Gate => match (controls.gate_enabled(), app.engine.telemetry.gate_state()) {
            (false, _) => ("Gate", "OFF".to_string(), theme::OFF),
            (true, GateState::Off) => ("Gate", "ON".to_string(), theme::ON),
            (true, GateState::Open) => ("Gate", "ON  •  OPEN".to_string(), theme::ON),
            (true, GateState::Closed) => ("Gate", "ON  •  CLOSED".to_string(), theme::ON),
        },
        Row::GateType => (
            "Gate type",
            controls.gate_kind().label().to_string(),
            theme::VALUE,
        ),
        Row::Threshold => {
            let threshold = match controls.gate_kind() {
                GateKind::NamRs => controls.gate_nam_threshold_db(),
                GateKind::NamTui => controls.gate_threshold_db(),
            };
            if app.noise_measurement.is_some() {
                ("Threshold", "LISTENING…".to_string(), theme::WARNING_STRONG)
            } else {
                ("Threshold", format!("{threshold:.1} dB"), theme::VALUE)
            }
        }
        Row::Position => (
            "Position",
            controls.gate_position().label().to_string(),
            theme::VALUE,
        ),
        Row::Hysteresis => (
            "Hysteresis",
            format!("{:.1} dB", controls.gate_hysteresis_db()),
            theme::VALUE,
        ),
        Row::Attack => (
            "Attack",
            format!("{:.1} ms", controls.gate_attack_ms()),
            theme::VALUE,
        ),
        Row::Hold => (
            "Hold",
            format!("{} ms", controls.gate_hold_ms()),
            theme::VALUE,
        ),
        Row::Release if controls.gate_release_auto() => {
            ("Release", "AUTO".to_string(), theme::VALUE)
        }
        Row::Release => (
            "Release",
            format!("{} ms", controls.gate_release_ms()),
            theme::VALUE,
        ),
        Row::AutoMax => (
            "Auto max",
            format!("{} ms", controls.gate_auto_max_ms()),
            theme::VALUE,
        ),
        Row::Depth => (
            "Depth",
            controls
                .gate_depth_db()
                .map_or_else(|| "SILENCE".to_string(), |depth| format!("{depth:.1} dB")),
            theme::VALUE,
        ),
        Row::LowCut => match controls.gate_low_cut_hz() {
            0 => ("Detector low cut", "OFF".to_string(), theme::OFF),
            hz => ("Detector low cut", format!("{hz} Hz"), theme::VALUE),
        },
        Row::Activation if controls.activation_fast() => {
            ("Activation", "Fast".to_string(), theme::WARNING_STRONG)
        }
        Row::Activation => ("Activation", "Standard".to_string(), theme::ON),
        Row::Oversampling => (
            "Oversampling",
            os_label(controls.oversample()).to_string(),
            theme::VALUE,
        ),
        Row::AdaptiveQuality => (
            "Adaptive quality",
            adaptive_label(controls.adaptive_mode()).to_string(),
            if controls.adaptive_mode() == AdaptiveComputeMode::Off {
                theme::OFF
            } else {
                theme::WARNING_STRONG
            },
        ),
        Row::QualityLock => (
            "Quality lock",
            slim_label(controls.slim_override()).to_string(),
            if controls.slim_override() == SlimOverride::Auto {
                theme::OFF
            } else {
                theme::WARNING_STRONG
            },
        ),
    };
    control_item(label, value, style, None)
}

/// What the selected line does.
fn hint(controls: &Controls, row: Row) -> &'static str {
    match row {
        Row::Gate => "Gate: takes the noise away when you do not play.",
        Row::GateType => match controls.gate_kind() {
            GateKind::NamRs => "NAM-RS: the engine's own gate, after the amp. Soft, one setting.",
            GateKind::NamTui => "NAM-TUI: our gate, quicker to close, with everything to set.",
        },
        Row::Threshold => "The guitar opens the gate above it. Enter: stay quiet, it sets itself.",
        Row::Position => match controls.gate_position() {
            GatePosition::BeforeAmp => "Before the amp: the tone cleans up as the note fades.",
            GatePosition::AfterAmp => "After the amp: the note fades, its tone stays.",
        },
        Row::Hysteresis => "Once open, the gate closes this far below the threshold.",
        Row::Attack => "Time to open. A long one swells like a volume pedal.",
        Row::Hold => "How long the guitar stays quiet before the gate closes.",
        Row::Release if controls.gate_release_auto() => {
            "AUTO: fast when you stop, slow when a note rings. Enter: a fixed time."
        }
        Row::Release => "Time to fade to silence. Enter: AUTO.",
        Row::AutoMax => "The slowest fade AUTO may choose.",
        Row::Depth => "What a closed gate leaves: nothing, or some noise.",
        Row::LowCut => "The gate ignores what is below, like hum. The sound keeps it.",
        _ => "Activation Standard = exact functions; Fast = lower CPU.",
    }
}

pub(crate) fn info(app: &App, data: &PageData) -> Vec<Line<'static>> {
    let controls = &app.engine.controls;
    let rows = rows(controls);
    let selected = rows[app.selected_control.min(rows.len() - 1)];
    vec![
        Line::from(if data.model_rate != 0 && data.model_rate != 48_000 {
            format!(
                "SRC {} Hz -> 48000 Hz  •  oversampling off",
                data.model_rate
            )
        } else {
            format!("Oversampling: {}", os_label(controls.oversample()))
        }),
        Line::from(hint(controls, selected)),
        Line::from(format!(
            "Adaptive quality: {}  •  lock: {}",
            adaptive_label(controls.adaptive_mode()),
            slim_label(controls.slim_override())
        )),
        Line::from(format!(
            "FTZ/DAZ restored: {}  •  retired leaks: {}",
            app.engine
                .telemetry
                .ftz_restores
                .load(std::sync::atomic::Ordering::Relaxed),
            app.engine
                .telemetry
                .retired_leaks
                .load(std::sync::atomic::Ordering::Relaxed)
        )),
    ]
}
