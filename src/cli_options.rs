//! Every command-line option, once: what the parser accepts, what `--help` and
//! the documentation show, and what `--render-wav` allows.

use crate::cli::{
    DEFAULT_BUFFER, DEFAULT_PERIOD, DEFAULT_RATE, DEFAULT_RT_PRIORITY, MAX_BLOCK_LENGTH,
};
use crate::nam::{DEFAULT_INTERFACE_DBU, MAX_INTERFACE_DBU, MIN_INTERFACE_DBU};

/// Width of the first column of `--help`, the space after it included.
const HELP_COLUMN: usize = 22;

pub(crate) struct CliOption {
    pub name: &'static str,
    /// What follows the name, as `--help` shows it; empty for a switch.
    pub value: &'static str,
    /// The lines of its help.
    pub help: &'static [&'static str],
    /// `--render-wav` refuses the others instead of ignoring them.
    pub renders: bool,
}

const fn live(name: &'static str, value: &'static str, help: &'static [&'static str]) -> CliOption {
    CliOption {
        name,
        value,
        help,
        renders: false,
    }
}

const fn also_renders(
    name: &'static str,
    value: &'static str,
    help: &'static [&'static str],
) -> CliOption {
    CliOption {
        name,
        value,
        help,
        renders: true,
    }
}

pub(crate) const CLI_OPTIONS: &[CliOption] = &[
    live(
        "--device",
        "<CARD>",
        &[
            "Sound card: a name (U192k) or number (4), optionally with",
            "a device (U192k,1), or a full hw: PCM (default: hw:0,0;",
            "see --list-devices)",
        ],
    ),
    also_renders(
        "--period",
        "N",
        &[
            "Period in frames (default: {period}, max {max_period});",
            "the buffer keeps its number of periods",
        ],
    ),
    live(
        "--buffer",
        "N",
        &["Buffer in frames (default: {buffer}, 2-8 periods)"],
    ),
    live("--periods", "N", &["Shortcut: buffer = period x N (2-8)"]),
    also_renders(
        "--rate",
        "N",
        &[
            "Sample rate; only {rate} is supported",
            "(models at other rates are resampled)",
        ],
    ),
    also_renders(
        "--model",
        "PATH",
        &["Initial model (default: first model found)"],
    ),
    also_renders("--models-dir", "DIR", &["Model directory (repeatable)"]),
    also_renders(
        "--ir",
        "PATH",
        &["Initial cabinet IR; turns the cabinet on"],
    ),
    also_renders("--ir-dir", "DIR", &["Cabinet IR directory (repeatable)"]),
    also_renders(
        "--input-channel",
        "N",
        &["Captured input channel, 0-31 (default: 0)"],
    ),
    also_renders(
        "--interface-dbu",
        "DB",
        &[
            "Your interface's input level at 0 dBFS, in dBu, for the",
            "model's input calibration ({min_dbu} to {max_dbu}, default: {dbu})",
        ],
    ),
    also_renders(
        "--layers",
        "N",
        &[
            "Play the first N layers of the model only, or all (the",
            "default); also with --bench",
        ],
    ),
    live(
        "--transfer",
        "MODE",
        &[
            "How blocks go to and from the card: rw (default) or",
            "mmap; a card that refuses mmap gets rw",
        ],
    ),
    live("--list-devices", "", &["List ALSA cards and hw: PCMs"]),
    live("--check", "", &["Startup check (does not start the UI)"]),
    live(
        "--json",
        "",
        &["With --check, print the report as JSON on stdout"],
    ),
    live(
        "--no-rt",
        "",
        &["Run without real-time scheduling (SCHED_FIFO)"],
    ),
    live(
        "--rt-hardening",
        "",
        &[
            "Real-time hardening through the engine: audio core",
            "selection and pinning, PM QoS, transparent huge pages off",
        ],
    ),
    live(
        "--hardening",
        "MODE",
        &[
            "When to apply it: auto (default: when a CPU is isolated",
            "with isolcpus=), on (same as --rt-hardening) or off",
        ],
    ),
    live(
        "--cpu-sleep",
        "MODE",
        &[
            "With hardening, how deep the CPUs may sleep between",
            "blocks: none, light (default) or deep",
        ],
    ),
    live(
        "--rt-cpu",
        "N",
        &[
            "Pin the audio thread to CPU N instead of letting the",
            "engine choose one (not with --hardening off)",
        ],
    ),
    live(
        "--headless",
        "",
        &["Run the session without the interface; stop with Ctrl-C"],
    ),
    live(
        "--duration",
        "N",
        &["With --headless, stop after N seconds (1-86400)"],
    ),
    live(
        "--find-settings",
        "",
        &[
            "Find the smallest period your card keeps, then offer to",
            "save it (needs the card, 5 to 15 minutes)",
        ],
    ),
    live(
        "--measure-latency",
        "",
        &[
            "Measure the latency from input 1 to output 1, with two",
            "cables (needs the card, about a minute)",
        ],
    ),
    live(
        "--rt-priority",
        "N",
        &["SCHED_FIFO priority (1-99, default: {priority})"],
    ),
    live("--metrics", "", &["Enable per-stage timers"]),
    live(
        "--metrics-json",
        "PATH",
        &[
            "Enable timers and write a JSON snapshot",
            "(implies --metrics)",
        ],
    ),
    live(
        "--trace",
        "PATH",
        &["Record when each stage of each block ends, as TSV"],
    ),
    live(
        "--trace-seconds",
        "N",
        &[
            "How long --trace records (1-300, default: 10); at most",
            "64 MiB of trace: longer is refused at small periods",
        ],
    ),
    live(
        "--trace-report",
        "PATH",
        &["Print the summary of a --trace file"],
    ),
    live(
        "--trace-export",
        "PATH",
        &["Write a --trace file as Perfetto JSON to stdout"],
    ),
    also_renders(
        "--engine-log",
        "LEVEL",
        &[
            "Show what NeuralAmpModeler-rs reports: error, warn, info",
            "or debug; in the Log of the interface, or on stderr",
        ],
    ),
    live(
        "--convert-namb",
        "PATH",
        &["Write the .nam model PATH as a .namb file next to it"],
    ),
    live(
        "--namb-layout",
        "NAME",
        &[
            "Order of the weights in that file: original (default),",
            "lstm or wavenet, each for one kind of model",
        ],
    ),
    live(
        "--bench",
        "",
        &["Offline benchmark, no audio device needed"],
    ),
    live(
        "--bench-json",
        "PATH",
        &["Write the benchmark result as JSON (implies --bench)"],
    ),
    live(
        "--bench-cpu",
        "N",
        &["Run the benchmark on CPU N instead of the audio core"],
    ),
    also_renders(
        "--render-wav",
        "IN OUT",
        &[
            "Process the WAV file IN through the same chain as a",
            "session and write OUT (32-bit float, mono); no audio",
            "device needed",
        ],
    ),
    also_renders(
        "--preset",
        "NAME",
        &["With --render-wav, start from a saved preset"],
    ),
    also_renders(
        "--raw-model-gains",
        "",
        &[
            "With --render-wav, leave out the model's input",
            "calibration and output normalization",
        ],
    ),
];

