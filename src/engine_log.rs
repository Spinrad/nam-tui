//! The log of the engine, for `--engine-log`.
//!
//! The engine writes to it while it reads a file, builds a model or sets up the
//! machine, never while it plays.  It needs a lock and allocates, so it stays
//! off unless it is asked for.

use std::sync::Arc;

use log::LevelFilter;
use neural_amp_modeler_rs::common::diagnostics::logger::{HostLogFn, LoggerConfig, NamLogger};

use crate::error::{AppError, Result};
use crate::text::clean_text;

/// The engine keeps no hold on where its log goes: it stops with this.
pub struct EngineLog {
    _sink: Arc<HostLogFn>,
}

/// Gives each line of the log to `write`, cleaned: some of it comes from the
/// model files.
pub fn start(
    level: LevelFilter,
    write: impl Fn(String) + Send + Sync + 'static,
) -> Result<EngineLog> {
    let sink: Arc<HostLogFn> = Arc::new(move |level: &str, message: &str| {
        for line in message.lines() {
            write(format!("NAM-RS {level}: {}", clean_text(line, usize::MAX)));
        }
    });
    let logger = NamLogger::init(LoggerConfig::new(level))
        .map_err(|error| AppError::cli(format!("--engine-log: {error}")))?;
    logger.register_sink(&sink);
    Ok(EngineLog { _sink: sink })
}

/// The levels, from the quietest.  The engine has nothing at `trace`, where the
/// crates of the interface write.
pub(crate) fn level_from_name(name: &str) -> Option<LevelFilter> {
    match name {
        "error" => Some(LevelFilter::Error),
        "warn" => Some(LevelFilter::Warn),
        "info" => Some(LevelFilter::Info),
        "debug" => Some(LevelFilter::Debug),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::shared::lock;

    /// The log belongs to the whole program: the other tests may write to it at
    /// the same time.
    #[test]
    fn each_line_comes_cleaned_until_the_end() {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let kept = Arc::clone(&lines);
        let engine_log = start(LevelFilter::Info, move |line| {
            if line.contains("mark") {
                lock(&kept).push(line);
            }
        })
        .expect("the log starts");
        log::info!("mark 1: \u{1b}[31mred\nmark 2");
        log::warn!("mark 3");
        log::debug!("mark 4, below the level");
        drop(engine_log);
        log::info!("mark 5, once it has stopped");
        assert_eq!(
            *lock(&lines),
            [
                "NAM-RS INFO: mark 1: red",
                "NAM-RS INFO: mark 2",
                "NAM-RS WARN: mark 3"
            ]
        );
    }
}
