//! Cabinet page: IR, activation, normalization, cuts and engine.

use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::irs::IrEngine;
use crate::models::is_nam_file;
use crate::text::clean_text;
use crate::ui::cabinet::cut_text;
use crate::ui::{control_item, shorten, theme, App};

use super::{defaults, Help};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    Ir,
    Cabinet,
    Normalize,
    LowCut,
    HighCut,
    Engine,
    Remove,
}

/// The lines of the page, from top to bottom.
pub(crate) const ROWS: [Row; 7] = [
    Row::Ir,
    Row::Cabinet,
    Row::Normalize,
    Row::LowCut,
    Row::HighCut,
    Row::Engine,
    Row::Remove,
];

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    ROWS.into_iter().map(|row| item(app, row)).collect()
}

fn cut(label: &'static str, hz: u32) -> (&'static str, String, Style) {
    let style = if hz == 0 { theme::OFF } else { theme::VALUE };
    (label, cut_text(hz), style)
}

fn item(app: &App, row: Row) -> ListItem<'static> {
    let nam_cabinet = app.cab_path.as_deref().is_some_and(is_nam_file);
    let (label, value, style) = match row {
        Row::Ir => {
            let name = app.cab_path.as_ref().and_then(|path| path.file_name());
            let name = name.map_or_else(
                || "none".to_string(),
                |name| clean_text(&name.to_string_lossy(), usize::MAX),
            );
            ("IR", name, theme::VALUE)
        }
        Row::Cabinet if app.engine.controls.cab_enabled() => {
            ("Cabinet", "ON".to_string(), theme::ON)
        }
        Row::Cabinet => ("Cabinet", "OFF".to_string(), theme::OFF),
        Row::Normalize if nam_cabinet => ("Normalize", "(.wav only)".to_string(), theme::MUTED),
        Row::Normalize => (
            "Normalize",
            app.cab_shape.normalize.label().to_string(),
            theme::VALUE,
        ),
        Row::LowCut if nam_cabinet => ("Low cut", "(.wav only)".to_string(), theme::MUTED),
        Row::HighCut if nam_cabinet => ("High cut", "(.wav only)".to_string(), theme::MUTED),
        Row::LowCut => cut("Low cut", app.cab_shape.cuts.low_hz),
        Row::HighCut => cut("High cut", app.cab_shape.cuts.high_hz),
        Row::Engine if nam_cabinet => ("IR engine", "(.wav only)".to_string(), theme::MUTED),
        Row::Engine => (
            "IR engine",
            app.cab_shape.engine.label().to_string(),
            theme::VALUE,
        ),
        Row::Remove => ("Remove", "(press Enter)".to_string(), theme::MUTED),
    };
    control_item(label, value, style, None)
}

/// The help of a line of the page.
pub(crate) fn help(app: &App, row: Row) -> Help {
    let (what, ours, engine) = match row {
        Row::Ir => (
            "Enter: load a .wav or a .nam. ←→: the next in its folder.",
            "none",
            None,
        ),
        Row::Cabinet => (
            "The speaker and its microphone, after the amp.",
            "OFF",
            None,
        ),
        Row::Normalize => (
            "What sets the level of a .wav IR.",
            "LOUDNESS (NAM-TUI)",
            Some("LOUDNESS"),
        ),
        Row::LowCut => (
            "Takes the lows out of a .wav IR, 20 to 500 Hz.",
            "OFF",
            None,
        ),
        Row::HighCut => (
            "Takes the highs out of a .wav IR, 1 to 20 kHz.",
            "OFF",
            None,
        ),
        // All of them sound the same.
        Row::Engine => (
            match app.cab_shape.engine {
                IrEngine::NamTui => "NAM-TUI: no latency, little work even with a long IR.",
                IrEngine::Auto => "AUTO: no latency, but a big block now and then.",
                IrEngine::Direct => "DIRECT: no latency. For the short IRs.",
                IrEngine::Blocks32
                | IrEngine::Blocks64
                | IrEngine::Blocks128
                | IrEngine::Blocks256 => "BLOCKS: one block later. The larger, the less work.",
            },
            "NAM-TUI",
            None,
        ),
        Row::Remove => {
            return [
                "Enter: takes the IR away.".to_string(),
                "Its file stays where it is.".to_string(),
            ]
        }
    };
    [what.to_string(), defaults(ours, engine)]
}

pub(crate) fn info(app: &App, area: Rect) -> Vec<Line<'static>> {
    let [what, default] = help(app, ROWS[app.selected_control.min(ROWS.len() - 1)]);
    vec![
        Line::from(what),
        Line::from(default),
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
                app.cab_shape.normalize.label()
            }
        )),
    ]
}
