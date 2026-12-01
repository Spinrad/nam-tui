use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Wrap};
use ratatui::Frame;

use crate::ui::{App, Page};

impl App {
    pub(in crate::ui) fn draw_footer(&self, frame: &mut Frame<'_>, area: Rect, compact: bool) {
        let fatal = self.engine.fatal();
        let notice = self.engine.telemetry.notice.read();
        let alsa_message = self.engine.telemetry.alsa_message.read();
        let model_message = self.engine.telemetry.model_message.read();
        let loader_message = self.engine.telemetry.loader_message.read();
        let last_log = self.engine.last_log().unwrap_or_default();

        let status = if let Some(fatal) = &fatal {
            format!("ERROR: {fatal}")
        } else if !self.status.is_empty() {
            self.status.clone()
        } else if !last_log.is_empty() {
            last_log
        } else {
            "Ready.".to_string()
        };
        let status_style = if fatal.is_some() {
            Style::new().fg(Color::Red).add_modifier(Modifier::BOLD)
        } else {
            Style::new().add_modifier(Modifier::BOLD)
        };

        let mut lines = vec![Line::from(vec![
            Span::styled("> ", Style::new().fg(Color::Cyan)),
            Span::styled(status, status_style),
        ])];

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
        if !alsa_message.is_empty() {
            messages.push(format!("ALSA: {alsa_message}"));
        }
        if compact {
            if !messages.is_empty() {
                lines.push(Line::from(Span::styled(
                    messages.join("  |  "),
                    Style::new().fg(Color::Yellow),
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
                lines.push(Line::from(Span::styled(
                    parts.join("  |  "),
                    Style::new().fg(Color::Yellow),
                )));
            }
            if !notice.is_empty() || !alsa_message.is_empty() {
                let message = match (notice.is_empty(), alsa_message.is_empty()) {
                    (false, false) => format!("Engine: {notice}  |  ALSA: {alsa_message}"),
                    (false, true) => format!("Engine: {notice}"),
                    (true, false) => format!("ALSA: {alsa_message}"),
                    (true, true) => String::new(),
                };
                lines.push(Line::from(Span::styled(
                    message,
                    Style::new().fg(Color::Yellow),
                )));
            }
        }
        let hints = if self.page == Page::System {
            "Tab page  ↑↓/←→  a apply  b bypass  m models  r refresh  ? help  q quit"
        } else {
            "Tab page  ↑↓/←→  a apply  b bypass  m models  ? help  q quit"
        };
        lines.push(Line::from(hints));

        let border = if fatal.is_some() {
            Color::Red
        } else {
            Color::DarkGray
        };
        let paragraph = Paragraph::new(Text::from(lines))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::new().fg(border))
                    .padding(Padding::horizontal(1))
                    .title(" Status "),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, area);
    }
}
