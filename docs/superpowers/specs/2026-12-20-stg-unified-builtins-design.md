# rill-lang: STG unified builtin/foreign path and explicit state values

Date: 2026-12-20
Status: implemented through Task 6 (2026-12-23); Tasks 7-8 (arrays over registry, executable/meta split and legacy executor removal) pending
Branch: `feature/rill-lang-haskell2010-conformance`

## Implementation status (2026-12-23)

Tasks 1-6 are implemented on `feature/rill-lang-haskell2010-conformance`:

- The symbol registry (`backend/registry.rs`) dispatches compiler builtins and
  host entries through one `PrimResult::{Value, Fault}` leaf protocol; the
  capability class is `Capabilities::{Pure, Env}` shared with the public FFI
  API (`ffi::{HostCall, HostArg, HostResult, WorldIo}`).
- `ForeignRegistry` exposes `register_fn`/`register_fn_with_capabilities` and
  `register_ctor`; `register_block` remains as a compatibility constructor that
  is itself an Env host entry. Host results can be scalars, buffers, opaque
  Rust-owned resources (`Value::HostOpaque`, released with its arena slot) or
  first-class `Value::Builtin` block algorithms applied to buffers.
- Foreign declarations lower as ordinary closures over builtin fragments and
  `Op::Apply` chains; `BuiltinSpec`, `Ir::builtins`, `Op::CreateBuiltin` and
  `Op::CallForeign` are gone.
- `State#` is an explicit value threaded through unboxed tuples; `forkIO`
  materializes its action into an owned image and runs it in a child world
  (distinct world moniker, heap, machine, root region, stream/console/params
  copy) inside the same singleton `Vm`, with only the STM store shared. The
  old arena-ref fork queue is removed.
- The legacy operation enum bridge (`ValueBuiltinOp`, `ValueEffectOp`,
  `PrimOp`, `Prim`, `Op::Builtin`/`Op::Effect`) and the recursive interpreter
  remain until Task 8, where the STG machine reaches full parity and replaces
  them.

## Context

The STG initiative (core IR, explicit-frame machine) was started with a clear
goal: **maximally simplify the virtual machine, the AST and the IR**. The
design of 2026-12-18 (`docs/superpowers/specs/2026-12-18-execution-backend-design.md`)
already names the target shape: one statement form, one call operation, one
function table, `State#` as an ordinary runtime value, and one FFI-like
registry for constructors/functions.

The code has not reached that shape yet. Instead it carries several parallel
operation tables:

* `ValueBuiltinOp` (85 variants) and `ValueEffectOp` (31 variants) in
  `rill-lang/src/ir.rs`, with `of_name`, `arity`, `operand_arity`,
  `effect_op_of`, `all_for_test`.
* `PrimOp::{Value(ValueBuiltinOp), Effect(ValueEffectOp)}` in
  `rill-lang/src/arena.rs` for first-class builtin callables.
* `Prim` (131 variants) in `rill-lang/src/backend/stg/ir.rs`, with
  `from_builtin`, `from_effect`, `symbol`, `arity`, and a mostly-unimplemented
  `prim::run`; `FuncKind::{Prim, Ctor, Closure, Host}` still separates
  builtins from host entries.
* `Op::{Builtin, Effect, CreateBuiltinCallable, CallForeign, CreateBuiltin}`
  in `rill-lang/src/ir.rs`, plus op-level semantic operations (`Compare`,
  `Fault`, `StringLit`, `IntegerLit`, `BufferUn/Bin/Const/Fill/Scan`, …).
* `FragmentBody::Builtin { op: ValueBuiltinOp, arity }` exists but is never
  constructed; `CoreBody::Prim { prim, arity }` still carries a `Prim`.
* `ForeignBody::{Host { symbol }, Primitive(ValueBuiltinOp)}` in
  `rill-lang/src/ast.rs`; compiler declarations in
  `rill-lang/src/types/compiler.rs` are built from `ValueBuiltinOp::of_name`.
* `Value::{BuiltinCallable { op: PrimOp, … }, StgPrim { func: FuncId, … }}`
  plus a legacy recursive interpreter (`backend/interp.rs`) and the STG
  runtime (`backend/stg/*`) with separate dispatch code for the same
  operations.

The GHC-representation array design
(`docs/superpowers/specs/2026-12-19-ghc-array-representation-design.md`) then
asks for eight hidden array primitives (`__new_array`, `__read_array`, …) and
six hidden array types over `Array#`/`MutableArray#`/unboxed tuples. Adding
them as new `ValueBuiltinOp`/`EffectOp`/`Prim` variants would deepen exactly
the debt that the STG initiative exists to remove.

A second gap is state. `State# s` is documented in places as an "ordering
token", and `exec_effect` (`backend/interp.rs`) falls back to
`heap.region_ids.last()` / `WORLD_TOKEN` when its `state` argument is absent.
That is wrong on both counts:

* In GHC and in rill, `State# s` is not a marker and does not order anything:
  ordering comes from the `Monad` bind definition (the continuation receives
  the state returned by the first action). `State# s` is the **captured hidden
  state** itself (state capture); the phantom `s` names it. For `ST s` it is
  the region state (cells, pages, streams, instances); for `IO` (`State# World`)
  it is the world state (streams, console, STM store, fork queue, parameters,
  builtin instances). The situation that "world only starts the computation
  and the state is global" is a GHC RTS implementation choice that relies on
  one-program-per-process and an RTS tolerant to concurrent resource access;
  in rill, an embedded language, it is more useful to encapsulate everything
  in the world value. A per-thread copy of the world for child threads is then
  cheap and safe, with only explicitly shared parts behind `Arc`.
