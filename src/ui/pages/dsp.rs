//! Page « DSP » : gate, activation, oversampling et modes adaptatifs.

use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::ui::{adaptive_label, control_item, os_label, slim_label, App};

use super::PageData;

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    let controls = &app.engine.controls;
    vec![
        control_item(
            "Gate",
            if controls.gate_enabled() { "ON" } else { "OFF" }.to_string(),
            Style::new()
                .fg(if controls.gate_enabled() {
                    Color::Green
                } else {
                    Color::DarkGray
                })
                .add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Seuil",
            format!("{:.1} dB", controls.gate_threshold_db()),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Hystérésis",
            format!("{:.1} dB", controls.gate_hysteresis_db()),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Hold",
            format!("{} ms", controls.gate_hold_ms()),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Release",
            format!("{} ms", controls.gate_release_ms()),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Activation",
            if controls.activation_fast() {
                "Fast".to_string()
            } else {
                "Standard".to_string()
            },
            Style::new()
                .fg(if controls.activation_fast() {
                    Color::Yellow
                } else {
                    Color::Green
                })
                .add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Oversampling",
            os_label(controls.oversample()).to_string(),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Adaptatif",
            adaptive_label(controls.adaptive_mode()).to_string(),
            Style::new()
                .fg(if controls.adaptive_mode() == AdaptiveComputeMode::Off {
                    Color::DarkGray
                } else {
                    Color::Yellow
                })
                .add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Slim override",
            slim_label(controls.slim_override()).to_string(),
            Style::new()
                .fg(if controls.slim_override() == SlimOverride::Auto {
                    Color::DarkGray
                } else {
                    Color::Yellow
                })
                .add_modifier(Modifier::BOLD),
            None,
        ),
    ]
}

pub(crate) fn info(app: &App, data: &PageData) -> Vec<Line<'static>> {
    let controls = &app.engine.controls;
    vec![
        Line::from(if data.model_rate != 0 && data.model_rate != 48_000 {
            format!(
                "SRC {} Hz → 48000 Hz  •  oversampling ignoré  •  gate : {}",
                data.model_rate,
                if controls.gate_enabled() { "ON" } else { "OFF" }
            )
        } else {
            format!(
                "Oversampling : {}  •  gate : {}",
                os_label(controls.oversample()),
                if controls.gate_enabled() { "ON" } else { "OFF" }
            )
        }),
        Line::from("Activation Standard = parité NAMCore ; Fast = CPU réduit."),
        Line::from(format!(
            "Adaptatif : {}  •  slim : {}",
            adaptive_label(controls.adaptive_mode()),
            slim_label(controls.slim_override())
        )),
    ]
}
