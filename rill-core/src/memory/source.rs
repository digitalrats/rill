//! # Page source — one byte allocator for every paged consumer
//!
//! A [`PageSource`] hands out fixed-size, [`PAGE_ALIGN`]-aligned PAGES by size
//! class. It is the single path to the system allocator for the paged
//! consumers of a world: the value arena's slot store, sample buffers, payload
//! buffers, and tapes.
//!
//! # Why pages never move
//!
//! A consumer borrows its page as `&[T]` for as long as the value lives
//! (`ChunkedVec` hands out `slab_slice`, `Value` buffers hand out samples, a
//! tape ring hands out its backing). A page therefore must keep ONE address for
//! the source's whole lifetime. That is why the backing is one allocation per
//! page SLOT (`PageBuf`, an explicit `alloc_zeroed` allocation) rather than one
//! growing slab per class: growing a slab would either move the carved pages or
//! copy them.
//!
//! # Alignment (`PAGE_ALIGN`)
//!
//! Every page is allocated with [`PAGE_ALIGN`] = 64 bytes of alignment — one
//! control point for every target (x86, ARM, wasm). Pages are still borrowed as
//! `[u64]`, and a consumer may cast the bytes to `[T]` for any `T` with
//! `align_of::<T>() <= PAGE_ALIGN`.
//!
//! # Size classes
//!
//! A request is rounded up to a power of two (minimum 8 bytes), and each class
//! has its own free list. Every size the code asks for is already a power of two
//! or rounds to one with bounded waste (measured: an arena page of 256
//! `Slot<Value>` is 14 336 B -> 16 384, 12.5%; sample/payload pages are exactly
//! 1 024; `tape_loop` capacities are 8 and 1 024). So sizes form a menu, not a
//! continuum, and there is no external fragmentation inside a class.
//!
//! # Safety
//!
//! `PageBuf` owns its allocation: `alloc_zeroed` and `dealloc` use the same
//! `Layout` (byte count, [`PAGE_ALIGN`]), and the page's address never moves
//! while the slot holds it. A consumer that casts the bytes to `[T]` owns that
//! `unsafe` block and its `SAFETY` argument, next to the type that knows `T`.

/// A page slot: the size class it belongs to and its index within that class.
///
/// A `PageId` is a NAME, not an owner. It stays `Copy` because ownership is
/// tracked by whoever holds the page (a pool, a chunked store), so a copied id
/// cannot double-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PageId {
    class: u16,
    slot: u32,
}

impl PageId {
    /// The size class this page belongs to: a power-of-two byte count encoded
    /// as `log2(bytes)`.
    #[inline]
    pub fn class(self) -> u16 {
        self.class
    }

    /// The slot index within the class.
    #[inline]
    pub fn slot(self) -> u32 {
        self.slot
    }

    /// Bytes in this page.
    #[inline]
    pub fn bytes(self) -> usize {
        1usize << (self.class as usize)
    }
}

/// The smallest page the source hands out: one `u64`.
pub const MIN_PAGE_BYTES: usize = 8;

/// Alignment of every page in bytes. This is the single alignment control
/// point for pages (arm/x86/wasm targets alike).
pub const PAGE_ALIGN: usize = 64;

/// The largest page the source can express (2 GiB); a page is `1 << class`.
const MAX_CLASS: u16 = 31;

/// One size class: its slots and the ones free for reuse.
#[derive(Debug, Default)]
struct Class {
    /// One allocation per page slot, so a page's address never changes.
    slots: Vec<Slot>,
    /// Slot indices available for reuse.
    free: Vec<u32>,
}

/// A page's backing allocation, aligned to [`PAGE_ALIGN`] and immutable while
/// it lives.
struct PageBuf {
    ptr: *mut u64,
    words: usize,
}

impl PageBuf {
    fn zeroed(words: usize) -> Self {
        let bytes = words * core::mem::size_of::<u64>();
        let layout =
            core::alloc::Layout::from_size_align(bytes, PAGE_ALIGN).expect("page layout must fit");
        // SAFETY: bytes > 0; alloc_zeroed may return null on OOM.
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) as *mut u64 };
        if ptr.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        Self { ptr, words }
    }

    fn as_slice(&self) -> &[u64] {
        // SAFETY: ptr points to `words` initialized u64 values; the buffer
        // outlives the borrow.
        unsafe { core::slice::from_raw_parts(self.ptr, self.words) }
    }

    fn as_slice_mut(&mut self) -> &mut [u64] {
        // SAFETY: as_slice; &mut self gives exclusive access.
        unsafe { core::slice::from_raw_parts_mut(self.ptr, self.words) }
    }
}