* `ST` region state and `World` state are different entities by nature
  (fresh/scoped/parameterised by `s` vs one long-lived world; different
  ownership and isolation rules). They share only the calling convention: a
  function that may change hidden state takes `State#` as an argument and
  returns it in its result. What remains for a "canonical" operation is not
  an opcode but a signature containing `State#`.

Finally, builtin functions are ordinary Rust code. Everything Rust can do is
available to a builtin; access to rill-managed resources (memory: arena,
`PagePool`/pages; I/O: streams, console; world/state; parameters) is part of
the builtin/foreign API (an explicit env/capability context passed to the
entry), not a global. A builtin that owns its own Rust memory (off-rill-heap,
for example a `Vec`/page slab/allocator) returns an opaque handle/value and
is freed by Rust `Drop` when the handle dies.

## Goals

- **One operation model.** Every builtin, language primitive and host foreign
  function is an entry in one symbol-keyed registry with uniform metadata
  (`symbol`, `arity`, capability class) and one call result protocol. Calls
  are ordinary function applications (`Apply`); there is no `Effect` opcode.
- **AST simplification.** `ForeignBody` has one variant carrying a symbol.
  Primitive declarations are ordinary `Decl::Foreign` with a declared
  signature; the signature is the only source of typing (no
  `ValueBuiltinOp::of_name` / hand-written type tables).
- **IR / STG simplification.** No operation enums in IR or the core function
  table. A builtin reference is a symbol/index table entry; invocations are
  applications. The machine keeps only control/representation intrinsics.
- **State as value.** State-taking operations are ordinary builtins whose
  declared signature has `State#` in its arguments/result (`(# State# s, a #)`).
  `runST`/`runSTArray`/`run_io` create the state, apply the action closure,
  read the result, and close the state; region escape is a type error. No
  ambient-state fallback.
- **Env via the builtin/foreign API.** Registry entries receive an explicit
  env/capability context (memory/page pool, I/O streams/console, parameters)
  according to their capability class; pure entries receive no I/O/state
  access. Rust-owned resources (including off-rill-heap memory) are allowed
  and owned through handles/`Drop`.
- **Arrays fit the same model.** The eight hidden array primitives are
  registry symbols with `Int#`/`State#`/`Array#`/`(# ... #)` signatures; no
  new machine instruction or operation variant is introduced.
- **Delete the parallel tables.** `ValueBuiltinOp`, `ValueEffectOp`,
  `Prim`, `PrimOp`, `Op::Builtin`, `Op::Effect`, `Op::CreateBuiltinCallable`,
  `Op::CallForeign`, `Op::CreateBuiltin`, `FragmentBody::Builtin { op, .. }`,
  `exec_effect` special handling, `finish_st_effect`/`finish_stm`/`finish_io`
  and the legacy lowering tables (`value_builtin_from`,
  `value_builtin_ty_from`, `is_collection_op`) are removed.
- **Executable program vs compile metadata.** `Ir` currently mixes the
  executable image with compiler-only context; the target artifact separates
  them: `CoreProgram` (function table, declarations, fragments, machine-derived
  flags) is the executable program, and `CompileMeta` (module identity, name
  table, exports, parameters, layout/sizing, builtin specs, compiler-only
  dictionary descriptors/gaps) is the compilation context. `compile()` returns
  both; no compiler-only table is part of the runtime image. Dictionary
  planning is a compiler decision and never a runtime value.
- **Final state: the legacy interpreter is completely removed.** The end goal
  is `backend/interp.rs` (the recursive native-stack interpreter),
  `backend/stg/translate.rs::from_ir` and the mixed `Ir` deleted, with the STG
  explicit-frame machine as the only executor. Removal is allowed only at
  **full functional parity**: every current operation — `ProgramRunner`
  (`main :: IO t`, console capture, repeated runs), value evaluation
  (`compile_eval`/`test_eval`, test support), `TestRunner`, closure-applying
  operations (`map`/`filter`/`concatMap`/`modifySTRef`/`atomically`/`orElse`/
  streams) through frames and language definitions, deep folds and wide arrays
  on O(1) native stack, `forkIO` world-copy with shared STM, ST region
  isolation/escape, arrays/buffers, host FFI and dictionaries/typeclasses —
  must behave identically on the STG machine.
  No suite, test or capability may be dropped or left on a legacy-only path.

## Non-goals

- No change to Haskell 2010 conformance, rank-N polymorphism, lexer/parser
  rules (`#` stays rejected in source text; no `#` names in text modules).
- No switch of `ProgramRunner`/`test_eval` to the STG backend until Tasks 1–7
  reach parity; the legacy interpreter stays as a second executor during
  migration, but it uses the same symbol registry, so the switch is mechanical
  and no op enum survives. Task 8 then makes the STG machine the only
  executor, separates `CoreProgram` (code) from `CompileMeta` (compile
  context), and deletes legacy `Ir`/`backend/interp.rs`.
- No real OS-thread scheduler; fork/thread work here is limited to the data
  model (child world copies over shared `Arc` parts) and existing fork
  semantics.
- No `IOArray`/`MArray`/`IArray` hierarchy, no new primitive classes.
- No specialized array/buffer/state instructions; no runtime dictionaries.
- No change to buffer value semantics (`FixedBuffer` stays `PagePool`-backed,
  no implicit scalar↔buffer coercion).

## Design

### 1. One symbol-keyed operation registry

The canonical table is a Rust module `backend/registry.rs` (the exact name is
an implementation detail; the contract is the symbol + metadata + invoke
function):

```rust
pub(crate) struct BuiltinMeta {
    pub symbol: &'static str,
    /// Capability class: pure entries receive no env/state access; env entries
    /// receive the explicit capability context (memory/io/params/state).
    pub capabilities: Capabilities, // Pure | Env
}

pub(crate) enum OpOutcome { // implemented as `PrimResult`
    Value(ArenaRef),
    Fault(Fault),
}
```

