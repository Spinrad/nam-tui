//! Lightweight allocation detector for the audio thread.
//!
//! A Rust global allocator can only observe Rust allocations. Those of the
//! linked NAM engine, which is also Rust, are counted; native allocator calls
//! from other libraries, such as ALSA and the C library, are not. The
//! detector is therefore a diagnostic, not a proof of real-time safety.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    static IN_AUDIO: Cell<bool> = const { Cell::new(false) };
}

static AUDIO_ALLOCS: AtomicU64 = AtomicU64::new(0);
static AUDIO_DEALLOCS: AtomicU64 = AtomicU64::new(0);

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn enter_audio() {
    IN_AUDIO.with(|flag| flag.set(true));
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn leave_audio() {
    IN_AUDIO.with(|flag| flag.set(false));
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn allocations() -> u64 {
    AUDIO_ALLOCS.load(Ordering::Relaxed)
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn deallocations() -> u64 {
    AUDIO_DEALLOCS.load(Ordering::Relaxed)
}

pub struct TrackingAllocator;

fn in_audio() -> bool {
    IN_AUDIO.try_with(|flag| flag.get()).unwrap_or(false)
}

// SAFETY: every method forwards the caller's layout and pointer unchanged to
// the System allocator; counting uses only atomics and never allocates.
unsafe impl GlobalAlloc for TrackingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if in_audio() {
            AUDIO_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: the layout is forwarded unchanged to the System allocator,
        // which fulfils the GlobalAlloc contract for this call.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if in_audio() {
            AUDIO_DEALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: ptr/layout came from this allocator's matching allocation and
        // are forwarded unchanged to System::dealloc.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if in_audio() {
            AUDIO_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: ptr/layout came from this allocator; System::realloc receives
        // the same layout and the new size unchanged.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if in_audio() {
            AUDIO_ALLOCS.fetch_add(1, Ordering::Relaxed);
        }
        // SAFETY: layout is forwarded unchanged to System::alloc_zeroed.
        unsafe { System.alloc_zeroed(layout) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_allocations_and_deallocations_during_audio_scope() {
        let allocations_before = allocations();
        let deallocations_before = deallocations();
        {
            enter_audio();
            let value = Box::new([7u8; 64]);
            std::hint::black_box(&value);
            drop(value);
            leave_audio();
        }
        assert!(allocations() > allocations_before);
        assert!(deallocations() > deallocations_before);
    }
}
