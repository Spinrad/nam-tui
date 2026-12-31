//! Model messages shared by the off-RT loader and the audio thread.

use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::dsp::oversample::{OversampleFactor, SriModelBank};
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::models::{NamModel, StaticModel};

use crate::ipc::ModelPath;
use crate::nam::OutputMode;

pub const MESSAGE_MAX: usize = 256;
/// The fade of the engine from one size of a model to another.
const QUALITY_FADE_MS: usize = 32;

#[derive(Clone, Copy)]
pub struct FixedText {
    bytes: [u8; MESSAGE_MAX],
    len: u16,
}

impl FixedText {
    pub fn from_text(value: &str) -> Self {
        let source = value.as_bytes();
        let mut length = source.len().min(MESSAGE_MAX);
        // Cut on a character boundary, not in the middle of a multi-byte
        // character: a partial sequence would display as a replacement
        // character.
        while !value.is_char_boundary(length) {
            length -= 1;
        }
        let mut bytes = [0u8; MESSAGE_MAX];
        bytes[..length].copy_from_slice(&source[..length]);
        Self {
            bytes,
            len: length as u16,
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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
    /// Reload of the same model to apply changed gain switches, interface
    /// level or oversampling.
    GainSwitches,
}

/// How the engine builds a model, apart from what the user hears change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadChoices {
    /// Resample with linear phase a model that is not at the session rate.
    pub linear_resampler: bool,
    /// Let the model settle on silence before it is heard.
    pub warm_up: bool,
    /// Measure what each size of the model costs, to change while it plays.
    pub live_quality: bool,
}

impl Default for LoadChoices {
    fn default() -> Self {
        Self {
            linear_resampler: false,
            warm_up: true,
            live_quality: false,
        }
    }
}

#[derive(Clone, Copy)]
pub struct LoadRequest {
    pub path: ModelPath,
    pub quality: f32,
    pub kind: LoadKind,
    pub calibrate_input: bool,
    pub output_mode: OutputMode,
    pub interface_dbu: f32,
    /// 0 = off, 1 = 2x, 2 = 4x.
    pub oversample: u8,
    /// How many layers of the model play, 0 being all of them.
    pub layers: u8,
    pub choices: LoadChoices,
}

impl LoadedNam {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn oversample_latency(&self) -> u32 {
        self.oversampled
            .as_ref()
            .map_or(0, |bank| bank.latency_samples() as u32)
    }

    /// The oversampling this model plays with: 0 = off, 1 = 2x, 2 = 4x.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn oversample(&self) -> u8 {
        match self.oversampled.as_ref().map(|bank| bank.factor()) {
            Some(OversampleFactor::X2) => 1,
            Some(OversampleFactor::X4) => 2,
            _ => 0,
        }
    }

    /// Host-frame latency of this model's rendered chain: the resampler when
    /// the model is resampled, the oversampling filters otherwise.  The
    /// loader never gives a model both.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn chain_latency(&self) -> u32 {
        if self.resampler.is_some() {
            self.resampler_latency_frames
        } else {
            self.oversample_latency()
        }
    }
}

/// The size that plays at this quality, among those of
/// [`LoadedNam::size_costs`].
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub(super) fn size_at(size_costs: &[(f64, f32)], quality: f32) -> Option<usize> {
    size_costs
        .iter()
        .position(|(end, _)| f64::from(quality) < *end)
}

/// What a change of quality did to the model that plays.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveChange {
    /// It is on its way to another size.
    Started,
    /// The same size plays at both qualities.
    SameSize,
    /// It has to be built again for that.
    NeedsLoad,
}

