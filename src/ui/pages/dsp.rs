//! DSP page: gate, activation, oversampling and adaptive modes.

use std::sync::atomic::Ordering;

use neural_amp_modeler_rs::common::params::{AdaptiveComputeMode, SlimOverride};
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::widgets::ListItem;

use crate::audio::gate::{GateKind, GatePosition, GateState};
use crate::audio::output::LimiterKind;
use crate::shared::Controls;
use crate::telemetry::ModelState;
use crate::ui::{adaptive_label, control_item, os_label, slim_label, theme, App};

use super::{defaults, Help, PageData};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Row {
    Gate,
    GateType,
    Threshold,
    Position,
    Hysteresis,
    Attack,
    Hold,
    Release,
    AutoMax,
    Fade,
    Depth,
    LowCut,
    Ratio,
    Hears,
    Activation,
    Oversampling,
    Resampler,
    AdaptiveQuality,
    QualityLock,
    QualityChange,
    WarmUp,
    Layers,
    DcFilter,
    Limiter,
}

/// The lines of the page: those of the gate depend on its type.
pub(crate) fn rows(controls: &Controls) -> Vec<Row> {
    let mut rows = vec![Row::Gate, Row::GateType, Row::Threshold];
    if controls.gate_kind() == GateKind::Expander {
        rows.push(Row::Ratio);
    }
    if controls.gate_kind() == GateKind::Classic {
        rows.extend([Row::Hysteresis, Row::Hold, Row::Fade]);
    }
    if controls.gate_kind() != GateKind::NamTui {
        rows.push(Row::Hears);
    } else {
        rows.extend([
            Row::Position,
            Row::Hysteresis,
            Row::Attack,
            Row::Hold,
            Row::Release,
        ]);
        if controls.gate_release_auto() {
            rows.push(Row::AutoMax);
        }
        rows.extend([Row::Depth, Row::LowCut]);
    }
    rows.extend([
        Row::Activation,
        Row::Oversampling,
        Row::Resampler,
        Row::AdaptiveQuality,
        Row::QualityLock,
        Row::QualityChange,
        Row::WarmUp,
        Row::Layers,
        Row::DcFilter,
        Row::Limiter,
    ]);
    rows
}

pub(crate) fn items(app: &App) -> Vec<ListItem<'static>> {
    rows(&app.engine.controls)
        .into_iter()
        .map(|row| item(app, row))
        .collect()
}

