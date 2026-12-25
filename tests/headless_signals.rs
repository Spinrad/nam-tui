//! Signals without the interface, in a single-threaded process: no other
//! thread can receive the blocked signal before the wait does.

use std::process::Command;
use std::time::Duration;

fn main() {
    nam_tui::block_signals().expect("block signals");
    let process = std::process::id().to_string();
    let status = Command::new("kill")
        .arg("-INT")
        .arg(&process)
        .status()
        .expect("run kill");
    assert!(status.success(), "kill -INT {process} failed");
    assert!(nam_tui::wait_for_signal(Duration::from_secs(2)));
    assert!(!nam_tui::wait_for_signal(Duration::from_millis(1)));
}
