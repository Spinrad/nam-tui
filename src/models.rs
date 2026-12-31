//! Model discovery and validation.
//!
//! All filesystem work here is called from the UI or startup thread, never
//! from the audio thread.

use std::collections::HashSet;
use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use crate::error::{AppError, Result};
use crate::ipc::MODEL_PATH_MAX;

pub const MODEL_EXTENSIONS: [&str; 2] = ["nam", "namb"];
pub const MAX_MODEL_PATH_BYTES: usize = MODEL_PATH_MAX - 1;
pub(crate) const MAX_SCAN_DEPTH: usize = 8;
pub(crate) const MAX_SCAN_ENTRIES: usize = 5000;

#[derive(Debug, Clone)]
pub struct ModelEntry {
    pub path: PathBuf,
    pub name: String,
    /// Directory the entry was found under, for compact display.
    pub root: PathBuf,
    /// Lowercase relative path without the model extension, for filtering.
    search_text: String,
}

impl ModelEntry {
    /// Builds an entry for `path`, found under `root`.
    pub(crate) fn from_path(root: &Path, path: PathBuf) -> Self {
        let name = path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        let relative = path.strip_prefix(root).unwrap_or(&path);
        let search_text = relative
            .with_extension("")
            .to_string_lossy()
            .to_ascii_lowercase();
        Self {
            path,
            name,
            root: root.to_path_buf(),
            search_text,
        }
    }

    pub fn display_path(&self) -> String {
        self.path
            .strip_prefix(&self.root)
            .unwrap_or(&self.path)
            .to_string_lossy()
            .into_owned()
    }
}

pub fn default_models_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    Some(default_models_dir_in(Path::new(&home)))
}

pub(crate) fn default_models_dir_in(home: &Path) -> PathBuf {
    home.join(".local/share/nam/models")
}

pub fn is_nam_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            MODEL_EXTENSIONS
                .iter()
                .any(|candidate| extension.eq_ignore_ascii_case(candidate))
        })
}

pub fn validate_model_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() {
        return Err(AppError::config("the model path is empty"));
    }
    if path.as_os_str().as_bytes().len() > MAX_MODEL_PATH_BYTES {
        return Err(AppError::config(format!(
            "the model path exceeds {MAX_MODEL_PATH_BYTES} bytes"
        )));
    }
    if !is_nam_file(path) {
        return Err(AppError::config(
            "the model must have a .nam or .namb extension",
        ));
    }
    let metadata = fs::metadata(path)
        .map_err(|error| AppError::io(format!("cannot access model {}", path.display()), error))?;
    if !metadata.is_file() {
        return Err(AppError::config(format!(
            "{} is not a model file",
            path.display()
        )));
    }
    Ok(())
}

/// Returns the absolute path passed to the NAM loader.
pub fn absolute_model_path(path: &Path) -> Result<PathBuf> {
    validate_model_path(path)?;
    let absolute = fs::canonicalize(path)
        .map_err(|error| AppError::io(format!("resolving the model {}", path.display()), error))?;
    if absolute.as_os_str().as_bytes().len() > MAX_MODEL_PATH_BYTES {
        return Err(AppError::config(format!(
            "the absolute model path exceeds {MAX_MODEL_PATH_BYTES} bytes"
        )));
    }
    Ok(absolute)
}

/// Finds a model again after its file has moved, under the same name.  Its
/// content decides; without a hash, the name must be the only one, as for an IR.
pub fn find_moved(dirs: &[PathBuf], name: &str, hash: Option<&str>) -> Option<PathBuf> {
    let mut named = scan_models(dirs)
        .into_iter()
        .map(|entry| entry.path)
        .filter(|path| {
            let file = path.file_name().map(|file| file.to_string_lossy());
            file.is_some_and(|file| file.eq_ignore_ascii_case(name))
        });
    match hash {
        Some(hash) => named.find(|path| crate::settings::file_hash(path).as_deref() == Some(hash)),
        None => named.next().filter(|_| named.next().is_none()),
    }
}

/// Recursively scans the given roots for `.nam` files.
///
/// Missing or unreadable roots are ignored.  Symbolic links to directories are
/// not followed, and the scan is bounded to keep the UI responsive.
pub fn scan_models(roots: &[PathBuf]) -> Vec<ModelEntry> {
    let mut entries = Vec::new();
    let mut seen = HashSet::new();
    let mut visited = 0usize;

    for root in roots {
        scan_dir(root, root, 0, &mut entries, &mut seen, &mut visited);
    }

    entries.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    entries
}

