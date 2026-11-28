//! Minimal safe wrappers around the parts of libasound used by nam-tui.
//!
//! The host intentionally talks to `hw:` PCMs only.  No ALSA plugin graph,
//! conversion plugin, resampler or sound server is involved.

pub mod devices;
pub mod pcm;

use std::ffi::CStr;
use std::os::raw::c_char;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Arc;

use alsa_sys::snd_strerror;

use crate::shared::EngineShared;

static ERROR_ENGINE: AtomicPtr<EngineShared> = AtomicPtr::new(std::ptr::null_mut());

extern "C" {
    fn nam_alsa_set_error_handler(cb: Option<unsafe extern "C" fn(*const c_char)>);
}

/// Keeps the engine alive while the process-wide libasound callback can use it.
pub struct ErrorHandlerGuard {
    _engine: Arc<EngineShared>,
}

impl Drop for ErrorHandlerGuard {
    fn drop(&mut self) {
        uninstall_error_handler();
    }
}

/// Routes libasound diagnostics to telemetry instead of stderr.
///
/// # Safety invariants
///
/// The handler is installed before any thread that can call ALSA is created
/// and removed only after those threads have been joined. libasound may invoke
/// the callback from any such thread, including the SCHED_FIFO audio thread.
/// The engine pointer is therefore valid for the whole installed interval.
/// The callback itself is real-time safe: `SharedText::write` uses `try_lock`
/// and performs no allocation, and the C shim formats into a stack buffer with
/// `vsnprintf`.
pub fn install_error_handler(engine: &Arc<EngineShared>) -> ErrorHandlerGuard {
    ERROR_ENGINE.store(Arc::as_ptr(engine).cast_mut(), Ordering::Release);
    // SAFETY: the handler is installed before any ALSA-using thread is spawned
    // and this call only registers the static callback; the guard keeps the
    // engine pointer valid until after all such threads are joined.
    unsafe {
        nam_alsa_set_error_handler(Some(alsa_error_callback));
    }
    ErrorHandlerGuard {
        _engine: Arc::clone(engine),
    }
}

fn uninstall_error_handler() {
    ERROR_ENGINE.store(std::ptr::null_mut(), Ordering::Release);
    // SAFETY: the guard is dropped only after every ALSA-using thread has been
    // joined; unregistering the static callback cannot leave an in-flight call.
    unsafe {
        nam_alsa_set_error_handler(None);
    }
}

// SAFETY: libasound calls this from any thread that uses ALSA, but the handler
// is installed before such threads exist and removed after their join. The
// `Arc<EngineShared>` guard keeps the pointee alive; `message` is NUL-terminated
// and checked for null. The callback does not allocate, lock or block.
unsafe extern "C" fn alsa_error_callback(message: *const c_char) {
    if message.is_null() {
        return;
    }
    let pointer = ERROR_ENGINE.load(Ordering::Acquire);
    if pointer.is_null() {
        return;
    }
    // SAFETY: the pointer was published by `install_error_handler` and is kept alive by its guard for the whole installed interval.
    let engine = unsafe { &*pointer };
    // SAFETY: libasound supplies a NUL-terminated message; it is copied immediately and never retained.
    let bytes = unsafe { CStr::from_ptr(message) }.to_bytes();
    engine.telemetry.alsa_message.write(bytes);
}

pub fn error_text(code: i32) -> String {
    // SAFETY: snd_strerror returns a static NUL-terminated string for a valid
    // ALSA error code; it is checked for null below.
    let pointer = unsafe { snd_strerror(code) };
    if pointer.is_null() {
        return format!("ALSA error {code}");
    }
    // SAFETY: snd_strerror returned a static NUL-terminated string, checked non-null above.
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

/// # Safety
///
/// `pointer` must be null or point to a valid NUL-terminated C string that
/// remains alive for the duration of this call.
pub(crate) unsafe fn c_string(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    // SAFETY: caller guarantees a valid NUL-terminated string.
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_handler_guard_clears_the_pointer_on_drop() {
        let engine = Arc::new(EngineShared::new());
        let guard = install_error_handler(&engine);
        assert!(!ERROR_ENGINE.load(Ordering::Acquire).is_null());
        drop(guard);
        assert!(ERROR_ENGINE.load(Ordering::Acquire).is_null());
    }
}
