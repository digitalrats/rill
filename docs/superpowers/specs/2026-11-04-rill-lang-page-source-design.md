# rill: one page source for values and sample buffers (design)

> **Status:** Design proposed; NOT implemented.
> **Date:** 2026-11-04
> **Measured on:** `c0315ad`.
> **Supersedes:** `2026-11-04-rill-lang-unified-allocator-design.md` (which
> proposed one allocator with one lifetime policy — wrong, see §2).
> **Scope:** one PAGE SOURCE under two policies (arena slots, sample buffers),
> plus payload buffers carved from the same source at a finer granularity.

---

## 0. The measured starting point

Four things reach the system allocator today; one of them is dead:

| # | Consumer | Allocator | What | Status |
|---|---|---|---|---|
| 1 | `world.arena` | `Arena::with_capacity` | `ChunkedVec<Slot<Value>>`, 256 × 56 B | live |
| 2 | `world.buffers` (samples) | `BufferAllocator::new` | `ChunkedVec<T>`, 256 × 4 B | live |
| 3 | `@` delays | `BufferAllocator::new` | `ChunkedVec<T>` | **DEAD** |
| 4 | payload buffers | `BufferPool::new` | one `Vec<ArenaRef>` per value, 1..256 refs | live |

Proof that #3 is dead (measured):
- `delay_lens` is written by **nobody** (`grep 'delay_lens.push\|delay_lens ='`
  is empty; every constructor passes `Vec::new()`);
- `ValueBufferDelayRead` / `ValueBufferDelayWrite` have **no emitter** in
  `lower.rs`;
- the two runtime readers (`interp.rs:2887, 2960`) index `world.delays[*line]`,
  which can only be an empty `Vec`.

So the work is three live fronts, not four.

### What "payload" is, precisely

Not data — a **buffer of references owned by one value**:

```
Value::Record(fields)      fields: Vec<ArenaRef>
Value::Sum(tag, fields)    fields: Vec<ArenaRef>
Value::Set { elems }       elems:  Vec<ArenaRef>
Value::Array { elems, .. } elems:  Vec<ArenaRef>
Value::Map { pairs }       pairs:  Vec<(ArenaRef, ArenaRef)>
```

`ArenaValue::detach_payload` returns exactly that `Vec<ArenaRef>` on drop, and
`BufferPool` recycles it. One payload per composite value — measured 9 for a
small program and 279 for a larger one.

---

## 1. The proposal

One source of PAGES, three ways to carve them:

```
PageSource (bytes, aligned 8)
 ├── Arena          carve → Slot<Value>   (256 slots per page)
 ├── MemoryRegion   carve → T             (256 samples per page)
 └── BufferPool     carve → ArenaRef       (1..256 refs per buffer, size classes)
```

The first two consume a page as ONE unit (a page is a page). The third
**subdivides** a page into many small buffers — its size classes are a policy
over the same bytes, not a separate allocator.

### Why the page size is `chunk_cap = 256` ELEMENTS

`ChunkedVec` is generic over `T`, so "256" is elements, and the byte cost follows
from `T`:

| Consumer | Element | 256 elements |
|---|---|---|
| Arena | `Slot<Value>` (56 B, align 8) | 14 KiB |
| Samples | `T = f32` (4 B, align 4) | 1 KiB |
| Payload page | `ArenaRef` (4 B, align 4) | 1 KiB |

The arena's page is already capped at 256 slots (`c0315ad`), which is what makes
one page size meaningful for both.

---

## 2. Why NOT one allocator with one lifetime

Measured, not stylistic:

- **Sample buffers are static.** `alloc_buffers` documents `static with program
  lifetime (SP-4 Tier-1)`; the count is `ir.num_buffers`. A run lifetime would
  force a re-carve the design exists to avoid.
- **Value slots are per-run with RC.** `drop_ref` frees a slot the moment its
  count hits zero. A single end-of-run reset would hold memory longer or need a
  tracer — a GC nothing here wants.
- **Payload buffers are per-value with COW.** Their lifetime is the VALUE's, not
  the run's and not the program's.

So: **one page source, three lifetime policies.** The earlier draft conflated
the two levels; this one does not.

---

## 3. The types

### 3.1 `PageSource`: bump now, size classes when freeing arrives

```rust
/// A monotonic byte arena with `ALIGN`-aligned pages.
///
/// Pages are never freed and never move: a page's address is stable for the
/// source's lifetime, which is what lets a `ChunkedVec` borrow it as `[T]`.
pub struct PageSource {
    pages: Vec<Box<[u8]>>,     // ALIGN-aligned, obtained from the system allocator
    next: usize,               // first un-carved byte
    align: usize,              // 8: the strictest element in the family
}
```

**Why no free list yet.** Nothing frees a page today: `MemoryRegion::next` only
grows, and the arena's pages are held for the world's lifetime. A monotonic
allocator is therefore sufficient and has no fragmentation to manage.

**Why it will not fragment when freeing arrives.** Every size the code asks for
is already rounded to a power of two, measured:

