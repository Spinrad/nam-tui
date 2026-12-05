//! WAV cabinet impulse response discovery.

use std::path::{Path, PathBuf};

/// Default IR directory: `$XDG_DATA_HOME/nam/irs` or `~/.local/share/nam/irs`.
pub fn default_irs_dir() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    Some(root.join("nam/irs"))
}

/// Recursively finds `.wav` files, sorted by path, without following directory
/// symlinks.  The scan is intentionally bounded for pathological trees.
pub fn scan_irs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.iter().rev().cloned().collect();
    while let Some(dir) = stack.pop() {
        if found.len() >= 5000 {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push(path);
            } else if file_type.is_file() && is_wav(&path) {
                found.push(path);
                if found.len() >= 5000 {
                    break;
                }
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

pub(crate) fn is_wav(path: &Path) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_wavs_recursively_and_ignores_other_files() {
        let root = std::env::temp_dir().join(format!("nam-tui-irs-{}", std::process::id()));
        let nested = root.join("nested");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&nested).expect("mkdir");
        std::fs::write(root.join("A.wav"), b"x").expect("write");
        std::fs::write(nested.join("b.WAV"), b"x").expect("write");
        std::fs::write(nested.join("notes.txt"), b"x").expect("write");
        let files = scan_irs(std::slice::from_ref(&root));
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|path| path.is_file()));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }
}
