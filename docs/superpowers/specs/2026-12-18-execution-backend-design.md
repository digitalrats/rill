# rill-lang: new execution system (explicit-frame interpreter now, Cranelift JIT later)

Date: 2026-12-18
Status: in progress; Tasks 1-6 of the unified builtin/foreign path are implemented (see 2026-12-20-stg-unified-builtins-design.md), STG-only cutover and Cranelift JIT pending
Branch: `feature/rill-lang-haskell2010-conformance`

## Context

The current executor (`rill-lang/src/backend/interp.rs`, ~10k lines) is a
recursive native-stack interpreter: `run_call`, `force`, `apply_callable`,
`exec_value_call_builtin` and `exec_effect` call each other recursively. It
overflows the native stack on deep folds and has accumulated many
situation-specific helpers and a monolithic `exec_value_call_builtin`.

The value-track IR is already STG-like: a body is a block graph whose only
statement is `Stmt::Let { dst, rhs }` with `Rhs::{Atom, Con, Closure, Prim}`,
control is `Term::{Jump, Case, Halt}`, and every operation kind is data in
`Op` (including `Op::Builtin(ValueBuiltinOp)` and `Op::Effect(ValueEffectOp)`).

The long-term goal is a Cranelift JIT. The user has decided to build a NEW
execution system as a separate path: an explicit-frame interpreter first,
structured so that the JIT can later compile the same blocks and call the same
runtime operation functions without reimplementing semantics.

## Goals

- A new interpreter with explicit frames and a trampoline loop; no recursive
  machine helpers between language calls.
- Semantics of operations live in a reusable runtime layer, separate from the
  interpreter's scheduling. The JIT later calls the same runtime functions.
- `State#` is an ordinary runtime value. `ST` works because `State#` is a
  token value; `IO` works because `main :: IO t` is an ordinary function
  `State# World -> (State# World, t)` and applying it to the world is an
  ordinary call. No interpreter special case for IO.
- A minimal, explicit API:
  - `eval(ir, state, name) -> Result<ArenaRef, Fault>` — evaluate the named
    top-level binding to a value (there is no separate "entry track" concept;
    the name is passed explicitly).
  - running `main :: IO t` against the world is a separate operation on the
    evaluated action.
- `TestRunner` as a form outside `ProgramRunner`: compile a test expression,
  run it through the new interpreter, keep the heap alive after the run, and
  expose:
  - `result() -> Option<ArenaRef>`;
  - `materialize(r: ArenaRef) -> Result<MaterializedValue<T>, Fault>` — obtain
    an owned value from an arbitrary arena ref.
- `WorldState` is only external-world effect state (streams, console, builtins,
  params, STM store, forks). VM state (`Machine`) and memory (`Heap`) stay
  separate. `main`, `io_result`, `result()` are not fields of `WorldState`.
- No `unsafe` in `rill-lang` for the interpreter path; the JIT is expected to
  live in a separate crate (or a localized module) with its own policy.

## Non-goals

- No language surface, parser or AST changes; no semantic change from Haskell
  2010.
- No replacing the existing `ProgramRunner` / old `interp.rs` in the first
  step. The new path runs in parallel until it reaches parity; the old
  interpreter stays as reference/fallback.
- No threads (`forkIO` scheduling) or new stream API work.
- No JIT implementation in the first step, but the runtime split is designed
  for it.
- No specialized buffer operation or buffer-only shortcut; buffers are ordinary
  values and `Op::Buffer*`/`Op::Builtin` operations handle them through the
  same runtime layer.

## Design

### 1. State split

Three separate pieces of state, all owned by the execution context (or the
runner):

- **`Heap<T, BUF>`** — memory manager: `arena`, `pages` (PageSource),
  `page_pool`, `block_len`, ST regions (`regions`, `region_ids`,
  `next_region`), ST cells (`st_cells`), and the `State#` world token storage.
  It stays alive after `TestRunner` completes so tests can inspect values.
