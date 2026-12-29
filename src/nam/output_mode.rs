//! What the output gain of a model is computed for.

use std::fmt;

use neural_amp_modeler_rs::dsp::calibration::OutputMode as EngineOutputMode;

/// The modes of NeuralAmpModeler-rs, and ours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum OutputMode {
    /// The model's own level.
    Raw = 0,
    /// The same loudness for every model, from the figure in its file.
    Normalized = 1,
    /// The level the captured gear put out.
    Calibrated = 2,
    /// The same loudness for every model, measured when it loads.
    Measured = 3,
}

impl OutputMode {
    pub const fn from_u32(value: u32) -> Self {
        match value {
            0 => Self::Raw,
            2 => Self::Calibrated,
            3 => Self::Measured,
            _ => Self::Normalized,
        }
    }

    pub const fn to_u32(self) -> u32 {
        self as u32
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "Raw",
            Self::Normalized => "Normalized (NAM-RS)",
            Self::Calibrated => "Calibrated",
            Self::Measured => "Normalized (NAM-TUI)",
        }
    }

    /// The mode the engine computes the gain with.  It leaves the gain of
    /// `Measured` to us.
    pub(super) const fn engine(self) -> EngineOutputMode {
        match self {
            Self::Raw | Self::Measured => EngineOutputMode::Raw,
            Self::Normalized => EngineOutputMode::Normalized,
            Self::Calibrated => EngineOutputMode::Calibrated,
        }
    }
}

impl fmt::Display for OutputMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
