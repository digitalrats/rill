//! # Page pool — buffers as pages of the shared [`PageSource`]
//!
//! A buffer is an ordinary first-class value. This module supplies the MEMORY
//! side of one: a pool that carves pages of the world's [`PageSource`] and hands
//! them out as a [`RegionHandle<T>`] — a reference-counted, typed view.
//!
//! # Why a handle and not an index
//!
//! `WorldState::buffers` used to be a `Vec<RegionHandle<T>>` indexed by VALUE
//! REGISTER NUMBER: `Value::Buffer(i)` meant "register `i`'s page", so a buffer
//! created inside a call frame addressed `dst = reg + base` and read outside the
//! table (measured: `index out of bounds: the len is 12 but the index is 19`).
//!
//! A handle is the page ITSELF (backing slab + offset + length) behind an `Rc`,
//! so:
//! - a buffer value owns a page by holding the handle — ownership is the `Rc`,
//!   not a hand-maintained count;
//! - a buffer is a value of the world's element type `T`, so `Value` carries the
//!   typed handle rather than an index into a side table;
//! - nothing derives a page from a register number.
//!
//! The pool still exists: it owns the [`PageSource`] and hands pages back out,
//! so a released page is reused instead of taken from the system allocator.
//!
//! # Size
//!
//! `RegionHandle<T>` measures 24 bytes (`Rc` + offset + len), and `Value` is
//! already 48 bytes wide (its widest variant holds two `Vec`s), so the handle
//! fits with no growth. `Option<RegionHandle<T>>` is also 24 bytes here because
//! the `Rc` is non-null, so the option is niche-packed.

use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::rc::Rc;

use super::region::{MemoryRegion, RegionHandle};
use super::source::PageSource;
use crate::math::Transcendental;

/// One page as the pool sees it.
#[derive(Debug)]
struct Entry<T> {
    /// The handle every consumer clones. Its `Rc` count IS the page's liveness,
    /// so the pool keeps one reference for the slot itself.
    handle: RegionHandle<T>,
}

/// A pool of `len`-element buffers, carved from the world's [`PageSource`].
///
/// A buffer is a [`RegionHandle<T>`] handed out by [`PagePool::take`]; its
/// lifetime is the handle's `Rc` count, so a buffer value needs no bookkeeping.
pub struct PagePool<T: Transcendental> {
    source: Rc<UnsafeCell<PageSource>>,
    /// One entry per page ever carved; a released page keeps its slot so the
    /// next `take` can hand the SAME handle back.
    entries: Vec<Entry<T>>,
    /// Usable elements per page.
    len: usize,
    /// Exact byte size of one buffer page (`BUF * size_of::<T>()`).
    bytes: usize,
    _elem: PhantomData<T>,
}

impl<T: Transcendental> PagePool<T> {
    /// A pool of `len`-element buffers over `source`.
    ///
    /// `len` is in ELEMENTS; one page is exactly `len * size_of::<T>()` bytes
    /// and must be a power of two at least [`MIN_PAGE_BYTES`] with alignment
    /// not exceeding [`PAGE_ALIGN`]. `len == 0` is the degenerate empty pool.
    pub fn new(source: Rc<UnsafeCell<PageSource>>, len: usize) -> Self {
        Self {
            source,
            entries: Vec::new(),
            len,
            bytes: len.max(1) * core::mem::size_of::<T>(),
            _elem: PhantomData,
        }
        .checked()
    }

    fn checked(self) -> Self {
        if self.len > 0 {
            assert!(
                self.bytes >= crate::memory::source::MIN_PAGE_BYTES,
                "PagePool: buffer byte size {} is below MIN_PAGE_BYTES",
                self.bytes
            );
            assert!(
                self.bytes.is_power_of_two(),
                "PagePool: buffer byte size {} must be a power of two",
                self.bytes
            );
            assert!(
                align_of::<T>() <= crate::memory::source::PAGE_ALIGN,
                "PagePool: element alignment {} exceeds PAGE_ALIGN",
                align_of::<T>()
            );
        }
        self
    }

