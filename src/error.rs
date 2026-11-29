//! User-facing error type.
//!
//! Error strings are French because they are part of the terminal UI/CLI.
//! Source code and comments remain English.

use std::fmt;
use std::io;

#[derive(Debug)]
pub enum AppError {
    Usage(String),
    Config(String),
    Diagnostic(String),
    Cli(String),
    Alsa {
        operation: String,
        code: i32,
        message: String,
    },
    Audio(String),
    Io {
        context: String,
        source: io::Error,
    },
}

impl AppError {
    pub fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    pub fn alsa(operation: impl Into<String>, code: i32, message: impl Into<String>) -> Self {
        Self::Alsa {
            operation: operation.into(),
            code,
            message: message.into(),
        }
    }

    pub fn config(message: impl Into<String>) -> Self {
        Self::Config(message.into())
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::Usage(message.into())
    }

    pub fn diagnostic(message: impl Into<String>) -> Self {
        Self::Diagnostic(message.into())
    }

    pub fn cli(message: impl Into<String>) -> Self {
        Self::Cli(message.into())
    }
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(message) => write!(f, "Invalid option: {message}"),
            Self::Config(message) => write!(f, "Invalid configuration: {message}"),
            Self::Diagnostic(message) => write!(f, "Diagnostic: {message}"),
            Self::Cli(message) => write!(f, "{message}"),
            Self::Alsa {
                operation,
                code,
                message,
            } => write!(
                f,
                "ALSA error during \"{operation}\": {message} (code {code})"
            ),
            Self::Audio(message) => write!(f, "Audio engine: {message}"),
            Self::Io { context, source } => write!(f, "I/O error ({context}): {source}"),
        }
    }
}

impl std::error::Error for AppError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

pub type Result<T> = std::result::Result<T, AppError>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::error::Error;

    #[test]
    fn display_covers_every_variant() {
        assert_eq!(AppError::usage("x").to_string(), "Invalid option: x");
        assert_eq!(
            AppError::config("x").to_string(),
            "Invalid configuration: x"
        );
        assert_eq!(AppError::diagnostic("x").to_string(), "Diagnostic: x");
        assert_eq!(AppError::cli("x").to_string(), "x");
        assert_eq!(
            AppError::Audio("x".to_string()).to_string(),
            "Audio engine: x"
        );
        assert_eq!(
            AppError::alsa("open", -5, "refused").to_string(),
            "ALSA error during \"open\": refused (code -5)"
        );
        let io = AppError::io("read", io::Error::other("boom"));
        assert!(io.to_string().contains("read"));
        assert!(io.source().is_some());
        assert!(AppError::usage("x").source().is_none());
    }
}
