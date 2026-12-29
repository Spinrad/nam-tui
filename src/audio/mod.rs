//! Audio modules: DSP, ALSA duplex, buffers and the real-time engine.
use crate::alsa::pcm::PcmError;
use crate::error::AppError;

pub mod align;
pub mod buffers;
pub mod cab;
pub(crate) mod card;
pub mod convert;
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub mod dsp;
pub mod duplex;
pub mod engine;
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub mod gate;
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub mod noise;
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub mod output;
pub mod probe;
pub mod rate_check;
pub mod trace;

pub const MAX_BLOCK: u32 = 1024;
/// Model buffers must cover the largest ALSA block, resampled for a model at
/// 176.4 kHz.
pub const MAX_MODEL_BLOCK: u32 = MAX_BLOCK * 4;

pub use engine::{run_engine, run_engine_with_probe};

/// Errors produced by the session loop.
///
/// Every variant is built on the audio thread, so none of them allocates; the
/// message is only produced by the [`AppError`] conversion, which runs after
/// the thread has left SCHED_FIFO.
#[derive(Debug, Clone)]
pub enum LoopError {
    Pcm(PcmError),
    Disconnected,
    BufferTooSmall,
}

impl From<LoopError> for AppError {
    fn from(error: LoopError) -> Self {
        match error {
            LoopError::Pcm(error) => AppError::from(error),
            LoopError::Disconnected => AppError::Audio("audio device disconnected".to_string()),
            LoopError::BufferTooSmall => AppError::Audio("conversion buffer too small".to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alsa::pcm::PcmError;
    use crate::error::AppError;

    #[test]
    fn loop_error_is_built_without_allocating() {
        crate::alloc_audit::enter_audio();
        let before = crate::alloc_audit::allocations();
        let disconnected = LoopError::Disconnected;
        let buffer = LoopError::BufferTooSmall;
        let pcm = LoopError::Pcm(PcmError::new("reading PCM", -libc::EPIPE));
        let after = crate::alloc_audit::allocations();
        std::hint::black_box((disconnected, buffer, pcm));
        crate::alloc_audit::leave_audio();
        assert_eq!(
            after,
            before,
            "LoopError allocated {} time(s)",
            after - before
        );
    }

    #[test]
    fn loop_error_converts_to_the_same_app_errors() {
        assert_eq!(
            AppError::from(LoopError::Disconnected).to_string(),
            AppError::Audio("audio device disconnected".to_string()).to_string()
        );
        assert_eq!(
            AppError::from(LoopError::BufferTooSmall).to_string(),
            AppError::Audio("conversion buffer too small".to_string()).to_string()
        );
        let pcm = PcmError::new("reading PCM", -libc::EPIPE);
        assert_eq!(
            AppError::from(LoopError::Pcm(pcm.clone())).to_string(),
            AppError::from(pcm).to_string()
        );
    }
}
