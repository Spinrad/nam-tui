//! Panic reporting that keeps the terminal owned by its thread.
//!
//! The real-time audio thread and the loader thread must never write to the
//! terminal while the interface is drawing.  A panic on one of them is kept in
//! a global slot and printed once, by `main`, after the terminal has been
//! restored by the normal path.

use std::any::Any;
use std::backtrace::{Backtrace, BacktraceStatus};
use std::io::Write;
use std::panic::{self, PanicHookInfo};
use std::sync::OnceLock;
use std::thread::{self, ThreadId};

/// What the hook does for the thread that panicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanicAction {
    /// The terminal owner: restore the terminal, then run the previous hook.
    MainThread,
    /// Any other thread: keep the report, touch neither the terminal nor
    /// stderr.
    BackgroundThread,
}

/// Chooses the action from the only fact the hook needs.
pub fn panic_action(is_main_thread: bool) -> PanicAction {
    if is_main_thread {
        PanicAction::MainThread
    } else {
        PanicAction::BackgroundThread
    }
}

/// The thread that owns the terminal: the one that installed the hook.  In
/// nam-tui that is the process main thread.
static TERMINAL_THREAD: OnceLock<ThreadId> = OnceLock::new();

/// The first background panic, rendered in the default hook's form.  A second
/// panic does not replace it.
static CAPTURED_PANIC: OnceLock<String> = OnceLock::new();

/// Installs the panic hook, with the terminal restoration injected so tests
/// can observe it.
///
/// The terminal owner restores the terminal and then runs the previous hook,
/// exactly as before.  Every other thread renders the report into
/// `CAPTURED_PANIC` instead: no terminal, no stderr.  The payload is already
/// allocated, so rendering may allocate too; the slot is a `OnceLock`, which
/// never holds a lock the terminal owner takes.
pub fn install_panic_hook(restore: impl Fn() + Send + Sync + 'static) {
    let _ = TERMINAL_THREAD.set(thread::current().id());
    let original = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let is_main_thread = TERMINAL_THREAD
            .get()
            .is_some_and(|owner| *owner == thread::current().id());
        match panic_action(is_main_thread) {
            PanicAction::MainThread => {
                restore();
                original(info);
            }
            PanicAction::BackgroundThread => {
                let _ = CAPTURED_PANIC.set(render_report(info));
            }
        }
    }));
}

/// Writes the kept background panic, if any, to stderr.  Called by `main` once
/// the terminal has been restored by the normal path.
pub fn print_captured_panic() {
    if let Some(text) = CAPTURED_PANIC.get() {
        // Write the descriptor directly: this must not go through the output
        // capture a test harness installs, and it is stderr in every case.
        let _ = std::io::stderr().write_all(text.as_bytes());
    }
}

/// The kept background panic, rendered in the default hook's form.
pub fn captured_panic() -> Option<&'static str> {
    CAPTURED_PANIC.get().map(String::as_str)
}

fn payload_text(payload: &(dyn Any + Send)) -> &str {
    if let Some(message) = payload.downcast_ref::<&str>() {
        message
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.as_str()
    } else {
        "Box<dyn Any>"
    }
}

fn render_report(info: &PanicHookInfo<'_>) -> String {
    let name = thread::current().name().unwrap_or("<unnamed>").to_string();
    let message = payload_text(info.payload());
    let mut text = match info.location() {
        Some(location) => format!(
            "thread '{name}' panicked at {}:{}:{}:\n{message}\n",
            location.file(),
            location.line(),
            location.column()
        ),
        None => format!("thread '{name}' panicked at <unknown>:\n{message}\n"),
    };
    append_backtrace(&mut text, &Backtrace::capture());
    text
}

fn append_backtrace(text: &mut String, backtrace: &Backtrace) {
    if backtrace.status() == BacktraceStatus::Captured {
        text.push_str(&format!("{backtrace}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_main_thread_restores_the_terminal() {
        assert_eq!(panic_action(true), PanicAction::MainThread);
        assert_eq!(panic_action(false), PanicAction::BackgroundThread);
    }

    #[test]
    fn a_captured_backtrace_is_appended() {
        let mut text = String::from("thread 'x' panicked at a.rs:1:1:\nmessage\n");
        append_backtrace(&mut text, &Backtrace::force_capture());
        assert!(
            text.contains("panic_hook"),
            "the report carries no frames: {text}"
        );
    }
}
