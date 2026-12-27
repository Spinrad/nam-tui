//! Cabinet page: IR, activation and normalization.

use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::models::is_nam_file;
use crate::text::clean_text;
use crate::ui::{control_item, shorten, theme, App};

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    let controls = &app.engine.controls;
    let nam_cabinet = app.cab_path.as_deref().is_some_and(is_nam_file);
    vec![
        control_item(
            "IR",
            app.cab_path
                .as_ref()
                .and_then(|path| path.file_name())
                .map(|name| clean_text(&name.to_string_lossy(), usize::MAX))
                .unwrap_or_else(|| "none".to_string()),
            theme::VALUE,
            None,
        ),
        control_item(
            "Cabinet",
            if controls.cab_enabled() { "ON" } else { "OFF" }.to_string(),
            if controls.cab_enabled() {
                theme::ON
            } else {
                theme::OFF
            },
            None,
        ),
        control_item(
            "Normalize",
            if nam_cabinet {
                "(.wav only)"
            } else {
                app.cab_normalize.label()
            }
            .to_string(),
            if nam_cabinet {
                theme::MUTED
            } else {
                theme::VALUE
            },
            None,
        ),
        control_item("Remove", "(press Enter)".to_string(), theme::MUTED, None),
    ]
}

pub(crate) fn info(app: &App, area: Rect) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "IR: {}",
            app.cab_path
                .as_ref()
                .map(|path| {
                    let max = area.width.saturating_sub(8) as usize;
                    shorten(&clean_text(&path.display().to_string(), max), max)
                })
                .unwrap_or_else(|| "none".to_string())
        )),
        Line::from(format!(
            "IR latency: {} samples  •  normalization: {}",
            app.cab_latency,
            if app.cab_path.as_deref().is_some_and(is_nam_file) {
                ".wav only"
            } else {
                app.cab_normalize.label()
            }
        )),
        Line::from("Enter on IR: load a .wav or .nam; Remove clears it."),
        Line::from("←→ on IR: previous or next file of its folder."),
    ]
}
