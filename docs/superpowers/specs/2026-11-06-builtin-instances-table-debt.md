# Built-in instances: table-at-seat as architectural debt

**Status:** decoupling AND region scoping DONE (`aff533b`, `36f59f0`). The
remaining work is only the per-THREAD region (OD-71/OD-68): the table is now
scoped to an `ST` region, which is the shape a thread's region needs.
**No measured behavioural defect was ever found.**

This note exists because an earlier version of `DOCS-GAPS.md` called
"built-in instances are created BEFORE the program runs" the *root defect* of
the execution model. That claim was tested and **withdrawn**. The structure is
still debt worth paying down, but it must not be described as fixing a wrong
answer, because no wrong answer was found.

## The measurement that withdrew the claim

A built-in is a stateful algorithm (`phase`, `y1`, a delay line). If instances
were created before the program ran, one of three things would be observable.
Each was measured with a counter-instrumented factory and a
`--nocapture` run.

| what would be observable | how it was tested | measured |
|---|---|---|
| a built-in is CONSTRUCTED for code that never executes | counted factory behind an uncalled lambda, an unreferenced definition, and a dead `do` action | factory called **0 times** in all three; `ir.builtins` is `[]` |
| TWO evaluations of one call site share one stateful instance | `f x - f x` with `f = onepole 200.0` and `f = delay …`, including through a HOF | `max\|diff\| = 0` everywhere — referential transparency holds |
| two call sites with different parameters collapse into one instance | `lowpass 200.0 … - lowpass 8000.0 …` | equals `a - b` exactly; `ir.builtins` = `["square","delay","delay"]` |

**Why it is unobservable.** Lowering already DISCARDS an unreachable call site,
so `Ir::builtins` contains only sites the program can materialise. A program
with no reachable built-in has `ir.builtins == []` and `seat` builds nothing.
The remaining difference — *when* a reachable instance is constructed — has no
user-visible consequence: the seat builds fresh instances, so repeated runs are
independent, which is exactly what referential transparency requires.

## What is still true

The structure is a table plus an index:

| element | what it assumes |
|---|---|
| `Ir::builtins: Vec<BuiltinInstance>` | an instance table computed at compile time |
| `BuiltinInstance.params: Vec<f64>` | the structural configuration is known before the run (today: only `eq_parametric`) |
| `BuiltinInstance.name` / `.kind` | an instance is a table row, not a value |
| `BuiltinInstance.param_bindings` | an argument↔slot pairing baked into the row |
| `WorldState::builtins: Vec<BuiltinInst<T>>` | the same table, materialised at seat |
| `build_builtin` called from `seat` | construction happens before execution |
| `ValueCallForeign { instance: usize }` | dispatch by TABLE INDEX, not by a value |

The index is what blocks future work: **a per-thread region (OD-71's actor
wiring, OD-68's dictionary channel) has nowhere to put a stateful algorithm's
state** while that state lives in one world-level `Vec`. A
`Value::Builtin { instance }` handle over a growing world table — the shape the
other growable tables already use (`regions`, `st_cells`, `frag_cells`) — would
let an algorithm live in its thread's arena.

Anyone claiming a behavioural defect here owes a failing program; the three
probes above are the standard to beat.

## What was already done, and was a real fix

1. **Positional parameters became NAMES** (`8f6070a`, `1951093`, tracked as
   OD-80). `set_param(index)` forced every factory to keep its own index→setter
   agreement, and that agreement silently drifted three times: `biquad` read its
   cutoff as a filter type (measured silence and `NaN`), `noise` had to be
   renumbered when its colour became a name, and `onepole` declared a phantom
   `q` (OD-79: `q = 0.1` and `q = 20` gave bit-identical output). `BlockBuiltin`
   is deleted; a built-in is `Algorithm<T> + ParameterWrite`, and
   `push_builtin_params` maps an argument position through `foreign_param_names`
   to `write_parameter(name, value)`.

2. **Variant vs parameter** — a filter type, a waveform and a noise colour are
   the built-in's IDENTITY, expressed as names (`lowpass`/`highpass`/`bandpass`/
   `notch`/`peak`/`lowshelf`/`highshelf`, `noise_pink`/`noise_brown`), not as a
   leading numeric argument.

3. **One real constructor/setter divergence** was fixed in `rill-core-dsp`:
   `BasicOscillator::set_amplitude` clamped to `[0, 1]` while its constructor did
   not, so `square 0.0 (-1.0) 0.0` — a phase-inverted wave, and a legal program —
   produced `[0,0,0,0]` through the setter and `[-1,-1,-1,-1]` through the
   constructor.

