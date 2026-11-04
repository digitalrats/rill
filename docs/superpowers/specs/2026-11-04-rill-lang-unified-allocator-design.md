# rill: one page source, three allocation policies (design)

> **Status:** Design proposed; NOT implemented.
> **Date:** 2026-11-04
> **Measured on:** `ec2b5c1`.
> **Supersedes:** the earlier draft of this document, which proposed a single
> `reset`-per-tick allocator. That draft was built on two false premises:
> (a) that the program runs per tick, and (b) that the three allocators should
> share one lifetime policy. Both are corrected below.

---

## 0. Two levels, and what each one actually needs

The mistake to avoid is treating "semantics" and "memory source" as the same
question. They are independent:

| Level | Question | Answer |
|---|---|---|
| **Lifetime** | how long does the data live? | **three different answers, correctly** |
| **Page source** | where does the memory come from? | **one answer, today it is fragmented** |

So the goal is NOT one allocator. It is **one page source under three policies**.

---

## 1. What is measured today

Two independent `malloc` fronts:

```
1. ChunkedVec::into_boxed_slice        (chunked.rs:69, 80)
     ├── Arena::slots: ChunkedVec<Slot<V>>
     └── MemoryRegion::slab: ChunkedVec<T>

2. BufferPool::Vec::with_capacity      (pool.rs:57, 66, 72)
     └── ~one Vec PER BUFFER, tens of them
```

`BufferPool` **does not use `ChunkedVec` at all**. It allocates its own `Vec`s,
sized per class, and recycles them with `take`/`put`. That is the fragmentation:
the value side and the buffer side reach the system allocator by different paths
with different growth policies.

The three lifetimes are, correctly, different:

| Data | Lifetime | Policy | Storage today |
|---|---|---|---|
| Sample buffers (`world.buffers`) | program | carve once at seat | `BufferAllocator` over `ChunkedVec` |
| Value slots | run | RC + free list | `Arena` over `ChunkedVec` |
| Value payloads (records/sums/lists) | run | size-class free list | `BufferPool` over raw `Vec` |
| `ST` region data | block | create/destroy at `runST` | region-local |

The first, second and fourth are already coherent. **The third is the outlier.**

---

## 2. The proposal

`BufferPool` takes its pages from `ChunkedVec` instead of allocating `Vec`s:

```
ChunkedVec<payload>          ← ONE page source
 ├── Arena::slots            (policy: RC + free list)
 ├── BufferPool              (policy: size classes)
 └── MemoryRegion::slab      (policy: carve cursor)
```

Consequences, each a measured claim to verify:

| | Now | After |
|---|---|---|
| `malloc` fronts | 2 | **1** |
| Allocations per world | tens (one per pooled buffer) | one per chunk |
| Growth policy | two (chunks vs classes) | one (chunks) |
| Accounting | `Arena.capacity` + `BufferPool` implicit | one `ChunkedVec` total |

**What does NOT change:** the three lifetimes, the free-list, the size classes,
the RC semantics, `ArenaRef`'s meaning, or `Buffer`'s representation. Only the
source of pages moves.

---

## 3. Why not "one allocator with one lifetime"

Rejected on measurement, not on taste:

- **Sample buffers are static.** `alloc_buffers` documents it (`static with
  program lifetime (SP-4 Tier-1); a tick never touches the allocator`) and the
  count comes from `ir.num_buffers`. Giving them a run lifetime would force a
  re-carve that the design deliberately avoids.
- **Value slots are per-run with RC.** `drop_ref` returns a slot to the free
  list the moment its count reaches zero. A single "reset at the end" policy
  would either hold memory longer or require a tracer — a GC, which nothing here
  needs.
- **`ST` regions are per-block.** `exec_runst` already creates and discards one;
  folding it into a global pool is what the earlier draft wrongly proposed.

So: **three policies, one page source.**

---

## 4. Goals and non-goals

**Goals**
- One path to the system allocator.
- One growth policy (chunked pages).
- One accounting surface for "how much memory did this world take".

**Non-goals**
- No garbage collector. `Arena` is RC + free list; `BufferPool` is a class free
  list; a region is a cursor. None needs tracing.
- No per-tick reset. The program is one-shot (`ProgramRunner` runs `main` to
  completion); the earlier draft's `reset` machinery is not needed.
- No change to lifetimes, ownership, or the `Buffer` representation.
- No parallelism. `Rc`/`UnsafeCell` stay.

**Anti-goals** (what would make this a failure even if it works)
- A policy that can no longer return memory because the shared page source
  expects a different granularity.
- `ArenaRef` changing meaning because slots moved source.
- Any loss of the `BufferPool` size-class guarantee (a small payload must still
  get a small buffer).

---

## 5. Order of work, each gate-checked

| Step | Work | Gate |
|---|---|---|
| **0** | Seat once in the constructor | **done** (`ec2b5c1`) |
| **1** | `BufferPool` borrows pages from a `ChunkedVec` instead of `Vec::with_capacity` | no new failures |
| **2** | One accounting surface (`used`/`capacity`) shared by all three | no new failures |
| **3** | A test that counts `malloc` calls during `compile`+`seat` and asserts the count dropped | new test |

Step 1 is the whole point; steps 2–3 make it verifiable.

---

## 6. Acceptance, measured not asserted

1. `grep -c 'Vec::with_capacity' rill-core/src/memory/pool.rs` drops to 0 (pages
   come from `ChunkedVec`).
2. A counting allocator records FEWER allocations for the same program before
   and after (the test pins the direction, not a magic number).
3. Every existing memory test still passes (`arena`, `pool`, `region`, `chunked`
   unit tests).
4. The gate's failing-NAME set is unchanged (26), run with
   `RUST_MIN_STACK=33554432`.
5. clippy 0.

---

## 7. What this buys

| | Now | After |
|---|---|---|
| Places that call the system allocator | 2 | 1 |
| Growth policies to reason about | 2 | 1 |
| Accounting surfaces | 2 | 1 |
| Lifetimes | 3 (correct) | 3 (unchanged) |

The measured reason. `BufferPool::new` allocates ONE `Vec` per pooled buffer,
and the number of pooled buffers is `budget / (class_cap × 6)` summed over the
six size classes. Computed for the budgets the tests actually produce:

| budget | `Vec` allocations (one per pooled buffer) |
|---|---|
| 528 (a small program) | **9** |
| 6400 (a larger one) | **279** |

Meanwhile every other allocator already allocates one `Box<[T]>` per CHUNK.
Collapsing the 279 individual `Vec`s into chunked pages is a real reduction, and
it costs no semantic change — which is exactly why the earlier "unify the
lifetimes" reading was wrong.
