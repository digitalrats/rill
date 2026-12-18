# New Execution Backend Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the new execution backend (STG-like core IR, unified FFI-like operation registry, explicit-frame trampoline machine, `TestRunner`, materialized results) as a parallel path over the existing `Ir`, ready for a later Cranelift JIT and later switch of `ProgramRunner`.

**Architecture:** A new `backend::stg` module translates the existing value-track `Ir` into core blocks of one statement form (`Stmt::Let { dst, op, args }`) and a per-program function table (constructors, closures, primitives, host FFI entries). A runtime layer executes operations without calling the machine recursively, using a resume protocol for callbacks. One trampoline loop over explicit frames executes blocks; `State#`/`World` are ordinary values, so ST and IO are ordinary calls. `WorldState` is external I/O state only; `Heap`, `Machine` and the execution context (`Vm`) are separate. `TestRunner` keeps the heap alive and exposes the result `ArenaRef` plus `materialize(any_ref)`.

**Tech Stack:** Rust 2021, `rill-lang`, `rill-core` (arena, `PagePool`, `FixedBuffer`), existing `Ir`/`Ir::types`/`Ir::fragments`.

**Spec:** `docs/superpowers/specs/2026-12-18-execution-backend-design.md`

## Global Constraints

- Haskell 2010 Report is normative; GHC 9.10.3 is measurement only. No language surface changes unless the spec asks for the FFI constructor mechanism; `?name` stays a parameter read passed as an argument.
- `#![deny(unsafe_code)]` stays in `rill-lang`. No `unsafe`, no blanket `#[allow(...)]`.
- Buffers are ordinary values; no implicit scalar↔buffer coercion/broadcast. `FixedBuffer` operations use `PagePool`-backed pages, page == one buffer, `PAGE_ALIGN = 64`.
- All functions and constructors — built-in (`__add_int`, `map`, `runST`, `write`, `Just`, `:`, `Tuple2`, data constructors) and user/host `foreign` declarations — go through one operation table and one call operation. Machine intrinsics are limited to control/representation plumbing (`Force`, `Apply`, `Case`/`Halt`, closure/thunk entry and memoization, `Move`/`Drop`/`Copy`, `Project`/`UpdateField`/`Unwrap`, cell ops).
- `State#` is an ordinary runtime value (opaque handle id); it is not a separate currency. `main :: IO t` is evaluated as a value first and then applied to the world as an ordinary call. No interpreter special case for IO.
- `WorldState` holds only external-world effect state: streams, stdout/stderr, builtins, params, STM store/log, fork queue, config. Registers, capture cells, drops, frames, faults, retry, arena/pages/regions are execution/memory state (`Vm`/`Heap`/`Machine`).
- Results: `eval(ir, vm, name) -> Result<ArenaRef, Fault>` returns the binding's value (heap stays alive). `run_io(ir, vm, action) -> Result<MaterializedValue<T>, Fault>` applies the action to the world and returns a materialized, arena-independent value. Intermediate `main`/`io_result` are not fields of `WorldState`.
- Reuse existing `Fault` and `Value`/`ArenaRef`/`Heap` as far as possible; new values that must cross the boundary are materialized (`MaterializedValue<T>`). No parallel scalar representation: literals use existing `#`-types (`Int#`, `Double#`, `Char#`, `ByteArray#`).
- Old path stays active until parity is proven: `ProgramRunner` and old `interp.rs` semantics must not change observably; the full release gate must stay green at every task.
- Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --lib > /tmp/opencode/gate-stg.txt 2>&1`; also `cargo test -p rill-core --lib`. Compare failing-name SETs with `comm -13`, never counts. Run `cargo fmt` before every commit. Commit messages: one line, single quotes, English. No `git checkout <file>`/`git restore`; backups in `/tmp/opencode`. Probe files `rill-lang/src/tests/zz_*.rs` and `mod zz_` entries must be deleted before commit.
- Docs and comments in English. `cargo fmt` + no warnings (`cargo clippy -p rill-lang --features dsp --all-targets` where target compiles).

## Review Focus

1. **Strictness timing and thunk update**: bang patterns, strict fields, `let !x`, strict primitives, and lazy buffer operands force exactly when the old backend forces; lazy tails/fields stay unforced; a forced thunk memoizes once, black-hole re-entry is bottom, shared thunks see the memo, and Update frames release no stale refs. Pinned by `stg_force_timing_matches_old_backend`, `stg_thunk_update_and_black_hole` (Task 3), and `stg_lazy_buffer_operand_forced_once` (Task 6).
2. **Fault unwinding and `Retry`**: faults unwind frames and release fragment registers/capture cells/drops exactly once; `Fault::Retry` is a transaction control signal, not a user error. Pinned by `stg_fault_unwinds_frames_once` (Task 3) and `stg_retry_is_not_a_user_fault` (Task 8).
3. **Higher-order callbacks without native recursion**: `map`/`filter`/`concatMap`/`arrayAccum`/`modifySTRef`/`modifyArrayFlat`/STM/stream callbacks drive closures through frames; deep folds and `array_from_assocs_wide_range_with_few_assocs_builds_cheaply` pass on a small thread stack. Pinned by `stg_deep_fold_on_small_stack` (Task 5) and `stg_make_input_output_stream_callbacks` (Task 9).
4. **Region/IO payload boundary**: `run_io` materializes the returned payload before closing the IO region; everything else is released, and `TestRunner` keeps the heap alive for arbitrary `ArenaRef` materialization. Pinned by `stg_run_io_returns_materialized_payload_before_region_close` and `stg_eval_returns_arena_ref_and_test_runner_keeps_heap_alive` in Task 10.
5. **Host FFI constructor + `?name`**: a host constructor/function entry receives runtime parameter values and produces a pure value; use sites and built-in constructors share one call path. Pinned by `stg_host_constructor_receives_dynamic_param` in Task 9.

---

### Task 1: Split execution state (`Vm`) from external `WorldState`

**Files:**
- Create: `rill-lang/src/vm.rs`
- Modify: `rill-lang/src/program.rs`, `rill-lang/src/lib.rs`, `rill-lang/src/backend/interp.rs`, `rill-lang/src/program_runner.rs`
- Modify mechanically: `rill-lang/src/tests/common/mod.rs`, `rill-lang/tests/common/mod.rs`, test files importing `crate::program::WorldState`

**Interfaces:**
- Consumes: existing `Heap<T, BUF>` and `Machine` from `program.rs`; current `world.heap`/`world.machine` accesses in `interp.rs`.
- Produces:
  ```rust
  pub(crate) struct Vm<T: Transcendental, const BUF: usize> {
      pub(crate) heap: Heap<T, BUF>,
      pub(crate) machine: Machine,
      pub(crate) world: WorldState<T, BUF>,
      // legacy old-path result holders moved off WorldState
      pub(crate) main: Option<ArenaRef>,
      pub(crate) io_result: Option<ArenaRef>,
  }
  impl<T, const BUF> Vm<T, BUF> {
      pub(crate) fn new(config: WorldConfig<T>) -> Self;
      pub(crate) fn from_world(world: WorldState<T, BUF>) -> Self;
      pub(crate) fn seat(&mut self, ir: &Ir) -> Result<(), CompileError>;
      pub(crate) fn reset(&mut self, num_value_regs: usize);
      pub(crate) fn arena(&self) -> &Arena<Value<T>>;
      pub(crate) fn arena_mut(&mut self) -> &mut Arena<Value<T>>;
      pub(crate) fn drop_arena_ref(&mut self, r: ArenaRef);
      pub(crate) fn copy_buffer(&self, r: ArenaRef, dst: &mut [T]) -> bool;
      pub(crate) fn text_of(&self, r: ArenaRef) -> Option<String>;
      pub(crate) fn region_counters(&self) -> (u32, usize);
      pub(crate) fn result(&self) -> Option<ArenaRef>;      // legacy tests only
      pub(crate) fn io_result(&self) -> Option<ArenaRef>;   // legacy tests only
  }
  impl<T, const BUF> std::ops::Deref for Vm<T, BUF> { type Target = WorldState<T, BUF>; }
  impl<T, const BUF> std::ops::DerefMut for Vm<T, BUF> { ... }
  ```
  `WorldState` keeps only: `config`, `streams`, `stdout`, `stderr`, `builtins`, `params`, `params_dirty`, `params_meta`, `param_names`, `tx`, `forked`. It loses `heap`, `machine`, `main`, `io_result`, `result()`, `io_result()`, `arena()`, `arena_mut()`, `copy_buffer()`, `text_of()`, `region_counters()`, `clear_value_regs()`, `create_builtin()`, `reap_builtins()`, `reset()` (these move to `Vm`/`Heap`). `Heap` owns arena/pages/page_pool/block_len/regions/region_ids/world_token/next_region/st_cells; `Machine` owns value_regs/value_regs_top/frag_cells/frag_cells_base/drops_scratch/value_error/retry_pending.
- Old `interp.rs` functions change parameter type from `&mut WorldState<T, BUF>` to `&mut Vm<T, BUF>`; inside, `world.heap` → `vm.heap`, `world.machine` → `vm.machine`, external-world fields/methods (`streams`, `stdout`, `stderr`, `builtins`, `params`, `tx`, `forked`, `stm_store`, `param_value`, `create_builtin` split appropriately) via `vm.world` or `vm` deref. `exec_entry`/`run_main_io`/`force` keep signatures over `Vm`.
- `ProgramRunner` owns `Vm<T, BUF>`; `world()` returns `&WorldState<T, BUF>`, `world_mut()` returns `&mut WorldState<T, BUF>`; add forwarding methods `ProgramRunner::region_counters()`, `ProgramRunner::arena()`, `ProgramRunner::vm()` for the existing tests that call `runner.world().region_counters()` / `runner.world().arena()` (`src/tests/io_is_a_region.rs`, `tests/io_streams_memory.rs`).
- Test common modules alias `pub use crate::vm::Vm as WorldState;` (internal tests); direct `crate::program::WorldState` imports in tests become `Vm`; helper constructors (`eval_mode`, `world_with_generators`, etc.) return `Vm`; `test_eval` takes `&mut Vm`.

- [ ] **Step 1: Create `vm.rs`** with `Vm`, constructors, `Deref`, moved methods; make `Heap`/`Machine` fields `pub(crate)` and move `fill_layout`/`seat`/`reset`/arena/buffering helpers as above. `WorldState::new` remains external-world construction.
- [ ] **Step 2: Mechanically migrate `interp.rs`** parameter/field accesses; keep behavior identical. Split `WorldState::seat` into `WorldState::seat_external(ir)` (params/flags) + `Vm::seat`.
- [ ] **Step 3: Migrate tests and runners** (`test_eval` takes `&mut Vm`; test helpers build `Vm`; update direct `WorldState` imports/constructions; update `ProgramRunner` and the two runner diagnostics callers). Check `grep -RIn 'world().arena\|world().result\|world().region_counters\|world().copy_buffer\|world().text_of' rill-lang/src rill-lang/tests` returns only updated calls. Leave `rill-adrift/tests/lang_builtins*.rs` untouched (outside this crate's gate).
- [ ] **Step 4: Run gate and compare failing sets** against `/tmp/opencode/gate-split.txt` (1441 passed baseline). Expect no new failing names. Run `cargo test -p rill-core --lib`.
- [ ] **Step 5: Commit**
```bash
cargo fmt
git add rill-lang/src/vm.rs rill-lang/src/program.rs rill-lang/src/lib.rs rill-lang/src/backend/interp.rs rill-lang/src/program_runner.rs rill-lang/src/tests rill-lang/tests
git commit -m 'refactor(rill-lang): split Vm execution state from external WorldState'
```

---

### Task 2: Unified core IR, one call form, and translation from `Ir`

**Files:**
- Create: `rill-lang/src/backend/stg/mod.rs`, `rill-lang/src/backend/stg/ir.rs`, `rill-lang/src/backend/stg/translate.rs`
- Modify: `rill-lang/src/backend/mod.rs`
- Test: `ir.rs`/`translate.rs` unit tests

**Interfaces:**
- Produces:
  ```rust
  pub(crate) type FuncId = u32;
  pub(crate) enum StgOp {
      Call(FuncId),
      Apply { lazy: bool },
      Force,                          // machine entry: force arg to WHNF and bind copy
      Move, Drop, Copy,
      Project(u32), UpdateField(u32), Unwrap,
      BindCell, ReadCell(u32), WriteCell,
  }
  pub(crate) enum StgStmt { Let { dst: Option<usize>, op: StgOp, args: Vec<crate::ir::Atom> } }
  pub(crate) struct CoreBlock { pub(crate) stmts: Vec<StgStmt>, pub(crate) term: crate::ir::Term }
  pub(crate) struct CoreFragment {
      pub(crate) body: CoreBody,
      pub(crate) num_value_regs: usize,
      pub(crate) num_capture_cells: usize,
  }
  pub(crate) enum CoreBody {
      Blocks { blocks: Vec<CoreBlock>, entry: usize },
      Prim { prim: Prim, arity: usize },
  }
  pub(crate) struct CoreDecl { pub(crate) name: String, pub(crate) fragment: Option<CoreFragment> }
  pub(crate) struct FuncDef { pub(crate) name: String, pub(crate) arity: usize, pub(crate) kind: FuncKind }
  pub(crate) enum FuncKind {
      Prim(Prim),
      Ctor(CtorKind),
      Closure { fragment: u32, lazy: bool },
      Host { symbol: String },
  }
  pub(crate) enum CtorKind { Sum(u32), Nil, LazyCons }
  pub(crate) enum Prim {
      // one flat enum merging ValueBuiltinOp and ValueEffectOp variants
      // (same variant names, no Value/Effect split), plus former Op-level
      // semantic operations:
      Compare(CmpOp), Fault, SetError, ArrayHoleFault,
      StringLit(String), IntegerLit(Box<BigInt>), Opaque(u32),
      BufferConst(f64), BufferUn(UnOp), BufferBin(BinArith), BufferFill, BufferScan,
      CreateBuiltin(usize), ReadParam(usize), CallForeign,
      // + every ValueBuiltinOp and ValueEffectOp variant as one enum
  }
  pub(crate) struct FuncTable { pub(crate) funcs: Vec<FuncDef> }
  pub(crate) struct CoreProgram {
      pub(crate) funcs: FuncTable,
      pub(crate) decls: Vec<CoreDecl>,
      pub(crate) fragments: Vec<CoreFragment>,
      pub(crate) array_hole_frag: Option<u32>,
  }
  impl CoreProgram {
      pub(crate) fn from_ir(ir: &Ir) -> CoreProgram;
      pub(crate) fn decl(&self, name: &str) -> Option<&CoreDecl>;
  }
  ```
  `Prim` has a single dispatch table and derives/compares structurally as needed for interning. `FuncDef.name` is the canonical symbol (`__add_int`, `map`, `runST`, `write`, etc. for primitives; `__ctor#{tag}`/`[]`/`:` for constructors; `fragment#{id}` for closures; host symbol for FFI).
