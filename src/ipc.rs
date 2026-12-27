//! Bounded lock-free single-producer/single-consumer queues and messages.
//!
//! A queue is constructed once and immediately split into a unique [`Producer`]
//! and [`Consumer`].  The handles are not cloneable and their methods take
//! `&mut self`, so the compiler enforces the single-producer/single-consumer
//! contract instead of relying on a comment.

use std::cell::UnsafeCell;
use std::mem::MaybeUninit;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

pub const MODEL_PATH_MAX: usize = 4096;

#[repr(align(64))]
struct Padded<T>(T);

struct Inner<T, const N: usize> {
    slots: [UnsafeCell<MaybeUninit<T>>; N],
    head: Padded<AtomicUsize>,
    tail: Padded<AtomicUsize>,
}

// SAFETY: `Inner` is shared only through the unique Producer and Consumer
// endpoints. `T: Send` is required because a value written on the producer
// thread is moved to and read on the consumer thread. The producer writes a slot before its Release store to `tail`;
// the consumer reads `tail` with Acquire before reading that slot. `head` is
// advanced with Release only after `assume_init_read`. The ring index arithmetic
// keeps at most N-1 live slots, so the two sides never access the same slot.
unsafe impl<T: Send, const N: usize> Sync for Inner<T, N> {}

impl<T, const N: usize> Inner<T, N> {
    fn new() -> Self {
        assert!(N.is_power_of_two(), "queue capacity must be a power of two");
        assert!(N >= 2, "queue must have at least one usable slot");
        Self {
            slots: std::array::from_fn(|_| UnsafeCell::new(MaybeUninit::uninit())),
            head: Padded(AtomicUsize::new(0)),
            tail: Padded(AtomicUsize::new(0)),
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn len(&self) -> usize {
        let tail = self.tail.0.load(Ordering::Acquire);
        let head = self.head.0.load(Ordering::Acquire);
        tail.wrapping_sub(head)
    }
}

impl<T, const N: usize> Drop for Inner<T, N> {
    fn drop(&mut self) {
        while self.head.0.load(Ordering::Relaxed) != self.tail.0.load(Ordering::Relaxed) {
            let head = self.head.0.load(Ordering::Relaxed);
            let index = head & (N - 1);
            // SAFETY: both endpoints are gone when Inner is dropped; every
            // remaining slot in [head, tail) is initialized, and each is
            // dropped exactly once while head advances.
            unsafe {
                (*self.slots[index].get()).assume_init_drop();
            }
            self.head.0.store(head.wrapping_add(1), Ordering::Relaxed);
        }
    }
}

pub struct SpscQueue<T, const N: usize> {
    inner: Arc<Inner<T, N>>,
}

impl<T, const N: usize> SpscQueue<T, N> {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Inner::new()),
        }
    }

    /// Splits the queue into its unique producer and consumer endpoints.
    pub fn split(self) -> (Producer<T, N>, Consumer<T, N>) {
        (
            Producer {
                inner: Arc::clone(&self.inner),
            },
            Consumer { inner: self.inner },
        )
    }
}

impl<T, const N: usize> Default for SpscQueue<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

pub struct Producer<T, const N: usize> {
    inner: Arc<Inner<T, N>>,
}

impl<T, const N: usize> Producer<T, N> {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub const fn capacity(&self) -> usize {
        N - 1
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_full(&self) -> bool {
        self.len() >= self.capacity()
    }

    /// Pushes a value, returning it unchanged when the queue is full.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn push(&mut self, value: T) -> std::result::Result<(), T> {
        let tail = self.inner.tail.0.load(Ordering::Relaxed);
        let head = self.inner.head.0.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= N - 1 {
            return Err(value);
        }
        let index = tail & (N - 1);
        // SAFETY: this slot is not visible to the consumer until the release
        // store below, and the endpoint is the unique producer.
        unsafe {
            (*self.inner.slots[index].get()).write(value);
        }
        self.inner
            .tail
            .0
            .store(tail.wrapping_add(1), Ordering::Release);
        Ok(())
    }
}

pub struct Consumer<T, const N: usize> {
    inner: Arc<Inner<T, N>>,
}

