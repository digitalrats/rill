//! # Page pool — buffers as pages of the shared [`PageSource`]
//!
//! A buffer is an ordinary first-class value. This module supplies the MEMORY
//! side of one: a pool that hands out pages of the world's [`PageSource`] as
//! `[T]` slices and counts how many values name each page.
//!
//! # What this replaces
//!
//! `WorldState::buffers` was a `Vec<RegionHandle<T>>` indexed by VALUE REGISTER
//! NUMBER: `Value::Buffer(i)` meant "register `i`'s page", so a buffer created
//! inside a call frame addressed `dst = reg + base` and read outside the table
//! (measured: `index out of bounds: the len is 12 but the index is 19`). A page
//! id from this pool has nothing to do with registers.
//!
//! # Why a reference count
//!
//! One buffer value can appear in several arena slots: `let b = … in [b, b]`
//! leaves TWO slots holding the same id (measured), because duplicating a value
//! clones it. The arena's own RC counts SLOTS, not pages, so a page is freed
//! only when the last VALUE naming it dies. That count lives here.
//!
//! # Size
//!
//! A page holds `len` elements of `T`. The source rounds the byte request up to
//! a power of two, so a page may hold MORE elements than asked; `len` is the
//! usable count the consumer sees. Any `T` with `align_of::<T>() <= 8` can be
//! cast from the page, which is every element in this family (4-byte samples,
//! 8-byte slots).

use std::cell::UnsafeCell;
use std::marker::PhantomData;
use std::rc::Rc;

use super::source::{PageId, PageSource};

/// The element types a page may be viewed as.
///
/// A marker rather than a blanket impl: the cast is only sound for types whose
/// alignment the source satisfies and whose bit pattern is valid when the page
/// is zeroed, which is exactly the numeric family here.
///
/// # Safety
///
/// Implementors must have `align_of::<Self>() <= 8` and must be valid for every
/// bit pattern (an all-zero page must be a valid `[Self]`).
pub unsafe trait PageElement: Copy {
    /// The all-zero value, so a page can be reset without a `Default` bound.
    const ZERO: Self;
}

/// `f32`: 4-byte aligned, and all-zero bits are `0.0`.
#[allow(unsafe_code)]
unsafe impl PageElement for f32 {
    const ZERO: Self = 0.0;
}
/// `f64`: 8-byte aligned, and all-zero bits are `0.0`.
#[allow(unsafe_code)]
unsafe impl PageElement for f64 {
    const ZERO: Self = 0.0;
}

/// One page as the pool sees it.
#[derive(Debug)]
struct Entry {
    page: PageId,
    /// Arena values naming this page. The page is live while this is > 0.
    refs: u32,
}

/// A pool of `len`-element buffers, carved from the world's [`PageSource`].
///
/// A buffer is named by its PAGE ID ([`PagePool::take`]), and the pool owns the
/// page's reference count, so duplicating a buffer value
/// ([`PagePool::retain`]) keeps the page alive until the last value dies
/// ([`PagePool::release`]).
pub struct PagePool<T: PageElement> {
    source: Rc<UnsafeCell<PageSource>>,
    /// One entry per id ever handed out; a released id keeps its entry so the
    /// id stays meaningful for diagnostics and reuse.
    entries: Vec<Entry>,
    /// Ids whose count reached zero, ready for reuse.
    free: Vec<u32>,
    /// Usable elements per page.
    len: usize,
    /// Byte request per page (rounded by the source to its class).
    bytes: usize,
    _elem: PhantomData<T>,
}

impl<T: PageElement> PagePool<T> {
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

    /// A page with reference count 1, reusing a released id first.
    ///
    /// The reused id keeps the source page it was carved with, so a pool never
    /// returns to the system allocator for a page it already owns.
    ///
    /// `None` when the source cannot carve a page of this size.
    pub fn take(&mut self) -> Option<u32> {
        if let Some(id) = self.free.pop() {
            let entry = &mut self.entries[id as usize];
            debug_assert_eq!(entry.refs, 0, "a free id must not be referenced");
            entry.refs = 1;
            // A reused page must not expose the previous owner's samples.
            self.zero(id);
            return Some(id);
        }
        // SAFETY: single-threaded; the source is ours to mutate for the
        // duration of this call and no `&[T]` over its pages is live here.
        #[allow(unsafe_code)]
        let page = unsafe { &mut *self.source.get() }.page(self.bytes)?;
        self.entries.push(Entry { page, refs: 1 });
        Some((self.entries.len() - 1) as u32)
    }

