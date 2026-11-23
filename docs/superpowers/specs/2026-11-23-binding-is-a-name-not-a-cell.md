# A binding is a name, not a cell: the scope model

## Problem

`rill-lang` describes "where a value lives" in **three** ways at once, and the
three disagree:

| model | where it appears | what it says |
|---|---|---|
| numbered registers | `value_regs: Vec<Option<ArenaRef>>`, `FragmentIr::num_value_regs` | a value lives at slot `n` |
| cell indices | `FragmentIr::num_capture_cells`, `ValueReadCell { cell }` | a captured value lives at index `i` |
| frame offsets | `run_call`'s `base = value_regs_top`, 103 `[.. + base]` sites | slot `n` really means `n + base` |

Every defect found on this branch while removing `ValueMatch` traces to that
disagreement, not to any one instruction:

- `ValueProject` read only `Value::Sum`, not the `Value::Cons`/`Nil` shape that
  lists use, so projecting out of `(x : xs)` returned nothing.
- `ValueMatch` re-tested a tag its `BranchCtor` had already routed on (67 of 72).
- `out` and the join block copy a value into the register it should have been
  written to.
- `compute_stack_depths` asserts an operand stack that the interpreter does not
  have.

This spec proposes ONE model and measures that the other three are removable.

## Measurements

All on the tree at `ceb2641`. Each measurement names its own sample.

### Measurement 1: nothing is ever reassigned

**Sample: 7 programs** (ST, 3-arm `case`, record pattern, `fold`/`map`,
recursive `len`, a closure, an `if`). 225 fragments, 1343 instructions.

| quantity | value |
|---|---|
| registers written | 1178 |
| written EXACTLY ONCE | **1167** |
| reassigned | **11** |
| reassignments that are not `ValueMove` | **0** |

All 11 are `ValueMove ×2` or `×3` into one register — the arms of a `case`
writing a shared `out`. They are an artifact of the join, not language
semantics: remove `out` and the count is **zero**.

### Measurement 2: the language has no mutation outside `ST`

**Same sample.**

| operation | count |
|---|---|
| `ValueUpdateField` (record mutation) | **0** |
| `ValueDrop` | **0** |
| `ValueWriteCell` | 9 |

The 9 cell writes are `writeSTRef`. A cell is `STRef`, not a binding — it is the
one genuinely mutable thing, and it lives in `frag_cells`, orthogonal to
`value_regs`.

So outside `ST`, a value is created once and never changes. A binding is not a
slot to fill; it is a NAME GIVEN TO A VALUE THAT ALREADY EXISTS.

### Measurement 3: a frame carries at most a handful of values

**Sample: 8 programs** (scalar, `if`, 3-arm `case`, `fold`/`map`, `len`, ST,
closure, record pattern). 255 fragments.

| quantity | value | what it is |
|---|---|---|
| `num_value_regs` (summed) | 1571 | what the frame is SIZED to |
| distinct bindings (summed) | 1325 | how many names appear at all |
| **peak simultaneously-live** (summed) | **330** | the smallest possible working set |
| registers ÷ live | **4.76x** | |
| bindings ÷ live | 4.02x | |
| worst fragment | 34 registers, 34 bindings, **5 live** | |

330 live values across 255 fragments is fewer than two per fragment. A
1571-slot array is not a store for that; it is a pre-size derived from
INSTRUCTION COUNT.

Note what this measurement does NOT argue: replacing registers with a scope is
not a memory saving. A scope grows one entry per binding, so the worst fragment
holds 34 entries rather than 5. 34 entries is nothing. **The argument for the
scope is correctness and one model instead of three, not bytes.**

### Measurement 4: `base` exists only because there is one shared array

`run_call` does:

```rust
let base = world.value_regs_top;                    // interp.rs:7932
let top  = base + frag.num_value_regs;
```

and then every register access in the interpreter is `reg + base` — 103 sites.
The callee's registers are numbered from 0 per fragment; `base` shifts them so
two frames cannot overlap. `max_call_regs` is how many frames fit.

This is a call stack, spelled as an offset into one flat array. It is not a store
of values: it is bookkeeping that exists BECAUSE the array is shared. Remove the
shared array and `base`, `value_regs_top` and `max_call_regs` go with it.