- Compiler builtins are registered by a single declarative list
  (`builtins! { ... }` or equivalent) that generates both metadata lookup and
  the generic `invoke(symbol, vm, args) -> OpOutcome` dispatch. One entry, one
  place for capabilities; no name enum. Arity is a property of the declared
  signature (`Decl::Foreign.sig`) and of the fragment's type (`FragmentIr.ty`
  remaining arrows), never stored in `BuiltinMeta` or in a fragment body.
- Host entries live in `ForeignRegistry<T>` (`src/ffi.rs`) under the same
  metadata shape and call convention. The unified lookup is:
  1. static compiler builtin table (symbols defined by rill itself);
  2. host `ForeignRegistry` entries (symbols registered by the embedding
     application), including constructors and host functions that return
     values or `Builtin` instances.
  There is one `OpOutcome` protocol for both; `FuncKind::Host` and
  `FuncKind::Prim` collapse into one `FuncKind::Builtin { symbol }`.
- **A registry entry is a leaf operation** over already-evaluated values: it
  returns a value (possibly a thunk/closure value or a primitive handle) or a
  fault. It never invokes a language closure synchronously and never resumes a
  Rust frame later. `OpOutcome`/`PrimResult` therefore has exactly two
  variants, `Value` and `Fault`; `PrimResult::Callback`/`Force`,
  `CallbackState`, `resume_callback` and `Cont::Prim` are deleted and must not
  be reintroduced in any form.

### 1a. How STG enters closures without callbacks

GHC STG has no host callback protocol. Closure-entering operations work in one
of three ways, and rill's STG machine follows the same model:

1. **Leaf primops.** Primops (`+#`, `newMutVar#`, `readMutVar#`, `writeMutVar#`,
   `indexArray#`, `writeArray#`, …) operate on unlifted / already-evaluated
   values and never call a Haskell closure. Everything that applies a user
   function (`map`, `filter`, `>>=`, `foldr`, `modifySTRef`) is ordinary
   library code compiled into the program, not an RTS function calling a
   closure.
2. **Frame-pushing primops jump instead of calling.** The few primops that must
   enter a closure (`catch#`, `mask#`, `atomically#`, `runRW#`) do not call it
   like a C function. They push a continuation frame on the STG stack (an info
   table / return point), tail-jump into the closure, and the STG return
   convention pops the top frame and jumps to its continuation code. No host
   stack frame waits for a result; the RTS state lives in the machine, not on
   the C stack.
3. **Unwind signals return to a frame.** `raise#`/`retry#`-style operations
   propagate through the frame stack to a handler frame (`Fault::Retry`,
   `Fault::NonExhaustive` are rill's analog).

The rill STG equivalent, with no new STG instruction and no callback:

- A closure-applying operation is expressed either as **language text** (Prelude
  / `RLC.Internal.ST` / `Data.Array` definitions, which compile to `Blocks`
  fragments over leaf builtins and ordinary `Apply`/`Case`/`Jump`) or as a
  **`Blocks` fragment / function-table entry** composed over existing
  fragments. Examples: `modifySTRef r f = readSTRef r >>= \x -> writeSTRef r (f x)`;
  `runST` applies the `ST` action with ordinary `Apply` and projects the
  unboxed pair with ordinary `Case`.
- If an operation must bracket a closure application (open/close a region,
  commit a transaction), the continuation lives in the machine's explicit
  frame stack — a `Cont`/`Frame` whose return target is a fragment or
  function-table entry — and the transition into the closure is a jump. There
  is never a Rust builtin holding a host frame while the machine runs.
- Old-engine "primitives" that are absent from STG are implemented as registry
  builtin **functions** (leaf ops over evaluated values) or as language/`Blocks`
  definitions — never as new STG instructions. The machine intrinsic set stays
  fixed and minimal (see §3).
- The registry is the single source of `capabilities`; `demand_mask` reads
  `BuiltinMeta` rather than variant tables.

### 2. AST: `Decl::Foreign` carries only a symbol

`ForeignBody` becomes:

```rust
pub enum ForeignBody {
    /// A symbol resolved in the unified registry (compiler builtin or host
    /// entry). The declaration's `sig` is the language-visible type.
    Host { symbol: String },
}
```

- The parser already produces `Host { symbol }` (an omitted symbol defaults to
  the declared name); `Primitive(ValueBuiltinOp)` is deleted.
- Compiler-owned primitive declarations (`__add_int`, `__show_int`, `__gcd`,
  `__fault`, `__ratio_percent`, buffer/array primitives, ST/IO/STM primitives,
  eight `__*` array primitives) are `Decl::Foreign { name, sig, body: Host {
  symbol: name } }` assembled in Rust (`RLC.base`, `RLC.Internal.ST`,
  `RLC.prim`). No AST variant names an operation.
- `TypeEnv::builtin_decl` / `value_decl` / `builtin_sig` keep working: a
  declared primitive's type is its declared `sig`. The inference special case
  `ValueBuiltinOp::of_name(name).is_some() && builtin_decl(…)` (`types/infer.rs`)
  is replaced by the declared-signature check alone.
- `lower.rs`'s legacy name tables (`value_builtin_from`, `value_builtin_ty_from`,
  `is_collection_op`) are deleted once every primitive is a registry symbol
  with a declared signature. During migration a temporary `legacy_op(symbol)`
  bridge maps an unmigrated symbol name to its old enum variant; it is
  removed family by family and must be gone before this plan ends.

### 3. IR and STG core: one call, one function table

