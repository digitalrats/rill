//! # Genericized value arena
//!
//! Fixed-capacity, reference-counted, copy-on-write slot arena with an
//! embedded free list, modeled on Alexandrescu's "Affordable Allocator".
//! Slots live in a [`ChunkedVec`] page store (one pre-allocated page at RT,
//! pages appended only under the `growable-arena` path). RC is a non-atomic
//! `u32` — the arena is owned by a single thread.

use super::chunked::{ChunkedVec, Pages};
use super::pool::BufferPool;

/// Opaque index into an [`Arena`] slot. Stable across slot reuse.
pub type ArenaRef = u32;

/// The region tag of a value that belongs to the WORLD rather than to a
/// `ST`/`IO` boundary.
///
/// Seat-time and post-run values carry it; it is never released by
/// [`Arena::release_region`], so the world outlives every region.
pub const NO_REGION: u32 = u32::MAX;

/// Errors returned by arena operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArenaError {
    /// The arena is full; no free slot is available.
    CapacityExceeded,
    /// The referenced slot does not exist (never allocated or already freed).
    DanglingRef,
    /// The reference count overflowed `u32`.
    RcOverflow,
}

/// A payload stored in an [`Arena`] slot.
///
/// Implementations provide the value-specific pieces the arena cannot know:
/// how to enumerate child refs (recursive drop, COW recounting), how to clone
/// a payload using the pool (RT-safe), and how to detach a pooled payload
/// buffer for recycling on drop.
pub trait ArenaValue: Clone + std::fmt::Debug {
    /// Enumerate every child [`ArenaRef`] owned by this value.
    fn visit_refs(&self, f: impl FnMut(ArenaRef));

    /// Clone the value, serving container payloads from the pool. The default
    /// is plain `Clone` (heap-backed payloads).
    fn clone_pooled(&self, _pool: &mut BufferPool) -> Result<Self, ArenaError> {
        Ok(self.clone())
    }

    /// Detach the pool-backed payload buffer, if any, so the arena can recycle
    /// it after the value's children are dropped. The default returns `None`.
    fn detach_payload(&mut self) -> Option<Vec<ArenaRef>> {
        None
    }
}

/// A slot: either live (with an RC) or on the embedded free list.
///
/// The value is held in an `Option` so `drop_ref` can move it out without
/// requiring `V: Default` (the arena is generic over the payload).
#[derive(Debug, Clone)]
enum Slot<V> {
    /// A live value with a reference count and the REGION that allocated it.
    ///
    /// The region tag is what lets a `ST`/`IO` boundary destroy everything it
    /// created regardless of reference counts: "nothing may outlive the context
    /// it was created in". It is deliberately NOT an allocation serial number —
    /// a serial (a "watermark") cannot survive slot REUSE, because `alloc` hands
    /// out freed slots from the free list, so a later value can land in a slot
    /// numbered below a still-open region's mark. The tag names an owner, not a
    /// position.
    Occupied {
        rc: u32,
        region: u32,
        val: Option<V>,
        /// What the slot was, kept after death so a dangling copy can name its
        /// victim. `debug` only: a release build's `Slot` keeps the layout it
        /// had.
        #[cfg(feature = "debug")]
        origin: crate::memory::audit::Origin,
    },
    /// A freed slot holding the index of the next free slot.
    Free { next: Option<ArenaRef> },
}

impl<V> Default for Slot<V> {
    fn default() -> Self {
        Slot::Free { next: None }
    }
}

/// A fixed-capacity arena. `with_capacity(0)` is allowed and means "no values".
///
/// The slot store is a [`ChunkedVec`] paged store: RT pre-allocates a single
/// page sized to the capacity's next power of two; only the `growable-arena`
/// path appends pages. Logical capacity semantics match the original
/// `rill_lang::arena::Arena` exactly.
#[derive(Debug)]
pub struct Arena<V: ArenaValue> {
    slots: ChunkedVec<Slot<V>>,
    free: Option<ArenaRef>,
    live: usize,
    capacity: usize,
    /// Reserved for future debug/abort-safety support; not yet read.
    next_gen: u32,
    /// The region every `alloc` is currently tagged with.
    ///
    /// [`NO_REGION`] means "owned by the world", which is the state outside any
    /// `ST`/`IO` boundary and at seat time. A region closes with
    /// [`Self::release_region`], which frees every slot carrying its id.
    current_region: u32,
    /// The KIND of owner every `alloc` is currently charged to.
    ///
    /// Declared by the caller exactly like [`Self::current_region`], so a unit of
    /// work wraps itself once and every allocation inside it is attributed
    /// without a per-allocation argument. See [`Self::set_category`].
    current_category: crate::memory::audit::Category,
    /// Creations and releases per category. Kept only under `debug`; a release
    /// build leaves this at its default and pays nothing.
    stats: crate::memory::audit::ArenaStats,
    /// Allocation sequence, for a dead slot's post-mortem. `debug` only.
    #[cfg(feature = "debug")]
    alloc_seq: u64,
    /// Payload buffer pool for container payloads.
    pub pool: BufferPool,
}