## The one structural survivor: `eq_parametric`

`EqState::new(EqConfig, sr)` sizes `coeffs`/`x1`/`x2`/`y1`/`y2` from the band
count, and the type has NO setter that changes the band list — so the config
cannot be applied after construction, and `BuiltinInstance.params` legitimately
carries it. `delay` was suspected of the same (`with_params` sets the line
length) but is NOT: `set_delay_time` recomputes `delay_samples` on the existing
line.

Measured: of the factories that register a built-in, only `eq_parametric` reads
its `p` slice; every other one ignores it and is configured entirely through
named writes. (Counted over the registration NAMES: 15 come from
`for (name, variant)` loops and 10 from literal `register_block("…")` calls.)

## Measured, not fixed: six declarations have no factory

The catalog declares 31 `foreign` names; the registry can produce 25. These six
have no factory and therefore no registerable implementation:

`spectralgate`, `spectraldelay`, `convolver`, `lofi`, `ay38910`, `sampler`.

A program that **reaches** one fails at SEAT with
`foreign built-in '<name>' is not registered` — a LOUD failure, not a wrong
answer — but the declaration claims the built-in exists, so catalog and registry
disagree. A program that never reaches the name compiles and runs (measured:
`f = \x -> spectralgate 1.0 2.0 x; main = 1.0` runs). **Owner: the FFI catalog.
Not touched because each needs a real implementation, not a wiring fix.**

## Region isolation: measured, and what is still missing

**Measured 2026-11-06 — the type system DOES isolate a region.** Five probes:

| program | result |
|---|---|
| `runST (\s -> do { r <- newSTRef 1.0; r })` — an `STRef` escaping | **rejected**: `cannot unify STRef with ST` |
| `runST (\s -> s)` — the region token escaping | **rejected**: `ST region result escapes the phantom type s` |
| two sibling regions in one expression | runs |
| a region nested in a region, depth 4 | runs |
| A writes 42 into its cell, B allocates its own | independent |

So the phantom `s` does its job: nothing outside a region can name state inside
it. **Isolation is not a gap.**

**What IS missing is CONCURRENT existence, not isolation.** The storage is
world-level:

```rust
WorldState {
    regions:  Vec<RegionState>,      // a LIFO stack
    st_cells: Vec<Option<StCell>>,   // ONE global table, truncated per region
    builtins: Vec<Option<…>>,        // likewise
}
```

Two consequences:

1. **Region ids come from `regions.len()`.** Two regions live at the same time
   in different threads would collide. Today they cannot: sibling regions are
   SEQUENTIAL (the first exits before the second starts), and the type system
   forbids carrying one region's token into another (measured: a program that
   tries it is rejected).
2. **Release is a truncation to a base mark.** `regions.pop()` takes the
   innermost region, so release is LIFO. Two live regions could not be released
   independently.

This is a PREREQUISITE for OD-71 (actors) and OD-68 (dictionary channel), and it
is **not an open behavioural defect**: the language has no concurrency
primitives at all (measured: no `forkIO`, no `spawn`, no `par` in the catalog —
`par` appears only in a comment about deleted Faust combinators). A single-threaded
program cannot observe the difference.

## Per-region ownership (done, `b7b5bb2`)

The last piece was release by ORDER. `RegionState` carried `cell_base` and
`builtin_base` — table lengths captured on entry — and exit truncated the shared
tables back to them. Two things follow from that shape, and both block a region
per thread:

1. **Release is LIFO.** Only the innermost region can close first; two live
   regions could not be released independently.
2. **The region id is `regions.len()`.** After a pop the next region gets the
   same id, so a stale token could alias a new region.

Now a region records the ids it created (`cells`, `builtins`) and release visits
exactly those ids. Ids come from a monotonic `next_region`, so a released id is
never handed out again. `WorldState::region_mut(id)` looks a region up by id, not
by stack depth, so "the region holding this token" is answerable without assuming
LIFO.

Measured: two sequential sibling regions leave `(next_region, open_regions) =
(2, 0)` — two DISTINCT ids, nothing left open. With the old `regions.len()` id the
same program reports `(0, 0)`, i.e. both regions used id 0. That is the failing
case `tests/region_owns_its_state.rs::ids_advance_monotonically` pins.
