//! The file browser: state, one-folder reading and keys.  Drawing lives in
//! `ui::draw::selectors`, next to the two lists.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::irs;
use crate::models::{self, MAX_SCAN_ENTRIES};
use crate::shared::lock;
use crate::telemetry::ModelState;
use crate::text::clean_text;
use crate::ui::App;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum BrowserKind {
    Model,
    Ir,
}

impl BrowserKind {
    pub(super) fn index(self) -> usize {
        match self {
            Self::Model => 0,
            Self::Ir => 1,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum BrowserEntryKind {
    Parent,
    Directory,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BrowserEntry {
    pub path: PathBuf,
    pub kind: BrowserEntryKind,
}

#[derive(Debug)]
pub(super) struct FolderListing {
    pub entries: Vec<BrowserEntry>,
    pub truncated: bool,
}

#[derive(Debug)]
pub(super) struct FileBrowser {
    pub kind: BrowserKind,
    pub dir: PathBuf,
    pub entries: Vec<BrowserEntry>,
    pub selected: usize,
    pub show_hidden: bool,
    pub truncated: bool,
}

pub(super) fn parent_dir(dir: &Path) -> Option<PathBuf> {
    let parent = dir.parent()?;
    if parent.as_os_str().is_empty() {
        return None;
    }
    Some(parent.to_path_buf())
}

pub(super) fn read_folder(
    dir: &Path,
    kind: BrowserKind,
    show_hidden: bool,
    max_entries: usize,
) -> io::Result<FolderListing> {
    let mut entries = Vec::new();
    if let Some(parent) = parent_dir(dir) {
        entries.push(BrowserEntry {
            path: parent,
            kind: BrowserEntryKind::Parent,
        });
    }
    let mut directories = Vec::new();
    let mut files = Vec::new();
    let mut iterator = fs::read_dir(dir)?;
    let mut read = 0usize;
    while read < max_entries {
        let Some(item) = iterator.next() else {
            break;
        };
        read += 1;
        let Ok(item) = item else {
            continue;
        };
        let name = item.file_name();
        if !show_hidden && is_hidden(&name) {
            continue;
        }
        let path = item.path();
        // Following the link tells a directory link from a file link; a broken
        // or unreadable link has no target and is left out.
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.is_dir() {
            directories.push(BrowserEntry {
                path,
                kind: BrowserEntryKind::Directory,
            });
        } else if metadata.is_file() && matches_kind(&path, kind) {
            files.push(BrowserEntry {
                path,
                kind: BrowserEntryKind::File,
            });
        }
    }
    // Reading one extra entry only tells whether the folder holds more than
    // the limit: that bounded read is what makes the "only the first" notice
    // exact instead of firing on a folder of exactly the limit.
    let truncated = read == max_entries && iterator.next().is_some();
    sort_by_name(&mut directories);
    sort_by_name(&mut files);
    entries.extend(directories);
    entries.extend(files);
    Ok(FolderListing { entries, truncated })
}

pub(super) fn choose_start_dir(
    last: Option<&Path>,
    current_file: Option<&Path>,
    configured: &[PathBuf],
    home: Option<&Path>,
    exists: &impl Fn(&Path) -> bool,
) -> PathBuf {
    let mut candidates = Vec::new();
    if let Some(last) = last {
        candidates.push(last.to_path_buf());
    }
    if let Some(current) = current_file.and_then(file_parent) {
        candidates.push(current);
    }
    if let Some(first) = configured.first() {
        candidates.push(first.clone());
    }
    if let Some(home) = home {
        candidates.push(home.to_path_buf());
    }
    candidates.push(PathBuf::from("/"));
    let chosen = candidates
        .into_iter()
        .find(|candidate| exists(candidate))
        .unwrap_or_else(|| PathBuf::from("/"));
    canonical_directory(&chosen)
}

fn canonical_directory(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn file_parent(path: &Path) -> Option<PathBuf> {
    let parent = path.parent()?;
    if parent.as_os_str().is_empty() {
        Some(PathBuf::from("."))
    } else {
        Some(parent.to_path_buf())
    }
}

fn is_hidden(name: &OsStr) -> bool {
    name.to_string_lossy().starts_with('.')
}

fn matches_kind(path: &Path, kind: BrowserKind) -> bool {
    match kind {
        BrowserKind::Model => models::is_nam_file(path),
        BrowserKind::Ir => irs::is_cabinet_file(path),
    }
}

fn sort_by_name(entries: &mut [BrowserEntry]) {
    entries.sort_by(|left, right| file_key(&left.path).cmp(&file_key(&right.path)));
}

/// Files are listed by name without regard to case, then by exact name.
fn file_key(path: &Path) -> (String, &OsStr) {
    let name = path.file_name().unwrap_or_default();
    (name.to_string_lossy().to_lowercase(), name)
}

/// The file before or after `current` in the order of the file browser, from
/// one end to the other.  `current` itself may be gone from the folder.
fn neighbour_file(files: &[PathBuf], current: &Path, forward: bool) -> Option<PathBuf> {
    let position = file_key(current);
    let neighbour = if forward {
        files
            .iter()
            .find(|path| file_key(path) > position)
            .or(files.first())
    } else {
        files
            .iter()
            .rfind(|path| file_key(path) < position)
            .or(files.last())
    };
    neighbour.filter(|path| file_key(path) != position).cloned()
}

fn cannot_open(dir: &Path, error: &io::Error) -> String {
    format!(
        "Cannot open {}: {}",
        clean_text(&dir.display().to_string(), usize::MAX),
        error
    )
}

impl App {
    pub(super) fn open_file_browser(&mut self, kind: BrowserKind) {
        let current_file = match kind {
            BrowserKind::Model => lock(&self.engine.desired_model).clone(),
            BrowserKind::Ir => self.cab_path.clone(),
        };
        let configured = match kind {
            BrowserKind::Model => &self.models_dirs,
            BrowserKind::Ir => &self.ir_dirs,
        };
        let last = self.last_browse_dirs[kind.index()].as_deref();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let dir = choose_start_dir(
            last,
            current_file.as_deref(),
            configured,
            home.as_deref(),
            &|path| path.exists(),
        );
        let listing = match read_folder(&dir, kind, false, MAX_SCAN_ENTRIES) {
            Ok(listing) => listing,
            Err(error) => {
                self.status = cannot_open(&dir, &error);
                return;
            }
        };
        self.last_browse_dirs[kind.index()] = Some(dir.clone());
        self.file_browser = Some(FileBrowser {
            kind,
            dir,
            entries: listing.entries,
            selected: 0,
            show_hidden: false,
            truncated: listing.truncated,
        });
    }

    pub(super) fn handle_file_browser_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.file_browser = None,
            KeyCode::Up => self.move_browser_selection(-1),
            KeyCode::Down => self.move_browser_selection(1),
            KeyCode::PageUp => self.move_browser_selection(-10),
            KeyCode::PageDown => self.move_browser_selection(10),
            KeyCode::Home => self.set_browser_selection(0),
            KeyCode::End => {
                let last = self
                    .file_browser
                    .as_ref()
                    .map(|browser| browser.entries.len().saturating_sub(1))
                    .unwrap_or(0);
                self.set_browser_selection(last);
            }
            KeyCode::Enter => self.activate_browser_entry(),
            KeyCode::Backspace | KeyCode::Left => self.browse_up(),
            KeyCode::Char('.') if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.toggle_browser_hidden();
            }
            _ => {}
        }
    }

    fn move_browser_selection(&mut self, delta: isize) {
        let Some(browser) = self.file_browser.as_mut() else {
            return;
        };
        if browser.entries.is_empty() {
            browser.selected = 0;
            return;
        }
        let last = browser.entries.len() - 1;
        let next = browser.selected as isize + delta;
        browser.selected = next.clamp(0, last as isize) as usize;
    }

    fn set_browser_selection(&mut self, index: usize) {
        let Some(browser) = self.file_browser.as_mut() else {
            return;
        };
        browser.selected = index.min(browser.entries.len().saturating_sub(1));
    }

    fn activate_browser_entry(&mut self) {
        let Some(browser) = self.file_browser.as_ref() else {
            return;
        };
        let Some(entry) = browser.entries.get(browser.selected) else {
            return;
        };
        let kind = browser.kind;
        let entry_kind = entry.kind;
        let path = entry.path.clone();
        match entry_kind {
            BrowserEntryKind::Parent | BrowserEntryKind::Directory => self.browse_to(path, None),
            BrowserEntryKind::File => self.open_browser_file(kind, path),
        }
    }

    fn browse_to(&mut self, target: PathBuf, select: Option<&Path>) {
        let Some(browser) = self.file_browser.as_ref() else {
            return;
        };
        let kind = browser.kind;
        let show_hidden = browser.show_hidden;
        let target = canonical_directory(&target);
        match read_folder(&target, kind, show_hidden, MAX_SCAN_ENTRIES) {
            Ok(listing) => {
                let selected = select
                    .and_then(|path| listing.entries.iter().position(|entry| entry.path == path))
                    .unwrap_or(0);
                if let Some(browser) = self.file_browser.as_mut() {
                    browser.dir = target.clone();
                    browser.entries = listing.entries;
                    browser.truncated = listing.truncated;
                    browser.selected = selected;
                }
                self.last_browse_dirs[kind.index()] = Some(target);
            }
            Err(error) => self.status = cannot_open(&target, &error),
        }
    }

    fn browse_up(&mut self) {
        let Some(browser) = self.file_browser.as_ref() else {
            return;
        };
        let Some(parent) = parent_dir(&browser.dir) else {
            return;
        };
        let current = browser.dir.clone();
        self.browse_to(parent, Some(&current));
    }

    fn toggle_browser_hidden(&mut self) {
        let Some(browser) = self.file_browser.as_ref() else {
            return;
        };
        let kind = browser.kind;
        let dir = browser.dir.clone();
        let show_hidden = !browser.show_hidden;
        let selected_path = browser
            .entries
            .get(browser.selected)
            .map(|entry| entry.path.clone());
        match read_folder(&dir, kind, show_hidden, MAX_SCAN_ENTRIES) {
            Ok(listing) => {
                let selected = selected_path
                    .and_then(|path| listing.entries.iter().position(|entry| entry.path == path))
                    .unwrap_or(0);
                if let Some(browser) = self.file_browser.as_mut() {
                    browser.show_hidden = show_hidden;
                    browser.entries = listing.entries;
                    browser.truncated = listing.truncated;
                    browser.selected = selected;
                }
            }
            Err(error) => self.status = cannot_open(&dir, &error),
        }
    }

    /// Loads the previous or the next file of the folder of the last file asked
    /// for.  A file that does not load does not block: the next press
    /// starts from it.
    pub(super) fn step_file(&mut self, kind: BrowserKind, forward: bool) {
        // During a load, the engine only keeps the last model asked for: wait for
        // its end rather than skip a file.
        if kind == BrowserKind::Model
            && (!self.commands.is_empty()
                || self.engine.telemetry.model_state() == ModelState::Loading)
        {
            self.status = "A model is still loading: try again.".to_string();
            return;
        }
        let loaded = match kind {
            BrowserKind::Model => lock(&self.engine.desired_model).clone(),
            BrowserKind::Ir => self.cab_path.clone(),
        };
        let Some(current) = self.last_requested[kind.index()].clone().or(loaded) else {
            self.status = match kind {
                BrowserKind::Model => "No model loaded: press Enter to choose one.",
                BrowserKind::Ir => "No IR loaded: press Enter to choose one.",
            }
            .to_string();
            return;
        };
        let dir = file_parent(&current).unwrap_or_else(|| PathBuf::from("."));
        let files: Vec<PathBuf> = match read_folder(&dir, kind, false, MAX_SCAN_ENTRIES) {
            Ok(listing) => listing
                .entries
                .into_iter()
                .filter(|entry| entry.kind == BrowserEntryKind::File)
                .map(|entry| entry.path)
                // Next to a .wav IR, a .nam file is most often an amp: an
                // arrow never goes from one format to the other.
                .filter(|path| models::is_nam_file(path) == models::is_nam_file(&current))
                .collect(),
            Err(error) => {
                self.status = cannot_open(&dir, &error);
                return;
            }
        };
        match neighbour_file(&files, &current, forward) {
            Some(path) => {
                self.request_file(kind, path);
            }
            None => {
                self.status = match kind {
                    BrowserKind::Model => "No other model in this folder.",
                    BrowserKind::Ir => "No other IR in this folder.",
                }
                .to_string();
            }
        }
    }

    /// Loads `path` and reports whether it was accepted.
    fn request_file(&mut self, kind: BrowserKind, path: PathBuf) -> bool {
        match kind {
            BrowserKind::Model => {
                let name = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
                    .unwrap_or_else(|| path.display().to_string());
                self.request_model_load(&path, &name)
            }
            BrowserKind::Ir => self.load_ir_path(path, self.cab_shape),
        }
    }

    fn open_browser_file(&mut self, kind: BrowserKind, path: PathBuf) {
        if self.request_file(kind, path) {
            match kind {
                BrowserKind::Model => self.selector_open = false,
                BrowserKind::Ir => self.ir_open = false,
            }
            self.file_browser = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::test_support::TempDir;
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::symlink;

    fn neighbours(names: &[&str], current: &str) -> (Option<String>, Option<String>) {
        let mut entries: Vec<BrowserEntry> = names
            .iter()
            .map(|name| BrowserEntry {
                path: Path::new("/irs").join(name),
                kind: BrowserEntryKind::File,
            })
            .collect();
        sort_by_name(&mut entries);
        let files: Vec<PathBuf> = entries.into_iter().map(|entry| entry.path).collect();
        let name = |path: PathBuf| path.file_name().unwrap().to_string_lossy().into_owned();
        // The folder may be reached by another path than the current file.
        let current = Path::new("/link").join(current);
        (
            neighbour_file(&files, &current, false).map(name),
            neighbour_file(&files, &current, true).map(name),
        )
    }

    fn pair(previous: &str, next: &str) -> (Option<String>, Option<String>) {
        (Some(previous.to_string()), Some(next.to_string()))
    }

    #[test]
    fn neighbours_follow_the_order_of_the_browser_and_wrap() {
        let names = ["c.wav", "B.wav", "a.wav", "D.wav"];
        assert_eq!(neighbours(&names, "B.wav"), pair("a.wav", "c.wav"));
        assert_eq!(neighbours(&names, "a.wav"), pair("D.wav", "B.wav"));
        assert_eq!(neighbours(&names, "D.wav"), pair("c.wav", "a.wav"));
    }

    #[test]
    fn neighbours_tell_names_that_differ_only_by_case() {
        let names = ["a.wav", "A.wav", "b.wav"];
        assert_eq!(neighbours(&names, "A.wav"), pair("b.wav", "a.wav"));
        assert_eq!(neighbours(&names, "a.wav"), pair("A.wav", "b.wav"));
    }

    #[test]
    fn neighbours_of_a_file_gone_from_the_folder_are_around_its_place() {
        let names = ["a.wav", "c.wav", "d.wav"];
        assert_eq!(neighbours(&names, "b.wav"), pair("a.wav", "c.wav"));
        assert_eq!(neighbours(&["a.wav"], "b.wav"), pair("a.wav", "a.wav"));
    }

    #[test]
    fn a_file_alone_has_no_neighbour() {
        assert_eq!(neighbours(&["a.wav"], "a.wav"), (None, None));
        assert_eq!(neighbours(&[], "a.wav"), (None, None));
    }

    fn entry_names(listing: &FolderListing) -> Vec<String> {
        listing
            .entries
            .iter()
            .map(|entry| match entry.kind {
                BrowserEntryKind::Parent => "..".to_string(),
                _ => entry
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            })
            .collect()
    }

    fn entry_kinds(listing: &FolderListing) -> Vec<BrowserEntryKind> {
        listing.entries.iter().map(|entry| entry.kind).collect()
    }

    #[test]
    fn read_folder_orders_parent_directories_then_files_case_insensitively() {
        let dir = TempDir::new("fb-order");
        fs::create_dir(dir.path().join("b folder")).expect("dir");
        fs::create_dir(dir.path().join("A folder")).expect("dir");
        fs::write(dir.path().join("zeta.nam"), b"x").expect("file");
        fs::write(dir.path().join("Alpha.namb"), b"x").expect("file");
        fs::write(dir.path().join("notes.txt"), b"x").expect("file");
        fs::write(dir.path().join(".hidden.nam"), b"x").expect("file");

        let listing =
            read_folder(dir.path(), BrowserKind::Model, false, MAX_SCAN_ENTRIES).expect("read");
        assert_eq!(
            entry_names(&listing),
            vec!["..", "A folder", "b folder", "Alpha.namb", "zeta.nam"]
        );
        assert_eq!(
            entry_kinds(&listing),
            vec![
                BrowserEntryKind::Parent,
                BrowserEntryKind::Directory,
                BrowserEntryKind::Directory,
                BrowserEntryKind::File,
                BrowserEntryKind::File,
            ]
        );
        assert!(!listing.truncated);
    }

    #[test]
    fn read_folder_sorts_names_before_the_path_tiebreak() {
        let dir = TempDir::new("fb-sort-case");
        fs::write(dir.path().join("a.nam"), b"x").expect("file");
        fs::write(dir.path().join("B.nam"), b"x").expect("file");

        let listing =
            read_folder(dir.path(), BrowserKind::Model, false, MAX_SCAN_ENTRIES).expect("read");
        assert_eq!(entry_names(&listing), vec!["..", "a.nam", "B.nam"]);
    }

    #[test]
    fn read_folder_filters_by_kind_and_extension_case_insensitively() {
        let dir = TempDir::new("fb-kind");
        for name in [
            "Alpha.nam",
            "beta.NAM",
            "gamma.namb",
            "delta.wav",
            "epsilon.WAV",
            "other.txt",
        ] {
            fs::write(dir.path().join(name), b"x").expect("file");
        }

        let models =
            read_folder(dir.path(), BrowserKind::Model, false, MAX_SCAN_ENTRIES).expect("read");
        assert_eq!(
            entry_names(&models),
            vec!["..", "Alpha.nam", "beta.NAM", "gamma.namb"]
        );
        let irs = read_folder(dir.path(), BrowserKind::Ir, false, MAX_SCAN_ENTRIES).expect("read");
        assert_eq!(
            entry_names(&irs),
            vec![
                "..",
                "Alpha.nam",
                "beta.NAM",
                "delta.wav",
                "epsilon.WAV",
                "gamma.namb"
            ]
        );
    }

    #[test]
    fn read_folder_shows_hidden_entries_only_when_asked() {
        let dir = TempDir::new("fb-hidden-list");
        fs::write(dir.path().join("visible.nam"), b"x").expect("file");
        fs::write(dir.path().join(".hidden.nam"), b"x").expect("file");
        fs::create_dir(dir.path().join(".hidden-dir")).expect("dir");
        fs::create_dir(dir.path().join("shown-dir")).expect("dir");

        let hidden_off =
            read_folder(dir.path(), BrowserKind::Model, false, MAX_SCAN_ENTRIES).expect("read");
        assert_eq!(
            entry_names(&hidden_off),
            vec!["..", "shown-dir", "visible.nam"]
        );
        let hidden_on =
            read_folder(dir.path(), BrowserKind::Model, true, MAX_SCAN_ENTRIES).expect("read");
        assert_eq!(
            entry_names(&hidden_on),
            vec![
                "..",
                ".hidden-dir",
                "shown-dir",
                ".hidden.nam",
                "visible.nam"
            ]
        );
    }

    #[test]
    fn read_folder_follows_symlinks_and_ignores_broken_ones() {
        let dir = TempDir::new("fb-links");
        let target = dir.path().join("target");
        fs::create_dir(&target).expect("dir");
        let real = dir.path().join("real.nam");
        fs::write(&real, b"x").expect("file");
        symlink(&target, dir.path().join("link")).expect("dir symlink");
        symlink(&real, dir.path().join("filelink.nam")).expect("file symlink");
        symlink(dir.path().join("missing"), dir.path().join("broken")).expect("broken symlink");

        let listing =
            read_folder(dir.path(), BrowserKind::Model, false, MAX_SCAN_ENTRIES).expect("read");
        assert_eq!(
            entry_names(&listing),
            vec!["..", "link", "target", "filelink.nam", "real.nam"]
        );
        assert_eq!(
            entry_kinds(&listing),
            vec![
                BrowserEntryKind::Parent,
                BrowserEntryKind::Directory,
                BrowserEntryKind::Directory,
                BrowserEntryKind::File,
                BrowserEntryKind::File,
            ]
        );
    }

    #[test]
    fn read_folder_stops_at_the_limit_and_reports_truncation() {
        let dir = TempDir::new("fb-limit");
        for name in ["a.nam", "b.nam", "c.nam", "d.nam", "e.nam"] {
            fs::write(dir.path().join(name), b"x").expect("file");
        }

        let listing = read_folder(dir.path(), BrowserKind::Model, false, 3).expect("read");
        assert_eq!(listing.entries.len(), 4, "parent plus three files");
        assert_eq!(listing.entries[0].kind, BrowserEntryKind::Parent);
        assert!(listing.entries[1..]
            .iter()
            .all(|entry| entry.kind == BrowserEntryKind::File));
        assert!(listing.truncated);

        let exact = read_folder(dir.path(), BrowserKind::Model, false, 5).expect("read");
        assert_eq!(exact.entries.len(), 6, "parent plus five files");
        assert!(!exact.truncated, "exactly the limit is not cut");
    }

    #[test]
    fn the_parent_entry_is_absent_at_the_root() {
        assert_eq!(parent_dir(Path::new("/")), None);
        assert_eq!(parent_dir(Path::new("/tmp")), Some(PathBuf::from("/")));
        assert_eq!(parent_dir(Path::new("/a/b")), Some(PathBuf::from("/a")));
    }

    #[test]
    fn read_folder_keeps_non_utf8_path_bytes() {
        let dir = TempDir::new("fb-bytes");
        let name = OsStr::from_bytes(b"model-\xff.nam");
        let path = dir.path().join(name);
        fs::write(&path, b"x").expect("file");

        let listing =
            read_folder(dir.path(), BrowserKind::Model, false, MAX_SCAN_ENTRIES).expect("read");
        assert_eq!(listing.entries.len(), 2, "parent plus the file");
        let file = &listing.entries[1];
        assert_eq!(file.kind, BrowserEntryKind::File);
        assert_eq!(file.path, path);
        assert_eq!(
            file.path.file_name().expect("name").as_bytes(),
            b"model-\xff.nam"
        );
    }

    fn chosen(
        last: Option<&str>,
        current: Option<&str>,
        configured: &[&str],
        home: Option<&str>,
        existing: &[&str],
    ) -> PathBuf {
        let configured: Vec<PathBuf> = configured.iter().map(PathBuf::from).collect();
        let exists = |path: &Path| existing.iter().any(|item| Path::new(item) == path);
        choose_start_dir(
            last.map(Path::new),
            current.map(Path::new),
            &configured,
            home.map(Path::new),
            &exists,
        )
    }

    #[test]
    fn the_start_folder_follows_the_required_order() {
        assert_eq!(
            chosen(
                Some("/last"),
                Some("/current/amp.nam"),
                &["/configured"],
                Some("/home/user"),
                &["/last", "/current", "/configured", "/home/user", "/"],
            ),
            PathBuf::from("/last")
        );
        assert_eq!(
            chosen(
                Some("/missing-last"),
                Some("/current/amp.nam"),
                &["/configured"],
                Some("/home/user"),
                &["/current", "/configured", "/home/user", "/"],
            ),
            PathBuf::from("/current")
        );
        assert_eq!(
            chosen(
                Some("/missing-last"),
                Some("/missing-current/amp.nam"),
                &["/configured"],
                Some("/home/user"),
                &["/configured", "/home/user", "/"],
            ),
            PathBuf::from("/configured")
        );
        assert_eq!(
            chosen(
                None,
                None,
                &["/missing-configured"],
                Some("/home/user"),
                &["/home/user", "/"],
            ),
            PathBuf::from("/home/user")
        );
        assert_eq!(chosen(None, None, &[], None, &["/"]), PathBuf::from("/"));
        assert_eq!(chosen(None, None, &[], None, &[]), PathBuf::from("/"));
    }

    fn relative_to_current_dir(target: &Path) -> PathBuf {
        let current = std::env::current_dir().expect("current directory");
        let current_components: Vec<_> = current.components().collect();
        let target_components: Vec<_> = target.components().collect();
        let common = current_components
            .iter()
            .zip(target_components.iter())
            .take_while(|(left, right)| left == right)
            .count();
        let mut relative = PathBuf::new();
        for _ in common..current_components.len() {
            relative.push("..");
        }
        for component in &target_components[common..] {
            relative.push(component.as_os_str());
        }
        relative
    }

    #[test]
    fn the_start_folder_is_canonical_so_backspace_reaches_the_root() {
        let dir = TempDir::new("fb-canonical");
        let start = dir.path().join("sub");
        fs::create_dir_all(&start).expect("subfolder");
        let relative = relative_to_current_dir(&start);
        assert!(relative.is_relative(), "{relative:?}");
        let chosen = choose_start_dir(Some(&relative), None, &[], None, &|path| path.exists());
        assert_eq!(
            chosen,
            fs::canonicalize(&start).expect("canonical start folder")
        );
        let mut current = chosen;
        for _ in 0..10 {
            let Some(parent) = parent_dir(&current) else {
                break;
            };
            current = parent;
        }
        assert_eq!(current, PathBuf::from("/"));
        assert_eq!(parent_dir(&current), None);
    }

    #[test]
    fn a_start_folder_that_cannot_be_canonicalized_keeps_its_path() {
        let missing = PathBuf::from("relative/missing-folder");
        let chosen = choose_start_dir(Some(&missing), None, &[], None, &|_| true);
        assert_eq!(chosen, missing);
    }
}
