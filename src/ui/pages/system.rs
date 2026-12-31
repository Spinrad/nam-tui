//! System page: synchronous collection and rendering for the UI thread.
//!
//! `collect` reads system files and the published engine state; `draw` only
//! renders a report.

use std::sync::atomic::Ordering;

use ratatui::layout::{Alignment, Constraint, Layout, Rect};
#[cfg(test)]
use ratatui::style::Color;
use ratatui::style::Style;
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Padding, Paragraph, Wrap};
use ratatui::Frame;

use crate::shared::{lock, EngineShared};
use crate::system::collect::{CollectContext, Collector};
use crate::system::rules;
use crate::system::strings;
use crate::system::{Permission, Scope, Status, SystemCheck, SystemReport};
use crate::telemetry::EngineState;
use crate::text::plural;
use crate::ui::theme;
use crate::ui::widgets::wrapped_lines;

const MAX_DETAIL_HEIGHT: u16 = 6;

/// Every check shown by the TUI, grouped by section like the report.
/// Shows every check the TUI renders, including TuiOnly and the ids hidden from --check.
pub(crate) fn visible_checks(report: &SystemReport) -> Vec<&SystemCheck> {
    let mut checks = Vec::new();
    for &section in rules::SECTION_IDS {
        checks.extend(
            report
                .checks
                .iter()
                .filter(|check| check.section == section),
        );
    }
    checks
}

pub(crate) fn selectable_count(report: Option<&SystemReport>) -> usize {
    report.map_or(0, |report| visible_checks(report).len())
}

/// Moves the row selection, clamped at both ends.  Section headers are not
/// rows: the index always addresses a check.
pub(crate) fn move_selection(
    report: Option<&SystemReport>,
    selected: usize,
    delta: isize,
) -> usize {
    let count = selectable_count(report);
    if count == 0 {
        return 0;
    }
    let selected = selected.min(count - 1);
    if delta < 0 {
        selected.saturating_sub(delta.unsigned_abs())
    } else {
        selected.saturating_add(delta as usize).min(count - 1)
    }
}

fn status_style(status: Status) -> Style {
    match status {
        Status::Ok => theme::SUCCESS,
        Status::Info => theme::TEXT,
        Status::Hint => theme::LABEL,
        Status::Warn => theme::WARNING,
        Status::Fail => theme::ERROR_PLAIN,
        Status::Unknown => theme::MUTED,
    }
}

fn status_label(status: Status) -> &'static str {
    strings::text("status", status.as_str()).unwrap_or(status.as_str())
}

fn row_line(check: &SystemCheck) -> Line<'static> {
    let label = strings::text("label", check.id).unwrap_or(check.id);
    Line::from(vec![
        Span::styled(
            format!("{:<8}", status_label(check.status)),
            status_style(check.status),
        ),
        Span::raw(format!("{label}: {}", check.value)),
    ])
}

