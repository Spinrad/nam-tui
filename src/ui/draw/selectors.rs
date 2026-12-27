//! The model, IR and sound-card selectors, drawn as windows over the page.

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{
    Block, Borders, Cell, Clear, List, ListItem, ListState, Padding, Paragraph, Row, Scrollbar,
    ScrollbarOrientation, ScrollbarState, Table, TableState, Wrap,
};
use ratatui::Frame;

use crate::models::MAX_SCAN_ENTRIES;
use crate::text::{clean_text, plural};
use crate::ui::file_browser::{BrowserEntry, BrowserEntryKind, BrowserKind};
use crate::ui::model_preview::{self, PreviewResult};
use crate::ui::pages::model::declared_lines;
use crate::ui::{centered_rect, theme, App};

fn model_count_label(count: usize) -> String {
    format!("({} {})", count, plural(count as u32, "model", "models"))
}

fn preview_lines(result: &PreviewResult) -> Vec<Line<'static>> {
    match result {
        PreviewResult::Declared(declared) => declared_lines(declared.as_ref()),
        PreviewResult::TooLarge => vec![Line::from(Span::styled(
            "Too large to preview.",
            theme::MUTED,
        ))],
        PreviewResult::Error => vec![Line::from(Span::styled(
            "Cannot read this file.",
            theme::MUTED,
        ))],
    }
}

impl App {
    pub(in crate::ui) fn draw_model_selector(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 90 } else { 80 };
        let popup = centered_rect(area, width, 80);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme::LABEL)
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
                "Filter: {filter_text}    {}",
                model_count_label(self.filtered.len())
            ))
            .style(theme::LABEL),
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
            self.refresh_model_preview();
            let preview = self
                .preview_path()
                .and_then(|path| self.preview_entry(path))
                .map(|entry| preview_lines(&entry.result));
            let preview_height = preview.as_ref().map_or(0, |lines| lines.len() as u16);
            let preview_table_height =
                model_preview::table_height_with_preview(chunks[1].height, preview_height);
            let (table_area, preview_area) = match preview_table_height {
                Some(height) => {
                    let table_area = Rect {
                        height,
                        ..chunks[1]
                    };
                    let preview_area = Rect {
                        y: table_area.bottom().saturating_add(1),
                        // The paragraph has exactly `preview_height` lines and
                        // no area style, so keeping the taller `chunks[1]`
                        // height draws the same cells for every terminal size.
                        height: preview_height,
                        ..chunks[1]
                    };
                    (table_area, Some(preview_area))
                }
                None => (
                    Rect {
                        height: model_preview::table_height_without_preview(chunks[1].height),
                        ..chunks[1]
                    },
                    None,
                ),
            };
            let visible = table_area.height.saturating_sub(1) as usize;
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
                            clean_text(&entry.name, usize::MAX),
                            theme::VALUE,
                        )),
                        Cell::from(Span::styled(
                            clean_text(&entry.display_path(), usize::MAX),
                            theme::MUTED,
                        )),
                    ])
                })
                .collect::<Vec<_>>();
            let header = Row::new(["Model", "Path"]).style(theme::ACCENT);
            let table = Table::new(
                rows,
                [Constraint::Percentage(38), Constraint::Percentage(62)],
            )
            .header(header)
            .column_spacing(1)
            .row_highlight_style(theme::selection(self.no_color))
            .highlight_symbol("> ");
            let mut state = TableState::default();
            state.select(Some(self.selected_model.saturating_sub(start)));
            frame.render_stateful_widget(table, table_area, &mut state);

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
                        .style(theme::MUTED),
                    table_area,
                    &mut scrollbar,
                );
            }

            if let (Some(preview_area), Some(lines)) = (preview_area, preview) {
                frame.render_widget(Paragraph::new(Text::from(lines)), preview_area);
            }
        }

        frame.render_widget(
            Paragraph::new(
                "↑↓ select  •  Enter load  •  Ctrl-U clear  •  F5 rescan  •  Ctrl-O browse",
            )
            .style(theme::MUTED)
            .wrap(Wrap { trim: true }),
            chunks[2],
        );
    }

    pub(in crate::ui) fn draw_ir_selector(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 92 } else { 78 };
        let popup = centered_rect(area, width, 75);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme::LABEL)
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(" Cabinet IR (.wav, .nam) ");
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
                    "No .wav or .nam file found.\n\nDirectories: {}",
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
                .map(|path| {
                    ListItem::new(Span::raw(clean_text(
                        &path.display().to_string(),
                        usize::MAX,
                    )))
                })
                .collect::<Vec<_>>();
            let list = List::new(items)
                .highlight_style(theme::selection(self.no_color))
                .highlight_symbol("> ");
            let mut state = ListState::default();
            state.select(Some(self.selected_ir));
            frame.render_stateful_widget(list, chunks[0], &mut state);
        }
        frame.render_widget(
            Paragraph::new("↑↓ select  Enter load  r rescan  Ctrl-O browse  Esc close")
                .style(theme::MUTED)
                .wrap(Wrap { trim: true }),
            chunks[1],
        );
    }

    pub(in crate::ui) fn draw_device_selector(&self, frame: &mut Frame<'_>, area: Rect) {
        let width = if area.width < 100 { 92 } else { 78 };
        let popup = centered_rect(area, width, 75);
        frame.render_widget(Clear, popup);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme::LABEL)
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
                        Span::styled(device.canonical_name(), theme::ACCENT),
                        Span::raw("  "),
                        Span::raw(device.name.clone()),
                    ]))
                })
                .collect::<Vec<_>>();
            let list = List::new(items)
                .highlight_style(theme::selection(self.no_color))
                .highlight_symbol("> ");
            let mut state = ListState::default();
            state.select(Some(self.selected_device));
            frame.render_stateful_widget(list, chunks[0], &mut state);
        }
        frame.render_widget(
            Paragraph::new("↑↓ select  Enter choose  r rescan  Esc close")
                .style(theme::MUTED)
                .wrap(Wrap { trim: true }),
            chunks[1],
        );
    }

    pub(in crate::ui) fn draw_file_browser(&self, frame: &mut Frame<'_>, area: Rect) {
        let Some(browser) = &self.file_browser else {
            return;
        };
        let width = if area.width < 100 { 92 } else { 78 };
        let popup = centered_rect(area, width, 75);
        frame.render_widget(Clear, popup);
        let title = match browser.kind {
            BrowserKind::Model => " Open a model (.nam, .namb) ",
            BrowserKind::Ir => " Open an IR (.wav, .nam) ",
        };
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(theme::LABEL)
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(title);
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let chunks = if browser.truncated {
            Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(3),
                Constraint::Length(1),
                Constraint::Length(2),
            ])
            .split(inner)
        } else {
            Layout::vertical([
                Constraint::Length(1),
                Constraint::Min(3),
                Constraint::Length(2),
            ])
            .split(inner)
        };
        let (notice_area, footer_area) = if browser.truncated {
            (Some(chunks[2]), chunks[3])
        } else {
            (None, chunks[2])
        };

        let path_text = clean_text(&browser.dir.display().to_string(), usize::MAX);
        frame.render_widget(
            Paragraph::new(left_cut(&path_text, chunks[0].width as usize)),
            chunks[0],
        );

        if browser
            .entries
            .iter()
            .all(|entry| entry.kind == BrowserEntryKind::Parent)
        {
            let message = match browser.kind {
                BrowserKind::Model => "No folder or .nam/.namb file here.",
                BrowserKind::Ir => "No folder or .wav/.nam file here.",
            };
            frame.render_widget(Paragraph::new(message), chunks[1]);
        } else {
            let items = browser
                .entries
                .iter()
                .map(|entry| ListItem::new(Span::raw(browser_entry_text(entry))))
                .collect::<Vec<_>>();
            let list = List::new(items)
                .highlight_style(theme::selection(self.no_color))
                .highlight_symbol("> ");
            let mut state = ListState::default();
            state.select(Some(browser.selected));
            frame.render_stateful_widget(list, chunks[1], &mut state);
        }

        if let Some(notice_area) = notice_area {
            frame.render_widget(
                Paragraph::new(format!(
                    "Only the first {MAX_SCAN_ENTRIES} entries are listed."
                ))
                .style(theme::MUTED),
                notice_area,
            );
        }
        frame.render_widget(
            Paragraph::new("↑↓ select  Enter open  Backspace up  . hidden  Esc back")
                .style(theme::MUTED)
                .wrap(Wrap { trim: true }),
            footer_area,
        );
    }
}

