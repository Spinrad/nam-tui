use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, List, ListItem, ListState, Padding, Paragraph, Row, Scrollbar,
    ScrollbarOrientation, ScrollbarState, Table, TableState, Wrap,
};
use ratatui::Frame;

use crate::ui::{centered_rect, App};

impl App {
    pub(in crate::ui) fn draw_model_selector(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 90 } else { 80 };
        let popup = centered_rect(area, width, 80);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Cyan))
            .title(" Models — Enter: load  Esc: close ");
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::vertical([
            Constraint::Length(2),
            Constraint::Min(3),
            Constraint::Length(2),
        ])
        .split(inner);

        let filter_text = if self.filter.is_empty() {
            "Type to filter…".to_string()
        } else {
            self.filter.clone()
        };
        frame.render_widget(
            Paragraph::new(format!(
                "Filter: {filter_text}    ({} models)",
                self.filtered.len()
            ))
            .style(Style::new().fg(Color::Cyan)),
            chunks[0],
        );

        if self.filtered.is_empty() {
            let directories = self
                .models_dirs
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            frame.render_widget(
                Paragraph::new(format!(
                    "No .nam/.namb model found.\nDirectories: {}",
                    if directories.is_empty() {
                        "—"
                    } else {
                        directories.as_str()
                    }
                ))
                .wrap(Wrap { trim: true }),
                chunks[1],
            );
        } else {
            let visible = chunks[1].height.saturating_sub(1) as usize;
            let start = self
                .selected_model
                .saturating_sub(visible / 2)
                .min(self.filtered.len().saturating_sub(visible));
            let end = (start + visible).min(self.filtered.len());
            let rows = self.filtered[start..end]
                .iter()
                .map(|index| {
                    let entry = &self.models[*index];
                    Row::new(vec![
                        Cell::from(Span::styled(
                            entry.name.clone(),
                            Style::new().add_modifier(Modifier::BOLD),
                        )),
                        Cell::from(Span::styled(
                            entry.display_path(),
                            Style::new().fg(Color::DarkGray),
                        )),
                    ])
                })
                .collect::<Vec<_>>();
            let header = Row::new(["Model", "Path"])
                .style(Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD));
            let table = Table::new(
                rows,
                [Constraint::Percentage(38), Constraint::Percentage(62)],
            )
            .header(header)
            .column_spacing(1)
            .row_highlight_style(
                Style::new()
                    .bg(Color::DarkGray)
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD),
            )
            .highlight_symbol("> ");
            let mut state = TableState::default();
            state.select(Some(self.selected_model.saturating_sub(start)));
            frame.render_stateful_widget(table, chunks[1], &mut state);

            if self.filtered.len() > visible {
                let mut scrollbar = ScrollbarState::new(self.filtered.len())
                    .position(start)
                    .viewport_content_length(visible);
                frame.render_stateful_widget(
                    Scrollbar::new(ScrollbarOrientation::VerticalRight)
                        .thumb_symbol("#")
                        .track_symbol(Some("."))
                        .begin_symbol(None)
                        .end_symbol(None)
                        .style(Style::new().fg(Color::DarkGray)),
                    chunks[1],
                    &mut scrollbar,
                );
            }
        }

        frame.render_widget(
            Paragraph::new("↑↓ select  •  Enter load  •  Backspace clear  •  F5 rescan")
                .style(Style::new().fg(Color::DarkGray)),
            chunks[2],
        );
    }

    pub(in crate::ui) fn draw_ir_selector(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 92 } else { 78 };
        let popup = centered_rect(area, width, 75);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Cyan))
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(" Cabinet IR (.wav) ");
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::vertical([Constraint::Min(3), Constraint::Length(2)]).split(inner);

        if self.ir_files.is_empty() {
            let directories = self
                .ir_dirs
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            frame.render_widget(
                Paragraph::new(format!(
                    "No .wav file found.\n\nDirectories: {}",
                    if directories.is_empty() {
                        "—"
                    } else {
                        directories.as_str()
                    }
                ))
                .wrap(Wrap { trim: true }),
                chunks[0],
            );
        } else {
            let items = self
                .ir_files
                .iter()
                .map(|path| ListItem::new(Span::raw(path.display().to_string())))
                .collect::<Vec<_>>();
            let list = List::new(items)
                .highlight_style(
                    Style::new()
                        .bg(Color::DarkGray)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("> ");
            let mut state = ListState::default();
            state.select(Some(self.selected_ir));
            frame.render_stateful_widget(list, chunks[0], &mut state);
        }
        frame.render_widget(
            Paragraph::new("↑↓ select  Enter load  r rescan  Esc close")
                .style(Style::new().fg(Color::DarkGray)),
            chunks[1],
        );
    }

    pub(in crate::ui) fn draw_device_selector(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 92 } else { 78 };
        let popup = centered_rect(area, width, 75);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::new().fg(Color::Cyan))
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(" Duplex hw: devices ");
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = Layout::vertical([Constraint::Min(3), Constraint::Length(2)]).split(inner);

        if self.devices.is_empty() {
            frame.render_widget(
                Paragraph::new("No duplex hw: PCM found.\n\nCheck /dev/snd and ALSA permissions.")
                    .wrap(Wrap { trim: true }),
                chunks[0],
            );
        } else {
            let items = self
                .devices
                .iter()
                .map(|device| {
                    ListItem::new(Line::from(vec![
                        Span::styled(
                            device.hw_name(),
                            Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD),
                        ),
                        Span::raw("  "),
                        Span::raw(device.name.clone()),
                    ]))
                })
                .collect::<Vec<_>>();
            let list = List::new(items)
                .highlight_style(
                    Style::new()
                        .bg(Color::DarkGray)
                        .fg(Color::White)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("> ");
            let mut state = ListState::default();
            state.select(Some(self.selected_device));
            frame.render_stateful_widget(list, chunks[0], &mut state);
        }
        frame.render_widget(
            Paragraph::new("↑↓ select  Enter apply  r rescan  Esc close")
                .style(Style::new().fg(Color::DarkGray)),
            chunks[1],
        );
    }
}
