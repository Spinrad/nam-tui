//! Audio page: device, period, buffer, channel and real-time settings.

use std::sync::atomic::Ordering;

use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::rt::{HARDENING_AFFINITY, HARDENING_ALL, HARDENING_PM_QOS, HARDENING_THP};
use crate::ui::{control_item, shorten, theme, App};

use super::PageData;

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    vec![
        control_item("Device", shorten(&app.device, 24), theme::VALUE, None),
        control_item(
            "Period",
            format!("{} frames", app.period),
            theme::VALUE,
            None,
        ),
        control_item("Periods", format!("{}", app.periods), theme::VALUE, None),
        control_item(
            "Buffer",
            format!("{} frames", app.buffer),
            theme::VALUE,
            None,
        ),
        control_item(
            "Channel",
            format!("{}", app.input_channel),
            theme::VALUE,
            None,
        ),
        control_item(
            "RT priority",
            format!("{}", app.rt_priority),
            theme::VALUE,
            None,
        ),
        control_item(
            "Real-time",
            if app.no_rt { "OFF" } else { "ON" }.to_string(),
            if app.no_rt { theme::OFF } else { theme::ON },
            None,
        ),
        control_item(
            "Hardening",
            if app.rt_hardening { "ON" } else { "OFF" }.to_string(),
            if app.rt_hardening {
                theme::WARNING_STRONG
            } else {
                theme::OFF
            },
            None,
        ),
    ]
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

/// The status field of the Audio page "Applied" line.  With hardening on every
/// step is attempted, so no failure means every step succeeded.
fn applied_status(hardening: bool, succeeded: u8, failed: u8) -> String {
    if !hardening {
        return "off".to_string();
    }
    if failed == 0 {
        return hardening_step_names(HARDENING_ALL);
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
        Line::from("Device: Enter opens the duplex hw: PCMs."),
        Line::from(format!(
            "Target: {}  P{}  {} periods  B{}",
            shorten(&app.device, 18),
            app.period,
            app.periods,
            app.buffer
        )),
        Line::from(format!(
            "Effective: P{}  B{}  ({} p.)  channel {}{}",
            telemetry.period_frames.load(Ordering::Relaxed),
            telemetry.buffer_frames.load(Ordering::Relaxed),
            telemetry.periods.load(Ordering::Relaxed),
            telemetry.input_channel.load(Ordering::Relaxed),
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

    #[test]
    fn applied_status_before_the_first_session_is_off() {
        // Before the first session the session hardening flag is false, so the
        // masks are zero and the line keeps its current text.
        assert_eq!(applied_status(false, 0, 0), "off");
    }
}