- Translation mapping (mirrors old semantics exactly):
  - `Rhs::Atom(Atom::Reg(r))` → `Let { op: Copy, args: [Atom::Reg(r)] }`; `Rhs::Atom(Atom::Lit(l))` → `Let { op: Copy, args: [Atom::Lit(l)] }` where `Copy` materializes a literal into the existing `Value::{IntHash,DoubleHash,Bytes,...}` shape; `Rhs::Con { tag, fields }` → `Call(intern(Ctor(Sum(tag))))` with fields; `Rhs::Closure { fragment, captures, lazy }` → `Call(intern(Closure { fragment, lazy }))` with captures; `Op::Nil` → `Call(intern(Ctor(Nil)))` with no args.
  - `Op::Apply { lazy }` → `StgOp::Apply { lazy }`.
  - `Move`/`Drop`/`Project`/`UpdateField`/`Unwrap`/`ReadCell`/`WriteCell`/`BindCell` → matching `StgOp` intrinsics. `Op::Demand` → `StgOp::Force`.
  - Every other `Op` → `StgOp::Call(intern(Prim(...)))` with its args; `Op::CreateBuiltinCallable(PrimOp::Value(op))` and `PrimOp::Effect(op)` → `Call` of the primitive with zero args (currying happens via `Apply`); `Op::Builtin(op)`/`Op::Effect(op)` → `Call` of the corresponding `Prim` with args. Effect primitives that the old lowering applies to a token keep the token as their final applied argument (`Prim::NewStRef`, `WriteStRef`, `RunST`, ...).
  - `FragmentBody::Builtin { op, arity }` → `CoreBody::Prim { prim: Prim::from(op), arity }`.
