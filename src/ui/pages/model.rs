//! Model page: selection, rescan and a facts summary for the current model.

use std::sync::atomic::Ordering;

use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::nam::model::{DeclaredFacts, TrainingDelay, TrainingDelayWarnings};
use crate::nam::OutputMode;
use crate::telemetry::ModelState;
use crate::text::plural;
use crate::ui::{adaptive_state_label, control_item, theme, wrap_segments, App};

use super::PageData;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    Choose,
    Rescan,
    Details,
    Convert,
}

/// The lines of the page, from top to bottom.
pub(crate) const ROWS: [Row; 4] = [Row::Choose, Row::Rescan, Row::Details, Row::Convert];

pub(crate) fn items() -> Vec<ListItem<'static>> {
    ROWS.into_iter().map(item).collect()
}

fn item(row: Row) -> ListItem<'static> {
    let (label, style) = match row {
        Row::Choose => ("Choose", theme::VALUE),
        Row::Rescan => ("Rescan", theme::MUTED),
        Row::Details => ("Details", theme::MUTED),
        Row::Convert => ("Save as .namb", theme::MUTED),
    };
    control_item(label, "Enter".to_string(), style, None)
}

/// Percentage of the active period occupied by `us_per_block`.
pub(crate) fn budget_percent(us_per_block: f32, period_frames: u32, sample_rate: u32) -> u32 {
    if period_frames == 0 || sample_rate == 0 || !us_per_block.is_finite() || us_per_block <= 0.0 {
        return 0;
    }
    let period_us = f64::from(period_frames) / f64::from(sample_rate) * 1.0e6;
    (f64::from(us_per_block) / period_us * 100.0).round() as u32
}

fn memory_text(bytes: u64) -> String {
    match bytes {
        0..1_000_000 => format!("{} kB", bytes.div_ceil(1_000)),
        _ => format!("{:.1} MB", bytes as f64 / 1.0e6),
    }
}

fn text_or_unknown(value: &str) -> String {
    if value.is_empty() {
        "unknown".to_string()
    } else {
        value.to_string()
    }
}

pub(crate) fn info(app: &App, area: Rect, data: &PageData) -> Vec<Line<'static>> {
    if app.engine.telemetry.model_state() == ModelState::None {
        return vec![Line::from("Model: none")];
    }

    let width = area.width as usize;
    let mut lines = Vec::new();

    let name = if data.model_name.is_empty() {
        if data.model_file_name.is_empty() {
            "unknown".to_string()
        } else {
            data.model_file_name.clone()
        }
    } else {
        data.model_name.clone()
    };
    let model = if data.model_author.is_empty() {
        format!("Model: {name}")
    } else {
        format!("Model: {name} — {}", data.model_author)
    };
    lines.extend(wrap_segments(&[&model], width).into_iter().map(Line::from));

    if !data.model_has_metadata || data.model_gear.is_empty() {
        lines.push(Line::from("Gear: unknown"));
    } else if data.model_kind.is_empty() {
        let gear = format!("Gear: {}", data.model_gear);
        lines.extend(wrap_segments(&[&gear], width).into_iter().map(Line::from));
    } else {
        let gear = format!("Gear: {}", data.model_gear);
        lines.extend(
            wrap_segments(&[&gear, &data.model_kind], width)
                .into_iter()
                .map(Line::from),
        );
    }

    let arch = text_or_unknown(&app.engine.telemetry.model_arch.read());
    let topology = text_or_unknown(&app.engine.telemetry.model_topology.read());
    let profile = text_or_unknown(&app.engine.telemetry.model_profile.read());
    let architecture = format!("Architecture: {arch} / {topology}, {profile}");
    let rate = if data.model_rate == 0 {
        "unknown".to_string()
    } else if data.model_rate_assumed {
        format!("{} Hz, assumed", data.model_rate)
    } else {
        format!("{} Hz", data.model_rate)
    };
    lines.extend(
        wrap_segments(&[&architecture, &rate], width)
            .into_iter()
            .map(Line::from),
    );

    let budget = budget_percent(data.cost_us_per_block, data.period_frames, data.sample_rate);
    let cost = format!("Cost: {}", data.cost_block);
    let budget_text = format!("{budget}% of a P{} block", data.period_frames);
    let bytes = app
        .engine
        .telemetry
        .model_memory_bytes
        .load(Ordering::Relaxed);
    let memory = format!("Memory: {}", memory_text(bytes));
    let mut segments = vec![cost.as_str(), budget_text.as_str()];
    if bytes != 0 {
        segments.push(&memory);
    }
    lines.extend(wrap_segments(&segments, width).into_iter().map(Line::from));

    let quality = format!(
        "Quality: effective {:.0}% / ceiling {:.0}%  •  state {}",
        f32::from_bits(
            app.engine
                .telemetry
                .effective_quality
                .load(Ordering::Relaxed)
        ) * 100.0,
        f32::from_bits(app.engine.telemetry.quality_ceiling.load(Ordering::Relaxed)) * 100.0,
        adaptive_state_label(app.engine.telemetry.adaptive_state.load(Ordering::Relaxed))
    );
    lines.extend(
        wrap_segments(&[&quality], width)
            .into_iter()
            .map(Line::from),
    );

    lines
}

