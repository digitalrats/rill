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
consequence is a hang: a divergent binding (`spin x = spin x`) recurses until the
call scratch is exhausted, `run_call` latches that and returns `None` — **and the
caller keeps going**, because nothing in its control flow says the body failed.

**A correction to an earlier claim in this document.** It said `7befe5e` was a
regression and that `e113b0e` passed the divergence test honestly. Measured
afterwards, that is wrong: on `5615f41` — BEFORE `7befe5e` — the same test already
overflows the native stack under `RUST_MIN_STACK=4MB` and only "passes" at 32MB
because the register bound happens to be reached first. So the test never had the
guarantee it claimed; it was a race between two limits, and the pass/fail count
hid it because a crashed binary prints no `FAILED` line.

What is actually wrong is therefore not "a regression in `7befe5e`" but the
three-channel design itself, which predates it.

## What `Halt` was used for, and why it goes

`Halt` acquired two unrelated jobs, and that is why it is being deleted rather
than reshaped.

**Job 1 — "no successor".** It is the only terminator that does not name another
block, so every body ends at one. That job is real and the walk still needs it
answered; the answer becomes "this block has no outgoing edge" once the
terminator is gone.

**Job 2 — "the body's result".** Nine emission sites build `Halt`, and the
`result` it carried split along exactly the lines of the three different things
that get confused:

| sites | `result` | what it meant |
|---|---|---|
| `lower_fragment`, `build_ffi_arrow`, `apply_partial`, the main body, the program end | `Some(n)` | success |
| the `case` fail block (`ValueSetError`) | `None` | non-exhaustive match |
| the array-hole fragment (`ValueArrayHoleFault`) | `None` | undefined array element |

So one `Option` stood in for a `Result`, and its `None` conflated three unrelated
facts: the TYPE saying there is no value (`ValueTy::Bottom`), a PROGRAM failing
(non-exhaustive, array hole, `error msg`), and the ENVIRONMENT giving up
(exhaustion, `retry`).

Job 2 has no counterpart in the model of computation — a body's value is what
evaluating its expression yields, not a field — and the measurements below show
no field and no heuristic can name it. Job 1 is served by the absence of a
successor once `ValueTerm` narrows to `Fallthrough | BranchCtor`.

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
```

### `Halt` is DELETED

`Halt` is not part of the model of computation; it is a byproduct of flattening
an expression into a block list. In Haskell a body IS its expression, so
evaluating it yields a value — there is no terminator and no "result register",
and `case x of A -> e1; B -> e2` leaves its value in ONE place regardless of the
alternative taken.

Measured on `ev n = case n of { 0 -> True; _ -> od (n-1) }`: a body's value cannot
be recovered from the block list at all. Two heuristics were tried and both
disagree with the truth —

| fragment | "written but never read" | "last producing instruction" |
|---|---|---|
| frag0 | 3 | 3 |
| **frag1** | **4** | **2** |
| **frag2** | **4** | **2** |
| entry | 15 | 13 |

— because `BindCell`/`MakeClosure` also write and are never read, and because the
last instruction of the last BLOCK is not the last instruction of the executed
PATH. So neither a field nor a heuristic can name a body's result. The concept
does not exist in the model, and the IR stops pretending it does.

### The walk is a loop over the graph, with the value in a local

Since every application is unary, the value of one instruction IS the argument of
the next. The interpreter therefore needs no register file for it: one local
`current: ArenaRef` carries the value between applications.

```text
run_body(entry) -> Result<ArenaRef, Fault>:
    let mut cur = entry;
    let mut current: Option<ArenaRef> = None;   // the LAST instruction's value
    loop:
        if let Some(err) = latched { return Err(...) }
        for instr in blocks[cur].instrs:
            current = Some(exec(instr, current)?)   // unary: last value in, value out
        match blocks[cur].term:
            Fallthrough(n)    => cur = n,
            BranchCtor{..}    => cur = if tag == ctor { then } else { els },
            // NO `Halt`: a body ends when there is no successor.
