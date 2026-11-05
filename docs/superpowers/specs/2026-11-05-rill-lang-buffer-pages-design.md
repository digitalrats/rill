# rill: buffers as pages of the shared page source (design)

> **Status:** IMPLEMENTED except step 7, which was dropped on measurement
> (§5.1). See §5 for the commit of each step.
> **Date:** 2026-11-05
> **Measured on:** `82133b1` (after OD-77 was recorded).
> **Supersedes:** the `world.buffers` half of
> `2026-11-04-rill-lang-page-source-design.md` (that design kept a
> `Vec<RegionHandle<T>>` table and only unified the malloc front; this one
> deletes the table).
> **Scope:** delete `WorldState::buffers`, allocate every sample buffer through
> `PageSource`, and key a buffer by its PAGE, not by a value register.

---

## 0. What the code does today, measured

### 0.1 `world.buffers` is a table of pages, indexed by register number

`alloc_buffers` (`program.rs:696`) carves `ir.num_buffers` handles of `BUF`
samples each with `chunk_cap = BUF`, so every handle IS exactly one page:

```
handle[0] offset=0    len=256
handle[1] offset=256  len=256
handle[2] offset=512  len=256
handle[3] offset=768  len=256
```

The pages exist and are correctly non-spanning. The defect is the KEY.

### 0.2 The key is a value register, and that is a run-time panic

`Value::Buffer(usize)` holds an index into that table, and the index handed in
is `dst = reg + base`. Measured on clean HEAD:

```
head (map (\b -> b * bufferFromDouble 2.0) [bufferFromDouble 1.0])
-> index out of bounds: the len is 12 but the index is 19   (interp.rs:5143)
```

The `map` fragment carries `ValueBufferBin { dst: 8, .. }` while
`num_buffers = 12`; the call frame places the fragment at `base = 12`, so `8`
becomes `19`. Two constructors index the table with that raw value and neither
bounds-checks it:

| Site | Code | Guard |
|---|---|---|
| `ValueBufferConst` | `world.buffers[*dst]` (`interp.rs:2864`) | none |
| `BufferFromDouble` | `let di = dst` (`interp.rs:5123`) | none |
| `BufferFromArray` | `let di = dst` (`interp.rs:5076`) | none |
| `exec_value_buffer_unary` | `di` from `dst` (`interp.rs:1504`) | none |
| the other 15 buffer ops | `buffer_index(ir, world, reg, base)` | falls back to `reg` when out of range, which ALIASES another frame's page |

That is OD-77 (`DOCS-GAPS.md`).

### 0.3 `num_buffers` is `next_value_reg`, so pages are carved by register count

Measured, count of `ValueBuffer*` instructions vs the table size:

| Program | `num_buffers` | buffer sites | pages needed |
|---|---|---|---|
| `1.0 + 2.0` (scalars only) | 13 | 0 | **0** |
| `bufferFromDouble 1.0` | 7 | 0 | 0 |
| `a + b` | 15 | 1 | 1 |
| `a + b + c` | 23 | 2 | 2 |

13 pages x 256 samples = 13 KiB for a program that never touches a buffer.

### 0.4 No page is ever returned, and a buffer id can be DUPLICATED

`drop_value_children` (`interp.rs:745`) has no `Buffer` arm, `MemoryRegion` has
no `free`/`put`, and `BufferAllocator` is dropped at the end of `seat`.

Worse, one buffer id can appear in several arena slots. Measured:

| Expression | arena slots holding `Value::Buffer` |
|---|---|
| `let b = bufferFromDouble 1.0 in [b, b]` | **2** |
| `let f b = (b, b) in f (bufferFromDouble 1.0)` | **2** |

`[b, b]` builds two cons cells; `alloc_copy`/`alloc_copy_slot` clone the value
and `clone_pooled`'s fallback is plain `clone` (`arena.rs:443`), so both slots
carry the SAME id. This is not a leak detail — it decides the ownership model
(§2.5): without a page reference count, the first `drop_ref` would free a page
the second slot still names.

### 0.5 The factories that receive the allocator throw it away

Every one of the 24 registered factories names the parameter `_alloc`:

```
grep -c 'register_' rill-lang/src/register.rs   -> 24
grep -c '_alloc' rill-lang/src/register.rs      -> 18   (the rest take no allocator)
```