fn label_span(label: &str) -> ratatui::text::Span<'static> {
    // Keep the historical 14-column value column, and widen it only when a
    // label would otherwise touch its value.
    let width = label.chars().count().max(13) + 1;
    ratatui::text::Span::styled(format!("  {label:<width$}"), theme::LABEL)
}

fn field_line(label: &str, value: Option<String>) -> Line<'static> {
    let span = match value {
        Some(value) => ratatui::text::Span::styled(value, theme::VALUE),
        None => ratatui::text::Span::styled("unknown", theme::MUTED),
    };
    Line::from(vec![label_span(label), span])
}

fn levels_line(data: &DeclaredFacts) -> Line<'static> {
    let mut spans = vec![label_span("Levels")];
    let mut side = |prefix: &'static str, value: Option<f32>, suffix: &'static str| {
        spans.push(ratatui::text::Span::styled(prefix, theme::VALUE));
        match value {
            Some(value) => spans.push(ratatui::text::Span::styled(
                format!("{value:.1} dBu"),
                theme::VALUE,
            )),
            None => spans.push(ratatui::text::Span::styled("unknown", theme::MUTED)),
        }
        if !suffix.is_empty() {
            spans.push(ratatui::text::Span::styled(suffix, theme::VALUE));
        }
    };
    side("in ", data.input_dbu, ", out ");
    side("", data.output_dbu, "");
    Line::from(spans)
}

pub(crate) fn quality_label(count: u8) -> String {
    if count == 0 {
        "fixed".to_string()
    } else {
        format!("{count} {}", plural(u32::from(count), "step", "steps"))
    }
}

pub(crate) fn training_delay_text(delay: TrainingDelay, warnings: TrainingDelayWarnings) -> String {
    let (mut text, warnable) = match delay {
        TrainingDelay::Manual(samples) => (format!("{samples} samples, set by hand"), true),
        TrainingDelay::Calibrated(samples) => (format!("{samples} samples, calibrated"), true),
        TrainingDelay::NotDetected => ("not detected".to_string(), false),
        TrainingDelay::NotDeclared => ("not declared".to_string(), false),
    };
    if warnable && (warnings.disagreement_too_high || warnings.matches_lookahead) {
        text.push_str(" (");
        if warnings.disagreement_too_high {
            text.push_str("peaks disagree");
        }
        if warnings.disagreement_too_high && warnings.matches_lookahead {
            text.push_str(", ");
        }
        if warnings.matches_lookahead {
            text.push_str("at the search limit");
        }
        text.push(')');
    }
    text
}

