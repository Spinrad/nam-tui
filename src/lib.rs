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
mod device_spec;
mod error;
mod ipc;
mod irs;
mod metrics;
mod models;
mod nam;
mod rt;
mod settings;
mod shared;
mod system;
mod telemetry;
mod text;
mod ui;
mod version;

pub use alloc_audit::{allocations, deallocations, enter_audio, leave_audio};
pub use alsa::devices::{enumerate_cards, format_listing, CardInfo, DeviceInfo};
pub use alsa::{install_error_handler, ErrorHandlerGuard};
pub use audio::duplex::Duplex;
pub use audio::run_engine;
pub use bench::run as run_bench;
pub use check::run as run_check;
pub use cli::{
    detect_help_or_version, help_text, parse_from_with_base, validate_rt_cpu_flags, Config, Mode,
    ParseOutcome,
};
pub use error::{AppError, Result};
pub use ipc::ModelPath;
pub use metrics::write_snapshot;
pub use models::{absolute_model_path, first_available_model};
pub use nam::model::FixedText;
pub use nam::{
    spawn_loader, stop_loader, LoadKind, LoadOutcome, LoadRequest, LoadedNam, ModelFacts,
};
pub use rt::{allowed_cpus, remember_original_affinity, validate_rt_cpu};
pub use settings::Settings;
pub use shared::{
    lock, split_queues, AudioQueues, Controls, EngineConfig, EngineShared, LoaderQueues, UiQueues,
};
pub use telemetry::{EngineState, Percentiles, SharedText, Telemetry};
pub use text::clean_text;
pub use ui::{run as run_ui, UiSession};
pub use version::display;