- A BINDING to a builtin is an ordinary closure over a builtin fragment:
  `FragmentBody::Builtin { symbol }` and its STG counterpart
  `CoreBody::Builtin { symbol }`. The arity/saturation is read from the
  declaration (`Decl::Foreign.sig`) and the fragment's own type
  (`FragmentIr.ty`, remaining arrows) — never stored in the fragment, the
  registry metadata, or a function table. There is no `Ir::builtin_table`,
  `BuiltinDesc`, or `Op::BuiltinValue`: lowering emits `Rhs::Closure {
  fragment: builtin_fragment, captures: [] }` and applies it with the same
  unary `Op::Apply` chain as any other function. `Op::Builtin`, `Op::Effect`
  and `Op::CreateBuiltinCallable` disappear. (The old host recipe table
  `Ir::builtins: Vec<BuiltinSpec>` is migrated to the host registry in the
  host-FFI task and removed.)
- `CoreProgram`'s function table is the single operation table:
  `FuncKind::{ Closure { fragment, lazy }, Builtin { symbol } }` (host and
  compiler entries share `Builtin`; the registry decides where the symbol is
  found), with `FuncDef { name, arity, kind }`. `CoreBody::Prim` is replaced by
  `CoreBody::Builtin { symbol }`. The temporary `FuncKind::Prim(Prim)` bridge
  is deleted with the `Prim` enum.