impl<T, const N: usize> Consumer<T, N> {
    #[cfg(test)]
    pub const fn capacity(&self) -> usize {
        N - 1
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[cfg(test)]
    pub fn is_full(&self) -> bool {
        self.len() >= self.capacity()
    }

    /// Pops a value, moving it out of the queue.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn pop(&mut self) -> Option<T> {
        let head = self.inner.head.0.load(Ordering::Relaxed);
        let tail = self.inner.tail.0.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let index = head & (N - 1);
        // SAFETY: the producer released this slot and only this consumer reads
        // it; the value is moved out and the slot becomes uninitialized.
        let value = unsafe { (*self.inner.slots[index].get()).assume_init_read() };
        self.inner
            .head
            .0
            .store(head.wrapping_add(1), Ordering::Release);
        Some(value)
    }
}

#[derive(Clone, Copy)]
pub struct ModelPath {
    bytes: [u8; MODEL_PATH_MAX],
    len: u16,
}

impl ModelPath {
    pub fn from_path(path: &Path) -> Option<Self> {
        use std::os::unix::ffi::OsStrExt;
        let source = path.as_os_str().as_bytes();
        if source.is_empty() || source.len() >= MODEL_PATH_MAX {
            return None;
        }
        let mut bytes = [0u8; MODEL_PATH_MAX];
        bytes[..source.len()].copy_from_slice(source);
        Some(Self {
            bytes,
            len: source.len() as u16,
        })
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len as usize]
    }

    pub fn display(&self) -> String {
        String::from_utf8_lossy(self.as_bytes()).into_owned()
    }

    pub fn to_path_buf(&self) -> PathBuf {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(self.as_bytes()))
    }
}

#[derive(Clone, Copy)]
// The command queue is deliberately fixed-size and allocation-free on the
// audio side; the large variant is copied into a preallocated ring slot.
#[allow(clippy::large_enum_variant)]
pub enum AudioCommand {
    LoadModel(ModelPath),
    /// Reload the playing model at its applied quality.
    ReloadModel,
    /// Apply `EngineShared::pending_config` and reopen the ALSA streams.
    Reconfigure,
    Quit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fifo_and_wraparound() {
        let (mut tx, mut rx) = SpscQueue::<u32, 8>::new().split();
        assert!(rx.is_empty());
        for value in 0..7 {
            assert!(tx.push(value).is_ok());
        }
        assert!(tx.is_full());
        assert!(tx.push(99).is_err());
        for value in 0..7 {
            assert_eq!(rx.pop(), Some(value));
        }
        assert_eq!(rx.pop(), None);
        for value in 100..110 {
            assert!(tx.push(value).is_ok());
            assert_eq!(rx.pop(), Some(value));
        }
    }

    #[cfg(miri)]
    const STRESS_VALUES: u64 = 300;
    #[cfg(not(miri))]
    const STRESS_VALUES: u64 = 50_000;
    #[cfg(miri)]
    const STRESS_CAPACITY: usize = 8;
    #[cfg(not(miri))]
    const STRESS_CAPACITY: usize = 1024;

    #[test]
    fn two_threads_preserve_order() {
        let (mut tx, mut rx) = SpscQueue::<u64, STRESS_CAPACITY>::new().split();
        let producer = std::thread::spawn(move || {
            for value in 0..STRESS_VALUES {
                while tx.push(value).is_err() {
                    std::hint::spin_loop();
                }
            }
        });
        let mut expected = 0u64;
        while expected < STRESS_VALUES {
            match rx.pop() {
                Some(value) => {
                    assert_eq!(value, expected);
                    expected += 1;
                }
                None => std::hint::spin_loop(),
            }
        }
        producer.join().expect("producer");
    }

    #[test]
    fn capacity_and_lengths_are_exact_on_both_endpoints() {
        let (mut tx, mut rx) = SpscQueue::<u8, 8>::new().split();
        assert_eq!(tx.capacity(), 7);
        assert_eq!(rx.capacity(), 7);
        assert_eq!(tx.len(), 0);
        assert_eq!(rx.len(), 0);
        assert!(tx.is_empty());
        assert!(rx.is_empty());
        assert!(!tx.is_full());
        assert!(!rx.is_full());
        for value in 0..7 {
            assert!(tx.push(value).is_ok());
            assert_eq!(tx.len(), value as usize + 1);
            assert_eq!(rx.len(), value as usize + 1);
        }
        assert!(tx.is_full());
        assert!(rx.is_full());
        assert!(!tx.is_empty());
        assert!(!rx.is_empty());
        assert_eq!(rx.len(), 7);
        assert_eq!(rx.pop(), Some(0));
        assert_eq!(tx.len(), 6);
        assert_eq!(rx.len(), 6);
        assert!(!tx.is_full());
        assert!(!rx.is_full());
        while rx.pop().is_some() {}
        assert!(tx.is_empty());
        assert!(rx.is_empty());
        assert_eq!(rx.len(), 0);
    }