| Consumer | Requested | Rounded to |
|---|---|---|
| sample buffers | `BUF` | `BUF.next_power_of_two()` = 256 |
| `@` delays (dead) | `max_delay` | `max_delay.next_power_of_two()` |
| arena page | `capacity` | `capacity.next_power_of_two().min(256)` |
| payload buffers | 1..256 refs | class `[8,16,32,64,128,256]` |
| `tape_loop` | `capacity` | the test corpus uses 8 and 1024 — **already powers of two** |

So the sizes form a MENU, not a continuum, and a free list keyed by size class
(buddy-style) has **no external fragmentation inside a class** — only internal
waste, bounded by 2x (`tape_loop 100` would round to 128, 22% idle).

When freeing lands, `PageSource` grows a class table and the API does not change:

```rust
// now
fn page(&mut self, bytes: usize) -> &mut [u8];        // bump
// later (same call, class-backed)
fn page(&mut self, bytes: usize) -> &mut [u8];        // pop from class 2^k
```

**A page whose size is NOT a power of two is not offered**, and this design
should refuse to grow such a consumer rather than accept a fragmenting size.

### 3.1a `Tape` needs its own page size, and that is compatible

`TapeRing` reads and writes through `RingStorage::with_data`/`with_data_mut`,
which hand out a **contiguous** `&[T]`. A multi-page tape is therefore not
expressible: `tape_loop 1024` needs one page of 1024 elements, not four of 256.

Measured: `MemoryRegion::bump` already guarantees a handle never spans a page,
and `alloc_delays` already chose `chunk_cap` from the consumer's size. So the
rule is not "every page is 256"; it is:

> **A page is the consumer's rounded size.** 256 for sample buffers and arena
> slots; `capacity.next_power_of_two()` for a tape.

Both are powers of two, so both fit the same class table when freeing arrives.

`ALIGN = 8` because `Slot<Value>` needs 8 and the others need 4 — one alignment
serves all, which is what makes `from_raw_parts` sound for every `T` in the
family.

### 3.2 `ChunkedVec` gains a borrowed page

```rust
enum Page {
    Owned(Box<[T]>),        // today's path; kept for tests and for `growable`
    Carved { src: Rc<RefCell<PageSource>>, offset: usize },
}
```

`at`/`at_mut`/`slab_slice`/`slab_slice_mut` are unchanged: they index
`self.chunks[c]`, and a `Carved` page materialises that slice through the
source.

**The soundness condition** is exactly what §1 guarantees: a page is carved once
and never moves, so a `&[T]` over it stays valid. Every `unsafe` block carries a
`SAFETY` comment naming this invariant, per the `memory/` module's policy.

### 3.3 `BufferPool::new_from(source, budget)`

The size classes stay. What changes is where the BYTES come from: instead of
`Vec::with_capacity(cap)` per buffer, the pool carves its blocks out of pages
obtained from the same `PageSource`.

---

## 4. Goals and non-goals

**Goals**
- One path to the system allocator per world.
- One page size (256 elements) shared by the arena and the sample region.
- Payload buffers carved from the same bytes at class granularity.

**Non-goals**
- No GC. Slots: RC + free list. Payload: class free list. Region: cursor.
- No per-tick reset (the program is one-shot: `ProgramRunner::run` runs `main`
  to completion).
- No change to `Value`, `ArenaRef`, `Buffer`'s representation, or any lifetime.
- No parallelism.

**Anti-goals**
- A carved page that can move (would invalidate every live `&[T]`).
- Alignment smaller than `align_of::<Slot<Value>>()`.
- Loss of the `BufferPool` size-class guarantee (a 2-ref payload must still get
  a small block).

---

## 5. Order of work, each gate-checked

| Step | Work | Gate |
|---|---|---|
| **0** | Arena page capped at 256 slots | **done** (`c0315ad`) |
| **1** | Delete the dead `@`-delay path (`alloc_delays`, `RegionDelay`, `delay_lens`, the two instructions) | no new failures |
| **2** | `PageSource` + `ChunkedVec::with_source`, used by the ARENA only | no new failures |
| **3** | `MemoryRegion` takes pages from the same source | no new failures |
| **4** | `BufferPool` carves its blocks from the source | no new failures |
| **5** | Count allocator calls in a test: one front, page-granular | new test |

Step 1 first: it removes a front for free and proves the dead-path claim with a
compile-time deletion rather than a comment.

---

## 6. Acceptance, measured not asserted

1. `grep -c 'into_boxed_slice' rill-core/src/memory/chunked.rs` is 1 (the
   `Owned` fallback), not 2.
2. A counting allocator records FEWER calls for the same program (the test pins
   the direction and the page granularity, not a magic number).
3. Every memory unit test passes (`arena`, `pool`, `region`, `chunked`).
4. The gate's failing-NAME set is unchanged (26), run with
   `RUST_MIN_STACK=33554432`.
5. clippy 0 in `rill-core` and `rill-lang`.

---

## 7. What this buys, stated with measurements

| | Now | After |
|---|---|---|
| System-allocator fronts | 3 live (4 total, 1 dead) | **1** |
| Page size | two (1024 slots vs 256 samples) | **256 elements, one rule** |
| `Vec` allocations for payload | 9 (small) / 279 (larger) | pages, then classes |
| Lifetimes | 3 (correct) | 3 (unchanged) |

The reduction that matters most: **279 individual `Vec`s become pages**, while
the size-class policy that makes a 2-ref payload cheap survives untouched.
