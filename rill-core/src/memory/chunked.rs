//! # ChunkedVec — grow-safe chunked storage over a page source
//!
//! A contiguous *logical* vector split into fixed-size chunks. Each chunk is a
//! PAGE obtained from the store's page source, so appending a chunk never moves
//! existing elements (addresses, i.e. chunk index + offset, stay valid across
//! growth) and every byte of storage comes from ONE allocator.
//!
//! This is the shared storage primitive for the value arena's paged slot store
//! and for [`MemoryRegion`](super::region::MemoryRegion) slabs.
//!
//! # Owned vs carved
//!
//! A store either OWNS its pages (the default: one `Box<[T]>` per chunk, for
//! tests and standalone use) or CARVES them from a shared [`PageSource`]. Both
//! expose the same API, because the difference is where the bytes come from, not
//! what a chunk is.
//!
//! A store NEVER gives a page back to the source. Logical indices map to chunks
//! by `i >> bits`, so a chunk that returned its page would break that mapping
//! for every later index. Recycling happens at the ELEMENT level (the arena's
//! free list), not the page level.
//!
//! Single-threaded: no atomics, no locks.

use std::cell::UnsafeCell;
use std::fmt;
use std::marker::PhantomData;
use std::rc::Rc;

use super::source::PageSource;

/// A chunk's backing store.
enum Chunk<T> {
    /// A heap allocation this store owns.
    Owned(Box<[T]>),
    /// A page carved from a shared page source. The page is never released, so
    /// the slice is valid for as long as the store (which keeps the source
    /// alive) lives.
    Carved {
        /// Raw element pointer into the page.
        ptr: *mut T,
        /// Number of elements (always the store's `chunk_cap`).
        len: usize,
    },
}

// SAFETY (of the raw pointer): `Chunk` is only stored inside a single-threaded
// `ChunkedVec`, and `ChunkedVec` is `!Send`/`!Sync` by construction (it holds an
// `Rc` when carved). The pointer is never handed out beyond the borrow of the
// store, and it stays valid because a page never moves.
impl<T> Chunk<T> {
    #[inline]
    fn as_slice(&self) -> &[T] {
        match self {
            Chunk::Owned(b) => b,
            // SAFETY: `ptr` was produced from a live page of at least `len`
            // elements of `T`, and a page never moves, so it is valid for the
            // store's lifetime. Callers hold `&self`, so no `&mut` aliases it.
            #[allow(unsafe_code)]
            Chunk::Carved { ptr, len } => unsafe { std::slice::from_raw_parts(*ptr, *len) },
        }
    }

    #[inline]
    fn as_slice_mut(&mut self) -> &mut [T] {
        match self {
            Chunk::Owned(b) => b,
            // SAFETY: as `as_slice`, plus the caller holds `&mut self`, so this
            // is the only reference to the range.
            #[allow(unsafe_code)]
            Chunk::Carved { ptr, len } => unsafe { std::slice::from_raw_parts_mut(*ptr, *len) },
        }
    }
}

impl<T: fmt::Debug> fmt::Debug for Chunk<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Chunk::Owned(b) => f.debug_tuple("Owned").field(b).finish(),
            Chunk::Carved { len, .. } => f.debug_struct("Carved").field("len", len).finish(),
        }
    }
}

/// Where a [`ChunkedVec`] gets its chunk pages from.
///
/// The default is [`Pages::Owned`]: one `Box<[T]>` per chunk, which is what a
/// standalone store (and every unit test) wants. [`Pages::Carved`] routes every
/// allocation through a shared [`PageSource`], which is what a world's memory
/// wants so that one allocator serves the arena, the sample buffers and the
/// payload pool.
pub enum Pages<T> {
    /// Each chunk is its own heap allocation, owned by the store.
    Owned,
    /// Each chunk is a page of `source`, size-classed by `PageSource`.
    Carved {
        /// The shared page source.
        source: Rc<UnsafeCell<PageSource>>,
        /// `T` is only used to size the byte request; the page itself is bytes.
        _elem: PhantomData<T>,
    },
}

impl<T> Pages<T> {
    /// Pages carved from `source`.
    pub fn carved(source: Rc<UnsafeCell<PageSource>>) -> Self {
        Pages::Carved {
            source,
            _elem: PhantomData,
        }
    }
}

impl<T> Clone for Pages<T> {
    fn clone(&self) -> Self {
        match self {
            Pages::Owned => Pages::Owned,
            Pages::Carved { source, .. } => Pages::Carved {
                source: Rc::clone(source),
                _elem: PhantomData,
            },
        }
    }
}

impl<T> fmt::Debug for Pages<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Pages::Owned => f.write_str("Pages::Owned"),
            Pages::Carved { .. } => f.write_str("Pages::Carved"),
        }
    }
}

