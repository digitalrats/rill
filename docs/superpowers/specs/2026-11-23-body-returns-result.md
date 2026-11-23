# A body returns `Result<ArenaRef, Fault>`: the interpreter is a tree walk

## Problem

`7befe5e` moved a body's result INTO the terminator
(`ValueTerm::Halt { result: Option<usize> }`) but left every ERROR in a side
channel (`world.value_error`). That split is the defect:

| channel | what travels on it |
|---|---|
| `Halt { result }` | the value — and, when `None`, also "no value" |
| `world.value_error` | `error msg`, non-exhaustive `case`, array hole, exhaustion |
| `world.retry_pending` | `retry` |

A body's answer is one thing, and it is being reported on three channels. The
measurable consequence is a hang: a divergent binding (`spin x = spin x`) recurses
until the call scratch is exhausted, `run_call` latches that and returns `None` —
**and the caller keeps going**, because nothing in its control flow says the body
failed. The native stack then overflows.

| tree | `Halt` | result | `divergence_is_latched_error_not_panic` |
|---|---|---|---|
| `e113b0e` | unit | `FragmentIr::result_reg` field | **passes in 1.00 s** |
| `7befe5e` | `Halt { result }` | — | **hangs, then stack overflow** |

So `7befe5e` is a regression, not progress. It must be reworked, not repaired:
adding `value_error` checks at each step (attempted, stashed, discarded) treats
the symptom and leaves three channels in place.

## What `Halt` actually is

Nine emission sites build `Halt` today:

| site | `result` | meaning |
|---|---|---|
| `lower_fragment`, `build_ffi_arrow`, `apply_partial`, the main body, the program end | `Some(n)` | success |
| the `case` fail block (`ValueSetError`) | `None` | non-exhaustive match |
| the array-hole fragment (`ValueArrayHoleFault`) | `None` | undefined array element |

`Halt { result: None }` therefore means **two different errors and nothing else**,
while `Some(n)` means success. It is an `Option` standing in for a `Result`, with
the error collapsed to one indistinguishable case.

Worse, `None` currently conflates three unrelated facts:

1. **the type says there is no value** — `ValueTy::Bottom`, the array-hole body;
2. **the program failed** — `ValueSetError`, `ValueArrayHoleFault`, `error msg`;
3. **the environment gave up** — exhaustion, `retry`.

The first is static, the second is a program error, the third is a runtime
resource failure. One spelling for all three.

## Measurements: the graph really is a tree

**Sample: 10 programs** (scalar, `if`, 2- and 3-arm `case`, guarded arm, `fold`/
`map`, recursive `len`, closure, record pattern, ST, self-recursive binding).
322 fragments, 814 blocks.

| quantity | value |
|---|---|
| fragments with a CYCLE | **0** |
| blocks reachable by 2+ `Fallthrough` edges | **18** |
| — of those, `Halt` terminators with no instructions | 9 |
| — of those, `Fallthrough` + one `ValueMove` (the join copy) | 8 |
| — of those, `Halt` with 10 instructions | 2 |
| instructions across all blocks | 1836 |
| instructions on the LONGEST SINGLE executing path | **1674 (91%)** |

`BranchCtor` selects exactly ONE edge, so its two arms never both execute. An
earlier count of "21 diamonds / 32 multi-path blocks" was **wrong**: it measured
reachability, not execution. Reachable-but-not-taken is not duplication.

The 18 blocks reached by two `Fallthrough` edges are the only place a tree walk
could repeat work, and neither kind can:

- a `Halt` is where the walk STOPS, not a node it passes through twice;
- the 8 one-instruction blocks are the join copy that step 4 of the previous spec
  deletes.

**So a tree walk duplicates nothing.** 1674/1836 instructions execute; the other
162 are untaken arms.

## The model

**A body evaluates to exactly one of: a value, or a fault.** Both travel on the
same return, so a caller cannot proceed past a failure by accident.

```rust
/// Why a body produced no value.
pub enum Fault {
    /// `error msg` — the value track's only source-level bottom.
    User { message: String },
    /// A `case` reached no alternative.
    NonExhaustive,
    /// An M8 array position that was never written.
    ArrayHole,
    /// The pre-sized store ran out (call scratch, arena capacity).
    Exhausted { what: &'static str },
    /// `retry`: abandon the transaction attempt.
    Retry,
}

fn run_body(block: BlockId, scope: &Scope) -> Result<ArenaRef, Fault>
```

The walk, in full:

```text
run_body(b):
    for instr in block(b).instrs:
        let v = exec(instr, scope)?      // `?` — a fault ends the walk NOW
        scope.bind(instr.dst, v)
    match block(b).term:
        Fallthrough(n)   => run_body(n)
        BranchCtor { .. }=> run_body(if tag == ctor { then } else { els })
        Halt             => Ok(scope[result_of_this_body])
```

Consequences:

1. **`Halt` becomes unit.** It says "this body finished", nothing else. It does
   not name a register: a body's value is what the walk RETURNS.
