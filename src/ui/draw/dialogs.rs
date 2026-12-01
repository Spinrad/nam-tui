use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Text};
use ratatui::widgets::{Block, Borders, Clear, Padding, Paragraph, Wrap};
use ratatui::Frame;

use crate::ui::{centered_rect, App};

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
                        .border_style(Style::new().fg(Color::Yellow))
                        .padding(Padding::horizontal(1))
                        .title(" Save preset "),
                ),
            popup,
        );
    }

    pub(in crate::ui) fn draw_help(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 90 } else { 70 };
        let height = if area.height < 28 { 92 } else { 80 };
        let popup = centered_rect(area, width, height);
        frame.render_widget(Clear, popup);
        let lines = vec![
            Line::from("Tab/Shift-Tab: pages; ↑↓ control; ←→ adjust (Shift = end)"),
            Line::from("b or Space: toggle bypass"),
            Line::from("Period/Periods/Buffer/Channel: arrows, then press a to apply"),
            Line::from("m: select a .nam / .namb model"),
            Line::from("Pages: Amp, DSP, Cabinet, Audio, Model, Presets, System"),
            Line::from("Presets: Enter loads, s saves the current state"),
            Line::from("r or F5: rescan model directories (System page: refresh the report)"),
            Line::from("q or Ctrl-C: quit"),
            Line::from(""),
            Line::from("Bypass: 10 ms dry/wet crossfade, click-free."),
            Line::from("Quality: off-RT reload; current model keeps playing."),
            Line::from("Audio/Cabinet: hw: PCM, RT priority, latency, buffer, .wav IR."),
            Line::from("a: apply audio settings (ALSA restarts; model and IR stay loaded)."),
            Line::from("Estimated latency excludes ADC/DAC converters."),
            Line::from("Esc or ?: close this help"),
        ];
        let paragraph = Paragraph::new(Text::from(lines))
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .border_style(Style::new().fg(Color::Cyan))
                    .title(" Help "),
            )
            .wrap(Wrap { trim: true });
        frame.render_widget(paragraph, popup);
    }
}