    /// One more VALUE now names this page.
    ///
    /// # Panics
    /// Panics when `id` does not name a live page.
    pub fn retain(&mut self, id: u32) {
        let entry = self
            .entries
            .get_mut(id as usize)
            .unwrap_or_else(|| panic!("retain of an unknown page id {id}"));
        assert!(entry.refs > 0, "retain of a released page id {id}");
        entry.refs = entry
            .refs
            .checked_add(1)
            .unwrap_or_else(|| panic!("page id {id} reference count overflowed"));
    }

    /// One value stopped naming this page. The page returns to the pool at 0.
    ///
    /// Dropping one reference too many is a programmer error: a debug build
    /// asserts and a release build is a no-op, so a page can never be returned
    /// twice.
    pub fn release(&mut self, id: u32) {
        let Some(entry) = self.entries.get_mut(id as usize) else {
            debug_assert!(false, "release of an unknown page id {id}");
            return;
        };
        if entry.refs == 0 {
            debug_assert!(false, "release of an already-free page id {id}");
            return;
        }
        entry.refs -= 1;
        if entry.refs > 0 {
            return;
        }
        // The pool recycles the ID; it does NOT hand the page back to the
        // source. A buffer pool is a fixed-capacity RT structure: its pages stay
        // carved for the world's lifetime so a later `take` cannot reach the
        // allocator, and the id's bytes stay mapped. The SOURCE's own free list
        // serves consumers that give a page up for good (a tape whose value
        // dies, an arena page of a growable arena), not the buffer pool.
        self.free.push(id);
    }

    /// How many values name page `id` (0 when free).
    pub fn refs(&self, id: u32) -> u32 {
        self.entries.get(id as usize).map_or(0, |e| e.refs)
    }

    /// Read access to the page's elements. The slice is exactly [`Self::len`]
    /// elements long.
    ///
    /// # Panics
    /// Panics when `id` does not name a live page.
    pub fn with_data(&self, id: u32, f: impl FnOnce(&[T])) {
        let ptr = self.elements(id);
        // SAFETY: `elements` proved `id` is live and returned a slice of at
        // least `len` aligned elements; the page never moves, so the slice is
        // valid for as long as the pool (which pins the source) lives.
        #[allow(unsafe_code)]
        let s = unsafe { std::slice::from_raw_parts(ptr, self.len) };
        f(s);
    }

    /// Write access to the page's elements.
    ///
    /// MUST NOT be nested for the same `id`: `&mut [T]` and `&[T]` over one
    /// page would alias. An operation that needs two views of one page copies
    /// to a stack scratch first.
    ///
    /// # Panics
    /// Panics when `id` does not name a live page.
    pub fn with_data_mut(&self, id: u32, f: impl FnOnce(&mut [T])) {
        let ptr = self.elements(id) as *mut T;
        // SAFETY: as `with_data`, plus the single-writer contract documented
        // above: at most one `&mut [T]` per page at a time.
        #[allow(unsafe_code)]
        let s = unsafe { std::slice::from_raw_parts_mut(ptr, self.len) };
        f(s);
    }

    /// Zero a live page's elements.
    fn zero(&mut self, id: u32) {
        let ptr = self.elements(id) as *mut T;
        // SAFETY: `elements` proved the id is live and the pointer is a slice of
        // `len` aligned elements; no other `&[T]`/`&mut [T]` over this page is
        // live while a free id is being handed out.
        #[allow(unsafe_code)]
        let s = unsafe { std::slice::from_raw_parts_mut(ptr, self.len) };
        for v in s {
            *v = T::ZERO;
        }
    }

    #[allow(unsafe_code)]
    fn elements(&self, id: u32) -> *const T {
        let entry = self
            .entries
            .get(id as usize)
            .unwrap_or_else(|| panic!("unknown page id {id}"));
        assert!(entry.refs > 0, "page id {id} is free");
        // SAFETY: single-threaded read of the source; we only take the
        // pointer, which is stable because a page never moves.
        let words = unsafe { &*self.source.get() }.bytes(entry.page);
        let need = self.len.max(1);
        assert!(
            core::mem::size_of_val(words) >= need * core::mem::size_of::<T>(),
            "page {} is too small for {need} elements",
            entry.page.slot()
        );
        words.as_ptr() as *const T
    }

