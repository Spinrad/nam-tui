//! The header (model, sound card, load and real-time state, in a wide, a
//! medium and a narrow layout) and the screen title with its trace badge.

use std::sync::atomic::Ordering;

use ratatui::layout::{Alignment, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Padding, Paragraph};
use ratatui::Frame;

use crate::audio::trace::TraceState;
use crate::rt;
use crate::telemetry::FormatCode;
use crate::text::clean_text;
use crate::ui::theme;
use crate::ui::{
    engine_state_label, level_bar, level_bar_width, level_db, model_name, model_state_label,
    os_label, shorten, App,
};

impl App {
    #[expect(
        clippy::too_many_lines,
        reason = "three layouts that share their data; the interface is redesigned in 0.4, see docs/ROADMAP.md"
    )]
    pub(in crate::ui) fn draw_header(
        &self,
        frame: &mut Frame<'_>,
        area: Rect,
        compact: bool,
        show_levels: bool,
    ) {
        let telemetry = &self.engine.telemetry;
        let rate = telemetry.sample_rate.load(Ordering::Relaxed);
        let period = telemetry.period_frames.load(Ordering::Relaxed);
        let buffer = telemetry.buffer_frames.load(Ordering::Relaxed);
        let periods = telemetry.periods.load(Ordering::Relaxed);
        let capture_period = telemetry.capture_period_frames.load(Ordering::Relaxed);
        let playback_period = telemetry.playback_period_frames.load(Ordering::Relaxed);
        let capture_buffer = telemetry.capture_buffer_frames.load(Ordering::Relaxed);
        let playback_buffer = telemetry.playback_buffer_frames.load(Ordering::Relaxed);
        let capture_channels = telemetry.capture_channels.load(Ordering::Relaxed);
        let input_channel = telemetry.input_channel.load(Ordering::Relaxed);
        let playback_channels = telemetry.playback_channels.load(Ordering::Relaxed);
        let capture_format = FormatCode::from_u8(telemetry.capture_format.load(Ordering::Relaxed));
        let playback_format =
            FormatCode::from_u8(telemetry.playback_format.load(Ordering::Relaxed));
        let linked = telemetry.linked.load(Ordering::Relaxed);
        let model_path = telemetry.model_path.read();
        let model_arch = telemetry.model_arch.read();
        let model_topology = telemetry.model_topology.read();
        let applied_quality = f32::from_bits(telemetry.applied_quality.load(Ordering::Relaxed));
        let quality_supported = telemetry.quality_supported.load(Ordering::Relaxed);
        let model_state = telemetry.model_state();
        let engine_state = telemetry.engine_state();
        let percentiles = telemetry.percentiles();
        let dsp_load = self.dsp_load;
        let p99_load = if rate > 0 && period > 0 {
            percentiles.p99_us / (period as f32 / rate as f32 * 1.0e6) * 100.0
        } else {
            0.0
        };
        let estimated_us = telemetry.estimated_latency_us.load(Ordering::Relaxed);
        let capture_xruns = telemetry.capture_xruns.load(Ordering::Relaxed);
        let playback_xruns = telemetry.playback_xruns.load(Ordering::Relaxed);
        let model_loads = telemetry.model_loads.load(Ordering::Relaxed);
        let model_failures = telemetry.model_failures.load(Ordering::Relaxed);
        let audio_allocs = telemetry.audio_allocations.load(Ordering::Relaxed);
        let audio_deallocs = telemetry.audio_deallocations.load(Ordering::Relaxed);
        let input_peak = telemetry.input_peak();
        let output_peak = telemetry.output_peak();
        let input_clips = telemetry.input_clips.load(Ordering::Relaxed);
        let output_clips = telemetry.output_clips.load(Ordering::Relaxed);
        let rt_policy = telemetry.rt_policy.load(Ordering::Relaxed) as i32;
        let rt_priority = telemetry.rt_priority.load(Ordering::Relaxed);
        let mlock = telemetry.mlock.load(Ordering::Relaxed);
        let loader_alive = telemetry.loader_alive.load(Ordering::Relaxed);

        let label = theme::LABEL;
        let value = theme::VALUE;
        let narrow = area.width < 78;
        let model_name_max = if narrow {
            24
        } else if compact {
            34
        } else {
            48
        };
        let model_name = shorten(
            &clean_text(&model_name(&model_path), model_name_max),
            model_name_max,
        );
        let arch = if model_arch.is_empty() {
            "—"
        } else {
            &model_arch
        };
        let topology = if model_topology.is_empty() {
            "—"
        } else {
            &model_topology
        };
        let quality = if quality_supported {
            format!("{applied_quality:.2}")
        } else {
            "fixed".to_string()
        };
        let rate_text = if rate == 0 {
            "—".to_string()
        } else {
            format!("{rate} Hz")
        };
        let period_text = if capture_period == playback_period {
            if capture_period == 0 {
                "P—".to_string()
            } else {
                format!("P{capture_period}")
            }
        } else {
            format!("P{capture_period}/{playback_period}")
        };
        let buffer_text = if capture_buffer == playback_buffer {
            if buffer == 0 {
                "B—".to_string()
            } else {
                format!("B{buffer}")
            }
        } else {
            format!("B{capture_buffer}/{playback_buffer}")
        };
        let link_text = if linked { "linked" } else { "split" };
        let rt_text = if rt_priority > 0 {
            format!("{} {}", rt::policy_label(rt_policy), rt_priority)
        } else {
            rt::policy_label(rt_policy).to_string()
        };

        let mut lines = Vec::with_capacity(6);
        let mut title_line = vec![
            Span::styled("Amp  ", label),
            Span::styled(model_name, value),
            Span::raw("  "),
            Span::styled(
                model_state_label(model_state),
                theme::model_style(model_state),
            ),
        ];
        if !compact {
            title_line.push(Span::raw("   "));
            title_line.push(Span::styled("NAM ", label));
            title_line.push(Span::raw(format!("{arch} / {topology}")));
            title_line.push(Span::raw("   "));
            title_line.push(Span::styled("Quality ", label));
            title_line.push(Span::raw(quality.clone()));
        }
        lines.push(Line::from(title_line));
        if compact {
            let arch = shorten(arch, if narrow { 14 } else { 22 });
            let topology = shorten(topology, if narrow { 12 } else { 20 });
            lines.push(Line::from(vec![
                Span::styled("NAM    ", label),
                Span::raw(format!("{arch} / {topology}")),
                Span::raw("   "),
                Span::styled("Quality ", label),
                Span::raw(quality),
            ]));
            let alsa = if narrow {
                format!(
                    "ALSA   {}  {}  {period_text}  {buffer_text}  ch{}",
                    self.device, rate_text, input_channel
                )
            } else {
                format!(
                    "ALSA   {}  {}  {period_text} {buffer_text} ({periods} p.)  channel {input_channel}  {link_text}",
                    self.device, rate_text
                )
            };
            lines.push(Line::from(alsa));
        } else {
            lines.push(Line::from(format!(
                "ALSA   {}  {}  {}ch {} -> {}ch {}  {period_text} {buffer_text} ({} p.)  ch{input_channel}  {link_text}",
                self.device,
                rate_text,
                capture_channels,
                capture_format.label(),
                playback_channels,
                playback_format.label(),
                periods
            )));
        }

        if show_levels {
            let clip_style = if input_peak >= 1.0 || output_peak >= 1.0 {
                theme::WARNING
            } else {
                theme::TEXT
            };
            if narrow {
                lines.push(
                    Line::from(format!(
                        "In [{}] {:>5}  Out [{}] {:>5}",
                        level_bar_width(input_peak, 8),
                        level_db(input_peak),
                        level_bar_width(output_peak, 8),
                        level_db(output_peak)
                    ))
                    .style(clip_style),
                );
            } else {
                lines.push(
                    Line::from(vec![
                        Span::styled("In  ", label),
                        Span::styled(level_bar(input_peak), theme::level_style(input_peak)),
                        Span::raw(format!(" {:>6} dB   Out ", level_db(input_peak))),
                        Span::styled(level_bar(output_peak), theme::level_style(output_peak)),
                        Span::raw(format!(
                            " {:>6} dB   Clip {input_clips}/{output_clips}",
                            level_db(output_peak)
                        )),
                    ])
                    .style(clip_style),
                );
            }
        }

        if compact {
            if narrow {
                lines.push(Line::from(format!(
                    "Lat {:.1} ms  DSP {:.0}% p99 {:.0}%  Xruns {}/{}",
                    estimated_us as f32 / 1000.0,
                    dsp_load,
                    p99_load,
                    capture_xruns,
                    playback_xruns
                )));
                lines.push(Line::from(format!(
                    "Load {}  Loads {}/{}  RT {}",
                    if loader_alive { "active" } else { "stopped" },
                    model_loads,
                    model_failures,
                    rt_text
                )));
            } else {
                lines.push(Line::from(format!(
                    "Lat {:.1} ms  •  DSP {:.1}% p99 {:.1}%  •  Xruns {}/{}  •  RT {}",
                    estimated_us as f32 / 1000.0,
                    dsp_load,
                    p99_load,
                    capture_xruns,
                    playback_xruns,
                    rt_text
                )));
                lines.push(Line::from(format!(
                    "Loader {}  •  Loads {}/{}  •  Audio alloc {}/{}",
                    if loader_alive { "active" } else { "stopped" },
                    model_loads,
                    model_failures,
                    audio_allocs,
                    audio_deallocs
                )));
            }
        } else {
            lines.push(Line::from(format!(
                "DSP {:.1}%  p99 {:.1}%  max {:.0} µs  •  OS {}  •  CAB {}  •  Lat {:.1} ms  •  Xruns {}/{}",
                dsp_load,
                p99_load,
                percentiles.max_us,
                os_label(telemetry.oversample_factor()),
                if telemetry.cab_active() { "on" } else { "off" },
                estimated_us as f32 / 1000.0,
                capture_xruns,
                playback_xruns
            )));
            lines.push(Line::from(format!(
                "Loader {}  •  Loads {}/{}  •  Audio alloc {}/{}  •  RT {}  •  mlock {}",
                if loader_alive { "active" } else { "stopped" },
                model_loads,
                model_failures,
                audio_allocs,
                audio_deallocs,
                rt_text,
                if mlock { "ON" } else { "OFF" }
            )));
        }

        let border = theme::engine_border_style(engine_state);
        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(border)
            .padding(Padding::horizontal(1))
            .title_alignment(Alignment::Center)
            .title(screen_title(
                &self.version,
                &self.codename,
                trace_badge(self.trace_state),
                area.width,
            ))
            .title_bottom(format!(" engine {} ", engine_state_label(engine_state)));
        frame.render_widget(Paragraph::new(Text::from(lines)).block(block), area);
    }
}

