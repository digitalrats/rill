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

- **Removing `world.value_error` entirely.** It stays as the RUN's record of a
  fault; this spec only changes what a BODY returns. But the latch is not evenly
  distributed, and the split is by SIGNATURE, not by domain.

  `latch_fault`'s **124 sites**, measured by the function that holds them:

  | function | sites | return type today | becomes |
  |---|---|---|---|
  | `exec_value_call_builtin` | **42** | `Option<ArenaRef>` | **`Err(Fault)`** |
  | `exec_effect` | 13 | `Option<ArenaRef>` | **`Err(Fault)`** |
  | `exec_value_arith` / `_unary` / `_from_integer` | 14 | `()` | **`Result<(), Fault>`** |
  | `exec_value_instr` | 12 | `()` | **`Result<(), Fault>`** |
  | `exec_value_foreign` | 1 | `()` | **`Result<(), Fault>`** |
  | `stream_write` / `stream_read` / `exec_stream_write` | 8 | `bool` / `ReadOutcome` | keep — that value IS the channel |
  | `st_array_*` (6 functions) | 13 | `&mut RegionState` slots | keep |
  | `copy_owned`, `take_buffer_page`, `collect_cons_chain` | 6 | `Option<…>` | keep — arena infrastructure; the caller's return is already spent |
  | `write_console` | 1 | `()` | keep |

  **About 82 of the 124 become a `Result` return** — every site whose failure is
  a value-level fault and whose function can carry it. That includes all of
  `map`/`fold`/`head`/`show` and all of arithmetic: wherever a computation
  fails, the failure now travels with its result.

  The remainder keep latching because their signature cannot carry a `Fault`: a
  `bool` that already means "did the write succeed", a slot behind
  `&mut RegionState`, or a helper whose caller's return is committed.
  `run_body` converts such a latch into `Err(Fault::Exhausted { what: "latched" })`
  at its next instruction boundary — one instruction later, not one recursion
  frame later, which is what keeps a tree walk from overflowing.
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

## The chain `force` starts, measured

`force` is the reason a fault cannot stay a `Result` at the body boundary alone:
it returns `ArenaRef` — a VALUE — so an error has nowhere to go, and the only
thing it can produce is a bottom. That is exactly what a divergent thunk became:
silence, not a report.

**46 calls to `force`, in 29 functions.** Their signatures today, measured:

| return type | functions | becomes |
|---|---|---|
| `ArenaRef` | `force` | `Result<ArenaRef, Fault>` |
| `Option<ArenaRef>` | `exec_effect`, `exec_value_call_builtin`, `exec_stream_write`, `run_io_action`, `exec_stream_unread`, `exec_stream_from_list`, `exec_stream_connect`, `exec_runst`, `run_stm_value`, `force_owned`, `forced_operand`, `exec_stream_to_list`, `exec_stream_read`, `exec_stream_at_end`, `exec_atomically`, `apply_callable` | `Result<ArenaRef, Fault>` |
| `Option<Vec<ArenaRef>>` | `collect_cons_chain` | `Result<Vec<ArenaRef>, Fault>` |
| `Option<i64>` / `Option<BigInt>` | `forced_i64`, `forced_bigint` | `Result<_, Fault>` |
| `Option<SharedValue>` | `shared_of` | `Result<_, Fault>` |
| `()` | `exec_value_instr`, `exec_value_foreign`, `run_forked` | `Result<(), Fault>` |
| `ReadOutcome` | `stream_read` | keep the enum; its `Fault` variant gains a `Fault` payload |
| `ArithmeticOperand` | `arithmetic_operand`, `arithmetic_operand_as` | `Result<ArithmeticOperand, Fault>` |
| `Result<ArrayShape, &'static str>` | `array_shape` | `Result<ArrayShape, Fault>` |
| `Result<(), ProcessError>` | `run_main_io`, `exec_entry` | keep — the tick boundary is where `Fault` becomes `ProcessError` |

So the change is: **`Option<T>` -> `Result<T, Fault>` along the whole chain**, not
in one place. That is 29 signatures and 46 call sites, and it is mechanical —
which is the point of writing it down as a table instead of describing it as
"redesign the interpreter".

Three are already shaped for this, measured:

- `ReadOutcome` is `Elem(ArenaRef) | Eof | Fault` — it ALREADY has the third
  case, so `stream_read` keeps its type and only the `Fault` variant changes from
  a unit to a `Fault` payload.
- `ArithmeticOperand` is `Int | Integer | Rational | Double | Bottom | Absent`, and
  its own doc says `Absent` means "the caller latches a value-track fault; it must
  NOT substitute a number". So the caller has the fault path already; `Bottom`
  is the one to justify, because a divergent operand needs an error, not a
  value.
- `array_shape` returns `Result<ArrayShape, &'static str>`; widen the error to
  `Fault` rather than nesting two error types.

`ArithmeticOperand::Bottom` is the same mistake as the thunk bottom and is called
out as part of this work: an operand that could not be computed must yield
`Err(Fault)`, not a `Bottom` value the arithmetic then propagates.

## Migration

1. **Add `Fault` and make the walk return `Result`.** `run_blocks ->
   Result<ArenaRef, Fault>`; `Halt` loses `result`; `FragmentIr::result_reg` stays
   deleted. Each of the nine `Halt` sites states its own outcome instead of a
   register.
2. **Make the walk-controlled failures `Fault`s.** `run_call`'s scratch check,
   `ValueSetError`, `ValueArrayHoleFault`, `ValueFault`, and the `retry` flag
   (7 sites, 3 of them writes) become `Fault` variants. In the SAME pass,
   every `latch_fault` whose function has a return value switches with it: about
   82 of the 124 sites (see Non-goals). The rest keep latching and `run_body`
   converts them at its next boundary, so the divergence fix holds either way.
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
