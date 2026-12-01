// Compiles the tiny C shim that intercepts libasound diagnostics and injects
// optional snapshot version metadata without changing Cargo.toml.

use std::env;

fn main() {
    let version = env::var("NAM_TUI_SNAPSHOT_VERSION")
        .or_else(|_| env::var("CARGO_PKG_VERSION"))
        .unwrap_or_else(|_| "unknown".to_string());
    let commit = env::var("NAM_TUI_BUILD_COMMIT").unwrap_or_else(|_| "unknown".to_string());
    let date = env::var("NAM_TUI_BUILD_DATE").unwrap_or_else(|_| "unknown".to_string());
    println!("cargo:rustc-env=NAM_TUI_BUILD_VERSION={version}");
    println!("cargo:rustc-env=NAM_TUI_BUILD_COMMIT={commit}");
    println!("cargo:rustc-env=NAM_TUI_BUILD_DATE={date}");
    println!("cargo:rerun-if-env-changed=NAM_TUI_SNAPSHOT_VERSION");
    println!("cargo:rerun-if-env-changed=NAM_TUI_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=NAM_TUI_BUILD_DATE");
    println!("cargo:rerun-if-changed=src/alsa_error_shim.c");
    cc::Build::new()
        .file("src/alsa_error_shim.c")
        .warnings(true)
        .compile("nam_tui_shims");
}
