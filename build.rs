//! Build script: compiles the small C shim that catches libasound's
//! diagnostics, and sets the version nam-tui shows
//! (`NAM_TUI_SNAPSHOT_VERSION` overrides it for snapshot builds).

use std::env;

fn main() {
    let version = env::var("NAM_TUI_SNAPSHOT_VERSION")
        .or_else(|_| env::var("CARGO_PKG_VERSION"))
        .unwrap_or_else(|_| "unknown".to_string());
    println!("cargo:rustc-env=NAM_TUI_BUILD_VERSION={version}");
    println!("cargo:rerun-if-env-changed=NAM_TUI_SNAPSHOT_VERSION");
    println!("cargo:rerun-if-changed=src/alsa_error_shim.c");
    cc::Build::new()
        .file("src/alsa_error_shim.c")
        .warnings(true)
        .compile("nam_tui_shims");
}