```

`out`, `result_reg` and `Halt` all disappear:

- **`out` was the continuation slot** — the place two alternatives of one `case`
  leave their value. With the value in a LOCAL that is threaded forward, the
  alternatives converge on the local, not on a numbered register. It is not
  "returned in the old shape": there is no slot to return.
- **`result_reg` never existed in the model** and is not coming back.
- **`Halt`** has no successor to name, so the walk needs no terminator to stop:
  a block with no outgoing edge ends the body. **The terminator is DELETED**, and
  `ValueTerm` becomes `Fallthrough | BranchCtor`.

Consequences:

1. **`FragmentIr::result_of_entry` is deleted** (it is the heuristic measured
   wrong above), and with it any field that claims to name a body's result.
2. **`world.value_error` and `world.retry_pending` stop being a body's answer.**
   They become the RUN's outcome: `exec_entry` turns a `Fault` into a
   `ProcessError` at the tick boundary, and `Retry` is matched by the STM driver.
3. **A fault ends the walk at the `?`**, which is the instruction where it
   happened — not a flag polled later and not a bottom substituted for a value.
4. **`Halt` deletion is the last step, not the first.** The terminator is how a
   block currently says "no successor", so removing it requires the walk to read
   absence-of-edge instead. Until that lands, `Halt` stays unit and carries
   nothing — which is what it does today and what this spec keeps.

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
- **Emitting machine code.** Measured in "Code generation" above: the one gap is
  a `ty` on each instruction's `dst`, and the type is already computed at every
  emission point. That is a separate, later step — an IR with `Halt`, `out` and
  `result_reg` still in it is not one to write a backend against.
- **Touching `ValueProject`'s semantics.**

## Code generation: what actually stands in the way

An earlier draft called the value representation "dynamic" and the lifted `Int`
a barrier to codegen. Both were wrong, and GHC's own Core shows why.

**Not dynamic.** `Value<T>` is a Rust `enum` — a tagged union with a fixed layout,
the same kind of structure as a C++ variant or an Alexandrescu-style allocator's
node. Nothing is resolved at run time that is not already known statically.

**Lifted `Int` is not a barrier.** GHC keeps `Int` as `I# Int#` in the heap and
lives with it by inserting ONE `case` where the value meets arithmetic:

```text
f = \m -> case m of {
      Nothing -> 0#;
      Just n  -> case n of { I# x -> I# (+# x 1#) }
    }
```

The unpack (`case n of I# x`), the machine add (`+#`), and the repack (`I#`) are
all in the Core the compiler emits. GHC does not unbox the heap; it unpacks at
KNOWN points, because it knows the types there.

**So the one real gap is: `ValueInstr` does not record the type of its `dst`.**
Measured: 11 instructions carry a `ValueTyTag`, and the rest — `ValueProject`,
`ValueConstructSum`, `ValueApply`, `ValueUnwrap` — carry none, so a consumer must
re-derive the type from the arena or from `TypeEnv`.

**And rill is closer to closing that than GHC's pipeline suggests**, because the
type is already computed at every emission point and then discarded:

```rust
fn lower_value(&mut self, e: &Expr) -> Result<(usize, ValueTy), CompileError>
```

That second element is the type of the value the instruction just produced. It
exists at the moment the instruction is emitted, in 59 `lower_value_expected`
call sites. Nothing needs to be inferred later — it only needs to be STORED.

So the codegen prerequisite is one field, not a redesign:

```text
ValueInstr { dst, .. }  ->  ValueInstr { dst, ty: ValueTyTag, .. }
```

with `ValueTyTag` (already present: `Int | Integer | Double | Buffer`) widened
only where a variant needs it. With that, the tag stops being runtime data
consulted by `exec_value_arith` and becomes a directive: a code generator emits
the unpack, the machine operation, and the repack — exactly the three lines GHC's
Core shows.

**Ordering consequence.** This is why the register work comes first and codegen
later, not the other way round: `Halt`, `out` and `result_reg` are noise in an IR
that a code generator would have to special-case, while `ty` on `dst` is signal.
Clean the first, then add the second.

### `State#` is a monad shape, not a zero-size nothing