impl LoadedNam {
    /// Goes to another size on the audio thread.  The engine gets the new size
    /// ready a little in each block, then fades to it.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn change_quality(&mut self, quality: f32, rt_status: &RtStatusFlags) -> LiveChange {
        if !matches!(self.model.as_ref(), StaticModel::Container(_)) {
            return LiveChange::NeedsLoad;
        }
        let size = size_at(&self.size_costs, quality);
        let same_size = size == size_at(&self.size_costs, self.quality);
        self.quality = quality;
        if same_size {
            return LiveChange::SameSize;
        }
        match self.oversampled.as_mut() {
            Some(bank) => bank.set_slimmable_size(quality, Some(rt_status)),
            None => self.model.set_slimmable_size(quality, Some(rt_status)),
        }
        self.cost_ns_per_sample = size.map_or(0.0, |size| self.size_costs[size].1);
        LiveChange::Started
    }

    /// Host frames that such a change takes at most, during which two sizes of
    /// the model run.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn quality_change_frames(&self, host_rate: u32) -> usize {
        let settling = match self.model.as_ref() {
            StaticModel::Container(container) if self.model.prewarm_on_reset() => container
                .submodels()
                .iter()
                .map(|(_, size)| size.prewarm_samples())
                .max()
                .unwrap_or(0),
            _ => 0,
        };
        let rate = self.sample_rate.max(1) as usize;
        let fade = rate * QUALITY_FADE_MS / 1_000;
        (settling + fade) * host_rate as usize / rate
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
            resampler_latency_frames: 0,
            oversampled: None,
            resample_carry: Vec::new(),
            resample_carry_len: 0,
            path: ModelPath::from_path(path).expect("path"),
            quality: 1.0,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            calibrate_input: true,
            output_mode: OutputMode::Normalized,
            architecture: "Linear".to_string(),
            topology: "test".to_string(),
            dispatch_profile: "specialized",
            supports_quality: false,
            cost_ns_per_sample: 0.0,
            size_costs: Vec::new(),
            facts: ModelFacts::empty(),
        }
    }

    /// The same model oversampled, 1 = 2x or 2 = 4x, with copies read again from
    /// its file and prepared like the model of `for_test`.
    pub(crate) fn with_oversampling(mut self, oversample: u8) -> Self {
        let factor = match oversample {
            1 => OversampleFactor::X2,
            2 => OversampleFactor::X4,
            _ => return self,
        };
        let path = self.path.to_path_buf();
        let max_block = crate::audio::MAX_MODEL_BLOCK as usize;
        let copies = (0..factor.multiplier())
            .map(|_| {
                let system = neural_amp_modeler_rs::prelude::SystemSnapshot::capture();
                let mut model = neural_amp_modeler_rs::prelude::load_and_build_model(
                    &path,
                    &system,
                    false,
                    neural_amp_modeler_rs::prelude::LoadOptions::default(),
                )
                .expect("copy")
                .model_l
                .take()
                .expect("mono model");
                model.set_max_buffer_size(max_block).expect("max buffer");
                model.reset(self.sample_rate, max_block).expect("reset");
                *model
            })
            .collect();
        let bank = SriModelBank::from_models(factor, max_block, copies).expect("bank");
        self.oversampled = Some(Box::new(bank));
        self
    }

    pub(crate) fn with_resampler(mut self, resampler: NamResampler, latency_frames: u32) -> Self {
        self.resampler = Some(resampler);
        self.resampler_latency_frames = latency_frames;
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

/// The delay the NAM trainer removed from the capture before training, as the
/// file records it under `metadata.training.data.latency`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrainingDelay {
    #[default]
    NotDeclared,
    NotDetected,
    Calibrated(i64),
    Manual(i64),
}

/// The trainer's warnings about a calibrated or manually set training delay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TrainingDelayWarnings {
    pub disagreement_too_high: bool,
    pub matches_lookahead: bool,
}

impl TrainingDelay {
    /// Telemetry tag for this variant.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub(crate) fn tag(self) -> u8 {
        match self {
            Self::NotDeclared => 0,
            Self::NotDetected => 1,
            Self::Calibrated(_) => 2,
            Self::Manual(_) => 3,
        }
    }

    /// Sample count carried by a declared delay; 0 for the other variants.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub(crate) fn samples(self) -> i64 {
        match self {
            Self::Calibrated(samples) | Self::Manual(samples) => samples,
            Self::NotDeclared | Self::NotDetected => 0,
        }
    }

    /// Rebuilds the variant from its telemetry tag and sample count.
    pub(crate) fn from_telemetry(tag: u8, samples: i64) -> Self {
        match tag {
            1 => Self::NotDetected,
            2 => Self::Calibrated(samples),
            3 => Self::Manual(samples),
            _ => Self::NotDeclared,
        }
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
    pub training_delay: TrainingDelay,
    pub training_delay_warnings: TrainingDelayWarnings,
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
    pub training_delay: TrainingDelay,
    pub training_delay_warnings: TrainingDelayWarnings,
    pub file_name: FixedText,
    pub format: FixedText,
    /// True when the file declares no sample rate: NeuralAmpModeler-rs assumes 48 kHz.
    pub rate_assumed: bool,
    /// Number of breakpoints (quality transition points).
    pub quality_steps: u8,
    /// Number of discrete qualities: breakpoints + 1, 0 when fixed.
    pub quality_count: u8,
    pub input_mult_adj: f32,
    pub output_mult_adj: f32,
    /// True when the input calibration gain was applied at load.
    pub calibrate_input: bool,
    /// What the output gain was computed for at load.
    pub output_mode: OutputMode,
    /// Only for [`OutputMode::Measured`], and only if the model makes a sound.
    /// In dB, behind the input gain.
    pub measured_loudness: Option<f32>,
    /// The oversampling asked for at load.  A linear or resampled model plays
    /// without it.
    pub oversample: u8,
    /// The layers asked for at load, 0 being all of them.
    pub layers: u8,
    /// The resampler asked for at load.  A model at the session rate plays
    /// without any.
    pub linear_resampler: bool,
    /// How many layers the whole model has, 0 when it cannot play fewer.
    pub layer_count: u8,
    /// What the model takes, with its oversampled copies.
    pub memory_bytes: u64,
    /// Interface level the input calibration was requested for.
    pub interface_dbu: f32,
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
            training_delay: TrainingDelay::NotDeclared,
            training_delay_warnings: TrainingDelayWarnings::default(),
            file_name: FixedText::from_text(""),
            format: FixedText::from_text(""),
            rate_assumed: false,
            quality_steps: 0,
            quality_count: 0,
            input_mult_adj: 1.0,
            output_mult_adj: 1.0,
            calibrate_input: false,
            output_mode: OutputMode::Raw,
            measured_loudness: None,
            oversample: 0,
            layers: 0,
            linear_resampler: false,
            layer_count: 0,
            memory_bytes: 0,
            interface_dbu: crate::nam::DEFAULT_INTERFACE_DBU,
        }
    }
}

