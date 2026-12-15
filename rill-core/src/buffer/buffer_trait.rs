//! # Buffer trait — common interface for all signal buffer types
//!
//! Unified trait covering both storage buffers (fixed-size, heap-allocated)
//! and queue-style buffers (pipe, delay, fan-out, fan-in, ring).
//!
//! Generic over [`crate::math::Scalar`] — supports f32, f64, and integer types.

use crate::buffer::BufferStats;
use crate::math::{Scalar, Transcendental};
use crate::memory::{PagePool, RegionHandle};

/// Common interface for all buffer types used in the signal graph.
pub trait Buffer<T: Scalar> {
    /// Maximum number of elements the buffer can hold.
    fn capacity(&self) -> usize;

    /// Current number of elements in the buffer.
    fn len(&self) -> usize;

    /// Whether the buffer is empty (`len() == 0`).
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the buffer is full (`len() == capacity()`).
    fn is_full(&self) -> bool {
        self.len() == self.capacity()
    }

    /// Read-only access to the buffer data.
    fn as_slice(&self) -> &[T];

    /// Mutable access to the buffer data.
    fn as_mut_slice(&mut self) -> &mut [T];

    /// Fill the entire buffer with a value.
    fn fill(&mut self, value: T);

    /// Copy data from a slice. Copies `min(src.len(), self.len())` samples.
    fn copy_from(&mut self, src: &[T]);

    /// Remove all items from the buffer.
    fn clear(&mut self);

    /// Snapshot of performance statistics.
    fn stats(&self) -> BufferStats {
        BufferStats::new()
    }

    /// Reset performance counters (not the data).
    fn reset_stats(&mut self) {}
}

// ============================================================================
// FixedBuffer — page-backed, owned by the rill-core memory manager
// ============================================================================

/// Fixed-size buffer owned by a [`PagePool`] page.
///
/// The page is exactly one buffer by size (`BUF * size_of::<T>()` bytes),
/// [`PAGE_ALIGN`](crate::memory::PAGE_ALIGN)-aligned, and accessed through the
/// [`RegionHandle`] that also lets the buffer live in an arena. `Clone` shares
/// the page through the handle's `Rc`; the pool reclaims a page once the pool's
/// entry is its last remaining handle (`PagePool::take`).
#[derive(Debug, Clone)]
pub struct FixedBuffer<T, const BUF: usize> {
    handle: RegionHandle<T>,
}

impl<T, const BUF: usize> FixedBuffer<T, BUF> {
    /// Adopt an existing page handle whose length is `BUF`.
    pub fn from_handle(handle: RegionHandle<T>) -> Option<Self> {
        (handle.len() == BUF).then_some(Self { handle })
    }

    /// The page handle this buffer owns.
    pub fn handle(&self) -> &RegionHandle<T> {
        &self.handle
    }

    /// Give up the buffer and return its page handle.
    pub fn into_handle(self) -> RegionHandle<T> {
        self.handle
    }

    /// Whether `other` names the same page.
    pub fn same_page(&self, other: &Self) -> bool {
        self.handle.same_page(&other.handle)
    }

    /// Access the buffer's samples inside a closure.
    ///
    /// The closure form keeps the single-threaded, single-writer invariant
    /// documented on `RegionHandle::with_data` in one place; handing out an
    /// unbounded `&[T]` from a cloneable handle would let safe code alias a
    /// live `&mut [T]` over the same page.
    pub fn with_data(&self, f: impl FnOnce(&[T])) {
        self.handle.with_data(f);
    }

    /// Mutate the buffer's samples inside a closure.
    pub fn with_data_mut(&self, f: impl FnOnce(&mut [T])) {
        self.handle.with_data_mut(f);
    }

    /// Access the buffer as a fixed-size array inside a closure.
    pub fn with_array(&self, f: impl FnOnce(&[T; BUF])) {
        self.handle
            .with_data(|s| f(s.try_into().expect("FixedBuffer page length equals BUF")));
    }

    /// Mutate the buffer as a fixed-size array inside a closure.
    pub fn with_array_mut(&self, f: impl FnOnce(&mut [T; BUF])) {
        self.handle
            .with_data_mut(|s| f(s.try_into().expect("FixedBuffer page length equals BUF")));
    }
}

impl<T: Transcendental, const BUF: usize> FixedBuffer<T, BUF> {
    /// Take a new zero-filled page from `pool`.
    ///
    /// The pool must have been created for exactly `BUF` elements; a mismatch
    /// is a wiring bug and panics.
    pub fn new(pool: &mut PagePool<T>) -> Option<Self> {
        assert_eq!(
            pool.len(),
            BUF,
            "FixedBuffer: pool holds {} elements, not {BUF}",
            pool.len()
        );
        pool.take().map(|handle| Self { handle })
    }