fn section_line(section: &'static str) -> Line<'static> {
    Line::from(Span::styled(
        strings::text("section", section)
            .unwrap_or(section)
            .to_string(),
        theme::VALUE,
    ))
}

fn detail_texts(check: &SystemCheck) -> Vec<String> {
    let label = strings::text("label", check.id).unwrap_or(check.id);
    let mut texts = vec![format!("{label}: {}", check.value)];
    if let Some(id) = check.recommendation_id {
        texts.push(
            strings::text("recommendation", id)
                .unwrap_or(id)
                .to_string(),
        );
    } else if check.status == Status::Unknown {
        let note = match check.permission {
            Permission::RootOnly => strings::text("note", "unknown.root"),
            Permission::User => strings::text("note", "unknown.absent"),
            Permission::Unknown => None,
        };
        if let Some(note) = note {
            texts.push(note.to_string());
        }
    }
    texts.push(format!("Source: {}", check.source));
    texts
}

fn summary(problems: u32, warnings: u32, tips: u32, unknown: u32) -> String {
    let mut parts = Vec::new();
    if problems > 0 {
        parts.push(format!(
            "{problems} {}",
            plural(problems, "problem", "problems")
        ));
    }
    if warnings > 0 {
        parts.push(format!(
            "{warnings} {}",
            plural(warnings, "warning", "warnings")
        ));
    }
    if tips > 0 {
        parts.push(format!("{tips} {}", plural(tips, "tip", "tips")));
    }
    if parts.is_empty() {
        if unknown > 0 {
            format!(
                "No problems found; {unknown} {} could not be read.",
                plural(unknown, "check", "checks")
            )
        } else {
            "All checks passed.".to_string()
        }
    } else {
        format!("{}.", parts.join(", "))
    }
}

fn summary_counts(checks: &[&SystemCheck]) -> (u32, u32, u32, u32) {
    let mut problems = 0;
    let mut warnings = 0;
    let mut tips = 0;
    let mut unknown = 0;
    for check in checks {
        match check.status {
            Status::Fail => problems += 1,
            Status::Warn => warnings += 1,
            Status::Hint => tips += 1,
            Status::Unknown => unknown += 1,
            _ => {}
        }
    }
    (problems, warnings, tips, unknown)
}

fn engine_running(engine: &EngineShared) -> bool {
    matches!(
        engine.telemetry.engine_state(),
        EngineState::Running | EngineState::Recovering
    )
}

fn not_running(
    id: &'static str,
    section: &'static str,
    scope: Scope,
    source: &'static str,
) -> SystemCheck {
    SystemCheck::new(
        id,
        section,
        Status::Unknown,
        "audio engine not running",
        source,
        Permission::Unknown,
        scope,
    )
}

fn not_pinned_off() -> SystemCheck {
    SystemCheck::new(
        "rt.core",
        "rt",
        Status::Info,
        "not pinned (hardening off)",
        "NeuralAmpModeler-rs",
        Permission::User,
        Scope::Both,
    )
}

/// TuiOnly checks filled from the state published by the audio engine.
pub(crate) fn engine_checks(engine: &EngineShared, no_rt: bool) -> Vec<SystemCheck> {
    let telemetry = &engine.telemetry;
    if !engine_running(engine) {
        let (mlockall, scheduler) = if no_rt {
            (rules::rt_mlockall_off(), rules::rt_scheduler_off())
        } else {
            (
                not_running("rt.mlockall", "rt", Scope::TuiOnly, "mlockall"),
                not_running("rt.scheduler", "rt", Scope::TuiOnly, "sched_getscheduler"),
            )
        };
        return vec![
            not_running("rt.core", "rt", Scope::Both, "NeuralAmpModeler-rs"),
            mlockall,
            scheduler,
        ];
    }

    let core = if telemetry.rt_hardening.load(Ordering::Relaxed) {
        let cpu = telemetry.rt_cpu.load(Ordering::Relaxed);
        if cpu >= 0 {
            let reason =
                rules::CoreReason::from_u8(telemetry.rt_core_reason.load(Ordering::Relaxed));
            let nohz = telemetry.rt_nohz_full.load(Ordering::Relaxed);
            let housekeeping = lock(&engine.housekeeping_cpus).clone();
            rules::rt_core(Some(cpu as usize), reason, nohz, &housekeeping)
        } else {
            rules::rt_core(None, None, false, &[])
        }
    } else {
        not_pinned_off()
    };
    let (mlockall, scheduler) = if no_rt {
        (rules::rt_mlockall_off(), rules::rt_scheduler_off())
    } else {
        (
            rules::rt_mlockall(telemetry.mlock.load(Ordering::Relaxed)),
            rules::rt_scheduler(Some(telemetry.rt_policy.load(Ordering::Relaxed) as i32)),
        )
    };
    vec![core, mlockall, scheduler]
}

/// Synchronous collection for the UI thread: system files plus engine state.
pub(crate) fn collect(
    engine: &EngineShared,
    device: String,
    requested_rt_priority: i32,
    no_rt: bool,
) -> SystemReport {
    let audio_core =
        if engine_running(engine) && engine.telemetry.rt_hardening.load(Ordering::Relaxed) {
            let cpu = engine.telemetry.rt_cpu.load(Ordering::Relaxed);
            (cpu >= 0).then_some(cpu as usize)
        } else {
            None
        };
    let mut report = Collector::real(CollectContext {
        audio_core,
        requested_rt_priority,
        device,
    })
    .collect();
    report.checks.extend(engine_checks(engine, no_rt));
    report
}

pub(crate) fn selected_id(report: Option<&SystemReport>, selected: usize) -> Option<&'static str> {
    let report = report?;
    visible_checks(report).get(selected).map(|check| check.id)
}

