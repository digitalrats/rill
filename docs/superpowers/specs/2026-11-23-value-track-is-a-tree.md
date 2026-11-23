# The value track is a tree: `BranchCtor` is a node, a branch is its result

## Problem

The value track is written as if it were a stack machine over numbered
registers, but it is not one, and the machinery that maintains that fiction
costs instructions, blocks, and one whole instruction that does nothing.

Every claim below is a measurement, and **each measurement names its own
sample**: the samples differ in size, and a reader must be able to tell which
programs produced which number.

## Measurements

### Measurement 1: the control-flow graph has no cycles

**Sample: 7 programs** (scalars, `if`, 2- and 3-constructor `case`, nested
patterns, lists, `fold`/`map`, records, recursive `len`).

| quantity | value |
|---|---|
| fragments scanned | 215 |
| **cyclic fragments** | **0** |
| reachable blocks | 508 |
| maximum in-degree of any block | 2 |
| blocks with in-degree > 1 | 15 |

`run_blocks` is a `loop { for instr in block; match block.term }` walker. With
no cycles, that loop is a TREE WALK with a mutable cursor — `cur = ...` is the
recursion it is not spelling.

This matters because a tree needs no return edges, so it needs no stack to
remember where to return TO, and no registers to carry values ACROSS a return.

### Measurement 2: no block is fed by two `BranchCtor` arms