pub(crate) fn declared_lines(declared: &DeclaredFacts) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(ratatui::text::Span::styled(
        "Declared by the creator",
        theme::ACCENT,
    ))];
    if declared.has_metadata {
        lines.push(field_line(
            "Name",
            (!declared.name.is_empty()).then(|| declared.name.display()),
        ));
        lines.push(field_line(
            "Author",
            (!declared.author.is_empty()).then(|| declared.author.display()),
        ));
        lines.push(field_line(
            "Gear",
            (!declared.gear.is_empty()).then(|| declared.gear.display()),
        ));
        lines.push(field_line(
            "Type",
            (!declared.kind.is_empty()).then(|| declared.kind.display()),
        ));
        lines.push(field_line(
            "Date",
            (!declared.date.is_empty()).then(|| declared.date.display()),
        ));
        lines.push(levels_line(declared));
        lines.push(field_line(
            "Loudness",
            declared.loudness.map(|value| format!("{value:.1} dB")),
        ));
        lines.push(field_line(
            "Validation ESR",
            declared.training_esr.map(|value| format!("{value:.4}")),
        ));
    } else {
        lines.push(Line::from(ratatui::text::Span::styled(
            "  No metadata in this file.",
            theme::MUTED,
        )));
    }
    lines
}

fn details_lines(app: &App, data: &PageData) -> Vec<Line<'static>> {
    let mut lines = declared_lines(&data.declared);
    if data.declared.has_metadata {
        lines.push(field_line(
            "Training delay",
            Some(training_delay_text(
                data.declared.training_delay,
                data.declared.training_delay_warnings,
            )),
        ));
    }
    lines.push(Line::from(ratatui::text::Span::styled(
        "Read from the file",
        theme::ACCENT,
    )));
    lines.push(field_line(
        "File",
        (!data.model_file_name.is_empty()).then(|| data.model_file_name.clone()),
    ));
    lines.push(field_line(
        "Format",
        (!data.model_format.is_empty()).then(|| data.model_format.clone()),
    ));
    let arch = text_or_unknown(&app.engine.telemetry.model_arch.read());
    let topology = text_or_unknown(&app.engine.telemetry.model_topology.read());
    let profile = text_or_unknown(&app.engine.telemetry.model_profile.read());
    lines.push(field_line(
        "Architecture",
        Some(format!("{arch} / {topology}, {profile}")),
    ));
    if data.model_rate_assumed && data.model_rate > 0 {
        lines.push(Line::from(vec![
            label_span("Rate"),
            ratatui::text::Span::styled(
                format!("{} Hz, assumed: the file does not say", data.model_rate),
                theme::WARNING,
            ),
        ]));
    } else {
        lines.push(field_line(
            "Rate",
            (data.model_rate > 0).then(|| format!("{} Hz", data.model_rate)),
        ));
    }
    lines.push(field_line(
        "Quality",
        Some(quality_label(data.model_quality_count)),
    ));

    lines.push(Line::from(ratatui::text::Span::styled(
        "Measured at load",
        theme::ACCENT,
    )));
    lines.push(field_line("Cost", Some(data.cost_block.clone())));
    let budget = budget_percent(data.cost_us_per_block, data.period_frames, data.sample_rate);
    lines.push(field_line(
        "Budget",
        Some(format!("{budget}% of a P{} block", data.period_frames)),
    ));
    let measured = &app.engine.telemetry.model_measured_loudness;
    let measured = f32::from_bits(measured.load(Ordering::Relaxed));
    if measured.is_finite() {
        lines.push(field_line("Loudness", Some(format!("{measured:.1} dB"))));
    }

    lines.push(Line::from(ratatui::text::Span::styled(
        "Applied",
        theme::ACCENT,
    )));
    let calibration = calibration_text(
        data.model_input_mult_adj,
        data.model_calibrate_input,
        data.model_output_mult_adj,
        data.model_output_mode,
    );
    lines.push(field_line("Calibration", Some(calibration)));
    lines
}

fn decibels(multiplier: f32) -> Option<f32> {
    (multiplier.is_finite() && multiplier > 0.0).then(|| 20.0 * multiplier.log10())
}

