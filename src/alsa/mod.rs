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

/// Routes libasound diagnostics to telemetry instead of stderr.  This must be
/// installed before the terminal enters the alternate screen.
pub fn install_error_handler(engine: &Arc<EngineShared>) -> ErrorHandlerGuard {
    ERROR_ENGINE.store(Arc::as_ptr(engine).cast_mut(), Ordering::Release);
    unsafe {
        nam_alsa_set_error_handler(Some(alsa_error_callback));
    }
    ErrorHandlerGuard {
        _engine: Arc::clone(engine),
    }
}

fn uninstall_error_handler() {
    ERROR_ENGINE.store(std::ptr::null_mut(), Ordering::Release);
    unsafe {
        nam_alsa_set_error_handler(None);
    }
}

unsafe extern "C" fn alsa_error_callback(message: *const c_char) {
    if message.is_null() {
        return;
    }
    let pointer = ERROR_ENGINE.load(Ordering::Acquire);
    if pointer.is_null() {
        return;
    }
    let engine = unsafe { &*pointer };
    let bytes = unsafe { CStr::from_ptr(message) }.to_bytes();
    engine.telemetry.alsa_message.write(bytes);
}

pub fn error_text(code: i32) -> String {
    let pointer = unsafe { snd_strerror(code) };
    if pointer.is_null() {
        return format!("erreur ALSA {code}");
    }
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn c_string(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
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