pub struct LoadedNam {
    pub model: Box<StaticModel>,
    /// Native model rate.  Equal to the host rate when no resampling is needed.
    pub sample_rate: u32,
    /// Host-rate to model-rate conversion pair, built off-RT.
    pub resampler: Option<NamResampler>,
    /// Measured guitar-band delay of the resampler round trip, in host frames.
    /// Zero when no resampler is active.
    pub resampler_latency_frames: u32,
    /// Two or four more copies of the model, which play in its place when it is
    /// oversampled.  Each keeps the rate the model learned.
    pub oversampled: Option<Box<SriModelBank>>,
    /// Preallocated carry between output-resampler calls.
    pub resample_carry: Vec<f32>,

    pub resample_carry_len: usize,
    pub path: ModelPath,
    pub quality: f32,
    pub input_mult_adj: f32,
    pub output_mult_adj: f32,
    /// True when the input calibration gain was applied at load.
    pub calibrate_input: bool,
    /// What the output gain was computed for at load.
    pub output_mode: OutputMode,
    pub architecture: String,
    pub topology: String,
    pub dispatch_profile: &'static str,
    /// True only when the loaded model has a native quality container and the
    /// quality value was applied off the real-time thread.
    pub supports_quality: bool,
    /// Measured steady-state inference cost, in nanoseconds per sample.
    pub cost_ns_per_sample: f32,
    /// The cost of each size of a model that holds several, with the quality it
    /// ends below; 0 when it was not measured.
    pub size_costs: Vec<(f64, f32)>,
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

#[cfg(test)]
mod training_delay_tests {
    use super::{TrainingDelay, TrainingDelayWarnings};

    #[test]
    fn telemetry_tags_are_stable() {
        assert_eq!(TrainingDelay::NotDeclared.tag(), 0);
        assert_eq!(TrainingDelay::NotDeclared.samples(), 0);
        assert_eq!(TrainingDelay::NotDetected.tag(), 1);
        assert_eq!(TrainingDelay::NotDetected.samples(), 0);
        assert_eq!(TrainingDelay::Calibrated(-17).tag(), 2);
        assert_eq!(TrainingDelay::Calibrated(-17).samples(), -17);
        assert_eq!(TrainingDelay::Manual(12).tag(), 3);
        assert_eq!(TrainingDelay::Manual(12).samples(), 12);
    }

    #[test]
    fn telemetry_round_trip_keeps_the_variant_and_the_sign() {
        for delay in [
            TrainingDelay::NotDeclared,
            TrainingDelay::NotDetected,
            TrainingDelay::Calibrated(-17),
            TrainingDelay::Manual(-3),
            TrainingDelay::Calibrated(0),
            TrainingDelay::Manual(i64::MIN),
            TrainingDelay::Calibrated(i64::MAX),
        ] {
            assert_eq!(
                TrainingDelay::from_telemetry(delay.tag(), delay.samples()),
                delay
            );
        }
        assert_eq!(
            TrainingDelay::from_telemetry(9, 42),
            TrainingDelay::NotDeclared
        );
    }

    #[test]
    fn warnings_default_to_false() {
        assert_eq!(
            TrainingDelayWarnings::default(),
            TrainingDelayWarnings {
                disagreement_too_high: false,
                matches_lookahead: false,
            }
        );
    }
}

#[cfg(test)]
mod fixed_text_tests {
    use super::{FixedText, MESSAGE_MAX};

    #[test]
    fn cut_keeps_whole_characters() {
        let mut text = "a".repeat(MESSAGE_MAX - 1);
        text.push('€'); // three bytes, so the 256-byte cut would split it
        let fixed = FixedText::from_text(&text);
        assert_eq!(fixed.as_bytes(), "a".repeat(MESSAGE_MAX - 1).as_bytes());
        assert!(fixed.as_bytes().len() < MESSAGE_MAX);
        assert!(std::str::from_utf8(fixed.as_bytes()).is_ok());
        assert!(!fixed.display().contains('\u{fffd}'));
        assert_eq!(fixed.display(), "a".repeat(MESSAGE_MAX - 1));
    }

    #[test]
    fn short_text_is_unchanged() {
        let text = "Test Model — Microtubes 900 v2";
        let fixed = FixedText::from_text(text);
        assert_eq!(fixed.as_bytes(), text.as_bytes());
        assert_eq!(fixed.display(), text);
    }
}
