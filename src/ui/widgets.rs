//! Drawing helpers shared by the pages: control lists, centred boxes, bars,
//! and text that fits a width.

use crate::telemetry::{EngineState, ModelState};
use crate::ui::theme;
use crate::ui::App;
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{List, ListItem, ListState, Paragraph, Wrap};
use ratatui::Frame;

pub(super) const ASCII_BARS: ratatui::symbols::bar::Set = ratatui::symbols::bar::Set {
    full: "#",
    seven_eighths: "#",
    three_quarters: "=",
    five_eighths: "=",
    half: "+",
    three_eighths: "-",
    one_quarter: ".",
    one_eighth: ".",
    empty: " ",
};

pub(super) fn draw_control_list(
    app: &App,
    frame: &mut Frame<'_>,
    area: Rect,
    items: Vec<ListItem<'static>>,
) {
    let list = List::new(items)
        .highlight_style(theme::selection(app.no_color))
        .highlight_symbol("> ");
    let mut state = ListState::default();
    state.select(Some(
        app.selected_control.min(app.page_len().saturating_sub(1)),
    ));
    frame.render_stateful_widget(list, area, &mut state);
}

pub(super) fn draw_page_info(frame: &mut Frame<'_>, area: Rect, info: Vec<Line<'static>>) {
    frame.render_widget(
        Paragraph::new(Text::from(info)).wrap(Wrap { trim: true }),
        area,
    );
}

pub(super) fn draw_page_info_unwrapped(
    frame: &mut Frame<'_>,
    area: Rect,
    info: Vec<Line<'static>>,
) {
    frame.render_widget(Paragraph::new(Text::from(info)), area);
}

pub(super) fn centered_rect(area: Rect, percent_x: u16, percent_y: u16) -> Rect {
    let vertical = Layout::vertical([
        Constraint::Percentage((100 - percent_y) / 2),
        Constraint::Percentage(percent_y),
        Constraint::Percentage((100 - percent_y) / 2),
    ])
    .split(area);
    Layout::horizontal([
        Constraint::Percentage((100 - percent_x) / 2),
        Constraint::Percentage(percent_x),
        Constraint::Percentage((100 - percent_x) / 2),
    ])
    .split(vertical[1])[1]
}

pub(super) fn model_name(path: &str) -> String {
    if path.is_empty() {
        return "none".to_string();
    }
    std::path::Path::new(path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

pub(super) fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut shortened: String = text.chars().take(max.saturating_sub(3)).collect();
    shortened.push('…');
    shortened
}

/// Joins segments with the field separator while they fit, then starts a
/// continuation line prefixed with the separator.  A single segment longer
/// than `width` stays on its own line.
pub(super) fn wrap_segments(segments: &[&str], width: usize) -> Vec<String> {
    const SEP: &str = "  •  ";
    let mut lines = Vec::new();
    let mut current: Option<String> = None;
    for segment in segments {
        match current.take() {
            None => current = Some((*segment).to_string()),
            Some(line) => {
                let candidate = format!("{line}{SEP}{segment}");
                if candidate.chars().count() <= width {
                    current = Some(candidate);
                } else {
                    lines.push(line);
                    current = Some(format!("{SEP}{segment}"));
                }
            }
        }
    }
    if let Some(line) = current {
        lines.push(line);
    }
    lines
}

/// One column wider than the longest control label, so every value starts
/// after at least one space.
const LONGEST_CONTROL_LABEL: &str = "Adaptive quality";
pub(super) const CONTROL_LABEL_WIDTH: usize = LONGEST_CONTROL_LABEL.len() + 1;

/// Number of visual lines a wrapped paragraph needs.  Shared by the System
/// details panel and the footer, which both have to drop the oldest line when
/// space runs out.
pub(super) fn wrapped_lines(text: &str, width: u16) -> usize {
    let width = width as usize;
    if width == 0 {
        return 1;
    }
    let mut lines = 1;
    let mut column = 0;
    for word in text.split_whitespace() {
        let length = word.chars().count();
        if column == 0 {
            column = length;
        } else if column + 1 + length <= width {
            column += 1 + length;
        } else {
            lines += 1;
            column = length;
        }
        while column > width {
            lines += 1;
            column -= width;
        }
    }
    lines
}

pub(super) fn control_item(
    label: &str,
    value: String,
    value_style: Style,
    bar: Option<String>,
) -> ListItem<'static> {
    let mut spans = vec![
        Span::styled(
            format!("{label:<width$}", width = CONTROL_LABEL_WIDTH),
            theme::LABEL,
        ),
        Span::styled(value, value_style),
    ];
    if let Some(bar) = bar {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(bar, theme::SUCCESS));
    }
    ListItem::new(Line::from(spans))
}

pub(super) fn meter_bar(value: f32, min: f32, max: f32, width: usize) -> String {
    let normalized = ((value - min) / (max - min)).clamp(0.0, 1.0);
    let filled = (normalized * width as f32).round() as usize;
    format!("{}{}", "#".repeat(filled), "-".repeat(width - filled))
}