So `Option<&mut BufferAllocator<T>>` is a public EXTENSION point with no
in-tree consumer.

---

## 1. The model

One byte source per world. Three consumers carve pages from it. A buffer IS a
page, named by its id and counted by the pool.

```
PageSource (bytes, ALIGN = 8, free lists per size class)
 ├── Arena<Value>     carve -> page_cap Slot<Value>   (page_cap <= 256)
 ├── PagePool<T>      carve -> BUF T                  <- the buffer pool
 │      and the BUFFER value is a u32 page id from this pool
 └── BufferPool       carve -> 8/16/.../256 refs (one page per class)
```

`world.buffers` does not exist. `Value::Buffer(u32)` holds a **page id**, and
`dst` never participates in addressing.

### 1.1 Why every size already fits a power-of-two class

Measured, bytes per page and the class it rounds to:

| Consumer | Bytes | Class | Waste |
|---|---|---|---|
| arena page, 256 x `Slot<Value>` (56 B) | 14 336 | 16 384 | 12.5% |
| arena page, 4 x `Slot<Value>` (a unit-test arena) | 224 | 256 | 12.5% |
| sample page, 256 x `f32` | 1 024 | 1 024 | 0.0% |
| payload page, 256 x `ArenaRef` | 1 024 | 1 024 | 0.0% |
| tape, 1024 x `f32` | 4 096 | 4 096 | 0.0% |
| tape, 8 x `f32` | 32 | 32 | 0.0% |

The arena's page is `capacity.max(1).next_power_of_two().min(256)` SLOTS
(`arena.rs:100`), so its byte size follows from that slot count — the table
above lists both ends, and both round into the class table with the same 12.5%
waste. `tape_loop` capacities in the corpus are exactly `8` and `1024`, both
powers of two. So the class table has no external fragmentation, and internal
waste is bounded at 12.5%, paid once per arena page.

### 1.2 Why a page id and not a handle inside `Value`

`Option<RegionHandle<f32>>` measures 24 B, and `Value` is 48 B, so a handle
WOULD fit. It is rejected for a different reason: `Value` is not generic over
`T` (it is shared by `f32` and `f64`), so a typed handle cannot be a field
without making `Value` generic — about 700 sites. A 4-byte page id keeps
`Value` at 48 B and keeps type erasure in one place: `PagePool<T>`.

---

## 2. The types

### 2.1 `PageSource` (`rill-core/src/memory/source.rs`, new)

Backing storage is `Vec<u64>` per page, not `Box<[u8]>`: a `Vec<u64>` is
8-byte aligned BY TYPE, so the alignment requirement (§1.1, `ALIGN = 8`,
driven by `align_of::<Slot<Value>>() == 8`) is satisfied without a custom
allocator and without `#[repr(align)]` tricks. One `Box<[u64]>` per page slot
means a page never moves and nothing is ever copied on growth.

```rust
/// A byte arena that hands out 8-aligned pages by size class.
///
/// A page is carved ONCE and NEVER moves: its address is stable for the
/// source's lifetime, which is what lets a consumer borrow it as `[T]`.
/// Backing storage is `u64` so the 8-byte alignment is a property of the
/// element type, not of a runtime request.
pub struct PageSource {
    classes: Vec<Class>,
}

struct Class {
    /// Bytes per page in this class: a power of two, >= 8.
    bytes: usize,
    /// One allocation per page slot. Addresses never change.
    slots: Vec<Box<[u64]>>,
    /// Slot indices available for reuse.
    free: Vec<u32>,
}

impl PageSource {
    /// A fresh page slot of `bytes` rounded up to a power of two (minimum 8).
    /// Reuses a released slot of the same class before allocating.
    pub fn page(&mut self, bytes: usize) -> Option<PageId>;
    /// Return a slot to its class's free list.
    /// Debug-asserts the slot is currently live; a double release is a
    /// programmer error and does NOT duplicate the free-list entry.
    pub fn release(&mut self, id: PageId);
    /// The class byte size a request of `bytes` maps to.
    pub fn page_bytes(bytes: usize) -> usize;
    /// Borrow a page's bytes.
    pub fn bytes(&self, id: PageId) -> &[u64];
    /// Mutably borrow a page's bytes.
    pub fn bytes_mut(&mut self, id: PageId) -> &mut [u64];
}

/// A page slot: the class it belongs to and its index within that class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageId {
    class: u16,
    slot: u32,
}
```