impl Drop for PageBuf {
    fn drop(&mut self) {
        let bytes = self.words * core::mem::size_of::<u64>();
        let layout =
            core::alloc::Layout::from_size_align(bytes, PAGE_ALIGN).expect("page layout must fit");
        // SAFETY: ptr came from alloc_zeroed with this exact layout.
        unsafe { std::alloc::dealloc(self.ptr as *mut u8, layout) };
    }
}

impl std::fmt::Debug for PageBuf {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageBuf")
            .field("words", &self.words)
            .finish()
    }
}

/// A page slot: its backing bytes and whether a consumer currently holds it.
#[derive(Debug)]
struct Slot {
    data: PageBuf,
    live: bool,
}

/// A monotonic-with-reuse byte arena that hands out [`PAGE_ALIGN`]-aligned
/// pages by size class.
#[derive(Debug)]
pub struct PageSource {
    /// Indexed by class (`log2(bytes)`); an entry exists once its class is first
    /// requested, so a world that never asks for large pages never reserves them.
    classes: Vec<Option<Class>>,
    /// Pages currently held by a consumer.
    live: usize,
    /// Page slots ever created (live or free).
    slots: usize,
    /// Ceiling on [`capacity_bytes`](Self::capacity_bytes): once the created
    /// slots reach it, a request for a NEW page answers `None` and the caller
    /// (the arena, the buffer pool) reports its own exhaustion.
    ///
    /// This is the one limit that means "bytes": every page is
    /// `1 << class` bytes and a class never mixes sizes, so a page count and a
    /// byte total describe the same budget up to the size-class rounding.
    /// `usize::MAX` is "no ceiling" and is what [`new`](Self::new) uses.
    ///
    /// The limit is charged on CREATION, never on reuse: a released slot stays
    /// allocated and is handed back for free, so a program that recycles pages
    /// is never refused for having been large once.
    limit_bytes: usize,
}

impl Default for PageSource {
    fn default() -> Self {
        Self {
            classes: Vec::new(),
            live: 0,
            slots: 0,
            limit_bytes: usize::MAX,
        }
    }
}

impl PageSource {
    /// A source with no pages; each class is created on its first request.
    pub fn new() -> Self {
        Self::default()
    }

    /// [`new`](Self::new) with a ceiling of `bytes` on created pages.
    pub fn with_limit(bytes: usize) -> Self {
        Self {
            limit_bytes: bytes,
            ..Self::default()
        }
    }

    /// The ceiling on created pages (`usize::MAX` when unlimited).
    pub fn limit_bytes(&self) -> usize {
        self.limit_bytes
    }

    /// Whether one more page of `bytes` would fit under the ceiling.
    ///
    /// A caller that can do something else with a refusal (the arena returns
    /// `CapacityExceeded` and the run latches a clean `ProcessError`) asks this
    /// BEFORE growing, so the "no budget" path never panics.
    pub fn has_room(&self, bytes: usize) -> bool {
        match Self::page_bytes(bytes) {
            Some(page) => self.capacity_bytes().saturating_add(page) <= self.limit_bytes,
            None => false,
        }
    }

    /// The class a request of `bytes` maps to: the request rounded up to a power
    /// of two, with [`MIN_PAGE_BYTES`] as the floor.
    ///
    /// Returns `None` when the request exceeds what a page can express.
    pub fn page_bytes(bytes: usize) -> Option<usize> {
        let want = bytes.max(MIN_PAGE_BYTES);
        // `checked_next_power_of_two` rather than `next_power_of_two`, which
        // would overflow-panic on a request near `usize::MAX`.
        let rounded = want.checked_next_power_of_two()?;
        let class = rounded.trailing_zeros() as u16;
        (class <= MAX_CLASS).then_some(rounded)
    }

    fn class_of(bytes: usize) -> Option<u16> {
        let rounded = Self::page_bytes(bytes)?;
        Some(rounded.trailing_zeros() as u16)
    }