    /// Take a new page from `pool` and fill it with `data`.
    pub fn from_array(pool: &mut PagePool<T>, data: [T; BUF]) -> Option<Self> {
        let buffer = Self::new(pool)?;
        buffer.with_data_mut(|s| s.copy_from_slice(&data));
        Some(buffer)
    }

    /// Take a new page from `pool` and copy `slice` into it, zero-padding the
    /// rest of the buffer.
    pub fn from_slice(pool: &mut PagePool<T>, slice: &[T]) -> Option<Self> {
        let buffer = Self::new(pool)?;
        let len = slice.len().min(BUF);
        buffer.with_data_mut(|s| s[..len].copy_from_slice(&slice[..len]));
        Some(buffer)
    }
}

impl<T, const BUF: usize> FixedBuffer<T, BUF> {
    /// Element count of the buffer (`BUF`).
    pub fn len(&self) -> usize {
        BUF
    }

    /// Whether the buffer is empty (always `false`: `BUF > 0` for a real buffer).
    pub fn is_empty(&self) -> bool {
        BUF == 0
    }

    /// Number of elements the buffer holds.
    pub fn capacity(&self) -> usize {
        BUF
    }
}

// ============================================================================
// HeapBuffer — runtime-sized, heap-allocated
// ============================================================================

/// Heap-allocated buffer with runtime-determined size.
///
/// Used for resources whose size is determined from data
/// (loaded samples, configuration).
#[derive(Debug, Clone)]
pub struct HeapBuffer<T> {
    data: Vec<T>,
}

impl<T: Scalar> HeapBuffer<T> {
    /// Create a new buffer with `size` samples, all initialized to `T::default()`.
    pub fn new(size: usize) -> Self {
        Self {
            data: vec![T::default(); size],
        }
    }

    /// Create a buffer from an existing `Vec`, taking ownership.
    pub fn from_vec(data: Vec<T>) -> Self {
        Self { data }
    }
}

impl<T: Scalar> Buffer<T> for HeapBuffer<T> {
    fn capacity(&self) -> usize {
        self.data.capacity()
    }

    fn len(&self) -> usize {
        self.data.len()
    }

    fn as_slice(&self) -> &[T] {
        &self.data
    }

    fn as_mut_slice(&mut self) -> &mut [T] {
        &mut self.data
    }

    fn fill(&mut self, value: T) {
        self.data.fill(value);
    }

    fn copy_from(&mut self, src: &[T]) {
        let len = src.len().min(self.data.len());
        self.data[..len].copy_from_slice(&src[..len]);
    }

    fn clear(&mut self) {
        self.data.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{PagePool, PageSource};
    use std::cell::UnsafeCell;
    use std::rc::Rc;

    fn pool() -> PagePool<f32> {
        PagePool::new(Rc::new(UnsafeCell::new(PageSource::new())), 256)
    }

    #[test]
    fn new_takes_a_zeroed_page_from_the_pool() {
        let mut p = pool();
        let b = FixedBuffer::<f32, 256>::new(&mut p).unwrap();
        assert_eq!(b.len(), 256);
        b.with_data(|s| assert!(s.iter().all(|&x| x == 0.0)));
        assert_eq!(p.capacity(), 1);
    }

    #[test]
    fn from_array_writes_the_page() {
        let mut p = pool();
        let data = [2.0f32; 256];
        let b = FixedBuffer::<f32, 256>::from_array(&mut p, data).unwrap();
        b.with_data(|s| assert!(s.iter().all(|&x| x == 2.0)));
        b.with_array(|a| assert_eq!(a, &data));
    }

    #[test]
    fn from_slice_pads_with_zero() {
        let mut p = pool();
        let b = FixedBuffer::<f32, 256>::from_slice(&mut p, &[1.0, 2.0]).unwrap();
        b.with_data(|s| assert_eq!(&s[..3], &[1.0, 2.0, 0.0]));
    }

    #[test]
    fn clone_shares_the_same_page() {
        let mut p = pool();
        let b = FixedBuffer::<f32, 256>::new(&mut p).unwrap();
        let c = b.clone();
        b.with_data_mut(|s| s[0] = 9.0);
        c.with_data(|s| assert_eq!(s[0], 9.0));
        assert!(b.same_page(&c));
    }

    #[test]
    fn from_handle_rejects_the_wrong_length() {
        let mut p = PagePool::<f32>::new(Rc::new(UnsafeCell::new(PageSource::new())), 128);
        let h = p.take().unwrap();
        assert!(FixedBuffer::<f32, 256>::from_handle(h).is_none());
    }

    #[test]
    fn with_data_gives_a_slice_for_an_algorithm() {
        let mut p = pool();
        let b = FixedBuffer::<f32, 256>::new(&mut p).unwrap();
        b.with_data_mut(|s| s.fill(1.5));
        b.with_data(|s| {
            assert_eq!(s.len(), 256);
            assert_eq!(s[0], 1.5);
        });
    }
}
