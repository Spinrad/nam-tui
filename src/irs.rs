//! Discovery of cabinet files: `.wav` impulse responses and `.nam` models.

use std::path::{Path, PathBuf};

use crate::models::{self, MAX_SCAN_DEPTH, MAX_SCAN_ENTRIES};

/// What sets the level of a `.wav` IR when it loads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IrNormalize {
    /// The level of the file.
    Off,
    /// The highest sample of the IR at 1.
    #[default]
    Peak,
    /// Pink noise in the guitar band comes out as loud as it went in.
    Loudness,
}

impl IrNormalize {
    const CYCLE: [Self; 3] = [Self::Off, Self::Peak, Self::Loudness];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Peak => "PEAK",
            Self::Loudness => "LOUDNESS",
        }
    }

    pub fn step(self, forward: bool) -> Self {
        let len = Self::CYCLE.len();
        Self::CYCLE[(self as usize + if forward { 1 } else { len - 1 }) % len]
    }
}

/// Default IR directory: `$XDG_DATA_HOME/nam/irs` or `~/.local/share/nam/irs`.
pub fn default_irs_dir() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    Some(root.join("nam/irs"))
}

/// Recursively finds cabinet files, sorted by path, without following directory
/// symlinks.  The scan is bounded to keep the UI responsive on pathological
/// trees: it stops below `MAX_SCAN_DEPTH` and after `MAX_SCAN_ENTRIES` entries,
/// the same limits as the model scan.
pub fn scan_irs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = dirs.iter().rev().map(|dir| (dir.clone(), 0)).collect();
    'scan: while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_SCAN_DEPTH {
            continue;
        }
        if visited >= MAX_SCAN_ENTRIES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited >= MAX_SCAN_ENTRIES {
                break 'scan;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push((path, depth + 1));
            } else if file_type.is_file() && is_cabinet_file(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// A `.wav` impulse response, or a cabinet in a NAM file.
pub(crate) fn is_cabinet_file(path: &Path) -> bool {
    models::is_nam_file(path)
        || path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("nam-tui-irs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("mkdir");
        root
    }

    #[test]
    fn normalizations_follow_each_other_both_ways() {
        use IrNormalize::{Loudness, Off, Peak};
        assert_eq!(
            [Off, Peak, Loudness].map(|n| n.step(true)),
            [Peak, Loudness, Off]
        );
        assert_eq!(
            [Off, Peak, Loudness].map(|n| n.step(false)),
            [Loudness, Off, Peak]
        );
        assert_eq!(
            [Off, Peak, Loudness].map(IrNormalize::label),
            ["OFF", "PEAK", "LOUDNESS"]
        );
    }

    #[test]
    fn scans_wavs_recursively_and_ignores_other_files() {
        let root = temp_root("recursive");
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).expect("mkdir");
        std::fs::write(root.join("A.wav"), b"x").expect("write");
        std::fs::write(nested.join("b.WAV"), b"x").expect("write");
        std::fs::write(nested.join("notes.txt"), b"x").expect("write");
        let files = scan_irs(std::slice::from_ref(&root));
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|path| path.is_file()));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn scan_finds_a_wav_at_the_maximum_depth_only() {
        let root = temp_root("depth");
        let mut deepest = root.clone();
        for _ in 0..MAX_SCAN_DEPTH {
            deepest.push("d");
        }
        std::fs::create_dir_all(&deepest).expect("max depth dir");
        let found = deepest.join("found.wav");
        std::fs::write(&found, b"x").expect("found wav");

        let mut too_deep = deepest.clone();
        too_deep.push("d");
        std::fs::create_dir_all(&too_deep).expect("too deep dir");
        std::fs::write(too_deep.join("hidden.wav"), b"x").expect("hidden wav");

        assert_eq!(scan_irs(std::slice::from_ref(&root)), vec![found]);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    /// The visitor stops at `MAX_SCAN_ENTRIES`, the same bound as the model
    /// scan.  The heavy root is read first and is full of non-wav files; the
    /// wav in the second root is reachable (the control run finds it), so its
    /// absence proves the scan stopped on the entry limit.
    #[test]
    fn scan_stops_after_the_maximum_entries() {
        let heavy = temp_root("entries-heavy");
        for index in 0..MAX_SCAN_ENTRIES + 16 {
            std::fs::write(heavy.join(format!("file-{index:05}.txt")), b"x").expect("write");
        }
        let second = temp_root("entries-second");
        let wav = second.join("reachable.wav");
        std::fs::write(&wav, b"x").expect("write");

        assert!(
            scan_irs(&[heavy.clone(), second.clone()]).is_empty(),
            "the scan did not stop at the entry limit"
        );
        assert_eq!(
            scan_irs(std::slice::from_ref(&second)),
            vec![wav],
            "the wav of the second root must be reachable when the scan is not stopped"
        );

        std::fs::remove_dir_all(&heavy).expect("cleanup");
        std::fs::remove_dir_all(&second).expect("cleanup");
    }

    /// A branch below `MAX_SCAN_DEPTH` is skipped; it must not stop the scan
    /// of the other root still on the stack.  `deep` is read first, and its
    /// wav sits past the depth limit, so only `shallow/a.wav` may be found.
    #[test]
    fn scan_skips_a_branch_too_deep_and_reads_the_others() {
        let deep = temp_root("skip-deep");
        let mut deepest = deep.clone();
        for _ in 0..MAX_SCAN_DEPTH + 2 {
            deepest.push("d");
        }
        std::fs::create_dir_all(&deepest).expect("deep chain");
        let hidden = deepest.join("hidden.wav");
        std::fs::write(&hidden, b"x").expect("hidden wav");

        let shallow = temp_root("skip-shallow");
        let wav = shallow.join("a.wav");
        std::fs::write(&wav, b"x").expect("shallow wav");

        assert_eq!(scan_irs(&[deep.clone(), shallow.clone()]), vec![wav]);
        assert!(!scan_irs(&[deep.clone(), shallow.clone()]).contains(&hidden));

        std::fs::remove_dir_all(&deep).expect("cleanup");
        std::fs::remove_dir_all(&shallow).expect("cleanup");
    }
}