fn browser_entry_text(entry: &BrowserEntry) -> String {
    match entry.kind {
        BrowserEntryKind::Parent => "../".to_string(),
        BrowserEntryKind::Directory => format!("{}/", browser_entry_name(entry)),
        BrowserEntryKind::File => browser_entry_name(entry),
    }
}

fn browser_entry_name(entry: &BrowserEntry) -> String {
    let raw = entry
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| entry.path.display().to_string());
    clean_text(&raw, usize::MAX)
}

fn left_cut(text: &str, width: usize) -> String {
    let count = text.chars().count();
    if count <= width {
        return text.to_string();
    }
    if width == 0 {
        return String::new();
    }
    let mut shortened = String::from('…');
    shortened.extend(text.chars().skip(count - (width - 1)));
    shortened
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_count_uses_a_plural() {
        assert_eq!(model_count_label(1), "(1 model)");
        assert_eq!(model_count_label(3), "(3 models)");
    }

    #[test]
    fn a_long_path_is_cut_from_the_left_with_an_ellipsis() {
        assert_eq!(left_cut("abcd", 4), "abcd");
        assert_eq!(left_cut("abcdef", 4), "…def");
        assert_eq!(left_cut("abcdef", 1), "…");
        assert_eq!(left_cut("abcdef", 0), "");
        assert_eq!(left_cut("ééé", 2), "…é");
    }
}
