//! Audio page: device, period, buffer, channel and real-time settings.

use std::sync::atomic::Ordering;

use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::rt::{Hardening, HARDENING_AFFINITY, HARDENING_PM_QOS, HARDENING_THP};
use crate::ui::{control_item, shorten, theme, App};

use super::{defaults, Help, PageData};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    Device,
    Period,
    Periods,
    Buffer,
    Channel,
    Transfer,
    RtPriority,
    RealTime,
    Hardening,
    CpuSleep,
}

/// The lines of the page, from top to bottom.
pub(crate) const ROWS: [Row; 10] = [
    Row::Device,
    Row::Period,
    Row::Periods,
    Row::Buffer,
    Row::Channel,
    Row::Transfer,
    Row::RtPriority,
    Row::RealTime,
    Row::Hardening,
    Row::CpuSleep,
];

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    ROWS.into_iter().map(|row| item(app, row)).collect()
}

fn item(app: &App, row: Row) -> ListItem<'static> {
    let (label, value, style) = match row {
        Row::Device => ("Device", shorten(&app.device, 24), theme::VALUE),
        Row::Period => ("Period", format!("{} frames", app.period), theme::VALUE),
        Row::Periods => ("Periods", app.periods.to_string(), theme::VALUE),
        Row::Buffer => ("Buffer", format!("{} frames", app.buffer), theme::VALUE),
        Row::Channel => ("Channel", app.input_channel.to_string(), theme::VALUE),
        Row::Transfer => ("Transfer", app.transfer.label().to_string(), theme::VALUE),
        Row::RtPriority => ("RT priority", app.rt_priority.to_string(), theme::VALUE),
        Row::RealTime if app.no_rt => ("Real-time", "OFF".to_string(), theme::OFF),
        Row::RealTime => ("Real-time", "ON".to_string(), theme::ON),
        Row::Hardening => ("Hardening", hardening_text(app), hardening_style(app)),
        Row::CpuSleep if app.hardening_applies() => {
            ("CPU sleep", app.cpu_sleep.label().to_string(), theme::VALUE)
        }
        Row::CpuSleep => ("CPU sleep", "(needs Hardening)".to_string(), theme::MUTED),
    };
    control_item(label, value, style, None)
}

/// The help of a line of the page.
pub(crate) fn help(app: &App, row: Row) -> Help {
    let (what, ours) = match row {
        Row::Device => {
            return [
                "The card, through ALSA: neither JACK nor PipeWire.".to_string(),
                "A sound server that uses this card must let it go.".to_string(),
            ]
        }
        Row::Period => ("A smaller block: less latency, more CPU.", "128 frames"),
        Row::Periods => ("Blocks ahead of the card. More: safer, but later.", "2"),
        Row::Buffer => ("Period × Periods: what waits to be played.", "256 frames"),
        Row::Channel => ("The input of the card with your guitar, from 0.", "0"),
        Row::Transfer => ("How blocks reach the card. Compare the two on yours.", "RW"),
        Row::RtPriority => ("Of the audio thread, among the real-time ones.", "70"),
        Row::RealTime => ("OFF: any program can make the sound wait.", "ON"),
        Row::Hardening => (
            match app.rt_hardening {
                Hardening::Auto => "AUTO: on, if the kernel isolates a CPU for the audio.",
                Hardening::On => "ON: one CPU for the audio, kept awake.",
                Hardening::Off => "OFF: the kernel moves the audio between CPUs.",
            },
            "AUTO",
        ),
        Row::CpuSleep => ("How deep the CPUs may sleep between two blocks.", "LIGHT"),
    };
    [what.to_string(), defaults(ours, None)]
}

fn hardening_text(app: &App) -> String {
    match (app.rt_hardening, app.auto_core) {
        (Hardening::Auto, Some(expected)) => {
            // The system may have refused the expected core.
            let telemetry = &app.engine.telemetry;
            let hardened = telemetry.rt_hardening.load(Ordering::Relaxed);
            let running = usize::try_from(telemetry.rt_cpu.load(Ordering::Relaxed));
            let cpu = running.ok().filter(|_| hardened).unwrap_or(expected);
            format!("AUTO (on: CPU {cpu})")
        }
        (Hardening::Auto, None) => "AUTO (off: no isolated CPU)".to_string(),
        (hardening, _) => hardening.label().to_string(),
    }
}

fn hardening_style(app: &App) -> Style {
    if app.hardening_applies() {
        theme::WARNING_STRONG
    } else {
        theme::OFF
    }
}

fn hardening_step_names(mask: u8) -> String {
    let mut names = Vec::new();
    if mask & HARDENING_THP != 0 {
        names.push("THP");
    }
    if mask & HARDENING_PM_QOS != 0 {
        names.push("PM QoS");
    }
    if mask & HARDENING_AFFINITY != 0 {
        names.push("affinity");
    }
    if names.is_empty() {
        "none".to_string()
    } else {
        names.join("/")
    }
}

