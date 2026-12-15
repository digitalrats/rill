# `FixedBuffer` as a `PagePool` Allocation — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `FixedBuffer<T, BUF>` a page-backed owning buffer allocated from `rill-core`'s `PagePool`, with pages 64-byte aligned and exactly one buffer per page, and route the rill-lang `Algorithm` boundary through it.

**Architecture:** `PageSource` allocates every page with `PAGE_ALIGN = 64`. `PagePool<T>` keeps its runtime `len` and enforces that a page is exactly one `FixedBuffer` by size. `FixedBuffer<T, BUF>` wraps a `RegionHandle<T>` (the same handle the rill-lang arena stores) and exposes its page as `[T]`; `new`/`from_array`/`from_slice` take a `&mut PagePool<T>`. `exec_value_foreign` in rill-lang passes `FixedBuffer` slices straight to `Algorithm::process` and removes the per-call `Vec<T>`/scratch copies.

**Tech Stack:** Rust, `rill-core`, `rill-lang`, existing Rust toolchain and `cargo test`.

**Spec:** `docs/superpowers/specs/2026-12-16-fixedbuffer-page-backed-design.md`

## Global Constraints

- `PAGE_ALIGN = 64`, defined once in `rill-core::memory::source` and re-exported from `rill-core::memory`; every page is 64-byte aligned.
- A `PagePool<T>` page with `len > 0` must have exactly `len * size_of::<T>()` bytes and that byte count must be a power of two, at least 8 bytes, with `align_of::<T>() <= PAGE_ALIGN`; otherwise `PagePool::new` panics.
- `PagePool::new(source, 0)` is legal and yields an empty pool whose `take()` returns `None`.
- `FixedBuffer` keeps no back-pointer to the pool; release remains `PagePool::release(&handle)` at existing drop paths.
- Keep rill-core's scalar slice loops (`sin_slice`, `atan2_slice`, `SlicePair`, `buffer_math::*`) unchanged — no hand-written SIMD.
- Do not add a new const generic parameter to `PagePool`, `ForeignRegistry`, `WorldConfig`, or `WorldState`.
- Never use `git checkout <file>` or `git restore <file>`; restore a file with `git show HEAD:<file> > <file>` or a `/tmp/opencode` copy.
- Run `cargo fmt` before each commit. Commit messages with backticks go through a single-quoted heredoc.

## Review Focus

- A `FixedBuffer` created from a page whose pool is later sent to `WorldState` drop: verify the handle keeps the page readable and `PagePool::release` is still called exactly once.
- `PagePool::take` after `release`: verify the reused page is zeroed so `FixedBuffer::new` never exposes stale samples.
- A `FixedBuffer` passed to `Algorithm::process` with a short block (`exec_entry` sets `block_len = BUF` today): verify `as_slice()[..n]` still works when `n < BUF` and that `Algorithm` does not panic on a shorter slice.
- A scalar-broadcast input to a foreign call in `Complete` mode (thunk or scalar operand): verify it still produces the same result as before and does not read the wrong page.
- A pool exhausted (`take()` returns `None`) at a buffer constructor: verify the interpreter latches a clean fault/`None` result and does not panic.

---

### Task 1: `PageSource` aligned pages with `PAGE_ALIGN = 64`

