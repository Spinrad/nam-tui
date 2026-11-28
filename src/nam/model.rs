//! Model messages shared by the off-RT loader and the audio thread.

use neural_amp_modeler_rs::dsp::oversample::OversampleEngine;
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::models::StaticModel;

use crate::ipc::ModelPath;

pub const MESSAGE_MAX: usize = 256;

#[derive(Clone, Copy)]
pub struct FixedText {
    bytes: [u8; MESSAGE_MAX],
    len: u16,
}

impl FixedText {
    pub fn from_text(value: &str) -> Self {
        let source = value.as_bytes();
        let length = source.len().min(MESSAGE_MAX);
        let mut bytes = [0u8; MESSAGE_MAX];
        bytes[..length].copy_from_slice(&source[..length]);
        Self {
            bytes,
            len: length as u16,
        }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn display(&self) -> String {
        String::from_utf8_lossy(self.as_bytes()).into_owned()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadKind {
    /// Explicit model selection from the UI or command line.
    User,
    /// Reload of the same model to apply a quality-scale change.
    Quality,
}

#[derive(Clone, Copy)]
pub struct LoadRequest {
    pub path: ModelPath,
    pub quality: f32,
    pub kind: LoadKind,
}

impl LoadedNam {
    pub fn oversample_latency(&self, factor: u8) -> u32 {
        match factor {
            1 => self.os_x2.latency_samples() as u32,
            2 => self.os_x4.latency_samples() as u32,
            _ => 0,
        }
    }
}

/// Distinguishes a specialized compile-time kernel from a dynamic fallback.
pub fn dispatch_profile(model: &StaticModel) -> &'static str {
    match model {
        StaticModel::WavenetA2Dyn(_)
        | StaticModel::WavenetA2Cascade(_)
        | StaticModel::WavenetDyn(_)
        | StaticModel::LstmDyn(_) => "dyn",
        _ => "specialized",
    }
}

pub struct LoadedNam {
    pub model: Box<StaticModel>,
    /// Native model rate.  Equal to the host rate when no resampling is needed.
    pub sample_rate: u32,
    /// Host-rate to model-rate conversion pair, built off-RT.
    pub resampler: Option<NamResampler>,
    /// Per-model oversampling engines.  They carry the filter history of this
    /// model only and are retired with it.
    pub os_x2: Box<OversampleEngine>,
    pub os_x4: Box<OversampleEngine>,
    /// Last oversampling factor used by this model (0 = bypass).
    pub os_factor: u8,
    /// Preallocated carry between output-resampler calls.
    pub resample_carry: Vec<f32>,

    pub resample_carry_len: usize,
    pub path: ModelPath,
    pub quality: f32,
    pub input_mult_adj: f32,
    pub output_mult_adj: f32,
    pub architecture: String,
    pub topology: String,
    pub dispatch_profile: &'static str,
    /// True only when the loaded model has a native quality container and the
    /// quality value was applied off the real-time thread.
    pub supports_quality: bool,
    /// Measured steady-state inference cost, in nanoseconds per sample.
    pub cost_ns_per_sample: f32,
    /// Preformatted metadata for the UI (rate, memory, loudness, levels).
    pub details: String,
}

// The failure variant carries a fixed-size path and message so that handling
// a failure never allocates or frees on the audio thread.
#[allow(clippy::large_enum_variant)]
pub enum LoadOutcome {
    Loaded(Box<LoadedNam>),
    Failed { kind: LoadKind, message: FixedText },
}

impl LoadOutcome {
    pub fn failed(kind: LoadKind, message: &str) -> Self {
        Self::Failed {
            kind,
            message: FixedText::from_text(message),
        }
    }
}
