//! Whole sessions of the interface, in a pseudo-terminal and on a card that
//! does not exist: what is read at the start is what is saved at the end,
//! however it ends.

use std::fs::{self, File};
use std::io::Read;
use std::io::Write;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(30);

struct Session {
    child: Child,
    terminal: Option<File>,
    root: PathBuf,
}

fn root(label: &str) -> PathBuf {
    let name = format!("nam-tui-session-{label}-{}", std::process::id());
    let root = std::env::temp_dir().join(name);
    let _ = fs::remove_dir_all(&root);
    fs::create_dir_all(root.join("nam-tui")).expect("folder");
    root
}

fn settings_path(root: &Path) -> PathBuf {
    root.join("nam-tui/settings.json")
}

/// A terminal of 120 × 40: our end, and that of the program.
fn terminal() -> (File, OwnedFd) {
    let (mut ours, mut theirs) = (-1, -1);
    let size = libc::winsize {
        ws_row: 40,
        ws_col: 120,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the two descriptors and the size are valid for the call, and null
    // asks for no name and default settings.
    let opened = unsafe {
        libc::openpty(
            &mut ours,
            &mut theirs,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &size,
        )
    };
    assert_eq!(opened, 0, "{}", std::io::Error::last_os_error());
    // SAFETY: openpty just gave these two descriptors, which nothing else owns.
    // Ours must not live on in the program: its terminal would never close.
    unsafe {
        libc::fcntl(ours, libc::F_SETFD, libc::FD_CLOEXEC);
        (File::from_raw_fd(ours), OwnedFd::from_raw_fd(theirs))
    }
}

impl Session {
    fn start(root: PathBuf) -> Self {
        Self::start_with(root, None)
    }

    /// Its standard input is the terminal, unless another one is given.
    fn start_with(root: PathBuf, input: Option<Stdio>) -> Self {
        let (ours, theirs) = terminal();
        let end = || theirs.try_clone().expect("terminal");
        let mut command = Command::new(env!("CARGO_BIN_EXE_nam-tui"));
        command
            .args(["--device", "hw:CARD=__nam_tui_missing__,DEV=0"])
            .env("HOME", &root)
            .env("XDG_CONFIG_HOME", &root)
            .env("XDG_DATA_HOME", &root)
            .env("TERM", "xterm")
            .stdin(input.unwrap_or_else(|| end().into()))
            .stdout(end())
            .stderr(end());
        // SAFETY: setsid and ioctl are async-signal-safe.  They make the
        // terminal that of the program, which a window that closes then warns.
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(1, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().expect("run nam-tui");
        let mut session = Self {
            child,
            terminal: Some(ours),
            root,
        };
        session.wait_for("quit");
        session
    }

    /// Reads the screen until it says `text`.
    fn wait_for(&mut self, text: &str) {
        let terminal = self.terminal.as_mut().expect("terminal");
        let (start, mut seen) = (Instant::now(), Vec::new());
        while !String::from_utf8_lossy(&seen).contains(text) {
            assert!(start.elapsed() < PATIENCE, "no {text:?} on the screen");
            let mut poll = libc::pollfd {
                fd: terminal.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: poll is one valid pollfd, and the count says so.
            if unsafe { libc::poll(&mut poll, 1, 100) } > 0 {
                let mut bytes = [0; 4096];
                let read = terminal.read(&mut bytes).expect("screen");
                seen.extend_from_slice(&bytes[..read]);
            }
        }
    }

    fn press(&mut self, keys: &str) {
        let terminal = self.terminal.as_mut().expect("terminal");
        terminal.write_all(keys.as_bytes()).expect("keys");
    }

    /// Input goes up by 1 dB; the help, opened next, says that it did.  Only a
    /// word of it: what is on the screen already is not written again.
    fn change_the_input(&mut self) {
        self.press("\x1b[C?");
        self.wait_for("click-free");
    }

    fn signal(&self, signal: libc::c_int) {
        // SAFETY: kill has no memory-safety requirement; the child is ours and
        // not waited for yet.
        assert_eq!(unsafe { libc::kill(self.child.id() as i32, signal) }, 0);
    }

    /// The way it ended, and what it left in the settings.
    fn end(mut self) -> (ExitStatus, serde_json::Value) {
        let start = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().expect("status") {
                break status;
            }
            if start.elapsed() > PATIENCE {
                let _ = self.child.kill();
                panic!("nam-tui is still running");
            }
            // It may still write to its terminal, which must not fill up.
            if let Some(terminal) = &mut self.terminal {
                let mut poll = libc::pollfd {
                    fd: terminal.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: poll is one valid pollfd, and the count says so.
                if unsafe { libc::poll(&mut poll, 1, 10) } > 0 {
                    let _ = terminal.read(&mut [0; 4096]);
                }
            } else {
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let saved = fs::read(settings_path(&self.root)).expect("settings");
        let saved = serde_json::from_slice(&saved).expect("JSON");
        (status, saved)
    }
}

/// With `q`, a signal, or a window that closes.
#[test]
fn what_changes_in_a_session_is_saved_however_it_ends() {
    type End = fn(&mut Session);
    let ends: [(&str, End); 5] = [
        ("q", |session| session.press("?q")),
        ("window", |session| session.terminal = None),
        ("hangup", |session| session.signal(libc::SIGHUP)),
        ("term", |session| session.signal(libc::SIGTERM)),
        ("int", |session| session.signal(libc::SIGINT)),
    ];
    for (name, end) in ends {
        let root = root(name);
        let before = r#"{"input_db":-3.0,"output_db":-7.5,"interface_dbu":9.5,
            "gate_enabled":true,"gate_type":"classic","gate_classic_fade_ms":21,
            "limiter":"soft","layers":3}"#;
        fs::write(settings_path(&root), before).expect("settings");
        let mut session = Session::start(root.clone());
        session.change_the_input();
        end(&mut session);
        let (status, saved) = session.end();
        // Not killed; the card is missing, hence 1.
        assert_eq!(status.code(), Some(1), "{name}: {status}");
        assert_eq!(saved["input_db"], -2.0, "{name}");
        // What was not touched went through the controls and back.
        assert_eq!(saved["output_db"], -7.5, "{name}");
        assert_eq!(saved["interface_dbu"], 9.5, "{name}");
        assert_eq!(saved["gate_enabled"], true, "{name}");
        assert_eq!(saved["gate_type"], "classic", "{name}");
        assert_eq!(saved["gate_classic_fade_ms"], 21, "{name}");
        assert_eq!(saved["limiter"], "soft", "{name}");
        assert_eq!(saved["layers"], 3, "{name}");
        fs::remove_dir_all(root).expect("cleanup");
    }
}

/// A window can close while the interface is busy, here with an IR to read: it
/// must look again before it goes on reading the keys.
#[test]
fn a_window_that_closes_while_the_interface_is_busy_saves_the_session() {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let ir = fixtures.join("irs/orange_v30_sm57.wav");
    let preset = serde_json::json!({ "ir": ir, "cab_enabled": true, "input_db": 4.5 });
    let root = root("busy");
    let presets = root.join("nam-tui/presets");
    fs::create_dir_all(&presets).expect("folder");
    fs::write(presets.join("zqzqzq.json"), preset.to_string()).expect("preset");
    for wait in [1, 3, 5, 8, 12] {
        fs::write(settings_path(&root), "{}").expect("settings");
        let mut session = Session::start(root.clone());
        session.press("\t\t\t\t\t");
        session.wait_for("zqzqzq");
        session.press("\r");
        std::thread::sleep(Duration::from_millis(wait));
        session.terminal = None;
        let (status, saved) = session.end();
        assert_eq!(status.code(), Some(1), "{wait} ms: {status}");
        assert!(saved["input_db"].is_number(), "{wait} ms");
    }
    fs::remove_dir_all(root).expect("cleanup");
}

/// Without a terminal as its standard input, the interface reads the keys, and
/// sees the window close, on the terminal it belongs to.
#[test]
fn a_session_without_a_standard_input_is_saved_too() {
    for close in [false, true] {
        let root = root(if close { "closed" } else { "redirected" });
        fs::write(settings_path(&root), r#"{"input_db":-3.0}"#).expect("settings");
        let mut session = Session::start_with(root.clone(), Some(Stdio::null()));
        session.change_the_input();
        if close {
            session.terminal = None;
        } else {
            session.press("?q");
        }
        let (status, saved) = session.end();
        assert_eq!(status.code(), Some(1), "{status}");
        assert_eq!(saved["input_db"], -2.0);
        fs::remove_dir_all(root).expect("cleanup");
    }
}

#[test]
fn settings_that_cannot_be_read_are_kept() {
    let root = root("unreadable");
    for (number, before) in [r#"{"input_db":-3.0,}"#, r#"{"version":99,"input_db":-3.0}"#]
        .into_iter()
        .enumerate()
    {
        fs::write(settings_path(&root), before).expect("settings");
        let mut session = Session::start(root.clone());
        session.change_the_input();
        session.press("?q");
        let (_, saved) = session.end();
        assert_eq!(saved["input_db"], 1.0);
        let name = ["settings.json.bad", "settings.json.bad2"][number];
        let kept = fs::read_to_string(root.join("nam-tui").join(name)).expect("kept");
        assert_eq!(kept, before);
    }
    fs::remove_dir_all(root).expect("cleanup");
}

/// The model saved by content is found in the default folder, and it is the one
/// that the session keeps.
#[test]
fn a_model_that_moved_is_found_at_the_start() {
    let root = root("moved");
    let models = root.join(".local/share/nam/models");
    fs::create_dir_all(&models).expect("folder");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models");
    fs::copy(fixtures.join("linear.nam"), models.join("aa.nam")).expect("another amp");
    fs::copy(fixtures.join("lstm_small.nam"), models.join("zz.nam")).expect("mine");
    let before = r#"{"model":"/nonexistent/zz.nam","model_basename":"zz.nam"}"#;
    fs::write(settings_path(&root), before).expect("settings");
    let mut session = Session::start(root.clone());
    session.press("q");
    let (_, saved) = session.end();
    let found = models.join("zz.nam");
    assert_eq!(saved["model"].as_str(), found.to_str());
    fs::remove_dir_all(root).expect("cleanup");
}