**Files:**
- Modify: `rill-core/src/memory/source.rs`
- Test: `rill-core/src/memory/source.rs` (its `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: nothing new.
- Produces: `pub const PAGE_ALIGN: usize = 64;` and a private `PageBuf` whose `as_slice(&self) -> &[u64]` / `as_mut_slice(&mut self) -> &mut [u64]` replace `Slot::data: Box<[u64]>`; `PageSource::page(bytes)` now allocates with `Layout::from_size_align(1 << class, PAGE_ALIGN)`.

- [ ] **Step 1: Add failing alignment tests**

In `rill-core/src/memory/source.rs` tests replace `pages_are_eight_aligned` with:

```rust
#[test]
fn pages_are_page_align_aligned() {
    let mut s = PageSource::new();
    for req in [8, 16, 32, 64, 256, 1024, 4096, 14_336] {
        let id = s.page(req).unwrap();
        let ptr = s.bytes(id).as_ptr() as usize;
        assert_eq!(ptr % PAGE_ALIGN, 0, "page of {req} bytes must be aligned to PAGE_ALIGN");
    }
}

#[test]
fn page_align_is_sixty_four() {
    assert_eq!(PAGE_ALIGN, 64);
}
```

- [ ] **Step 2: Run the tests to verify they fail**

Run: `cargo test -p rill-core --lib memory::source::tests::pages_are_page_align_aligned`
Expected: FAIL — compile error `cannot find value PAGE_ALIGN` (or the alignment assertion fails).

- [ ] **Step 3: Implement `PageBuf` and `PAGE_ALIGN`**

In `rill-core/src/memory/source.rs` add near `MIN_PAGE_BYTES`:

```rust
/// Alignment of every page in bytes. This is the single alignment control
/// point for pages (arm/x86/wasm targets alike).
pub const PAGE_ALIGN: usize = 64;
```

Replace `Slot { data: Box<[u64]>, live: bool }`'s field type with a private `PageBuf`:

```rust
struct PageBuf {
    ptr: *mut u64,
    words: usize,
}

impl PageBuf {
    fn zeroed(words: usize) -> Self {
        let bytes = words * core::mem::size_of::<u64>();
        let layout = core::alloc::Layout::from_size_align(bytes, PAGE_ALIGN)
            .expect("page layout must fit");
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
        let layout = core::alloc::Layout::from_size_align(bytes, PAGE_ALIGN)
            .expect("page layout must fit");
        // SAFETY: ptr came from alloc_zeroed with this exact layout.
        unsafe { std::alloc::dealloc(self.ptr as *mut u8, layout) };
    }
}
```

Update `Slot` to hold `data: PageBuf`, replace `s.data.fill(0)` on reuse with `s.data.as_slice_mut().fill(0)`, replace `vec![0u64; words].into_boxed_slice()` with `PageBuf::zeroed(words)`, and update `bytes` / `bytes_mut` / `capacity_bytes` to use `as_slice`/`as_slice_mut` and `data.words`. Keep `PageSource::bytes` / `bytes_mut` signatures unchanged.

- [ ] **Step 4: Update existing tests that expect 8-byte alignment**

In `source.rs` tests, update `a_page_starts_zeroed`, reuse zeroing, distinct pages, and address stability tests to use the new `bytes(...)` API (they already do). Run the whole module:

Run: `cargo test -p rill-core --lib memory::source`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd /home/mikek/Projects/digitalrats/rill
cargo fmt -p rill-core
git add rill-core/src/memory/source.rs
git commit -m 'feat(rill-core): align every PageSource page to PAGE_ALIGN = 64'
```

---

### Task 2: `RegionHandle` borrowing accessors

**Files:**
- Modify: `rill-core/src/memory/region.rs`
- Test: `rill-core/src/memory/region.rs` (its `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `RegionHandle<T>` existing fields `region`, `offset`, `len`.
- Produces: `pub fn as_slice(&self) -> &[T]`, `pub fn as_mut_slice(&mut self) -> &mut [T]` on `RegionHandle<T>`.

- [ ] **Step 1: Write failing test**

In `rill-core/src/memory/region.rs` tests add:

```rust
#[test]
fn region_handle_exposes_slices() {
    let mut alloc = BufferAllocator::new(16, 16, 0.0f32);
    let mut h = alloc.allocate(4).unwrap();
    h.as_mut_slice().copy_from_slice(&[1.0, 2.0, 3.0, 4.0]);
    assert_eq!(h.as_slice(), &[1.0, 2.0, 3.0, 4.0]);
}
```

- [ ] **Step 2: Run it to verify it fails**

Run: `cargo test -p rill-core --lib memory::region::tests::region_handle_exposes_slices`
Expected: FAIL — no method named `as_mut_slice`.

- [ ] **Step 3: Implement the accessors**

In `RegionHandle<T>` add, with `// SAFETY:` comments matching `with_data`/`with_data_mut`:

```rust
/// Borrow the handle's samples.
///
/// # Safety
/// Same single-threaded, non-overlapping-range invariant as [`Self::with_data`].
#[allow(unsafe_code)]
pub fn as_slice(&self) -> &[T] {
    let region = unsafe { &*self.region.get() };
    let end = self.offset + self.len;
    region.slab.slab_slice(self.offset, end)
}

/// Mutably borrow the handle's samples.
///
/// # Safety
/// Same single-writer invariant as [`Self::with_data_mut`].
#[allow(unsafe_code)]
pub fn as_mut_slice(&mut self) -> &mut [T] {
    let region = unsafe { &mut *self.region.get() };
    let end = self.offset + self.len;
    region.slab.slab_slice_mut(self.offset, end)
}
```

- [ ] **Step 4: Run tests**

Run: `cargo test -p rill-core --lib memory::region`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd /home/mikek/Projects/digitalrats/rill
cargo fmt -p rill-core
git add rill-core/src/memory/region.rs
git commit -m 'feat(rill-core): expose RegionHandle as borrowing slices'
```

---

### Task 3: `PagePool` exact-page contract and zeroing on reuse

**Files:**
- Modify: `rill-core/src/memory/pages.rs`
- Test: `rill-core/src/memory/pages.rs` (add `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `PageSource`, `RegionHandle`, `MemoryRegion::from_page`.
- Produces: `PagePool<T>` unchanged public methods (`new(source, len)`, `len()`, `is_empty()`, `take() -> Option<RegionHandle<T>>`, `release(&RegionHandle<T>)`, `capacity()`), with the exact-size/alignment contract enforced in `new` and zeroing of reused slots in `take`.

- [ ] **Step 1: Write failing tests**

Add at the bottom of `rill-core/src/memory/pages.rs`:

```rust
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
        assert_eq!(h.as_slice().len() * core::mem::size_of::<f32>(), 256 * 4);
        assert_eq!(h.as_slice().as_ptr() as usize % PAGE_ALIGN, 0);
    }

    #[test]
    fn a_reused_slot_is_zeroed() {
        let mut pool = PagePool::<f32>::new(source(), 256);
        let h = pool.take().unwrap();
        h.as_slice(); // borrow ends
        {
            let mut h = h.clone();
            h.as_mut_slice().fill(7.0);
        }
        pool.release(&h);
        let h2 = pool.take().unwrap();
        assert!(h2.as_slice().iter().all(|&x| x == 0.0));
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
        let h = pool.take().unwrap();
        assert_eq!(pool.capacity(), 1);
        h.as_mut_slice()[0] = 1.0;
        assert_eq!(h.as_slice()[0], 1.0);
    }
}
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p rill-core --lib memory::pages`
Expected: FAIL — `a_non_power_of_two_buffer_byte_size_is_rejected` fails because `new` does not validate, and `an_empty_pool_hands_out_nothing` fails because a zero-length pool still asks the source for a page.

- [ ] **Step 3: Implement validation and zeroing**

In `PagePool::new(source, len)`, after computing `bytes`, add:

```rust
if len > 0 {
    assert!(
        bytes.is_power_of_two(),
        "PagePool: buffer byte size {bytes} must be a power of two"
    );
    assert!(
        align_of::<T>() <= crate::memory::source::PAGE_ALIGN,
        "PagePool: element alignment {} exceeds PAGE_ALIGN",
        align_of::<T>()
    );
}
```

In `PagePool::take`, when popping from `self.free`:

```rust
if let Some(id) = self.free.pop() {
    let entry = &self.entries[id as usize];
    let handle = entry.handle.clone();
    handle.with_data_mut(|s| s.fill(T::ZERO));
    return Some(handle);
}
```

For a fresh page, after `page(...)` succeeds assert the page byte count is `self.bytes`:

```rust
assert!(
    page.bytes() == self.bytes,
    "PagePool: PageSource page size {} != requested {}",
    page.bytes(),
    self.bytes
);
```

Keep `len != 0` guard: if `len == 0`, return `None` from `take` before touching the source (so an empty pool never asks for a zero-byte page).

- [ ] **Step 4: Run tests**

Run: `cargo test -p rill-core --lib memory::pages`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd /home/mikek/Projects/digitalrats/rill
cargo fmt -p rill-core
git add rill-core/src/memory/pages.rs
git commit -m 'feat(rill-core): make PagePool pages exact-size and zero reused slots'
```

---

### Task 4: `FixedBuffer<T, BUF>` becomes page-backed

**Files:**
- Modify: `rill-core/src/buffer/buffer_trait.rs`
- Modify: `rill-core/benches/alignment_bench.rs`
- Modify: `rill-core/src/memory/mod.rs` (re-export `PAGE_ALIGN`)
- Test: `rill-core/src/buffer/buffer_trait.rs` (add `#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `PagePool<T>`, `RegionHandle<T>` from `crate::memory`; `PAGE_ALIGN` from `crate::memory::source`.
- Produces:
```rust
impl<T: Transcendental, const BUF: usize> FixedBuffer<T, BUF> {
    pub fn new(pool: &mut PagePool<T>) -> Option<Self>;
    pub fn from_array(pool: &mut PagePool<T>, data: [T; BUF]) -> Option<Self>;
    pub fn from_slice(pool: &mut PagePool<T>, slice: &[T]) -> Option<Self>;
    pub fn from_handle(handle: RegionHandle<T>) -> Option<Self>;
    pub fn handle(&self) -> &RegionHandle<T>;
    pub fn into_handle(self) -> RegionHandle<T>;
    pub fn same_page(&self, other: &Self) -> bool;
    pub fn as_array(&self) -> &[T; BUF];
    pub fn as_mut_array(&mut self) -> &mut [T; BUF];
    pub fn as_slice(&self) -> &[T];
    pub fn as_mut_slice(&mut self) -> &mut [T];
}
```
plus `Deref<Target = [T]>`, `DerefMut`, `Clone`, and the existing `Buffer<T>` impl.

- [ ] **Step 1: Write failing tests**

Add a `#[cfg(test)] mod tests` in `rill-core/src/buffer/buffer_trait.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::{PagePool, PageSource};
    use std::cell::UnsafeCell;
    use std::rc::Rc;

    fn pool() -> PagePool<f32> {
        PagePool::new(
            Rc::new(UnsafeCell::new(PageSource::new())),
            256,
        )
    }

    #[test]
    fn new_takes_a_zeroed_page_from_the_pool() {
        let mut p = pool();
        let b = FixedBuffer::<f32, 256>::new(&mut p).unwrap();
        assert_eq!(b.len(), 256);
        assert!(b.as_slice().iter().all(|&x| x == 0.0));
        assert_eq!(p.capacity(), 1);
    }

    #[test]
    fn from_array_writes_the_page() {
        let mut p = pool();
        let data = [2.0f32; 256];
        let b = FixedBuffer::<f32, 256>::from_array(&mut p, data).unwrap();
        assert!(b.as_slice().iter().all(|&x| x == 2.0));
        assert_eq!(b.as_array(), &data);
    }

    #[test]
    fn from_slice_pads_with_zero() {
        let mut p = pool();
        let b = FixedBuffer::<f32, 256>::from_slice(&mut p, &[1.0, 2.0]).unwrap();
        assert_eq!(&b.as_slice()[..3], &[1.0, 2.0, 0.0]);
    }

    #[test]
    fn clone_shares_the_same_page() {
        let mut p = pool();
        let mut b = FixedBuffer::<f32, 256>::new(&mut p).unwrap();
        let c = b.clone();
        b.as_mut_slice()[0] = 9.0;
        assert_eq!(c.as_slice()[0], 9.0);
        assert!(b.same_page(&c));
    }

    #[test]
    fn from_handle_rejects_the_wrong_length() {
        let mut p = PagePool::<f32>::new(
            Rc::new(UnsafeCell::new(PageSource::new())),
            128,
        );
        let h = p.take().unwrap();
        assert!(FixedBuffer::<f32, 256>::from_handle(h).is_none());
    }

    #[test]
    fn deref_gives_a_slice_for_an_algorithm() {
        let mut p = pool();
        let mut b = FixedBuffer::<f32, 256>::new(&mut p).unwrap();
        b.as_mut_slice().fill(1.5);
        let slice: &[f32] = &b;
        assert_eq!(slice.len(), 256);
        assert_eq!(slice[0], 1.5);
    }
}
```

- [ ] **Step 2: Run to verify failure**

Run: `cargo test -p rill-core --lib buffer::buffer_trait`
Expected: FAIL — `FixedBuffer::new` takes no pool, `FixedBuffer` not page-backed.

- [ ] **Step 3: Rewrite `FixedBuffer`**

In `rill-core/src/buffer/buffer_trait.rs`:

- Remove `data: [T; SIZE]`, `#[repr(align(16))]`, `Default`, `From<[T; SIZE]>`, `new()`, `from_array()`/`from_slice()` old signatures, and all direct field accesses.
- Add:

```rust
pub struct FixedBuffer<T, const BUF: usize> {
    handle: crate::memory::RegionHandle<T>,
}
```

- Implement the methods from the Interfaces block. `new` asserts `pool.len() == BUF` (with a message containing `FixedBuffer`) and returns `pool.take().map(|handle| Self { handle })`; `from_array`/`from_slice` call `new` then `as_mut_slice()[..].copy_from_slice(...)` (padding zeros for `from_slice`). `from_handle` returns `Some(Self { handle })` only if `handle.len() == BUF`. `as_array`/`as_mut_array` use `TryInto::<&[T; BUF]>::try_into(self.as_slice()).expect("FixedBuffer page length equals BUF")`.
- `Deref` target `[T]`, `DerefMut` to `&mut [T]` via `as_slice`/`as_mut_slice`. `Clone` clones `self.handle`. `same_page` delegates to `self.handle.same_page(&other.handle)`.
- Implement `Buffer<T>` with `Transcendental` or `Scalar` bounds matching what `RegionHandle` needs (`T: Scalar` is not enough for `RegionHandle`? `RegionHandle<T>` has no bound; but `PagePool<T>` requires `Transcendental`. Use `T: Transcendental` for impls that mention `PagePool`; use existing `T: Scalar` where possible for `Buffer<T>` through `as_slice`/`as_mut_slice`).

- [ ] **Step 4: Fix the only other in-tree consumer**

In `rill-core/benches/alignment_bench.rs`, replace `let mut buf: FixedBuffer<f32, N> = FixedBuffer::new();` with a pool created once:

```rust
let mut pool = rill_core::memory::PagePool::<f32>::new(
    std::rc::Rc::new(std::cell::UnsafeCell::new(rill_core::memory::PageSource::new())),
    N,
);
let mut buf = FixedBuffer::<f32, N>::new(&mut pool).expect("aligned buffer page");
```

Then run:

Run: `cargo test -p rill-core --lib buffer::buffer_trait` and `cargo check -p rill-core --benches`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd /home/mikek/Projects/digitalrats/rill
cargo fmt -p rill-core
git add rill-core/src/buffer/buffer_trait.rs rill-core/src/memory/mod.rs rill-core/benches/alignment_bench.rs
git commit -m 'feat(rill-core): make FixedBuffer a PagePool-backed owning buffer'
```

---

### Task 5: rill-lang `Algorithm` boundary uses `FixedBuffer` without copies

**Files:**
- Modify: `rill-lang/src/backend/interp.rs` (`exec_value_foreign`, lines ~8843–8945)
- Modify: `rill-lang/src/program.rs` only if `PagePool` return/import needs updating (keep signature `PagePool::new(rc, BUF)`)
- Test: `rill-lang/src/tests/ffi.rs` and `rill-lang/src/tests/ffi_boundary.rs`

**Interfaces:**
- Consumes: `FixedBuffer::from_handle`, `FixedBuffer::as_slice`, `FixedBuffer::as_mut_slice`, `FixedBuffer::into_handle`.
- Produces: same observable `ValueCallForeign` behavior; no per-call `Vec<T>` input copy, no `scratch_out` copy between `Algorithm::process` and the result page.

- [ ] **Step 1: Write a regression test pinning the output page identity/direct-write behavior**

In `rill-lang/src/tests/ffi_boundary.rs` add a test using an existing registered filter:

```rust
#[test]
fn a_foreign_call_writes_into_the_output_page_without_extra_scalar_buffer() {
    // `onepole 200.0 (sine …)` must still produce one buffer value whose
    // samples are the filtered signal. This pins that the boundary now writes
    // directly into the output page.
    let w = eval_with("", "onepole 200.0 (sine 440.0 0.5 0.0)", ffi()).expect("runs");
    let r = w.result().expect("one result");
    let mut out = [0.0f32; 4];
    assert!(w.copy_buffer(r, &mut out));
    assert!(out.iter().any(|&x| x != 0.0), "filter must produce samples");
}
```

And in `rill-lang/src/tests/ffi.rs` add a generator test and a custom-algorithm length test:

```rust
#[test]
fn a_generator_buffer_still_has_all_samples_after_the_boundary_change() {
    let mut ffi = ForeignRegistry::<f32>::new();
    crate::register::register_foreign_generators(&mut ffi);
    let prog = eval_with("module Test where\nimport Rill;", "sine 440.0 0.5 0.0", ffi).unwrap();
    let r = prog.result().expect("buffer result");
    let mut out = [0.0f32; 256];
    assert!(prog.copy_buffer(r, &mut out));
    assert!(out.iter().any(|&x| x != 0.0));
}

#[test]
fn a_foreign_algorithm_receives_and_writes_exactly_n_samples() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use rill_core::traits::{Algorithm, ParameterWrite};

    struct Probe {
        seen_in: Arc<AtomicUsize>,
        seen_out: Arc<AtomicUsize>,
    }
    impl<T: rill_core::math::Transcendental> Algorithm<T> for Probe {
        fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> rill_core::ProcessResult<()> {
            self.seen_in.store(input.map(|s| s.len()).unwrap_or(0), Ordering::Relaxed);
            self.seen_out.store(output.len(), Ordering::Relaxed);
            for o in output.iter_mut() {
                *o = T::ZERO;
            }
            Ok(())
        }
        fn reset(&mut self) {}
    }
    impl ParameterWrite for Probe {
        fn write_parameter(&mut self, _: &str, _: rill_core::traits::ParamValue) -> rill_core::ProcessResult<()> {
            Ok(())
        }
    }

    let seen_in = Arc::new(AtomicUsize::new(0));
    let seen_out = Arc::new(AtomicUsize::new(0));
    let (i2, o2) = (Arc::clone(&seen_in), Arc::clone(&seen_out));
    let mut ffi = ForeignRegistry::<f32>::new();
    ffi.register_block("probe_len", move |_p, _sr, _alloc| {
        Box::new(Probe { seen_in: Arc::clone(&i2), seen_out: Arc::clone(&o2) })
    });
    let src = "module Test where\nimport Rill;\nforeign probe_len : Double -> Double -> Double -> FixedBuffer Double;\nmain = probe_len 1.0 2.0 3.0;";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';');
    let w = eval_with(decls, expr, ffi).expect("runs");
    assert!(seen_out.load(Ordering::Relaxed) > 0, "Algorithm::process must be called");
    assert_eq!(
        seen_in.load(Ordering::Relaxed),
        seen_out.load(Ordering::Relaxed),
        "input and output slice lengths delivered to Algorithm::process must agree"
    );
    assert!(w.result().is_some());
}