- **`Machine`** — execution state of the value-track machine: value registers,
  register watermark, fragment capture cells, deferred drops, latched fault,
  retry flag, and the explicit frame stack (`frames: Vec<Frame>`).
- **`WorldState`** — external-world effect state only: stream table, captured
  stdout/stderr, builtin instances, parameters, STM transaction log and store,
  fork queue, configuration.

The `State#` token is an ordinary arena value (an opaque handle carrying the
region/world identity for the runtime's internal use). `ST s a` and `IO a` are
ordinary closures/values; `runST` and applying `main` to the world are ordinary
calls into runtime operations.

### 2. Runtime layer (`backend/runtime.rs` or equivalent)

Every `Op` is executed by one runtime function with a uniform result:

```rust
enum Step {
    Value(ArenaRef),        // operation completed with a value
    Enter(ArenaRef),        // needs the machine to enter a closure/thunk
    Fault(Fault),
}
```

Runtime functions operate on `(&Ir, &mut Heap, &mut Machine, &mut WorldState)`
or a smaller context struct. They never call the machine recursively: when an
operation needs a language closure (`map`, `filter`, `concatMap`,
`arrayAccum`, ST/IO continuations, higher-order effects), it returns a
continuation description (`Step::Enter` or a `Prim` continuation payload) and
the machine resumes it through a frame.

This layer is the contract the Cranelift backend will call as external
functions later. The interpreter only schedules blocks/frames; the JIT emits
calls to the same functions for primitive operations and may inline hot pure
operations later.

### 3. Machine

One trampoline loop over an explicit `Vec<Frame>`:

```rust
enum FrameKind {
    Update { cell: ArenaRef },                 // memoize thunk result
    Case { scrut: Atom, alts: Vec<Alt>, base: usize },
    Apply { arg: Option<ArenaRef>, base: usize },
    Prim { op: Op, args: Vec<ArenaRef>, base: usize }, // resume a primitive
    Continue { dst: Option<usize>, base: usize },      // return to caller frame
}
```

Transitions:

- `eval`/entry enters a fragment at a base register offset; executing a block
  runs its `Stmt`s and follows `Term::{Jump, Case, Halt}`. `Halt` returns the
  machine's held value to the top frame.
- `Op::Apply`: if the callee is a lazy closure, it builds a thunk and binds
  it; if eager, it enters the fragment with a `Continue` frame. Thunk forcing
  marks the cell `Forcing`, pushes an `Update` frame, and enters the body.
- `Case`: forces the scrutinee (entering a thunk if needed), then dispatches
  on the constructor tag.
- Primitive callbacks push a `Prim` continuation frame and return `Enter` for
  the closure; the loop resumes the primitive when the value comes back.
- Faults (`Op::Fault`, non-exhaustive match, array hole, exhaustion) unwind the
  frame stack once, releasing fragment registers/cells/drops exactly once;
  `Retry` is a control signal for the transaction driver, not a fault.

### 4. Public API

- `eval(ir, heap/machine/world, name) -> Result<ArenaRef, Fault>` evaluates the
  named binding to a value. The result is an `ArenaRef` valid in the live heap.
- Applying `main :: IO t` to the world is a separate operation
  (`run_io(ir, ..., action_ref) -> Result<MaterializedValue<T>, Fault>`): it
  enters the IO region, applies the action to the world token, materializes the
  payload before closing the region, and returns it as an owned value.
- `TestRunner` (outside `ProgramRunner`):
  - compiles a test expression (`compile_eval`-like surface) and runs it
    through the new interpreter;
  - keeps the heap alive after the run;
  - exposes `result() -> Option<ArenaRef>` and
    `materialize(r) -> Result<MaterializedValue<T>, Fault>`.
- `MaterializedValue<T>` is an owned, arena-independent value:
  `Int(i64)`, `Double(f64)`, `Char(u32)`, `Bytes(Vec<u8>)`, `Sum(u32, Vec<...>)`,
  `Nil`, `Cons(Box<...>, Box<...>)`, `Map`, `Set`, `Array`, `Buffer(Vec<T>)`,
  `Unit`, `Bottom`. Materialization forces the given ref to WHNF through the
  machine and deep-copies the reachable graph; it does not keep `ArenaRef`s.

### 5. JIT path (future)

A Cranelift crate compiles each `FragmentIr` block graph into a native
function using the same runtime functions for `Op`s. `State#`/closures are
ordinary values; `main world` is an ordinary call. The explicit-frame
interpreter remains available as a reference and as a fallback for fragments
not yet JIT-compiled. JIT lives outside `rill-lang`'s `#![deny(unsafe_code)]`
or in a localized module with its own safety boundary.

## Unified generalized operation and FFI-like builtins

The new execution system does not keep the old families of operations
(`ValueBuiltinOp`, `ValueEffectOp`, `PrimOp::Value` vs `PrimOp::Effect`,
`Rhs::Con`/`Rhs::Closure` as separate statement shapes). Everything is one
operation form and one table:

- One statement: `Stmt::Let { dst: Option<Reg>, op: Op, args: Vec<Atom> }`
  (or `Rhs::Prim { op, args }` with `Rhs::Atom` for literals/registers).
  `Atom` is a register or an existing `#`-type literal (`Int#`, `Double#`,
  `Char#`, `ByteArray#`).
- One `Op` table: constructors, closures, built-in functions (`__add_int`,
  `map`, `length`, `arrayElems`, ...), ST/IO/STM/stream/buffer operations,
  and user/host `foreign` declarations are all entries in one operation
  table, reached through a generalized FFI-like call operation.
- Machine intrinsics remain only for control and representation plumbing:
  `Apply`, `Case`/`Halt`, entering a closure/thunk and memoization,
  `Move`/`Drop`, `Project`/`UpdateField`/`Unwrap`, and cell ops
  (`BindCell`/`ReadCell`/`WriteCell`).

### FFI-like mechanism for constructors and functions

A generalized FFI-like mechanism must support BOTH:

1. **functions** — callable values with value arguments (including buffers);
2. **constructors** — user-declared (and built-in) constructors whose
   implementation lives in the host/runtime.

The language already declares primitives through `Decl::Foreign` with a
signature and a `ForeignBody` (`Host { symbol }` or `Primitive(op)`). The new
system unifies this: a primitive/constructor declaration names a symbol; the
runtime has ONE registry `symbol -> function` with a uniform calling
convention (`ctx`, argument values, result value / request to enter a closure
/ fault). Lowering emits the generalized call operation with the resolved
symbol/operation id. Built-in operations and host factories register in the
same registry under the same rule.

The reason constructors are included: algorithms from `rill-core-dsp`
(implementing `Algorithm<T>`) can be exposed as user constructors (for
example a value constructor for an algorithm instance) — and with the
`?<name>` extension (dynamic parameters read from the world at execution time)
they can be given their parameters. Formally the algorithm then remains a
PURE VALUE: `FixedBuffer -> FixedBuffer` is an ordinary arrow, the algorithm
is an ordinary constructor/function value, and `?name` is an ordinary
parameter read passed as an argument to it (not a special operation and not
an imperative mutation).

The JIT later calls the same registry entries by function pointer; hot
operations can be inlined as intrinsics later, but the semantic table is the
registry.

## Constraints

- `#![deny(unsafe_code)]` stays in `rill-lang`.
- No implicit scalar/buffer coercion; buffers are values, not scalars.
- All tests must keep passing on the old path until the new path is switched;
  new-path tests are added separately.
- Documentation and comments in English.

## Open points left to the builder

- Exact module layout of the new backend and the shared runtime context struct.
- How `TestRunner` is exposed in tests (new helper module vs. test-support
  feature).
- How the old `interp.rs` helpers are shared during migration (duplication
  until parity vs. extracting runtime functions first).