/// Grow-safe chunked vector. `chunk_cap` is a power of two so the
/// logical-index -> (chunk, offset) mapping is a shift.
pub struct ChunkedVec<T> {
    chunks: Vec<Chunk<T>>,
    pages: Pages<T>,
    chunk_cap: usize,
    bits: u32,
    len: usize,
}

impl<T> Drop for ChunkedVec<T> {
    fn drop(&mut self) {
        // Only owned chunks need dropping their elements; a carved page belongs
        // to the source and holds nothing but `T: Copy` element bytes there.
        // `Vec<Chunk<T>>` drops the owned boxes itself, so there is nothing to
        // do — this impl exists so the fact is stated where the pointers are.
    }
}

impl<T> ChunkedVec<T> {
    /// Number of chunks.
    pub fn num_chunks(&self) -> usize {
        self.chunks.len()
    }

    /// Logical length.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether empty.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Power-of-two chunk capacity.
    pub fn chunk_cap(&self) -> usize {
        self.chunk_cap
    }

    /// Whether this store carves its pages from a shared source.
    pub fn is_carved(&self) -> bool {
        matches!(self.pages, Pages::Carved { .. })
    }

    /// Create a store pre-allocating `capacity` slots across power-of-two
    /// chunks of `chunk_cap` elements. `make(global_index)` produces each
    /// element, so callers can link free lists during construction.
    ///
    /// # Panics
    /// Panics if `chunk_cap` is not a power of two.
    pub fn with_capacity(capacity: usize, chunk_cap: usize, make: impl FnMut(usize) -> T) -> Self {
        Self::with_pages(Pages::Owned, capacity, chunk_cap, make)
    }

    /// Like [`Self::with_capacity`], taking its chunk pages from `pages`.
    ///
    /// # Panics
    /// Panics if `chunk_cap` is not a power of two, or if a carved page cannot
    /// be obtained (the source's page limit).
    pub fn with_pages(
        pages: Pages<T>,
        capacity: usize,
        chunk_cap: usize,
        mut make: impl FnMut(usize) -> T,
    ) -> Self {
        assert!(
            chunk_cap.is_power_of_two(),
            "chunk_cap must be a power of two"
        );
        let mut s = Self {
            chunks: Vec::new(),
            pages,
            chunk_cap,
            bits: chunk_cap.trailing_zeros(),
            len: 0,
        };
        let chunks = capacity.div_ceil(chunk_cap);
        for _ in 0..chunks {
            s.push_page(&mut make);
        }
        s.len = capacity;
        s
    }

    /// Append a chunk of `chunk_cap` elements produced by `make(base_index)`.
    /// Existing elements keep their addresses.
    ///
    /// # Panics
    /// Panics when a carved page cannot be obtained, which is why callers that
    /// can be refused (`Arena::alloc`) use a page source with no ceiling (or
    /// ask [`Pages::has_room`] first). A growth that would cross the source's
    /// byte ceiling is a caller bug, not a program outcome.
    pub fn push_chunk(&mut self, mut make: impl FnMut(usize) -> T) {
        self.push_page(&mut make);
        self.len += self.chunk_cap;
    }

    /// Append a chunk, reporting whether a carved page was available.
    ///
    /// `false` means the source refused the page (its byte ceiling is reached):
    /// nothing was appended and the store is unchanged. This is the growth path
    /// a program can reach, so it must answer rather than panic.
    pub fn try_push_chunk(&mut self, mut make: impl FnMut(usize) -> T) -> bool {
        if self.push_page_checked(&mut make) {
            self.len += self.chunk_cap;
            true
        } else {
            false
        }
    }

    /// Whether one more chunk of this store fits in a carved source.
    ///
    /// Always `true` for an owned store (it owns its bytes, so nothing else
    /// competes for them). A growth path that can be
    /// REFUSED asks this first, so "no budget" is a reported outcome rather than
    /// a panic.
    pub fn has_room(&self) -> bool {
        match &self.pages {
            Pages::Owned => true,
            Pages::Carved { source, _elem } => {
                // SAFETY: single-threaded; the `&mut` ends with the statement.
                #[allow(unsafe_code)]
                let src = unsafe { &*source.get() };
                src.has_room(self.chunk_cap * core::mem::size_of::<T>())
            }
        }
    }

    /// Allocate one chunk page, fill it, and append it. `len` is NOT advanced:
    /// the callers decide when the elements become logical.
    fn push_page(&mut self, make: &mut impl FnMut(usize) -> T) {
        let ok = self.push_page_checked(make);
        assert!(ok, "a chunk page must be available");
    }