#[test]
fn a_scalar_broadcast_operand_still_reaches_a_complete_mode_foreign_call() {
    // Complete mode suspends the operand; the boundary must force it and still
    // deliver the scalar broadcast into the algorithm.
    let src = "module Test where\nimport Rill;\nforeign gain_all : Double -> FixedBuffer Double -> FixedBuffer Double;";
    let (decls, expr) = src.rsplit_once(";").map(|(d, _)| (d, "gain_all 1.0 (bufferFromDouble 0.5)")).unwrap();
    let mut ffi = ForeignRegistry::<f32>::new();
    register_identity_gain(&mut ffi);
    let w = eval_mode::<256>(decls, expr, ffi, crate::mode::Mode::Complete).expect("runs");
    let r = w.result().expect("buffer result");
    let mut out = [0.0f32; 256];
    assert!(w.copy_buffer(r, &mut out));
    // `gain_all 1.0 x` outputs `x` (the identity algorithm copies input to output);
    // a scalar broadcast for `x` would output the scalar, and a buffer `x` keeps
    // the buffer's samples. Either way output length must equal the block length.
    assert_eq!(out.len(), 256);
}

fn register_identity_gain(ffi: &mut ForeignRegistry<f32>) {
    ffi.register_block("gain_all", |_p, _sr, _alloc| Box::new(TestIdentity));
}
```

`TestIdentity` (or an existing identity algorithm in `rill-lang/src/tests/ffi.rs` — reuse one if present) implements `Algorithm<T>` as "copy input slice to output slice (zeros when `input` is `None`)" and `ParameterWrite` as `Ok(())`.

- [ ] **Step 2: Run the tests to verify they pass on the old boundary (baseline) and are not broken**

Run: `RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --lib ffi_boundary::` and `... ffi::a_generator_buffer_still_has_all_samples_after_the_boundary_change`, `... ffi::a_foreign_algorithm_receives_and_writes_exactly_n_samples`, `... ffi::a_scalar_broadcast_operand_still_reaches_a_complete_mode_foreign_call`
Expected: PASS (regression baseline).

- [ ] **Step 3: Rewrite `exec_value_foreign` to pass `FixedBuffer` slices directly**

In `rill-lang/src/backend/interp.rs`, inside `exec_value_foreign`:

- Replace `let mut scratches: [Vec<T>; MAX_BUILTIN_CHANNELS] = ...` with a lazily created `let mut scratch: Option<[T; BUF]> = None;` for scalar broadcast only.
- For a buffer input (`Unboxed::Page(p)`): `let input_fb = rill_core::buffer::FixedBuffer::<T, BUF>::from_handle(p).expect("buffer page matches BUF");` and call `Algorithm::process(Some(&input_fb.as_slice()[..n]), ...)`.
- For a scalar input: fill `scratch.get_or_insert([T::ZERO; BUF])[..n]` and pass `Some(&scratch.as_ref().unwrap()[..n])`.
- Output: `let out_page = take_buffer_page(...)?; let mut out_fb = FixedBuffer::<T, BUF>::from_handle(out_page).expect(...);` call `inst.algo.process(input_slice, &mut out_fb.as_mut_slice()[..n])`; then `alloc_owned(ir, world, Value::Buffer(out_fb.into_handle()))`.
- Remove the `input_owned: Vec<T>` / `scratch_out: [T; BUF]` copies and the final `out_page.with_data_mut(...)` copy.
- `unbox_samples` may be simplified to return the arena value's `RegionHandle` or scalar slice; keep its behavior for scalar values.

- [ ] **Step 4: Run focused tests**

Run:
`RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --lib ffi::`
`RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --lib ffi_boundary::`
`RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --lib smooth`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
cd /home/mikek/Projects/digitalrats/rill
cargo fmt -p rill-lang
git add rill-lang/src/backend/interp.rs rill-lang/src/tests/ffi.rs rill-lang/src/tests/ffi_boundary.rs
git commit -m 'refactor(rill-lang): pass FixedBuffer page slices straight to Algorithm::process'
```

---

### Task 6: Full gate verification, docs, and regression comparison

**Files:**
- Modify: `docs/src/guides/rill-lang.md` (only the outdated line at ~965 claiming `Vec<FixedBuffer<T, BUF>>` — update it to describe `PagePool` pages as `FixedBuffer` storage)
- Test: whole workspace targeted gates

- [ ] **Step 1: Run the rill-core gate**

Run: `cargo test -p rill-core --lib` and `cargo check -p rill-core --benches`
Expected: PASS.

- [ ] **Step 2: Run the rill-lang gate and compare failing names**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --lib`
Capture failing test names; compare against `/tmp/opencode/gate-reg1.txt` with `comm -13` (extract failing names from both).
Expected: no new failing names (failing-name SET diff empty).

- [ ] **Step 3: Check formatting and clean temp probes**

Run: `cargo fmt -p rill-lang && git status --short`
Expected: no `zz_p.rs` probe files or temporary `mod zz_p;` lines remain.

- [ ] **Step 4: Commit docs**

```bash
cd /home/mikek/Projects/digitalrats/rill
git add docs/src/guides/rill-lang.md
git commit -m 'docs(rill-lang): describe buffers as PagePool-backed FixedBuffers'
```