**Sample: 6 programs** (a subset of Measurement 1's). Every in-degree-2 block was
classified by what feeds it:

```
12x  in-degree 2, all_branch=false, distinct sources 2: Fallthrough<-b5 + Fallthrough<-b6
```

Both predecessors are `Fallthrough`. **No `BranchCtor` contributes two edges to
one block**, so there is not a single genuine merge in the value track. What the
lowering calls a "join" is two `Halt`-ended arms that walk into one empty block
which does nothing but copy a value into a shared register.

The 12 here and the 15 above count different samples; neither is an error. All
15 were checked one by one, and every one had two `Fallthrough` predecessors.

### Measurement 3: the register file is SSA once the joins go

**Sample: 9 programs** (Measurement 1's set plus a record-pattern program).

| quantity | value |
|---|---|
| fragments | 266 |
| registers (summed over fragments) | 1184 |
| registers written exactly once | **1173** |
| registers written 2+ times | 11 |
| multi-writers that are not `ValueMove` | **0** |
| multi-writers that ARE `ValueMove` | 11 |

The only thing that ever writes a register twice is `ValueMove` — the join's own
copy. Remove the join and every value in the program is defined exactly once, in
one instruction. In SSA a register is not storage; it is the NAME OF A RESULT.
Nothing has to be stored.

### Measurement 4: the register file is 4.76x larger than what is live

**Sample: 4 programs** (scalars, `fold`/`map`, recursive `len`, ST).

For every fragment, the PEAK number of values defined-and-not-yet-last-used was
compared with `num_value_regs`:

| quantity | value |
|---|---|
| fragments | 128 |
| registers (summed) | 776 |
| peak simultaneously-live values (summed) | 163 |
| **ratio** | **4.76x** |
| fragments where registers > live values | **128 of 128** |
| fragments where registers == live values | **0** |
| worst single fragment | 32 registers for 6 live values |

Register numbering is an artifact of INSTRUCTION COUNT, not of data liveness.
Not one fragment in the sample needs its allotment.

### Measurement 5: 99.1% of operands are already tree-reachable

**Sample: 10 programs** (Measurements 1 and 3 plus a self-recursive binding and
`fibs`). Every operand of every instruction was traced to its single definition:

| where the operand comes from | count | share |
|---|---|---|
| an earlier instruction in the **same block** (nesting) | 1062 | 67.2% |
| the fragment's **incoming argument** | 298 | 18.8% |
| another block, whose definition **dominates** the use | 207 | 13.1% |
| another block, definition does **not** dominate — needs a slot | **14** | **0.9%** |

Of the 207 dominated cross-block reads, the readers are `ValueMatch` (81),
`ValueMove` (60), `ValueForce` (58) and `ValueApply` (8) — three of those four are
the artifacts this spec removes.

Of the 14 undominated ones, **8 are `ValueMove`** (the join copy this spec
deletes) and **6 are `ValueApply`**. Those 6 are not explained by this spec; see
"The 6 remaining `ValueApply` reads" below.

### Measurement 6: the fictions, counted

**Sample: 10 programs.** Independent count of the artefacts, from the IR:

| artefact | count | what it is |
|---|---|---|
| empty join blocks | 12 | a block whose only content is `ValueMove { dst: out }` |
| `ValueMove` into `out` at a join | 12 of 66 | copies a branch's result where nothing reads it (`Halt` follows) |
| `ValueMatch` that re-tests a tested tag | 67 of 72 | `BranchCtor` already routed on the same `(slot, ctor)` |
| `ValueMatch` that is a bare no-op | 3 | static path, ctor known at compile time, `dst: []` |

`out` is written by every arm and read by nobody: the block after a join is
`Halt`, and the program's result is `result_reg`, a different register.

## Why the fictions exist

They are the residue of a design that predates the alias model. Each one
maintains one of three assumptions, and the measurements above show all three are
false:

| assumption | who relied on it | measured reality |
|---|---|---|
| a value lives in a register that can be written by several paths | `out`, `ValueMove`, join blocks | 1173/1184 registers have one writer |
| control flow can merge | join blocks, the depth model | 0 merges from two arms |
| a constructor's tag must be compared where the payload is extracted | `ValueMatch` | the terminator already compared it |

`compute_stack_depths` and `stack_shape` were built on the SECOND assumption.
They are not wrong so much as aimed at a machine this IR does not compile to:
`stack_shape.rs` opens with "It changes no execution — it only reads the IR that
already exists." They measure a rewrite that has not happened, using a shape the
IR does not have.

## Scope of this spec

**In scope:** the IR and its lowering — steps 1, 2, 3 and 5 of the migration
order. After this spec, a `case` is a node whose arms each carry their own
result, and the three fictions are gone.

**Out of scope, with its own spec:** replacing the register file with a scope of
`name -> ArenaRef`. The measurements say that is the right destination (at most 6
values are live at once; the register file is 4.76x oversized), but it is a change
of the interpreter's REPRESENTATION — 9753 lines, 294 references to `value_regs` —
and it must not be folded into an IR change. **`value_regs` and `num_value_regs`
are untouched by this spec.**

**Also out of scope:** the mechanism by which a branch hands its result to the
enclosing expression. It is required by step 2 and is NOT yet designed; see "The
missing mechanism" below.

## Decision

**The value track is a TREE. `BranchCtor` is a node, and each branch is a
subtree whose own result IS the value of the `case`.**

```rust
/// A branch: the value of the `case` when this arm is taken.
ValueTerm::BranchCtor {
    /// The scrutinee's register, as today. Renaming it to a scope name is
    /// part of the representation change this spec does NOT make.
    slot: usize,
    /// The tag this arm matches.
    ctor: u32,
    /// This arm's subtree — its result is the case's result.
    then: BlockId,
    /// The next test, or the non-exhaustive abort.
    els: BlockId,
}
```

The shape of the term does not change in this spec: it is the nested `els` chain
it already is today (measured: `block3: BranchCtor(True) → then 5, els 4`,
`block4: BranchCtor(False) → then 6, els 2`). What changes is that an arm ends
with its own value instead of a jump to a shared register.

Consequences, each forced by a measurement above:

1. **No `out` register.** A branch's last value is its result. Removes
   `ValueMove { dst: out }` (12 measured) and the `out` allocation.
2. **No join block.** Nothing merges (Measurement 2), so nothing needs a meeting
   point. Removes 12 blocks and 12 `Fallthrough(join)` edges.
3. **`ValueMatch` is deleted.** It re-tested 67/72 times, was a no-op 3/72, and
   the remaining 2 were the static path, where the ctor is known at compile time
   and a field is read by `ValueProject`. Nothing is left for it to do.
4. **`Local::Proj` becomes the only field reader.** Already true since Task 2:
   a pattern variable is an alias `(base, field)`, materialised at the use site.
5. **The depth model is retired, not repaired.** With no merges there is no
   "one depth per block" invariant to state. `stack_shape`/`stack_depths` become
   a recorded debt (see below), not a gate.

### What a `case` looks like after this

```text
BranchCtor { slot: 3, ctor: 1, then: <arm True>,  els: <BranchCtor { ctor: 0, ... }> }
                                      |                        |
                                      |                        +-- arm False
                                      +-- (result is the case's result)
```

## The missing mechanism

Step 2 says "a branch's last value is its result". That requires the arm to put
its result where the ENCLOSING expression will look, and today it does that with
`ValueMove { dst: out }` into a register allocated before the branch. Deleting
`out` therefore needs a replacement, and **this spec does not have one yet.**

Four attempts were made on the current register IR, and all four failed for a
measured reason:

| attempt | what broke |
|---|---|
| the branch consumes the value it tests | a 3-alternative `case` spends one value once per test; depth goes negative |
| the branch only reads it | `if`→`case` leaves the arms at depths 2 and 1 |
| eliminate the redundant second test, and consume | the join receives arms of different depths |
| as above, with `Fallthrough` for the known tag | prelude fragment 25: `block 4: entered at depth 1 but block 8 ends at 2` |

The common cause: `ValueProject` must NOT consume its base (a field is read at
every use site, possibly twice), while a chain of tests must eventually stop
consuming one value. On a register IR with the depth model attached, those two
requirements cannot both hold.

**So step 2 is blocked on a design decision, not on effort.** The two honest
routes:

- **Design the result path** together with the scope change (step 4), where a
  branch returning a value is natural and needs no register. This merges steps 2
  and 4 into one spec.
- **Or** keep `out` for now, land steps 1 and 3, and let the scope spec remove
  `out` as part of replacing the register file.

This spec recommends the SECOND: it keeps this document's scope honest (IR
shape, `ValueMatch`, the depth model) and leaves `out` to the change that makes
its removal natural.

## Goals

- Remove `ValueMatch` (step 1).
- Retire the depth model as a gate (step 3).
- Leave the IR in a state where a tree walker is the obvious interpreter.

## Non-goals

- **Removing `out` or the join block.** Blocked on "The missing mechanism"; goes
  with the scope spec.
- **Replacing `value_regs` with a scope.** Its own spec. `num_value_regs` keeps
  sizing the world after this spec.
- **Rewriting the interpreter.** `interp.rs` stays; only the `ValueMatch` arm
  goes.
- **Repairing `compute_stack_depths`.** See the debt note below.
- Hot-path performance. Correctness and conformance first.
- Touching `ValueProject`'s semantics: an applied selector IS a projection.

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
- `ValueSpill`, `ValueReload`, `ValuePushScope`, `ValuePopScope` are gone
  (`abbbe2e`); do not reintroduce them.

## Recorded debt: the depth model

`stack_shape.rs` and `Ir::compute_stack_depths`/`verify_stack_depths` model an
operand stack this IR does not have and will not have after this spec
(`ValueMatch` provided the "pop" that made the numbers work).

Two honest options, and this spec takes the second:

- **Repair it** — invent a consumption rule that survives a chain of tests over
  one value. Attempted and abandoned; see "The missing mechanism" for the four
  measured failures.
- **Retire it** — record that the model describes a rewrite that is not
  happening. Until then, `stack_shape`/`stack_depths` are measured facts about a
  hypothetical machine, not gates on this one.

**The debt is real and is not being hidden:** the two suites that assert stack
invariants must be changed to state what is true of a tree (a branch's result is
its arm's result) instead of what was true of a stack (both arms end at one
depth). Any test that cannot be restated honestly gets deleted with a note
saying what it used to protect.

## Migration order

Each step leaves the suite green; the gate is run between steps.

1. **`ValueMatch` out.** Rewrite the static path's bang extraction as
   `ValueProject` (it already projects in the dynamic path), delete the
   instruction, its interpreter arm, and the three tests that pinned it.
   *Verified already: the samples and list suites pass with it gone.*
   This removes 81 of the 207 dominated cross-block reads.
2. **Restate the stack suites.** `stack_depths` asserts a branch's result is its
   arm's result; `stack_shape` keeps its MEASUREMENT but stops being a gate.
3. **Commit the debt**, linking the depth-model note from the plan.
4. **`out` and join out — BLOCKED.** Requires "The missing mechanism". Do not
   start it in this spec.

## Recursion and cells: measured, not assumed

**Sample: 7 programs** built specifically to tempt a cycle, because the first
sample recursed through CALLS (which start a new fragment) and said nothing about
a self-recursive BINDING:

| program | fragments | cyclic |
|---|---|---|
| `xs = cons 1.0 xs` then `case xs of (y : ys) -> y` | 30 | **0** |
| the same as `let xs = cons 1.0 xs in …` | 30 | **0** |
| `fibs = cons 1.0 (cons 2.0 fibs)` | 30 | **0** |
| mutual: `a = cons 1.0 b; b = cons 2.0 a` | 31 | **0** |
| self-recursive function `go n = … go (n - 1.0)` | 35 | **0** |
| tail-recursive `go n = … go (n - 1.0)` | 35 | **0** |
| ST with `newSTRef` + `writeSTRef` + `readSTRef` | 32 | **0** |

223 fragments, 0 cycles. Recursion lives in the CALL graph (a call starts a new
fragment), never as a back-edge inside one value track. **The tree claim holds
for recursive programs and for multi-write cells**: `ValueWriteCell` writes a
`cell`, not a `dst`-register, so it is orthogonal to SSA rather than an exception
to it.

Note on the probe: `head :: [a] -> Maybe a` in rill (a documented divergence from
Haskell 2010's `head :: [a] -> a`), and polymorphic `show` fails on `Maybe`-shaped
arguments, so these programs force the list with a `case … of (y : ys) -> y` test
instead of `head`/`show`. That is a property of the probe, not of the claim.

## The 6 remaining `ValueApply` reads

6 `ValueApply` operands read a value defined in another block without domination.
They are NOT explained by this spec, and the scope spec must not start until they
are. Two shapes were seen, and both look like a probe artifact rather than a real
cross-block dependency:

- `frag25 block7 reads r2 defined block0` — block 0 is the fragment's entry, so
  this is the incoming argument reached through a `Fallthrough` chain, not a jump;
- the entry track reads a register defined LATER in the block list
  (`block1 reads r6 defined block6`), which is a block-NUMBERING artifact: the
  entry track's `Halt` block is numbered early and runs last.

Both need confirming against real execution order. The honest statement today is:
**0.4% of operands (6 of 1581) have no tree-shaped explanation yet.**

Note on a count that moved: an earlier probe reported 15 undominated operands and
the final one 14, because the first did not distinguish the fragment's incoming
argument from an unwritten register. The final numbers are the ones above.

## Open questions

- **`ValueEffectOp` continuing on failure.** The measured programs include `do`/
  `write` and ST, and all are acyclic, but an effect op that resumes differently
  on success and failure would need its own treatment. No such program is
  measured yet.
- **Fragment-call depth.** A tree walk inside one fragment says nothing about how
  deep the FRAGMENT stack goes (`run_call` recursion). That bound is a separate
  question and is unchanged by this spec.
