//! A panic outside the terminal thread must not restore the terminal or write
//! to stderr; the message is kept for the end of the process.
//!
//! The test lives in its own file because the panic hook is process-global.

use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

struct StderrCapture {
    saved: libc::c_int,
    path: std::path::PathBuf,
}

impl StderrCapture {
    fn start() -> Self {
        let path = std::env::temp_dir().join(format!(
            "nam-tui-stderr-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let file = std::fs::File::create(&path).expect("stderr capture file");
        // SAFETY: dup only duplicates the process's stderr descriptor.
        let saved = unsafe { libc::dup(libc::STDERR_FILENO) };
        assert!(saved >= 0, "dup(stderr)");
        // SAFETY: both descriptors are open; dup2 atomically points fd 2 at
        // the capture file until finish() restores the saved descriptor.
        let result = unsafe { libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO) };
        assert_eq!(result, libc::STDERR_FILENO, "dup2(stderr)");
        drop(file);
        Self { saved, path }
    }

    fn finish(self) -> String {
        // SAFETY: the saved descriptor is still open and fd 2 is the file.
        let result = unsafe { libc::dup2(self.saved, libc::STDERR_FILENO) };
        assert_eq!(result, libc::STDERR_FILENO, "restore stderr");
        // SAFETY: the saved descriptor is no longer needed.
        unsafe { libc::close(self.saved) };
        let text = std::fs::read_to_string(&self.path).expect("read captured stderr");
        let _ = std::fs::remove_file(&self.path);
        text
    }
}

#[test]
fn background_panics_do_not_touch_the_terminal() {
    let restores = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&restores);
    nam_tui::install_panic_hook(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    });

    let capture = StderrCapture::start();
    let handle = std::thread::Builder::new()
        .name("nam-audio".to_string())
        .spawn(|| panic!("audio thread exploded"))
        .expect("spawn nam-audio");
    assert!(handle.join().is_err(), "the named thread panicked");
    let stderr = capture.finish();

    assert_eq!(
        restores.load(Ordering::SeqCst),
        0,
        "the audio thread must not restore the terminal"
    );
    assert!(
        stderr.is_empty(),
        "the audio thread wrote to stderr: {stderr:?}"
    );
    let report = nam_tui::captured_panic().expect("the audio panic was kept");
    assert!(report.contains("nam-audio"), "report: {report}");
    assert!(report.contains("audio thread exploded"), "report: {report}");

    let printed_capture = StderrCapture::start();
    nam_tui::print_captured_panic();
    let printed = printed_capture.finish();
    assert!(
        printed.contains("audio thread exploded"),
        "the kept panic was not printed: {printed:?}"
    );

    let terminal_panic = std::panic::catch_unwind(|| panic!("terminal thread exploded"));
    assert!(terminal_panic.is_err(), "the terminal thread panicked");
    assert_eq!(
        restores.load(Ordering::SeqCst),
        1,
        "the terminal thread restores the terminal once"
    );
}
