//! Page « Modèle » : sélection, rescanner et métadonnées du modèle courant.

use std::sync::atomic::Ordering;

use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::ui::{adaptive_state_label, control_item, shorten, App};

use super::PageData;

pub(crate) fn items(_app: &App) -> Vec<ListItem<'static>> {
    vec![
        control_item(
            "Choisir",
            "Entrée".to_string(),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Rescanner",
            "Entrée".to_string(),
            Style::new().fg(Color::DarkGray),
            None,
        ),
    ]
}

pub(crate) fn info(app: &App, area: Rect, data: &PageData) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "Chemin : {}",
            shorten(
                &app.engine.telemetry.model_path.read(),
                area.width.saturating_sub(14) as usize
            )
        )),
        Line::from(format!(
            "Architecture : {} / {}  •  profil {}",
            shorten(&app.engine.telemetry.model_arch.read(), 24),
            shorten(&app.engine.telemetry.model_topology.read(), 24),
            app.engine.telemetry.model_profile.read()
        )),
        Line::from(format!("Coût modèle : {}", data.cost_block)),
        Line::from(format!(
            "Qualité : effective {:.0}% / plafond {:.0}%  •  automate {}",
            f32::from_bits(
                app.engine
                    .telemetry
                    .effective_quality
                    .load(Ordering::Relaxed)
            ) * 100.0,
            f32::from_bits(app.engine.telemetry.quality_ceiling.load(Ordering::Relaxed)) * 100.0,
            adaptive_state_label(app.engine.telemetry.adaptive_state.load(Ordering::Relaxed))
        )),
        Line::from(if data.model_details.is_empty() {
            "Métadonnées : —".to_string()
        } else {
            format!("Métadonnées : {}", data.model_details)
        }),
    ]
}