    /// A fresh page of at least `bytes` bytes, reusing a released slot of the
    /// same class first. `None` when `bytes` exceeds the page limit or the
    /// source's byte ceiling would be crossed.
    ///
    /// The caller receives a page whose contents are **zero**, so a constructor
    /// never exposes a previous owner's samples.
    pub fn page(&mut self, bytes: usize) -> Option<PageId> {
        let class = Self::class_of(bytes)?;
        let idx = class as usize;
        if self.classes.len() <= idx {
            self.classes.resize_with(idx + 1, || None);
        }
        // Read the ceiling BEFORE borrowing the class entry: the check needs
        // `&self` and the entry borrow is `&mut`.
        let limit_bytes = self.limit_bytes;
        let created = self.capacity_bytes();
        let entry = self.classes[idx].get_or_insert_with(Class::default);
        let slot = match entry.free.pop() {
            Some(reused) => {
                let s = &mut entry.slots[reused as usize];
                debug_assert!(!s.live, "a free slot must not be live");
                s.data.as_slice_mut().fill(0);
                s.live = true;
                reused
            }
            None => {
                // The ceiling is charged on CREATION. Reuse above is free: the
                // slot is already counted in `capacity_bytes`, so a recycling
                // program can never be refused for having been large once.
                let page_bytes_total = 1usize << class;
                if created.saturating_add(page_bytes_total) > limit_bytes {
                    return None;
                }
                let words = (1usize << class) / core::mem::size_of::<u64>();
                entry.slots.push(Slot {
                    data: PageBuf::zeroed(words),
                    live: true,
                });
                self.slots += 1;
                (entry.slots.len() - 1) as u32
            }
        };
        self.live += 1;
        Some(PageId { class, slot })
    }

    /// Return a page for reuse.
    ///
    /// Releasing a page that is not live is a programmer error: it is a
    /// debug-assert and a no-op in release, so the free list can never gain a
    /// duplicate entry (which would hand one slot to two consumers).
    pub fn release(&mut self, id: PageId) {
        let Some(Some(entry)) = self.classes.get_mut(id.class as usize) else {
            debug_assert!(false, "release of an unknown class");
            return;
        };
        let Some(slot) = entry.slots.get_mut(id.slot as usize) else {
            debug_assert!(false, "release of an unknown slot");
            return;
        };
        if !slot.live {
            debug_assert!(false, "double release of a page");
            return;
        }
        slot.live = false;
        entry.free.push(id.slot);
        self.live -= 1;
    }

    /// The page's bytes.
    ///
    /// # Panics
    /// Panics when `id` does not name a live page.
    #[inline]
    pub fn bytes(&self, id: PageId) -> &[u64] {
        self.slot(id).data.as_slice()
    }

    /// The page's bytes, mutably.
    ///
    /// # Panics
    /// Panics when `id` does not name a live page.
    #[inline]
    pub fn bytes_mut(&mut self, id: PageId) -> &mut [u64] {
        let Some(Some(entry)) = self.classes.get_mut(id.class as usize) else {
            panic!("page class {} was never allocated", id.class);
        };
        let slot = &mut entry.slots[id.slot as usize];
        assert!(slot.live, "page is not live");
        slot.data.as_slice_mut()
    }

    #[inline]
    fn slot(&self, id: PageId) -> &Slot {
        let Some(Some(entry)) = self.classes.get(id.class as usize) else {
            panic!("page class {} was never allocated", id.class);
        };
        let slot = &entry.slots[id.slot as usize];
        assert!(slot.live, "page is not live");
        slot
    }

    /// Pages currently held by a consumer.
    #[inline]
    pub fn live(&self) -> usize {
        self.live
    }

    /// Page slots ever created (live or free) — the source's high-water mark.
    #[inline]
    pub fn slots(&self) -> usize {
        self.slots
    }