fn item(app: &App, row: Row) -> ListItem<'static> {
    let controls = &app.engine.controls;
    let classic = controls.gate_kind() == GateKind::Classic;
    let (label, value, style) = match row {
        Row::Gate => match (controls.gate_enabled(), app.engine.telemetry.gate_state()) {
            (false, _) => ("Gate", "OFF".to_string(), theme::OFF),
            (true, GateState::Off) => ("Gate", "ON".to_string(), theme::ON),
            (true, GateState::Open) => ("Gate", "ON  •  OPEN".to_string(), theme::ON),
            (true, GateState::Closed) => ("Gate", "ON  •  CLOSED".to_string(), theme::ON),
            (true, GateState::AmpStopped) => ("Gate", "ON  •  AMP STOPPED".to_string(), theme::ON),
        },
        Row::GateType => (
            "Gate type",
            controls.gate_kind().label().to_string(),
            theme::VALUE,
        ),
        Row::Threshold => {
            let threshold = match controls.gate_kind() {
                GateKind::NamRs => controls.gate_nam_threshold_db(),
                GateKind::NamTui => controls.gate_threshold_db(),
                GateKind::Expander => controls.gate_expander_threshold_db(),
                GateKind::Eco => controls.gate_eco_threshold_db(),
                GateKind::Classic => controls.gate_classic_threshold_db(),
            };
            if app.noise_measurement.is_some() {
                ("Threshold", "LISTENING…".to_string(), theme::WARNING_STRONG)
            } else {
                ("Threshold", format!("{threshold:.1} dB"), theme::VALUE)
            }
        }
        Row::Position => (
            "Position",
            controls.gate_position().label().to_string(),
            theme::VALUE,
        ),
        Row::Hysteresis if classic => (
            "Hysteresis",
            format!("{:.1} dB", controls.gate_classic_hysteresis_db()),
            theme::VALUE,
        ),
        Row::Hysteresis => (
            "Hysteresis",
            format!("{:.1} dB", controls.gate_hysteresis_db()),
            theme::VALUE,
        ),
        Row::Attack => (
            "Attack",
            format!("{:.1} ms", controls.gate_attack_ms()),
            theme::VALUE,
        ),
        Row::Hold if classic => (
            "Hold",
            format!("{} ms", controls.gate_classic_hold_ms()),
            theme::VALUE,
        ),
        Row::Fade => (
            "Fade",
            format!("{} ms", controls.gate_classic_fade_ms()),
            theme::VALUE,
        ),
        Row::Hold => (
            "Hold",
            format!("{} ms", controls.gate_hold_ms()),
            theme::VALUE,
        ),
        Row::Release if controls.gate_release_auto() => {
            ("Release", "AUTO".to_string(), theme::VALUE)
        }
        Row::Release => (
            "Release",
            format!("{} ms", controls.gate_release_ms()),
            theme::VALUE,
        ),
        Row::AutoMax => (
            "Auto max",
            format!("{} ms", controls.gate_auto_max_ms()),
            theme::VALUE,
        ),
        Row::Depth => (
            "Depth",
            controls
                .gate_depth_db()
                .map_or_else(|| "SILENCE".to_string(), |depth| format!("{depth:.1} dB")),
            theme::VALUE,
        ),
        Row::LowCut => match controls.gate_low_cut_hz() {
            0 => ("Detector low cut", "OFF".to_string(), theme::OFF),
            hz => ("Detector low cut", format!("{hz} Hz"), theme::VALUE),
        },
        Row::Ratio => (
            "Ratio",
            format!("{:.1}:1", controls.gate_expander_ratio()),
            theme::VALUE,
        ),
        Row::Hears if controls.gate_after_input() => {
            ("Gate hears", "GUITAR + INPUT".to_string(), theme::VALUE)
        }
        Row::Hears => ("Gate hears", "GUITAR".to_string(), theme::VALUE),
        row => after_the_gate(app, row),
    };
    control_item(label, value, style, None)
}

/// The lines below those of the gate.
fn after_the_gate(app: &App, row: Row) -> (&'static str, String, Style) {
    let controls = &app.engine.controls;
    match row {
        Row::Activation if controls.activation_fast() => {
            ("Activation", "Fast".to_string(), theme::WARNING_STRONG)
        }
        Row::Activation => ("Activation", "Standard".to_string(), theme::ON),
        Row::Oversampling => (
            "Oversampling",
            os_label(controls.oversample()).to_string(),
            theme::VALUE,
        ),
        Row::Resampler => (
            "Resampler",
            resampler_label(controls.linear_resampler()).to_string(),
            if app.model_is_resampled() {
                theme::VALUE
            } else {
                theme::MUTED
            },
        ),
        Row::AdaptiveQuality => (
            "Adaptive quality",
            adaptive_label(controls.adaptive_mode()).to_string(),
            if controls.adaptive_mode() == AdaptiveComputeMode::Off {
                theme::OFF
            } else {
                theme::WARNING_STRONG
            },
        ),
        Row::QualityChange => (
            "Quality change",
            quality_change_label(controls.quality_live()).to_string(),
            if app
                .engine
                .telemetry
                .quality_supported
                .load(Ordering::Relaxed)
            {
                theme::VALUE
            } else {
                theme::MUTED
            },
        ),
        Row::WarmUp if controls.warm_up() => ("Warm-up", "ON".to_string(), theme::ON),
        Row::WarmUp => ("Warm-up", "OFF".to_string(), theme::OFF),
        Row::Layers => {
            let count = app
                .engine
                .telemetry
                .model_layer_count
                .load(Ordering::Relaxed);
            match (controls.layers(), count) {
                (0, _) => ("Layers", "ALL".to_string(), theme::OFF),
                (layers, 0) => (
                    "Layers",
                    format!("{layers}, not on this model"),
                    theme::MUTED,
                ),
                (layers, count) => (
                    "Layers",
                    format!("{} of {count}", layers.min(count)),
                    theme::WARNING_STRONG,
                ),
            }
        }
        Row::DcFilter if controls.dc_filter() => ("DC filter", "ON".to_string(), theme::ON),
        Row::DcFilter => ("DC filter", "OFF".to_string(), theme::OFF),
        Row::Limiter => (
            "Limiter",
            controls.limiter().label().to_string(),
            match controls.limiter() {
                LimiterKind::Off => theme::OFF,
                _ => theme::ON,
            },
        ),
        Row::QualityLock => (
            "Quality lock",
            slim_label(controls.slim_override()).to_string(),
            if controls.slim_override() == SlimOverride::Auto {
                theme::OFF
            } else {
                theme::WARNING_STRONG
            },
        ),
        _ => unreachable!("a line of the gate"),
    }
}

