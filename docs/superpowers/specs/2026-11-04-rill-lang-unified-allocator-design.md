# rill: one allocator for values and buffers (design)

> **Status:** Design proposed; NOT implemented.
> **Date:** 2026-11-04
> **Measured on:** `ec2b5c1`.
> **Trigger:** the question "why do the arena and the buffer allocator not use
> the same allocator?" — they stand on the same primitive but allocate
> independently.

---

## 0. What is measured today

One primitive, two allocators that never meet:

```
ChunkedVec<T>                                  ← the SHARED primitive
 ├── Arena::slots:    ChunkedVec<Slot<V>>       ← value slots
 ├── Arena::pool:     BufferPool (Vec<ArenaRef>)
 └── MemoryRegion::slab: ChunkedVec<T>          ← sample buffers
```

| | `Arena` (values) | `MemoryRegion` (buffers) |
|---|---|---|
| Backing | `ChunkedVec<Slot<V>>` | `ChunkedVec<T>` |
| Reuse | free list (RC) | **none** — `next` only grows |
| Pooled payloads | `BufferPool` (`take_buf`/`put_buf`) | — |
| `reset` per tick | not needed (RC) | **absent** |
| Created at | `program.rs:529 Arena::with_capacity` | `program.rs:703,723 BufferAllocator::new` |

Both are created in `WorldState::seat`, **independently**, from the system
allocator: one `malloc` per chunk (slots) plus one per pooled buffer class.

### The measured RT hazard (fixed)

`ProgramRunner::run` used to call `world.seat(ir)` itself, so **every run**
re-seated the world — a malloc/free burst per call. That is fixed in `ec2b5c1`:
seating moved to `ProgramRunner::new`, so a caller that runs many times pays for
the memory once. Measured: two consecutive `run()` calls both work and produce
cumulative stdout (`["a"]`, then `["a","a"]`), with a single seat.

What remains is the question this document is about.

---

## 1. The model being proposed

One allocator per world, carved twice:

```
seat(ir)
 └── MemoryRegion<T>  (one chunked slab, program lifetime)
      ├── Arena slots        ← carved from the same slab
      └── Buffer samples     ← carved from the same slab
```

with ONE `reset()` per tick returning both to a clean high-water mark.

The precedent for the reset half already exists and works: `BufferPool` is a
`take`/`put` free list, and `Arena` is a free list over slots. Neither ever
calls the system allocator after `seat`. `MemoryRegion` is the odd one out — it
has `allocate` but no way to give memory back.

---

## 2. Why this is not a small change

`Arena` indexes slots by `ArenaRef = u32`, stable across reuse, and `drop_ref`
walks children by that index. `MemoryRegion::allocate` returns a
`RegionHandle` (offset + length). Bridging them forces one of two shapes:

| Shape | What it means | Cost |
|---|---|---|
| **A. Slots carved from the region** | `Arena` asks the region for `Slot<V>`-sized blocks | `Arena`'s index must become an offset; every `slot_ref_in`/`slot_mut_in` (`arena.rs:295,307`) changes |
| **B. Shared page source, separate index spaces** | both keep their own `ChunkedVec`, but the pages come from one owner | the region owns pages; `ChunkedVec` gains a "borrowed page" mode |

**B is smaller**: the index math stays, only page acquisition moves. It also
keeps `Arena`'s Miri-checked invariants untouched.

---

## 3. The `reset` half, which is independent

`MemoryRegion` needs a way to rewind `next` without freeing:

```rust
/// Rewind the carve cursor. Handles minted before the reset become invalid;
/// the caller (a tick boundary) guarantees none are live.
pub fn reset(&mut self) { self.next = 0; }
```

This is what makes the region reusable per tick, and it is what
`BufferAllocator` lacks today. It does NOT depend on §2 and should land first.

---

## 4. Goals and non-goals

**Goals**
- One system-allocator surface per world (one `seat`, one page source).
- A tick boundary that rewinds buffers without `malloc`.
- `Arena` and the buffer region share the high-water mark.

**Non-goals**
- No garbage collector. Slots are RC + free list; buffers are a reset cursor.
  Nothing in rill needs tracing collection.
- No parallelism. `Rc`/`UnsafeCell` stay; a multi-threaded backend is a separate
  design.
- No change to `Buffer`'s representation (`usize` index into the world's table).

**Anti-goals** (what would make this a failure even if it works)
- Any `malloc` reachable from a tick.
- Two independent reset cursors that can disagree about when memory is free.
- A slot whose `ArenaRef` changes meaning after a `reset` while still live.

---

## 5. Order of work, each gate-checked

| Step | Work | Gate |
|---|---|---|
| **0** | Seat once in the constructor | **done** (`ec2b5c1`) |
| **1** | `MemoryRegion::reset` + `BufferAllocator::reset` | no new failures |
| **2** | A tick entry that rewinds both (`run` becomes `run` + `tick`) | no new failures |
| **3** | Shape B: one page source for `Arena` and the buffer region | no new failures; IR unchanged |
| **4** | Pin: a tick performs no system allocation (count allocator calls) | new test |

Step 1 and 2 are cheap and independent; step 3 is the invasive one.

---

## 6. Acceptance, measured not asserted

1. `grep` shows `seat` is called from the constructor only, never from `run`.
2. A second `run`/`tick` on the same runner allocates nothing: the arena's
   `live` count returns to its pre-tick value and `MemoryRegion::used() == 0`.
3. `MemoryRegion::reset` makes `allocate` succeed again for the same total size.
4. The gate's failing-NAME set is unchanged (26), run with
   `RUST_MIN_STACK=33554432`.
5. clippy 0.

---

## 7. What this buys, stated plainly

| | Now | After |
|---|---|---|
| System allocs per world | two independent fronts (arena + buffers) | one |
| System allocs per tick | zero for values, **undefined** for buffers | zero |
| Buffer reuse | none (`next` grows) | reset cursor |
| Value reuse | free list | free list (unchanged) |

The measured reason to do it: **the buffer side has no reuse at all**, so a
program that carves buffers per tick would exhaust the region and never reclaim
it. The value side already proves the pattern works.