2. **`FragmentIr::result_reg` does not come back.** It existed because the walker
   returned `()`.
3. **`world.value_error` and `world.retry_pending` stop being a body's answer.**
   They become what they are: the RUN's outcome (`exec_entry` turns a `Fault`
   into a `ProcessError` at the tick boundary). In particular `Retry` is a `Fault`
   here and the STM driver matches on it, instead of reading a flag.
4. **A divergent body ends at the first `?`.** `spin` exhausts the scratch on its
   third frame, `run_call` returns `Err(Exhausted)`, `?` unwinds the recursion
   natively — no flags to poll, no stack overflow.
5. **Nothing polls between instructions.** The `value_error.is_some()` checks
   added during the failed attempt are unnecessary in this design: a fault IS the
   return value.

## Why the tree walk is safe here

Measured above: 0 cycles, and the only multi-`Fallthrough` blocks are `Halt`
terminators (the walk stops) and the join copy (which this work deletes).

`retry` is the one non-local control transfer that remains, and it becomes a
`Fault::Retry` value: `atomically` runs the body, sees `Err(Retry)`, discards the
write log and retries. That is the same policy as today, expressed as a value
instead of a flag polled after each instruction.

## Non-goals, and one number that shapes them

- **Removing `world.value_error` entirely.** Measured: `latch_fault` has **124
  call sites** and `latch_exhaustion` 40 more, and not all are inside a body —
  `exec_effect` (streams, STM, `runSTArray`), the FFI boundary
  (`foreign operand is not a sample value`) and the stream table all latch there.
  Those are called from instructions that have no `Result` to return: an effect
  op's failure surfaces inside `with_data_mut`, a callback or a page copy.

  So this spec changes what a BODY returns, not what the RUN records. The two
  mechanisms coexist, and the boundary is explicit: an instruction that can
  produce a `Fault` returns it; one that fails deep inside a callback still
  latches, and `run_body` turns a latched error into `Err(Fault::Exhausted)`
  at the next instruction boundary it controls. That keeps the divergence fix
  (the `?` on the walk) without rewriting 164 sites.

  The honest limitation: with a latch still present, an instruction that fails
  inside a callback does not stop the walk at the point of failure — it stops at
  the next walk-controlled boundary. That is one instruction later, not one
  recursion frame later, which is what the tree does not overflow.
- **`ValueEffectOp` currying.** Independent step, unchanged.
- **`value_regs` becoming computation order.** Ordering: this spec keeps the
  register file and only changes what a body RETURNS. The register file goes
  afterwards, when the operand model changes.
- **Touching `ValueProject`'s semantics.**

## Constraints

- GHC 9.10.3 with `-XHaskell2010` is the standard; a divergence is a defect.
- Regressions are judged by the SET of failing test names, and — this is how the
  `7befe5e` regression was MISSED — **a crashed test binary must be treated as a
  failure of every test in it**. `cargo` continues to the next binary after
  `SIGABRT`, so a stack overflow silently removes a binary's tests from any
  pass/fail total. The gate must check that every binary REPORTED:
  one `test result` line per `Running` line, and no `signal: 6`/`overflow` in the
  output.
- Baseline: `a_builtin_sig_is_a_curried_value`,
  `bang_lambda_param_forces_argument`, `nested_region_cannot_use_an_outer_region_cell`.
- Gate: under `ulimit -v 12582912`,
  `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`.
- Probe files are `zz_*.rs` and MUST be deleted before a commit.

## Migration

1. **Add `Fault` and make the walk return `Result`.** `run_blocks ->
   Result<ArenaRef, Fault>`; `Halt` loses `result`; `FragmentIr::result_reg` stays
   deleted. Each of the nine `Halt` sites states its own outcome instead of a
   register.
2. **Make the walk-controlled failures `Fault`s.** `run_call`'s scratch check,
   `ValueSetError`, `ValueArrayHoleFault`, `ValueFault`, and the `retry` flag
   (7 sites, 3 of them writes) become `Fault` variants. The 124 `latch_fault` sites inside `exec_effect`
   and the FFI/stream boundaries KEEP latching (see Non-goals); `run_body`
   converts a latched error into `Err(Exhausted { what: "latched" })` at its
   next instruction boundary, so the divergence fix holds.
3. **`exec_entry` maps a `Fault` to `ProcessError`** at the tick boundary —
   the one place the run-level shape is produced.
4. **`atomically` matches `Err(Retry)`** instead of reading `retry_pending`.
5. **Restore the regression test** in the gate: `divergence_is_latched_error_not_panic`
   must pass in about a second, not hang.

Steps 1-2 are the change; 3-4 are adaptations; 5 is the proof. Each leaves the
suite green under the strengthened gate.

## Open question

- **Where does the value register live once `Halt` is unit?** The walk returns
  `ArenaRef`, so it does not need a register — but the register file still exists
  for operands. A body's RESULT is the returned ref, so the last instruction's
  `dst` is read once, here, and the register can then be reused. This must be
  checked against `run_call`'s scratch drain, which currently relies on the result
  register surviving until the copy.
