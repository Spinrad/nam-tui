//! Lazy metadata preview for the model selector.
//!
//! The read runs on the UI thread, as measured in the manual timing test; the
//! cache and the size limit keep that cost bounded to the selected file.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use neural_amp_modeler_rs::loader::{peek_metadata, LoadError, DEFAULT_METADATA_PEEK_BYTES};

use crate::nam::convert::Fillers;
use crate::nam::loader::declared_facts;
use crate::nam::model::DeclaredFacts;
use crate::ui::App;

pub(super) const FILTER_HEIGHT: u16 = 2;
pub(super) const HELP_HEIGHT: u16 = 2;
pub(super) const MIN_LIST_ROWS: u16 = 10;
pub(super) const PREVIEW_MAX_BYTES: u64 = 8 * 1024 * 1024;

pub(super) enum PreviewResult {
    Declared(Box<DeclaredFacts>),
    TooLarge,
    Error,
}

pub(super) struct PreviewEntry {
    pub(super) size: u64,
    pub(super) modified: Option<SystemTime>,
    pub(super) result: PreviewResult,
}

/// Returns the table height when the preview sits beside the table, or None
/// when there is no room for it; the selector then puts the preview below.
pub(super) fn table_height_with_preview(inner_height: u16, preview_lines: u16) -> Option<u16> {
    let reserved = FILTER_HEIGHT + HELP_HEIGHT + 1 + preview_lines;
    let table_height = inner_height.checked_sub(reserved)?;
    (table_height > MIN_LIST_ROWS).then_some(table_height)
}

pub(super) fn table_height_without_preview(inner_height: u16) -> u16 {
    inner_height.saturating_sub(FILTER_HEIGHT + HELP_HEIGHT)
}

impl App {
    /// Reads and caches the declared metadata of the selected model.  The
    /// cache is keyed by path and invalidated by size or modification time.
    /// A failed read is cached too, so an unreadable file is not read again
    /// until another path is selected or the models are rescanned.
    pub(super) fn refresh_model_preview(&mut self) {
        let Some(index) = self.filtered.get(self.selected_model) else {
            return;
        };
        let path = self.models[*index].path.clone();
        if self
            .model_previews
            .get(&path)
            .is_some_and(|entry| matches!(entry.result, PreviewResult::Error))
        {
            return;
        }
        #[cfg(test)]
        {
            self.preview_metadata_reads += 1;
        }
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(_) => {
                let result = PreviewResult::Error;
                self.model_previews.insert(
                    path,
                    PreviewEntry {
                        size: 0,
                        modified: None,
                        result,
                    },
                );
                return;
            }
        };
        let size = metadata.len();
        let modified = metadata.modified().ok();
        if self
            .model_previews
            .get(&path)
            .is_some_and(|entry| entry.size == size && entry.modified == modified)
        {
            return;
        }
        let result = if size > PREVIEW_MAX_BYTES {
            PreviewResult::TooLarge
        } else {
            #[cfg(test)]
            {
                self.preview_reads += 1;
            }
            match peek_metadata(&path, DEFAULT_METADATA_PEEK_BYTES) {
                Ok(metadata) => {
                    let mut metadata = Some(metadata);
                    Fillers::read(&path).remove_from(&mut metadata);
                    PreviewResult::Declared(Box::new(declared_facts(metadata.as_ref())))
                }
                Err(LoadError::MetadataNotFound { .. }) => {
                    PreviewResult::Declared(Box::new(declared_facts(None)))
                }
                Err(_) => PreviewResult::Error,
            }
        };
        self.model_previews.insert(
            path,
            PreviewEntry {
                size,
                modified,
                result,
            },
        );
    }

    pub(super) fn preview_entry(&self, path: &Path) -> Option<&PreviewEntry> {
        self.model_previews.get(path)
    }

    pub(super) fn clear_model_previews(&mut self) {
        self.model_previews.clear();
    }

    pub(super) fn preview_path(&self) -> Option<&PathBuf> {
        self.filtered
            .get(self.selected_model)
            .map(|index| &self.models[*index].path)
    }
}