    /// The usable element count of a page.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether a page holds no elements.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// A page's handle, reusing a page all of whose handles have died first.
    ///
    /// The returned handle is a fresh `Rc` reference, so the caller owns the
    /// page exactly as long as it keeps the handle. `None` when the source
    /// cannot carve a page of this size.
    pub fn take(&mut self) -> Option<RegionHandle<T>> {
        if self.len == 0 {
            return None;
        }
        // A page is reusable when the pool's entry is its ONLY handle: every
        // value over the page has died, so the `Rc` strong count is 1. This
        // makes the page's lifetime follow the handles (copying a value clones
        // the handle and must NOT free the page) without a separate release
        // call that the generic arena cannot perform.
        if let Some(entry) = self.entries.iter().find(|e| e.handle.handle_count() == 1) {
            let handle = entry.handle.clone();
            handle.with_data_mut(|s| s.fill(T::ZERO));
            return Some(handle);
        }
        // A fresh slot: build a MemoryRegion over exactly one page, hand out a
        // handle covering it, and keep one reference for the slot.
        // SAFETY: single-threaded; no `&mut` into the source is live while we
        // carve, and the returned page never moves. The borrow ends here.
        #[allow(unsafe_code)]
        let page = unsafe { &mut *self.source.get() }.page(self.bytes)?;
        assert!(
            page.bytes() == self.bytes,
            "PagePool: PageSource page size {} != requested {}",
            page.bytes(),
            self.bytes
        );
        // SAFETY: as above; the page is ours until a handle exists.
        #[allow(unsafe_code)]
        let capacity = core::mem::size_of_val(unsafe { &*self.source.get() }.bytes(page))
            / core::mem::size_of::<T>();
        // A MemoryRegion over the page's bytes would allocate its own slab, so
        // instead the region is built from the source directly: the page IS the
        // slab, and `capacity` is how many elements it can hold. `len` of the
        // handle stays the pool's request so every buffer has the same extent.
        let region = Rc::new(UnsafeCell::new(MemoryRegion::from_page(
            std::rc::Rc::clone(&self.source),
            page,
            capacity,
            T::ZERO,
        )));
        let handle = RegionHandle::new_over(region, 0, self.len);
        self.entries.push(Entry {
            handle: handle.clone(),
        });
        Some(handle)
    }

    /// How many slots the pool has carved (`live` + idle).
    pub fn capacity(&self) -> usize {
        self.entries.len()
    }
}

impl<T: Transcendental> std::fmt::Debug for PagePool<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagePool")
            .field("len", &self.len)
            .field("bytes", &self.bytes)
            .field("slots", &self.entries.len())
            .field(
                "idle",
                &self
                    .entries
                    .iter()
                    .filter(|e| e.handle.handle_count() == 1)
                    .count(),
            )
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::source::PAGE_ALIGN;

    fn source() -> Rc<UnsafeCell<PageSource>> {
        Rc::new(UnsafeCell::new(PageSource::new()))
    }

    #[test]
    fn a_pool_page_is_exactly_its_requested_buffer_size() {
        let mut pool = PagePool::<f32>::new(source(), 256);
        let h = pool.take().unwrap();
        assert_eq!(h.len(), 256);
        h.with_data(|s| {
            assert_eq!(s.len() * core::mem::size_of::<f32>(), 256 * 4);
            assert_eq!(s.as_ptr() as usize % PAGE_ALIGN, 0);
        });
    }

    #[test]
    #[should_panic(expected = "PagePool")]
    fn a_buffer_smaller_than_min_page_bytes_is_rejected() {
        let _ = PagePool::<f32>::new(source(), 1);
    }

    #[test]
    fn a_reused_slot_is_zeroed() {
        let mut pool = PagePool::<f32>::new(source(), 256);
        {
            let mut h = pool.take().unwrap();
            h.with_data_mut(|s| s.fill(7.0));
        }
        let h2 = pool.take().unwrap();
        h2.with_data(|s| assert!(s.iter().all(|&x| x == 0.0)));
    }

    #[test]
    fn a_live_slot_is_not_reused() {
        let mut pool = PagePool::<f32>::new(source(), 256);
        let h = pool.take().unwrap();
        let h2 = pool.take().unwrap();
        assert!(
            !h.same_page(&h2),
            "a live page must not be handed out twice"
        );
        assert_eq!(pool.capacity(), 2);
    }

    #[test]
    fn an_empty_pool_hands_out_nothing() {
        let mut pool = PagePool::<f32>::new(source(), 0);
        assert!(pool.take().is_none());
    }

    #[test]
    #[should_panic(expected = "PagePool")]
    fn a_non_power_of_two_buffer_byte_size_is_rejected() {
        let _ = PagePool::<f32>::new(source(), 3);
    }

    #[test]
    fn a_pool_keeps_the_handle_alive_across_take_and_release() {
        let mut pool = PagePool::<f32>::new(source(), 256);
        let mut h = pool.take().unwrap();
        assert_eq!(pool.capacity(), 1);
        h.with_data_mut(|s| s[0] = 1.0);
        h.with_data(|s| assert_eq!(s[0], 1.0));
    }
}
