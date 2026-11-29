//! nam-tui: a small, specialized ALSA host using NeuralAmpModeler-rs.

#![deny(clippy::undocumented_unsafe_blocks)]
#![deny(unsafe_op_in_unsafe_fn)]

#[global_allocator]
static GLOBAL_ALLOCATOR: alloc_audit::TrackingAllocator = alloc_audit::TrackingAllocator;

pub mod alloc_audit;
pub mod alsa;
pub mod audio;
pub mod bench;
pub mod check;
pub mod cli;
pub mod error;
pub mod ipc;
pub mod irs;
pub mod metrics;
pub mod models;
pub mod nam;
pub mod rt;
pub mod settings;
pub mod shared;
pub mod system;
pub mod telemetry;
pub mod ui;
pub mod version;
