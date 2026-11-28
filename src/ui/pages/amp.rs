//! Amp page: gains, quality and bypass.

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
            "Input",
            format!("{:+.1} dB", controls.input_db()),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Output",
            format!("{:+.1} dB", controls.output_db()),
            Style::new().add_modifier(Modifier::BOLD),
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
            Style::new().add_modifier(Modifier::BOLD),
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
