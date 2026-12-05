//! Model messages shared by the off-RT loader and the audio thread.

use neural_amp_modeler_rs::dsp::oversample::OversampleEngine;
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::models::StaticModel;

use crate::ipc::ModelPath;

#[cfg(test)]
use neural_amp_modeler_rs::dsp::oversample::OversampleFactor;
#[cfg(test)]
use neural_amp_modeler_rs::models::NamModel;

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

/// Builds the common test model; callers override only what varies.
#[cfg(test)]
impl LoadedNam {
    pub(crate) fn for_test(
        mut model: Box<StaticModel>,
        sample_rate: u32,
        max_block: Option<usize>,
        path: &std::path::Path,
    ) -> Self {
        if let Some(max_block) = max_block {
            model.set_max_buffer_size(max_block).expect("max buffer");
            model.reset(sample_rate, max_block).expect("reset");
        }
        Self {
            model,
            sample_rate,
            resampler: None,
            os_x2: Box::new(OversampleEngine::new(OversampleFactor::X2, 1024).expect("x2")),
            os_x4: Box::new(OversampleEngine::new(OversampleFactor::X4, 1024).expect("x4")),
            os_factor: 0,
            resample_carry: Vec::new(),
            resample_carry_len: 0,
            path: ModelPath::from_path(path).expect("path"),
            quality: 1.0,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            architecture: "Linear".to_string(),
            topology: "test".to_string(),
            dispatch_profile: "specialized",
            supports_quality: false,
            cost_ns_per_sample: 0.0,
            facts: ModelFacts::empty(),
        }
    }

    pub(crate) fn with_os_window(mut self, window: usize) -> Self {
        self.os_x2 = Box::new(OversampleEngine::new(OversampleFactor::X2, window).expect("x2"));
        self.os_x4 = Box::new(OversampleEngine::new(OversampleFactor::X4, window).expect("x4"));
        self
    }

    pub(crate) fn with_resampler(mut self, resampler: NamResampler) -> Self {
        self.resampler = Some(resampler);
        self
    }

    pub(crate) fn with_resample_carry(mut self, len: usize) -> Self {
        self.resample_carry = vec![0.0; len];
        self
    }

    pub(crate) fn with_architecture(mut self, architecture: String) -> Self {
        self.architecture = architecture;
        self
    }

    pub(crate) fn with_topology(mut self, topology: &str) -> Self {
        self.topology = topology.to_string();
        self
    }

    pub(crate) fn with_dispatch_profile(mut self, dispatch_profile: &'static str) -> Self {
        self.dispatch_profile = dispatch_profile;
        self
    }

    pub(crate) fn with_calibration(mut self, input_mult_adj: f32, output_mult_adj: f32) -> Self {
        self.input_mult_adj = input_mult_adj;
        self.output_mult_adj = output_mult_adj;
        self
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

/// The declared part of a model's metadata, built from `NamMetadata`.
#[derive(Clone, Copy)]
pub struct DeclaredFacts {
    pub has_metadata: bool,
    pub name: FixedText,
    pub author: FixedText,
    pub gear: FixedText,
    pub kind: FixedText,
    pub date: FixedText,
    pub input_dbu: Option<f32>,
    pub output_dbu: Option<f32>,
    pub loudness: Option<f32>,
    pub training_esr: Option<f32>,
}

/// Facts about the loaded model, copied into fixed-size storage off the audio
/// thread and published to telemetry without allocating.
#[derive(Clone, Copy)]
pub struct ModelFacts {
    pub has_metadata: bool,
    pub name: FixedText,
    pub author: FixedText,
    pub gear: FixedText,
    pub kind: FixedText,
    pub date: FixedText,
    pub input_dbu: Option<f32>,
    pub output_dbu: Option<f32>,
    pub loudness: Option<f32>,
    pub training_esr: Option<f32>,
    pub file_name: FixedText,
    pub format: FixedText,
    /// Number of breakpoints (quality transition points).
    pub quality_steps: u8,
    /// Number of discrete qualities: breakpoints + 1, 0 when fixed.
    pub quality_count: u8,
    pub memory_bytes: u64,
    pub input_mult_adj: f32,
    pub output_mult_adj: f32,
}

impl ModelFacts {
    #[cfg(test)]
    pub fn empty() -> Self {
        Self {
            has_metadata: false,
            name: FixedText::from_text(""),
            author: FixedText::from_text(""),
            gear: FixedText::from_text(""),
            kind: FixedText::from_text(""),
            date: FixedText::from_text(""),
            input_dbu: None,
            output_dbu: None,
            loudness: None,
            training_esr: None,
            file_name: FixedText::from_text(""),
            format: FixedText::from_text(""),
            quality_steps: 0,
            quality_count: 0,
            memory_bytes: 0,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
        }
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
    /// Facts built by the loader and published to the UI.
    pub facts: ModelFacts,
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
