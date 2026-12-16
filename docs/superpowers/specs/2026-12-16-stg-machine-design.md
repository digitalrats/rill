# rill-lang: one STG-like instruction form and an explicit-frame machine

Status: design approved in conversation; implementation not started.
Date: 2026-12-16
Branch: `feature/rill-lang-haskell2010-conformance`

## Problem

The value track IR has **51 `ValueInstr` variants** plus 3 `ValueTerm`
variants. Two costs follow from that shape:

1. **Every operation is its own instruction.** Arithmetic (`ValueAdd` … `ValueMod`),
   comparison (`ValueCompare`, `ValueCompare3`, `ValueCompareBigInt`),
   conversions (`ValueFromInteger`, `ValueFromRational`), buffer operations
   (`ValueBufferConst`/`Un`/`Bin`/`Fill`/`Scan`), effects (`ValueEffectOp`) and
   calls (`ValueCallForeign`) are instruction variants, each with its own
   interpreter arm and its own lowering special case. `buffer_page` exists as a
   separate force point only because buffer operands are register addresses
   whose demand was not expressed by the IR.

2. **Thunk creation and forcing are an explicit pair of instructions.**
   `ValueMakeClosure { lazy: true }` builds a thunk and `ValueForce` forces it.
   In a lazy core a thunk is a binding form and forcing is what happens when a
   case scrutinee, an application or a strict primitive demands its atom.

3. **The machine recurses in Rust.** `run_call`, `force`, `apply_callable`,
   `exec_value_builtin` and `exec_effect` call each other recursively. A fold
   over a 1000-element list therefore nests one native frame per element; the
   debug build overflows a 32 MiB thread stack in
   `array_from_assocs_wide_range_with_few_assocs_builds_cheaply`. A
   buffer-specific `Length` kernel would only hide one instance of a general
   problem: recursion over lists, arrays and closures all go through the same
   native call chain.

## Design

The IR becomes a small STG-like core with **one instruction form**, and the
interpreter becomes a trampoline over an explicit frame stack.

### 1. IR core

One instruction shape is a **statement** (`Stmt`):

```rust
pub enum Stmt {
    /// `let dst = rhs` — evaluate the RHS and bind its result to a local.
    /// `dst` is `None` for effect-only operations.
    Let { dst: Option<Reg>, rhs: Rhs },
}
```

`Rhs` is the only place where a computation appears:

```rust
pub enum Rhs {
    Atom(Atom),                           // variable or literal
    Con { tag: u32, fields: Vec<Atom> },  // constructor application
    Closure { fragment: u32, captures: Vec<Atom>, lazy: bool },
    Prim { op: Op, args: Vec<Atom> },     // one operation, arguments as data
}
```

