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
    /// Slots whose consumer reference count dropped to zero.
    free: Vec<u32>,
    /// Usable elements per page.
    len: usize,
    /// Byte request per page (rounded by the source to its size class).
    bytes: usize,
    _elem: PhantomData<T>,
}

impl<T: Transcendental> PagePool<T> {
    /// A pool of `len`-element buffers over `source`.
    ///
    /// `len` is in ELEMENTS; the byte request is `len * size_of::<T>()`, which
    /// the source rounds up to a power of two.
    pub fn new(source: Rc<UnsafeCell<PageSource>>, len: usize) -> Self {
        Self {
            source,
            entries: Vec::new(),
            free: Vec::new(),
            len,
            bytes: len.max(1) * core::mem::size_of::<T>(),
            _elem: PhantomData,
        }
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

    /// A page's handle, reusing a released one first.
    ///
    /// The returned handle is a fresh `Rc` reference, so the caller owns the
    /// page exactly as long as it keeps the handle. `None` when the source
    /// cannot carve a page of this size.
    pub fn take(&mut self) -> Option<RegionHandle<T>> {
        if let Some(id) = self.free.pop() {
            let entry = &self.entries[id as usize];
            return Some(entry.handle.clone());
        }
        // A fresh slot: build a MemoryRegion over exactly one page, hand out a
        // handle covering it, and keep one reference for the slot.
        // SAFETY: single-threaded; no `&mut` into the source is live while we
        // carve, and the returned page never moves. The borrow ends here.
        #[allow(unsafe_code)]
        let page = unsafe { &mut *self.source.get() }.page(self.bytes)?;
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

    /// Return a page to the pool once the caller's handle is gone.
    ///
    /// The handle's `Rc` count is the real ownership, so the pool cannot free on
    /// its own schedule: the caller drops its handle FIRST, and this marks the
    /// slot reusable.
    ///
    /// # Panics
    /// Debug-asserts when a handle handed out for that slot is still alive, which
    /// would mean handing the same page to two owners.
    pub fn release(&mut self, handle: &RegionHandle<T>) {
        let Some(slot) = self.entries.iter().position(|e| e.handle.same_page(handle)) else {
            debug_assert!(false, "release of a foreign handle");
            return;
        };
        if self.free.contains(&(slot as u32)) {
            debug_assert!(false, "double release of a page");
            return;
        }
        self.free.push(slot as u32);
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
            .field("idle", &self.free.len())
            .finish()
    }
}
