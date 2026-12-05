//! Named styles for the interface.
//!
//! Every colour and modifier used by `src/ui` lives here.  The style snapshot
//! table in `tests.rs` keys on the concrete (fg, bg, modifier) triples these
//! constants produce.

use ratatui::style::{Color, Modifier, Style};

use crate::telemetry::{EngineState, ModelState};

/// Default text.
pub(super) const TEXT: Style = Style::new();
/// Field labels, section titles, dialog borders.
pub(super) const LABEL: Style = Style::new().fg(Color::Cyan);
/// Control values and emphasized text.
pub(super) const VALUE: Style = Style::new().add_modifier(Modifier::BOLD);
/// Secondary text: hints, paths, inactive tabs.
pub(super) const MUTED: Style = Style::new().fg(Color::DarkGray);
/// Disabled or off value.
pub(super) const OFF: Style = Style::new()
    .fg(Color::DarkGray)
    .add_modifier(Modifier::BOLD);
/// Enabled or on value.
pub(super) const ON: Style = Style::new().fg(Color::Green).add_modifier(Modifier::BOLD);
/// Success without emphasis (levels, Ok checks, bars).
pub(super) const SUCCESS: Style = Style::new().fg(Color::Green);
/// Warning without emphasis (notices, Warn checks).
pub(super) const WARNING: Style = Style::new().fg(Color::Yellow);
/// Warning with emphasis (hardening on, non-default DSP modes).
pub(super) const WARNING_STRONG: Style =
    Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD);
/// Fatal or error with emphasis.
pub(super) const ERROR: Style = Style::new().fg(Color::Red).add_modifier(Modifier::BOLD);
/// Error border or level without emphasis.
pub(super) const ERROR_PLAIN: Style = Style::new().fg(Color::Red);
/// Accent (selector headers, focused labels).
pub(super) const ACCENT: Style = Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD);
/// Active tab.
pub(super) const ACTIVE_TAB: Style = Style::new()
    .fg(Color::Cyan)
    .add_modifier(Modifier::BOLD)
    .add_modifier(Modifier::UNDERLINED);
/// Selected row of a list or table.
pub(super) const SELECTED: Style = Style::new()
    .bg(Color::DarkGray)
    .fg(Color::White)
    .add_modifier(Modifier::BOLD);
/// Modifier-only highlight (System list selection).
pub(super) const FOCUS: Style = Style::new()
    .add_modifier(Modifier::BOLD)
    .add_modifier(Modifier::UNDERLINED);
/// Page or System frame.
pub(super) const FRAME: Style = Style::new().fg(Color::Blue);

// Level colours, used by the header bars and the Signal gauges.
const LEVEL_RED: Color = Color::Red;
const LEVEL_YELLOW: Color = Color::Yellow;
const LEVEL_GREEN: Color = Color::Green;
const LEVEL_OFF: Color = Color::DarkGray;

/// Colour of a level bar or gauge.
pub(super) fn level_color(peak: f32) -> Color {
    if peak >= 1.0 {
        LEVEL_RED
    } else if peak >= 0.5 {
        LEVEL_YELLOW
    } else if peak > 1.0e-5 {
        LEVEL_GREEN
    } else {
        LEVEL_OFF
    }
}

/// Style of a level bar or gauge.
pub(super) fn level_style(peak: f32) -> Style {
    Style::new().fg(level_color(peak))
}

// Model state colours.
const MODEL_ACTIVE: Color = Color::Green;
const MODEL_LOADING: Color = Color::Yellow;
const MODEL_FAILED: Color = Color::Red;
const MODEL_NONE: Color = Color::DarkGray;

/// Colour of the model state label.
pub(super) fn model_color(state: ModelState) -> Color {
    match state {
        ModelState::Active => MODEL_ACTIVE,
        ModelState::Loading => MODEL_LOADING,
        ModelState::Failed => MODEL_FAILED,
        ModelState::None => MODEL_NONE,
    }
}

/// Style of the model state label.
pub(super) fn model_style(state: ModelState) -> Style {
    Style::new().fg(model_color(state))
}

/// Header border for an engine state.
pub(super) fn engine_border_style(state: EngineState) -> Style {
    match state {
        EngineState::Error => ERROR_PLAIN,
        EngineState::Starting | EngineState::Recovering => WARNING,
        _ => LABEL,
    }
}

/// Whether `NO_COLOR` asks for colour-free output (present and non-empty).
pub(super) fn no_color(value: Option<&str>) -> bool {
    value.is_some_and(|value| !value.is_empty())
}

/// Selected row of a list or table.
pub(super) fn selection(no_color: bool) -> Style {
    if no_color {
        Style::new()
            .add_modifier(Modifier::REVERSED)
            .add_modifier(Modifier::BOLD)
    } else {
        SELECTED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_color_switches_at_the_low_threshold() {
        assert_eq!(level_color(1.0e-5), LEVEL_OFF);
        assert_eq!(
            level_color(f32::from_bits(1.0e-5_f32.to_bits() + 1)),
            LEVEL_GREEN
        );
        assert_eq!(level_color(0.5), LEVEL_YELLOW);
        assert_eq!(level_color(1.0), LEVEL_RED);
    }

    #[test]
    fn engine_border_style_matches_each_state() {
        assert_eq!(engine_border_style(EngineState::Error), ERROR_PLAIN);
        assert_eq!(engine_border_style(EngineState::Starting), WARNING);
        assert_eq!(engine_border_style(EngineState::Recovering), WARNING);
        assert_eq!(engine_border_style(EngineState::Running), LABEL);
        assert_eq!(engine_border_style(EngineState::Stopped), LABEL);
    }
}