- Every old op kind and fragment body maps to a `FunctionDef`/`Prim`; `CoreProgram::from_ir` interns deduplicated entries; `Prim` covers old `ValueBuiltinOp`, `ValueEffectOp`, and the op-level operations above.

- [ ] **Step 1: Write the failing structural tests in `ir.rs`/`translate.rs`:**
  - `stg_core_constructs`: construct a `CoreBlock` with `Let { dst: Some(1), op: Call(func), args: [Lit(Int(1)), Reg(0)] }` and a `Term::Case`, assert shape.
  - `translate_lowers_atom_con_closure_and_apply`: compile small `Ir`/hand-built blocks, call `CoreProgram::from_ir`, assert `StgOp::Copy`, `Call(Ctor(Sum(tag)))`, `Call(Closure { .. })`, `Apply`.
  - `translate_every_old_op_has_a_prim`: iterate/compile one `Ir` per old `ValueBuiltinOp`/`ValueEffectOp` (or use a helper that constructs `Op::Builtin`/`Op::Effect` sequences) and assert translation yields a `Prim` entry, never a panic or skipped statement.
- [ ] **Step 2: Run tests — fail before types/translation exist.**
- [ ] **Step 3: Implement `ir.rs` and `translate.rs`** with English docs; keep old `Ir` untouched.
- [ ] **Step 4: Run `cargo test -p rill-lang --features dsp --lib stg_` and the gate; expect all green.**
- [ ] **Step 5: Commit**
```bash
cargo fmt
git add rill-lang/src/backend/mod.rs rill-lang/src/backend/stg
git commit -m 'feat(rill-lang): add unified STG core IR, function table, and Ir translation'
```

---

### Task 3: Explicit-frame machine, runtime call protocol, `MaterializedValue`, and `eval`

**Files:**
- Create: `rill-lang/src/backend/stg/runtime.rs`, `machine.rs`, `materialize.rs`, `rill-lang/src/test_runner.rs`
- Modify: `backend/stg/mod.rs`, `rill-lang/src/lib.rs`, `rill-lang/src/program.rs` (`Machine` fields), `rill-lang/src/ir.rs` (add `Fault::NotMaterializable { what: &'static str }` + Display), `rill-lang/src/arena.rs`
- Test: `rill-lang/src/tests/stg_machine.rs` (new, add `#[path = "stg_machine.rs"] mod stg_machine;` to `rill-lang/src/tests/mod.rs`; keep old tests untouched)

**Interfaces:**
- `runtime.rs`:
  ```rust
  pub(crate) enum PrimResult {
      Value(ArenaRef),
      Callback { callee: ArenaRef, arg: Option<ArenaRef> },
      Fault(Fault),
  }
  pub(crate) enum PrimState { Ready { prim: Prim, args: Vec<ArenaRef> }, /* callback continuation variants */ }
  impl PrimState {
      pub(crate) fn begin(prim: Prim, args: Vec<ArenaRef>) -> Self;
      pub(crate) fn resume(&mut self, result: ArenaRef) -> PrimResult;
  }
  pub(crate) fn run_prim<T, const BUF: usize>(
      prog: &CoreProgram, vm: &mut Vm<T, BUF>, prim: &Prim, args: &[ArenaRef],
  ) -> PrimResult;
  pub(crate) fn run_func_call<T, const BUF: usize>(
      prog: &CoreProgram, vm: &mut Vm<T, BUF>, func: FuncId, args: &[ArenaRef],
  ) -> PrimResult;
  pub(crate) fn demand_mask(func: &FuncDef) -> /* which args forced before call */;
  ```
  `run_func_call` handles `FuncKind::Ctor/Closure/Prim/Host`; curried entries return a first-class `Value::StgPrim { func: FuncId, env: ArenaRef, cell: Option<ArenaRef> }` (new arena variant added for new path; old `BuiltinCallable` remains for old path) until arity is satisfied. Runtime functions never call the machine; callbacks return `PrimResult::Callback`. `demand_mask(func)` mirrors old forcing and is the single demand table: `Ctor(Sum)`/`Ctor(Nil)`/`Closure` do not force fields/captures; `Ctor(LazyCons)` forces neither argument; all `Prim`s force every operand except `LazyCons` (and `Move`/`Drop`/`Copy`/`Project`/`Unwrap`/`Apply`/`Force`/`Case`, which are machine intrinsics); `Force`/`Case`/`Apply` force via machine entry (`Apply` forces the callee, not the argument; in Complete a suspendable application builds a thunk exactly as old `Op::Apply` did).
- `machine.rs` (extends the existing `program::Machine` in place: add `frames: Vec<Frame>`, `held: Option<ArenaRef>`, `forcing_seen: Vec<ArenaRef>`, initialized/cleared in `Machine::layout`; the old path never touches the new fields beyond clearing them, and new-path entry asserts `frames.is_empty()` at start and end):
  ```rust
  // program::Machine gains:
  //   pub(crate) frames: Vec<crate::backend::stg::machine::Frame>,
  //   pub(crate) held: Option<ArenaRef>,
  //   pub(crate) forcing_seen: Vec<ArenaRef>,
  pub(crate) struct ResumePoint { pub(crate) blocks: BlockRef, pub(crate) next_stmt: usize, pub(crate) base: usize }
  pub(crate) enum Frame {
      Update { cell: ArenaRef, dst: Option<usize>, base: usize },
      Force { dst: Option<usize>, base: usize, resume: ResumePoint },
      Case { alts: Vec<crate::ir::Alt>, base: usize },
      Apply { arg: Option<ArenaRef>, dst: Option<usize>, base: usize, resume: ResumePoint },
      Prim { state: PrimState, dst: Option<usize>, base: usize, resume: ResumePoint },
      Continue { dst: Option<usize>, base: usize, cells_base: usize, drops_mark: usize, resume: ResumePoint },
  }
  pub(crate) fn eval_program<T, const BUF: usize>(
      prog: &CoreProgram, vm: &mut Vm<T, BUF>, name: &str,
  ) -> Result<ArenaRef, Fault>;
  pub(crate) fn eval<T, const BUF: usize>(
      ir: &Ir, vm: &mut Vm<T, BUF>, name: &str,
  ) -> Result<ArenaRef, Fault>; // = eval_program(&CoreProgram::from_ir(ir), vm, name)
  #[cfg(test)]
  pub(crate) fn run_core_for_tests<T, const BUF: usize>(
      prog: &CoreProgram, vm: &mut Vm<T, BUF>, name: &str,
  ) -> Result<ArenaRef, Fault>; // same loop, exposed for hand-built CoreProgram tests
  ```
  One loop dispatches transitions; no machine helper calls another recursively. `eval` translates/builds `CoreProgram`, runs the named declaration's fragment at base 0, forces the result to WHNF (like old `exec_entry` result capture), returns an owned `ArenaRef` (copy while registers are cleared). `State#`/`World` tokens are ordinary arena values. `Case`/`Case`-style dispatch uses the same tag mapping as old `value_reg_ctor`: `Value::Cons` = 1, `Value::Nil` = 0, `Value::Sum(tag, ..)` = tag; a scrutinee that is a thunk is forced first (machine entry), a non-value/bottom scrutinee yields `Fault::NonExhaustive`/bottom as the old walker did. `Halt` returns the machine-held value (the last written register's value, or the seed argument for empty bodies).
