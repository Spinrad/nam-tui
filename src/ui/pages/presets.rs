//! Presets page: load and save the current state.

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::settings::Settings;
use crate::ui::{control_item, App};

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    let mut items = app
        .presets
        .iter()
        .map(|name| {
            control_item(
                name,
                "Enter".to_string(),
                Style::new().add_modifier(Modifier::BOLD),
                None,
            )
        })
        .collect::<Vec<_>>();
    items.push(control_item(
        "Save",
        "s / Enter".to_string(),
        Style::new().fg(Color::Yellow),
        None,
    ));
    items
}

pub(crate) fn info(app: &App) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "{} {} in {}",
            app.presets.len(),
            if app.presets.len() == 1 {
                "preset"
            } else {
                "presets"
            },
            Settings::presets_dir()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "—".to_string())
        )),
        Line::from("Enter: load. s: save the current state."),
        Line::from("Presets include model, IR, gains, gate, RT and latency."),
    ]
}
