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

(On this sample the widest block has two predecessors. Measurement 2's larger
sample contains one block with three — both are convergence points, not
simultaneous execution, which is what Measurement 2 checks.)

`run_blocks` is a `loop { for instr in block; match block.term }` walker. With
no cycles, that loop is a TREE WALK with a mutable cursor — `cur = ...` is the
recursion it is not spelling.

This matters because a tree needs no return edges, so it needs no stack to
remember where to return TO, and no registers to carry values ACROSS a return.

### Measurement 2: exactly one alternative ever produces the result

**Sample: 12 programs, all with DYNAMIC scrutinees** (a parameter, or a `Bool`
from a comparison), so every arm exists in the IR. This matters: an earlier
version of this document measured static `case`s (`case (A 1.0) of …`), where
lowering folds to a single arm and the question cannot be asked at all. That
measurement was wrong and its conclusion is withdrawn.

The defect this rules out is the one Haskell 2010 §3.13 forbids: two
alternatives of one `case` both executing, so the second silently overwrites
the first. The observable is the block that PRODUCES the value — a writer of
`result_reg`.

| quantity | value |
|---|---|
| programs compiled | 12 |
| fragments containing a branch | 80 |
| `result_reg` writers examined | **101** |
| **defects: two alternatives could both run** | **0** |
| **defects: a path reaches `Halt` without writing `result_reg`** | **0** |

Two checks were run, and both are needed:

- **Writers never reach each other.** If writer A could reach writer B, then
  executing A's alternative would go on to execute B's, and B would overwrite
  the result. Measured over all 101 writers, pairwise: **never**.
- **Every entry→`Halt` path writes the result.** Enumerated exhaustively (the
  CFGs are acyclic, Measurement 1), excluding paths that end in `ValueSetError`
  (a non-exhaustive match aborts and has no result). Measured: **never missing**.

So `result_reg` is written EXACTLY ONCE per run, and it is ordinary SSA. A
branch's register is not a meeting point — the arms are mutually exclusive, so
one path is taken and one assignment happens.

**What this correction costs the earlier argument.** An earlier measurement here
claimed "0 blocks are fed by two `BranchCtor` arms". That was an artifact of
static scrutinees. Re-measured on dynamic ones: 13 blocks have in-degree > 1
(12 fed by two `Fallthrough`, 1 by three). Those are real convergence points —
but they are JOIN blocks, and a join is where arms converge AFTER each has
produced its own value; it is not where two arms run. Note also that no block in
either sample is fed by two `BranchCtor` edges directly: the arms reach their
join through `Fallthrough`, which is why a reachability test alone cannot decide
this question — the writer test above can.

#### The guard case, which looks like an overlap and is not

A guarded arm lowers to a nested test whose `els` is the next alternative of the
SAME `case`:

```text
block3: BranchCtor { ctor: 0, then: 6, els: 4 }     <- try alternative A
block6: BranchCtor { ctor: 1, then: 7, els: 4 }     <- A's guard failed: fall to 4
```

`block3`'s `els` and `block6`'s `els` are the same block (4), and `block6` sits
inside `block3`'s `then`. A reachability test reads this as "the arms overlap"
and reports a false defect — measured, once, before the criterion was corrected.
It is a GUARD FAILURE path, not a second alternative executing: exactly one
alternative still produces the result, which is what the 101-writer check above
verifies directly.

### Measurement 3: 99% of the register file is single-writer