Control lives in the block terminator, and a `Case` continues into a fresh
block for each alternative (the blocks make up the body's control graph):

```rust
pub enum Term {
    Jump(usize),
    Case { scrut: Atom, alts: Vec<Alt> }, // Alt { tag: Option<u32>, target: usize }
    Halt,                                 // no successor: the body ends here
}
```

So a block is exactly `ValueBlock { instrs: Vec<Stmt>, term: Term }` where
every statement is one `Stmt::Let { dst, rhs }` (with `dst: Option<Reg>` for
effect-only operations), and there is one `Op` enum for every operation kind.

There is **no `Return` instruction**: in STG a body is an expression whose
value is simply the result the machine holds — the last computed value, or the
body's incoming argument when the body is `\x -> x`. Returning is a machine
transition (pop a frame), not IR control flow. The old `Term::Return(Atom)`
would be `Halt { result }` under a new name; it is not introduced. Faults are
ordinary operations (`Op::Fault`, `Op::SetError`, `Op::ArrayHoleFault`), which
latch the fault and stop the walk — not terminator variants either.

`Op` is pure operation kind (atoms live in `Rhs::Prim.args`). Its variants
cover: `Apply { lazy }`, `CallForeign`, `CreateBuiltin`/`CreateBuiltinCallable`,
`ReadParam`/`ReadCell`/`WriteCell`/`BindCell`, `Project`/`UpdateField`/`Unwrap`/
`Move`/`Drop`, `BufferConst`/`BufferUn`/`BufferBin`/`BufferFill`/`BufferScan`,
`Effect(ValueEffectOp)`, `Builtin(ValueBuiltinOp)`, `Fault`/`SetError`/`ArrayHoleFault`, and the literal
constructors `StringLit`, `IntegerLit`, `Opaque`, `Nil`, `Demand` (the last
two are temporary: `Demand` disappears once `Case`/`App`/strict `Prim` express
forcing, and `Nil` is represented by the list constructor's nil cell).

**Arithmetic is not an instruction family.** Arithmetic, numeric comparison
and conversion already work through the class methods and their
`ValueBuiltinOp` primitives (`AddInt`/`AddInteger`/`AddDouble`,
`Sub*`, `Mul*`, `DivDouble`, `Quot*`/`Rem*`/`Div*`/`Mod*`, `Eq*`/`Lt*`,
`Negate*`/`Abs*`/`Signum*`, `FromInteger*`/`FromRationalDouble`, `Gcd`, …)
which instance bodies call as ordinary declarations. The specialized
`ValueAdd`/`ValueSub`/`ValueMul`/`ValueDiv`/`ValueQuot`/`ValueRem`/
`ValueIntDiv`/`ValueMod`, `ValueCompare3`/`ValueCompareBigInt`,
`ValueNot`, `ValueFromInteger` and `ValueFromRational` instruction variants
are deleted; the few lowering sites that still emitted them go through the
existing primitives instead:

- negated literal: the `Sub*` primitive of the operand's track;
- literal conversion: `FromInteger*`/`FromRationalDouble`;
- `not`: an ordinary Prelude definition (`not b = if b then False else True`),
  no primitive at all;
- the structural `ValueCompare` used by literal pattern tests stays as ONE
  `Op::Compare(CmpOp)` (structural total order — not an arithmetic family),
  because string/char literal tests need it and `Eq*` primitives exist only
  for the numeric tracks.

`Atom` is a local register or a literal:

```rust
pub enum Atom {
    Reg(Reg),
    Lit(Lit),
}
```

A `Lit` of a primitive type is **the existing `#`-type value** — `Int#`,
`Double#`, `Char#`, `ByteArray#` — i.e. the same unboxed payload the runtime
already carries in `Value::IntHash` / `DoubleHash` / `CharHash` / `Bytes`
and the same `ValueTyTag` / `ValueTy` tracks the IR already uses. No parallel
scalar or literal representation is introduced: a literal is an unboxed
`#`-typed constant, and the lifting constructors (`I#`, `D#`, `C#`, `IS`/`IP`/
`IN`) are ordinary `Con` nodes over these atoms, exactly as in the current
lowering (`ValueConstInt` + `ValueConstructSum`).

`Arm` is a pattern with its continuation body (either inline `Stmt` list or a
block target; the concrete encoding is settled in the plan, but control flow is
a `Case` pattern match, never a separate `BranchCtor` terminator variant).

`Op` is **data**, not an instruction variant. One enum/table holds the
primitive operations:

- value-level primitives currently in `ValueBuiltinOp` (the per-track
  arithmetic/comparison/conversion/negation operations, collections, show,
  integer helpers, array operations, buffer conversions);
- buffer operations (`BufferConst/Un/Bin/Fill/Scan`, and the `Num`/`Fractional`
  buffer bodies);
- effects currently in `ValueEffectOp` (ST, STM, streams, IO);
- foreign built-in call (`ValueCallForeign`) and built-in construction
  (`ValueCreateBuiltin`, `ValueCreateBuiltinCallable`);
- parameter read, fault, array-hole fault.

`ValueInstr` and `ValueTerm` are deleted. `ValueForce` is deleted: an atom is
forced when `Case` scrutinises it, when `App` enters a closure, or when a
strict `Prim` demands its argument. An operation's strictness is a property of
the operation, not of a lowering policy.

### 2. Machine

The evaluator is a state machine with one trampoline loop and an explicit frame
stack stored in `WorldState`:

```rust
enum Frame {
    /// update the thunk cell with the result of the body being entered
    Update { cell: ArenaRef },
    /// return to a `Case` with the WHNF value
    Case { scrut: Atom, arms: ... },
    /// apply the returned closure to another argument
    Apply { arg: Option<Atom>, ... },
    /// return to a strict primitive after forcing one argument
    Prim { op: Op, ... },
}
```

Machine transitions:

- **enter(ref)**: force a value to WHNF in a loop. A lazy `Value::Callable`
  with `cell: Unforced` marks the cell `Forcing`, pushes `Frame::Update`, and
  continues executing its body. `Forced` chases the memo; `Forcing`/`Bottom`
  yields bottom. An eager closure is WHNF; if the current frame is `Apply`,
  bind its capture cells and argument and continue in the fragment's body.
- **let**: evaluate `Rhs`; `Closure { lazy: true }` allocates a thunk value and
  cell without running the body; `App` applies a closure; `Prim` forces what
  the operation demands and runs the operation.
- **case**: forces the scrutinee to WHNF (same `enter` transition), matches the
  arm, binds fields/literals and continues with the arm body.
- **return**: pops frames. `Update` memoizes the cell and resumes its caller;
  `Case` dispatches on the returned WHNF value; `Apply` binds and enters the
  returned closure; `Prim` continues its argument demand.
- **effect / foreign / higher-order primitive**: these are `Prim` operations.
  Where a primitive calls back into a language closure (list traversal in
  `map`/`filter`/`foldl`/`concatMap`, `arrayAccum`, STM `orElse`/`atomically`,
  stream handlers), it returns a machine request to enter that closure and
  pushes a continuation frame; it must not recursively call the machine. List
  traversals over cons chains may be expressed in the language instead, so
  their recursion runs on the explicit frame stack.

All current recursive entry points (`run_call`, `force`, `apply_callable`,
`exec_value_call_builtin`, `exec_effect`, `call_closure_*`) become machine
steps or frame transitions. The native Rust stack depth becomes constant in
the depth of the source program. In `Realtime`, recursion is rejected at
compile time so the explicit stack still has a static bound; in `Complete` it
grows with the computation, like the arena.

### 3. Buffers

Buffer operands are ordinary atoms forced before the `Prim` executes. There is
no `buffer_page` demand point in lowering or in the instruction stream: the
`Prim` operation receives WHNF `Value::Buffer` values. The five buffer
instruction variants and their duplicated interpreter arms collapse into the
buffer `Op` operations dispatched by the same `Prim` executor.

## Non-goals

- No change to the value representation, ownership/RC rules, arena, regions,
  and Haskell 2010 semantics.
- No new language surface and no parser/AST changes.
- No runtime dictionary implementation (already compile-time).
- No native code generation; the explicit frame stack is the interpreter's
  call stack.

## Acceptance

1. `ValueInstr` and `ValueTerm` no longer exist; the value track has one
   statement form and one `Op` table.
2. No `ValueForce`, per-operation instruction variants, or `buffer_page`
   demand function remain.
3. A deep non-tail fold/application over a 1000-element list runs with native
   stack depth O(1) (verified under a small stack, e.g. the existing debug
   `array_from_assocs_wide_range_with_few_assocs_builds_cheaply` test without
   `RUST_MIN_STACK`).
4. The release gate stays green:
   `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp
   --no-fail-fast --lib` and `cargo test -p rill-core --lib`.
5. Tests that inspected old instruction spellings are migrated to assert the
   new semantic shape (`Rhs::Prim(Op::…)`, `Rhs::Closure`, `Case`, etc.).
