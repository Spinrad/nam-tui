//! Preallocated, cache-line-aligned audio buffers.

use std::ops::{Deref, DerefMut};

use crate::audio::gate::Gate;
use crate::audio::noise::NoiseMeter;
use crate::audio::output::{DcFilter, Limiter};
use crate::audio::{MAX_BLOCK, MAX_MODEL_BLOCK};

/// 32 channels at 1024 frames and 4 bytes per sample.
pub const MAX_RAW_BYTES: usize = MAX_BLOCK as usize * 32 * 4;
pub const MAX_BLOCK_FRAMES: usize = MAX_BLOCK as usize;

#[repr(align(64))]
pub struct AlignedF32<const N: usize>([f32; N]);

#[repr(align(64))]
pub struct AlignedBytes<const N: usize>([u8; N]);

impl<const N: usize> AlignedF32<N> {
    pub fn new() -> Self {
        Self([0.0; N])
    }
}

impl<const N: usize> Default for AlignedF32<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Deref for AlignedF32<N> {
    type Target = [f32; N];

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<const N: usize> DerefMut for AlignedF32<N> {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<const N: usize> AlignedBytes<N> {
    pub fn new() -> Self {
        Self([0; N])
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn as_slice(&self) -> &[u8] {
        &self.0
    }
}

impl<const N: usize> Default for AlignedBytes<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Deref for AlignedBytes<N> {
    type Target = [u8; N];

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<const N: usize> DerefMut for AlignedBytes<N> {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

pub type MonoBuffer = AlignedF32<MAX_BLOCK_FRAMES>;
pub type ResampleBuffer = AlignedF32<{ MAX_MODEL_BLOCK as usize }>;
pub type ResampleStage = AlignedF32<{ MAX_MODEL_BLOCK as usize + 512 }>;
pub type RawBuffer = AlignedBytes<MAX_RAW_BYTES>;

pub struct Buffers {
    pub capture_raw: Box<RawBuffer>,
    pub playback_raw: Box<RawBuffer>,
    pub silence: Box<RawBuffer>,
    /// Raw mono capture, used for the dry bypass path.
    pub input: Box<MonoBuffer>,
    /// Input after host gain and model calibration adjustment.
    pub model_input: Box<MonoBuffer>,
    /// Neural engine output, before host output gain.
    pub model_output: Box<MonoBuffer>,
    /// Outgoing model output during a crossfade.
    pub fade_output: Box<MonoBuffer>,
    /// Final mono signal sent to playback conversion.
    pub output: Box<MonoBuffer>,
    /// Input calibrated for the outgoing model during a crossfade.
    pub fade_input: Box<MonoBuffer>,
    /// Dry input delayed by the oversampling latency, for bypass alignment.
    pub bypass_dry: Box<MonoBuffer>,
    /// Host -> model-rate staging for the left/right mono duplicates.
    pub resample_l: Box<ResampleBuffer>,
    pub resample_r: Box<ResampleBuffer>,
    /// Model output more output-resampler carry before conversion.
    pub resample_stage: Box<ResampleStage>,
    /// Second host-rate buffer required by the mono resampler API.
    pub resample_host_r: Box<MonoBuffer>,
    /// The noise gate: its gains are buffers too, allocated with the others.
    pub gate: Box<Gate>,
    /// Sets its thresholds, on request.
    pub noise: NoiseMeter,
    /// The end of the chain, with buffers of its own.
    pub dc_filter: Box<DcFilter>,
    pub limiter: Box<Limiter>,
}

impl Buffers {
    pub fn new() -> Self {
        Self {
            capture_raw: Box::new(RawBuffer::new()),
            playback_raw: Box::new(RawBuffer::new()),
            silence: Box::new(RawBuffer::new()),
            input: Box::new(MonoBuffer::new()),
            model_input: Box::new(MonoBuffer::new()),
            model_output: Box::new(MonoBuffer::new()),
            fade_output: Box::new(MonoBuffer::new()),
            output: Box::new(MonoBuffer::new()),
            fade_input: Box::new(MonoBuffer::new()),
            bypass_dry: Box::new(MonoBuffer::new()),
            resample_l: Box::new(ResampleBuffer::new()),
            resample_r: Box::new(ResampleBuffer::new()),
            resample_stage: Box::new(ResampleStage::new()),
            resample_host_r: Box::new(MonoBuffer::new()),
            gate: Box::new(Gate::new()),
            noise: NoiseMeter::default(),
            dc_filter: Box::new(DcFilter::new()),
            limiter: Box::new(Limiter::new()),
        }
    }
}

impl Default for Buffers {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffers_are_aligned_and_sized() {
        let buffers = Buffers::new();
        assert_eq!(buffers.input.as_ptr() as usize % 64, 0);
        assert_eq!(buffers.model_input.as_ptr() as usize % 64, 0);
        assert_eq!(buffers.model_output.as_ptr() as usize % 64, 0);
        assert_eq!(buffers.fade_output.as_ptr() as usize % 64, 0);
        assert_eq!(buffers.fade_input.as_ptr() as usize % 64, 0);
        assert_eq!(buffers.output.as_ptr() as usize % 64, 0);
        assert_eq!(buffers.input.len(), MAX_BLOCK_FRAMES);
        assert_eq!(buffers.capture_raw.len(), MAX_RAW_BYTES);
    }

    #[test]
    fn deref_gives_plain_slices() {
        let mut buffer = MonoBuffer::new();
        buffer[0] = 1.0;
        buffer[1] = 2.0;
        assert_eq!(&buffer[..2], &[1.0, 2.0]);
        let mut bytes = RawBuffer::new();
        bytes[0] = 7;
        assert_eq!(bytes[0], 7);
    }
}