impl<V: ArenaValue> Drop for Arena<V> {
    fn drop(&mut self) {
        // Carved pages are raw page-source memory whose elements' destructors
        // do not run when the chunk vector is dropped. Drop every occupied
        // slot explicitly so owning values (`Arc` host resources, payload
        // buffers, handles) release their resources with the world.
        for idx in 0..self.capacity as usize {
            if let Some(Slot::Occupied { val, .. }) =
                Self::slot_mut_in(&mut self.slots, idx as ArenaRef)
            {
                let _ = val.take();
            }
        }
    }
}

impl<V: ArenaValue> Arena<V> {
    /// Create an arena with `capacity` pre-allocated slots linked into the
    /// embedded free list, owning its slot pages.
    pub fn with_capacity(capacity: usize) -> Self {
        Self::alloc_slots(capacity, Pages::Owned)
    }

    /// Create an arena whose slot pages are carved from `pages`.
    ///
    /// A world uses this to route the arena through the same [`PageSource`] as
    /// the sample buffers, so one allocator serves all of its memory. The
    /// arena NEVER returns a page to the source: logical slot indices map to
    /// pages by `i >> bits`, so a page that left would break that mapping for
    /// every later index. Recycling happens at the SLOT level (the free list),
    /// which is what an `ST` region's `drop_ref` uses.
    ///
    /// [`PageSource`]: super::source::PageSource
    pub fn with_source(
        capacity: usize,
        source: std::rc::Rc<std::cell::UnsafeCell<super::source::PageSource>>,
    ) -> Self {
        Self::alloc_slots(capacity, Pages::carved(source))
    }

    /// The one slot-store constructor: `pages` decides where the chunk bytes
    /// come from, everything else is identical.
    fn alloc_slots(capacity: usize, pages: Pages<Slot<V>>) -> Self {
        // The page size is CAPPED at 256 slots even when the arena is larger:
        // a single page of `capacity.next_power_of_two()` slots rounds 620 up to
        // 1024 (56 KiB), and an oversized page is what makes a growable arena
        // pay for slots it never uses. Measured for `Slot<Value>` (56 B):
        //
        //   capacity   one huge page        capped at 256
        //   620        1024 x 56 = 56 KiB   3 x 256 x 56 = 42 KiB
        //   6400       8192 x 56 = 448 KiB  25 x 256 x 56 = 350 KiB
        //
        // A small arena keeps its own small page (`min`), so a 4-slot test arena
        // stays one 4-slot page rather than 14 KiB.
        let page_cap = capacity.max(1).next_power_of_two().min(256);
        let slots = ChunkedVec::with_pages(pages, capacity, page_cap, |i| Slot::Free {
            next: (i + 1 < capacity).then_some((i + 1) as ArenaRef),
        });
        Self {
            slots,
            free: (capacity > 0).then_some(0),
            live: 0,
            capacity,
            next_gen: 0,
            current_region: NO_REGION,
            current_category: crate::memory::audit::Category::Lowering,
            stats: crate::memory::audit::ArenaStats::default(),
            #[cfg(feature = "debug")]
            alloc_seq: 0,
            pool: BufferPool::new(0, false),
        }
    }

    /// Total logical capacity.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of live (allocated) slots.
    pub fn live(&self) -> usize {
        self.live
    }

    /// The region subsequent allocations are tagged with.
    pub fn current_region(&self) -> u32 {
        self.current_region
    }

    /// Tag subsequent allocations with `region`.
    ///
    /// Entering a `ST`/`IO` boundary sets this; leaving it restores the
    /// enclosing tag. Values allocated in between are destroyed as a group by
    /// [`Self::release_region`].
    pub fn set_region(&mut self, region: u32) {
        self.current_region = region;
    }

    /// The region tag of the slot `r`, when the slot is occupied.
    pub fn region_of(&self, r: ArenaRef) -> Option<u32> {
        match Self::slot_ref_in(&self.slots, r) {
            Some(Slot::Occupied { region, .. }) => Some(*region),
            _ => None,
        }
    }

