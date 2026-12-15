//! The Signal panel: input and output levels, clip counters and the history of
//! the processing time.

use std::sync::atomic::Ordering;

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Padding, Paragraph, Sparkline, Wrap};
use ratatui::Frame;

use crate::ui::{level_db, os_label, peak_ratio, theme, App, ASCII_BARS};

impl App {
    pub(in crate::ui) fn draw_signal(&self, frame: &mut Frame<'_>, area: Rect) {
        let telemetry = &self.engine.telemetry;
        let rate = telemetry.sample_rate.load(Ordering::Relaxed);
        let period = telemetry.period_frames.load(Ordering::Relaxed);
        let buffer = telemetry.buffer_frames.load(Ordering::Relaxed);
        let periods = telemetry.periods.load(Ordering::Relaxed);
        let input_peak = telemetry.input_peak();
        let output_peak = telemetry.output_peak();
        let input_clips = telemetry.input_clips.load(Ordering::Relaxed);
        let output_clips = telemetry.output_clips.load(Ordering::Relaxed);
        let estimated_us = telemetry.estimated_latency_us.load(Ordering::Relaxed);
        let percentiles = telemetry.percentiles();
        let dsp_load = self.dsp_load;

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme::LABEL)
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(" Signal ");
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let chunks = Layout::vertical([
            Constraint::Length(1),
            Constraint::Length(1),
            Constraint::Length(2),
            Constraint::Min(3),
        ])
        .split(inner);

        frame.render_widget(
            Paragraph::new(level_line("Input", input_peak, chunks[0].width)),
            chunks[0],
        );
        frame.render_widget(
            Paragraph::new(level_line("Output", output_peak, chunks[1].width)),
            chunks[1],
        );

        let info = Text::from(vec![
            Line::from(format!(
                "Clip {}/{}  •  OS {}  •  CAB {}",
                input_clips,
                output_clips,
                os_label(telemetry.oversample_factor()),
                if telemetry.cab_active() { "on" } else { "off" }
            )),
            Line::from(format!(
                "Lat {:.1} ms  •  P{} B{} ({} p.)",
                estimated_us as f32 / 1000.0,
                period,
                buffer,
                periods
            )),
        ]);
        frame.render_widget(Paragraph::new(info).wrap(Wrap { trim: true }), chunks[2]);

        let spark_block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme::MUTED)
            .title(format!(" DSP load — {:.1}% avg ", dsp_load));
        let sparkline = Sparkline::default()
            .data(self.dsp_history.iter().copied())
            .max(100)
            .bar_set(ASCII_BARS)
            .style(theme::LABEL);
        frame.render_widget(sparkline.block(spark_block), chunks[3]);
        if percentiles.count > 0 && chunks[3].width >= 60 {
            let label = format!(
                "p99 {:.1}%  max {:.0} µs",
                percentiles.p99_us / (period.max(1) as f32 / rate.max(1) as f32 * 1.0e6) * 100.0,
                percentiles.max_us
            );
            let label_area = Rect {
                x: chunks[3].x + 1,
                y: chunks[3].y,
                width: chunks[3].width.saturating_sub(2),
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(label)
                    .alignment(Alignment::Right)
                    .style(theme::MUTED),
                label_area,
            );
        }
    }
}

fn level_line(label: &str, peak: f32, width: u16) -> Line<'static> {
    let prefix = format!("{label:<6} {:>6} dB  ", level_db(peak));
    let bar_width = (width as usize).saturating_sub(prefix.chars().count());
    let filled = (peak_ratio(peak) * bar_width as f64).round() as usize;
    let empty = bar_width.saturating_sub(filled);
    Line::from(vec![
        Span::raw(prefix),
        Span::styled("█".repeat(filled), theme::level_style(peak)),
        Span::styled("░".repeat(empty), theme::MUTED),
    ])
}
