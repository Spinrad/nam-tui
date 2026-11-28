//! Build-time version metadata and the release codename.

pub const VERSION: &str = env!("NAM_TUI_BUILD_VERSION");
pub const COMMIT: &str = env!("NAM_TUI_BUILD_COMMIT");
pub const BUILD_DATE: &str = env!("NAM_TUI_BUILD_DATE");
pub const CODENAME: &str = "El Finlandés";

/// Human-readable version used by `--version`, help and the TUI title.
pub fn display() -> String {
    format!("{VERSION} « {CODENAME} »")
}

#[cfg(test)]
mod tests {
    #[test]
    fn build_version_is_not_empty() {
        assert!(!super::VERSION.is_empty());
    }

    #[test]
    fn display_contains_codename() {
        assert!(super::display().contains("El Finlandés"));
    }
}
