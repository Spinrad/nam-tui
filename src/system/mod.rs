//! Pure data model for the read-only System page.
//!
//! Nothing in this module reads `/proc`, `/sys` or calls the kernel. Collectors
//! will live outside the audio thread and feed these values in.

pub mod collect;
pub mod parse;
pub mod rules;
pub mod strings;

/// Severity of a system check.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    Unknown,
    Info,
    Hint,
    Ok,
    Warn,
    Fail,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Info => "info",
            Self::Hint => "hint",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Unknown => "unknown",
        }
    }
}

/// Required privilege for the data source, used to explain missing values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Permission {
    User,
    RootOnly,
    Unknown,
}

/// A check is shown on both surfaces unless it is TUI-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Both,
    TuiOnly,
}

/// One row of the System report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemCheck {
    pub id: &'static str,
    pub section: &'static str,
    pub status: Status,
    pub value: String,
    pub source: String,
    pub permission: Permission,
    pub scope: Scope,
    pub recommendation_id: Option<&'static str>,
}

impl SystemCheck {
    pub fn new(
        id: &'static str,
        section: &'static str,
        status: Status,
        value: impl Into<String>,
        source: impl Into<String>,
        permission: Permission,
        scope: Scope,
    ) -> Self {
        Self {
            id,
            section,
            status,
            value: value.into(),
            source: source.into(),
            permission,
            scope,
            recommendation_id: None,
        }
    }
}

/// Versioned report shared by the page and `--check --json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemReport {
    pub schema_version: u16,
    pub checks: Vec<SystemCheck>,
}

impl SystemReport {
    pub const SCHEMA_VERSION: u16 = 1;

    pub fn new(checks: Vec<SystemCheck>) -> Self {
        Self {
            schema_version: Self::SCHEMA_VERSION,
            checks,
        }
    }

    /// Worst Warn/Fail; Info, Hint, Ok and Unknown never raise the global state.
    #[cfg(test)]
    pub fn overall(&self) -> Option<Status> {
        self.checks
            .iter()
            .map(|check| check.status)
            .filter(|status| matches!(status, Status::Warn | Status::Fail))
            .max()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check(status: Status) -> SystemCheck {
        SystemCheck::new(
            "test",
            "test",
            status,
            "v",
            "test",
            Permission::User,
            Scope::Both,
        )
    }

    #[test]
    fn overall_only_counts_warn_and_fail() {
        assert_eq!(
            SystemReport::new(vec![check(Status::Info), check(Status::Hint)]).overall(),
            None
        );
        assert_eq!(
            SystemReport::new(vec![check(Status::Ok), check(Status::Warn)]).overall(),
            Some(Status::Warn)
        );
        assert_eq!(
            SystemReport::new(vec![check(Status::Warn), check(Status::Fail)]).overall(),
            Some(Status::Fail)
        );
    }

    #[test]
    fn schema_version_is_stable() {
        assert_eq!(SystemReport::new(Vec::new()).schema_version, 1);
    }
}