### Measurement 5: the stack model is an isolated dead island

| question | measured |
|---|---|
| does the interpreter read `depth_in`/`depth_out`/`stack_effect`? | **0 references** |
| does `program.rs` or `graph_engine.rs`? | **0 references** |
| who consumes `stack_effect`? | `compute_stack_depths`, only |
| who consumes `for_each_operand`? | `stack_effect`, only |
| who consumes `result_count`? | `stack_effect`, only |
| who consumes `for_each_result`? | **nobody in this crate** |
| who consumes `depth_in`/`depth_out`? | `stack_shape.rs` (a measurement module), only |
| who consumes `stack_shape`? | two test files |

The chain closes on itself:

```text
for_each_operand ─┐
                  ├─→ stack_effect ─→ compute_stack_depths ─→ depth_in/out ─→ stack_shape ─→ 2 test files
result_count ─────┘
for_each_result ──→ (no caller in this crate)
```

Nothing in execution touches it. `lower.rs` calls `compute_stack_depths()` and
`debug_assert!`s that it reports no problems — which is how a draft of a future
refactor became a contract on the present IR. Four attempts to remove `out`
failed for this reason and no other: each removed the `ValueMove` that the depth
model's "one depth per edge" invariant depends on.

## The model

**A value is an arena reference. A binding is a NAME for one. There is no slot.**

```text
Frame  = { name -> ArenaRef }        created per CALL, never mutated
Scope  = Frame, extended by each binding the body creates
eval(instr):
    let a  = scope[instr.a]          // by NAME
    let b  = scope[instr.b]
    let v  = kernel(a, b)            // one result
    scope[instr.dst] = v             // a binding, created once
call(f, arg):
    let frame = { f.param -> arg } ∪ captures(f)
    return eval(f.body, frame)[f.result]
```

No register number appears anywhere. `dst` is a NAME, not an index; `a`/`b` are
names. `num_value_regs` does not exist because there is no array to size.

### Why this is not a new idea in this crate

It is already implemented, for captures. `fragment_captures` in lowering,
`FragmentIr::num_capture_cells` in the IR and `ValueReadCell { cell }` in the
interpreter are `name -> ArenaRef` — a per-fragment scope, read by index.

**Sample: 3 closure/`let` programs.** Of 49 fragments with captures, **48** hold
`num_capture_cells` 1-2 and EXACTLY that many `ValueReadCell`s (1-1, 2-2, 1-1,
2-2, …). One fragment has a capture it never reads, which is the ordinary "the
closure captured a variable its body does not use" case, not a second mechanism.
So:

- the SCOPE part is proven to work, in production, today;
- the REGISTER part is the historical leftover;
- the two disagree, which is what produced the list/`Cons` projection defect and
  the `ValueMatch` double-test.

The change is not "invent a scope". It is "stop having a second mechanism for the
same thing".

### Immutability is what makes it cheap

Because nothing is ever reassigned (Measurement 1) and nothing outside `ST` is
mutated (Measurement 2), a scope is not a mutable map that gets updated. It is an
IMMUTABLE EXTENSION:

- a nested scope extends its parent, exactly as `value_locals` in lowering
  already pushes/pops a `HashMap` per arm;
- shadowing is a new entry, not an overwrite;
- no `ValueMove` is needed to "put a value in place" — the value is already where
  it lives, and the binding names it.

This is also why the analysis story gets simpler: every register has one writer
in 1167 of 1178 cases today, and the remaining 11 are the join copy this spec
deletes — so after it, every binding has exactly one definition, statically.

## Goals

- One model of "where a value lives": `name -> ArenaRef`.
- Delete the operand-stack model (it describes a machine that does not exist).
- Delete `value_regs`, `num_value_regs`, `base`, `value_regs_top`,
  `max_call_regs`, `out`, the join block, and `ValueMove`.
- Keep every behavioural test green. The observable surface must not move.

## Non-goals

- Changing the arena. Values stay arena refs; ownership and region discipline are
  unchanged.
- Changing the region model. `STRef` cells stay as they are: a cell is not a
  binding.