pub(crate) fn find_check(report: &SystemReport, id: &str) -> Option<usize> {
    visible_checks(report)
        .iter()
        .position(|check| check.id == id)
}

pub(crate) fn draw(
    frame: &mut Frame<'_>,
    area: Rect,
    report: Option<&SystemReport>,
    selected: usize,
    no_color: bool,
) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::FRAME)
        .padding(Padding::horizontal(1))
        .title_alignment(Alignment::Center)
        .title(" System ");
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(report) = report else {
        let line = Rect {
            x: inner.x,
            y: inner.y + inner.height / 2,
            width: inner.width,
            height: 1,
        };
        frame.render_widget(
            Paragraph::new("No report yet.").alignment(Alignment::Center),
            line,
        );
        return;
    };

    let checks = visible_checks(report);
    let selected = if checks.is_empty() {
        0
    } else {
        selected.min(checks.len() - 1)
    };

    let texts = checks.get(selected).copied().map(detail_texts);
    let detail_content = texts.as_ref().map_or(0, |lines| {
        lines
            .iter()
            .map(|line| wrapped_lines(line, inner.width))
            .sum::<usize>()
    }) as u16;
    let detail_height = detail_content
        .min(MAX_DETAIL_HEIGHT)
        .min(inner.height.saturating_sub(3));
    let detail = texts.map(|lines| {
        Paragraph::new(Text::from(
            lines.into_iter().map(Line::from).collect::<Vec<_>>(),
        ))
        .wrap(Wrap { trim: true })
    });
    let list_height = inner.height.saturating_sub(1 + detail_height + 1);
    let chunks = Layout::vertical([
        Constraint::Length(list_height),
        Constraint::Length(1),
        Constraint::Length(detail_height),
        Constraint::Length(1),
    ])
    .split(inner);

    let mut items = Vec::new();
    let mut selectable = Vec::new();
    let mut section = None;
    for check in &checks {
        if section != Some(check.section) {
            items.push(ListItem::new(section_line(check.section)));
            section = Some(check.section);
        }
        selectable.push(items.len());
        items.push(ListItem::new(row_line(check)));
    }

    let selected_item = selectable.get(selected).copied();
    let first_of_section = !checks.is_empty()
        && (selected == 0 || checks[selected].section != checks[selected - 1].section);
    let mut offset = 0;
    if let Some(item) = selected_item {
        if list_height >= 2 && first_of_section {
            offset = item.saturating_sub(1);
        } else if list_height >= 1 {
            offset = item.saturating_add(1).saturating_sub(list_height as usize);
        }
    }

    let list = List::new(items)
        .highlight_style(theme::selection(no_color))
        .highlight_symbol("> ");
    let mut state = ListState::default();
    state.select(selected_item);
    *state.offset_mut() = offset;
    frame.render_stateful_widget(list, chunks[0], &mut state);

    frame.render_widget(
        Block::default()
            .borders(Borders::TOP)
            .border_style(theme::FRAME),
        chunks[1],
    );

    if let Some(detail) = detail {
        frame.render_widget(detail, chunks[2]);
    }

    let (problems, warnings, tips, unknown) = summary_counts(&checks);
    frame.render_widget(
        Paragraph::new(summary(problems, warnings, tips, unknown)),
        chunks[3],
    );
}

