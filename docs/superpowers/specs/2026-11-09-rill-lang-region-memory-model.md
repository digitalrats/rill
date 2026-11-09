# Region memory model: what `ST` and `IO` actually own

> Measured on the tree at `1595ed8` (gate `1497 passed / 34 failed`, where the
> 34 are 17 pre-existing plus 17 deliberate acceptance criteria).
> This document records HOW memory is managed today. It does not propose a
> change; it exists so the four region paths can be discussed against the real
> model instead of an assumed one.

## The three levels

```
WorldState                       ← one world, ONE arena, for the whole run
  arena:      Arena<Value>         refcounted value slots
  page_pool:  PagePool             signal buffers
  st_cells:   Vec<Option<StCell>>  the mutable state behind region handles
  streams:    Vec<StreamHandle>    stdout/stderr/stdin + program-owned streams
  builtins:   Vec<Option<BuiltinInst>>
  regions:    Vec<RegionState>     ← a STACK of open regions
```

There is **one arena per world**. A region does **not** own an arena, a page
pool, or any other allocator. This is the first thing to be clear about,
because "region" sounds like an allocation scope and is not one.

## `RegionState` is a set of OWNERSHIPS, not a store

```rust
pub(crate) struct RegionState {
    /// Ids of the `STRef`/`STArray` cells this region allocated.
    cells: Vec<u32>,
    /// Stream-table slots this region created.
    streams: Vec<u32>,
    /// Elements this region pushed back onto a stream it does NOT own.
    pushed_back: Vec<(u32, ArenaRef)>,
    /// Ids of the built-in instances this region created.
    builtins: Vec<u32>,
}
```

`finish_region` releases exactly these four lists (`program.rs:830`,
`interp.rs:7622`). It does **not** free arena slots by region — arena slots are
freed by `drop_ref` (refcount), wherever that happens. So:

- a region is a **deferred `drop_ref` list plus a cell/stream/instance
  reclamation list**;
- the arena's lifetime is the world's, not the region's;
- a value that escapes a region keeps its arena slot alive through its own
  claim, which is why `copy_owned` must run BEFORE `finish_region`
  (`exec_runst`, `run_main_io` and `exec_atomically` all do this; a copy after
  the close would read a slot returned to the freelist, because
  `Arena::drop_ref` does not clear the slot).

## The phantom `s` lives only in the TYPES

`ST s a` carries a region phantom `s`. In the runtime there is no `s` at all:

| where | what `s` does |
|---|---|
| `type_expr_to_vty` (`infer.rs:7685`) | resolves `s` through `ctx.locals` as a `TyConVar` — the enclosing region's token, not a global type |
| `runST`'s rank-2 application (`infer.rs:8805`, `8823`) | rejects a payload that mentions `s`: `ST region result escapes the phantom type s` |
| `runst_payload_tys` (`infer.rs:77`) | records the erased payload type for lowering, which has no substitution of its own |

So `s` is a **static** guarantee that a value cannot outlive its region. The
runtime guarantee is independent: if a value does escape, it holds a claim and
the slot stays valid (or, if the claim is wrong, it dangles — the phantom is
what prevents the wrong claim from being written).

## `ST` versus `IO`: identical mechanism, one difference

| | `ST s a` | `IO a` |
|---|---|---|
| declaration | `data ST s a = { unST: STState -> Pair STState a }` | `data IO a = { unIO: World -> Pair World a }` |
| runtime token | `Value::Opaque(region_id)` | `Value::Opaque(WORLD_TOKEN)` where `WORLD_TOKEN = 0` |
| phantom | `s`, quantified by `runST`, ERASED on exit | **none** — `World` is a concrete nullary type |
| escape check | yes (rank-2 + `vty_mentions_tyvar`) | **no check exists** |
| region lifetime | opened and closed around the computation | opened at the start of a run and closed at its END (forks run inside it) |
| payload | `copy_owned` (or `freeze_starray`) before close | `copy_owned` into `WorldState::io_result` before close |

The two declarations have the SAME SHAPE — one field, a function from a state
token to `Pair state a` — and the three sequential executors do the SAME
sequence of operations. This was verified by reading the four bodies:

```
exec_runst      (interp.rs:7539)
run_main_io     (interp.rs:287)
exec_atomically (interp.rs:7459)
run_forked      (interp.rs:7390)
```

All four do: open region (`next_region += 1`, `region_ids.push`,
`regions.push`) → allocate token → `apply_callable(un_*)` → `drop_ref(token)` →
`force_owned(pair)` → take `pair.second` → force it → copy/keep →
`drop_ref(pair)` → `finish_region`.

## Why `IO` currently keeps its region open for the whole run

Because `IO` has no phantom. With `ST s a` the type system guarantees nothing
from inside the region escapes, so the region can be closed the moment the
computation returns. With `IO a` there is no such guarantee: an `IO` action can
put a value wherever it likes, and the only thing keeping such a value alive is
its refcount. `run_main_io` therefore closes its region only after the whole run
(including the drained `forkIO` queue) has finished.

**This is the load-bearing difference.** It is not an accident of coding style,
and it is the reason the four paths look different even though their bodies are
nearly identical:

> `IO` is not modelled as `ST RealWorld`. It is modelled as an `ST`-shaped data
> type with the escape check switched off.