- `materialize.rs`:
  ```rust
  pub(crate) enum MaterializedValue<T: Transcendental> {
      IntHash(i64), DoubleHash(f64), CharHash(u32),
      Bytes(Vec<u8>),
      Sum(u32, Vec<MaterializedValue<T>>),
      Nil, Cons(Box<MaterializedValue<T>>, Box<MaterializedValue<T>>),
      Map(Vec<(MaterializedValue<T>, MaterializedValue<T>)>),
      Set(Vec<MaterializedValue<T>>),
      Array { bounds: Box<MaterializedValue<T>>, elems: Vec<MaterializedValue<T>> },
      Buffer(Vec<T>), Opaque(u32), Bottom,
  }
  pub(crate) fn materialize<T, const BUF: usize>(
      prog: &CoreProgram, vm: &mut Vm<T, BUF>, r: ArenaRef,
  ) -> Result<MaterializedValue<T>, Fault>;
  ```
  No special variants for types that already have constructors: lifted `Int`/`Double`/`Char` are `Sum(I#/D#/C#, ...)` over `IntHash`/`DoubleHash`/`CharHash`, `()` is `Sum(0, [])`, `Integer` is `IS/IP/IN` `Sum`, `String` is a `[Char]` cons chain (the `String(String)` variant is omitted; host text is obtained with `WorldState`/helper conversion only for diagnostics/tests via the cons chain). Materialization forces `r` through the machine, deep-copies reachable structure, uses an explicit worklist (bounded by arena capacity) so long lists cannot overflow the native stack. Non-materializable values (`Callable`, `StgPrim`, `BuiltinCallable`, `Builtin`, `ThunkCell`, `Retry`, `Cons` tail cycles beyond capacity) return `Err(Fault::NotMaterializable { what })`; `Bottom` returns `MaterializedValue::Bottom`. Add `Fault::NotMaterializable { what: &'static str }` to `ir::Fault` with Display.
- Add `Value::StgPrim { func: FuncId, env: ArenaRef, cell: Option<ArenaRef> }` to `arena.rs` with export/visit/drop/kind handling; update every exhaustive `Value`/`ValueKind` match (old `interp.rs` treats `StgPrim` as non-callable/non-scalar and faults "unexpected STG primitive value") so the old path compiles and behaves unchanged.
- `TestRunner` (created in this task because `eval`/`materialize` are available; Task 10 adds `run_io` on top):
  ```rust
  #[cfg(any(test, feature = "test-support"))]
  pub(crate) struct TestRunner<T: Transcendental, const BUF: usize> {
      prog: crate::backend::stg::CoreProgram,
      vm: crate::vm::Vm<T, BUF>,
      result: Option<ArenaRef>,
  }
  impl<T, const BUF> TestRunner<T, BUF> {
      pub(crate) fn new(ir: &Ir, config: WorldConfig<T>) -> Result<Self, CompileError>; // WorldState seat + CoreProgram::from_ir
      pub(crate) fn from_source(decls: &str, expr: &str, mode: Mode, config: WorldConfig<T>) -> Result<Self, CompileError>; // compile_eval (Task 9 switches to compile_eval_stg)
      pub(crate) fn eval(&mut self, name: &str) -> Result<ArenaRef, Fault>; // eval_program; stores result
      pub(crate) fn result(&self) -> Option<ArenaRef>;
      pub(crate) fn materialize(&mut self, r: ArenaRef) -> Result<MaterializedValue<T>, Fault>;
      pub(crate) fn arena(&self) -> &Arena<Value<T>>;
      pub(crate) fn vm(&self) -> &Vm<T, BUF>;
      pub(crate) fn vm_mut(&mut self) -> &mut Vm<T, BUF>;
  }
  ```

- [ ] **Step 1: Write failing tests** in `rill-lang/src/tests/stg_machine.rs`:
  - `stg_machine_constructs_case_and_halts`: hand-built `CoreProgram` with `Ctor` and `Case`; evaluate via `run_core_for_tests`, assert the chosen alt and Halt result.
  - `stg_machine_applies_closure_captures_and_argument`: closure capture + apply → result.
  - `stg_force_frame_forces_bang`: `let !x = ...` style/via source `let !x = 1.0 + 2.0 in x` and a strict binding that faults; assert `NotMaterializable`/fault timing equals old backend.
  - `stg_force_timing_matches_old_backend`: run source with thunk side effect (use a callback/effect or `error` in unused lazy binding) through old and new paths; assert same behavior.
  - `stg_thunk_update_and_black_hole`: source `let x = 1.0 + 2.0 in x + x` and `let a = a in a` / mutual cycle; assert memo once and bottom/black-hole outcome.
  - `stg_fault_unwinds_frames_once`: `error "boom"` inside nested application; assert `Fault::User` and registers/cells/drops empty after unwind.
  - `stg_materialize_deep_list_without_stack_overflow`: materialize a long list (e.g. via translated constructor chain) on a 256 KiB thread without overflow.
  - `stg_test_runner_smoke_eval_materialize`: `TestRunner::from_source`, `eval("entry")`, `result() == Some(r)`, `materialize(r)` returns the expected value.
- [ ] **Step 2: Run target tests — fail.**
- [ ] **Step 3: Implement `runtime.rs`, `machine.rs` (including `run_core_for_tests`), `materialize.rs`, `Value::StgPrim`, `test_runner.rs`** (minimal prim handling for `Prim::AddInt`, `Prim::SubInt`, `Prim::EqInt`, `Prim::Fault` so machine tests compile/run; other prims return a latched fault naming `Prim` until their port task).
- [ ] **Step 4: Run target tests — pass.** Run release gate; failing set unchanged.
- [ ] **Step 5: Commit**
```bash
cargo fmt
git add rill-lang/src/arena.rs rill-lang/src/ir.rs rill-lang/src/program.rs rill-lang/src/lib.rs rill-lang/src/test_runner.rs rill-lang/src/backend/stg rill-lang/src/tests/mod.rs rill-lang/src/tests/stg_machine.rs
git commit -m 'feat(rill-lang): add explicit-frame STG machine, TestRunner, and materialization'
```

---

### Task 4: Port numeric, comparison, conversion, show, literal, and fault primitives

**Files:**
- Modify: `rill-lang/src/backend/stg/prim.rs` (new; split runtime primitive implementations out of `runtime.rs`), `runtime.rs` (dispatch to `prim`), `machine.rs` (if demand metadata needs entries)

