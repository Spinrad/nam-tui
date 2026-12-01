use crate::telemetry::{EngineState, ModelState};
use crate::ui::App;
use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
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
        .highlight_style(
            Style::new()
                .bg(Color::DarkGray)
                .fg(Color::White)
                .add_modifier(Modifier::BOLD),
        )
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

pub(super) fn control_item(
    label: &str,
    value: String,
    value_style: Style,
    bar: Option<String>,
) -> ListItem<'static> {
    let mut spans = vec![
        Span::styled(format!("{label:<13}"), Style::new().fg(Color::Cyan)),
        Span::styled(value, value_style),
    ];
    if let Some(bar) = bar {
        spans.push(Span::raw("  "));
        spans.push(Span::styled(bar, Style::new().fg(Color::Green)));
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

pub(super) fn level_color(peak: f32) -> Color {
    if peak >= 1.0 {
        Color::Red
    } else if peak >= 0.5 {
        Color::Yellow
    } else if peak > 1.0e-5 {
        Color::Green
    } else {
        Color::DarkGray
    }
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

pub(super) fn model_color(state: ModelState) -> Color {
    match state {
        ModelState::Active => Color::Green,
        ModelState::Loading => Color::Yellow,
        ModelState::Failed => Color::Red,
        ModelState::None => Color::DarkGray,
    }
}

pub(super) fn engine_state_label(state: EngineState) -> &'static str {
    match state {
        EngineState::Starting => "starting",
        EngineState::Running => "running",
        EngineState::Recovering => "recovering",
        EngineState::Stopped => "stopped",
        EngineState::Error => "error",
    }
}
