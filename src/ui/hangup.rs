//! The end of a session that nobody quits: its window closed, its connection
//! lost, the machine stopped.  The interface leaves as with `q`, so that the
//! settings are saved.

use std::fs::File;
use std::io::{self, IsTerminal};
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crossterm::event::{self, Event};

static ASKED: AtomicBool = AtomicBool::new(false);

/// How long the interface has to notice, in seconds; then the signal ends the
/// program, as it would have.
const PATIENCE: libc::c_uint = 5;
const PAUSE: Duration = Duration::from_millis(16);

extern "C" fn ask(_signal: libc::c_int) {
    // A window that closes can say it twice: the first one counts.
    if !ASKED.swap(true, Ordering::Relaxed) {
        // SAFETY: alarm is async-signal-safe and touches no memory of ours.
        unsafe { libc::alarm(PATIENCE) };
    }
}

/// From now on, these signals ask the interface to quit.
pub fn quit_on_signals() -> io::Result<()> {
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
        // SAFETY: an all-zero sigaction is valid: no flag, no blocked signal.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = ask as extern "C" fn(libc::c_int) as usize;
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: action is a valid sigaction, whose handler only stores to an
        // atomic and calls alarm; null asks not to read the previous action.
        if unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// The interface has noticed: the rest takes the time it needs.
pub(super) fn quitting() {
    // SAFETY: alarm has no memory-safety requirement; 0 cancels it.
    unsafe { libc::alarm(0) };
}

/// The keys, one event at a time.  Once the terminal is gone, crossterm reads it
/// for ever, so this looks before each one.
pub(super) struct Keyboard {
    /// The terminal, if it is not the standard input: crossterm reads this one.
    terminal: Option<File>,
    gone: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Input {
    Quiet,
    Ready,
    Gone,
}

impl Keyboard {
    pub(super) fn new() -> io::Result<Self> {
        let terminal = match io::stdin().is_terminal() {
            true => None,
            false => Some(File::open("/dev/tty")?),
        };
        Ok(Self {
            terminal,
            gone: false,
        })
    }

    /// The next event, waited for no longer than `timeout`; none once the
    /// interface must quit.
    pub(super) fn next(&mut self, timeout: Duration) -> io::Result<Option<Event>> {
        if self.must_quit() {
            return Ok(None);
        }
        let terminal = match &self.terminal {
            Some(terminal) => terminal.as_raw_fd(),
            None => libc::STDIN_FILENO,
        };
        let input = look(terminal, timeout);
        if input == Input::Gone {
            self.gone = true;
        } else if event::poll(Duration::ZERO)? {
            return event::read().map(Some);
        } else if input == Input::Ready {
            // Crossterm leaves the end of a long paste where it is until the next
            // key: without a pause, this would turn round it at full speed.
            std::thread::sleep(PAUSE);
        }
        Ok(None)
    }

    /// The terminal is gone, or a signal has come.
    pub(super) fn must_quit(&self) -> bool {
        self.gone || ASKED.load(Ordering::Relaxed)
    }
}

fn look(terminal: libc::c_int, timeout: Duration) -> Input {
    let mut poll = libc::pollfd {
        fd: terminal,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: poll is one valid pollfd, and the count says so.  An interruption
    // leaves revents at 0: the next turn waits again.
    unsafe { libc::poll(&mut poll, 1, timeout.as_millis() as libc::c_int) };
    match poll.revents {
        0 => Input::Quiet,
        libc::POLLIN => Input::Ready,
        _ => Input::Gone,
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::net::UnixStream;
    use std::time::Instant;

    use super::*;

    #[test]
    fn a_terminal_is_there_until_its_other_end_closes() {
        let (ours, mut theirs) = UnixStream::pair().expect("pair");
        let look = |ms| look(ours.as_raw_fd(), Duration::from_millis(ms));
        let start = Instant::now();
        assert_eq!(look(20), Input::Quiet);
        assert!(start.elapsed() >= Duration::from_millis(20));
        theirs.write_all(b"q").expect("key");
        assert_eq!(look(10_000), Input::Ready);
        drop(theirs);
        assert_eq!(look(10_000), Input::Gone);
        assert!(start.elapsed() < Duration::from_secs(10));
    }
}