/// The tagline, kept only when the whole title fits between the border
/// corners: `width` is the whole block, and ratatui reserves one column for
/// each corner.
const TAGLINE: &str = "  •  NAM guitar processor";

/// The badge shown in the title while a `--trace` capture runs.
fn trace_badge(state: TraceState) -> Option<&'static str> {
    match state {
        TraceState::Off => None,
        TraceState::Recording => Some("TRACE"),
        TraceState::Full => Some("TRACE full"),
        TraceState::Restarted => Some("TRACE stopped"),
    }
}

/// The block title: ` nam-tui {version} "{codename}"`, then the badge when
/// there is one, then the tagline when the whole title (trailing space
/// included) fits in `width - 2` columns.  When even the badge-less head does
/// not fit, it is returned as it is and ratatui truncates it.
fn screen_title(version: &str, codename: &str, badge: Option<&str>, width: u16) -> String {
    let mut head = format!(" nam-tui {version} \"{codename}\"");
    if let Some(badge) = badge {
        head.push_str("  ");
        head.push_str(badge);
    }
    let with_tagline = format!("{head}{TAGLINE} ");
    if display_width(&with_tagline) <= usize::from(width.saturating_sub(2)) {
        with_tagline
    } else {
        head.push(' ');
        head
    }
}

/// Display width of a title part, in characters rather than bytes.
fn display_width(text: &str) -> usize {
    text.chars().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    // The literals below are the visible title, copied from the specification.
    // Their lengths are asserted with `chars().count()` because the title is
    // measured in display columns, not bytes.

    #[test]
    fn title_keeps_the_tagline_at_eighty_columns() {
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", None, 80),
            " nam-tui 0.3.0-dev.3 \"Finländaren\"  •  NAM guitar processor "
        );
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", None, 80)
                .chars()
                .count(),
            60
        );
    }

    #[test]
    fn title_drops_the_tagline_at_sixty_columns() {
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", None, 60),
            " nam-tui 0.3.0-dev.3 \"Finländaren\" "
        );
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", None, 60)
                .chars()
                .count(),
            35
        );
    }

    #[test]
    fn title_keeps_the_badge_before_the_tagline() {
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", Some("TRACE stopped"), 80),
            " nam-tui 0.3.0-dev.3 \"Finländaren\"  TRACE stopped  •  NAM guitar processor "
        );
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", Some("TRACE stopped"), 80)
                .chars()
                .count(),
            75
        );
    }

    #[test]
    fn title_keeps_the_badge_without_the_tagline_at_sixty_columns() {
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", Some("TRACE stopped"), 60),
            " nam-tui 0.3.0-dev.3 \"Finländaren\"  TRACE stopped "
        );
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", Some("TRACE stopped"), 60)
                .chars()
                .count(),
            50
        );
    }

    #[test]
    fn title_switches_exactly_at_sixty_two_columns() {
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", None, 62),
            " nam-tui 0.3.0-dev.3 \"Finländaren\"  •  NAM guitar processor "
        );
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", None, 61),
            " nam-tui 0.3.0-dev.3 \"Finländaren\" "
        );
    }

    #[test]
    fn title_returns_the_head_as_is_when_it_does_not_fit() {
        assert_eq!(
            screen_title("0.3.0-dev.3", "Finländaren", None, 20),
            " nam-tui 0.3.0-dev.3 \"Finländaren\" "
        );
    }
}