- Changing `ValueProject`'s semantics: an applied selector IS a projection.
- Performance work. The scope is not proposed as an optimisation (Measurement 3
  says it is not one); it is proposed as the removal of two redundant models.
- Haskell 2010 conformance fixes unrelated to this model.

## Constraints

- GHC 9.10.3 with `-XHaskell2010` is the standard; a divergence is a defect.
- Regressions are judged by the SET of failing test names:
  `comm -13 /tmp/opencode/baseline.txt <failing-now>` must be empty.
- Baseline: `a_builtin_sig_is_a_curried_value`,
  `bang_lambda_param_forces_argument`,
  `nested_region_cannot_use_an_outer_region_cell`.
- Gate: under `ulimit -v 12582912`,
  `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`.
- Probe files are `zz_*.rs` and MUST be deleted before a commit.
- A method must stay indistinguishable from a free function at every stage.
- A call is UNARY (one argument, one result). This spec does not change that; it
  removes the numbering that made it look otherwise.
- `ValueSpill`, `ValueReload`, `ValuePushScope`, `ValuePopScope` are gone
  (`abbbe2e`); do not reintroduce them.

## Open questions

These must be answered before the migration starts, and each one is a real
unknown rather than a detail:

1. **`for_each_result` has no caller in this crate.** Before deleting it (or
   keeping it), check whether anything outside `rill-lang` uses it. A `grep` over
   this crate is not evidence about the public API.
2. **`ValueMatch`'s payload extraction on the static path.** Removing `out`
   first requires deciding where a static path's forced field is read; the
   current answer is `ValueProject`, which is already what the dynamic path does.
   Confirm no remaining case needs a payload REGISTER.
3. **RT-path allocation.** A scope created per call allocates. The current model
   pre-sizes a flat array to avoid allocation on the RT path (`program.rs`
   says so explicitly). Either the frame is arena/stack allocated from a
   pre-sized pool, or this change is not RT-safe. This is the one constraint that
   could make the cheapest form of the model unacceptable, and it must be settled
   before any code moves.

## Migration order

Each step leaves the suite green; the gate runs between steps. The order is
chosen so the dead island goes FIRST — it is what gates the rest.

1. **Delete the operand-stack island.** `stack_effect`, `result_count`,
   `compute_stack_depths`, `verify_stack_depths`, `depth_in`/`depth_out`, the
   `debug_assert!`s in `lower.rs:11019` and `:14199`, `stack_shape.rs`, and the
   two test files that exercise only it. Keep `for_each_operand`/
   `for_each_result` until open question 1 is answered.
2. **`ValueMatch` out.** Static-path bang extraction becomes `ValueProject`; the
   instruction, its interpreter arm, and the three tests that pinned it go.
   *Verified already on an earlier attempt: samples and list suites pass.*
3. **`out` and the join out.** Each arm's last value IS the result, so the arm
   writes the result name directly; `ValueMove { dst: out }` and the join block
   go. Addresses open question 2.
4. **`value_regs` becomes a scope.** `name -> ArenaRef` replaces the array;
   `num_value_regs`, `base`, `value_regs_top` and `max_call_regs` go. Addresses
   open question 3. This is the largest step; it should be its own branch if it
   cannot stay green in one commit.

## What this removes, and what stays

| element | verdict | why |
|---|---|---|
| operand stack (`stack_effect`, depths) | **delete** | describes a machine that does not exist (Measurement 5) |
| `value_regs` as a store | **delete** | 330 live values against 1571 slots; nothing to store (Measurement 3) |
| registers as cells | **delete** | 1167 of 1178 written once; reassignment is a join artifact (Measurement 1) |
| `ValueMove` | **delete** | exists only to overwrite a cell (Measurements 1-2) |
| `out` / join block | **delete** | same |
| `base` / `value_regs_top` / `max_call_regs` | **delete** | offsets into an array that will not exist (Measurement 4) |
| **arena** | **stays** | holds the values; they are immutable |
| **scope (`name -> ref`)** | **stays** | extended, never mutated |
| **call frame** | **stays** | recursion requires nesting, not a shared array |
| `captures` / `ValueReadCell` | **stays** | already the scope model, in production |
| `ValueWriteCell` (`STRef`) | **stays** | genuine mutation, orthogonal to bindings |