/// The status field of the Audio page "Applied" line.  With CPU sleep on
/// `DEEP`, PM QoS is neither asked for nor named.
fn applied_status(hardening: bool, succeeded: u8, failed: u8) -> String {
    if !hardening {
        return "off".to_string();
    }
    if failed == 0 {
        return hardening_step_names(succeeded);
    }
    format!(
        "{} • failed: {} (see Log)",
        hardening_step_names(succeeded),
        hardening_step_names(failed)
    )
}

fn rt_selection(app: &App) -> String {
    let telemetry = &app.engine.telemetry;
    let isolated = telemetry.rt_isolated.load(Ordering::Relaxed);
    let housekeeping = telemetry.rt_housekeeping.read();
    let reason = telemetry.rt_reason.read();
    if !isolated && housekeeping.is_empty() && reason.is_empty() {
        return "RT selection: none".to_string();
    }
    let housekeeping = if housekeeping.is_empty() {
        "-"
    } else {
        housekeeping.as_str()
    };
    let reason = if reason.is_empty() {
        "-".to_string()
    } else {
        shorten(&reason, 42)
    };
    format!(
        "RT selection: isolated {}  •  housekeeping {}  •  reason {}",
        if isolated { "yes" } else { "no" },
        housekeeping,
        reason
    )
}

/// Info lines for the Audio panel, split at field separators to fit `width`.
///
/// This is the only builder for the Audio page: the page passes the panel
/// width, and tests pass `usize::MAX` to get the uncut lines.
pub(crate) fn info_wrapped(app: &App, data: &PageData, width: usize) -> Vec<Line<'static>> {
    let telemetry = &app.engine.telemetry;
    vec![
        Line::from(format!(
            "Target: {}  P{}  {} periods  B{}",
            shorten(&app.device, 18),
            app.period,
            app.periods,
            app.buffer
        )),
        Line::from(format!(
            "Effective: P{}  B{}  ({} p.)  ch{}  •  {}{}",
            telemetry.period_frames.load(Ordering::Relaxed),
            telemetry.buffer_frames.load(Ordering::Relaxed),
            telemetry.periods.load(Ordering::Relaxed),
            telemetry.input_channel.load(Ordering::Relaxed),
            telemetry.transfer_text(),
            data.audio_dirty
        )),
        Line::from(format!(
            "Applied: {}  •  CPU {} / TID {}  •  err sched {} aff {}",
            applied_status(
                telemetry.rt_hardening.load(Ordering::Relaxed),
                telemetry.rt_hardening_succeeded.load(Ordering::Relaxed),
                telemetry.rt_hardening_failed.load(Ordering::Relaxed),
            ),
            data.rt_cpu,
            data.rt_tid,
            data.rt_sched_err,
            data.rt_affinity_err
        )),
        Line::from(rt_selection(app)),
    ]
    .into_iter()
    .flat_map(|line| wrap_info_line(line, width))
    .collect()
}

fn wrap_info_line(line: Line<'static>, width: usize) -> Vec<Line<'static>> {
    let text: String = line
        .spans
        .iter()
        .map(|span| span.content.as_ref())
        .collect();
    let segments: Vec<&str> = text.split("  •  ").collect();
    crate::ui::widgets::wrap_segments(&segments, width)
        .into_iter()
        .map(Line::from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::applied_status;
    use crate::rt::{HARDENING_AFFINITY, HARDENING_ALL, HARDENING_PM_QOS, HARDENING_THP};

    #[test]
    fn applied_status_is_off_when_hardening_is_cut() {
        assert_eq!(applied_status(false, 0, 0), "off");
    }

    #[test]
    fn applied_status_keeps_the_current_text_when_every_step_succeeded() {
        assert_eq!(
            applied_status(true, HARDENING_ALL, 0),
            "THP/PM QoS/affinity"
        );
    }

    #[test]
    fn applied_status_leaves_out_a_step_that_was_not_asked_for() {
        assert_eq!(
            applied_status(true, HARDENING_THP | HARDENING_AFFINITY, 0),
            "THP/affinity"
        );
    }

    #[test]
    fn applied_status_names_one_failure() {
        assert_eq!(
            applied_status(true, HARDENING_THP | HARDENING_AFFINITY, HARDENING_PM_QOS),
            "THP/affinity • failed: PM QoS (see Log)"
        );
    }

    #[test]
    fn applied_status_names_a_total_failure() {
        assert_eq!(
            applied_status(true, 0, HARDENING_ALL),
            "none • failed: THP/PM QoS/affinity (see Log)"
        );
    }
}