- Translation maps `Rhs::Closure` over a builtin fragment to a `FuncDef` whose
  `FuncKind` is `Closure` (the fragment's body is `CoreBody::Builtin { symbol }`);
  `Op::Apply` stays an `Apply` intrinsic; closures are `Closure` entries.
  Saturation in the machine calls `registry::invoke(symbol, ProgramView::Core(prog),
  vm, args)` when the closure's accumulated argument count reaches the
  fragment's arrow count.
- First-class builtin values are ordinary callables carrying a builtin fragment
  and an accumulated argument record. The legacy backend's
  `Value::BuiltinCallable` stores the symbol (resolved through the registry)
  instead of `PrimOp`; the STG backend's `Value::StgPrim` likewise carries the
  function-table entry. Merging the two callable value variants is a follow-up
  when the legacy interpreter is removed; no op enum exists in either.
- Value constructors and literals stay representation-level:
  * `Atom::Lit` carries only unboxed payloads (`Int#`, `Double#`, `Char#`,
    `ByteArray#`); `StringLit`/`IntegerLit` ops are lowered to constructor
    applications over char/bytes literals (a `[Char]` chain or `IS`/`IP`/`IN`).
  * `:` and `[]` are ordinary builtin-function fragments whose bodies build
    `Value::Cons` / `Value::Nil` (no `CtorKind::LazyCons` / dedicated list
    constructor form); an ADT constructor is a function whose body builds the
    representation (`Sum`), and newtype construction is identity.
  * Comparison/fault/buffer operations that were `Op` variants are registry
    symbols (`__cmp_eq`, … `__fault`, `__buffer_*`), or machine fault
    intrinsics for non-exhaustive match (`SetError`) and array hole
    (`ArrayHoleFault`), which produce no value.
  * Parameters: `?name` lowers to a registry symbol `__read_param` with the
    parameter name/index encoded in the symbol or passed as an argument (no
    intrinsic read).
- The final machine intrinsic set is:
  `Apply`, `Force`/`Demand`, `Case`/`Jump`/`Halt`, `Project`, `UpdateField`,
  `Unwrap`, `Move`/`Copy`/`Drop`, `BindCell`/`ReadCell`/`WriteCell`, and the two
  fault intrinsics. Everything else is a function-table entry.

### 3a. Compiler artifact: code vs metadata

`Ir` today carries both the executable image and compiler bookkeeping in one
struct. The target splits them:

```rust
pub struct CompiledModule {
    pub code: CoreProgram,   // executable: funcs, decls, fragments, machine flags
    pub meta: CompileMeta,   // compiler context
}
pub struct CompileMeta {
    pub module: ModuleId,
    pub names: Interner,
    pub exports: Vec<String>,
    pub params: Vec<ParamDef>,
    pub builtins: Vec<BuiltinSpec>, // deleted with Task 6
    pub layout: ValueLayout,
    pub num_value_regs: usize,
    pub max_call_regs: usize,
    pub num_buffers: usize,
    pub dicts: Vec<DictDesc>,       // compile-time only, for diagnostics/tests
    pub dict_gaps: Vec<DictGap>,    // compile-time only, for diagnostics
}
```

- `CoreProgram` holds only `funcs`, `decls`, `fragments`, `suspends_calls`,
  `array_hole_frag`; `param_names` moves to metadata/registry. No `dicts`,
  `dict_gaps`, `names`, `exports`, `params`, layout or `builtins` in the
  runtime image.
- Dictionary planning (`dicts::plan` → `DictDesc`/`DictGap`/`DictSlot`) stays a
  compiler decision: lowering uses it to choose method fragments and emits
  ordinary calls; the descriptors are reported on `CompileMeta` for
  diagnostics/tests only. `DictSlot`/`DictDesc` are removed from
  `arena.rs`/`prelude.rs`; no runtime `Value::Dictionary` exists (already
  deleted).
- Lowering targets `CoreProgram` directly; `stg::translate::from_ir` and the
  legacy recursive interpreter (`backend/interp.rs`) are deleted once
  `ProgramRunner`/`seat`/tests run on the STG machine.
- `compile_eval`/`test_eval` are test-only (`#[cfg(any(test,
  feature = "test-support"))]`) support, never a product API; they consume
  `CompiledModule`/`CoreProgram`.

### 4. State (`State#`) is a value, not an effect opcode

`State# s` is the captured hidden state (not a marker; not an ordering token).
The phantom `s` names a state; `State# World` is the world's state.

- `ST s a`, `IO a`, `STM a` remain newtypes over a state-passing function.
  The representation uses unboxed tuples (matching GHC):
  `newtype ST s a = ST (State# s -> (# State# s, a #))`,
  `newtype IO a = IO (State# World -> (# State# World, a #))`,
  `newtype STM a = STM (State# World -> (# State# World, a #))` (or over the
  transaction context; the hidden-state rule is the same). The Rust-built
  monad instances in `compiler.rs` (`st_family_instances`) pattern-match
  `Pattern::UnboxedTuple2` and thread the state explicitly. Ordering comes
  from `(>>=)` — the continuation receives the state returned by the first
  action — not from any token role.
- **World and Vm are different entities.** `Vm` is the singleton runtime /
  executor (code, heap/machine execution); a `World` is a separate state value.
  The world owns its root region and creates child regions on demand for nested
  IO actions, `runST`, and `atomically` attempts. `State# World` is the typed
  moniker of a world value (`WORLD_TOKEN` is the moniker of the root/current
  world), while `State# s` names a `s`-region; world monikers and region ids
  are distinct, kind-tagged spaces (no `0 == region_id` collision). A world
  and its regions are destroyed together; a child region is destroyed on its
  own return with its result escaped to the parent. IO actions may nest
  arbitrarily deep; the world's region stack is explicit and unbounded.
- State-taking builtins are hidden `Decl::Foreign` symbols with explicit
  signatures, for example:
  ```haskell
  __new_st_ref        :: forall s a. a -> State# s -> (# State# s, STRef s a #)
  __read_st_ref       :: forall s a. STRef s a -> State# s -> (# State# s, a #)
  __write_st_ref      :: forall s a. STRef s a -> a -> State# s -> (# State# s, () #)
  __modify_st_ref     :: forall s a. STRef s a -> (a -> a) -> State# s -> (# State# s, () #)
  __run_st            :: forall s a. (State# s -> (# State# s, a #)) -> a
  __stream_write      :: forall a. Maybe a -> OutputStream a -> State# World -> (# State# World, () #)
  __stream_read       :: forall a. InputStream a -> State# World -> (# State# World, Maybe a #)
  __new_t_var         :: forall a. a -> State# World -> (# State# World, TVar a #)
  __read_t_var        :: forall a. TVar a -> State# World -> (# State# World, a #)
  __write_t_var       :: forall a. TVar a -> a -> State# World -> (# State# World, () #)
  __atomically        :: forall a. STM a -> State# World -> (# State# World, a #)
  __retry             :: forall a. STM a
  __fork_io           :: IO () -> State# World -> (# State# World, () #)
  ```
  (Exact type spellings follow the existing `RLC.Internal.ST`/`RLC.base`
  vocabulary; `STRef`/`STArray`/`Stream` handles are inside the state object
  and carry the same `s`/`World` parameter.)
- Public library names (`newSTRef`, `readSTRef`, `writeSTRef`, `modifySTRef`,
  `runST`, `runSTArray`, `write`, `read`, `atEOF`, `unRead`, `peek`,
  `writeTo`, `connect`, `connectTo`, `supply`, `supplyTo`, `fromList`,
  `toList`, `outputToList`, `writeList`, `chunkList`, `chunkListWith`,
  `concatLists`, `concatInputStreams`, `appendInputStream`, `listOutputStream`,
  `nullInput`, `nullOutput`, `lockingInputStream`, `lockingOutputStream`,
  `atomically`, `retry`, `orElse`, `forkIO`, TVar
  operations, `makeInputStream`/`makeOutputStream`) are text/Rust library
  wrappers over these symbols (ordinary functions of `ST`/`IO`/`STM` records);
  they are not lowering special cases and have no `Op::Effect` path.
- `runST` is a library wrapper over leaf state builtins and ordinary
  application/case — never a callback:
  1. a leaf builtin creates a fresh region state and returns its `State# s`
     value (an opaque region handle); the state is a value, not ambient
     runtime state;
  2. applying the `ST` action (which is `State# s -> (# State# s, a #)` after
     newtype erasure) to that value is ordinary `Apply`;
  3. reading `(# State# s, a #)` is ordinary `Case`/projection;
  4. a leaf builtin (or a machine continuation frame at the region boundary)
     retags/escapes the payload to the enclosing state and releases the region
     state (arena-tagged slots, cells, streams, instances, pages).
  This is the GHC `runRW#` shape: entering the closure is a jump/`Apply` with a
  continuation on the machine's explicit frame stack, not a Rust function
  waiting for the closure's result. No `PrimResult::Callback`/`CallbackState`
  exists. `runSTArray` is a library wrapper over `runST` + freeze (array plan).
  `run_io`/`main` is the same for `State# World`: create/obtain the world state
  value, apply the `IO` action via ordinary application, project the pair; the
  world state is owned by the world/runner and persists across runs.
- Every closure-applying ST/IO/STM/stream operation (`modifySTRef`,
  `modifyArray`, `atomically`, `orElse`, stream `read`/`write`/`connect`,
  `makeInputStream`/`makeOutputStream`) is written as language/Rust-built
  library code over the leaf state builtins and ordinary `Apply`/`Case`/`Jump`
  (or a `Blocks` fragment), not as a Rust builtin that calls a closure.
- **No ambient state.** `exec_effect`'s fallback to `heap.region_ids.last()`
  or `WORLD_TOKEN` and `state: Option<ArenaRef>` are removed. A state-taking
  builtin receives its state from its `State#` argument (or, for `__run_st` /
  world creation, creates it). A handle (`STRef`, `STArray`, `MutableArray#`,
  stream handle, `TVar`) belongs to a state object; operations check ownership
  against the passed state (runtime tag/id check), not against "current
  region".
- **ST vs World vs STM.** They remain separate entities:
  * ST region: fresh, scoped, parameterised by `s`, allocated by `__run_st`,
    destroyed when it returns; holds region cells/streams/pages/instances; `s`
    cannot escape (type system, rank-N region rule).
  * World: created/seated with the runner, long-lived; holds stream table and
    console, `StmStore`/transaction log, fork queue, parameters, builtin
    instances, world pages; no phantom parameter; `State# World`.
  * STM: transactional discipline over the world (read versions/write log/
    commit/abort/retry/orElse), not a third state kind; it is implemented as
    builtins operating on the world/transaction state.
  * What is common is only the calling convention (state is an argument and a
    result component; a function is state-capable iff its type mentions
    `State#`/`ST`/`IO`/`STM`). The state object implementations stay distinct.

### 5. Rust builtin/foreign API: env, capabilities, owned resources

- Registry entries receive `&mut Vm<T, BUF>` in the current implementation;
  the stable API exposes an explicit capability context instead of letting a
  pure builtin arbitrarily reach the whole world. `BuiltinCtx` provides:
  * `memory`: page/pool allocation for `FixedBuffer`/region-owned storage,
    plus access to the arena for creating/reading values;
  * `io`: stream table and console access for IO/stream builtins;
  * `params`: read-only parameter snapshot for parameterized builtins/host
    functions;
  * `state`: typed access to the state object named by the `State#` argument
    for state-taking builtins.
  A pure entry gets no `io`/`world`/state capability; an env entry gets only
  the capabilities its class declares. Registry metadata records the class.
- Host API: `ForeignRegistry<T>` gains one registration shape for functions
  and constructors:
  ```rust
  pub fn register_fn(&mut self, symbol: impl Into<String>, arity: usize,
      f: impl Fn(HostCall<'_, T>) -> Result<HostResult<T>, Fault> + Send + Sync + 'static);
  ```
  `HostCall` carries evaluated arguments, `params`, page-pool capability (and
  `io` for capability-declared entries); `HostResult` is `Scalar`, `Buffer`,
  `Opaque(Box<dyn Any>)`/`Builtin(Box<dyn Builtin<T>>)`, etc. A host entry
  returning a `Builtin` (an `Algorithm`) produces an ordinary first-class
  value; applying it to a buffer is an ordinary `Apply` that runs the block
  algorithm. `run_host` is implemented by this registry lookup instead of the
  current "not available" stub.
- Builtins are Rust: they may own Rust memory outside rill's arena (a `Vec`,
  slab, allocation, file handle) and expose it as an opaque handle/value; the
  handle's Rust `Drop` frees it, and if it is created inside a state, the
  state's ownership list ensures it dies with the state. "Off-heap" therefore
  means outside rill's arena, not outside Rust's heap.