`PageId` stays `Copy` deliberately: it is a NAME, not an owner. Ownership lives
in `PagePool`'s reference count (§2.5), so a copied `PageId` cannot double-free.

### 2.2 `PagePool<T>` (`rill-core/src/memory/pages.rs`, new)

The buffer pool. It is the SAME page system, viewed as `[T]`, and it owns the
reference count that makes duplication safe:

```rust
/// A pool of `BUF`-sample buffers, carved from the world's [`PageSource`].
///
/// This is what `WorldState::buffers` used to be, with three differences:
/// a buffer is named by its PAGE, a released page returns to the pool, and a
/// page has its OWN reference count (an arena slot's rc tracks the slot, not
/// the page).
pub struct PagePool<T> {
    source: Rc<UnsafeCell<PageSource>>,
    /// One entry per live page id.
    pages: Vec<PageEntry>,
    /// Ids whose count reached zero, ready for reuse.
    free: Vec<u32>,
    /// Elements per page (BUF).
    len: usize,
    /// Hard bound when growth is disabled; `None` = grow on demand.
    budget: Option<usize>,
    _elem: PhantomData<T>,
}

struct PageEntry {
    page: PageId,
    /// Arena values naming this page. A page is LIVE while this is > 0.
    refs: u32,
}

impl<T: Scalar> PagePool<T> {
    /// A new page with refcount 1, reusing a freed id first.
    pub fn take(&mut self) -> Option<u32>;
    /// One more VALUE now names this page (`refs += 1`).
    pub fn retain(&mut self, id: u32);
    /// One value stopped naming it (`refs -= 1`); the page is released at 0.
    /// A release at 0 is a bug: debug-assert, and a no-op in release.
    pub fn release(&mut self, id: u32);
    /// Read access to page `id` as `[T]`.
    pub fn with_data(&self, id: u32, f: impl FnOnce(&[T]));
    /// Write access to page `id` as `[T]`.
    ///
    /// MUST NOT be nested for the same `id`: `&mut [T]` and `&[T]` over one
    /// page would alias. An op that needs two views of one page copies to a
    /// stack scratch first, as `ValueBufferUn` already does (`interp.rs:1503`).
    pub fn with_data_mut(&self, id: u32, f: impl FnOnce(&mut [T]));
    /// Live pages and total ids handed out.
    pub fn live(&self) -> usize;
    pub fn capacity(&self) -> usize;
}
```

`with_data`/`with_data_mut` take `&self` because the source is behind
`UnsafeCell`, exactly like `RegionHandle` (`region.rs:101`). The byte-to-`[T]`
cast is the ONE new `unsafe`:

