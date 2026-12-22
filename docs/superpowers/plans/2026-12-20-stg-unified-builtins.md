# STG Unified Builtin/Foreign Path Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Collapse the parallel operation tables (`ValueBuiltinOp`, `ValueEffectOp`, `PrimOp`, `Prim`, `Op::{Builtin, Effect, CreateBuiltinCallable, CallForeign, CreateBuiltin}`) into one symbol-keyed builtin/foreign registry, with state (`State#`) passed as an ordinary value and env exposed through the builtin/foreign API, so AST/IR/machine keep only control and representation intrinsics. **The final state is full removal of the legacy recursive interpreter (`backend/interp.rs`), the translation bridge `stg::translate::from_ir` and the mixed `Ir`, with the STG explicit-frame machine as the only executor and no loss of observable functionality** — every program, test and public entry point that runs today must run identically through the STG machine.

**Architecture:** A static registry (`backend/registry.rs`) maps symbols to `BuiltinMeta { symbol, capabilities }` and one invoke function returning a uniform `PrimResult::{Value, Fault}` (leaf operations over evaluated values; no callback/resume protocol of any kind). Compiler primitives become `Decl::Foreign { body: ForeignBody::Host { symbol } }` with declared signatures; host entries live in `ForeignRegistry<T>` under the same contract. A builtin reference is an ordinary closure over a builtin fragment (`FragmentBody::Builtin { symbol }` / `CoreBody::Builtin { symbol }`, arity from the declared signature/fragment type); `FuncKind::Builtin { symbol }` replaces op enums and calls are `Op::Apply`. Operations that apply a language closure are language/`Blocks` definitions over leaf builtins, or a machine transition that pushes a continuation frame and jumps into the closure (GHC STG model: return convention jumps to the frame's continuation, never back into a suspended Rust call; `retry`/faults unwind the frame stack). No new STG instructions are introduced; old-engine primitives absent from STG are implemented as registry builtin functions or language/`Blocks` code. State-taking builtins take `State#` arguments and return it in unboxed tuples; ST/IO/STM are newtypes over state-passing functions; `runST`/`run_io` create and close states via leaf builtins and ordinary `Apply`/`Case`. Env (memory/pages, I/O, params, state) is an explicit capability context per entry class. The compiler output separates the **executable program** (`CoreProgram`: function table, declarations, fragments, machine-derived flags) from the **compilation context** (`CompileMeta`: module identity, name table, exports, params, layout/sizing, and compiler-only dictionary descriptors/gaps); `compile()` returns both, and nothing compiler-only is part of the runtime image.

**Tech Stack:** Rust (`rill-lang`, `rill-core`), existing AST/inference/lowering, legacy interpreter (`backend/interp.rs`) and STG backend (`backend/stg/*`), tests under `rill-lang/src/tests/`.

**Spec:** `docs/superpowers/specs/2026-12-20-stg-unified-builtins-design.md`

## Global Constraints

- Haskell 2010 Report normative; GHC 9.10.3 measurement only. `#` stays rejected in source text; no `#` names in text modules (`RLC.prim`/`RLC.base`/`RLC.Internal.ST` are Rust-built).
- Preserve minimal machine: no specialized array/buffer/state instruction; only control/representation intrinsics stay (`Apply`, `Force`, `Case`/`Jump`/`Halt`, `Project`, `UpdateField`, `Unwrap`, `Move`/`Copy`/`Drop`, `BindCell`/`ReadCell`/`WriteCell`, `SetError`, `ArrayHoleFault`). **No new STG instructions or `Prim` variants are added**: existing STG primitives are already at or above the minimal set; every old-engine "primitive" absent from STG is implemented as a registry builtin function (leaf operation) or as language/`Blocks` code.
- **No callbacks.** `Callback`, `CallbackState`, `resume_callback`, `PrimResult::{Callback, Force}`, `Cont::Prim` and any equivalent resume protocol do not exist in any form. Registry entries are leaf operations returning `Value` or `Fault`. As in GHC STG, primops do not call Haskell closures; closure-applying operations are ordinary library/`Blocks` code over leaf primops, or a machine transition that pushes a continuation frame on the explicit stack and jumps into the closure (the return convention jumps to the frame's continuation; `retry`/faults unwind the same stack). Never synchronously re-enter the STG machine from a Rust builtin.
- No `unsafe`; no blanket `#[allow(...)]`; comments/docs English. AST size ceilings (`Expr <= 80`, `Pattern <= 72`, `Value <= 48`) preserved.
- `State# s` is captured hidden state, not a marker or ordering token; ordering comes from `(>>=)`. ST region, World and STM stay distinct entities; share only the calling convention. No ambient state (no `region_ids.last()`/`WORLD_TOKEN` fallback).
- Unified state representation uses unboxed tuples: `ST s a = ST (State# s -> (# State# s, a #))`, `IO a = IO (State# World -> (# State# World, a #))`; hidden array primitives use `Int#` where GHC uses `Int#`, never `Int`.
- Builtins are ordinary Rust; off-rill-heap memory is allowed and owned through handles/`Drop`; env access (memory/io/params/state) is explicit in the registry capability class.
- Legacy interpreter and STG backend both remain runnable during migration; each family is migrated behind the registry with a temporary `legacy_prim`/`legacy_op` bridge deleted before the final task. **No feature may be lost on the way to the STG-only end state:** `ProgramRunner`, `test_eval`/`compile_eval` (test support), `TestRunner`, every current test suite, `forkIO`/STM/IO/ST/arrays/buffers/FFI/dictionary behavior must reach parity on the STG explicit-frame machine before the legacy interpreter is removed. The final task removes `backend/interp.rs`, `stg::translate::from_ir` and the mixed `Ir`, so lowering targets `CoreProgram` directly and the STG machine is the only executor.
- Compiler-only data (`dicts`, `dict_gaps`, `DictDesc`, `DictSlot`, `names`, `exports`, `params`, `builtins`, layout/sizing) lives in the compilation context, never in the executable `CoreProgram` or runtime `Value`/arena types.
- Every real divergence is a RED test; never `#[ignore]`; closed register rows deleted; regressions judged by failing-name SET (`comm -13`).
- Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --lib`; `cargo test -p rill-core --lib`; `cargo fmt`; probe files `rill-lang/src/tests/zz_*.rs` deleted before commit.
- Never `git checkout/restore <file>`; restore via `git show HEAD:<file>` or `/tmp/opencode` copy; no rollback without diagnosis and explicit permission.
- Commit messages: one line, single quotes, English.

## Review Focus

- Calling a state-taking builtin without the right `State#` (or with a handle from a different region) fails as a type error at compile time and as a clean runtime ownership error if forged; no implicit "current region" pick-up.
- `runST` returns its payload after retagging/escaping it; the region's slots, cells, streams, instances and pages are released exactly once; nested `runST` regions are independent and a second run sees a fresh region.
- Closure-applying operations (`map`/`filter`/`concatMap`/`modifySTRef`/`runST`/`atomically`/`orElse`/`makeInputStream`/stream handlers) are language/`Blocks` definitions over leaf builtins or run through machine frames — never Rust callbacks and never synchronous machine re-entry — with no native recursion, including the deep-fold and wide-array tests.
- Host entries and compiler builtins share one lookup/thunk/arity/force path: unknown symbols fault cleanly, partial application curries, pure entries cannot touch I/O/state, host constructors returning `Builtin` apply to buffers as ordinary values.
- Replacing the legacy flat array layer with the eight registry symbols keeps public `Data.Array` semantics (lenient list construction, out-of-range cell faults, `Eq`/`Ord` over `assocs`, `runSTArray` freeze, buffer bridge).
- The executable program carries no compiler-only table: `CoreProgram` has no `dicts`/`dict_gaps`/`names`/`exports`/`params`/layout; `compile()` returns code plus metadata; `dicts`/`dict_gaps` are inspectable on the metadata for diagnostics/tests only, and `DictSlot`/`DictDesc` are not part of the runtime value vocabulary or `prelude` re-exports.
- STG-only parity: after removing `backend/interp.rs`/`translate::from_ir`/`Ir`, the complete release gate plus `rill-core` pass through the STG machine alone, including closure-applying operations (through frames and language/`Blocks` definitions, no callbacks), deep-fold/wide-array (O(1) native stack), forkIO world-copy, ST/IO/STM, arrays/buffers, FFI and dictionary suites; any suite that only passed on the legacy interpreter is a blocker, not a waiver.

---

### Task 1: Symbol registry and metadata table

**Files:**
- Create: `rill-lang/src/backend/registry.rs`
- Modify: `rill-lang/src/backend/mod.rs`
- Modify: `rill-lang/src/backend/stg/runtime.rs` (`PrimResult` result type)
- Test: `rill-lang/src/tests/builtin_registry.rs` (new; register in `rill-lang/src/tests/mod.rs`)

**Interfaces:**
- Consumes: existing `PrimResult` (`Value`/`Fault`), `Vm`, `ArenaRef`, `Fault`.
- Produces:
  ```rust
  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  pub(crate) enum Capabilities { Pure, Env }
  #[derive(Debug, Clone, Copy)]
  pub(crate) struct BuiltinMeta { pub symbol: &'static str, pub arity: usize, pub capabilities: Capabilities }
  /// Which program image supplies the metadata an entry may read (params,
  /// fragment table); built by each backend from its own artifact.
  pub(crate) enum ProgramView<'a> {
      Core(&'a crate::backend::stg::ir::CoreProgram),
      Legacy(&'a crate::ir::Ir),
  }
  pub(crate) fn meta(symbol: &str) -> Option<&'static BuiltinMeta>;
  pub(crate) fn all_meta() -> &'static [BuiltinMeta];
  pub(crate) fn invoke<T: Transcendental, const BUF: usize>(
      symbol: &str, prog: ProgramView<'_>, vm: &mut Vm<T, BUF>, args: &[ArenaRef],
  ) -> PrimResult;
  /// Temporary bridge for unmigrated families (removed in Task 6).
  #[cfg(test)]
  pub(crate) fn legacy_prim(symbol: &str) -> Option<Prim>;
  ```
  `all_meta()` contains one entry per existing compiler primitive symbol (`__add_int`, …), `__run_st`-family placeholders included later; symbols are unique; `invoke` returns `PrimResult::Fault(Fault::User { message: "unknown builtin symbol `…`" })` for an unknown symbol and otherwise delegates to the migrated implementation or `legacy_prim`.

- [ ] **Step 1: Write failing tests** in `rill-lang/src/tests/builtin_registry.rs`:
  - `registry_meta_lookup_and_uniqueness`: `all_meta()` symbols are unique and `meta("__add_int")` returns `arity == 2`, `capabilities == Pure`; `meta("__show_int")` returns `arity == 1`.
  - `registry_unknown_symbol_faults`: `invoke("__no_such_symbol", ProgramView::Legacy(&ir), …)` returns `PrimResult::Fault` whose message names the symbol.
  - `registry_every_compiler_symbol_is_present`: collect every `Decl::Foreign { body: ForeignBody::Host { symbol }, .. }` declared by `RLC.base`/`RLC.Internal.ST` (via `TypeEnv::with_builtins_mode` or the `Compiler` declarations) and assert each symbol has `meta(symbol).is_some()` (or is declared in the same task's list).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry`
Expected: compile failure (`backend::registry` missing).

- [ ] **Step 3: Create `registry.rs` with `BuiltinMeta`, `Capabilities`, `all_meta`, `meta`, `invoke`**

One `const BUILTINS: &[BuiltinMeta]` table covering the existing primitive symbols, symbols in C string-like static spelling. `invoke` looks up `symbol`; for the numeric/comparison/conversion/show/fault/buffer symbols it calls the STG primitive implementation moved/re-exported as a function of `(prog, vm, args)`; for others it calls `prim::run(prog, vm, legacy_prim(symbol)?, args)` (the bridge). Declare `mod registry;` in `backend/mod.rs`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry`
Expected: PASS; `cargo check -p rill-lang --features dsp` clean.

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add rill-lang/src/backend/registry.rs rill-lang/src/backend/mod.rs rill-lang/src/backend/stg/runtime.rs rill-lang/src/tests/builtin_registry.rs rill-lang/src/tests/mod.rs
git commit -m 'feat(rill-lang): add symbol-keyed builtin registry and metadata table'
```

---

### Task 2: AST/type layer — symbol-only foreign declarations and declared-signature authority

**Files:**
- Modify: `rill-lang/src/ast.rs` (`ForeignBody`)
- Modify: `rill-lang/src/types/compiler.rs` (primitive declarations as `ForeignBody::Host { symbol }`; drop `ValueBuiltinOp` from declarations)
- Modify: `rill-lang/src/types/ty.rs` (`builtin_decl`/`value_decl`/`builtin_sig` read `ForeignBody` symbol)
- Modify: `rill-lang/src/types/infer.rs` (declared-signature path; remove `ValueBuiltinOp::of_name` special case at `infer_apply_impl_scoped`/`infer_ref`)
- Modify: `rill-lang/src/lower.rs` (`value_builtin_from`/`value_builtin_ty_from`/`is_collection_op` become a symbol bridge; primitive calls resolve via `Decl::Foreign` symbol + registry metadata)
- Modify: `rill-lang/src/render.rs` (if `ForeignBody` rendering branches on variant)
- Test: `rill-lang/src/tests/builtin_registry.rs`

**Interfaces:**
- Consumes: Task 1 `meta`/`Capabilities`.
- Produces:
  ```rust
  pub enum ForeignBody {
      Host { symbol: String },
  }
  ```
  `ForeignBody::primitive()`/`host_symbol()` replaced by `ForeignBody::symbol(&self) -> &str`. `Decl::Foreign { body, sig, .. }` is the only primitive declaration. A temporary `pub(crate) fn legacy_symbol_op(symbol: &str) -> Option<crate::ir::ValueBuiltinOp>` in `ir.rs` maps unmigrated symbols to old enum variants for lowering; deleted in Task 6.
  `Compiler::new` builds every existing `__*` declaration with `body: ForeignBody::Host { symbol: name }`, same signatures as today (later tasks rewrite state/array signatures).

- [ ] **Step 1: Write failing tests** in `builtin_registry.rs`:
  - `foreign_body_is_symbol_only`: match a parsed `foreign foo : Double -> Double;` declaration and assert its body is `ForeignBody::Host { symbol: "foo" }`; assert `Decl::Foreign` for `__add_int` in `Compiler` has `symbol == "__add_int"` and a declared signature.
  - `builtin_decl_answers_for_builtin_symbols`: `env.builtin_decl("__add_int", compiler)` is `Some`, `binding_count("__add_int", Value) == 1`.
  - `primitive_call_types_from_declared_signature`: `cargo` test that `__gcd 12 18` and `show (1 :: Int)` still type and evaluate (via `eval`) with the enum removed from inference.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry`
Expected: compile failure on `ForeignBody::Primitive` matches.

- [ ] **Step 3: Implement the symbol-only `ForeignBody` and replace the type tables**

Remove `ForeignBody::Primitive(ValueBuiltinOp)`; update every `match`/`if let` on `ForeignBody` (`ast.rs`, `render.rs`, `types/ty.rs`, `types/compiler.rs`, `types/infer.rs`, `lower.rs`, tests `builtin_decls.rs`/`ffi.rs`). In `types/compiler.rs`, replace each `crate::ir::ValueBuiltinOp::X` body with `crate::ast::ForeignBody::Host { symbol: name.to_string() }` (or symbol constant), keeping the declared `sig` unchanged. In `types/infer.rs` delete the `name if ValueBuiltinOp::of_name(name).is_some() && builtin_decl(…)` arm's name-table dependency (use `builtin_decl` + declared scheme alone). In `lower.rs`, keep the legacy collection table temporarily behind `legacy_symbol_op`; primitive calls resolve `Decl::Foreign` by symbol and read arity/type from its declaration and `registry::meta` where needed.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry tests::builtin_decls`
Expected: PASS; then targeted `cargo test -p rill-lang --features dsp --lib tests::ratio tests::collections_list tests::numeric_kernels` to confirm signatures still type.

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add rill-lang/src/ast.rs rill-lang/src/render.rs rill-lang/src/types/compiler.rs rill-lang/src/types/ty.rs rill-lang/src/types/infer.rs rill-lang/src/lower.rs rill-lang/src/ir.rs rill-lang/src/tests/builtin_registry.rs rill-lang/src/tests/builtin_decls.rs
git commit -m 'refactor(rill-lang): make foreign declarations symbol-only and type primitives from declared signatures'
```

---

### Task 3: IR and STG function table — `BuiltinValue` + `FuncKind::Builtin { symbol }`

> **Superseded (Task 4 model step, commit `ff314fe`):** `Op::BuiltinValue`/`Ir::builtin_table`/`BuiltinDesc` were replaced by ordinary closures over builtin fragments: `Rhs::Closure { fragment: builtin_fragment, captures: [] }` where the fragment's body is `FragmentBody::Builtin { symbol }`; arity is read from the declared signature and the fragment's type (remaining arrows), never stored in the fragment, registry meta, or function table. `FuncKind::Ctor`/`CtorKind` were also removed (`:`/`[]` are ordinary builtin-function fragments; `__ctor#<tag>` is an ordinary builtin). The tests below were adjusted accordingly (`tests::builtin_registry::ir_call_uses_builtin_table` now asserts the closure over the builtin fragment). What remains for Task 4+ is migrating the remaining families, deleting `Prim`/`ValueBuiltinOp`/`ValueEffectOp`/`PrimOp` and the legacy op arms, with no callback protocol.

**Files:**
- Modify: `rill-lang/src/ir.rs` (`Ir::builtin_table`, `BuiltinDesc`, `Op::BuiltinValue(u32)`, remove `Op::{Builtin, Effect, CreateBuiltinCallable}` usage; temporary `ValueBuiltinOp`/`ValueEffectOp` kept only for lowering bridge until Task 6)
- Modify: `rill-lang/src/backend/stg/ir.rs` (`FuncKind` collapses `Prim`/`Host` to `Builtin { symbol }`, `CoreBody::Builtin { symbol, arity }`, remove `Prim` enum usage; it may remain only as the bridge type inside `legacy_prim` and be deleted in Task 6)
- Modify: `rill-lang/src/backend/stg/translate.rs` (map `Op::BuiltinValue`, `FragmentBody::Builtin`)
- Modify: `rill-lang/src/backend/stg/runtime.rs` + `machine.rs` (dispatch `FuncKind::Builtin` through `registry::invoke`; `demand_mask` via `Capabilities`/`BuiltinMeta`)
- Modify: `rill-lang/src/lower.rs` (emit `Op::BuiltinValue(id)` via interned `Ir::builtin_table` instead of `Op::Builtin`/`Op::Effect`/`Op::CreateBuiltinCallable`; collection/HOF emission uses the same path)
- Modify: `rill-lang/src/backend/interp.rs` (execute `Op::BuiltinValue` by looking up `ir.builtin_table[id]` symbol and calling the registry; replace `BuiltinCallable`'s `PrimOp` payload with a builtin id/symbol)
- Test: `rill-lang/src/tests/builtin_registry.rs`, `tests/stg_runtime.rs`, `tests/stg_machine.rs`

**Interfaces:** *(historical; superseded by the note above — the implemented model uses closures over builtin fragments (`Rhs::Closure { fragment, captures: [] }`), `FragmentBody::Builtin { symbol }`/`CoreBody::Builtin { symbol }`, arity from the signature/fragment type, and no `Ir::builtin_table`/`Op::BuiltinValue`.)*
- Consumes: Task 1 `registry::{meta, invoke}`.
- Produces:
  ```rust
  pub struct BuiltinDesc { pub symbol: String, pub arity: usize, pub capabilities: crate::backend::registry::Capabilities }
  // Ir:
  pub builtin_table: Vec<BuiltinDesc>,
  // Op (replacing Builtin/Effect/CreateBuiltinCallable):
  BuiltinValue(u32), // index into Ir::builtin_table; creates a callable value; Apply runs it
  ```
  `FuncKind::{Ctor(CtorKind), Closure { fragment, lazy }, Builtin { symbol: String }}`; `CoreBody::Builtin { symbol: String, arity: usize }`; `Value::BuiltinCallable { builtin: u32, env, cell }` (legacy) and `Value::StgPrim { func, env, arg, cell }` (STG) both resolve to symbols through the table/registry.

- [ ] **Step 1: Write failing tests** in `builtin_registry.rs` + `stg_runtime.rs`:
  - `ir_call_uses_builtin_table`: compile `f x = x + 1.0; entry = f 2.0`, assert the IR has no `Op::Builtin`/`Op::Effect`/`Op::CreateBuiltinCallable` matching statement and has `Op::BuiltinValue(id)` whose `builtin_table[id].symbol` is `__add_double`; STG `CoreProgram::from_ir` contains a `FuncKind::Builtin { symbol: "__add_double" }`.
  - `stg_builtin_symbol_call_runs`: `TestRunner::from_source("", "1 + 2", Mode::Complete)` materializes `3` through `FuncKind::Builtin` and `registry::invoke`.
  - `partial_builtin_curries_by_symbol`: `TestRunner::from_source("add = (__add_double)", "add 1.0 2.0")` (or via instance method) yields `3.0`; a partial application has `StgPrim`/`BuiltinCallable` storing a symbol/id, and its arity comes from `meta`.
  - `unknown_builtin_symbol_faults_cleanly`: hand-build a `CoreProgram` with `FuncKind::Builtin { symbol: "__nope" }` and `run_core_for_tests`; expect `Fault::User` naming the symbol.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry tests::stg_runtime`
Expected: failure (new field/variants absent).

- [ ] **Step 3: Implement `builtin_table`, `Op::BuiltinValue`, `FuncKind::Builtin` and the dispatch**

Lowering interns a `BuiltinDesc` per symbol in `Ir::builtin_table` and emits `Op::BuiltinValue(id)` in place of `Op::CreateBuiltinCallable`/`Op::Builtin`/`Op::Effect`; the `Op::Apply` chain stays unchanged. `translate.rs` maps `Op::BuiltinValue(id)` to `FuncKind::Builtin { symbol }`; `Op::Builtin`/`Op::Effect` arms remain only for unmigrated emitters and are removed in Task 6. STG `run_func_call`/`apply_callable`/machine dispatch call `registry::invoke(symbol, ProgramView::Core(prog), vm, args)` instead of `prim::run(Prim)`. Legacy interpreter's `exec_value_call_builtin` and `exec_effect` dispatch through `registry::invoke(symbol, ProgramView::Legacy(ir), …)` by looking up the symbol (`BuiltinCallable { builtin }`), with `legacy_prim` bridging unmigrated families. `demand_mask` for `Builtin` uses `meta(symbol)` and the capability class (state/env builtins force their `State#`-free operands like today; `LazyCons` is `CtorKind::LazyCons`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry tests::stg_runtime tests::stg_machine`
Expected: PASS; then full targeted `tests::stg_` suite.

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add rill-lang/src/ir.rs rill-lang/src/backend/stg rill-lang/src/lower.rs rill-lang/src/backend/interp.rs rill-lang/src/tests/builtin_registry.rs rill-lang/src/tests/stg_runtime.rs
git commit -m 'refactor(rill-lang): route IR and STG calls through the builtin symbol table'
```

---

### Task 4: Migrate all remaining primitive families to the registry; remove `Op::Builtin`/`Op::Effect`/`Op::CreateBuiltinCallable`

**Files:**
- Modify: `rill-lang/src/backend/registry.rs` (implement collection/HOF, array/buffer, state/IO/STM/stream entries as registry modules; remove `legacy_prim` uses)
- Modify: `rill-lang/src/backend/stg/prim.rs` and `rill-lang/src/backend/interp.rs` (delete enum-driven arms; move bodies into registry functions or call them; remove `exec_value_call_builtin`/`exec_effect` enum matches)
- Modify: `rill-lang/src/backend/stg/ir.rs` (delete `Prim` enum, `from_builtin`/`from_effect`/`symbol`/`arity`)
- Modify: `rill-lang/src/ir.rs` (delete `ValueBuiltinOp`, `ValueEffectOp`, `of_name`, `arity`, `operand_arity`, `effect_op_of`, `all_for_test`; delete `ValueTyTag` when `FromInteger*` ops are gone)
- Modify: `rill-lang/src/arena.rs` (delete `PrimOp`; `Value::BuiltinCallable` uses a builtin id; update `shared_value.rs`/`materialize.rs` arms)
- Modify: `rill-lang/src/lower.rs` (remove `legacy_symbol_op`/`value_builtin_from`/`value_builtin_ty_from`/`is_collection_op`/`apply_partial_builtin`; `FromInteger*` literal lowering uses the declared `__from_integer_*` symbol call; emit closures over builtin fragments + `Op::Apply` for all calls)
- Modify: `rill-lang/src/backend/stg/materialize.rs` / `machine.rs` / `backend/interp.rs` (no op enum)
- Test: `rill-lang/src/tests/builtin_registry.rs`, `tests/stg_runtime.rs`, `tests/collections_list.rs`, `tests/array_immutable.rs`, `tests/ffi.rs`, `tests/st_real.rs`

**Interfaces:**
- Consumes: Task 1–3 registry/IR/STG (settled model: builtin reference = closure over builtin fragment, arity from signature/type; `PrimResult` is `Value`/`Fault` only).
- Produces: no `ValueBuiltinOp`, `ValueEffectOp`, `PrimOp`, `Prim`; `registry::all_meta()` lists all compiler builtins with `Capabilities::{Pure, Env}`; every `Decl::Foreign` symbol resolves through `meta`; `registry::invoke` is the one executor on both backends and returns only `Value`/`Fault`; no new STG instruction or `Prim` variant exists.

- [ ] **Step 1: Write failing tests**:
  - `every_compiler_primitive_has_registry_meta` (no `legacy_prim` fallback: a test-only assertion `legacy_prim` is absent / all symbols in `all_meta` are invoked successfully for a representative input).
  - `native_int_show_and_collections_via_stg`: `TestRunner::from_source` over `length [1,2,3]`, `map (\x -> x * 2.0) [1.0,2.0]`, `concatMap`, `filter`, `(++)`, `show (1::Int)`, `(1::Int) + 2`, `fromInteger`/`fromRational` produce the expected `MaterializedValue`s (these exercise the registry without old enum paths).
  - `legacy_interp_and_stg_agree_on_registry_families`: same small source through `eval` (legacy) and `TestRunner` (STG) for one arithmetic, one list, one buffer expression; assert equal host-visible results.
  - `deep_fold_and_wide_array_on_small_stack`: run a 1000-element fold and the source of `array_from_assocs_wide_range_with_few_assocs_builds_cheaply` through `TestRunner::from_source` on a 256 KiB thread; no stack overflow and materialized result is correct (higher-order operations evaluated through language/`Blocks` definitions and frames, not native recursion or callbacks).
  - `no_callback_protocol_in_stg`: compile-time/rg check that `Callback`, `CallbackState`, `resume_callback`, `Cont::Prim` do not exist; a closure-applying operation (`map`/`modifySTRef` equivalent once migrated) completes on a small native stack without synchronous machine re-entry.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry tests::stg_runtime`
Expected: FAIL until remaining families are registry-backed.

- [ ] **Step 3: Move each family into the registry and delete the enums**

For each family (numeric already done in Task 1; collections/HOF; arrays/buffers; ST/IO/STM/streams; faults/literals/compare), move the implementation into registry leaf functions taking `(prog, vm, args)` over evaluated values (a small helper module per family under `backend/stg/` is fine); STG `prim::run` disappears; legacy `interp.rs` calls `registry::invoke`. Delete the op enums and every exhaustive match; rewrite lowerings that emitted `Op::Builtin`/`Op::Effect` to emit closures over builtin fragments + `Op::Apply` (arity from the declared signature/fragment type; no `BuiltinValue`/`builtin_table`). **Closure-applying operations** (`map`/`filter`/`concatMap`/`arrayAccum` over a user function/`modifySTRef`/`atomically`/`orElse`/stream handlers) must NOT become Rust builtins that call closures and must NOT introduce a callback protocol: express them as language/`Blocks` definitions over leaf builtins (or a machine frame transition where bracketing is required), per the GHC STG model in spec §1a. Remove `ValueTyTag`/`Op::Builtin(FromInteger*)` direct emission by emitting the declared `__from_integer_*` symbol call (the literal's already-resolved target type selects the symbol, as the existing instance body does). No new `Prim` variant or STG instruction is allowed; old-engine primitives missing from STG are registry builtin functions or language/`Blocks` code.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry tests::stg_runtime tests::stg_machine tests::collections_list tests::array_immutable tests::ratio`
Expected: PASS; run `cargo check -p rill-lang --features dsp` with no remaining references to removed enums (`rg 'ValueBuiltinOp|ValueEffectOp|PrimOp\b' rill-lang/src` empty).

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add rill-lang/src/ir.rs rill-lang/src/arena.rs rill-lang/src/backend rill-lang/src/lower.rs rill-lang/src/shared_value.rs rill-lang/src/tests
git commit -m 'refactor(rill-lang): migrate all builtin families to the registry and delete operation enums'
```

---

### Task 5: State# as state value — state-taking builtins, `__run_st`, no ambient state

**Files:**
- Modify: `rill-lang/src/types/compiler.rs` (`RLC.prim`/`RLC.base`/`RLC.Internal.ST`: `State#` kind; `ST`/`IO`/`STM` newtypes over unboxed pair; hidden state primitive declarations with `State#` signatures; `st_family_instances` bodies threading the unboxed pair)
- Modify: `rill-lang/src/types/ty.rs` (if `State#` error/unlifted spelling tests need update; `ST` field shape)
- Modify: `rill-lang/src/lower.rs` (remove `finish_st_effect`/`finish_stm`/`finish_io`, `RunST`/`RunSTArray` special arms, `effect_op_of`-driven arms; public names lower as library wrappers; state builtins emitted as ordinary builtin symbol applications / closures over builtin fragments)
- Modify: `rill-lang/src/backend/registry.rs` (implement leaf state builtins `__new_state`/`__close_state`, `__new_st_ref`, `__read_st_ref`, `__write_st_ref`, world/stream/TVar leaf entries; ownership check; **no callback protocol** — closure-applying operations are language/`Blocks` wrappers or machine frames)
- Modify: `rill-lang/src/backend/interp.rs` + `backend/stg/prim.rs`/`machine.rs` (state object access from the `State#` argument; remove `exec_effect` state fallback/`WORLD_TOKEN` fallback; region finish/escape as leaf registry helpers or a machine continuation frame; never synchronously re-enter the STG machine from Rust)
- Modify: `rill-lang/src/program.rs` (state ownership: region cells/streams/instances/pages; world state; handle-with-owner representation)
- Test: `rill-lang/src/tests/builtin_registry.rs`, `tests/st_real.rs`, `tests/st_array.rs`, `tests/io_is_a_region.rs`, `tests/stg_runtime.rs`

**Interfaces:**
- Consumes: Task 1–4 registry with `Capabilities::Env` (`PrimResult::{Value, Fault}` only).
- Produces:
  - `ST s a = ST (State# s -> (# State# s, a #))`, `IO a = IO (State# World -> (# State# World, a #))`, `STM a` over the same world/transaction state; monad instances use `Pattern::UnboxedTuple2`.
  - Registry leaf symbols `__new_state`/`__close_state` (or equivalent state factory/finish), `__new_st_ref`, `__read_st_ref`, `__write_st_ref`, stream/TVar leaf entries with `State#` in signatures; public wrappers in `RLC.Internal.ST`/Prelude text/Rust-built AST (`newSTRef x = ST (\s -> __new_st_ref x s)`, `modifySTRef r f = readSTRef r >>= \x -> writeSTRef r (f x)`, …). No `__modify_st_ref`/`__or_else`/`__atomically` Rust builtin that calls a closure; those are wrappers/`Blocks` over leaf primitives and ordinary `Apply`/`Case`, with `retry` as a signal unwound through machine frames if needed.
  - `StateState`/ownership check: `State# World` carries a typed world moniker (`WORLD_TOKEN` is the moniker of the root/current world), `State# s` carries a region id; the two are distinct, kind-tagged handle spaces. `Vm` is the singleton executor, while a world is a separate value owning its root region and creating child regions on demand. A handle (`STRef`/`STArray`/stream/TVar) records its owner state/region; operations resolve the passed `State#` moniker/region and fault on mismatch — never on ambient `vm.world`/`regions.last()`.
  - `runST`/`runSTArray` create a fresh child region via leaf state creation, apply the action with ordinary `Apply`, project the unboxed pair with `Case`, and close/escape with a leaf helper or continuation frame; a payload leaving a region is retagged/escaped before the region's slots/cells/streams/instances/pages are released. Nested IO actions also open child regions of the world on demand (stack arbitrary depth), and `run_io` applies the action to the world's moniker/root state; closing a child escapes its result to the parent and releases only that child's resources.

- [ ] **Step 1: Write failing tests**:
  - `state_builtin_signatures_use_state_hash`: `newSTRef`/`readSTRef`/`writeSTRef` are text/Rust wrappers over symbols whose declared signature contains `State#`; no `Op::Effect` exists; IR for `runST (do { r <- newSTRef 0.0; readSTRef r })` contains `__new_state`/`__new_st_ref`/`__read_st_ref` builtin-fragment references and ordinary `Apply`/`Case`s (no callback).
  - `st_effect_without_state_rejected_or_forged_faults`: a forged `ST` computation applied to a handle from another region faults cleanly ("state handle does not belong to this region"); calling an ST builtin without passing the `State#` is a type error.
  - `run_st_region_isolation_and_escape`: `runST (do { r <- newSTRef 1.0; readSTRef r })` yields `1.0`; nested `runST` and two sequential runs work; `runST (do { r <- newSTRef 0.0; return r })` is a compile error (type escape); region counters `(next, open)` match existing `io_is_a_region` expectations.
  - `world_owns_region_and_nested_io_regions`: a world is identified by its `State# World` moniker (distinct from region ids); nested IO actions open child regions of that world on demand (arbitrary depth), escape their result to the parent, and close only their own region; a stale/foreign state moniker faults.
  - `stg_state_operations_use_frames_no_callbacks`: `modifySTRef`/`atomically`/`orElse`/`makeInputStream` run through ordinary language/`Blocks` wrappers and machine frames on the STG machine (no `PrimResult::Callback`/`CallbackState`, no synchronous machine re-entry) and produce expected materialized values on a small native stack.
  - `io_stream_stm_via_statetaking_builtins`: `write (Just "hi") stdout`, `fromList`/`toList`, TVar transaction (`atomically` read/write), `retry`/`orElse`, and `forkIO` produce the same observable stdout/payload as before on both backends (fork world-copy details are Task 6).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry tests::st_real tests::io_is_a_region`
Expected: FAIL (`State#` signature / unboxed pair / state builtins not implemented).

- [ ] **Step 3: Implement state values and registry state builtins**

Change the text/Rust `ST` family declarations and `st_family_instances()` (bodies use unboxed tuple patterns and thread `unboxed pair`; `IO`/`STM` likewise). Before using `Pattern::UnboxedTuple1/2/3` in Rust-built bodies, ensure every pattern walker handles it (`reduce::pattern_vars`, `reduce::pattern_binds`, `desugar::collect_bound_vars`, inference `bind_pattern`/`check_scalar_pattern`, lowering `Pattern::UnboxedTupleN` projection) — the in-progress unboxed-tuple AST work must be complete in those helpers. Add the hidden state symbol declarations to `Compiler` and implement the leaf entries in registry modules: a leaf state factory returns `Value::Opaque(region_id)` as `State# s`; a leaf finish helper retags/escapes the payload and closes the region; `newSTRef`/`readSTRef`/`writeSTRef`/array/stream/TVar ops take their `State#` argument explicitly and return `(# State# s, result #)`. `runST` is a library wrapper: apply the `ST` action to the state value with ordinary `Apply`, project the unboxed pair with ordinary `Case`, then close/escape (leaf helper or machine continuation frame) — **never** a Rust builtin invoking the action via a callback and **never** synchronous re-entry of the machine. Closure-applying operations (`modifySTRef`, `modifyArray`, `atomically`, `orElse`, stream handlers) are language/Rust-built `Blocks` wrappers over leaf builtins and ordinary application; `retry`/faults unwind through the machine's frame stack. Replace the ST/IO/STM/stream lowering special cases with ordinary symbol calls / wrappers. Store owner state id on cells/streams and check in operations. Remove `exec_effect`'s `state: Option<ArenaRef>` fallback and any `WORLD_TOKEN`/`regions.last()` fallback; state comes only from the passed argument. `WORLD_TOKEN` is the typed moniker of a world object, not a magic region id; `Vm` is the singleton executor and the world value owns/manages its root and child regions (created on demand), with nested IO/ST/STM scopes pushed and popped on the world's explicit region stack. Verify `rg 'Callback|CallbackState|resume_callback|Cont::Prim' rill-lang/src` is empty.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry tests::st_real tests::st_array tests::io_is_a_region tests::region_owns_its_state tests::rank_n`
Expected: PASS (update the four ST diagnostic assertions intentionally if the general error spelling changes); then `tests::stg_` suite.

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add rill-lang/src/types rill-lang/src/lower.rs rill-lang/src/backend rill-lang/src/program.rs rill-lang/src/tests
git commit -m 'feat(rill-lang): make State# a value, run state builtins through the registry, and remove ambient state'
```

---

### Task 6: Host FFI/env capabilities, world copies for threads, cleanup, docs

**Files:**
- Modify: `rill-lang/src/ffi.rs` (unified `register_fn`/constructor entry, `HostCall`/`HostResult`, capability metadata; `run_host` implemented by lookup)
- Modify: `rill-lang/src/backend/registry.rs` (host lookup + capability checks; pure entries get no env; env entries get memory/io/params/state; `HostResult::Builtin` becomes a first-class `Value::Builtin`; block-buffer algorithm application through the registry)
- Modify: `rill-lang/src/lower.rs` (host `ForeignBody::Host { symbol }` calls as closure over builtin fragment + `Op::Apply`; remove block-FFI special lowering or keep `register_block` as a capability-declared env entry; `Op::CallForeign`/`Op::CreateBuiltin`/`BuiltinSpec` gone)
- Modify: `rill-lang/src/backend/interp.rs`/`stg/*` (host `FuncKind::Builtin` dispatch; `forkIO`: same singleton `Vm`, create a child world value with its own `WORLD_TOKEN`/regions; materialize action/value across threads; Tokio task or Rust thread; only `StmStore` shared now, MVar/actors later from `rill-core-actors`; remove legacy `world.forked` arena-ref queue)
- Modify: `rill-lang/src/program.rs`/`program_runner.rs`/`vm.rs` (world vs Vm separation; world moniker/handle, world-owned region manager; child-world copy; shared `Arc` `StmStore`; no second `Vm`)
- Modify: `rill-lang/src/types/ty.rs` (if `Rill` catalog uses `Host { symbol }` — already does)
- Docs: update `docs/superpowers/specs/2026-12-20-stg-unified-builtins-design.md` status; `docs/superpowers/specs/2026-12-18-execution-backend-design.md` status and names; `docs/superpowers/DOCS-NON-STANDARD.md`/`DOCS-GAPS.md` if they mention op enums/ambient state
- Test: `rill-lang/src/tests/builtin_registry.rs`, `tests/ffi.rs`, `tests/stg_io.rs` (new), `tests/threads_share_only_stm.rs`

**Interfaces:**
- Consumes: Task 1–5 registry/state/world.
- Produces:
  ```rust
  pub struct HostCall<'a, T: Transcendental> {
      pub args: &'a [HostArg<T>],
      pub params: &'a rill_core::Params,
      pub memory: Option<&'a mut PagePool<T>>,
      pub io: Option<&'a mut WorldIo>, // only for Env entries
  }
  pub enum HostArg<T: Transcendental> { Scalar(f64), Buffer(RegionHandle<T>), Opaque(Arc<dyn Any + Send + Sync>) }
  pub enum HostResult<T: Transcendental> { Scalar(f64), Buffer(RegionHandle<T>), Builtin(Box<dyn Builtin<T>>), Opaque(Arc<dyn Any + Send + Sync>) }
  impl<T: Transcendental> ForeignRegistry<T> { pub fn register_fn(...); pub fn register_ctor(...); }
  ```
  `Capabilities::Pure` entries get `params` only; `Capabilities::Env` entries get `io`/`memory`/state as declared. Host entries are leaf functions over evaluated arguments (returning values or a first-class `Builtin` value); they never invoke a language closure and there is no callback protocol — applying a returned `Builtin` to a buffer is ordinary `Apply`/machine application. `forkIO` creates a child world value in the same singleton `Vm` (own `WORLD_TOKEN` moniker and region stack; per-thread copy of streams/console/params/etc.; only `StmStore` shared now, later MVar/actors via `rill-core-actors`), materializes the action/captured values into a Send-compatible form, runs it in a Tokio task/Rust thread with the child world's `WORLD_TOKEN`, and communicates only through STM/materialized values — never a parent `ArenaRef` queue or a second `Vm`.

- [ ] **Step 1: Write failing tests** in `builtin_registry.rs`/`ffi.rs`/`stg_io.rs`:
  - `host_fn_receives_capability_context_and_returns_values`: register a host fn reading `?level` (`params`) and returning a scalar; compile a `foreign` declaration, call with `set_param`; assert result reflects the param and the call is `FuncKind::Builtin { symbol }`.
  - `host_ctor_returning_builtin_applies_to_buffer`: register a host ctor returning `HostResult::Builtin` (a test `Builtin` or DSP filter under `dsp`), apply the resulting value to a buffer, assert samples; `Value::Builtin` is an ordinary value.
  - `off_rill_heap_resource_is_owned_and_freed`: a host fn returns `HostResult::Opaque(Arc<...>)` allocated with Rust memory (a `Vec`/handle); result materializes; dropping the world/value releases it (handle-count test).
  - `pure_entry_has_no_io_capability`: a `Capabilities::Pure` entry's `HostCall.io` is `None` (construct via metadata class; assert registry rejects a pure entry declared as io-capable or exposes none).
  - `forkio_creates_child_world_and_shares_only_stm`: `forkIO` runs the materialized action in a child world (new `WORLD_TOKEN` moniker/region stack) inside the same `Vm`; child writes a `TVar` via `atomically` and parent observes the committed value through shared STM, while a child-created stream/console copy does not mutate the parent's stream table; no external Rust thread shares a compiled program/Vm. Later MVar/actor tests are added when `rill-core-actors` lands.
  - `host_block_registration_removed_or_unified`: `ForeignRegistry::register_block` either is gone or is an env-capability entry through `register_fn`; `Ir::builtins`/`Op::CallForeign`/`Op::CreateBuiltin` are gone.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p rill-lang --features dsp --lib tests::builtin_registry tests::ffi`
Expected: FAIL (host API/registry capabilities absent).

- [ ] **Step 3: Implement host registry/capabilities and world copies; delete the bridge and superseded plumbing**

Implement `HostCall`/`HostResult`/`register_fn`/`register_ctor`; implement `run_host`/`FuncKind::Builtin` dispatch through the registry; convert `register.rs` factories and the `Rill` catalog calls accordingly. Host entries are leaf operations over evaluated arguments; they never call language closures and no callback/resume protocol exists. Replace `forkIO`'s parent `Vm` queue with child-world execution inside the same singleton `Vm`: materialize the action, create the child world (own `WORLD_TOKEN`, regions, per-thread tables), spawn a Tokio task/Rust thread, run the action with `runIO` and the child token; share only STM now (MVar/actors later). Delete `legacy_prim`/`legacy_symbol_op`, `BuiltinSpec`/`Op::CallForeign`/`Op::CreateBuiltin`, `Op::Builtin`/`Op::Effect` remnants, `exec_value_call_builtin` enum dispatch, and any `ValueBuiltinOp`/`ValueEffectOp`/`PrimOp`/`Prim` references. No new STG instruction or `Prim` variant is added; verify `rg 'Callback|CallbackState|resume_callback' rill-lang/src` is empty. Update docs and register doc status.

- [ ] **Step 4: Run tests + full gate**

Run targeted `tests::builtin_registry tests::ffi tests::stg_io tests::threads_share_only_stm`, then:
`RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --lib > /tmp/opencode/gate-stg-unified.txt 2>&1`
`cargo test -p rill-core --lib`
Compare failing-name sets with `comm -13` against the last green gate artifact (record the current passing `/tmp/opencode/gate-before-stg-unified.txt` before starting Task 1; expect empty difference; `od_25_short_circuit_comes_from_laziness` is the known slow-exhaustion test and stays excluded).

- [ ] **Step 5: Commit**

```bash
cargo fmt
git add rill-lang/src/ffi.rs rill-lang/src/backend rill-lang/src/lower.rs rill-lang/src/program.rs rill-lang/src/program_runner.rs rill-lang/src/vm.rs rill-lang/src/register.rs rill-lang/src/ir.rs rill-lang/src/arena.rs rill-lang/src/tests docs/superpowers
git commit -m 'feat(rill-lang): add capability-based host FFI, world copies for threads, and remove the last operation enums'
```

---

### Task 7: Arrays over the registry

**Files:**
- Modify: `rill-lang/src/types/compiler.rs` (`Decl::Data` shapes for `Array`/`STArray` with `Array#`/`MutableArray#` fields; eight hidden array primitive declarations with `Int#`/`State#`/`Array#`/`(# ... #)` signatures)
- Modify: `rill-lang/src/types/ty.rs` (`Data.Array`/`RLC.Internal.ST` text over the symbols; remove flat array exports)
- Modify: `rill-lang/src/backend/registry.rs` (eight array entries: `__new_array`, `__read_array`, `__write_array`, `__index_array`, `__unsafe_freeze_array`, `__unsafe_thaw_array`, `__sizeof_array`, `__sizeof_mutable_array`)
- Modify: `rill-lang/src/lower.rs`/tests (remove legacy flat array ops; migrate `array_storage.rs`, `array_immutable.rs`, `ix.rs`, `array_buffer.rs`, `st_array.rs`; buffer bridge over the symbols)
- Test: existing array suites + `tests/array_hash.rs`

**Interfaces:** Consumes Tasks 1–6 registry/STG/state/host and the array design in `docs/superpowers/plans/2026-12-19-ghc-array-representation.md` Tasks 2–4; produces the eight hidden array registry symbols and Rust-built `Array`/`STArray` shapes. Every hidden array primitive is a registry leaf symbol returning `Value`/`Fault` (no `Prim`/`ValueBuiltinOp`/`ValueEffectOp` additions, no new STG instructions, no callbacks), `Int#` where GHC uses `Int#`, and `runSTArray` a library wrapper over `runST` + freeze. Higher-level array operations that take a user function (`accumArray`/`accum`/`arrayAccum`) are `Data.Array` text over the leaf symbols, not Rust builtins calling closures.

- [ ] **Step 1: Write/adjust RED tests** for array constructor shapes, out-of-range faults, freeze/thaw, buffer bridge, and "no flat array op reachable" as in the array plan.
- [ ] **Step 2: Implement** the eight registry entries and declarations; rewrite text `Data.Array`/`STArray`; remove flat ops; migrate tests.
- [ ] **Step 3: Run array suites + full gate + `rill-core`; compare failing-name sets via `comm -13`; `cargo fmt`.**
- [ ] **Step 4: Commit**

```bash
cargo fmt
git add rill-lang/src rill-lang/src/tests
git commit -m 'feat(rill-lang): implement GHC-shape arrays over the builtin symbol registry'
```

---

### Task 8: Separate the executable program from the compilation context; retire the legacy `Ir`

**Files:**
- Create: `rill-lang/src/artifact.rs` (or `compile_meta.rs`) — `CompiledModule { code: CoreProgram, meta: CompileMeta }` and `CompileMeta`
- Modify: `rill-lang/src/ir.rs` — remove compiler-only fields from `Ir` (`dicts`, `dict_gaps`, `names`, `exports`, `params`, `builtins`, `value_state`, `num_value_regs`, `max_call_regs`, `num_buffers`, `module`) once the artifact exists; delete `Ir` after the legacy backend is gone
- Modify: `rill-lang/src/backend/stg/ir.rs` — `CoreProgram` holds only executable tables (`funcs`, `decls`, `fragments`, plus machine-derived `suspends_calls`/`array_hole_frag`); move `param_names` out of the code image into metadata/registry
- Modify: `rill-lang/src/dicts.rs` — `DictPlan`/`DictGap`/`DictDesc`/`DictSlot` are compiler-only; `DictSlot` moves here (or `types/`), not `arena.rs`
- Modify: `rill-lang/src/arena.rs`, `rill-lang/src/prelude.rs` — delete `DictSlot` from the runtime module and public re-exports; delete the `DictDesc` prelude re-export
- Modify: `rill-lang/src/lower.rs` — return `CompiledModule` (code = `CoreProgram`, meta = dictionary descriptors/gaps + layout/params/exports/names); dictionary planning stays a compiler decision, never an IR instruction or runtime value
- Modify: `rill-lang/src/lib.rs` — `compile()` returns `CompiledModule`; `compile_eval`/`test_eval` stay `#[cfg(any(test, feature = "test-support"))]` test support (not product API)
- Modify: `rill-lang/src/program_runner.rs`, `rill-lang/src/program.rs`, `rill-lang/src/vm.rs`, `rill-lang/src/test_runner.rs` — runner/seat read `code` and the needed `meta` fields; STG machine is the only executor
- Modify/Delete: `rill-lang/src/backend/interp.rs`, `rill-lang/src/backend/stg/translate.rs` — delete the legacy interpreter and the `from_ir` translation once lowering emits `CoreProgram` directly
- Test: `rill-lang/src/tests/artifact.rs` (new), `tests/dictionaries.rs`, `tests/od68_derived_context.rs`, `tests/numeric_tracks.rs`, `tests/typeclass.rs`

**Interfaces:**
- Consumes: Tasks 1–7 registry, STG core, state values, host capabilities, and the array symbols.
- Produces:
  ```rust
  pub struct CompiledModule {
      pub code: CoreProgram,
      pub meta: CompileMeta,
  }
  pub struct CompileMeta {
      pub module: ModuleId,
      pub names: Interner,
      pub exports: Vec<String>,
      pub params: Vec<ParamDef>,
      pub builtins: Vec<BuiltinSpec>, // until Task 6 removes the last spec table
      pub layout: ValueLayout,
      pub num_value_regs: usize,
      pub max_call_regs: usize,
      pub num_buffers: usize,
      pub dicts: Vec<DictDesc>,        // compiler diagnostics / test introspection only
      pub dict_gaps: Vec<DictGap>,     // compiler diagnostics only
  }
  ```
  `CoreProgram` fields are only `funcs`, `decls`, `fragments`, `suspends_calls`, `array_hole_frag`; no `dicts`/`dict_gaps`/`names`/`exports`/`params`/layout. `compile_eval`/`test_eval` remain test-only (`#[cfg(any(test, feature = "test-support"))]`) and return/consume `CompiledModule` or `CoreProgram`, never a product API.

- [ ] **Step 1: Write failing tests** in `artifact.rs` and update dictionary/typeclass tests to read metadata:
  - `executable_program_has_no_compiler_tables`: compiling a program that uses `Eq`/`Num`/`Show` yields a `CompiledModule` whose `code` (`CoreProgram`) exposes no `dicts`, `dict_gaps`, `names`, `exports`, `params` or layout fields; dictionary descriptors/gaps are present on `meta` only.
  - `dictionary_descriptors_are_compiler_metadata`: `compile("main = 1.0 + 2.0;")` has `meta.dicts` with `Num Double` and `meta.dict_gaps` empty; the executable `code` has no dictionary entries.
  - `runtime_has_no_dictionary_vocabulary`: `arena`/`prelude` expose no `DictSlot`/`DictDesc`/`Value::Dictionary`; a compiled program's runtime image (`CoreProgram`) contains only function/declaration/fragment tables.
  - `runner_and_seat_read_code_and_meta`: `ProgramRunner` runs `main :: IO ()` from `code` and reads `main :: IO t`/exports/params from `meta`; `compile_eval`/`test_eval` remain test-only and are not exported from the product surface.
  - `core_program_is_the_only_lowering_target`: lowering a program produces `CompiledModule` directly; `translate.rs::from_ir` and `backend/interp.rs` are gone (compile-time check), and the full gate runs through the STG machine.
  - `stg_machine_is_feature_complete`: a fixture matrix covering IO/streams/console, ST/region/escape, STM/forkIO, arrays/buffers, host FFI, dictionary/typeclass, deep folds and wide arrays produces the same observable results through the STG machine as the pre-removal legacy runs (recorded values), with no `#[ignore]`, no deleted suite and no legacy-only path.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p rill-lang --features dsp --lib tests::artifact tests::dictionaries tests::typeclass`
Expected: FAIL (`CompiledModule`/`CompileMeta` absent; `CoreProgram`/`Ir` still mixed).

- [ ] **Step 3: Implement the split and remove legacy `Ir`/interpreter**

Introduce `CompiledModule`/`CompileMeta` in `artifact.rs`; move dictionary descriptors/gaps, name table, exports, params, builtin specs and layout/sizing out of `Ir` into `CompileMeta`; keep `DictSlot`/`DictDesc`/`DictGap` in the compiler side (`dicts.rs`/`types/`) and remove them from `arena.rs` and `prelude.rs`. Change `lower_module` to emit `CompiledModule` with `CoreProgram` as `code`; move `param_names` to metadata/registry; adapt `ProgramRunner`, `Vm::seat`, `TestRunner`, `test_eval` and `compile_eval` to the split; keep `compile_eval`/`test_eval` under test-support. Port the remaining legacy-interpreter tests to `TestRunner`/STG machine, then delete `backend/interp.rs` and `translate.rs` (and `Ir` if no caller remains). Dictionary planning remains compile-time only: no runtime `Value::Dictionary`, no dictionary fields in `CoreProgram`, no `DictSlot`/`DictDesc` in runtime modules.

- [ ] **Step 4: Run tests + full gate**

Run: `cargo test -p rill-lang --features dsp --lib tests::artifact tests::dictionaries tests::od68_derived_context tests::numeric_tracks tests::typeclass tests::stg_ tests::io_is_a_region`, then:
`RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --lib > /tmp/opencode/gate-stg-artifact.txt 2>&1`
`cargo test -p rill-core --lib`
Compare failing-name sets with `comm -13` against the last green gate artifact (expect empty difference). Verify `rg 'DictSlot|DictDesc|DictGap|\.dicts\b|\.dict_gaps\b' rill-lang/src/backend rill-lang/src/arena.rs rill-lang/src/prelude.rs` is empty for runtime modules, and `rg 'compile_eval|test_eval' rill-lang/src/lib.rs` shows only test-support declarations/uses.

- [ ] **Step 5: Prove full parity and finish the removal**

Before deleting `backend/interp.rs`, run every suite that currently exercises it through the STG machine (`eval`/`test_eval`/`ProgramRunner`/`TestRunner`) and fix any missing STG feature — no test may be dropped, ignored or left on the legacy path. Concretely, assert/verify:
  - `ProgramRunner` (`main :: IO t`, captured stdout/stderr, repeated runs/seating, `run_on_stack`), `test_eval`/`compile_eval`, `TestRunner` and `WorldState`/`Vm` keep their observable behavior;
  - closure-applying operations (`map`/`filter`/`concatMap`/`modifySTRef`/`atomically`/`orElse`/`runST`/streams) run through frames and language/`Blocks` definitions on constant native stack, with no callback protocol and no synchronous machine re-entry from Rust;
  - `forkIO` child-world copy with shared STM, ST region isolation/escape, arrays/buffers, host FFI and dictionary/typeclass behavior match the old executor on the same fixtures (compare results, not just pass counts);
  - then delete `rill-lang/src/backend/interp.rs`, `rill-lang/src/backend/stg/translate.rs` (`from_ir`) and the mixed `Ir` (and any legacy-only helpers), run `cargo fmt`, the full release gate + `rill-core`, and confirm `rg 'backend::interp|from_ir|struct Ir\b' rill-lang/src` and `rg 'Callback|CallbackState|resume_callback' rill-lang/src` are empty.

- [ ] **Step 6: Commit**

```bash
cargo fmt
git add rill-lang/src/artifact.rs rill-lang/src/ir.rs rill-lang/src/backend rill-lang/src/dicts.rs rill-lang/src/arena.rs rill-lang/src/prelude.rs rill-lang/src/lower.rs rill-lang/src/lib.rs rill-lang/src/program_runner.rs rill-lang/src/program.rs rill-lang/src/vm.rs rill-lang/src/test_runner.rs rill-lang/src/tests docs/superpowers
git commit -m 'refactor(rill-lang): separate executable core program from compile metadata and retire legacy Ir'
```

---

---

### Follow-up stage (after this plan): Cranelift JIT

Once the STG/STM migration and legacy-interpreter removal (Tasks 1–8) are
complete, the next stage is JIT compilation via Cranelift. Tasks 1–8 must keep
the runtime JIT-ready:

- `CoreProgram` stays the only executable IR: pure code tables, small fixed
  primitive set, explicit unboxed state/world arguments, no compile metadata;
- builtins are symbol-keyed leaf registry entries with explicit capability
  contexts; no callbacks, no synchronous machine re-entry, no ambient
  `Vm`/world/region state;
- code/meta split (`CompiledModule { code: CoreProgram, meta: CompileMeta }`)
  and language/`Blocks` definitions for closure-applying operations remain the
  boundary the JIT lowers and calls;
- forkIO/thread worlds and ST/STM regions are explicit runtime values/state
  objects so compiled code can open/close/escape them through leaf calls and
  ordinary frames without depending on the legacy interpreter.