**Sample: 9 programs** (Measurement 1's set plus a record-pattern program).
Note what this does NOT say: an earlier version of this heading read "the
register file is SSA once the joins go", which assumed the joins were removable
in isolation. They are not (Measurement 6, and "Why `out` looks hard to remove").
The measurement itself stands: the only multi-writer is `ValueMove`.

| quantity | value |
|---|---|
| fragments | 266 |
| registers (summed over fragments) | 1184 |
| registers written exactly once | **1173** |
| registers written 2+ times | 11 |
| multi-writers that are not `ValueMove` | **0** |
| multi-writers that ARE `ValueMove` | 11 |

The only thing that ever writes a register twice is `ValueMove`, and the only
`ValueMove`s that do so are the arms' copies into `result_reg` (Measurement 6).
Every other value is defined exactly once, in one instruction: a register is not
storage, it is the NAME OF A RESULT. `ValueWriteCell` writes a `cell`, not a
register, so it is not a counter-example.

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

### Measurement 6: `out` is `result_reg`, and `ValueMove` is redundant

**Sample: 12 dynamic-scrutinee programs.** The last instruction of each arm is
`ValueMove { dst: out, src: body_reg }`, and `out` is allocated once, before the
branches. Measured on a three-arm `case`:

```text
block6 -> ValueMove { dst: 2, src: 3 }     (alternative A)
block7 -> ValueMove { dst: 2, src: 7 }     (alternative B)
block8 -> ValueMove { dst: 2, src: 11 }    (alternative C)
result_reg = Some(2)
```

| question | measured answer |
|---|---|
| is `out` the same register as `result_reg`? | **yes**, in every case checked |
| do any INSTRUCTIONS read `result_reg`? | **no** |
| does anything else read it? | **yes** — `exec_entry` and `run_call` take it as the function's result |
| how many blocks write `result_reg`? | 1 in 191 fragments, 2 in 7, 3 in 1 |
| are those writers mutually exclusive? | **yes** (Measurement 2: 0 of 101 overlap) |

So an earlier statement in this document — "`out` is written by every arm and
read by nobody" — was **wrong about the second half**: nothing in the value
track reads it, but the RETURN of the function is exactly that read. It was also
misleading about the first half: `out` is not a separate meeting register, it IS
`result_reg`.

The redundancy is therefore precise: `body_reg` and `out` are two registers
carrying one value along ONE path, and since exactly one alternative runs
(Measurement 2), the arm could write `result_reg` directly. `ValueMove { dst:
out, src: body_reg }` copies a value into the register it should have been
written to.

| artefact | sample | count | what it is |
|---|---|---|---|
| `ValueMove` into `result_reg` | 12 dynamic programs | 46 of 95 `ValueMove` | the arm's last instruction |
| `out`/`result_reg` written by >1 block | 198 fragments | 8 | alternatives, mutually exclusive |
| `ValueMatch` re-testing a tested tag | same | 67 of 72 | `BranchCtor` already routed on that `(slot, ctor)` |
| `ValueMatch` that is a bare no-op | same | 3 | static path, ctor known, `dst: []` |

## Why the fictions exist

They are the residue of a design that predates the alias model. Each one
maintains one of three assumptions, and the measurements above show all three are
false:

| assumption | who relied on it | measured reality |
|---|---|---|
| a value lives in a register that can be written by several paths, live | `out`, `ValueMove`, join blocks | 1173/1184 registers have one writer |
| control flow merges at a RUNTIME join | join blocks, the depth model | arms are mutually exclusive (0 of 101 writers overlap); blocks converge only AFTER an arm produced its value |
| a constructor's tag must be compared where the payload is extracted | `ValueMatch` | the terminator already compared it |

`compute_stack_depths` and `stack_shape` were built on the SECOND assumption.
They are not wrong so much as aimed at a machine this IR does not compile to:
`stack_shape.rs` opens with "It changes no execution — it only reads the IR that
already exists." They measure a rewrite that has not happened, using a shape the
IR does not have.

## Scope of this spec

**In scope:** the IR and its lowering — `ValueMatch` removed, the depth model
retired, its debt recorded. After this spec the tag is compared once per `case`
and no gate asserts a stack the IR does not have.

**Out of scope, with its own spec:** replacing the register file with a scope of
`name -> ArenaRef`. The measurements say that is the right destination (at most 6
values are live at once; the register file is 4.76x oversized), but it is a change
of the interpreter's REPRESENTATION — 9753 lines, 294 references to `value_regs` —
and it must not be folded into an IR change. **`value_regs` and `num_value_regs`
are untouched by this spec.**

**Also out of scope:** removing `out` and the join block. They need no new
mechanism (an arm can write `result_reg` directly — Measurement 6), but they
cannot come out while the depth model still gates, so they follow it. See "Why
`out` looks hard to remove, and is not".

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

The shape of the term does not change at all in this spec: it is the nested `els`
chain it already is today (measured: `block3: BranchCtor(True) → then 5, els 4`,
`block4: BranchCtor(False) → then 6, els 2`). This spec records what the tree is
and removes the instruction that re-tested a tag on the way into it. Making an arm
end with its own value — instead of a jump to a shared register — is the deferred
step, for the reason in "Why `out` looks hard to remove".

Consequences, each forced by a measurement above:

1. **No `out` register.** `out` is `result_reg` (Measurement 6) and exactly one
   alternative runs (Measurement 2), so an arm can write the result directly.
   Removes 46 `ValueMove` (of 95) in the 12-program sample and the `out`
   allocation. **Deferred:** see the migration order — it follows the depth
   model's retirement.
2. **No join block.** A join is where arms CONVERGE after each produced its own
   value; with the copy gone there is nothing to converge on. **Deferred** with
   1.
3. **`ValueMatch` is deleted.** It re-tested 67/72 times, was a no-op 3/72, and
   the remaining 2 were the static path, where the ctor is known at compile time
   and a field is read by `ValueProject`. Nothing is left for it to do.
4. **`Local::Proj` becomes the only field reader.** Already true since Task 2:
   a pattern variable is an alias `(base, field)`, materialised at the use site.
5. **The depth model is retired, not repaired.** It states an invariant about a
   stack machine this IR is not: it requires every edge into a block to arrive at
   one depth, which is a property of a stack and not of registers. `stack_shape`/
   `stack_depths` become a recorded debt (see below), not a gate.

### What a `case` looks like

```text
BranchCtor { slot: 3, ctor: 1, then: <arm True>,  els: <BranchCtor { ctor: 0, ... }> }
                                      |                        |
                                      |                        +-- next test
                                      +-- this arm's blocks
```

Both arms converge on ONE block that copies whichever arm ran into
`result_reg`; that is the state this spec leaves, and the deferred step replaces
the copy with an arm that writes the result itself.

## Why `out` looks hard to remove, and is not

`ValueMove { dst: out, src: body_reg }` is redundant: `out` IS `result_reg`
(Measurement 6) and exactly one alternative runs (Measurement 2), so the arm
could write `result_reg` directly instead of copying into it. There is **no
missing mechanism** — an earlier version of this document claimed there was, and
that claim is withdrawn.

What made four attempts fail is the **order**, not the difficulty. Each attempt
removed `out` while leaving `compute_stack_depths` in place, and the depth model
is what the `ValueMove` actually sustains:

| attempt | what broke | why |
|---|---|---|
| the branch consumes the value it tests | a 3-arm `case` goes negative | one value spent once per test |
| the branch only reads it | `if`→`case` arms sit at depths 2 and 1 | the arms' `ValueMove` was the only thing levelling them |
| eliminate the redundant second test and consume | join receives arms of unequal depth | same |
| as above with `Fallthrough` for a known tag | prelude fragment 25: `block 4: entered at depth 1 but block 8 ends at 2` | same |

The model requires every edge into a block to arrive at ONE depth. Arms that
write a shared register and then converge satisfy that by construction; arms that
each write the fragment's result do not, because the model has no notion of "the
result" — only of a stack depth.

So the correct order is the reverse of what was attempted:

1. **Retire the depth model first** (it measures a stack machine this IR is not).
2. **Then** have each arm write `result_reg` directly, deleting `out`, the
   `ValueMove`, and the join block.

Removing `out` while the model still gates would require inventing a depth rule
that survives both a chain of tests over one value and a field read that never
consumes its base. Those two requirements were measured to be incompatible on
this IR; there is no third rule to find.

## Goals

- Remove `ValueMatch` (step 1).
- Retire the depth model as a gate (step 3).
- Leave the IR in a state where a tree walker is the obvious interpreter.

## Non-goals

- **Removing `out` or the join block.** Needs no new mechanism (Measurement 6),
  but must follow the depth model's retirement: see the migration order.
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
  one value. Attempted and abandoned; see "Why `out` looks hard to remove" for
  the four measured failures and what they actually tell us.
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
4. **`out` and join out.** Only AFTER step 2, because the depth model is what
   the arm's `ValueMove` sustains. Each arm writes `result_reg` directly; delete
   `out`, its `ValueMove`, and the join block. Not started in this spec.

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