### 6. World copies for child threads

- `Vm` is a singleton executor; `forkIO` creates a **child world value**, not a
  second `Vm`. The child world gets its own moniker (`WORLD_TOKEN` of that
  world), its own root region/region stack, and a copy of the world's
  per-thread part (stream table, console/view buffers, fork queue, transaction
  log, arena/state handles).
- The only inter-thread communication channel is STM (`TVar`/`atomically`),
  and later `MVar`/actors supplied by `rill-core-actors`; values crossing a
  thread boundary are materialized/Send-compatible values (rebuilt in the
  destination world/ARENA), never raw `ArenaRef`s or `IO` closures referring to
  the parent arena. The child does not share the parent's mutable streams or
  console tables by reference.
- The forked `IO ()` action is materialized into a Send-compatible form (code
  plus materialized captures/descriptor) before being handed to the child
  world; the child runs it with `runIO` and its own `WORLD_TOKEN`. The result
  of a child computation crossing to another thread is likewise materialized
  (for example through STM/MVar/actor message), not an arena pointer.
- At this stage there is no full fiber scheduler: a child is executed on a
  Tokio task (or `spawn_blocking`/`std::thread` where the child world must be
  `!Send` initially). Parent and child lifetimes are independent: closing a
  parent region never invalidates child values, and closing the child world
  releases only its regions/state.
- Existing program-level `forkIO` tests keep observable semantics; tests that
  hand one compiled program/Vm to external Rust threads are not part of the
  contract (a compiled program is `!Send`; threads are created by the program
  via `forkIO`).

### 7. Arrays over the registry (consumer requirement)

This spec does not re-design arrays; it fixes how the approved GHC array
design plugs in:

- `Array` and `STArray` are Rust-built `Decl::Data` shapes, like `Int`:
  `data Array i e = Array !i !i !Int (Array# e)` and
  `data STArray s i e = STArray !i !i !Int (MutableArray# s e)`, with `Array#`/
  `MutableArray#` hidden unlifted constructors in `RLC.prim`.
- The eight hidden primitive symbols (`__new_array`, `__read_array`,
  `__write_array`, `__index_array`, `__unsafe_freeze_array`,
  `__unsafe_thaw_array`, `__sizeof_array`, `__sizeof_mutable_array`) are
  registry entries with GHC signatures using `Int#`, `State#`, `Array#`/
  `MutableArray#` and unboxed tuples (`(# State# s, MutableArray# s a #)`, …);
  `Int#` is used wherever GHC uses `Int#`, never `Int`.
- `Data.Array`/`STArray` public operations are text/Rust wrappers over these
  symbols; `runSTArray` is a wrapper over `runST` + freeze; the buffer bridge
  is built on the same symbols. No flat legacy array primitive survives.
- No array instruction or operation enum variant is added anywhere.

### 8. Removal inventory