    /// Live pages (reference count > 0).
    pub fn live(&self) -> usize {
        self.entries.iter().filter(|e| e.refs > 0).count()
    }

    /// Ids ever handed out (live or free).
    pub fn capacity(&self) -> usize {
        self.entries.len()
    }
}

impl<T: PageElement> std::fmt::Debug for PagePool<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PagePool")
            .field("len", &self.len)
            .field("bytes", &self.bytes)
            .field("live", &self.live())
            .field("capacity", &self.capacity())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pool(len: usize) -> PagePool<f32> {
        PagePool::new(Rc::new(UnsafeCell::new(PageSource::new())), len)
    }

    #[test]
    fn a_page_round_trips_through_with_data() {
        let mut p = pool(256);
        let id = p.take().unwrap();
        p.with_data_mut(id, |s| {
            assert_eq!(s.len(), 256);
            for (i, v) in s.iter_mut().enumerate() {
                *v = i as f32;
            }
        });
        p.with_data(id, |s| {
            assert_eq!(s[0], 0.0);
            assert_eq!(s[255], 255.0);
        });
    }

    #[test]
    fn a_fresh_page_is_zeroed() {
        let mut p = pool(8);
        let id = p.take().unwrap();
        p.with_data(id, |s| assert!(s.iter().all(|&v| v == 0.0)));
    }

    #[test]
    fn a_released_id_is_reused() {
        let mut p = pool(8);
        let a = p.take().unwrap();
        p.release(a);
        assert_eq!(p.live(), 0);
        let b = p.take().unwrap();
        assert_eq!(a, b);
        assert_eq!(p.capacity(), 1, "no second id was created");
    }

    #[test]
    fn a_shared_page_stays_live_until_the_last_value_dies() {
        // The measured `[b, b]` case: one buffer id in two arena slots.
        let mut p = pool(8);
        let id = p.take().unwrap();
        p.retain(id);
        assert_eq!(p.refs(id), 2);
        p.release(id);
        assert_eq!(p.refs(id), 1);
        assert_eq!(p.live(), 1, "a page with a live value must survive");
        p.release(id);
        assert_eq!(p.refs(id), 0);
        assert_eq!(p.live(), 0, "the last value releases the page");
    }

    #[test]
    fn a_reused_page_does_not_expose_previous_samples() {
        let mut p = pool(4);
        let a = p.take().unwrap();
        p.with_data_mut(a, |s| s.fill(9.0));
        p.release(a);
        let b = p.take().unwrap();
        p.with_data(b, |s| assert!(s.iter().all(|&v| v == 0.0)));
    }

    #[test]
    fn distinct_pages_are_distinct() {
        let mut p = pool(4);
        let a = p.take().unwrap();
        let b = p.take().unwrap();
        p.with_data_mut(a, |s| s.fill(1.0));
        p.with_data(b, |s| assert!(s.iter().all(|&v| v == 0.0)));
        assert_eq!(p.live(), 2);
    }

    #[test]
    fn f64_pages_work_too() {
        let mut p: PagePool<f64> = PagePool::new(Rc::new(UnsafeCell::new(PageSource::new())), 64);
        let id = p.take().unwrap();
        p.with_data_mut(id, |s| {
            assert_eq!(s.len(), 64);
            s[63] = 1.5;
        });
        p.with_data(id, |s| assert_eq!(s[63], 1.5));
    }

    #[test]
    fn the_pool_shares_one_source() {
        let src = Rc::new(UnsafeCell::new(PageSource::new()));
        let mut a: PagePool<f32> = PagePool::new(Rc::clone(&src), 256);
        let mut b: PagePool<f32> = PagePool::new(Rc::clone(&src), 256);
        let ia = a.take().unwrap();
        let ib = b.take().unwrap();
        a.with_data_mut(ia, |s| s.fill(1.0));
        b.with_data(ib, |s| {
            assert!(s.iter().all(|&v| v == 0.0), "pools share bytes, not pages")
        });
        // SAFETY: single-threaded, no live slice.
        #[allow(unsafe_code)]
        let live = unsafe { &*src.get() }.live();
        assert_eq!(live, 2);
    }
}
