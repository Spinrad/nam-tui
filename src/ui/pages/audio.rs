//! Page « Audio » : périphérique, période, tampon, canal et temps réel.

use std::sync::atomic::Ordering;

use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::ui::{control_item, shorten, App};

use super::PageData;

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    vec![
        control_item(
            "Périphérique",
            shorten(&app.device, 24),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Période",
            format!("{} frames", app.period),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Périodes",
            format!("{}", app.periods),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Tampon",
            format!("{} frames", app.buffer),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Canal",
            format!("{}", app.input_channel),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Priorité RT",
            format!("{}", app.rt_priority),
            Style::new().add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Temps réel",
            if app.no_rt { "OFF" } else { "ON" }.to_string(),
            Style::new()
                .fg(if app.no_rt {
                    Color::DarkGray
                } else {
                    Color::Green
                })
                .add_modifier(Modifier::BOLD),
            None,
        ),
        control_item(
            "Hardening",
            if app.rt_hardening { "ON" } else { "OFF" }.to_string(),
            Style::new()
                .fg(if app.rt_hardening {
                    Color::Yellow
                } else {
                    Color::DarkGray
                })
                .add_modifier(Modifier::BOLD),
            None,
        ),
    ]
}

pub(crate) fn info(app: &App, data: &PageData) -> Vec<Line<'static>> {
    vec![
        Line::from(format!(
            "Cible : {}  P{}  {} périodes  B{}{}",
            shorten(&app.device, 18),
            app.period,
            app.periods,
            app.buffer,
            data.audio_dirty
        )),
        Line::from(format!(
            "Effectif : P{}  B{}  ({} p.)  canal {}",
            app.engine.telemetry.period_frames.load(Ordering::Relaxed),
            app.engine.telemetry.buffer_frames.load(Ordering::Relaxed),
            app.engine.telemetry.periods.load(Ordering::Relaxed),
            app.engine.telemetry.input_channel.load(Ordering::Relaxed)
        )),
        Line::from(format!(
            "Hardening : {}  •  CPU {} / TID {}  •  err sched {} aff {}",
            if app.rt_hardening {
                "THP/PM QoS/affinité"
            } else {
                "off"
            },
            data.rt_cpu,
            data.rt_tid,
            data.rt_sched_err,
            data.rt_affinity_err
        )),
        Line::from(format!(
            "Sélection RT : isolé {}  •  housekeeping {}  •  raison {}",
            if app.engine.telemetry.rt_isolated.load(Ordering::Relaxed) {
                "oui"
            } else {
                "non"
            },
            app.engine.telemetry.rt_housekeeping.read(),
            shorten(&app.engine.telemetry.rt_reason.read(), 42)
        )),
        Line::from("Périphérique : Entrée ouvre les PCM hw: duplex."),
    ]
}