    /// [`push_page`](Self::push_page), answering `false` when a carved source
    /// refused the page.
    fn push_page_checked(&mut self, make: &mut impl FnMut(usize) -> T) -> bool {
        let base = self.chunks.len() * self.chunk_cap;
        let chunk = match &self.pages {
            Pages::Owned => {
                let v: Vec<T> = (base..base + self.chunk_cap).map(&mut *make).collect();
                Chunk::Owned(v.into_boxed_slice())
            }
            Pages::Carved { source, .. } => {
                // SAFETY: single-threaded; no `&mut` into the source is live
                // while we carve (the borrow ends with this statement), and the
                // returned page never moves.
                #[allow(unsafe_code)]
                let page = match unsafe { &mut *source.get() }
                    .page(self.chunk_cap * core::mem::size_of::<T>())
                {
                    Some(page) => page,
                    // The source's byte ceiling: growth is refused, and the
                    // caller turns that into its own exhaustion report.
                    None => return false,
                };
                let len = self.chunk_cap;
                // SAFETY: the page holds at least `len * size_of::<T>()` bytes
                // and is 8-aligned; `T` in this family is at most 8-aligned
                // (4-byte samples, 8-byte slots), so the pointer is aligned for
                // `T` and the range is wholly inside the page.
                #[allow(unsafe_code)]
                let ptr = unsafe { &mut *source.get() }.bytes_mut(page).as_mut_ptr() as *mut T;
                let mut chunk = Chunk::Carved { ptr, len };
                // Fill through the slice so `make` sees the same contract as the
                // owned path.
                for (i, slot) in chunk.as_slice_mut().iter_mut().enumerate() {
                    *slot = make(base + i);
                }
                chunk
            }
        };
        self.chunks.push(chunk);
        true
    }

    /// A store whose single chunk IS one page of `source`.
    ///
    /// `capacity` elements of `T` live in that page; nothing is bump-allocated
    /// and nothing is ever released (the page belongs to the source). This is
    /// how a page is presented as a `ChunkedVec`, so a buffer can be a
    /// [`RegionHandle`](super::region::RegionHandle) instead of a table index.
    pub fn over_page(
        source: Rc<UnsafeCell<PageSource>>,
        page: super::source::PageId,
        capacity: usize,
    ) -> Self {
        assert!(
            capacity.is_power_of_two(),
            "chunk_cap must be a power of two"
        );
        // SAFETY: single-threaded; no `&mut` into the source is live while we
        // take the pointer, and a page never moves.
        #[allow(unsafe_code)]
        let ptr = unsafe { &mut *source.get() }.bytes_mut(page).as_mut_ptr() as *mut T;
        let s = Self {
            chunks: vec![Chunk::Carved { ptr, len: capacity }],
            pages: Pages::carved(source),
            chunk_cap: capacity,
            bits: capacity.trailing_zeros(),
            len: capacity,
        };
        // The page's bytes come zeroed from the source and `T: Zeroable`, so no
        // element must be written here; `T::ZERO` is what a reader sees.
        s
    }

    /// Map a logical index to its (chunk, offset) pair.
    #[inline]
    fn split(&self, i: usize) -> (usize, usize) {
        debug_assert!(i < self.len, "index {i} out of bounds (len {})", self.len);
        (i >> self.bits, i & (self.chunk_cap - 1))
    }

    /// Immutable access by logical index (panics when out of bounds).
    #[inline]
    pub fn at(&self, i: usize) -> &T {
        let (c, o) = self.split(i);
        &self.chunks[c].as_slice()[o]
    }

    /// Mutable access by logical index (panics when out of bounds).
    #[inline]
    pub fn at_mut(&mut self, i: usize) -> &mut T {
        let (c, o) = self.split(i);
        &mut self.chunks[c].as_slice_mut()[o]
    }

    /// Immutable slice of one chunk.
    #[inline]
    pub fn chunk(&self, c: usize) -> &[T] {
        self.chunks[c].as_slice()
    }

    /// Mutable slice of one chunk.
    #[inline]
    pub fn chunk_mut(&mut self, c: usize) -> &mut [T] {
        self.chunks[c].as_slice_mut()
    }

    /// Contiguous slice over the logical range `start..end`.
    ///
    /// # Panics
    /// Panics if the range spans a chunk boundary (the caller must allocate
    /// ranges that never cross a chunk).
    #[inline]
    pub fn slab_slice(&self, start: usize, end: usize) -> &[T] {
        debug_assert!(end <= self.len, "range end {end} exceeds len {}", self.len);
        let (c, o) = self.split(start);
        let (c2, _) = self.split(end - 1);
        assert_eq!(c, c2, "range spans a chunk boundary");
        &self.chunks[c].as_slice()[o..o + (end - start)]
    }