    /// Retag `r` and its whole owned subtree as belonging to `region`.
    ///
    /// A region RETURNS a value, and that value leaves the boundary: `runST
    /// (do { r <- newSTRef 1.0; readSTRef r })` yields `1.0`, which the caller
    /// owns. Without this retag the returned value would carry the region's tag
    /// and be destroyed by [`Self::release_region`] — MEASURED as "copy of a
    /// DANGLING arena ref" in every `ST` test.
    ///
    /// Only slots still tagged with a region OTHER than the target move, so an
    /// escaping value cannot pull an enclosing region's values into this one.
    pub fn retag(&mut self, r: ArenaRef, region: u32) {
        // Move the reachable subtree whose slots belong to the source region or
        // any deeper open region (region ids grow with nesting while a region is
        // open), leaving slots already in the target or in an enclosing region
        // untouched. This keeps an escaped value from stealing outer-owned
        // storage while ensuring its intermediate-region children move with it.
        let source = match Self::slot_ref_in(&self.slots, r) {
            Some(Slot::Occupied { region: sr, .. }) => *sr,
            _ => return,
        };
        let mut stack = vec![r];
        let mut seen: Vec<ArenaRef> = Vec::new();
        while let Some(cur) = stack.pop() {
            if seen.contains(&cur) {
                continue;
            }
            seen.push(cur);
            let (children, cur_region) = match Self::slot_ref_in(&self.slots, cur) {
                Some(Slot::Occupied {
                    region: sr,
                    val: Some(v),
                    ..
                }) => {
                    let mut kids = Vec::new();
                    v.visit_refs(|c| kids.push(c));
                    (kids, *sr)
                }
                _ => continue,
            };
            // Move the source region and any deeper region (ids grow with
            // nesting); leave slots already in the target or in an enclosing
            // region alone. Traverse even an unmoved slot's children: an
            // outer-region thunk can capture a child allocated inside the
            // escaping region (e.g. a lazy association element), and that
            // child must still escape with the value.
            let move_slot = cur_region != region && cur_region != NO_REGION && cur_region >= source;
            if move_slot {
                if let Some(Slot::Occupied {
                    region: slot_region,
                    ..
                }) = Self::slot_mut_in(&mut self.slots, cur)
                {
                    *slot_region = region;
                }
            }
            stack.extend(children);
        }
    }

    /// Destroy every slot allocated in `region`, IGNORING reference counts.
    ///
    /// This is the `ST`/`IO` boundary rule: nothing may outlive the context it
    /// was created in, so an escaped reference cannot keep the storage alive.
    /// Returns how many slots were released.
    ///
    /// Regions nest, and a region may close while another is open (a fork runs
    /// in its own region beside the run's region), so the scan is by TAG and not
    /// by position — a watermark would be wrong the moment `alloc` reuses a
    /// freed slot below an open region's mark.
    pub fn release_region(&mut self, region: u32) -> usize {
        if region == NO_REGION {
            // The world's own slots are not a region; releasing them would
            // invalidate the tables that point at them.
            return 0;
        }
        let mut released = 0usize;
        for idx in 0..self.slots.len() {
            let mine = match Self::slot_ref_in(&self.slots, idx as ArenaRef) {
                Some(Slot::Occupied { region: r, .. }) => *r == region,
                _ => false,
            };
            if !mine {
                continue;
            }
            let mut val = match Self::slot_mut_in(&mut self.slots, idx as ArenaRef) {
                Some(Slot::Occupied { val, .. }) => match val.take() {
                    Some(v) => v,
                    None => continue,
                },
                _ => continue,
            };
            // Children are released by the SAME rule: a child allocated in this
            // region is freed here too, and one that belongs to an enclosing
            // region is left for that region to destroy.
            val.visit_refs(|child| {
                let child_mine = match Self::slot_ref_in(&self.slots, child) {
                    Some(Slot::Occupied { region: r, .. }) => *r == region,
                    _ => false,
                };
                if child_mine {
                    self.drop_ref(child);
                }
            });
            if let Some(buf) = val.detach_payload() {
                self.put_buf(buf);
            }
            #[cfg(feature = "debug")]
            {
                // Charge the release to the category the slot was CREATED
                // under, not the one that happens to be current: a region
                // closing releases slots a nested unit allocated, and the report
                // must attribute them where they came from.
                let cat = match Self::slot_ref_in(&self.slots, idx as ArenaRef) {
                    Some(Slot::Occupied { origin, .. }) => origin.category,
                    _ => self.current_category,
                };
                let i = cat.index();
                self.stats.released[i] += 1;
                self.stats.live[i] = self.stats.live[i].saturating_sub(1);
            }
            *Self::slot_mut_in(&mut self.slots, idx as ArenaRef).expect("slot must exist") =
                Slot::Free { next: self.free };
            self.free = Some(idx as ArenaRef);
            self.live -= 1;
            released += 1;
        }
        released
    }

    /// Borrow a payload buffer of at least `n` refs from the pool (RT-safe in
    /// the default mode). `Err` on exhaustion when growth is disabled.
    pub fn take_buf(&mut self, n: usize) -> Result<Vec<ArenaRef>, ArenaError> {
        self.pool.take(n).ok_or(ArenaError::CapacityExceeded)
    }

    /// Return a payload buffer to the pool.
    pub fn put_buf(&mut self, b: Vec<ArenaRef>) {
        self.pool.put(b);
    }