    #[test]
    fn wrap_around_reuses_slots_many_times() {
        let (mut tx, mut rx) = SpscQueue::<u32, 4>::new().split();
        for value in 0..1000u32 {
            assert!(tx.push(value).is_ok());
            assert_eq!(rx.pop(), Some(value));
            assert!(rx.is_empty());
            assert_eq!(rx.len(), 0);
        }
        for value in 1000..1003u32 {
            assert!(tx.push(value).is_ok());
        }
        assert!(tx.is_full());
        assert!(tx.push(9999).is_err());
        for value in 1000..1003u32 {
            assert_eq!(rx.pop(), Some(value));
        }
        assert!(rx.is_empty());
    }

    #[test]
    fn alternating_full_and_empty_keeps_fifo() {
        let (mut tx, mut rx) = SpscQueue::<u32, 4>::new().split();
        for round in 0..50u32 {
            for offset in 0..3u32 {
                assert!(tx.push(round * 10 + offset).is_ok());
            }
            assert!(tx.is_full());
            assert!(tx.push(u32::MAX).is_err());
            for offset in 0..3u32 {
                assert_eq!(rx.pop(), Some(round * 10 + offset));
            }
            assert!(rx.is_empty());
        }
    }

    #[test]
    fn dropping_non_empty_queue_drops_remaining_values_once() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use std::sync::Arc;

        struct Tracked(Arc<AtomicUsize>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.fetch_add(1, AtomicOrdering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let (mut tx, mut rx) = SpscQueue::<Tracked, 4>::new().split();
        for _ in 0..100 {
            assert!(tx.push(Tracked(Arc::clone(&drops))).is_ok());
            assert!(rx.pop().is_some());
        }
        drops.store(0, AtomicOrdering::Relaxed);
        for _ in 0..3 {
            assert!(tx.push(Tracked(Arc::clone(&drops))).is_ok());
        }
        drop(tx);
        drop(rx);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 3);
    }

    #[test]
    fn model_path_bounds_are_checked() {
        use std::os::unix::ffi::OsStrExt;
        assert!(ModelPath::from_path(Path::new("")).is_none());
        let empty = Path::new(std::ffi::OsStr::from_bytes(b""));
        assert!(ModelPath::from_path(empty).is_none());
        let max_bytes = vec![b'x'; MODEL_PATH_MAX - 1];
        let max = Path::new(std::ffi::OsStr::from_bytes(&max_bytes));
        assert!(ModelPath::from_path(max).is_some());
        let too_long_bytes = vec![b'x'; MODEL_PATH_MAX];
        let too_long = Path::new(std::ffi::OsStr::from_bytes(&too_long_bytes));
        assert!(ModelPath::from_path(too_long).is_none());
    }

    #[test]
    fn model_path_preserves_non_utf8_bytes() {
        use std::os::unix::ffi::OsStrExt;
        let path = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/nam-\xff.nam"));
        let model = ModelPath::from_path(path).expect("fits");
        assert_eq!(model.as_bytes(), b"/tmp/nam-\xff.nam");
        assert_eq!(model.to_path_buf().as_os_str().as_bytes(), model.as_bytes());
    }

    #[test]
    fn model_path_uses_raw_unix_bytes() {
        let path = Path::new("/tmp/simple.nam");
        let model = ModelPath::from_path(path).expect("path fits");
        assert_eq!(model.as_bytes(), b"/tmp/simple.nam");
        assert_eq!(model.display(), "/tmp/simple.nam");
    }

    #[test]
    fn queue_moves_non_copy_values_and_drops_them() {
        use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
        use std::sync::Arc;

        struct Tracked(Arc<AtomicUsize>);
        impl Drop for Tracked {
            fn drop(&mut self) {
                self.0.fetch_add(1, AtomicOrdering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let (mut tx, mut rx) = SpscQueue::<Tracked, 4>::new().split();
        assert!(tx.push(Tracked(Arc::clone(&drops))).is_ok());
        assert!(tx.push(Tracked(Arc::clone(&drops))).is_ok());
        assert!(tx.push(Tracked(Arc::clone(&drops))).is_ok());
        let rejected = tx.push(Tracked(Arc::clone(&drops)));
        assert!(rejected.is_err());
        drop(rejected);
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 1);
        while rx.pop().is_some() {}
        assert_eq!(drops.load(AtomicOrdering::Relaxed), 4);
        assert!(rx.is_empty());
    }
}
