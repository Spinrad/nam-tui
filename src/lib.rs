//! nam-tui: a small, specialized ALSA host using NeuralAmpModeler-rs.

#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(unsafe_op_in_unsafe_fn)]

#[global_allocator]
static GLOBAL_ALLOCATOR: alloc_audit::TrackingAllocator = alloc_audit::TrackingAllocator;

mod alloc_audit;
mod alsa;
mod audio;
mod bench;
mod check;
mod cli;
mod cli_options;
mod device_spec;
mod engine_log;
mod error;
mod find_settings;
mod headless;
mod ipc;
mod irs;
pub mod measure_latency;
mod metrics;
mod models;
mod nam;
#[cfg(test)]
mod options;
mod panic_hook;
pub mod render;
mod render_cli;
mod rt;
mod settings;
mod shared;
mod system;
mod telemetry;
mod text;
mod ui;
mod version;
pub mod wav;

pub use alloc_audit::{allocations, deallocations, enter_audio, leave_audio};
pub use alsa::devices::{enumerate_cards, format_listing, CardInfo, DeviceInfo};
pub use alsa::pcm::Transfer;
pub use alsa::{install_error_handler, ErrorHandlerGuard};
pub use audio::duplex::Duplex;
pub use audio::probe::{LatencyProbe, LatencyProbeSettings, NoProbe, Probe};
pub use audio::trace::{
    parse_trace, perfetto_json, trace_capacity, trace_summary, trace_tsv, write_tsv, Clock,
    Interval, MonotonicClock, NoTrace, RingTrace, Slot, Stage, StageStats, StopReason,
    TraceCapacity, TraceHeader, TraceParseError, TraceParseErrorKind, TraceRow, TraceState,
    TraceStateCell, Tracer, STAGE_STATS_CLOCK_READS, TRACE_LIMIT_BYTES,
};
pub use audio::{run_engine, run_engine_with_probe};
pub use bench::run as run_bench;
pub use check::{run as run_check, CheckInputs};
pub use cli::{
    detect_help_or_version, detect_standalone, help_text, parse_from_with_base,
    validate_cpu_sleep_flag, validate_rt_cpu_flags, CliOverrides, Config, Mode, ParseOutcome,
};
pub use engine_log::{start as start_engine_log, EngineLog};
pub use error::{AppError, Result};
pub use find_settings::{
    check_command_line_ir, load_ir, prepare_controls as prepare_find_settings_controls,
    run as run_find_settings,
};
pub use headless::{block_signals, run as run_headless, wait_for_signal};
pub use ipc::ModelPath;
pub use measure_latency::{
    analyze, MeasureError, Measurement, PassResult, MIN_ACCEPTED, PULSES_PER_PASS,
};
pub use metrics::write_snapshot;
pub use models::{absolute_model_path, first_available_model};
pub use nam::convert::to_namb as convert_to_namb;
pub use nam::model::FixedText;
pub use nam::{
    spawn_loader, stop_loader, LoadKind, LoadOutcome, LoadRequest, LoadedNam, ModelFacts,
    OutputMode,
};
pub use panic_hook::{
    captured_panic, install_panic_hook, panic_action, print_captured_panic, PanicAction,
};
pub use render_cli::{load_render_preset, render_base, run as run_render_wav};
pub use rt::{allowed_cpus, apply_rt_cpu, remember_original_affinity, validate_rt_cpu, Hardening};
pub use settings::Settings;
pub use shared::{
    lock, split_queues, AudioQueues, Controls, EngineConfig, EngineShared, LoaderQueues, UiQueues,
};
pub use system::collect::SysRoot;
pub use telemetry::{EngineState, Percentiles, SharedText, Telemetry};
pub use text::clean_text;
pub use ui::{quit_on_signals, run as run_ui, UiSession};
pub use version::display;