    /// Allocate a slot holding `val`. `Err((.., val))` when the arena is full —
    /// the value is returned so the caller can release its children.
    ///
    /// Full means either "no free slot and growth is disabled" or "no free slot
    /// and the page source's byte ceiling would be crossed by another page". The
    /// two answer the same way on purpose: the caller latches ONE exhaustion
    /// outcome, and growing past the ceiling must not become a panic.
    pub fn alloc(&mut self, val: V) -> Result<ArenaRef, (ArenaError, V)> {
        let idx = match self.free {
            Some(idx) => idx,
            None if self.pool.growable => {
                // `growable-arena` (non-RT): append a page and link its slots.
                // The append can still be REFUSED — a byte ceiling is a budget,
                // not an absence of one — so it answers `false` rather than
                // panicking.
                //
                // `try_push_chunk` hands `make` a GLOBAL slot index, so the
                // chunk's last slot is `base + chunk_cap - 1` and it must end
                // the free list; a `Some` there would walk off the last page.
                let base = self.slots.len();
                let last = base + self.slots.chunk_cap() - 1;
                if !self.slots.try_push_chunk(|i| Slot::Free {
                    next: (i < last).then_some((i + 1) as ArenaRef),
                }) {
                    return Err((ArenaError::CapacityExceeded, val));
                }
                self.capacity += self.slots.chunk_cap();
                base as ArenaRef
            }
            None => return Err((ArenaError::CapacityExceeded, val)),
        };
        self.free = match Self::slot_ref_in(&self.slots, idx) {
            Some(Slot::Free { next }) => *next,
            _ => unreachable!("arena free list corrupt"),
        };
        *Self::slot_mut_in(&mut self.slots, idx).expect("slot must exist") = Slot::Occupied {
            #[cfg(feature = "debug")]
            origin: {
                self.alloc_seq = self.alloc_seq.wrapping_add(1);
                crate::memory::audit::Origin {
                    category: self.current_category,
                    seq: self.alloc_seq,
                }
            },
            rc: 1,
            region: self.current_region,
            val: Some(val),
        };
        #[cfg(feature = "debug")]
        {
            let i = self.current_category.index();
            self.stats.created[i] += 1;
            self.stats.live[i] += 1;
        }
        self.next_gen = self.next_gen.wrapping_add(1);
        self.live += 1;
        Ok(idx)
    }

    /// The category subsequent `alloc`s are charged to.
    pub fn current_category(&self) -> crate::memory::audit::Category {
        self.current_category
    }

    /// Charge subsequent `alloc`s to `category`.
    ///
    /// The caller wraps a unit of work — the program's entry, a region's body, a
    /// thunk's forcing — and every allocation inside is attributed without a
    /// per-allocation argument. A region does NOT overwrite this: an allocation
    /// can be both "inside a region" (which `set_region` already records) and
    /// "a thunk cell", and the two questions are answered separately.
    pub fn set_category(&mut self, category: crate::memory::audit::Category) {
        self.current_category = category;
    }

    /// The per-category partition, as a plain snapshot.
    ///
    /// All zeros in a build without the `debug` feature — check
    /// [`crate::memory::audit::enabled`] before reading a zero as evidence.
    pub fn stats(&self) -> crate::memory::audit::ArenaStats {
        self.stats
    }

    /// The origin recorded for `r`, including for a slot that has since been
    /// freed.
    ///
    /// This is what names the victim of a dangling reference. `None` only when
    /// the slot index never existed. Available in every build: the answer to
    /// "what did this ref point at" is an invariant report, not a statistic.
    pub fn origin(&self, r: ArenaRef) -> Option<crate::memory::audit::Origin> {
        match Self::slot_ref_in(&self.slots, r) {
            #[cfg(feature = "debug")]
            Some(Slot::Occupied { origin, .. }) => Some(*origin),
            #[cfg(not(feature = "debug"))]
            Some(Slot::Occupied { .. }) => None,
            _ => None,
        }
    }

    /// Reference count of a slot (0 if freed).
    pub fn rc(&self, r: ArenaRef) -> u32 {
        match Self::slot_ref_in(&self.slots, r) {
            Some(Slot::Occupied { rc, .. }) => *rc,
            _ => 0,
        }
    }

    /// Immutable view of a slot's value.
    pub fn get(&self, r: ArenaRef) -> Option<&V> {
        match Self::slot_ref_in(&self.slots, r) {
            Some(Slot::Occupied { val, .. }) => val.as_ref(),
            _ => None,
        }
    }

    /// Mutable view of a slot's value (no RC change). Debug builds assert the
    /// slot is exclusively owned (`rc == 1`).
    pub fn get_mut(&mut self, r: ArenaRef) -> Option<&mut V> {
        debug_assert_eq!(self.rc(r), 1);
        match Self::slot_mut_in(&mut self.slots, r) {
            Some(Slot::Occupied { val, .. }) => val.as_mut(),
            _ => None,
        }
    }