`State# RealWorld` measures as `ZeroBitType` — GHC reports
`data State# a` with role `nominal`, kinded `* -> ZeroBitType`, and
`RealWorld :: *`. That fact means **no observable size from the language**, NOT
that the token does not exist: a state monad with zero state is meaningless, so
for the runtime it is not zero. An earlier draft of this section said "the token
is erased"; that was wrong.

The token's job is exactly two things: **it starts the computation**, and it
carries the hidden context I/O works in.

### Order comes from `>>=` binding, so no linearisation mechanism is needed

The Prelude's own instance settles this:

```haskell
(>>=) act k = IO (\w -> case act of { IO run ->
                        case run w of { (st, a) ->
                        case k a of   { IO run2 -> run2 st } } })
```

`run w` yields `st`, and **`st` is passed to `run2`**. The order is a DATA
DEPENDENCY: the second effect cannot run before the first because it needs the
token the first produced. The same line appears in `Monad STM`.

So reordering is not merely undesirable, it is **structurally hard**: it would
require taking the whole `>>=` chain apart, collecting each step's value
somewhere, and reassembling in another order — and having walked the chain in
order to do that, reordering buys nothing.

**Consequence for the IR, and a correction to the inventory above.**
`world.region_ids` (7 references) and `world.next_region` (8) were listed as
"state to move into the IR". They are not needed in the IR **or in the machine**:
a region is opened by entering the `runST` lambda and closed by leaving it — a
LEXICAL scope, not a stack in the world. They exist only as a runtime substitute
for what the binding structure already guarantees, which is why the two
`region_ids.last()` fallbacks in `exec_effect` are a symptom: the token was not
passed where it should have been.

What a compiled IR needs from an effect node is therefore exactly:

```text
Effect { token_in, op, args } -> { token_out, value }
```

Nothing else — no region stack, no reordering discipline, no separate effect
list. `ValueEffectOp { args: Vec }` fails this twice over: it is n-ary (against
unary application) AND its relation to the token is not a data edge.

**Cranelift before LLVM, if either.** `drift` recompiles a program while it runs;
Cranelift's compile time is milliseconds against LLVM's hundreds. The optimisation
LLVM buys is for heavy numeric kernels, and the profile shows none yet.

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

Each step leaves the suite green under the strengthened gate. The order is chosen
so nothing is removed before the thing that replaces it exists.

1. **`Fault`, and the walk returns `Result`.** `run_blocks -> Result<ArenaRef,
   Fault>`; `Halt` loses `result` (it is unit from here on);
   `FragmentIr::result_of_entry` and every field that claims to name a body's
   result are deleted — the measurements above show none of them can be right.
   The value travels in the walk's local, so `run_call` returns the ref instead of
   copying it out of a register.

2. **Make every failure with a channel a `Fault`.** `run_call`'s scratch check,
   `ValueSetError`, `ValueArrayHoleFault`, `ValueFault`, and the `retry` flag
   (7 sites, 3 writes) become `Fault` variants. In the same pass, every
   `latch_fault` whose function has a return value switches with it: about 82 of
   124 sites. `force` returns `Result<ArenaRef, Fault>` and the 29 functions in
   the measured chain follow.

3. **`exec_entry` maps a `Fault` to `ProcessError`** at the tick boundary — the
   one place the run-level shape is produced. `atomically` matches
   `Err(Fault::Retry)` instead of reading `retry_pending`.

4. **Delete `Halt`.** `ValueTerm` becomes `Fallthrough | BranchCtor`; a block with
   no outgoing edge ends the body. This is last because the terminator is how a
   block currently says "no successor", so the walk must read the absence of an
   edge first. `out` goes with it: the alternatives converge on the walk's local,
   not on a numbered slot.

5. **The gate must notice crashes, permanently.** One `test result` line per
   `Running` line, and no `signal: 6` / `overflow` anywhere in the output. This
   step is not optional: it is the reason the whole three-channel defect survived
   as long as it did, and the reason a "1673/3 clean" gate was reporting on a
   binary that had died.

**The divergence test is not part of the proof.** `spin x = spin x` is a legal
unbounded loop — GHC runs it forever and answers nothing, and rill does the same
at constant memory (measured: VmRSS flat at 49448 kB across six seconds). The old
test demanded a latched error and has been retired with that reason recorded; it
was checking the register file's bound, not divergence semantics.