    /// Mutable contiguous slice over the logical range `start..end`.
    ///
    /// # Panics
    /// Panics if the range spans a chunk boundary.
    #[inline]
    pub fn slab_slice_mut(&mut self, start: usize, end: usize) -> &mut [T] {
        debug_assert!(end <= self.len, "range end {end} exceeds len {}", self.len);
        let (c, o) = self.split(start);
        let (c2, _) = self.split(end - 1);
        assert_eq!(c, c2, "range spans a chunk boundary");
        &mut self.chunks[c].as_slice_mut()[o..o + (end - start)]
    }
}

impl<T: fmt::Debug> fmt::Debug for ChunkedVec<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChunkedVec")
            .field("num_chunks", &self.chunks.len())
            .field("chunk_cap", &self.chunk_cap)
            .field("len", &self.len)
            .field("pages", &self.pages)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> ChunkedVec<u64> {
        ChunkedVec::with_capacity(5, 4, |i| i as u64)
    }

    fn carved() -> (ChunkedVec<u64>, Rc<UnsafeCell<PageSource>>) {
        let src = Rc::new(UnsafeCell::new(PageSource::new()));
        let v = ChunkedVec::with_pages(Pages::carved(Rc::clone(&src)), 5, 4, |i| i as u64);
        (v, src)
    }

    #[test]
    fn logical_indices_are_contiguous_across_chunks() {
        let s = store();
        assert_eq!(s.len(), 5);
        assert_eq!(s.at(0), &0u64);
        assert_eq!(s.at(4), &4u64);
        assert_eq!(s.num_chunks(), 2);
    }

    #[test]
    fn push_chunk_grows_without_moving_existing() {
        let mut s = ChunkedVec::<u64>::with_capacity(0, 4, |_| 0);
        s.push_chunk(|base| base as u64);
        s.push_chunk(|base| base as u64);
        assert_eq!(s.at(0), &0u64);
        assert_eq!(s.at(4), &4u64);
        assert_eq!(s.at(7), &7u64);
        assert_eq!(s.len(), 8);
        *s.at_mut(3) = 99;
        assert_eq!(s.at(3), &99u64);
        assert_eq!(s.at(4), &4u64, "existing data stable across growth");
    }

    #[test]
    fn slab_slices_are_contiguous_within_a_chunk() {
        let s = ChunkedVec::<u64>::with_capacity(8, 4, |i| i as u64);
        assert_eq!(s.slab_slice(1, 4), &[1, 2, 3]);
        assert_eq!(s.slab_slice(4, 7), &[4, 5, 6]);
    }

    #[test]
    #[should_panic(expected = "index 5 out of bounds")]
    fn index_out_of_bounds_panics() {
        let s = store();
        let _ = s.at(5);
    }

    #[test]
    #[should_panic(expected = "spans a chunk boundary")]
    fn spanning_slice_panics() {
        let s = store(); // len 5, chunk_cap 4: index 4 lives in chunk 1
        let _ = s.slab_slice(3, 5);
    }

    // ---- carved pages ----

    #[test]
    fn a_carved_store_has_the_same_semantics() {
        let (s, _src) = carved();
        assert!(s.is_carved());
        assert_eq!(s.len(), 5);
        assert_eq!(s.at(0), &0u64);
        assert_eq!(s.at(4), &4u64);
        assert_eq!(s.num_chunks(), 2);
        assert_eq!(s.slab_slice(1, 4), &[1, 2, 3]);
    }

    #[test]
    fn a_carved_store_takes_its_bytes_from_the_source() {
        let (v, src) = carved();
        // SAFETY: single-threaded, and `v` holds no live slice here.
        #[allow(unsafe_code)]
        let live = unsafe { &*src.get() }.live();
        assert_eq!(live, v.num_chunks(), "one page per chunk, all live");
        assert_eq!(
            unsafe { &*src.get() }.slots(),
            v.num_chunks(),
            "no extra slots"
        );
    }

    #[test]
    fn a_carved_store_grows_through_the_source() {
        let (mut v, src) = carved();
        let before = {
            #[allow(unsafe_code)]
            unsafe { &*src.get() }.slots()
        };
        v.push_chunk(|base| base as u64);
        let after = {
            #[allow(unsafe_code)]
            unsafe { &*src.get() }.slots()
        };
        assert_eq!(after, before + 1, "growth carves exactly one more page");
        assert_eq!(v.at(8), &8u64, "the appended chunk is addressable");
    }

    #[test]
    fn carved_chunks_keep_their_addresses() {
        let (mut v, _src) = carved();
        let addr = v.chunk(0).as_ptr() as usize;
        v.push_chunk(|base| base as u64);
        assert_eq!(
            v.chunk(0).as_ptr() as usize,
            addr,
            "a carved chunk must not move when the store grows"
        );
    }

    #[test]
    fn a_carved_and_an_owned_store_agree_byte_for_byte() {
        let owned = store();
        let (carved, _src) = carved();
        for i in 0..owned.len() {
            assert_eq!(owned.at(i), carved.at(i), "element {i} differs");
        }
    }
}