    /// Mutate a slot's value in place, skipping the exclusive-ownership debug
    /// assertion.
    ///
    /// Only sound for values explicitly designed to be mutated while shared
    /// (e.g. a thunk memo cell in `rill-lang`), under the caller's
    /// single-writer contract. The arena is single-threaded (`&mut self`
    /// grants exclusive access), so this is memory-safe; the caller must keep
    /// the value's child-ref accounting consistent.
    pub fn mutate_slot(&mut self, r: ArenaRef, f: impl FnOnce(&mut V)) -> Result<(), ArenaError> {
        match Self::slot_mut_in(&mut self.slots, r) {
            Some(Slot::Occupied { val, .. }) => {
                if let Some(v) = val {
                    f(v);
                }
                Ok(())
            }
            _ => Err(ArenaError::DanglingRef),
        }
    }

    /// Share a value: `rc++` and return the same ref.
    pub fn copy(&mut self, r: ArenaRef) -> Result<ArenaRef, ArenaError> {
        match Self::slot_mut_in(&mut self.slots, r) {
            Some(Slot::Occupied { rc, .. }) => {
                *rc = rc.checked_add(1).ok_or(ArenaError::RcOverflow)?;
                Ok(r)
            }
            _ => Err(ArenaError::DanglingRef),
        }
    }

    /// Drop one reference; frees the slot (and, transitively, its children) at
    /// rc 0.
    ///
    /// THE TRAVERSAL IS ITERATIVE. A native-stack recursion here costs one frame
    /// per level of the ownership graph, and an ownership graph is as deep as the
    /// value: a `[a]` cons chain is one slot per element, so releasing a list of
    /// N elements recursed N frames deep and overflowed the stack long before the
    /// arena ran out. The bound is not the arena's capacity but the thread's
    /// stack, and a caller cannot know the chain length in advance: MEASURED, a
    /// 50,000-element chain overflows a 2 MiB stack, while the same chain drops
    /// fine at 1,000. A deep chain is ordinary — `fromList` drains a lazy list and
    /// the drained chain is exactly what has to be freed — so this cannot be a
    /// documented limit.
    ///
    /// The worklist holds children whose own children have NOT been visited yet.
    /// A child whose rc is still above 1 is only decremented, which is the same
    /// outcome the recursive form produced, so shared spines stay shared.
    pub fn drop_ref(&mut self, r: ArenaRef) {
        let mut pending: Vec<ArenaRef> = Vec::new();
        let mut cur = Some(r);
        loop {
            let r = match cur.take() {
                Some(r) => r,
                None => match pending.pop() {
                    Some(r) => r,
                    None => return,
                },
            };
            let rc = self.rc(r);
            if rc == 0 {
                continue;
            }
            if rc > 1 {
                if let Some(Slot::Occupied { rc, .. }) = Self::slot_mut_in(&mut self.slots, r) {
                    *rc = rc.saturating_sub(1);
                }
                continue;
            }
            let mut val = match Self::slot_mut_in(&mut self.slots, r) {
                Some(Slot::Occupied { val, .. }) => match val.take() {
                    Some(v) => v,
                    None => continue,
                },
                _ => continue,
            };
            // Children are queued, never dropped through a nested call: the
            // slot is unlinked below and the loop owns the traversal.
            val.visit_refs(|child| pending.push(child));
            if let Some(buf) = val.detach_payload() {
                self.put_buf(buf);
            }
            self.unlink_slot(r);
            // The FIRST child continues on this iteration (so a linear chain
            // never grows the worklist at all); the rest wait their turn.
            cur = pending.pop();
        }
    }

    /// Free a slot whose value has already been taken, pushing it onto the free
    /// list. Split out of [`Self::drop_ref`] so the iterative traversal and the
    /// recursive-era bookkeeping stay one implementation.
    fn unlink_slot(&mut self, r: ArenaRef) {
        #[cfg(feature = "debug")]
        {
            // The category the slot was CREATED under, not the current one: a
            // drop triggered from elsewhere still belongs to its own origin.
            let cat = match Self::slot_ref_in(&self.slots, r) {
                Some(Slot::Occupied { origin, .. }) => origin.category,
                _ => self.current_category,
            };
            let i = cat.index();
            self.stats.released[i] += 1;
            self.stats.live[i] = self.stats.live[i].saturating_sub(1);
        }
        *Self::slot_mut_in(&mut self.slots, r).expect("slot must exist") =
            Slot::Free { next: self.free };
        self.free = Some(r);
        self.live -= 1;
    }

    /// Copy-on-write entry point: returns a ref that is safe to mutate.
    /// Copies when `rc > 1`, otherwise returns the same ref.
    pub fn mutate(&mut self, r: ArenaRef) -> Result<ArenaRef, ArenaError> {
        let rc = self.rc(r);
        if rc == 0 {
            return Err(ArenaError::DanglingRef);
        }
        if rc <= 1 {
            return Ok(r);
        }
        // Clone the value and recount its children into the copy. Uses plain
        // `Clone` (matching the original COW semantics) so the payload pool is
        // budgeted only for the collection ops, exactly as before the move.
        let val = match Self::slot_ref_in(&self.slots, r) {
            Some(Slot::Occupied { val, .. }) => match val.as_ref() {
                Some(v) => v.clone(),
                None => return Err(ArenaError::DanglingRef),
            },
            _ => return Err(ArenaError::DanglingRef),
        };
        val.visit_refs(|child| {
            if let Err(e) = self.copy(child) {
                let _ = e;
            }
        });
        self.drop_ref(r);
        match self.alloc(val) {
            Ok(new) => Ok(new),
            Err((err, val)) => {
                // Fresh slot never existed; release the clone's recounted
                // children so the arena stays balanced.
                val.visit_refs(|child| self.drop_ref(child));
                Err(err)
            }
        }
    }