## How GHC compares (measured on 9.10.3)

```
newtype ST s a = ST (State# s        -> (# State# s, a #))
newtype IO   a = IO (State# RealWorld -> (# State# RealWorld, a #))
runST          :: (forall s. ST s a) -> a
stToIO         :: ST RealWorld a -> IO a
unsafeIOToST   :: IO a -> ST s a
```

### `IO` is a NEWTYPE, not a synonym — and that is load-bearing

Measured, because the two are easy to confuse and mean different things:

| check | result |
|---|---|
| `f :: ST RealWorld () -> IO ()` where `f = id` | **REJECTED**: `Couldn't match type: ST RealWorld ()` with `IO ()` |
| `toIO (ST f) = IO f` | **ACCEPTED** |
| `fromIO (IO f) = ST f` | **ACCEPTED** |

So `ST RealWorld a` and `IO a` are **distinct nominal types** (a synonym would
make `id` typecheck), while their **constructors are mutually coercible** (both
are one `State#`-shaped newtype). If `IO` were `type IO a = ST RealWorld a`, the
first check would pass — GHC deliberately does not allow it.

That distinction is exactly what rill lacks, and it is TWO separate gaps:

1. **No parameterised declarations**, so `newtype IO a = IO (…)` cannot even be
   parsed (see the table above).
2. **The payload form `newtype N = N T` does not parse either**, so a newtype
   cannot be declared with a CONSTRUCTOR at all — only `newtype N = T`, which
   is the parameterless, constructor-less spelling rill supports.

Measured on this tree:

| source | result |
|---|---|
| `newtype N = Double` | ACCEPTED |
| `newtype N = N P` (payload form) | `parse error: expected Eq, found Semi` |
| `newtype N a = Pair Int a` | `parse error: expected Eq, found Ident("a")` |
| `z = Hz 1.0` (constructor in an expression) | ACCEPTED |
| `f (Hz q) = q` (constructor in a pattern) | ACCEPTED |
| `z.x` where `z :: N`, `newtype N = P` | rejected — `field projection requires a record value (got Newtype("N", []))` |

Note the asymmetry that already exists: the newtype CONSTRUCTOR works in both
expression and pattern position (the pattern half was fixed recently), while the
DECLARATION cannot give it a payload. So `newtype Hz = Double; Hz 1.0` builds a
wrapper around a `Double`, but `newtype N = N P` cannot be declared.

## Conclusion for `IO`

The GHC shape — `IO` and `ST` as two mutually-coercible newtypes over one
`State#` — is not reachable in rill today, and the blocker is the **newtype
declaration**, not the interpreter:

1. `newtype N = N T` (a payload with a constructor) does not parse; only the
   constructor-less, parameterless `newtype N = T` does.
2. `newtype IO a = …` would additionally need a parameter list, which no
   declaration form has.

A synonym is NOT an acceptable substitute: `type IO a = ST World a` is exactly
what the `id` measurement above rules out, since it would make `ST RealWorld a`
and `IO a` the same type.

So the order of work is: **newtype declaration first**, then `IO`. Until then
the four region paths stay separate for a mechanical reason.

Note also that a newtype declaration is not the only gap on the path — the
constructor does not project: `z.x` where `z :: N`, `newtype N = P` is rejected
with `field projection requires a record value (got Newtype("N", []))`. GHC
rejects that too (a newtype does not get its target's fields), so this is
**correct** as measured, not a defect. But it means the `unIO`-style projection
a coerced `IO` would need must come from an ordinary record field, not from the
newtype itself.

## What this implies for unifying the paths

Two claims are worth separating, because they have different costs:

1. **The executors are near-duplicates — this is available now.**
   `exec_runst`, `run_main_io` and `exec_atomically` perform the same operation
   sequence; only the token value and the `on_result` callback differ. They can
   be collapsed into one `run_region` helper with no change to observable
   behaviour — EXCEPT for the region lifetime noted above, which `run_main_io`
   deliberately lengthens. The safe shape is therefore a helper that applies the
   action and returns the pair, with the CALLER owning region open/close:

   ```
   run_region(action, token)  →  (pair.second forced, copied)   caller closes
   ```

   `exec_runst` closes immediately after; `run_main_io` closes after the fork
   queue has drained.

2. **Modelling `IO` as GHC does would remove the lifetime difference, and
   therefore the reason for separate paths.** That is Claim 2 above — it is a
   language change (newtype payload + parameters), not an interpreter one, and
   should be planned as one.

Claim 1 is a refactor that can land on its own. Claim 2 is blocked on newtype
declarations.

## Open measurement gaps

- No test pins the `ST`-escape path the way
  `tests/io_is_a_region.rs::only_the_returned_result_crosses_the_region_boundary`
  pins the `IO` one. The `IO` rule is enforced by a test; the `ST` rule is
  enforced only by code that happens to be correct today.
- `run_forked` does not force the action's payload before `drop_ref(pair)`.
  Harmless while `forkIO :: IO () -> IO ()` guarantees the payload is `()`;
  a latent leak the moment that type widens.
- `WORLD_TOKEN = 0` and `next_region` starting at `0` make the IO token and the
  first region id the same value (OD-93).