pub(crate) fn resampler_label(linear: bool) -> &'static str {
    if linear {
        "LINEAR PHASE"
    } else {
        "MINIMUM PHASE"
    }
}

pub(crate) fn quality_change_label(live: bool) -> &'static str {
    if live {
        "LIVE"
    } else {
        "RELOAD"
    }
}

/// The help of a line of the page.
pub(crate) fn help(controls: &Controls, row: Row) -> Help {
    let kind = controls.gate_kind();
    let classic = kind == GateKind::Classic;
    let (what, ours, engine) = match row {
        Row::Gate => (
            "Gate: takes the noise away when you do not play.",
            "OFF",
            None,
        ),
        Row::GateType => (
            match kind {
                GateKind::NamRs => "NAM-RS: the gate of NeuralAmpModeler-rs, after the amp.",
                GateKind::NamTui => "NAM-TUI: our gate, quicker to close, with all to set.",
                GateKind::Expander => "EXPANDER: turns the noise down, never off. The softest.",
                GateKind::Eco => "ECO: cuts, and stops the amp model. Less CPU in silence.",
                GateKind::Classic => "CLASSIC: like ECO, older, with its times to set.",
            },
            "NAM-RS",
            Some("EXPANDER"),
        ),
        Row::Threshold => (
            "The guitar opens the gate above it. Enter: sets itself.",
            "-60.0 dB",
            (kind != GateKind::NamTui).then_some("-70.0 dB"),
        ),
        Row::Position => (
            match controls.gate_position() {
                GatePosition::BeforeAmp => "Before the amp: the tone cleans up as the note fades.",
                GatePosition::AfterAmp => "After the amp: the note fades, its tone stays.",
            },
            "BEFORE AMP",
            None,
        ),
        Row::Hysteresis => (
            "How far below the threshold it closes: 0 to 40 dB.",
            if classic { "10.0 dB" } else { "6.0 dB" },
            classic.then_some("10.0 dB"),
        ),
        Row::Attack => (
            "Time to open, 0.1 to 500 ms. Long: like a volume pedal.",
            "1.0 ms",
            None,
        ),
        Row::Hold => (
            "Quiet time before it closes, 0 to 500 ms. Short: flutter.",
            if classic { "43 ms" } else { "30 ms" },
            classic.then_some("43 ms"),
        ),
        Row::Fade => (
            "Time to open, and to close: 1 to 500 ms.",
            "5 ms",
            Some("5 ms"),
        ),
        Row::Release => (
            if controls.gate_release_auto() {
                "AUTO: fast when you stop, slow on a note. Enter: fixed."
            } else {
                "Time to fade to silence, 1 to 1000 ms. Enter: AUTO."
            },
            "AUTO",
            None,
        ),
        Row::AutoMax => (
            "The slowest fade AUTO may choose, 50 to 1000 ms.",
            "400 ms",
            None,
        ),
        Row::Depth => (
            "What a closed gate leaves: SILENCE, or -80 to -6 dB.",
            "SILENCE",
            None,
        ),
        Row::LowCut => (
            "The gate ignores what is below, like hum: 40 to 200 Hz.",
            "OFF",
            None,
        ),
        Row::Ratio => (
            "How much lower the noise goes, 1.5 to 20. At 2: half.",
            "2.0:1",
            Some("2.0:1"),
        ),
        Row::Hears => (
            "With INPUT, the threshold moves with the Input gain.",
            "GUITAR",
            None,
        ),
        row => return help_after_the_gate(controls, row),
    };
    [what.to_string(), defaults(ours, engine)]
}