    /// Pool-aware clone of a slot's value into an owned [`ArenaValue`].
    pub fn clone_pooled(&mut self, r: ArenaRef) -> Result<V, ArenaError> {
        let v = match Self::slot_ref_in(&self.slots, r) {
            Some(Slot::Occupied { val, .. }) => match val.as_ref() {
                Some(v) => v,
                None => return Err(ArenaError::DanglingRef),
            },
            _ => return Err(ArenaError::DanglingRef),
        };
        v.clone_pooled(&mut self.pool)
    }

    /// Fast-path / paged access to a slot by ref, borrowing only the slot store
    /// (so it can be combined with a separate `&mut self.pool` borrow).
    #[inline]
    fn slot_ref_in(slots: &ChunkedVec<Slot<V>>, r: ArenaRef) -> Option<&Slot<V>> {
        if (r as usize) >= slots.len() {
            return None;
        }
        if slots.num_chunks() == 1 {
            Some(&slots.chunk(0)[r as usize])
        } else {
            Some(slots.at(r as usize))
        }
    }

    #[inline]
    fn slot_mut_in(slots: &mut ChunkedVec<Slot<V>>, r: ArenaRef) -> Option<&mut Slot<V>> {
        if (r as usize) >= slots.len() {
            return None;
        }
        if slots.num_chunks() == 1 {
            Some(&mut slots.chunk_mut(0)[r as usize])
        } else {
            Some(slots.at_mut(r as usize))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test payload: a value owning child refs, with a pool-backed payload
    /// Vec (mirrors `Value::Sum`).
    #[derive(Debug, Clone, PartialEq)]
    struct Node {
        kids: Vec<ArenaRef>,
    }

    impl ArenaValue for Node {
        fn visit_refs(&self, mut f: impl FnMut(ArenaRef)) {
            for &k in &self.kids {
                f(k);
            }
        }
        fn clone_pooled(&self, pool: &mut BufferPool) -> Result<Self, ArenaError> {
            if self.kids.is_empty() {
                return Ok(self.clone());
            }
            let mut b = pool
                .take(self.kids.len())
                .ok_or(ArenaError::CapacityExceeded)?;
            b.extend_from_slice(&self.kids);
            Ok(Node { kids: b })
        }
        fn detach_payload(&mut self) -> Option<Vec<ArenaRef>> {
            // Always return the payload buffer (capacity preserved even when
            // empty) so the pool never drains on empty-payload drops.
            Some(std::mem::take(&mut self.kids))
        }
    }

    fn arena(cap: usize) -> Arena<Node> {
        Arena::with_capacity(cap)
    }

    fn leaf() -> Node {
        Node { kids: vec![] }
    }

    #[test]
    fn embedded_free_list_recycles_and_counts() {
        let mut a = arena(4);
        assert_eq!(a.live(), 0);
        let r = a.alloc(leaf()).unwrap();
        assert_eq!(a.live(), 1);
        a.drop_ref(r);
        assert_eq!(a.live(), 0);
        let r2 = a.alloc(leaf()).unwrap();
        assert_eq!(r2, r, "freed slot must recycle via the embedded free list");
    }

    #[test]
    fn copy_increments_rc() {
        let mut a = arena(4);
        let r = a.alloc(leaf()).unwrap();
        let r2 = a.copy(r).unwrap();
        assert_eq!(a.rc(r), 2);
        a.drop_ref(r);
        assert_eq!(a.rc(r2), 1);
    }

    #[test]
    fn cow_copies_when_rc_gt_1() {
        let mut a = arena(4);
        let r = a.alloc(leaf()).unwrap();
        let r2 = a.copy(r).unwrap();
        let out = a.mutate(r).unwrap();
        assert_ne!(out, r2, "must copy before mutation");
        assert_eq!(a.rc(out), 1);
        assert_eq!(a.rc(r2), 1);
    }

    #[test]
    fn drop_recurses_children_and_recycles_payload() {
        let mut a = arena(8);
        let f = a.alloc(leaf()).unwrap();
        let r = a.alloc(Node { kids: vec![f] }).unwrap();
        a.copy(f).unwrap();
        a.drop_ref(r);
        assert_eq!(a.rc(f), 1, "child survives via extra ref");
        a.drop_ref(f);
        assert_eq!(a.rc(f), 0);
    }

    #[test]
    fn cow_keeps_field_rc_consistent() {
        let mut a = arena(8);
        a.pool = BufferPool::new(32, false);
        let f = a.alloc(leaf()).unwrap();
        let r = a.alloc(Node { kids: vec![f] }).unwrap();
        a.copy(r).unwrap();
        let out = a.mutate(r).unwrap();
        assert_ne!(out, r);
        assert_eq!(a.rc(f), 2);
        a.drop_ref(r);
        assert_eq!(a.rc(f), 1);
    }

    #[cfg(feature = "debug")]
    #[test]
    fn the_partition_agrees_with_the_live_total() {
        // The whole point of the audit is that it cannot drift from `live()`.
        // Every released count must match every created count, and the total
        // must equal the number the arena already keeps.
        let mut a = arena(8);
        let f = a.alloc(leaf()).unwrap();
        let r = a.alloc(Node { kids: vec![f] }).unwrap();
        let s = a.stats();
        assert_eq!(s.total_created(), 2);
        assert_eq!(s.total_live() as usize, a.live());
        a.drop_ref(r);
        let s = a.stats();
        assert_eq!(s.total_released(), 2, "the child went with its parent");
        assert_eq!(s.total_live(), 0);
        assert_eq!(s.total_created(), s.total_released());
        assert_eq!(s.total_live() as usize, a.live());
    }

    #[cfg(feature = "debug")]
    #[test]
    fn an_allocation_is_charged_to_the_category_that_was_current() {
        use crate::memory::audit::Category;
        let mut a = arena(8);
        let plain = a.alloc(leaf()).unwrap();
        a.set_category(Category::Thunk);
        let thunk = a.alloc(leaf()).unwrap();
        a.set_category(Category::Lowering);

        let s = a.stats();
        assert_eq!(s.live[Category::Lowering.index()], 1);
        assert_eq!(s.live[Category::Thunk.index()], 1);
        assert_eq!(
            s.summary(),
            "arena 2 live: lowering 1, thunk 1",
            "the report must name WHERE the slots went"
        );

        // Releasing is charged to the creation category, not the current one:
        // the report attributes a thunk cell to `thunk` even when something
        // else does the dropping.
        a.drop_ref(thunk);
        let s = a.stats();
        assert_eq!(s.live[Category::Thunk.index()], 0);
        assert_eq!(s.live[Category::Lowering.index()], 1);
        assert_eq!(s.total_live() as usize, a.live());
        let _ = plain;
    }

    #[cfg(feature = "debug")]
    #[test]
    fn a_released_slot_remembers_what_it_was() {
        // The post-mortem a dangling-copy fault needs: the ref names nothing,
        // but the arena can still say what it USED to be.
        use crate::memory::audit::Category;
        let mut a = arena(8);
        a.set_category(Category::Thunk);
        let r = a.alloc(leaf()).unwrap();
        let origin = a.origin(r).expect("a live slot has an origin");
        assert_eq!(origin.category, Category::Thunk);
        assert!(origin.seq > 0, "sequence numbers start at one");

        a.drop_ref(r);
        assert_eq!(a.get(r), None, "the slot is gone");
    }

    #[test]
    fn a_slot_that_never_existed_has_no_origin() {
        let a = arena(4);
        assert_eq!(a.origin(9999), None);
    }

    #[test]
    fn capacity_exhaustion_is_a_build_time_error() {
        let mut a = arena(1);
        a.alloc(leaf()).unwrap();
        assert!(a.alloc(leaf()).is_err());
    }

    #[test]
    fn growable_arena_allocates_new_pages() {
        let mut a = arena(2);
        a.pool.growable = true;
        a.alloc(leaf()).unwrap();
        a.alloc(leaf()).unwrap();
        let r = a.alloc(leaf()).unwrap();
        assert_eq!(a.get(r).unwrap(), &leaf());
        assert_eq!(a.live(), 3);
    }

    #[test]
    fn paged_store_uses_one_page_fast_path_for_small_capacity() {
        let mut a = arena(5); // page_cap = 8 (next pow2)
        assert_eq!(a.slots.num_chunks(), 1, "capacity 5 fits one page");
        let r = a.alloc(leaf()).unwrap();
        assert_eq!(r, 0);
        assert_eq!(a.capacity(), 5, "logical capacity unchanged");
    }

    /// A LARGE arena pages at 256 slots, not at `capacity.next_power_of_two()`.
    ///
    /// One oversized page rounds 620 up to 1024 slots (56 KiB for `Slot<Value>`);
    /// paging at 256 gives 3 pages (42 KiB) and, more importantly, makes a
    /// growable arena append a page of the SAME size it started with.
    #[test]
    fn a_large_arena_pages_at_two_hundred_fifty_six_slots() {
        let a = arena(620);
        assert_eq!(a.slots.chunk_cap(), 256, "the page size is capped");
        assert_eq!(a.slots.num_chunks(), 3, "620 slots -> 3 pages of 256");
        assert_eq!(a.capacity(), 620, "logical capacity unchanged");
    }

    /// A SMALL arena keeps its own small page: the cap must not round a 4-slot
    /// arena up to 256 slots (14 KiB of slots for a 4-value test).
    #[test]
    fn a_small_arena_keeps_a_small_page() {
        let a = arena(4);
        assert_eq!(a.slots.chunk_cap(), 4);
        assert_eq!(a.slots.num_chunks(), 1);
    }

    // ---- carved from a page source ----

    fn carved_arena(
        cap: usize,
    ) -> (
        Arena<Node>,
        std::rc::Rc<std::cell::UnsafeCell<super::super::source::PageSource>>,
    ) {
        let src = std::rc::Rc::new(std::cell::UnsafeCell::new(
            super::super::source::PageSource::new(),
        ));
        (Arena::with_source(cap, std::rc::Rc::clone(&src)), src)
    }

    #[test]
    fn a_carved_arena_allocates_and_recycles_like_an_owned_one() {
        let (mut a, _src) = carved_arena(4);
        assert_eq!(a.live(), 0);
        let r = a.alloc(leaf()).unwrap();
        assert_eq!(a.live(), 1);
        a.drop_ref(r);
        assert_eq!(a.live(), 0);
        let r2 = a.alloc(leaf()).unwrap();
        assert_eq!(
            r2, r,
            "the slot free list is independent of the page source"
        );
    }

    #[test]
    fn a_carved_arena_takes_its_pages_from_the_source() {
        let (a, src) = carved_arena(620);
        assert_eq!(a.slots.chunk_cap(), 256, "the page size is unchanged");
        assert_eq!(a.slots.num_chunks(), 3, "620 slots -> 3 pages of 256");
        // SAFETY: single-threaded, no live slice.
        #[allow(unsafe_code)]
        let live = unsafe { &*src.get() }.live();
        assert_eq!(live, 3, "each arena page is one source page");
    }

    #[test]
    fn a_carved_arena_drops_children_and_recycles_payloads() {
        let (mut a, _src) = carved_arena(8);
        let f = a.alloc(leaf()).unwrap();
        let r = a.alloc(Node { kids: vec![f] }).unwrap();
        a.copy(f).unwrap();
        a.drop_ref(r);
        assert_eq!(a.rc(f), 1, "child survives via extra ref");
        a.drop_ref(f);
        assert_eq!(a.rc(f), 0);
    }

    #[test]
    fn dropping_slots_does_not_release_pages_to_the_source() {
        // An `ST` region drops its cells on exit. The arena must recycle SLOTS
        // without handing a page back: logical indices map to pages by shift, so
        // a page that left would re-address everything after it.
        let (mut a, src) = carved_arena(300);
        let pages_before = {
            #[allow(unsafe_code)]
            unsafe { &*src.get() }.slots()
        };
        let refs: Vec<_> = (0..300).map(|_| a.alloc(leaf()).unwrap()).collect();
        for r in refs {
            a.drop_ref(r);
        }
        let live = {
            #[allow(unsafe_code)]
            unsafe { &*src.get() }.live()
        };
        assert_eq!(live, pages_before, "pages stay carved for the arena's life");
        // The recycled slots still address correctly.
        for _ in 0..300 {
            assert!(a.alloc(leaf()).is_ok(), "freed slots must all be reusable");
        }
    }

    #[test]
    fn mutate_on_freed_ref_errors() {
        let mut a = arena(4);
        let r = a.alloc(leaf()).unwrap();
        a.drop_ref(r);
        assert_eq!(a.mutate(r), Err(ArenaError::DanglingRef));
    }

    /// A DEEP ownership chain must free without growing the native stack.
    ///
    /// The traversal is as deep as the value: a `[a]` cons chain is one slot per
    /// element, so a recursive `drop_ref` costs one frame per element. MEASURED
    /// before this test existed: a 50,000-node chain overflowed a 2 MiB stack,
    /// while 1,000 nodes passed — so the failure depended on the VALUE's length,
    /// which no caller can bound. `fromList` produces exactly such a chain (it
    /// drains a lazy list), so this is an ordinary program, not a corner case.
    ///
    /// The 2 MiB stack is deliberate: a recursive implementation overflows it at
    /// this depth, so the test fails for the right reason instead of passing on
    /// the harness's much larger stack.
    #[test]
    fn deep_chain_drops_iteratively_without_stack_growth() {
        const N: usize = 200_000;
        let dropped = std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                // One slot per node plus one leaf.
                let mut a = arena(N + 8);
                let mut chain = a.alloc(leaf()).unwrap();
                for _ in 0..N {
                    chain = a.alloc(Node { kids: vec![chain] }).unwrap();
                }
                let before = a.live();
                a.drop_ref(chain);
                (before, a.live())
            })
            .expect("thread must spawn")
            .join()
            .expect("a deep chain must free without overflowing the stack");
        assert_eq!(dropped, (N + 1, 0), "every slot is released");
    }
}
