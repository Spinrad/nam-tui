//! Every option of nam-tui, once: its line in the interface, the command-line
//! options that set it, where it is saved, and what it drives in nam-rs.
//!
//! Nothing here runs in the program.  The tests compare this list with the
//! real things, so an option added in one place and forgotten in another fails
//! here, and they write `docs/options.md` from it.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::PathBuf;

use neural_amp_modeler_rs::ProcessingParams;
use serde_json::Value;

use crate::cli_options::{options_help, CLI_OPTIONS};
use crate::settings::Settings;
use crate::ui::page_lines;

struct Opt {
    /// Its lines in the interface.
    lines: &'static [&'static str],
    cli: &'static [&'static str],
    /// Fields of `settings.json`, also used by the presets.
    saved: &'static [&'static str],
    /// Fields of nam-rs's `ProcessingParams`.
    engine: &'static [&'static str],
}

const fn opt(
    lines: &'static [&'static str],
    cli: &'static [&'static str],
    saved: &'static [&'static str],
    engine: &'static [&'static str],
) -> Opt {
    Opt {
        lines,
        cli,
        saved,
        engine,
    }
}

/// By page, in the order of the interface.
#[rustfmt::skip]
const OPTIONS: &[(&str, &[Opt])] = &[
    ("Amp", &[
        opt(&["Input"], &[], &["input_db"], &["input_gain_db"]),
        opt(&["Output"], &[], &["output_db"], &["output_gain_db"]),
        opt(&["Quality"], &[], &["quality"], &[]),
        opt(&["Bypass"], &[], &["bypass"], &["bypass"]),
        opt(&["Calibrate input"], &[], &["calibrate_input"], &[]),
        opt(&["Output mode"], &[], &["output_mode", "normalise_output"], &[]),
        opt(&["Interface level"], &["--interface-dbu"], &["interface_dbu"], &[]),
    ]),
    ("DSP", &[
        opt(&["Gate"], &[], &["gate_enabled"], &[]),
        opt(&["Gate type"], &[], &["gate_type"], &[]),
        opt(&["Threshold"], &[], &["gate_nam_threshold_db", "gate_threshold_db"], &["gate_threshold_db"]),
        opt(&["Position"], &[], &["gate_position"], &[]),
        opt(&["Hysteresis"], &[], &["gate_hysteresis_db"], &[]),
        opt(&["Attack"], &[], &["gate_attack_ms"], &[]),
        opt(&["Hold"], &[], &["gate_hold_ms"], &[]),
        opt(&["Release"], &[], &["gate_release_ms", "gate_release_auto"], &[]),
        opt(&["Auto max"], &[], &["gate_auto_max_ms"], &[]),
        opt(&["Depth"], &[], &["gate_depth_db"], &[]),
        opt(&["Detector low cut"], &[], &["gate_low_cut_hz"], &[]),
        opt(&["Activation"], &[], &["activation_fast"], &["activation_precision"]),
        opt(&["Oversampling"], &[], &["oversample"], &["oversample"]),
        opt(&["Adaptive quality"], &[], &["adaptive_mode", "adaptive"], &["adaptive_compute"]),
        opt(&["Quality lock"], &[], &["slim_override"], &["slim_override"]),
    ]),
    ("Cabinet", &[
        opt(&["IR", "Remove"], &["--ir"], &["ir"], &["ir_path"]),
        opt(&["Cabinet"], &[], &["cab_enabled"], &[]),
        opt(&["Normalize"], &[], &["ir_normalize", "ir_normalize_by"], &[]),
    ]),
    ("Audio", &[
        opt(&["Device"], &["--device"], &["device"], &[]),
        opt(&["Period"], &["--period"], &["period"], &[]),
        opt(&["Periods", "Buffer"], &["--periods", "--buffer"], &["buffer"], &[]),
        opt(&["Channel"], &["--input-channel"], &["input_channel"], &[]),
        opt(&["Transfer"], &["--transfer"], &["transfer"], &[]),
        opt(&["RT priority"], &["--rt-priority"], &["rt_priority"], &[]),
        opt(&["Real-time"], &["--no-rt"], &["no_rt"], &[]),
        opt(&["Hardening"], &["--hardening", "--rt-hardening"], &["hardening", "rt_hardening"], &[]),
        opt(&["CPU sleep"], &["--cpu-sleep"], &["cpu_sleep"], &[]),
    ]),
    ("Model", &[
        opt(
            &["Choose"],
            &["--model"],
            // The last one lists the folders to search when the file has moved.
            &["model", "model_basename", "model_hash", "model_search_paths"],
            &["model_path", "model_basename", "model_hash", "model_search_paths"],
        ),
    ]),
];

