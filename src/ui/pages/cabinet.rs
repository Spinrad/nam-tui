//! Page « Cabinet » : IR, activation et normalisation.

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
                .unwrap_or_else(|| "aucun".to_string()),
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
            "Normaliser",
            if app.cab_normalize { "ON" } else { "OFF" }.to_string(),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Retirer",
            "Entrée".to_string(),
            Style::new().fg(Color::DarkGray),
            None,
        ),
    ]
}

pub(crate) fn info(app: &App, area: Rect) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "IR : {}",
            app.cab_path
                .as_ref()
                .map(|path| shorten(
                    &path.display().to_string(),
                    area.width.saturating_sub(8) as usize
                ))
                .unwrap_or_else(|| "aucun".to_string())
        )),
        Line::from(format!(
            "Latence IR : {} samples  •  normalisation : {}",
            app.cab_latency,
            if app.cab_normalize { "oui" } else { "non" }
        )),
        Line::from("Entrée sur IR pour charger un .wav ; Retirer pour l'enlever."),
    ]
}