/// Text of the two model calibration gains, shared by the Model page and the
/// offline render summary.
pub(crate) fn calibration_text(
    input_mult_adj: f32,
    calibrate_input: bool,
    output_mult_adj: f32,
    output_mode: OutputMode,
) -> String {
    fn gain(multiplier: f32, applied: bool) -> String {
        if !applied {
            return "off".to_string();
        }
        match decibels(multiplier) {
            Some(db) => format!("{db:+.1} dB"),
            None => "unknown".to_string(),
        }
    }
    let mode = match output_mode {
        OutputMode::Calibrated => " (calibrated)",
        OutputMode::Measured => " (measured)",
        OutputMode::Raw | OutputMode::Normalized => "",
    };
    format!(
        "input {}, output {}{mode}",
        gain(input_mult_adj, calibrate_input),
        gain(output_mult_adj, output_mode != OutputMode::Raw)
    )
}

pub(crate) fn draw_details(frame: &mut ratatui::Frame<'_>, area: Rect, app: &mut App) {
    let data = PageData::new(app);
    let lines = details_lines(app, &data);
    let content_height = area.height.saturating_sub(1) as usize;
    let max_scroll = lines.len().saturating_sub(content_height);
    app.details_max_scroll = max_scroll;
    // `>` and `>=` do the same here: when both sides are equal, the assignment
    // changes nothing.
    if app.details_scroll > max_scroll {
        app.details_scroll = max_scroll;
    }
    let scroll = app.details_scroll as u16;
    let content = Rect {
        height: area.height.saturating_sub(1),
        ..area
    };
    frame.render_widget(
        ratatui::widgets::Paragraph::new(ratatui::text::Text::from(lines)).scroll((scroll, 0)),
        content,
    );
    let hint = Rect {
        y: area.bottom().saturating_sub(1),
        height: 1,
        ..area
    };
    frame.render_widget(
        ratatui::widgets::Paragraph::new("↑↓ scroll  •  Esc close").style(theme::MUTED),
        hint,
    );
}

#[cfg(test)]
mod tests {
    use super::{budget_percent, calibration_text, decibels, quality_label, training_delay_text};
    use crate::nam::model::{TrainingDelay, TrainingDelayWarnings};
    use crate::nam::OutputMode;

    #[test]
    fn budget_is_a_share_of_the_period() {
        assert_eq!(budget_percent(2500.0, 480, 48_000), 25);
        assert_eq!(budget_percent(0.0, 128, 48_000), 0);
        assert_eq!(budget_percent(2666.7, 128, 48_000), 100);
        assert_eq!(budget_percent(2500.0, 0, 48_000), 0);
        assert_eq!(budget_percent(2500.0, 480, 0), 0);
    }

    #[test]
    fn quality_count_is_shown_as_steps() {
        assert_eq!(quality_label(0), "fixed");
        assert_eq!(quality_label(1), "1 step");
        assert_eq!(quality_label(3), "3 steps");
    }

    fn warnings(disagreement_too_high: bool, matches_lookahead: bool) -> TrainingDelayWarnings {
        TrainingDelayWarnings {
            disagreement_too_high,
            matches_lookahead,
        }
    }

    #[test]
    fn calibrated_delay_keeps_its_sign_and_says_calibrated() {
        assert_eq!(
            training_delay_text(
                TrainingDelay::Calibrated(-17),
                TrainingDelayWarnings::default()
            ),
            "-17 samples, calibrated"
        );
        assert_eq!(
            training_delay_text(
                TrainingDelay::Calibrated(5),
                TrainingDelayWarnings::default()
            ),
            "5 samples, calibrated"
        );
    }

    #[test]
    fn manual_delay_says_set_by_hand() {
        assert_eq!(
            training_delay_text(TrainingDelay::Manual(12), TrainingDelayWarnings::default()),
            "12 samples, set by hand"
        );
    }

    #[test]
    fn undeclared_and_undetected_delays_say_so() {
        assert_eq!(
            training_delay_text(TrainingDelay::NotDetected, TrainingDelayWarnings::default()),
            "not detected"
        );
        assert_eq!(
            training_delay_text(TrainingDelay::NotDeclared, TrainingDelayWarnings::default()),
            "not declared"
        );
    }