/// Options of a session with no line in the interface, and not saved.
const COMMAND_LINE_ONLY: &[&str] = &["--models-dir", "--ir-dir", "--rt-cpu"];

/// Lines that do something and set nothing.
const ACTIONS: &[&str] = &["Guitar peak", "Rescan", "Details"];

/// Command-line options that start something else than a session, or say how
/// to run or to measure one.
#[rustfmt::skip]
const COMMANDS: &[&str] = &[
    "--rate", "--list-devices", "--check", "--json", "--headless", "--duration",
    "--find-settings", "--measure-latency", "--metrics", "--metrics-json",
    "--trace", "--trace-seconds", "--trace-report", "--trace-export", "--bench",
    "--bench-json", "--bench-cpu", "--render-wav", "--preset", "--raw-model-gains",
];

/// Fields of the settings that are not options.
const NOT_OPTIONS: &[&str] = &["version"];

/// The nam-rs release `LEFT_ALONE` was written for.
const REVIEWED_NAM_RS: &str = "4.0.0";

/// Fields of `ProcessingParams` nam-tui has no use for.  Their reason is in
/// `LEFT_ALONE`.
const UNUSED_PARAMS: &[&str] = &["ir_hash"];

/// What a host can set in nam-rs and nam-tui does not offer, with the reason.
const LEFT_ALONE: &[(&str, &str)] = &[
    (
        "`GateParams`",
        "A gate that also stops the model during silence. It lowers the average load of the CPU, not the slowest block, and the slowest block decides which period you can use. Doing it with the gates of the DSP page is on the [roadmap](ROADMAP.md).",
    ),
    (
        "`set_effective_layers`",
        "Skips layers of a model that was not made for it, to save CPU. The sound is no longer that of the capture. Adaptive quality only acts on the models made for it.",
    ),
    (
        "`process_trigger_scaled`",
        "Makes the threshold of the `NAM-RS` gate follow the Input gain. In nam-tui, both thresholds are those of the guitar at the interface, whatever the gains.",
    ),
    (
        "`new_linear_simple`",
        "A linear-phase resampler, for models that do not run at 48 kHz. It adds more latency, and rings a little before each attack as well as after.",
    ),
    (
        "`ConvEngine`, `CabSimAdapter`",
        "An IR engine for blocks of one fixed size. The adapter takes any size, and adds a block of latency. nam-tui runs its IRs in `LinearModel`, which adds none.",
    ),
    (
        "`LinearImplementation::Auto`",
        "Splits an IR in two or three large parts. The cost of a long IR then falls on one block out of many; nam-tui uses parts of 128 samples.",
    ),
    (
        "`encode_namb`",
        "Writes `.namb` files. nam-tui reads them, but does not convert your models: we timed a standard one, and it would load less than a millisecond faster.",
    ),
    (
        "`ir_hash`",
        "Finds an IR again after its file has moved. nam-tui does it for models only.",
    ),
    (
        "`LoggerConfig`",
        "The log of the engine. nam-tui reports its errors in its own messages; the rest of that log is not shown.",
    ),
    (
        "`dual-mono`",
        "A second model for a right channel. nam-tui is mono for now.",
    ),
    (
        "`LoadOptions::prewarm`",
        "Whether a model is warmed up when it loads. nam-tui always does it, in small steps of its own, so that quitting never waits for it.",
    ),
    (
        "`avx512`",
        "Kernels for recent CPUs, for research. The engine's author measured them slower than the AVX2 ones on every model it tried. If you build nam-tui yourself, a feature of the same name turns them on.",
    ),
    (
        "`fft-radix4-planner`, `heap-audit`, `testing`, `pinned`, `on-demand`",
        "Tools for the development of the engine itself.",
    ),
];

/// Each name once, or the list of those that repeat.
fn unique(names: impl IntoIterator<Item = &'static str>) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    for name in names {
        assert!(seen.insert(name.to_string()), "{name} is listed twice");
    }
    seen
}

fn fields(value: &Value) -> BTreeSet<String> {
    let fields = value.as_object().expect("a structure").keys();
    fields.cloned().collect()
}

fn options() -> impl Iterator<Item = &'static Opt> {
    OPTIONS.iter().flat_map(|(_, options)| *options)
}

#[test]
fn every_line_of_the_interface_is_listed_on_its_page() {
    let mut actions = BTreeSet::new();
    for (page, lines) in page_lines() {
        let (_, options) = OPTIONS
            .iter()
            .find(|(name, _)| *name == page)
            .unwrap_or_else(|| panic!("the {page} page is not listed"));
        let listed = unique(options.iter().flat_map(|option| option.lines).copied());
        let (acting, setting): (BTreeSet<_>, BTreeSet<_>) = lines
            .into_iter()
            .partition(|line| ACTIONS.contains(&line.as_str()));
        assert_eq!(setting, listed, "{page} page");
        actions.extend(acting);
    }
    assert_eq!(actions, unique(ACTIONS.iter().copied()));
}