pub(super) fn level_bar_width(peak: f32, width: usize) -> String {
    let db = if peak > 1.0e-6 {
        20.0 * peak.log10()
    } else {
        -60.0
    };
    meter_bar(db, -60.0, 0.0, width)
}

pub(super) fn level_bar(peak: f32) -> String {
    level_bar_width(peak, 10)
}

pub(super) fn adaptive_state_label(state: u8) -> &'static str {
    match state {
        0 => "Full",
        1 => "Reduced",
        2 => "Minimal",
        _ => "Off",
    }
}

pub(super) fn adaptive_label(mode: AdaptiveComputeMode) -> &'static str {
    match mode {
        AdaptiveComputeMode::Off => "Off",
        AdaptiveComputeMode::Conservative => "Conservative",
        AdaptiveComputeMode::Aggressive => "Aggressive",
        _ => "?",
    }
}

pub(super) fn slim_label(mode: SlimOverride) -> &'static str {
    match mode {
        SlimOverride::Auto => "Auto",
        SlimOverride::ForceFull => "Full",
        SlimOverride::ForceLite => "Lite",
        _ => "?",
    }
}

pub(super) fn os_label(factor: u8) -> &'static str {
    match factor {
        1 => "2x",
        2 => "4x",
        _ => "off",
    }
}

pub(super) fn peak_ratio(peak: f32) -> f64 {
    let db = if peak > 1.0e-6 {
        20.0 * peak.log10()
    } else {
        -60.0
    };
    f64::from(((db + 60.0) / 60.0).clamp(0.0, 1.0))
}

pub(super) fn level_db(peak: f32) -> String {
    if !peak.is_finite() || peak < 1.0e-5 {
        "—".to_string()
    } else {
        format!("{:+.1}", 20.0 * peak.log10())
    }
}

pub(super) fn model_state_label(state: ModelState) -> &'static str {
    match state {
        ModelState::None => "[none]",
        ModelState::Loading => "[loading…]",
        ModelState::Active => "[active]",
        ModelState::Failed => "[failed]",
    }
}

pub(super) fn engine_state_label(state: EngineState) -> &'static str {
    match state {
        EngineState::Starting => "starting",
        EngineState::Running => "running",
        EngineState::Recovering => "recovering",
        EngineState::Stopped => "stopped",
        EngineState::Error => "error",
        EngineState::Waiting => "waiting",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::widgets::List;
    use ratatui::Terminal;

    const CONTROL_LABELS: &[&str] = &[
        "Device",
        "Period",
        "Periods",
        "Buffer",
        "Channel",
        "RT priority",
        "Real-time",
        "Hardening",
        "Input",
        "Output",
        "Quality",
        "Bypass",
        "Gate",
        "Threshold",
        "Hysteresis",
        "Hold",
        "Release",
        "Activation",
        "Oversampling",
        "Adaptive quality",
        "Quality lock",
        "IR",
        "Cabinet",
        "Normalize",
        "Remove",
        "Choose",
        "Rescan",
        "Details",
        "Save",
    ];

    fn rendered_item(label: &str, value: &str) -> String {
        let backend = TestBackend::new(60, 1);
        let mut terminal = Terminal::new(backend).expect("terminal");
        let item = control_item(label, value.to_string(), Style::default(), None);
        terminal
            .draw(|frame| frame.render_widget(List::new(vec![item]), frame.area()))
            .expect("draw");
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    }

    #[test]
    fn wrapped_lines_at_boundaries() {
        assert_eq!(wrapped_lines("abcde", 5), 1);
        assert_eq!(wrapped_lines("abcde", 4), 2);
        assert_eq!(wrapped_lines("abcdefgh", 3), 3);
        assert_eq!(wrapped_lines("", 5), 1);
        assert_eq!(wrapped_lines("abcdefghij", 2), 5);
        assert_eq!(wrapped_lines("abcdefghijk abcd abcd", 20), 2);
        assert_eq!(wrapped_lines("a bb a", 3), 3);
        assert_eq!(wrapped_lines("a bb bb", 2), 3);
    }

    #[test]
    fn every_control_label_leaves_a_space_before_its_value() {
        let longest = CONTROL_LABELS
            .iter()
            .map(|label| label.chars().count())
            .max()
            .expect("labels");
        for label in CONTROL_LABELS {
            let row = rendered_item(label, "VALUE");
            let value_start = row.find("VALUE").expect("value");
            assert_eq!(
                value_start,
                longest + 1,
                "{label:?} value is not in the shared column: {row:?}"
            );
            assert_eq!(
                row.chars().nth(value_start - 1),
                Some(' '),
                "{label:?} value touches the label: {row:?}"
            );
        }
    }

    #[test]
    fn engine_state_labels_name_every_state() {
        for (state, label) in [
            (EngineState::Starting, "starting"),
            (EngineState::Running, "running"),
            (EngineState::Recovering, "recovering"),
            (EngineState::Stopped, "stopped"),
            (EngineState::Error, "error"),
            (EngineState::Waiting, "waiting"),
        ] {
            assert_eq!(engine_state_label(state), label);
        }
    }
}