## The execution loop, designed

### What the measurements say the loop must handle

**Sample: 8 programs** (scalar, 3-arm `case`, guarded arm, `fold`/`map`, `len`,
closure, record pattern, ST). 253 fragments.

| quantity | value | what it constrains |
|---|---|---|
| max blocks per body | **15** | block count is tiny; a `Vec` index is fine |
| operands per instruction | **max 4**, and only `ValueConstructSum` exceeds 2 | a 4-wide operand array covers every case |
| max `ConstructSum` payload | 4 | (the n-ary form that is allowed) |
| peak simultaneously live | **6** | the sample's maximum, NOT a bound: a `Vec` frame grows for a body that needs more |
| operands total | 1111 | — |
| — read the previous instruction's result | **560 (50.4%)** | the frame answers it by index; no special case |
| — need a frame slot: same block | 242 | |
| — need a frame slot: cross block | 97 | |
| — need a frame slot: the incoming argument | 212 | |
| operand defined in a LATER block | **56**, all in `ValueMove` | these are the join copies, deleted with `out` |

Half the operands read the previous instruction's result, which a `Vec` frame
serves with the same `frame[base + reg]` arithmetic as everything else. Of the
rest, the ones that cross a block are almost entirely the join copy that goes away
with `out`. What remains is small and bounded.

### The loop

One frame, one index space, one boundary. A slot is ALWAYS occupied: a failure
returns a `Fault` through `?` instead of leaving a hole.

```text
frame[0 .. n_caps)      the captures the body reads by index (ValueReadCell)
frame[n_caps .. len)    the body's values (dst, and every operand)

run_body(frag, arg) -> Result<ArenaRef, Fault>:
    let base = frame.len();                 // the boundary
    frame.extend(captures);                 // n_caps slots, always occupied
    frame.push(arg);                        // the incoming value, if any
    let mut block = frag.entry;
    loop:
        for instr in blocks[block].instrs:
            let v = exec(instr, frame, base)?;   // `?` — a fault ends the body HERE
            frame[base + dst_of(instr)] = v;     // always a value, never Option
        match blocks[block].term:
            Fallthrough(n)    => block = n,
            BranchCtor{..}    => block = if tag == ctor { then } else { els },
            // no successor: the body is done; its value is the last result
    frame.truncate(base);                   // RC-- everything the body owned
    Ok(result)
```