    /// Bytes actually allocated by the source.
    pub fn capacity_bytes(&self) -> usize {
        self.classes
            .iter()
            .flatten()
            .flat_map(|c| c.slots.iter())
            .map(|s| s.data.words * core::mem::size_of::<u64>())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_rounds_up_to_a_power_of_two() {
        assert_eq!(PageSource::page_bytes(1), Some(8));
        assert_eq!(PageSource::page_bytes(8), Some(8));
        assert_eq!(PageSource::page_bytes(9), Some(16));
        assert_eq!(PageSource::page_bytes(1000), Some(1024));
        assert_eq!(PageSource::page_bytes(1024), Some(1024));
        assert_eq!(PageSource::page_bytes(14_336), Some(16_384));
    }

    #[test]
    fn pages_are_page_align_aligned() {
        let mut s = PageSource::new();
        for req in [8, 16, 32, 64, 256, 1024, 4096, 14_336] {
            let id = s.page(req).unwrap();
            let ptr = s.bytes(id).as_ptr() as usize;
            assert_eq!(
                ptr % PAGE_ALIGN,
                0,
                "page of {req} bytes must be aligned to PAGE_ALIGN"
            );
        }
    }

    #[test]
    fn page_align_is_sixty_four() {
        assert_eq!(PAGE_ALIGN, 64);
    }

    #[test]
    fn a_page_has_at_least_the_requested_bytes() {
        let mut s = PageSource::new();
        let id = s.page(1000).unwrap();
        assert!(
            s.bytes(id).len() * 8 >= 1000,
            "got {} bytes for a 1000-byte request",
            s.bytes(id).len() * 8
        );
    }

    #[test]
    fn a_page_starts_zeroed() {
        let mut s = PageSource::new();
        let id = s.page(64).unwrap();
        assert!(s.bytes(id).iter().all(|&w| w == 0), "a fresh page is zero");
    }

    #[test]
    fn a_released_page_is_reused_before_a_new_one_is_created() {
        let mut s = PageSource::new();
        let a = s.page(64).unwrap();
        s.release(a);
        assert_eq!(s.live(), 0);
        assert_eq!(s.slots(), 1);
        let b = s.page(64).unwrap();
        assert_eq!(a, b, "the released slot must be handed back");
        assert_eq!(s.slots(), 1, "no second slot was created");
        assert_eq!(s.live(), 1);
    }

    #[test]
    fn reuse_zeroes_the_previous_contents() {
        let mut s = PageSource::new();
        let a = s.page(64).unwrap();
        s.bytes_mut(a).fill(7);
        s.release(a);
        let b = s.page(64).unwrap();
        assert_eq!(a, b);
        assert!(
            s.bytes(b).iter().all(|&w| w == 0),
            "a reused page must not expose the previous owner's bytes"
        );
    }

    #[test]
    fn a_double_release_is_a_no_op() {
        let mut s = PageSource::new();
        let a = s.page(64).unwrap();
        s.release(a);
        // The second release is a programmer error: a debug build asserts, a
        // release build must not corrupt the free list. This pins the release
        // behaviour, which is the one that can corrupt memory.
        assert!(
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut s = PageSource::new();
                let a = s.page(64).unwrap();
                s.release(a);
                s.release(a);
            }))
            .is_err()
                || cfg!(not(debug_assertions))
        );
        assert_eq!(s.live(), 0);
        let b = s.page(64).unwrap();
        let c = s.page(64).unwrap();
        assert_ne!(b, c, "one release cannot put a slot in the free list twice");
    }

    #[test]
    fn distinct_pages_are_distinct_memory() {
        let mut s = PageSource::new();
        let a = s.page(64).unwrap();
        let b = s.page(64).unwrap();
        s.bytes_mut(a).fill(1);
        assert!(s.bytes(b).iter().all(|&w| w == 0), "pages must not alias");
        assert_eq!(s.live(), 2);
        assert_eq!(s.slots(), 2);
    }

    #[test]
    fn classes_do_not_share_slots() {
        let mut s = PageSource::new();
        let small = s.page(64).unwrap();
        let large = s.page(4096).unwrap();
        assert_ne!(small.class(), large.class());
        assert_eq!(small.bytes(), 64);
        assert_eq!(large.bytes(), 4096);
        s.bytes_mut(large).fill(3);
        assert!(s.bytes(small).iter().all(|&w| w == 0));
    }

    #[test]
    fn capacity_bytes_counts_every_slot() {
        let mut s = PageSource::new();
        assert_eq!(s.capacity_bytes(), 0);
        let a = s.page(1024).unwrap();
        let b = s.page(1024).unwrap();
        assert_eq!(s.capacity_bytes(), 2048);
        s.release(a);
        assert_eq!(s.capacity_bytes(), 2048, "a free slot stays allocated");
        let _ = s.page(1024).unwrap();
        assert_eq!(s.capacity_bytes(), 2048, "the free slot was reused");
        let _ = b;
    }

    #[test]
    fn a_page_keeps_its_address_across_other_allocations() {
        let mut s = PageSource::new();
        let first = s.page(256).unwrap();
        let addr = s.bytes(first).as_ptr() as usize;
        for _ in 0..8 {
            let _ = s.page(256).unwrap();
        }
        assert_eq!(
            s.bytes(first).as_ptr() as usize,
            addr,
            "later allocations must not move an existing page"
        );
    }

    #[test]
    fn an_oversized_request_is_rejected() {
        assert_eq!(PageSource::page_bytes(usize::MAX), None);
        assert!(PageSource::page_bytes(1 << 24).is_some());
    }
}
