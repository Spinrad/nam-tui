use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph, Wrap};
use ratatui::Frame;

use crate::shared::lock;
use crate::ui::widgets::wrapped_lines;
use crate::ui::{centered_rect, theme, App};

fn help_lines() -> Vec<Line<'static>> {
    vec![
        Line::from("Tab/Shift-Tab: pages; ↑↓ control; ←→ adjust (Shift: finer)"),
        Line::from("b or Space: toggle bypass"),
        Line::from("Period/Periods/Buffer/Channel: arrows, then press a to apply"),
        Line::from("m: select a .nam / .namb model"),
        Line::from("Pages: Amp, DSP, Cabinet, Audio, Model, Presets, System"),
        Line::from("Presets: Enter loads, s saves the current state"),
        Line::from("r/F5: rescan models; on the System page, r refreshes the report"),
        Line::from("q or Ctrl-C: quit; l: read the log"),
        Line::from(""),
        Line::from("Bypass: 10 ms dry/wet crossfade, click-free."),
        Line::from("Quality: off-RT reload; current model keeps playing."),
        Line::from("Audio/Cabinet: hw: PCM, RT priority, latency, buffer, .wav IR."),
        Line::from("a: apply audio settings (ALSA restarts; model and IR stay loaded)."),
        Line::from("Estimated latency excludes ADC/DAC converters."),
        Line::from("Esc, ?, q or Enter: close this help"),
        Line::from(""),
        Line::from("Xruns 0/0        capture / playback xruns"),
        Line::from("Clip 0/0         input / output clips"),
        Line::from("Loads 4/0        model loads started / failed"),
        Line::from("Audio alloc 0/0  audio thread allocations / frees (should be 0)"),
    ]
}

impl App {
    pub(in crate::ui) fn draw_preset_name(&self, frame: &mut Frame<'_>, area: Rect) {
        let popup = centered_rect(area, 60, 30);
        frame.render_widget(Clear, popup);
        let lines = vec![
            Line::from("Preset name:"),
            Line::from(format!("{}_", self.preset_input)),
            Line::from(""),
            Line::from("Enter: save  •  Esc: cancel"),
            Line::from("Letters, digits, space, '-', '_' and '.'"),
        ];
        frame.render_widget(
            Paragraph::new(Text::from(lines))
                .wrap(Wrap { trim: true })
                .block(
                    Block::default()
                        .borders(Borders::ALL)
                        .border_style(theme::WARNING)
                        .padding(Padding::horizontal(1))
                        .title(" Save preset "),
                ),
            popup,
        );
    }

    pub(in crate::ui) fn draw_log(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 90 } else { 70 };
        let height = if area.height < 28 { 86 } else { 70 };
        let popup = centered_rect(area, width, height);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme::LABEL)
            .title(" Log ");
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(inner);
        let messages = lock(&self.engine.logs).messages();
        let content_width = chunks[0].width;
        let total_lines = if messages.is_empty() {
            1
        } else {
            messages
                .iter()
                .map(|message| wrapped_lines(message, content_width))
                .sum()
        };
        let visible_lines = chunks[0].height as usize;
        self.log_page_height = visible_lines.max(1);
        let max_scroll = total_lines.saturating_sub(visible_lines);
        // At equality both branches assign the same max_scroll, so > and >= are equivalent here.
        if self.log_scroll > max_scroll {
            self.log_scroll = max_scroll;
        }
        let text = if messages.is_empty() {
            Text::from(Line::from("No messages yet."))
        } else {
            Text::from(
                messages
                    .into_iter()
                    .map(Line::from)
                    .collect::<Vec<Line<'static>>>(),
            )
        };
        let scroll = u16::try_from(self.log_scroll).unwrap_or(u16::MAX);
        frame.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: true })
                .scroll((scroll, 0)),
            chunks[0],
        );
        frame.render_widget(
            Paragraph::new("↑↓ scroll  •  Esc close").style(theme::MUTED),
            chunks[1],
        );
    }

    pub(in crate::ui) fn draw_help(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 90 } else { 70 };
        let height = if area.height < 28 { 92 } else { 80 };
        let popup = centered_rect(area, width, height);
        frame.render_widget(Clear, popup);
        let paragraph = Paragraph::new(Text::from(help_lines()))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(theme::LABEL)
                    .title(" Help "),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::layout::Rect;

    fn line_text(line: &Line<'_>) -> String {
        line.spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect()
    }

    #[test]
    fn help_lines_match_the_keys() {
        let lines: Vec<String> = help_lines().iter().map(line_text).collect();
        assert!(lines
            .contains(&"Tab/Shift-Tab: pages; ↑↓ control; ←→ adjust (Shift: finer)".to_string()));
        assert!(lines.contains(
            &"r/F5: rescan models; on the System page, r refreshes the report".to_string()
        ));
        assert!(lines.contains(&"Esc, ?, q or Enter: close this help".to_string()));
        assert!(lines.contains(&"q or Ctrl-C: quit; l: read the log".to_string()));
    }

    #[test]
    fn help_lines_fit_the_80x24_box() {
        let width = centered_rect(Rect::new(0, 0, 80, 24), 90, 92)
            .width
            .saturating_sub(2);
        for line in help_lines() {
            assert!(
                line.width() <= width as usize,
                "{} > {width}: {}",
                line.width(),
                line_text(&line)
            );
        }
    }
}
