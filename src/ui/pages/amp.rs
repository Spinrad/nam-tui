//! Page « Ampli » : gains, qualité et bypass.

use std::sync::atomic::Ordering;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::ui::{control_item, meter_bar, App};

use super::PageData;

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    let controls = &app.engine.controls;
    vec![
        control_item(
            "Entrée",
            format!("{:+.1} dB", controls.input_db()),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Sortie",
            format!("{:+.1} dB", controls.output_db()),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Qualité",
            format!(
                "{:.2}{}",
                controls.quality(),
                if app
                    .engine
                    .telemetry
                    .quality_supported
                    .load(Ordering::Relaxed)
                {
                    ""
                } else {
                    " n/a"
                }
            ),
            Style::new().add_modifier(Modifier::BOLD),
            Some(meter_bar(controls.quality(), 0.0, 1.0, 8)),
        ),
        control_item(
            "Bypass",
            if controls.bypass() { "ON" } else { "OFF" }.to_string(),
            Style::new()
                .fg(if controls.bypass() {
                    Color::Green
                } else {
                    Color::DarkGray
                })
                .add_modifier(Modifier::BOLD),
            None,
        ),
    ]
}

pub(crate) fn info(data: &PageData) -> Vec<Line<'static>> {
    vec![
        Line::from(format!("Coût modèle : {}", data.cost_block)),
        Line::from(format!(
            "Qualité : {}",
            if data.quality {
                "réglable (rechargement)"
            } else {
                "non réglable"
            }
        )),
        Line::from("Bypass : fondu sec/traité de 10 ms."),
    ]
}
