//! The status line at the bottom: an engine error first, then the current
//! status or the last log message.

use std::sync::atomic::Ordering;

use ratatui::layout::Rect;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Wrap};
use ratatui::Frame;

use crate::audio::rate_check;
use crate::text::clean_text;
use crate::ui::{theme, widgets::wrapped_lines, App, Page};

impl App {
    pub(in crate::ui) fn draw_footer(&self, frame: &mut Frame<'_>, area: Rect, compact: bool) {
        let fatal = self.engine.fatal();
        let notice = self.engine.telemetry.notice.read();
        let alsa_message = self.engine.telemetry.alsa_message.read();
        let model_message = clean_text(&self.engine.telemetry.model_message.read(), usize::MAX);
        let loader_message = clean_text(&self.engine.telemetry.loader_message.read(), usize::MAX);
        let last_log = self.engine.last_log().unwrap_or_default();
        let rate_warning_hz = self
            .engine
            .telemetry
            .rate_warning_hz
            .load(Ordering::Relaxed);
        let rate_message = if rate_warning_hz > 0 {
            let requested = self.engine.telemetry.sample_rate.load(Ordering::Relaxed);
            rate_check::footer_message(rate_warning_hz, requested)
        } else {
            String::new()
        };

        let status = if let Some(fatal) = &fatal {
            format!("ERROR: {fatal}")
        } else if !self.status.is_empty() {
            self.status.clone()
        } else if !last_log.is_empty() {
            last_log
        } else {
            "Ready.".to_string()
        };
        let status = clean_text(&status, usize::MAX);
        let status_style = if fatal.is_some() {
            theme::ERROR
        } else {
            theme::VALUE
        };

        let status_line = Line::from(vec![
            Span::styled("> ", theme::LABEL),
            Span::styled(status, status_style),
        ]);

        let mut messages = Vec::new();
        if !model_message.is_empty() {
            messages.push(format!("Model: {model_message}"));
        }
        if !loader_message.is_empty() {
            messages.push(format!("Loader: {loader_message}"));
        }
        if !notice.is_empty() {
            messages.push(format!("Engine: {notice}"));
        }
        if !rate_message.is_empty() {
            messages.push(format!("Engine: {rate_message}"));
        }
        if !alsa_message.is_empty() {
            messages.push(format!("ALSA: {alsa_message}"));
        }
        let mut message_lines: Vec<Line<'static>> = Vec::new();
        if compact {
            if !messages.is_empty() {
                message_lines.push(Line::from(Span::styled(
                    messages.join("  |  "),
                    theme::WARNING,
                )));
            }
        } else {
            if !model_message.is_empty() || !loader_message.is_empty() {
                let mut parts = Vec::new();
                if !model_message.is_empty() {
                    parts.push(format!("Model: {model_message}"));
                }
                if !loader_message.is_empty() {
                    parts.push(format!("Loader: {loader_message}"));
                }
                message_lines.push(Line::from(Span::styled(
                    parts.join("  |  "),
                    theme::WARNING,
                )));
            }
            let mut engine_parts = Vec::new();
            if !notice.is_empty() {
                engine_parts.push(format!("Engine: {notice}"));
            }
            if !rate_message.is_empty() {
                engine_parts.push(format!("Engine: {rate_message}"));
            }
            if !alsa_message.is_empty() {
                engine_parts.push(format!("ALSA: {alsa_message}"));
            }
            if !engine_parts.is_empty() {
                message_lines.push(Line::from(Span::styled(
                    engine_parts.join("  |  "),
                    theme::WARNING,
                )));
            }
        }
        let hints = if self.page == Page::System {
            "Tab page  ↑↓  a apply  b bypass  m models  r refresh  l log  ? help  q quit"
        } else {
            "Tab page  ↑↓/←→  a apply  b bypass  m models  l log  ? help  q quit"
        };
        let hint_line = Line::from(hints);

        let inner_width = area.width.saturating_sub(4);
        let inner_height = area.height.saturating_sub(2) as usize;
        let mut lines = Vec::with_capacity(message_lines.len() + 2);
        lines.push(status_line);
        lines.extend(message_lines);
        lines.push(hint_line);
        // Status and hint alone always fit at the supported sizes, so > 2 and >= 2 are equivalent here.
        while lines.len() > 2 {
            let needed: usize = lines
                .iter()
                .map(|line| {
                    let text: String = line
                        .spans
                        .iter()
                        .map(|span| span.content.as_ref())
                        .collect();
                    wrapped_lines(&text, inner_width)
                })
                .sum();
            if needed <= inner_height {
                break;
            }
            lines.remove(1);
        }

        let border = if fatal.is_some() {
            theme::ERROR_PLAIN
        } else {
            theme::MUTED
        };
        let paragraph = Paragraph::new(Text::from(lines))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(border)
                    .padding(Padding::horizontal(1))
                    .title(" Status "),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, area);
    }
}