**Interfaces:**
- Consumes: `PrimResult`, `PrimState`, `Vm`, `materialize`, `eval` from Task 3.
- Produces: pure implementations for scalar-track prims: `Prim::{NegateInt,NegateInteger,NegateDouble,AbsInt,AbsInteger,AbsDouble,SignumInt,SignumInteger,SignumDouble,LtInt,LtInteger,LtDouble,LtChar,EqInt,EqInteger,EqDouble,EqChar,QuotInt,QuotInteger,RemInt,RemInteger,DivInt,DivInteger,ModInt,ModInteger,ToIntegerInt,ToIntegerInteger,AddInt,AddInteger,SubInt,SubInteger,MulInt,MulInteger,AddDouble,SubDouble,MulDouble,DivDouble,RecipDouble,FromIntegerInt,FromIntegerInteger,FromIntegerDouble,FromRationalDouble,ShowDouble,ShowInt,ShowInteger,IntegerTag,IntegerMagnitudeBytes,Gcd,RatioPercent,Compare,Fault,SetError,ArrayHoleFault,StringLit,IntegerLit,Opaque,ReadParam}` with the exact results/fault messages of the old `exec_value_call_builtin` arms; buffer-track and collection/effect prims are later tasks. No callbacks.
- `Show*` build `[Char]` cons chains; `StringLit`/`IntegerLit` produce existing `Value` shapes; `Compare` uses structural total order; `Fault`/`SetError`/`ArrayHoleFault` latch faults with exact old messages.

- [ ] **Step 1: Tests** in `stg_runtime.rs` (new; `#[path = "stg_runtime.rs"] mod stg_runtime;`) using `compile_eval`/translation/`eval`/`materialize`:
  - `stg_numeric_arithmetic_tracks`: Int/Integer/Double/Char literals, wrapping Int arithmetic, exact Integer, Double arithmetic, division faults on zero, `div`/`mod` floor vs `quot`/`rem`, `minBound` behavior, `recip`, `abs`/`signum`.
  - `stg_comparison_and_literal_tests`: `eq`/`lt`/literal pattern tests, `NaN` semantics for Double equality.
  - `stg_show_and_integer_tag`: `show` for Int/Integer/Double (exact bignum show), `integerTag`, `integerMagnitudeBytes`, string chains; assert the materialized `[Char]` cons chain decodes to the expected text (small test helper `materialized_text` over `MaterializedValue::Cons`/`Sum`/`IntHash`, not a world/result accessor).
  - `stg_fault_and_error_message`: `error "boom"` materializes/faults with exact message; non-exhaustive case; array hole.
  - `stg_read_param_at_execution`: `?level` declaration/default and `set_param` on `Vm` changes result.
- [ ] **Step 2: Run tests — fail (prims unimplemented).**
- [ ] **Step 3: Implement each `Prim` arm** by moving logic from old `exec_value_call_builtin` into `prim.rs` as functions over `(&CoreProgram, &mut Vm, prim, args) -> PrimResult`; no recursion into machine; where old code called `force`, operands are already demanded per `demand_mask`.
- [ ] **Step 4: Run new tests + gate; commit**
```bash
cargo fmt
git add rill-lang/src/backend/stg rill-lang/src/tests/stg_runtime.rs rill-lang/src/tests/mod.rs
git commit -m 'feat(rill-lang): port numeric, comparison, show, literal, and fault primitives'
```

---

### Task 5: Port collections, arrays, and higher-order callback primitives

**Files:**
- Modify: `rill-lang/src/backend/stg/prim.rs`, `runtime.rs`, `machine.rs`
- Test: `rill-lang/src/tests/stg_runtime.rs`

**Interfaces:**
- Consumes: `PrimState` callback protocol, `hold`/`Frame::Prim`.
- Produces: collection/array prim implementations: `Cons`, `LazyCons`, `Head`, `Tail`, `Length`, `ListEmpty`, `Map`, `Filter`, `ConcatMap`, `AppendList`, `ListRange`, `ConcatString`, `ArrayFromList`, `ArrayBounds`, `ArrayElems`, `ArrayIndexFlat`, `ArrayUpdate`, `ArrayAccum`, `ArrayFromListChecked`, `ArrayFromAssocs`, `ArraySeed`, `ArrayFromBuffer`/`BufferFromArray` bridge (buffer parts may remain in Task 6).
- Callback primitives (`Map`, `Filter`, `ConcatMap`, `ArrayAccum`) return `PrimResult::Callback { callee, arg }` and store iteration state in `PrimState`; resume collects results and returns next callback or final value. Lazy tail/fields are not forced; cons chains built directly; `arrayFromAssocs` uses one shared lazy hole thunk (the synthetic hole fragment) so wide sparse arrays are cheap.
- `demand_mask` forces list operands/heads as old `exec_value_call_builtin` did, not tails of `LazyCons`.

- [ ] **Step 1: Tests** in `stg_runtime.rs`:
  - `stg_list_collections_and_hof`: `length`/`head`/`tail`/`map`/`filter`/`concatMap`/`++`/`listRange`/`show` on lists; assert order, laziness of `:` tail (`take`/infinite producer) where available, shared element ownership/no leaks (`arena.live` accounting).
  - `stg_array_storage_primitives`: `arrayFromList`, `arrayFromListChecked` padding holes, `arrayFromAssocs` sparse, `arrayIndexFlat`/`arrayUpdate`/`arrayAccum`, bounds/elems, out-of-range faults.
  - `stg_deep_fold_on_small_stack`: 1000-element array/list `length`/`foldl` on a 256 KiB thread through `TestRunner::from_source`; no stack overflow. Also add `stg_array_from_assocs_wide_range_builds_cheaply_on_default_stack` using `TestRunner::from_source` for the same program as the existing debug reproducer `array_from_assocs_wide_range_with_few_assocs_builds_cheaply`, run without an enlarged stack (the existing old-path reproducer is left untouched until the old/new switch).
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement prims and callback `PrimState` variants**; move `pooled_elems_of`/`alloc_cons_chain`/`collect_cons_chain` logic into new runtime helpers (avoiding native recursion in forcing tails by driving machine callbacks through frames).
- [ ] **Step 4: Run tests + gate; commit**
```bash
cargo fmt
git add rill-lang/src/backend/stg rill-lang/src/tests/stg_runtime.rs
git commit -m 'feat(rill-lang): port collections, arrays, and callback primitives to STG runtime'
```

---

### Task 6: Port buffer primitives and buffer values

**Files:**
- Modify: `rill-lang/src/backend/stg/prim.rs`, `runtime.rs`, `machine.rs`
- Test: `rill-lang/src/tests/stg_runtime.rs`

**Interfaces:**
- Consumes: `Vm::heap.page_pool`, `block_len`, existing `Value::Buffer(RegionHandle<T>)`, `buffer_math` kernels.
- Produces: `Prim::{NegateBuffer, AbsBuffer, SignumBuffer, RecipBuffer, FromIntegerBuffer, FromRationalBuffer, AddBuffer, SubBuffer, MulBuffer, DivBuffer, BufferConst, BufferUn, BufferBin, BufferFill, BufferScan, BufferFromDouble, BufferCompare, ArrayFromBuffer, BufferFromArray}`. Buffer operands are entered to WHNF by `demand_mask` before the runtime receives `Value::Buffer`; no `buffer_page` forcing shim; no implicit scalar/buffer coercion. Page-backed handles from `PagePool`, in-place kernels for mutating ops (`BufferFill`), fresh page for producing ops; `BufferScan` accumulator is local to the call.