fn scan_dir(
    root: &Path,
    dir: &Path,
    depth: usize,
    entries: &mut Vec<ModelEntry>,
    seen: &mut HashSet<PathBuf>,
    visited: &mut usize,
) {
    if depth > MAX_SCAN_DEPTH || *visited >= MAX_SCAN_ENTRIES {
        return;
    }

    let Ok(read_dir) = fs::read_dir(dir) else {
        return;
    };

    for entry in read_dir.flatten() {
        *visited += 1;
        if *visited >= MAX_SCAN_ENTRIES {
            return;
        }

        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if file_type.is_dir() {
            scan_dir(root, &path, depth + 1, entries, seen, visited);
        } else if file_type.is_file() && is_nam_file(&path) && seen.insert(path.clone()) {
            entries.push(ModelEntry::from_path(root, path));
        }
    }
}

/// Returns the first valid model found in the configured directories.
pub fn first_available_model(dirs: &[PathBuf]) -> Option<PathBuf> {
    scan_models(dirs)
        .into_iter()
        .find_map(|entry| absolute_model_path(&entry.path).ok())
}

/// Case-insensitive filtering over the model name and relative path.
pub fn matches_query(entry: &ModelEntry, query: &str) -> bool {
    let query = query.trim().to_ascii_lowercase();
    query.is_empty()
        || entry.name.to_ascii_lowercase().contains(&query)
        || entry.search_text.contains(&query)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(tag: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "nam-tui-test-{tag}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        path
    }

    #[test]
    fn default_models_dir_is_under_the_given_home() {
        assert_eq!(
            default_models_dir_in(Path::new("/home/example")),
            PathBuf::from("/home/example/.local/share/nam/models")
        );
    }

    #[test]
    fn default_models_dir_reads_home_for_its_default_folder() {
        const CHILD: &str = "NAM_TUI_TEST_DEFAULT_MODELS_DIR_CHILD";
        if let Some(expected) = std::env::var_os(CHILD) {
            assert_eq!(
                default_models_dir(),
                Some(PathBuf::from(expected)),
                "the child process must resolve HOME"
            );
            return;
        }
        let expected = PathBuf::from("/home/example/.local/share/nam/models");
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .arg("--exact")
            .arg("models::tests::default_models_dir_reads_home_for_its_default_folder")
            .env("HOME", "/home/example")
            .env(CHILD, &expected)
            .output()
            .expect("run the child test");
        assert!(
            output.status.success(),
            "child test failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn scans_recursively_and_ignores_other_files() {
        let root = temp_root("scan");
        let nested = root.join("sub");
        fs::create_dir_all(&nested).expect("nested");
        fs::write(root.join("A.nam"), b"x").expect("write");
        fs::write(nested.join("b.NAM"), b"x").expect("write");
        fs::write(nested.join("c.namb"), b"x").expect("write");
        fs::write(nested.join("notes.txt"), b"x").expect("write");

        let entries = scan_models(std::slice::from_ref(&root));
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "A");
        assert_eq!(entries[1].name, "b");
        assert_eq!(entries[2].name, "c");
        assert_eq!(entries.iter().filter(|e| matches_query(e, "a")).count(), 1);
        assert_eq!(
            entries.iter().filter(|e| matches_query(e, "sub/b")).count(),
            1
        );
        assert_eq!(
            entries.iter().filter(|e| matches_query(e, "zzz")).count(),
            0
        );

        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn a_path_over_the_model_limit_is_rejected_before_the_filesystem() {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes = vec![b'x'; crate::ipc::MODEL_PATH_MAX];
        let len = bytes.len();
        bytes[len - 4..].copy_from_slice(b".nam");
        let path = Path::new(std::ffi::OsStr::from_bytes(&bytes));
        let error = validate_model_path(path).expect_err("over the limit");
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    #[test]
    fn validates_extension_and_existence() {
        let root = temp_root("validate");
        let good = root.join("model.nam");
        let bad = root.join("model.wav");
        fs::write(&good, b"x").expect("write");
        fs::write(&bad, b"x").expect("write");

        assert!(validate_model_path(&good).is_ok());
        assert!(validate_model_path(&bad).is_err());
        assert!(validate_model_path(&root.join("missing.nam")).is_err());
        assert!(absolute_model_path(&good).expect("absolute").is_absolute());

        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn empty_roots_yield_empty_list() {
        assert!(scan_models(&[]).is_empty());
    }

    #[test]
    fn scan_stops_after_the_maximum_depth() {
        let root = temp_root("depth");
        let mut deep = root.clone();
        for _ in 0..=MAX_SCAN_DEPTH {
            deep.push("d");
        }
        fs::create_dir_all(&deep).expect("deep dir");
        fs::write(deep.join("deep.nam"), b"x").expect("deep model");
        assert!(scan_models(std::slice::from_ref(&root)).is_empty());

        let mut shallow = root.clone();
        for _ in 0..MAX_SCAN_DEPTH {
            shallow.push("d");
        }
        fs::write(shallow.join("shallow.nam"), b"x").expect("shallow model");
        let entries = scan_models(std::slice::from_ref(&root));
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "shallow");

        fs::remove_dir_all(&root).expect("cleanup");
    }
}