pub(crate) fn find(name: &str) -> Option<&'static CliOption> {
    CLI_OPTIONS.iter().find(|option| option.name == name)
}

/// The options as `--help` lists them.
pub(crate) fn options_help() -> String {
    let mut text = String::new();
    for option in CLI_OPTIONS {
        push_help(&mut text, option.name, option.value, option.help);
    }
    push_help(&mut text, "-h, --help", "", &["Show this help"]);
    push_help(&mut text, "-V, --version", "", &["Show the version"]);
    text.replace("{period}", &DEFAULT_PERIOD.to_string())
        .replace("{max_period}", &MAX_BLOCK_LENGTH.to_string())
        .replace("{buffer}", &DEFAULT_BUFFER.to_string())
        .replace("{rate}", &DEFAULT_RATE.to_string())
        .replace("{priority}", &DEFAULT_RT_PRIORITY.to_string())
        .replace("{min_dbu}", &MIN_INTERFACE_DBU.to_string())
        .replace("{max_dbu}", &MAX_INTERFACE_DBU.to_string())
        .replace("{dbu}", &DEFAULT_INTERFACE_DBU.to_string())
}

fn push_help(text: &mut String, name: &str, value: &str, help: &[&str]) {
    let mut first = format!("  {name} {value}");
    for line in help {
        text.push_str(&format!("{first:<HELP_COLUMN$}{line}\n"));
        first.clear();
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;
    use crate::cli::parse_from;

    /// Whatever else is wrong with the arguments, the parser knows the option
    /// and takes the values its help announces, no more.
    #[test]
    fn the_parser_knows_every_option_and_its_values() {
        for option in CLI_OPTIONS {
            let word = match option.name {
                "--transfer" => "mmap",
                "--hardening" => "auto",
                "--cpu-sleep" => "deep",
                "--engine-log" => "info",
                "--namb-layout" => "original",
                _ => "1",
            };
            let values = option.value.split_whitespace().map(|_| word);
            let all = [option.name].into_iter().chain(values).chain(["--last"]);
            let error = parse_from(all.map(OsString::from)).expect_err(option.name);
            let expected = "Invalid option: unknown option \"--last\" (see --help)";
            assert_eq!(error.to_string(), expected, "{}", option.name);
        }
    }

    #[test]
    fn every_line_of_the_help_fits_and_lines_up() {
        let help = options_help();
        assert!(!help.contains(['{', '}']), "{help}");
        for line in help.lines() {
            assert!(line.chars().count() <= 80, "{line}");
            let (first, text) = line.split_at(HELP_COLUMN);
            assert!(first.ends_with(' ') && !text.starts_with(' '), "{line}");
        }
    }
}