An operand is read as `frame[base + reg]` — one rule, no carry, no special case.
The measurements that originally suggested a `carry` (50.4% of operands read the
previous instruction's result) are answered by the same arithmetic: the previous
result simply sits at a known index.

### Why not "just a stack" and not "just registers"

**Not a stack.** A stack is only correct if every use pops what the previous
instruction pushed — LIFO adjacency. Measured: **50.4%** of operands are that, so a
pure stack is wrong for the other half; it would need spills, which is exactly the
`ValueSpill`/`ValueReload` machinery removed in `abbbe2e` and not coming back.

**Not a register file.** Measured peak liveness is **6**, against 32 registers
allotted by instruction count — the file is 4.76x oversized and exists only
because a body names a register instead of returning a value.

**A `Vec` frame with one index space** is what both facts allow: the common case
reads an index that is already computed, the uncommon case reads a different index
of the same array. No carry, no spill, no per-kind rule. And it keeps the unary
model literal: the previous instruction's value is simply the next application's
argument, at a known slot.

### The three channels become one

```text
exec(...) -> Result<ArenaRef, Fault>      // the ONLY way a body answers
```

`world.value_error` stops carrying a body's answer. It stays for the sites whose
signature cannot carry a `Fault` (a `bool` already meaning "did the write
succeed", a slot behind `&mut RegionState`), and `run_body` converts a latch at
its next instruction boundary. `retry` becomes `Fault::Retry`, matched by the STM
driver.

The divergence consequence is free: a body that recurses forever still recurses,
but a body that RUNS OUT returns `Err(Fault::Exhausted)` through `?` and unwinds
natively — no flags, no bottoms substituted for values.

### What this deletes, and in what order

| element | why it can go |
|---|---|
| `ValueTerm::Halt` | a block with no successor ends the body; absence of an edge is the terminator |
| `out` | the body's own frame IS the continuation: the alternative that runs leaves its value there, and only one runs |
| `result_reg` / `result_of_entry` | a body's value is what the walk returns |
| `value_regs` | replaced by `Frame`; **in the interpreter first**, since it is the same array it already uses |
| `num_value_regs` / `base` / `max_call_regs` | they size that array |

Steps, each green under the strengthened gate:

1. **`Frame` in the interpreter, `value_regs` reduced to it.** The interpreter
   keeps its own array internally at first — this step only routes every operand
   read through the frame's one index space, so the measured 50.4% need no
   special case.
2. **`Fault` everywhere a return can carry it** (the 82 sites).
3. **`Halt` out, `out` out, `result_reg` out.** The walk reads absence-of-edge.
4. **Delete `value_regs`, `num_value_regs`, `base`, `max_call_regs`** — nothing
   reads them.
5. **`ty` on `dst`** — the codegen prerequisite, and the only step a backend needs.

### The one thing this design does NOT solve

`force` still returns `ArenaRef` and needs `Result`, or the thunk path keeps
substituting bottoms. That is step 2's `chain` section, not this loop, and they
must land together: a `Frame` that returns `Result` while `force` answers a bottom
would still let a divergent thunk look like a value.

### `Option<ArenaRef>` was a substitute for the missing error channel

`value_regs` is `Vec<Option<ArenaRef>>` while `frag_cells` is `Vec<ArenaRef>`.
Measured, that difference is not a modelling decision — it is the error channel
the IR does not have:

| | `frag_cells` | `value_regs` |
|---|---|---|
| element type | `ArenaRef` | `Option<ArenaRef>` |
| slots ever written `None` | **0** | **45** (`exec_value_instr` 28, `exec_value_arith` 6, `exec_value_unary` 4, `exec_value_from_integer` 4, `exec_value_foreign` 2, `exec_value_from_rational` 1) |
| reads | 2 | 147 |

Every one of the 45 writes `None` because an operation FAILED. A slot is never
legitimately empty: measured, the things that look like "no value" are ordinary
values — `1.0 / 0.0` is `inf`, `head []` is `Nothing`, and NaN is a `Double`. Only
a real fault leaves a register unset, and `error "boom" + 1.0` reports it as an
`Err` rather than answering a number.

So `Option` exists to carry a fault sideways, and a `Fault` returned through `?`
does not need to be stored at all: the walk STOPS at the instruction that failed,
so the slot it would have written is never read.

**Consequences, in order:**

1. `Fault` first. It removes the reason for `Option`.
2. The slot type becomes `ArenaRef` — a slot is always occupied (measured: 0
   `frag_cells` slots are ever unset, and after step 1 the same is true of value
   slots).
3. `value_regs` and `frag_cells` then have the SAME type and the same
   boundary discipline (`Vec` + a base index + `drain` on exit), so they MERGE
   into one frame:

   ```text
   frame[0..n_caps]        the captures a fragment reads by index (`ValueReadCell`)
   frame[n_caps..n_live]   the body's values (`dst`, and each operand)
   ```

   One boundary (`frame_base`), one `drain` on exit, one entry operation.

4. `num_value_regs`, `base`, `value_regs_top`, `max_call_regs`, `result_reg`,
   `out` and `Halt` follow — none of them has a reader once the frame is a `Vec`
   whose length is its size.

**And no `carry`.** An earlier sketch kept one beside the slots; with a real
frame (peak 5-6 in the sample, and whatever a body actually needs — a `Vec` grows)
it saves one slot and costs a rule about where each operand is read from. Dropped:
one index space, no per-kind case.

**40 slots in one frame is not a problem, and the reason is worth recording.**
`frag_cells` grows by `push` from a frame base, so a body that needs 40 captures
works today without anyone sizing it. The same shape for values means a body that
needs 40 values also works. What must NOT be done is fix the size at a measured
peak — that would compile the sample and reject the program that needs more. The
frame's size is the body's own requirement, and the RT budget question is only
whether the pre-sized capacity covers the whole PROGRAM (which is what
`max_call_regs` and `slot_capacity` already bound today).