#[cfg(test)]
#[expect(
    clippy::too_many_lines,
    reason = "a test module: one function per case"
)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;
    use ratatui::Terminal;

    use crate::system::Scope;

    fn check(
        id: &'static str,
        section: &'static str,
        status: Status,
        value: &str,
        permission: Permission,
        scope: Scope,
        recommendation_id: Option<&'static str>,
    ) -> SystemCheck {
        let mut check = SystemCheck::new(
            id,
            section,
            status,
            value,
            format!("/test/{id}"),
            permission,
            scope,
        );
        check.recommendation_id = recommendation_id;
        check
    }

    fn report() -> SystemReport {
        let rows = [
            (
                "kernel.release",
                "kernel",
                Status::Info,
                "6.8.0",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "kernel.preempt",
                "kernel",
                Status::Unknown,
                "unknown",
                Permission::RootOnly,
                Scope::Both,
                None,
            ),
            (
                "kernel.clocksource",
                "kernel",
                Status::Ok,
                "tsc",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cmdline.isolcpus",
                "kernel",
                Status::Info,
                "isolcpus=3",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cmdline.nohz_full",
                "kernel",
                Status::Info,
                "nohz_full=3",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cmdline.rcu_nocbs",
                "kernel",
                Status::Info,
                "rcu_nocbs=3",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cmdline.threadirqs",
                "kernel",
                Status::Hint,
                "absent",
                Permission::User,
                Scope::Both,
                Some("threadirqs.absent"),
            ),
            (
                "cmdline.mitigations",
                "kernel",
                Status::Info,
                "off",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cmdline.irqaffinity",
                "kernel",
                Status::Info,
                "0",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cpu.smt",
                "cpu",
                Status::Ok,
                "off",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cpu.governor",
                "cpu",
                Status::Info,
                "powersave (intel_pstate) on CPU 3",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cpu.cstates",
                "cpu",
                Status::Info,
                "C10, 890 us exit latency",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "cpu.thp",
                "cpu",
                Status::Warn,
                "always",
                Permission::User,
                Scope::Both,
                Some("thp.always"),
            ),
            (
                "irq.vectors",
                "irq",
                Status::Info,
                "IRQ 33 (controller 0000:05:00.3)",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "irq.affinity",
                "irq",
                Status::Ok,
                "not on the audio core",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "irq.thread",
                "irq",
                Status::Info,
                "IRQ 33: FIFO 50",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "rt.core",
                "rt",
                Status::Ok,
                "CPU 3, set with --rt-cpu, housekeeping CPUs 0-2 (predicted)",
                Permission::User,
                Scope::Both,
                None,
            ),
            (
                "rt.rtprio",
                "rt",
                Status::Warn,
                "1",
                Permission::User,
                Scope::Both,
                Some("rtprio.low"),
            ),
            (
                "rt.memlock",
                "rt",
                Status::Warn,
                "1",
                Permission::User,
                Scope::Both,
                Some("memlock.low"),
            ),
            (
                "rt.mlockall",
                "rt",
                Status::Ok,
                "locked",
                Permission::User,
                Scope::TuiOnly,
                None,
            ),
            (
                "rt.scheduler",
                "rt",
                Status::Warn,
                "other",
                Permission::User,
                Scope::TuiOnly,
                Some("scheduler.not_fifo"),
            ),
            (
                "sound.holder",
                "sound",
                Status::Fail,
                "used by pipewire (pid 11)",
                Permission::User,
                Scope::Both,
                Some("card.busy"),
            ),
            (
                "sound.servers",
                "sound",
                Status::Info,
                "jack,pipewire",
                Permission::User,
                Scope::Both,
                None,
            ),
        ];
        SystemReport::new(
            rows.into_iter()
                .map(|row| check(row.0, row.1, row.2, row.3, row.4, row.5, row.6))
                .collect(),
        )
    }

    fn selected_index(report: &SystemReport, id: &str) -> usize {
        visible_checks(report)
            .iter()
            .position(|check| check.id == id)
            .unwrap_or_else(|| panic!("missing check {id}"))
    }

    fn render_size(
        report: Option<&SystemReport>,
        selected: usize,
        width: u16,
        height: u16,
    ) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| draw(frame, frame.area(), report, selected, false))
            .expect("draw");
        terminal.backend().buffer().clone()
    }

    fn render(report: Option<&SystemReport>, selected: usize) -> Buffer {
        render_size(report, selected, 80, 24)
    }

    fn buffer_lines(buffer: &Buffer) -> Vec<String> {
        let width = buffer.area.width as usize;
        let mut lines = Vec::new();
        for row in 0..buffer.area.height as usize {
            let mut line = String::new();
            for column in 0..width {
                line.push_str(buffer.content()[row * width + column].symbol());
            }
            while line.ends_with(' ') {
                line.pop();
            }
            lines.push(line);
        }
        lines
    }

    fn buffer_text(buffer: &Buffer) -> String {
        buffer_lines(buffer).join("\n")
    }

    fn row_content(line: &str) -> &str {
        line.trim_start_matches('│')
            .trim()
            .trim_end_matches('│')
            .trim()
    }

    fn highlighted(buffer: &Buffer) -> String {
        buffer_lines(buffer)
            .into_iter()
            .find(|line| row_content(line).starts_with("> "))
            .expect("highlighted row")
    }

    fn separator_index(lines: &[String]) -> usize {
        lines
            .iter()
            .position(|line| {
                let content = row_content(line);
                !content.is_empty() && content.chars().all(|character| character == '─')
            })
            .expect("separator")
    }

    fn detail_text(buffer: &Buffer) -> String {
        let lines = buffer_lines(buffer);
        let separator = separator_index(&lines);
        let summary = lines.len() - 2;
        lines[separator + 1..summary]
            .iter()
            .map(|line| row_content(line).to_string())
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn summary_text(buffer: &Buffer) -> String {
        let lines = buffer_lines(buffer);
        row_content(&lines[lines.len() - 2]).to_string()
    }

    #[test]
    fn none_shows_the_centered_message() {
        let buffer = render(None, 0);
        let lines = buffer_lines(&buffer);
        let message = lines
            .iter()
            .find(|line| line.contains("No report yet."))
            .expect("message");
        assert!(
            message.find("No report yet.").expect("position") > 30,
            "message is not centered: {message:?}"
        );
        assert!(lines.iter().any(|line| line.contains("System")));
    }

    #[test]
    fn summary_lists_non_zero_counters_with_plurals() {
        assert_eq!(summary(1, 3, 0, 0), "1 problem, 3 warnings.");
        assert_eq!(summary(0, 1, 8, 0), "1 warning, 8 tips.");
        assert_eq!(summary(0, 0, 8, 0), "8 tips.");
        assert_eq!(summary(0, 0, 0, 0), "All checks passed.");
        assert_eq!(summary(2, 1, 1, 0), "2 problems, 1 warning, 1 tip.");
        assert_eq!(summary(1, 1, 1, 0), "1 problem, 1 warning, 1 tip.");
        assert_eq!(summary(0, 2, 0, 0), "2 warnings.");
    }

    #[test]
    fn summary_counts_includes_unreadable_rows() {
        let report = report();
        let checks = visible_checks(&report);
        let (problems, warnings, tips, unknown) = summary_counts(&checks);
        assert_eq!((problems, warnings, tips, unknown), (1, 4, 1, 1));
    }

    #[test]
    fn summary_reports_unreadable_checks() {
        assert_eq!(
            summary(0, 0, 0, 1),
            "No problems found; 1 check could not be read."
        );
        assert_eq!(
            summary(0, 0, 0, 2),
            "No problems found; 2 checks could not be read."
        );
    }

    #[test]
    fn no_rt_checks_are_informational() {
        let engine = EngineShared::new();
        let checks = engine_checks(&engine, true);
        let mlockall = checks
            .iter()
            .find(|check| check.id == "rt.mlockall")
            .expect("mlockall check");
        assert_eq!(mlockall.status, Status::Info);
        assert_eq!(mlockall.value, "off (--no-rt)");
        assert_eq!(mlockall.recommendation_id, None);
        let scheduler = checks
            .iter()
            .find(|check| check.id == "rt.scheduler")
            .expect("scheduler check");
        assert_eq!(scheduler.status, Status::Info);
        assert_eq!(scheduler.value, "SCHED_OTHER (--no-rt)");
        assert_eq!(scheduler.recommendation_id, None);
    }

    #[test]
    fn last_check_shows_separator_detail_and_summary() {
        let report = report();
        assert_eq!(selectable_count(Some(&report)), 23);
        let last = selected_index(&report, "sound.servers");
        assert_eq!(last, 22);

        let buffer = render(Some(&report), last);
        let lines = buffer_lines(&buffer);
        let row = highlighted(&buffer);
        assert!(
            row.contains("Sound servers: jack,pipewire"),
            "last row is not visible: {row:?}"
        );

        let separator = separator_index(&lines);
        let content = row_content(&lines[separator]);
        assert_eq!(content.chars().count(), 76, "separator width");
        assert!(
            content.chars().all(|character| character == '─'),
            "separator has text: {content:?}"
        );

        assert_eq!(
            detail_text(&buffer),
            "Sound servers: jack,pipewire\nSource: /test/sound.servers"
        );
        assert_eq!(summary_text(&buffer), "1 problem, 4 warnings, 1 tip.");
    }

    #[test]
    fn returning_to_the_top_shows_the_first_header() {
        let report = report();
        let last = selected_index(&report, "sound.servers");
        let top = move_selection(Some(&report), last, -1000);
        assert_eq!(top, 0);

        let buffer = render(Some(&report), top);
        let lines = buffer_lines(&buffer);
        let header = lines
            .iter()
            .position(|line| row_content(line) == "Kernel")
            .expect("Kernel header");
        let selected = lines
            .iter()
            .position(|line| row_content(line).starts_with("> "))
            .expect("selection");
        assert!(header < selected, "Kernel header is not visible");
        assert!(highlighted(&buffer).contains("Kernel: 6.8.0"));
    }

    #[test]
    fn first_cpu_check_keeps_the_cpu_header_visible() {
        let report = report();
        let cpu_first = selected_index(&report, "cpu.smt");
        assert_eq!(cpu_first, 9);

        let buffer = render(Some(&report), cpu_first);
        let lines = buffer_lines(&buffer);
        let header = lines
            .iter()
            .position(|line| row_content(line) == "CPU")
            .expect("CPU header");
        let selected = lines
            .iter()
            .position(|line| row_content(line).starts_with("> "))
            .expect("selection");
        assert!(header < selected, "CPU header is not visible");
        assert!(highlighted(&buffer).contains("SMT: off"));
    }

    #[test]
    fn selection_skips_headers_and_stops_at_both_ends() {
        let report = report();
        let last = selectable_count(Some(&report)) - 1;
        assert_eq!(move_selection(Some(&report), 0, -1), 0);
        assert_eq!(move_selection(Some(&report), 0, 1000), last);
        assert_eq!(move_selection(Some(&report), last, 1), last);
        assert_eq!(selectable_count(None), 0);
        assert_eq!(move_selection(None, 0, 1), 0);
    }

    #[test]
    fn detail_shows_recommendation_note_and_source() {
        let report = report();

        let recommendation = detail_text(&render(
            Some(&report),
            selected_index(&report, "cmdline.threadirqs"),
        ));
        assert!(recommendation.contains("threadirqs: absent"));
        assert!(recommendation.contains("Optional: threadirqs runs"));
        assert!(
            recommendation.ends_with("Source: /test/cmdline.threadirqs"),
            "source is not the last line: {recommendation:?}"
        );

        let note = detail_text(&render(
            Some(&report),
            selected_index(&report, "kernel.preempt"),
        ));
        assert!(note.contains("Preemption model: unknown"));
        assert!(note.contains("Not readable without root."));
        assert!(
            note.ends_with("Source: /test/kernel.preempt"),
            "source is not the last line: {note:?}"
        );

        let bare = detail_text(&render(
            Some(&report),
            selected_index(&report, "cpu.cstates"),
        ));
        assert_eq!(
            bare,
            "Deepest C-state: C10, 890 us exit latency\nSource: /test/cpu.cstates"
        );
    }

    #[test]
    fn tui_and_check_differ_by_tui_only_rows_and_hidden_ids() {
        use std::collections::BTreeSet;

        let report = report();
        let tui: BTreeSet<&str> = visible_checks(&report)
            .into_iter()
            .map(|check| check.id)
            .collect();
        let checked: BTreeSet<&str> = crate::check::visible_checks(&report)
            .into_iter()
            .map(|check| check.id)
            .collect();
        let difference: BTreeSet<&str> = tui.difference(&checked).copied().collect();
        let expected: BTreeSet<&str> = report
            .checks
            .iter()
            .filter(|check| check.scope == Scope::TuiOnly)
            .map(|check| check.id)
            .chain(["kernel.release", "rt.rtprio", "rt.memlock"])
            .collect();

        assert_eq!(difference, expected);
        assert!(checked.is_subset(&tui));
    }

    #[test]
    fn report_lists_every_section_and_status() {
        let report = report();
        let buffer = render_size(Some(&report), 0, 120, 40);
        let lines = buffer_lines(&buffer);
        let text = buffer_text(&buffer);
        for status in ["OK", "Info", "Tip", "Warning", "Problem", "Unknown"] {
            assert!(text.contains(status), "missing status {status}");
        }
        let header = |name: &str| {
            lines
                .iter()
                .position(|line| row_content(line) == name)
                .unwrap_or_else(|| panic!("missing section {name}"))
        };
        assert!(header("Kernel") < header("CPU"));
        assert!(header("CPU") < header("Interrupts"));
        assert!(header("Interrupts") < header("Real-time"));
        assert!(header("Real-time") < header("Sound"));
        assert!(text.contains("Kernel: 6.8.0"), "kernel.release is missing");
        assert!(
            text.contains("Memory locked: locked"),
            "TuiOnly check is missing"
        );
        assert!(
            text.contains("Audio thread policy: other"),
            "TuiOnly check is missing"
        );
        assert!(text.contains("1 problem, 4 warnings, 1 tip."));
    }

    #[test]
    fn status_colors_match_the_ui() {
        assert_eq!(status_style(Status::Ok).fg, Some(Color::Green));
        assert_eq!(status_style(Status::Info).fg, None);
        assert_eq!(status_style(Status::Hint).fg, Some(Color::Cyan));
        assert_eq!(status_style(Status::Warn).fg, Some(Color::Yellow));
        assert_eq!(status_style(Status::Fail).fg, Some(Color::Red));
        assert_eq!(status_style(Status::Unknown).fg, Some(Color::DarkGray));
    }

    fn find<'a>(checks: &'a [SystemCheck], id: &str) -> &'a SystemCheck {
        checks
            .iter()
            .find(|check| check.id == id)
            .unwrap_or_else(|| panic!("missing check {id}"))
    }

    #[test]
    fn engine_checks_use_the_published_engine_state() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Running);
        engine.telemetry.rt_hardening.store(true, Ordering::Relaxed);
        engine.telemetry.rt_cpu.store(3, Ordering::Relaxed);
        engine
            .telemetry
            .rt_core_reason
            .store(rules::CoreReason::ExplicitCli.as_u8(), Ordering::Relaxed);
        engine.telemetry.rt_nohz_full.store(true, Ordering::Relaxed);
        engine
            .telemetry
            .rt_policy
            .store(libc::SCHED_FIFO as u8, Ordering::Relaxed);
        engine.telemetry.mlock.store(true, Ordering::Relaxed);
        *lock(&engine.housekeeping_cpus) = vec![0, 1, 2];

        let checks = engine_checks(&engine, false);
        let core = find(&checks, "rt.core");
        assert_eq!(core.status, Status::Ok);
        assert_eq!(
            core.value,
            "CPU 3, set with --rt-cpu, housekeeping CPUs 0-2, nohz_full"
        );
        assert!(!core.value.contains("(predicted)"));
        assert_eq!(core.recommendation_id, None);

        let mlockall = find(&checks, "rt.mlockall");
        assert_eq!(mlockall.status, Status::Ok);
        assert_eq!(mlockall.value, "locked");

        let scheduler = find(&checks, "rt.scheduler");
        assert_eq!(scheduler.status, Status::Ok);
        assert_eq!(scheduler.value, "SCHED_FIFO");
    }

    #[test]
    fn stopped_engine_reports_unknown_checks() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Stopped);
        engine.telemetry.rt_hardening.store(true, Ordering::Relaxed);
        engine.telemetry.mlock.store(true, Ordering::Relaxed);

        let checks = engine_checks(&engine, false);
        for id in ["rt.core", "rt.mlockall", "rt.scheduler"] {
            let check = find(&checks, id);
            assert_eq!(check.status, Status::Unknown, "{id} status");
            assert_eq!(check.value, "audio engine not running", "{id} value");
            assert_eq!(check.recommendation_id, None, "{id} recommendation");
        }
    }

    #[test]
    fn hardening_off_reports_the_effective_setting() {
        let engine = EngineShared::new();
        engine.telemetry.set_engine_state(EngineState::Running);
        engine
            .telemetry
            .rt_hardening
            .store(false, Ordering::Relaxed);
        engine.telemetry.rt_cpu.store(3, Ordering::Relaxed);

        let core = engine_checks(&engine, false)
            .into_iter()
            .find(|check| check.id == "rt.core")
            .expect("rt.core");
        assert_eq!(core.status, Status::Info);
        assert_eq!(core.value, "not pinned (hardening off)");
        assert_eq!(core.recommendation_id, None);
    }
}