#[test]
fn every_command_line_option_is_listed() {
    let listed = options().flat_map(|option| option.cli);
    let listed = listed.chain(COMMAND_LINE_ONLY).chain(COMMANDS);
    assert_eq!(
        unique(CLI_OPTIONS.iter().map(|option| option.name)),
        unique(listed.copied())
    );
}

#[test]
fn every_saved_field_is_listed() {
    let saved = serde_json::to_value(Settings::default()).expect("settings");
    let listed = options().flat_map(|option| option.saved).chain(NOT_OPTIONS);
    assert_eq!(fields(&saved), unique(listed.copied()));
}

#[test]
fn what_the_interface_sets_is_saved() {
    for option in options() {
        assert!(!option.lines.is_empty() && !option.saved.is_empty());
    }
}

#[test]
fn every_parameter_of_nam_rs_is_listed_or_left_alone() {
    let params = serde_json::to_value(ProcessingParams::default()).expect("parameters");
    let used = options().flat_map(|option| option.engine);
    assert_eq!(fields(&params), unique(used.chain(UNUSED_PARAMS).copied()));
    for name in UNUSED_PARAMS {
        let named = |(names, _): &(&str, &str)| names.contains(&format!("`{name}`"));
        assert!(LEFT_ALONE.iter().any(named), "no reason for {name}");
    }
}

/// The options nam-rs does not declare in one place can only be read in its
/// sources.  This fails when nam-rs changes, so that someone reads them.
#[test]
fn the_list_was_written_for_this_nam_rs() {
    let lock = include_str!("../Cargo.lock");
    let package = lock
        .split("[[package]]")
        .find(|package| package.contains("name = \"NeuralAmpModeler-rs\""))
        .expect("nam-rs in Cargo.lock");
    assert!(
        package.contains(&format!("version = \"{REVIEWED_NAM_RS}\"")),
        "nam-rs has changed: look for new options in it, update LEFT_ALONE, then REVIEWED_NAM_RS"
    );
}

fn code(names: &[&str]) -> String {
    let names: Vec<_> = names.iter().map(|name| format!("`{name}`")).collect();
    names.join(", ")
}

/// The page of the documentation.
fn document() -> String {
    let defaults = serde_json::to_value(Settings::default()).expect("settings");
    let mut text = String::from(
        "# Every option

[Settings](#settings) · [Command line](#command-line) ·
[What nam-tui leaves out](#what-nam-tui-leaves-out)

The complete list, for reference. nam-tui's tests write this page and compare it
with the interface, the command line and the settings. What the options do, and
how to choose them, is in [Using nam-tui](usage.md).

## Settings

*Saved as* gives the name in `settings.json` and in the presets, with the value
of a new installation. `settings.json` is in `~/.config/nam-tui`, or in
`$XDG_CONFIG_HOME/nam-tui`.
",
    );
    for (page, options) in OPTIONS {
        let _ = write!(
            text,
            "\n### {page} page\n\n| Setting | Command line | Saved as |\n|---|---|---|\n"
        );
        for option in *options {
            let saved: Vec<_> = option
                .saved
                .iter()
                .map(|name| format!("`{name}`: `{}`", defaults[name]))
                .collect();
            let _ = writeln!(
                text,
                "| {} | {} | {} |",
                option.lines.join(", "),
                code(option.cli),
                saved.join(", ")
            );
        }
    }
    let _ = write!(
        text,
        "
### Not in the interface

{}: they are not saved, so give them each time.
",
        code(COMMAND_LINE_ONLY)
    );
    let _ = write!(
        text,
        "
## Command line

What `nam-tui --help` lists. An option given on the command line applies to the
session only; only the device is saved.

```text
{}```

## What nam-tui leaves out

What NeuralAmpModeler-rs {REVIEWED_NAM_RS} lets a program choose, and nam-tui does not offer.

| In NeuralAmpModeler-rs | Why not |
|---|---|
",
        options_help()
    );
    for (name, reason) in LEFT_ALONE {
        let _ = writeln!(text, "| {name} | {reason} |");
    }
    text
}

fn document_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("docs/options.md")
}

#[test]
fn the_documentation_matches_the_list() {
    let written = std::fs::read_to_string(document_path()).unwrap_or_default();
    assert!(
        written == document(),
        "docs/options.md is out of date: run `cargo test --lib options::regenerate_the_documentation -- --ignored --exact`"
    );
}

#[test]
#[ignore = "rewrites docs/options.md"]
fn regenerate_the_documentation() {
    std::fs::write(document_path(), document()).expect("write docs/options.md");
}