```rust
// SAFETY: the source allocates a page as `[u64]` of exactly `page_bytes(len *
// size_of::<T>())` bytes, so the allocation is at least `len * size_of::<T>()`
// bytes and 8-aligned (u64 element type). `T` is a `Scalar` (f32/f64), so
// `align_of::<T>() <= 8` and the pointer is aligned for `T`. The page is carved
// once and never moves, so the slice is valid for the source's lifetime, which
// the `Rc` in this pool pins. No other live reference to this range exists
// during the call: `with_data_mut` is not nested for the same id.
let s = unsafe { std::slice::from_raw_parts_mut(ptr as *mut T, self.len) };
```

### 2.3 `Value::Buffer(u32)`

```rust
/// A first-class sample buffer: an id in the world's [`PagePool`], which owns
/// the page and its reference count. The `Value` enum is not generic over `T`,
/// so a buffer names its page by id and the pool resolves it.
Buffer(u32),
```

### 2.4 Why the return path is NOT `ArenaValue`

An earlier draft routed the page return through a new
`ArenaValue::take_released_page`, because `Arena<V>` is not generic over `T`.
That is rejected: measured, a `Value::Buffer` is dropped in paths that never
reach `Arena::drop_ref` — `drop_value_children`'s `alloc_owned` failure path
(`interp.rs:463`), and the `ValueWriteCell` slot replacement
(`interp.rs:1882`, which calls `drop_value_children` after `mutate_slot`).
Instead the count is decremented at the SAME two functions that already walk a
value's children:

```rust
// drop_value_children (interp.rs:745), a new arm:
Value::Buffer(id) => world.pages.release(*id),
```

and incremented wherever a buffer VALUE is duplicated:

```rust
// alloc_copy / alloc_copy_slot / pool_clone_value, before the new slot is filled:
if let Some(Value::Buffer(id)) = world.arena.get(r) {
    world.pages.retain(*id);
}
```

`drop_value_children` and `recount_children` are already mirrored pair
(`interp.rs:519` vs `interp.rs:745`), so the retain/release sites stay
symmetric by construction — the same rule the arena's child RC already follows.

### 2.5 Ownership rule, stated once

> **A page is live while at least one arena value names it. `PagePool::refs`
> counts those values.**

| Event | Count |
|---|---|
| a constructor takes a page | `refs = 1` |
| an arena value is duplicated (`alloc_copy`, `alloc_copy_slot`, `clone_pooled`) | `refs += 1` |
| an arena value is dropped (`drop_value_children`, `Arena::drop_ref` at rc 0) | `refs -= 1` |
| `refs` reaches 0 | the page returns to the pool |

This is why `Value::Buffer` may stay `Clone`: cloning a buffer value is what
`[b, b]` legitimately does, and the pool counts it.

---

## 3. What is deleted

| Deleted | Replaced by |
|---|---|
| `WorldState::buffers: Vec<RegionHandle<T>>` | `WorldState::pages: PagePool<T>` |
| `alloc_buffers` (`program.rs:696`) | `PagePool::new(&source, budget)` |
| `buffer_index` + `buffer_index_fallback` (24 lines) | the page id IS `Value::Buffer(id)`; no fallback |
| `num_buffers = next_value_reg` | `num_buffers` = a page BUDGET (a hint, not a table length) |
| `WorldState::buffers_len` | `PagePool::capacity` |
| `WorldState::copy_buffer`'s table lookup | `PagePool::with_data` |
| `Option<&mut BufferAllocator<T>>` in the 24 factory signatures | `Option<&mut PagePool<T>>` |
| 32 `world.buffers[i]` sites | `world.pages.with_data(id, ...)` |

OD-77 disappears as a consequence: no site computes a table index from
`reg + base` any more.

---

## 4. Goals, non-goals, anti-goals

**Goals**
- One path to the system allocator per world (`PageSource`).
- A buffer is a PAGE, named by id; `dst` never addresses a page.
- A released buffer returns its page; the next constructor reuses it.
- `world.buffers` is gone.

**Non-goals**
- No GC. Pages: refcount + free list. Arena slots: RC + free list. Payload:
  class list.
- No change to `Value`'s size (stays 48 B) or to `ArenaRef` (stays `u32`).
- No per-tick reset; the program is one-shot.
- No parallelism.
- Buffers stay opaque: no `Show`, no `Eq` (measured: `Value::Buffer` is read
  only to resolve its id — `interp.rs:494`, `1472`, `1343`).

**Anti-goals**
- A page that moves (would invalidate every live `&[T]`).
- A buffer keyed by anything except its page.
- An implicit `Double`/`Array` to buffer conversion (OD-69 stays closed).
- Passing a page id back to the source twice.

---

## 5. Order of work, each gate-checked

Each step compiles, passes the name-set gate, and is its own commit.

| Step | Work | Status |
|---|---|---|
| **1** | `PageSource` + `PagePool<T>` in `rill-core::memory` | **done** (`c38ce52`) |
| **2** | Arena carves its slot pages from the world's `PageSource` | **done** (`96f3865`) |
| **3** | Constructors take a page; `Value::Buffer` names a PAGE, not a register | **done** — OD-77 fixed (`141e7ee`, `03ef709`) |
| **4** | Rename the pool honestly; drop the eager carve | **done** |
| **5** | A page is released when the last value naming it dies | **done** (`e1cc031`) |
| **5b** | `Value<T>` carries `RegionHandle<T>`; the pool hands out handles | **done** (`099aedb`) |
| **6** | Factory signature takes `Option<&mut PagePool<T>>`; `BufferAllocator` is gone from the language | **done** (`1d14554`) |
| **7** | Payload `BufferPool` carves its blocks from the same source | **DROPPED — see §5.1** |

### 5.1 Step 7 is dropped, because allocation is COMPILE-TIME

The original step 7 would have replaced the payload pool's `Vec<ArenaRef>` with
a borrowed page slice, removing 109-704 `Vec` allocations. Measured, that is the
wrong trade:

**Those allocations are a build-time cost, not a run cost.** A counting global
allocator over the real execution path reports the SAME 20 allocations per run
for every program measured — `io` only, `io` + 8 scalars, `io` + `map` over a
list, `io` + a buffer, `io` + an 8-element list. The payload pool contributes
**zero** per run:

| Budget | `Vec` allocations at SEAT |
|---|---|
| 512 | 7 |
| 2048 | 109 |
| 16384 | 704 |

**Why there is no per-run cost to remove.**

1. There are **no ticks**. `main :: IO ()` runs ONCE (`ProgramRunner::run` →
   `run_main_io`); `seat` happens once in the constructor.
2. `process()` will **never exist**. Execution models that arrive later are
   THREAD implementations layered over `rill-io` backends, and those already
   allocate their working buffers and delay buffers once, at construction —
   which is what compilation can do.

So every allocation in this system is **compile-time by construction**. The RT
profile therefore regulates the RUN, and the run allocates nothing per program
shape.

**The cost of the original step 7** was not the 87 `take_buf`/`put_buf` sites or
the 57 `Vec<ArenaRef>` sites; it was the LIFETIME. A borrowed payload makes
`Value<'a, T>`, and `Value` just became an owning `Rc`-based `Value<T>`. That
trades away the ownership model the rest of this work established, for a saving
paid once at build time.

**Anti-goal it would violate:** "a buffer that can move". A borrowed payload is
exactly the kind of aliasing pressure the page model was introduced to remove.

## 6. Acceptance, measured not asserted

1. `grep -c 'world\.buffers\|self\.buffers' rill-lang/src` returns **0**.
2. `grep -c 'buffer_index' rill-lang/src` returns **0**.
3. The OD-77 reproduction returns a buffer whose samples are all `2.0` instead
   of panicking:

   ```
   head (map (\b -> b * bufferFromDouble 2.0) [bufferFromDouble 1.0])
   ```

4. A scalar program carves **0** pages (`1.0 + 2.0`); `a + b + c` carves **2**
   (measured against today's 13 and 23).
5. Two constructors in sequence, first value dropped, reuse ONE page
   (`live() == 1`, `capacity() == 1`).
6. `let b = bufferFromDouble 1.0 in [b, b]` keeps the page live while either
   value lives: `refs == 2`, and dropping both returns it.
7. Code-only `BufferAllocator` count in `rill-lang/src` is **0** (the two
   remaining mentions are doc comments and are rewritten).
8. `cargo clippy -p rill-core -p rill-lang --features dsp` reports 0 warnings.
9. The gate's failing-NAME set is unchanged (26), run with
   `RUST_MIN_STACK=33554432`, compared with `comm -13` against
   `/tmp/opencode/baseline_gate.txt`.

---

## 7. Risks, named

| Risk | Why it is real | Mitigation |
|---|---|---|
| `unsafe` byte-to-`[T]` cast | a new `unsafe` block | `Vec<u64>` backing makes alignment a type property; ONE `SAFETY` comment; Miri on the §6 step-1 tests |
| Page reused while a value still names it | a stale id would read another value's page | §2.5 refcount; `[b, b]` measured as the real duplication case |
| Releasing a page twice | would put one slot in the free list twice | `release` at 0 is a debug-assert and a release-build no-op; the free list cannot gain a duplicate |
| Nested `with_data`/`with_data_mut` on one page | two live views of one page alias | stated in §2.2: one writer at a time, ops needing two views copy to scratch (the existing `ValueBufferUn` pattern) |
| `num_buffers` as a budget | under-provisioning would fault a valid program | growth on demand when `config.growable`; the strict path keeps the budget as a hard bound and latches `ProcessError`, as the arena does |
| Factories lose `BufferAllocator` | public API break | no in-tree factory uses it (measured); out-of-tree registrants break, which the project accepts at this stage |