| Removed | Replaced by |
|---|---|
| `ValueBuiltinOp` (85), `ValueEffectOp` (31) | registry symbols + declared signatures |
| `ValueBuiltinOp::of_name/arity/all_for_test`, `ValueEffectOp::operand_arity/all_for_test`, `effect_op_of` | `BuiltinMeta` lookup in registry |
| `PrimOp::{Value, Effect}` and `PrimOp::arity` | builtin symbol on the callable / function-table entry |
| `Prim` (131) + `from_builtin`/`from_effect`/`symbol`/`arity` | `FuncKind::Builtin { symbol }` via registry (no new STG instruction) |
| `Op::{Builtin, Effect, CreateBuiltinCallable, CallForeign, CreateBuiltin}` | `Op::Apply` over a closure over `FragmentBody::Builtin { symbol }` (host FFI via registry) |
| `PrimResult::{Callback, Force}`, `CallbackState`, `resume_callback`, `Cont::Prim` | deleted: registry entries are leaves returning `Value`/`Fault`; closure-applying work is language/`Blocks` or machine frames |
| `ForeignBody::Primitive` | `ForeignBody::Host { symbol }` |
| `FragmentBody::Builtin { op, .. }` / `CoreBody::Prim { prim, .. }` | `FragmentBody::Builtin { symbol }` / `CoreBody::Builtin { symbol }` |
| `Prim::RunST/NewStRef/…`, `ValueEffectOp::*` | state-taking leaf registry symbols (`__new_st_ref`, …) + library wrappers |
| `exec_effect` state fallback, `finish_st_effect`/`finish_stm`/`finish_io` | unboxed state-passing signatures + library wrappers / frames |
| `value_builtin_from`/`value_builtin_ty_from`/`is_collection_op` | declared `Decl::Foreign` signatures |
| `Ir::builtins: Vec<BuiltinSpec>` recipes, `Op::CreateBuiltin`, `Op::CallForeign` | host registry entries / `HostResult::Builtin` |
| legacy flat array ops and `Data.Array` exports of them | eight hidden array symbols + text `Data.Array` |
| `Ir` (mixed code + compile context) | `CompiledModule { code: CoreProgram, meta: CompileMeta }` |
| `Ir::{dicts, dict_gaps, names, exports, params, builtins, value_state, num_value_regs, max_call_regs, num_buffers, module}` | `CompileMeta` fields |
| `arena::DictSlot` / `prelude::{DictSlot, DictDesc}` | compiler-only `dicts` module types, not runtime/prelude |
| `backend::interp` legacy executor and `translate::from_ir` | STG machine over `CoreProgram` as the only executor |

Kept machine intrinsics: `Apply`, `Force`/`Demand`, `Case`/`Jump`/`Halt`,
`Project`, `UpdateField`, `Unwrap`, `Move`/`Copy`/`Drop`,
`BindCell`/`ReadCell`/`WriteCell`, `SetError`, `ArrayHoleFault`. Atoms/literals
remain unboxed payloads only.

### 9. Migration and compatibility

- The legacy interpreter (`backend/interp.rs`) and the STG backend both stay
  runnable; every family is migrated to the registry behind the same
  `BuiltinMeta`/`PrimResult` contract (`Value`/`Fault` only — no callback
  protocol), and tests run on both paths where they already exist
  (`test_eval`/`ProgramRunner` and `TestRunner`/STG).
- No new STG instructions are added at any point. Existing STG primitives are
  the fixed minimal set of control/representation intrinsics (§3); an
  old-engine primitive absent from STG is implemented as a registry builtin
  function (leaf op) or as a language/`Blocks` definition, never as a new STG
  instruction or `Prim` variant.
- During migration a temporary lowering bridge maps an unmigrated primitive
  symbol to its old enum variant (or old STG `Prim`). It is deleted family by
  family; the final state has none.
- `runSTArray` lowering keeps its effect arm only until the array task
  replaces it with the library wrapper; its inference path is already general
  rank-N.
- After parity (Tasks 1–7), Task 8 separates the executable `CoreProgram` from
  `CompileMeta`, switches `ProgramRunner`/`seat`/`test_eval` to the STG
  machine, and deletes legacy `Ir`/`backend/interp.rs`/`translate.rs`.
- **Removal criterion (blocking):** the legacy interpreter is deleted only
  after the complete release gate, `rill-core`, and a fixture-by-fixture
  behavior comparison (IO/streams/console, ST, STM/forkIO, arrays/buffers,
  host FFI, dictionaries, deep folds, wide arrays) pass on the STG machine
  alone. The end state has no `backend::interp`, no `from_ir`, no `Ir`, and
  every existing test runs through `TestRunner`/`ProgramRunner` on the STG
  explicit-frame machine.
- The old value surface has no product API: `compile_eval`/`test_eval` are
  test support only; dictionary descriptors/gaps remain available on
  `CompileMeta` for diagnostics and tests.

### 10. Tests

- Registry: metadata lookup for every `Decl::Foreign` primitive symbol in
  `Compiler`; no duplicate symbol; `invoke` returns only `Value`/`Fault`;
  unknown symbol faults; a compile-time/rg check that `Callback`,
  `CallbackState`, `resume_callback`, `Cont::Prim` do not exist anywhere.
- AST/IR: a primitive declaration is `ForeignBody::Host { symbol }`; no
  `ValueBuiltinOp`/`ValueEffectOp`/`PrimOp`/`Prim` symbols exist (a compile-time
  check via removal; targeted tests assert builtin references are closures
  over `FragmentBody::Builtin { symbol }` and calls go through
  `FuncKind::Builtin`/`FuncKind::Closure`).
- Every migrated family has a test running through both the legacy value
  surface and the STG `TestRunner` (arithmetic/show/comparison/conversion,
  collections, arrays/buffers, host FFI/builtin result, ST, IO/streams/STM).
  Closure-applying operations (`map`/`filter`/`concatMap`/`modifySTRef`/
  `atomically`/`orElse`/streams/`runST`) are covered on the STG machine and
  must complete on a small native stack (frames/language definitions, no
  callback protocol, no synchronous machine re-entry from Rust).
- State: nesting/escape/region isolation tests modified intentionally where
  representation (`State#`/unboxed pair) changes diagnostics; runtime behavior
  unchanged; a test asserts there is no ambient fallback (an effect builtin
  called without a state argument is a type error; ST handle from another
  region rejected).
