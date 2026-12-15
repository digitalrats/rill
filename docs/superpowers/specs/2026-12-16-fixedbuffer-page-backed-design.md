# `FixedBuffer` as a `PagePool` allocation

**Status:** DESIGN — accepted in conversation, not implemented.
**Date:** 2026-12-16
**Scope:** `rill-core::memory` (`PageSource`, `PagePool`, `RegionHandle`) and the
`rill-core::buffer::FixedBuffer` type; the `rill-lang` FFI/`Algorithm` boundary
that consumes buffers.

---

## 1. Intent

A `FixedBuffer<T, BUF>` is the buffer type rill-lang's `Algorithm::process`
works with. Its memory is owned by rill-core's memory manager:

> `FixedBuffer` must be allocated by the rill-core memory manager, with the
> physical placement in `PagePool` — its page must be exactly one such buffer
> by size.

`PageSource` remains the single byte allocator underneath. `PAGE_ALIGN = 64` is
the **single alignment control point** for pages (useful for portability to
other platforms; rill has been tested on ARM). Every page is 64-byte aligned.

`RegionHandle<T>` is still the reference-counted handle used to place a buffer
into the rill-lang arena (`Value::Buffer(RegionHandle<T>)`). A `FixedBuffer`
wraps/owns a `RegionHandle` and exposes its page as `[T]` to `Algorithm`.

The old stack representation (`FixedBuffer { data: [T; SIZE] }`,
`FixedBuffer::new()` without a pool, `Default`, `From<[T; SIZE]>`) is removed.
`FixedBuffer::new` and `FixedBuffer::from_array` allocate a new page from the
`PagePool` and create a handle for it.

## 2. Ownership and shape

```text
PageSource (PAGE_ALIGN = 64, power-of-two size classes)
  └── PagePool<T>
        one page == one FixedBuffer<T, BUF>
        (page.bytes() == BUF * size_of::<T>())
        take()    -> Option<RegionHandle<T>>   (offset 0, len BUF)
        release() <- &RegionHandle<T>
  └── FixedBuffer<T, BUF>          owning typed view
        handle: RegionHandle<T>
        new(pool)            -> Option<Self>   zero-filled page
        from_array(pool, a)  -> Option<Self>   page filled with `a`
        from_slice(pool, s)  -> Option<Self>   page copied/padded
        from_handle(handle)  -> Option<Self>   adopts an existing handle
        Deref/DerefMut        -> [T]           slices for Algorithm / math
        as_array/as_mut_array -> &[T; BUF]     / &mut [T; BUF]
        Clone                  shares the same page (Rc)
        same_page              page identity
  └── Value::Buffer(RegionHandle<T>) in the rill-lang arena
```

`FixedBuffer` keeps no back-pointer to the pool: release is still explicit
through `PagePool::release(&handle)` at the existing drop paths.

## 3. Decisions

### 3.1 `PAGE_ALIGN = 64`

- One public constant in `rill-core::memory::source`, re-exported from
  `rill-core::memory`: `pub const PAGE_ALIGN: usize = 64;`.
- `PageSource` replaces `Box<[u64]>` page storage with a private `PageBuf`
  allocated with `std::alloc::alloc_zeroed(Layout::from_size_align(bytes,
  PAGE_ALIGN))` and freed with `dealloc` using the same layout in `Drop`.
  `PageBuf::as_slice/as_mut_slice` expose the page as `&[u64]` / `&mut [u64]`,
  preserving the existing `PageSource::bytes`/`bytes_mut` API.
- Every page — including small 8/16/32-byte classes — is 64-byte aligned.
- `PageSource` size classes and zeroing rules are unchanged: fresh pages are
  zeroed by `alloc_zeroed`; a released page is zeroed on reuse.

### 3.2 `PagePool` exact-page contract

`PagePool<T>` stays runtime-sized (no new const generic) so existing
`ForeignRegistry<T>`, `WorldConfig<T>` and `WorldState<T, BUF>` signatures do
not gain a second type parameter.

- `PagePool::new(source, len)`:
  - `len == 0` is the degenerate empty pool: no assertion, `take()` returns
    `None`. (`WorldState::new` uses it before `seat`.)
  - for `len > 0`, `bytes = len * size_of::<T>()` must satisfy
    `bytes.is_power_of_two()`, `bytes >= MIN_PAGE_BYTES` (8), and
    `align_of::<T>() <= PAGE_ALIGN`; otherwise `new` panics with a message
    naming the bad size.
- `PagePool::take()`:
  - a fresh page is zeroed by `PageSource`; a slot popped from the pool's own
    `free` list is zeroed (`handle.with_data_mut(|s| s.fill(T::ZERO))`) before
    it is handed out, so `FixedBuffer::new` always returns a zero-filled buffer;
  - asserts `page.bytes() == bytes` (streamlined: the page is exactly one
    buffer by size) and returns `RegionHandle` with `offset = 0`, `len = len()`.
- `PagePool::release(&RegionHandle<T>)` keeps its identity check and
  double-release debug assertion.

### 3.3 `RegionHandle` borrowing accessors

`RegionHandle<T>` gains:

```rust
pub fn as_slice(&self) -> &[T];
pub fn as_mut_slice(&mut self) -> &mut [T];
```

