//! NAM model loading, model slots and the off-real-time loader.
pub mod loader;
pub mod manager;
pub mod model;

pub use loader::{spawn_loader, stop_loader};
pub use manager::ModelManager;
pub use model::{LoadKind, LoadOutcome, LoadRequest, LoadedNam, ModelFacts};