- [ ] **Step 1: Tests** in `stg_runtime.rs`:
  - `stg_buffer_arithmetic_and_from_array`: `bufferFromDouble`, `+ - * /`/`negate`/`abs`/`signum`/`recip`/`fromInteger` on buffers, `bufferFillInPlace`, `bufferCompare`, `arrayFromBuffer`/`bufferFromArray`; assert samples equal direct `FixedBuffer` computation and page pool reclaims pages (live slots/pages balanced).
  - `stg_lazy_buffer_operand_forced_once`: `let b = bufferFromDouble 0.5 in `sine`/`bufferMul` over a lazy operand in Complete mode; correct samples and no double force.
  - `stg_buffer_scan_local_accumulator`: repeated runs are identical; scan does not leak state across runs.
  - `stg_buffer_op_on_scalar_faults`: hand-built/core op on scalar operand produces the existing buffer fault message, not panic.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement buffer prims** in `prim.rs`/`runtime.rs`; add demand metadata for buffer arguments.
- [ ] **Step 4: Run tests + gate; commit**
```bash
cargo fmt
git add rill-lang/src/backend/stg rill-lang/src/tests/stg_runtime.rs
git commit -m 'feat(rill-lang): port page-backed buffer primitives to STG runtime'
```

---

### Task 7: Port ST/STArray/STBuffer regions and `runST`/`runSTArray`

**Files:**
- Modify: `rill-lang/src/backend/stg/runtime.rs`, `prim.rs`, `machine.rs`
- Test: `rill-lang/src/tests/stg_runtime.rs`

**Interfaces:**
- Consumes: existing `Heap` region fields (`regions`, `region_ids`, `next_region`, `st_cells`, arena region tagging), `Value::Opaque(u32)` region/cell handles, `State#` as ordinary `Value::Opaque(id)`.
- Produces: `Prim::{RunST, RunSTArray, NewStRef, ReadStRef, WriteStRef, ModifyStRef, NewArrayFlat, ReadArrayFlat, WriteArrayFlat, ModifyArrayFlat, GetArrayBounds, GetArrayElems, NewArrayFromListFlat, NewBuffer, BufferFill(effect)}` implemented as ordinary runtime entries; `ModifyStRef`/`ModifyArrayFlat`/`RunST`/`RunSTArray` return `PrimResult::Callback` to apply the closure via machine frames (no recursion); `runST` enters a fresh region, applies the ST computation closure to a fresh `State#` token, discards final token, escapes returned payload, closes region releasing exactly its cells/slots; `runSTArray` freezes `STArray` result by refcount transfer; ST cells/array cells and buffer pages are region-owned. `Fault::Retry` propagation unaffected (no ST retry).

- [ ] **Step 1: Tests** in `stg_runtime.rs`:
  - `stg_st_ref_and_modify`: `runST (do { r <- newSTRef ...; modifySTRef r (\x -> x + 1.0); readSTRef r })` materializes expected value; state token threading works through nested binds.
  - `stg_st_array_and_runst_array`: flat array alloc/read/write/index math in language; `runSTArray` freezes to immutable array; `getBounds`/`getElems`; escaping STArray handle rejected/matches old behavior.
  - `stg_st_region_isolation_and_counters`: region counters `(next, open)` match old behavior (open == 0 after run), cells released on exit, in-region allocations not leaked; nested `runST`/region ids distinct.
  - `stg_st_buffer_in_region`: `newBuffer`/`bufferFillInPlace` in `ST` works and region release reclaims page via `PagePool`.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement ST/STArray/STBuffer runtime prims and region helpers** by moving old `exec_runst`/`finish_region`/`escape_region`/cell helpers onto `Vm` and making closure invocations return `Callback` with a `PrimState` continuation that resumes after the closure returns.
- [ ] **Step 4: Run tests + gate; commit**
```bash
cargo fmt
git add rill-lang/src/backend/stg rill-lang/src/tests/stg_runtime.rs
git commit -m 'feat(rill-lang): port ST regions and array/ref effects to STG runtime'
```

---

### Task 8: Port STM and `forkIO` effects

**Files:**
- Modify: `rill-lang/src/backend/stg/runtime.rs`, `prim.rs`, `machine.rs`
- Test: `rill-lang/src/tests/stg_runtime.rs`

**Interfaces:**
- Consumes: existing `WorldState::tx`, `WorldState::stm_store()`, `SharedValue`, `ForkQueue` behavior, `rename::Fault::Retry`.
- Produces: `Prim::{Atomically, Retry, NewTVar, ReadTVar, WriteTVar, OrElse, ForkIO}` as runtime entries returning `Callback` for the transaction/orElse action bodies. `atomically` runs attempts through machine frames with a fresh `TxLog` and fresh temporary region per attempt; `Retry` sets `retry_pending` and is consumed by the driver (not surfaced as user error); `orElse` runs left branch, on retry truncates writes and runs right; commit validates/commits through `StmStore`; `forkIO` queues an owned action copy and returns unit; forked actions are run by explicit driver helper called from `run_io` (Task 10), each in its own region with FIFO order.
- `stg_retry_is_not_a_user_fault` pins `Fault::Retry` never escapes as a materialized error and `atomically` retries/recovers.

- [ ] **Step 1: Tests** in `stg_runtime.rs`:
  - `stg_stm_tvar_transaction`: `atomically (newTVar/readTVar/writeTVar)` materializes values; pending write visible to own read before commit; transaction result crosses boundary.
  - `stg_stm_retry_and_orelse`: `orElse` runs fallback on `retry`, discards first branch writes, keeps reads; `atomically retry` with attempt bound faults cleanly rather than hanging; `stg_retry_is_not_a_user_fault`.
  - `stg_forkio_runs_in_own_region`: fork queues action, driver runs FIFO, stdout/effect order deterministic; fork queue emptied after run.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement STM/fork prims and `PrimState` continuations**; keep `Vm::retry_pending` in the machine, not world state.
- [ ] **Step 4: Run tests + gate; commit**
```bash
cargo fmt
git add rill-lang/src/backend/stg rill-lang/src/tests/stg_runtime.rs
git commit -m 'feat(rill-lang): port STM and forkIO effects to STG runtime'
```

---

### Task 9: Port streams and IO effects, generalized host FFI constructors, `?name`

**Files:**
- Modify: `rill-lang/src/backend/stg/runtime.rs`, `prim.rs`, `machine.rs`, `rill-lang/src/ffi.rs`, `rill-lang/src/arena.rs` (`PrimOp::Host(u32)`), `rill-lang/src/ir.rs` (`host_calls` table), `rill-lang/src/lower.rs`, `rill-lang/src/lib.rs`, `rill-lang/src/backend/interp.rs` (compile-only `PrimOp::Host` arm)
- Test: `rill-lang/src/tests/stg_runtime.rs`, `rill-lang/src/tests/stg_io.rs` (new; register in `tests/mod.rs`)