Both carry `// SAFETY:` comments: the handle's range is within the slab, the
slab never moves (chunked / page backing), and the graph is single-threaded
with the existing single-writer / many-reader discipline. `with_data` /
`with_data_mut` stay and are equivalent reads/writes. `as_slice`/`as_mut_slice`
are what let `FixedBuffer` implement the `Buffer<T>` trait and `Deref`.

### 3.4 `FixedBuffer<T, BUF>` page-backed

In `rill-core/src/buffer/buffer_trait.rs`:

```rust
pub struct FixedBuffer<T, const BUF: usize> {
    handle: RegionHandle<T>,
}

impl<T: Transcendental, const BUF: usize> FixedBuffer<T, BUF> {
    pub fn new(pool: &mut PagePool<T>) -> Option<Self>;
    pub fn from_array(pool: &mut PagePool<T>, data: [T; BUF]) -> Option<Self>;
    pub fn from_slice(pool: &mut PagePool<T>, slice: &[T]) -> Option<Self>;
    pub fn from_handle(handle: RegionHandle<T>) -> Option<Self>;
    pub fn handle(&self) -> &RegionHandle<T>;
    pub fn into_handle(self) -> RegionHandle<T>;
    pub fn same_page(&self, other: &Self) -> bool;
}
```

- `new` asserts `pool.len() == BUF` (a mismatched pool is a wiring bug) and
  returns `None` only on pool exhaustion.
- `from_array` / `from_slice` allocate via `new` then copy; `from_slice`
  copies `min(slice.len(), BUF)` and leaves the rest zero.
- `from_handle` returns `None` when `handle.len() != BUF`.
- `as_slice(&self) -> &[T]`, `as_mut_slice(&mut self) -> &mut [T]`,
  `as_array(&self) -> &[T; BUF]`, `as_mut_array(&mut self) -> &mut [T; BUF]`
  (via `TryInto` from the slice, with an internal invariant), `Deref<Target =
  [T]>`, `DerefMut`, `Clone` (shares the page through `RegionHandle`), and the
  existing `Buffer<T>` impl (`capacity`/`len` = `BUF`, `fill`, `copy_from`,
  `clear`) implemented through `as_slice`/`as_mut_slice`.
- Remove `#[repr(align(16))]`, the inline `data: [T; SIZE]` field, `Default`,
  and `From<[T; SIZE]>` (allocation now requires a pool). `Debug` prints the
  handle's offset/len; no inline array is printed.

### 3.5 `rill-lang` FFI/Algorithm boundary

`Value::Buffer(RegionHandle<T>)` does not change: the arena keeps the handle.
The change is at the block-call boundary (`exec_value_foreign` in
`rill-lang/src/backend/interp.rs`):

- Input handles are moved into `FixedBuffer::from_handle` values (or their
  page slices are read through a `FixedBuffer` view) and passed to
  `Algorithm::process` as `Some(&input_fb.as_slice()[..n])`.
- The output page is taken from `take_buffer_page`, wrapped with
  `FixedBuffer::from_handle`, written directly by `Algorithm::process` into
  `&mut out_fb.as_mut_slice()[..n]`, and its handle is boxed back into
  `Value::Buffer` via `into_handle`.
- The scalar-broadcast input path keeps working, but its temporary storage is
  a lazily created `[T; BUF]` stack scratch (`Option<[T; BUF]>`) instead of a
  per-call `Vec<T>`. The old `Vec<T>` input copy and `scratch_out` round-trip
  are deleted.
- `PagePool::take` / `release` in `WorldState` are unchanged in shape; the FFI
  registry's `Option<&mut PagePool<T>>` signature is unchanged.

### 3.6 Performance contract

`rill-core`'s slice math (`sin_slice`, `atan2_slice`, `SlicePair`, and the
plain scalar loops) relies on LLVM auto-vectorization; this change must not
replace those loops with hand-written SIMD. Its performance effect is positive:
FFI calls no longer allocate per-call input `Vec`s or copy the output through a
scratch array, and all pages are 64-byte aligned.

## 4. Non-goals

- No `Rill.Math` / host-function FFI work (separate change).
- No rewrite of `ValueBufferUn/Bin/Scan` or other buffer instructions to
  `FixedBuffer` beyond the `Algorithm` boundary.
- No deletion of `MemoryRegion` / `ChunkedVec` / `BufferAllocator`; they stay
  for existing users and tests. `PagePool` still constructs its handle through
  `MemoryRegion::from_page` in this change.
- No language type-system change (no scalar↔buffer coercion changes).
- No change to `Value::Buffer`'s variant or to `RegionHandle`'s public shape.

## 5. Measured starting point (for the implementer)

- `PageSource` allocates pages as `Box<[u64]>` (8-byte aligned).
- `PagePool<T>` already takes `len` and returns `RegionHandle<T>` over a
  `MemoryRegion::from_page`; `len` is passed as `BUF` from
  `WorldState::alloc_page_budget`.
- `rill-core::buffer::FixedBuffer<T, SIZE>` is `{ data: [T; SIZE] }`, 16-byte
  aligned, stack-backed; its only in-tree consumer is
  `rill-core/benches/alignment_bench.rs`.
- `rill-lang` `exec_value_foreign` currently copies a page into `Vec<T>` /
  `[T; BUF]` scratch and copies the result back.