fn help_after_the_gate(controls: &Controls, row: Row) -> Help {
    let (what, ours, engine) = match row {
        Row::Activation => (
            "Standard: the exact functions. Fast: close, for less CPU.",
            "Standard",
            Some("Standard"),
        ),
        Row::Oversampling => (
            "Cleaner heavy distortion, for 2 or 4 times the CPU.",
            "off",
            Some("off"),
        ),
        Row::Resampler => (
            if controls.linear_resampler() {
                "Models not at 48 kHz. LINEAR: later, rings before attacks."
            } else {
                "Models not at 48 kHz. MINIMUM: sooner, rings after only."
            },
            "MINIMUM PHASE",
            Some("MINIMUM PHASE"),
        ),
        Row::AdaptiveQuality => (
            "Lowers Quality when the CPU cannot keep up.",
            "Off",
            Some("Off"),
        ),
        Row::QualityLock => (
            "Full or Lite: keeps that size, whatever the CPU does.",
            "Auto",
            Some("Auto"),
        ),
        Row::QualityChange => (
            if controls.quality_live() {
                "LIVE: at once, if the model holds several sizes."
            } else {
                "RELOAD: loads the model again, one second later."
            },
            "RELOAD",
            None,
        ),
        Row::WarmUp => (
            if controls.warm_up() {
                "ON: a model settles on silence before you hear it."
            } else {
                "OFF: loads a little sooner, may start with a LOUD thump."
            },
            "ON",
            Some("ON"),
        ),
        Row::Layers => (
            "Plays the first layers only: another sound, less CPU.",
            "ALL",
            None,
        ),
        Row::DcFilter => (
            "For use without an IR. Takes away an offset of some amps.",
            "OFF",
            None,
        ),
        Row::Limiter => (
            match controls.limiter() {
                LimiterKind::Off => "What is too loud for the interface is cut flat.",
                LimiterKind::Soft => "SOFT: cuts the peaks with less aliasing. No latency.",
                LimiterKind::TruePeak => "TRUE PEAK: turns the peaks down, cleanly. Adds 1.5 ms.",
            },
            "OFF",
            Some("OFF"),
        ),
        _ => unreachable!("a line of the gate"),
    };
    [what.to_string(), defaults(ours, engine)]
}

pub(crate) fn info(app: &App, data: &PageData) -> Vec<Line<'static>> {
    let controls = &app.engine.controls;
    let rows = rows(controls);
    let selected = rows[app.selected_control.min(rows.len() - 1)];
    // The model was loaded for this factor, and still plays without.
    let telemetry = &app.engine.telemetry;
    let asked = controls.oversample();
    let without_effect = asked != 0
        && telemetry.model_state() == ModelState::Active
        && telemetry.model_oversample.load(Ordering::Relaxed) == asked
        && telemetry.oversample_factor() == 0;
    let [what, default] = help(controls, selected);
    vec![
        Line::from(what),
        Line::from(default),
        Line::from(if data.model_rate != 0 && data.model_rate != 48_000 {
            format!(
                "SRC {} Hz -> 48000 Hz  •  oversampling off",
                data.model_rate
            )
        } else if without_effect {
            format!(
                "Oversampling: {}  •  no effect on this linear model",
                os_label(controls.oversample())
            )
        } else {
            format!("Oversampling: {}", os_label(controls.oversample()))
        }),
        Line::from(format!(
            "FTZ/DAZ restored: {}  •  retired leaks: {}",
            app.engine
                .telemetry
                .ftz_restores
                .load(std::sync::atomic::Ordering::Relaxed),
            app.engine
                .telemetry
                .retired_leaks
                .load(std::sync::atomic::Ordering::Relaxed)
        )),
    ]
}