- Arrays: the array design's tests plus a check that all eight primitives are
  registry symbols and no new machine instruction exists.
- Artifact split: a compiled module exposes `code: CoreProgram` with only
  executable tables and `meta: CompileMeta` with names/exports/params/layout;
  dictionary descriptors/gaps appear on the metadata only; `arena`/`prelude`
  expose no dictionary vocabulary; `ProgramRunner`/`seat` read code and
  metadata separately; `translate::from_ir` and `backend/interp.rs` are gone
  and the full gate runs through the STG machine.
- Gate: full release gate and `rill-core` lib; compare failing-name sets with
  `comm -13`; `cargo fmt`.

### 11. Follow-up stage: Cranelift JIT (after this plan)

After the STG/STM migration and legacy-interpreter removal complete, the next
stage is JIT compilation via Cranelift. This plan does not implement the JIT,
but its artefacts must remain JIT-ready:

- `CoreProgram` is the sole executable IR: pure function/declaration/fragment
  tables, explicit unboxed state arguments and small fixed primitive set; no
  compiler metadata or legacy `Ir` vocabulary leaks into runtime code;
- every non-intrinsic operation is a symbol-keyed registry leaf call with an
  explicit capability context (no callbacks, no synchronous machine re-entry,
  no ambient Vm/world state); closure application is ordinary machine frame
  transition / language `Blocks` code;
- code and metadata are split (`CompiledModule { code, meta }`) so the JIT
  can lower `CoreProgram` while the interpreter/registry consumes `CompileMeta`;
- compiled functions do not depend on the recursive legacy interpreter or on
  Rust stack-held continuations; tail calls are jumps, and faults/retries unwind
  the explicit frame stack.

## Resolved decisions (user-confirmed)

1. **Symbol registry, no op enums.** All builtins/foreign entries are
   identified by symbol; the AST/IR carries symbols/ids into a symbol table,
   not operation enums. `ValueBuiltinOp` and `ValueEffectOp` are removed.
2. **One call path.** Functions and constructors are described by signature +
   body (block fragment, builtin symbol, or host entry) and invoked by ordinary
   application; `FragmentBody::Builtin { symbol }`/`FuncKind::Builtin { symbol }`
   replace the separate `Op::Builtin`/`Op::Effect`/`Prim` families.
3. **`State#` is captured hidden state, not a marker/token.** Ordering comes
   from monadic bind; `State# s` contains the hidden state (region/world);
   `ST` region and `World` are different entities by nature; only the calling
   convention is unified. No ambient state fallback.
4. **Env is part of the foreign/builtin API.** Builtins are Rust and may do
   anything Rust can, including off-rill-heap memory; access to rill-managed
   memory/IO/state/params is an explicit capability context (pure vs env
   entries).
5. **World copy for child threads.** Forked threads get a per-thread copy of
   the world inside the same singleton `Vm`; the world owns its own root/child
   regions. Inter-thread communication is only STM (later MVar/actors from
   `rill-core-actors`), using materialized values; `forkIO` creates the child
   world and runs the materialized action there via Tokio/Rust threads, not a
   second `Vm`.
6. **Arrays over the registry.** Eight hidden array symbols use `Int#` where
   GHC uses `Int#`; `Array`/`STArray` are Rust-built `Decl::Data` shapes like
   `Int`; text `Data.Array` is written over the symbols; no new machine
   instructions.
7. **Goal of the initiative.** Maximally simplify VM/AST/IR: keep only
   control/representation intrinsics; everything else is a function in one
   table.
8. **Code and compile context are separate.** `Ir` mixes the executable image
   with compiler context; the artifact is `CompiledModule { code: CoreProgram,
   meta: CompileMeta }`. `dicts`/`dict_gaps` (and `names`/`exports`/`params`/
   `builtins`/layout) are compiler metadata, never part of the runtime image;
   `DictSlot`/`DictDesc`/`DictGap` are not runtime/prelude vocabulary;
   lowering emits `CoreProgram` directly and the legacy `Ir`/interpreter are
   retired. `compile_eval`/`test_eval` stay test-only.
9. **Legacy interpreter removal is the defining finish line, at full parity.**
   The old recursive interpreter (`backend/interp.rs`), the `from_ir`
   translation and `Ir` are removed completely; the STG explicit-frame machine
   becomes the sole executor, and this is accepted only once all existing
   functionality and tests run identically through it (no dropped tests, no
   legacy-only paths, no functionality regression).
10. **No callbacks; STG enters closures by jumps and frames.** `Callback`,
    `CallbackState` and any resume protocol are consequences of a wrong
    architecture and do not exist in any form. As in GHC STG, registry entries
    are leaf operations over evaluated values (`Value`/`Fault`); operations
    that apply a language closure are ordinary language/`Blocks` definitions
    over leaf builtins, or a machine transition that pushes a continuation
    frame and jumps into the closure (return convention jumps to the frame's
    continuation, never back into a suspended Rust call). `retry`/faults
    unwind through the same frame stack.
11. **No new STG primitives; missing old-engine primitives are builtin
    functions.** Existing STG intrinsics are already at or above the minimal
    set; new instructions/`Prim` variants are not added. Every old-engine
    "primitive" not present in STG is implemented as a registry builtin
    function (leaf operation) or as language/`Blocks` code.
12. **World is not Vm; WORLD_TOKEN is a world moniker.** `Vm` is the singleton
    executor; a world is a state value with its own moniker and region manager.
    `State# World` carries the world moniker; `State# s` carries a region id.
    World monikers and region ids are distinct, typed spaces. The world creates
    child regions on demand; nested IO actions and ST/STM scopes use the region
    stack explicitly, with arbitrary nesting depth.