**Interfaces:**
- Stream prims: `Prim::{StreamFromList, StreamToList, StreamWrite, StreamRead, StreamAtEnd, StreamUnread, StreamConnect, StreamMakeInput, StreamMakeOutput}`; `StreamMakeInput`/`StreamMakeOutput`/handlers return `Callback` for wrapped actions and resume through `PrimState`; console writes append to `vm.world.stdout/stderr`; stream handles remain `Value::Opaque` with `STREAM_HANDLE_TAG`; region-scoped stream table cleanup matches old behavior.
- Host FFI constructor/function path:
  - Extend `ForeignRegistry<T>` with unified host entries usable by the new runtime:
    ```rust
    pub struct HostCall<'a, T: Transcendental> {
        pub args: &'a [HostArg<T>],
        pub params: &'a rill_core::Params,
        pub page_pool: Option<&'a mut PagePool<T>>,
    }
    pub enum HostArg<T: Transcendental> { Scalar(f64), Buffer(rill_core::memory::RegionHandle<T>) }
    pub enum HostResult<T: Transcendental> {
        Scalar(f64),
        Buffer(rill_core::memory::RegionHandle<T>),
        Builtin(Box<dyn Builtin<T>>),
    }
    impl<T: Transcendental> ForeignRegistry<T> {
        pub fn register_host_fn(&mut self, symbol: impl Into<String>, arity: usize, f: impl Fn(HostCall<'_, T>) -> Result<HostResult<T>, String> + Send + Sync + 'static);
        pub fn register_host_ctor(&mut self, symbol: impl Into<String>, arity: usize, f: impl Fn(HostCall<'_, T>) -> Result<HostResult<T>, String> + Send + Sync + 'static);
    }
    ```
    Both registrations insert the same `HostEntry` (a pure host function; "constructor" is a host function used in value/constructor position — no hidden mutation, no separate kind at runtime). `HostResult::Builtin` becomes a `Value::Builtin` instance in `Vm.world.builtins` (same instance-lifetime accounting; created outside any region, owned by the world); applying that value to a buffer in the new runtime uses the block-FFI application path (`Prim::CallForeign`, moved onto `Vm` in this task: force operands, page-backed `FixedBuffer` slices straight into `Algorithm::process`), so an `Algorithm` instance is an ordinary pure value `FixedBuffer -> FixedBuffer`. A host entry returning `Scalar`/`Buffer` builds the corresponding lifted arena value (`Double#` over `D#`, or an integer literal's declared type) or a `Value::Buffer(RegionHandle)` page from `PagePool`.
  - Language declarations keep the existing `foreign` syntax and typing; no new parser syntax is needed. Lowering gets an explicit host-calls option used by the new backend's compile entry:
    - add `Ir::host_calls: Vec<HostCallSpec { symbol: String, arity: usize }>` and a `LowerOptions { host_calls: bool }` flag threaded through `compile_to_ir_selecting_with` (default `false`, so the old path and its FFI lowering are byte-for-byte unchanged); add `compile_eval_stg`/`compile_stg` (test-support) that sets `host_calls: true` and calls the same pipeline; `TestRunner::from_source` switches to `compile_eval_stg`;
    - when the option is set, a `Decl::Foreign` with `ForeignBody::Host { symbol }` that is NOT a block-buffer FFI signature (no `FixedBuffer`/`Buffer` arrow parameter or result, as `ffi_sig_from_typeexpr` classifies it) lowers to `Op::CreateBuiltinCallable(PrimOp::Host(idx))` (where `idx` indexes `Ir::host_calls`) followed by the ordinary unary `Apply` chain for its declared signature arguments (no scalar pre-baking into `BuiltinSpec`); block-buffer FFI declarations keep their existing `BuiltinSpec`/`CallForeign` lowering (translated to `Prim::CreateBuiltin`/`Prim::CallForeign`, implemented here on the new runtime); when the option is unset, existing lowering is unchanged;
    - `PrimOp::Host(u32)` is added to `arena.rs::PrimOp` (arity from `Ir::host_calls[idx]` is not available on `PrimOp`; the `Apply` chain supplies arguments and the `Host` func entry stores `arity`, so `PrimOp::Host` currying behaves like a builtin callable of the host arity); old `interp.rs` gets a straightforward arm calling the same `ForeignRegistry` host entry (compile-only fallback, no behavioral tests);
    - Translation maps `Op::CreateBuiltinCallable(PrimOp::Host(idx))` to `FuncKind::Host { symbol, arity }`; `FuncKind::Host` runtime entry validates arity, converts `HostArg`s (force operands to WHNF per `demand_mask`, accept `Double`/`Int` scalar payloads and `Value::Buffer`; reject others with a latched fault), passes current `vm.world.params`, and rebuilds `HostResult` into arena values. If the existing `ffi_sig_from_typeexpr`/FFI lowering rejects a non-buffer host signature, add acceptance under `host_calls` mode (the declaration's type is still checked by the normal signature rule). Host calls never touch external-world I/O state (only read `params`).
  - `?name` (`Expr::ActorParam`) continues to lower to `Prim::ReadParam(idx)`; runtime reads `vm.world.param_value(&ir.params[idx].name)` at execution time, and the resulting value is passed as an ordinary argument to host/regular functions/constructors. `stg_host_constructor_receives_dynamic_param` sets a parameter via `Vm::set_param` and observes it as the constructor argument; a second assertion uses a host constructor returning a `Builtin` (`Algorithm`) and applies it to a buffer through `Apply`/`CallForeign`.
- `run_io` is in Task 10; this task only makes effects callable as primitives and exposes a test driver that applies an IO action to the world token through machine frames.

- [ ] **Step 1: Write failing tests** in `stg_io.rs`:
  - `stg_stdio_write_and_console`: `main = do { write (Just "hi") stdout; return () }` evaluated as action value then applied to world; stdout == ["hi"]; `Nothing` closes sink/inert console.
  - `stg_stream_from_list_readall_connect`: memory stream roundtrip, `readAll`, `atEnd`/`unread` pushback, `connect`; region cleanup after action.
  - `stg_make_input_output_stream_callbacks`: `makeInputStream` action returns Just/Nothing and `makeOutputStream` handler writes; driven through frames without native stack growth (multi-element stream).
  - `stg_stdin_read_lines`: injected stdin lines read as Strings, EOF after.
  - `stg_host_constructor_receives_dynamic_param`: host constructor/function registered in `ForeignRegistry`, language `foreign` declaration compiled through `compile_eval_stg` and called with `?level`; result reflects `set_param("level", ...)`; call goes through `FuncKind::Host`/unified table (assert `CoreProgram` funcs contains a Host entry). Also register a host constructor returning `HostResult::Builtin` (e.g. wrapping a `rill-core-dsp` filter or a test `Builtin` implementation), apply the resulting value to a buffer, and assert the produced samples — proving an `Algorithm` is a pure value. Test and `HostResult::Builtin` path compile/run with the `dsp`/test features used by the suite; if a real DSP type is unavailable under the test feature set, build a minimal `Builtin` impl in the test.
  - `stg_foreign_block_builtin_still_works`: existing `ForeignRegistry::register_block` + `foreign` declaration (Buffer-arrow signature) works through new runtime (buffer arrow call via `CreateBuiltin`/`CallForeign`); compare samples with direct `Algorithm::process`/old path.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement stream/IO prims, host registry entries, host constructor lowering/typing, and execution-time `ReadParam`**; make sure old `Start`/`apply` to world token is an ordinary machine call path with no IO-specific interpreter branch.
- [ ] **Step 4: Run tests + gate; commit**
```bash
cargo fmt
git add rill-lang/src/backend/stg rill-lang/src/ffi.rs rill-lang/src/arena.rs rill-lang/src/ir.rs rill-lang/src/lower.rs rill-lang/src/lib.rs rill-lang/src/backend/interp.rs rill-lang/src/tests/mod.rs rill-lang/src/tests/stg_io.rs rill-lang/src/tests/stg_runtime.rs
git commit -m 'feat(rill-lang): port IO/streams and add unified host FFI constructor path'
```

---

### Task 10: `TestRunner`, `run_io`, two-stage `main`, and materialized result boundary

**Files:**
- Modify: `rill-lang/src/test_runner.rs` (`run_io`/`TestRunner::run_io`), `rill-lang/src/backend/stg/mod.rs`, `machine.rs`, `materialize.rs`, `rill-lang/src/lib.rs`
- Test: `rill-lang/src/tests/stg_io.rs`, `rill-lang/src/tests/stg_runtime.rs`

**Interfaces:**
- Consumes: `TestRunner`/`eval_program`/`materialize` from Task 3; `run_io` uses the ordinary `Apply` path on the action value and `unIO` newtype unwrap.
- Produces:
  ```rust
  pub(crate) fn run_io<T, const BUF: usize>(
      ir: &Ir, vm: &mut Vm<T, BUF>, action: ArenaRef,
  ) -> Result<MaterializedValue<T>, Fault>;
  pub(crate) fn run_io_program<T, const BUF: usize>(
      prog: &CoreProgram, vm: &mut Vm<T, BUF>, action: ArenaRef,
  ) -> Result<MaterializedValue<T>, Fault>;
  // TestRunner gains:
  impl<T, const BUF> TestRunner<T, BUF> {
      pub(crate) fn run_io(&mut self, action: ArenaRef) -> Result<MaterializedValue<T>, Fault>;
  }
  ```
  `run_io` opens an IO region, obtains the world token as an ordinary arena value, applies the `IO t` action (forcing it to WHNF/newtype unwrap `unIO`) to the world token using the machine's ordinary call path, forces the resulting pair, materializes its payload BEFORE closing the IO region, closes the region releasing everything else, drains queued `forkIO` actions in their own regions, and returns the materialized payload. The world token is created outside the IO region (as old `world_token_ref` does) and reused across runs; `Vm::region_counters()` is the diagnostic used by tests. `eval` does not require `WorldState`/IO; it evaluates the named binding's value at base 0 in `test` world parameters (params can be supplied via `Vm`). `run_io` works in Complete and Realtime modes.
- No `main`/`io_result` fields on `WorldState`; old `Vm.main`/`Vm.io_result` stay only for legacy old-path tests until switch (not used by new path).
- `TestRunner` keeps `Vm` (heap/arena) alive after `eval`, and every `materialize(r)` works on arbitrary live `ArenaRef`s (nested sums, lists, arrays, buffers). `Fault` returned unchanged; `ProcessError` mapping at the runner boundary stays in old path.

- [ ] **Step 1: Write failing tests:**
  - `stg_eval_returns_arena_ref_and_test_runner_keeps_heap_alive`: `TestRunner::from_source` compiles an expression, `eval("entry")`, assert `result() == Some(r)`, materializes `r`, then materializes a nested field `ArenaRef` obtained from the still-live arena (e.g. tuple element), and materializes an arbitrary separate `ArenaRef` the test independently allocated in the live heap.
  - `stg_run_io_returns_materialized_payload_before_region_close`: `main = do { write (Just "a") stdout; return (listArray ((0,2)) [1.0,2.0,3.0]) }`; `TestRunner::from_source` compiles the program, `runner.eval("main")` returns the action `ArenaRef` without running effects, `runner.run_io(action)` returns materialized `Array` with bounds/elements and stdout ["a"]; `runner.vm().region_counters() == (1, 0)`; arena live count contains only world/result baseline per old test expectations (reuse `io_is_a_region` accounting concept).
  - `stg_main_value_then_apply_is_two_stages`: `runner.eval("main")` returns an action `ArenaRef` without running effects (stdout empty); only `runner.run_io(action)` produces stdout and payload.
  - `stg_materialize_rejects_closure_with_fault`: result of `\x -> x` or builtin callable -> `Err(Fault::NotMaterializable { .. })`.
  - `stg_buffer_result_is_materialized_copy`: expression returning a buffer -> `MaterializedValue::Buffer(samples)` equal to direct samples; after `run_io`/region close the copy is independent.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement `run_io`/`run_io_program` and `TestRunner::run_io`**; factor the machine loop so `eval` and `run_io` share it; implement materialization forcing through machine frames (no recursion into `force`).
- [ ] **Step 4: Run tests + gate; commit**
```bash
cargo fmt
git add rill-lang/src/test_runner.rs rill-lang/src/backend/stg rill-lang/src/lib.rs rill-lang/src/tests/mod.rs rill-lang/src/tests/stg_io.rs rill-lang/src/tests/stg_runtime.rs
git commit -m 'feat(rill-lang): add TestRunner, two-stage main, and materialized run_io result'
```

---

### Task 11: Parity harness, cross-backend checks, and backend docs

**Files:**
- Create: `rill-lang/src/tests/stg_parity.rs` (register in `tests/mod.rs`)
- Modify: `rill-lang/src/backend/stg/mod.rs` (docs), `docs/superpowers/specs/2026-12-18-execution-backend-design.md` (status/actual names), `docs/superpowers/plans/2026-12-18-execution-backend.md` (checkboxes/status)
- Test: `rill-lang/src/tests/stg_parity.rs`

**Interfaces:**
- Consumes: old `test_eval`/`exec_entry` and old arena inspection; new `TestRunner`/`eval`/`run_io`/`materialize`.
- Produces: a differential parity harness with a curated corpus of source programs covering: literals/arithmetic/show, lists/HOF/arrays, duplicate `sample_rate`/parameters, `?name` param, buffers/FFI block, ST/STRef/STArray/runSTArray, STM/TVar/retry/orElse/forkIO, streams/stdin/stdout/makeInputStream/makeOutputStream, lazy thunk sharing/black holes. For each program, run old value path and new `TestRunner`/`run_io`, compare materialized structure/values and captured stdout; mismatches panic with program name and diff.
  - Deep-stack parity: run the source of `array_from_assocs_wide_range_with_few_assocs_builds_cheaply` and a 1000-element fold through `TestRunner::from_source` on a 256 KiB thread; no stack overflow. The new backend's `run_io` is the two-stage entry (`eval("main")` then `run_io(action)`).
  - Tests assert `TestRunner`/`run_io` are used only through the new API (no `WorldState::main/result` references in new tests).

- [ ] **Step 1: Write parity tests — expect a few gaps initially; fix implementation or translation for each true divergence (never weaken the assertion or mark ignored).**
- [ ] **Step 2: Run new tests + full release gate + `cargo test -p rill-core --lib` + `cargo check --workspace --all-features`; compare failing-name set with `comm -13` against baseline `/tmp/opencode/gate-split.txt` (must be empty); remove any probe files.**
- [ ] **Step 3: Update docs** (design status: implemented new backend path, old path remains fallback; list module names/interfaces; note `ProgramRunner` switch is a separate follow-up decision) and check off plan tasks.
- [ ] **Step 4: Commit**
```bash
cargo fmt
git add rill-lang/src/backend/stg rill-lang/src/tests/mod.rs rill-lang/src/tests/stg_parity.rs docs/superpowers/specs/2026-12-18-execution-backend-design.md docs/superpowers/plans/2026-12-18-execution-backend.md
git commit -m 'test(rill-lang): add STG backend parity harness and document execution backend'
```

---

## Self-Review

- **Spec coverage:** state split/WorldState external-only → Task 1; unified core IR/one call form → Task 2; runtime/FFI protocol + explicit-frame machine + `State#`/IO ordinary calls → Tasks 3–9; generalized constructors/functions via unified FFI + host ctor + `?name` → Task 9; `eval`, `run_io`, `MaterializedValue`, `TestRunner`, two-stage `main`, heap alive, materialized results → Tasks 3, 10; parity/old-path untouched/docs → Task 11. (A host-call `?name` lowering path is covered by Task 9's `compile_eval_stg` option; `Prim` has no `NilOp` — `Nil` is `Ctor(Nil)`.)
- **Step scan:** every task names exact files, interfaces, tests, commands and commit message; no TBD/placeholders. Bodies are left to implementer where signatures + tests determine them; only protocol/frame types are spelled out.
- **Type consistency:** `Vm`/`Heap`/`Machine`, `StgOp`/`StgStmt`/`CoreBlock`/`CoreFragment`/`FuncKind`/`Prim`/`CoreProgram`, `PrimResult`/`PrimState`, `Frame`/`ResumePoint`, `MaterializedValue`, `TestRunner`, `eval_program`/`eval`/`run_io_program`/`run_io` are defined once and reused unchanged.
- **Review Focus coverage:** strictness/thunk update → Task 3 `stg_force_timing_matches_old_backend`/`stg_thunk_update_and_black_hole` + Task 6 `stg_lazy_buffer_operand_forced_once`; fault/retry → Task 3 `stg_fault_unwinds_frames_once` + Task 8 `stg_retry_is_not_a_user_fault`; callbacks/depth → Task 5 `stg_deep_fold_on_small_stack` + Task 9 `stg_make_input_output_stream_callbacks`; region/IO payload → Task 10 `stg_run_io_returns_materialized_payload_before_region_close` + `stg_eval_returns_arena_ref_and_test_runner_keeps_heap_alive`; host constructor/`?name` → Task 9 `stg_host_constructor_receives_dynamic_param`.
- **Scope note:** Switching `ProgramRunner` to the new backend and removing the old interpreter is intentionally outside this plan (spec non-goal); Task 1 already removes result/heap/machine fields from `WorldState`, and Task 10 provides the new result API. A follow-up plan will flip `ProgramRunner`/`test_eval` once parity is confirmed.