    #[test]
    fn both_warnings_follow_the_delay_in_a_fixed_order() {
        assert_eq!(
            training_delay_text(TrainingDelay::Calibrated(5), warnings(true, true)),
            "5 samples, calibrated (peaks disagree, at the search limit)"
        );
        assert_eq!(
            training_delay_text(TrainingDelay::Manual(-3), warnings(true, true)),
            "-3 samples, set by hand (peaks disagree, at the search limit)"
        );
    }

    #[test]
    fn each_warning_is_shown_on_its_own() {
        assert_eq!(
            training_delay_text(TrainingDelay::Calibrated(5), warnings(true, false)),
            "5 samples, calibrated (peaks disagree)"
        );
        assert_eq!(
            training_delay_text(TrainingDelay::Calibrated(5), warnings(false, true)),
            "5 samples, calibrated (at the search limit)"
        );
    }

    #[test]
    fn warnings_are_hidden_when_no_delay_is_declared() {
        assert_eq!(
            training_delay_text(TrainingDelay::NotDetected, warnings(true, true)),
            "not detected"
        );
        assert_eq!(
            training_delay_text(TrainingDelay::NotDeclared, warnings(true, true)),
            "not declared"
        );
    }

    #[test]
    fn budget_guard_covers_each_operand_alone() {
        // period_frames == 0 alone would build a zero-length period.
        assert_eq!(budget_percent(2500.0, 0, 48_000), 0);
        // A zero rate alone is invisible: the ratio is 0 and the cast saturates
        // to 0, so the `||` -> `&&` mutant on this operand is equivalent.
        assert_eq!(budget_percent(2500.0, 480, 0), 0);
        // A non-finite cost alone must not reach the cast: +inf saturates to
        // u32::MAX instead of 0.
        assert_eq!(budget_percent(f32::INFINITY, 480, 48_000), 0);
        assert_eq!(budget_percent(f32::NAN, 480, 48_000), 0);
        // Non-positive costs alone are invisible after the saturating cast.
        assert_eq!(budget_percent(0.0, 480, 48_000), 0);
        assert_eq!(budget_percent(-1.0, 480, 48_000), 0);
        assert_eq!(budget_percent(2500.0, 480, 48_000), 25);
    }

    #[test]
    fn decibels_rejects_zero_negative_and_non_finite_multipliers() {
        // NaN is rejected by both operands; -1.0 separates `&&` from `||`.
        assert_eq!(decibels(f32::NAN), None);
        assert_eq!(decibels(-1.0), None);
        assert_eq!(decibels(f32::INFINITY), None);
        assert_eq!(decibels(0.0), None);
        assert_eq!(decibels(1.0), Some(0.0));
        assert!(decibels(f32::MIN_POSITIVE).is_some());
    }

    #[test]
    fn calibration_text_reports_each_gain_or_off() {
        const INPUT_ADJ: f32 = f32::from_bits(0x3f80_000c);
        const OUTPUT_ADJ: f32 = f32::from_bits(0x3f87_95a1);
        for (calibrate_input, output_mode, expected) in [
            (
                true,
                OutputMode::Normalized,
                "input +0.0 dB, output +0.5 dB",
            ),
            (true, OutputMode::Raw, "input +0.0 dB, output off"),
            (false, OutputMode::Normalized, "input off, output +0.5 dB"),
            (false, OutputMode::Raw, "input off, output off"),
            (
                true,
                OutputMode::Calibrated,
                "input +0.0 dB, output +0.5 dB (calibrated)",
            ),
            (
                false,
                OutputMode::Measured,
                "input off, output +0.5 dB (measured)",
            ),
        ] {
            assert_eq!(
                calibration_text(INPUT_ADJ, calibrate_input, OUTPUT_ADJ, output_mode),
                expected
            );
        }
        assert_eq!(
            calibration_text(1.0, true, 1.0, OutputMode::Normalized),
            "input +0.0 dB, output +0.0 dB"
        );
    }
}
