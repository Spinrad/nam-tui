//! Amp page: gains, quality and bypass.

use std::sync::atomic::Ordering;

use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::ui::{control_item, meter_bar, theme, App};

use super::PageData;

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    let controls = &app.engine.controls;
    vec![
        control_item(
            "Input",
            format!("{:+.1} dB", controls.input_db()),
            theme::VALUE,
            None,
        ),
        control_item(
            "Output",
            format!("{:+.1} dB", controls.output_db()),
            theme::VALUE,
            None,
        ),
        control_item(
            "Quality",
            if app
                .engine
                .telemetry
                .quality_supported
                .load(Ordering::Relaxed)
            {
                format!("{:.2}", controls.quality())
            } else {
                "fixed".to_string()
            },
            theme::VALUE,
            if app
                .engine
                .telemetry
                .quality_supported
                .load(Ordering::Relaxed)
            {
                Some(meter_bar(controls.quality(), 0.0, 1.0, 8))
            } else {
                None
            },
        ),
        control_item(
            "Bypass",
            if controls.bypass() { "ON" } else { "OFF" }.to_string(),
            if controls.bypass() {
                theme::ON
            } else {
                theme::OFF
            },
            None,
        ),
        control_item(
            "Calibrate input",
            if controls.calibrate_input() {
                "ON"
            } else {
                "OFF"
            }
            .to_string(),
            if controls.calibrate_input() {
                theme::ON
            } else {
                theme::OFF
            },
            None,
        ),
        control_item(
            "Normalise output",
            if controls.normalise_output() {
                "ON"
            } else {
                "OFF"
            }
            .to_string(),
            if controls.normalise_output() {
                theme::ON
            } else {
                theme::OFF
            },
            None,
        ),
        control_item(
            "Interface level",
            format!("{:.1} dBu", controls.interface_dbu()),
            theme::VALUE,
            None,
        ),
    ]
}

pub(crate) fn info(data: &PageData) -> Vec<Line<'static>> {
    vec![
        Line::from(format!("Model cost: {}", data.cost_block)),
        Line::from(format!(
            "Quality: {}",
            if data.quality {
                "adjustable (reload)"
            } else {
                "not adjustable"
            }
        )),
        Line::from("Bypass: 10 ms dry/wet crossfade."),
    ]
}
