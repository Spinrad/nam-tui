//! Audio modules: DSP, ALSA duplex, buffers and the real-time engine.
pub mod buffers;
pub mod cab;
pub mod convert;
pub mod dsp;
pub mod duplex;
pub mod engine;
pub mod gate;

pub const MAX_BLOCK: u32 = 1024;
/// Model buffers must cover 4x oversampling of the largest ALSA block.
pub const MAX_MODEL_BLOCK: u32 = MAX_BLOCK * 4;

pub use crate::shared::EngineConfig;
pub use engine::run_engine;
