//! Page « Presets » : chargement et sauvegarde de l'état courant.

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
                "Entrée".to_string(),
                Style::new().add_modifier(Modifier::BOLD),
                None,
            )
        })
        .collect::<Vec<_>>();
    items.push(control_item(
        "Sauvegarder",
        "s / Entrée".to_string(),
        Style::new().fg(Color::Yellow),
        None,
    ));
    items
}

pub(crate) fn info(app: &App) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "{} preset(s) dans {}",
            app.presets.len(),
            Settings::presets_dir()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "—".to_string())
        )),
        Line::from("Entrée : charger. s : sauvegarder l'état courant."),
        Line::from("Les presets incluent modèle, IR, gains, gate, RT et latence."),
    ]
}
