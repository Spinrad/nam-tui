//! Cabinet page: IR, activation and normalization.

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::ui::{control_item, shorten, App};

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    let controls = &app.engine.controls;
    vec![
        control_item(
            "IR",
            app.cab_path
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| "none".to_string()),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Cabinet",
            if controls.cab_enabled() { "ON" } else { "OFF" }.to_string(),
            Style::new()
                .fg(if controls.cab_enabled() {
                    Color::Green
                } else {
                    Color::DarkGray
                })
                .add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Normalize",
            if app.cab_normalize { "ON" } else { "OFF" }.to_string(),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Remove",
            "(press Enter)".to_string(),
            Style::new().fg(Color::DarkGray),
            None,
        ),
    ]
}

pub(crate) fn info(app: &App, area: Rect) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "IR: {}",
            app.cab_path
                .as_ref()
                .map(|path| shorten(
                    &path.display().to_string(),
                    area.width.saturating_sub(8) as usize
                ))
                .unwrap_or_else(|| "none".to_string())
        )),
        Line::from(format!(
            "IR latency: {} samples  •  normalization: {}",
            app.cab_latency,
            if app.cab_normalize { "ON" } else { "OFF" }
        )),
        Line::from("Press Enter on IR to load a .wav; Remove clears it."),
    ]
}
