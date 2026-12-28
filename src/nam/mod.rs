//! NAM model loading, model slots and the off-real-time loader.
pub mod loader;
pub mod manager;
pub mod model;

/// The interface input level at 0 dBFS that nam-rs assumes.
pub(crate) const DEFAULT_INTERFACE_DBU: f32 =
    neural_amp_modeler_rs::dsp::calibration::DEFAULT_CALIBRATION_DBU;
/// Bounds nam-rs accepts for the interface input level.
pub(crate) const MIN_INTERFACE_DBU: f32 =
    neural_amp_modeler_rs::dsp::calibration::MIN_CALIBRATION_DBU;
pub(crate) const MAX_INTERFACE_DBU: f32 =
    neural_amp_modeler_rs::dsp::calibration::MAX_CALIBRATION_DBU;

pub use loader::{spawn_loader, stop_loader};
pub use manager::ModelManager;
pub use neural_amp_modeler_rs::dsp::calibration::OutputMode;

pub use model::{LoadKind, LoadOutcome, LoadRequest, LoadedNam, ModelFacts};
