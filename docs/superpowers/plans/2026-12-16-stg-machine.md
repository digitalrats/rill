# STG-like Core IR and Explicit-Frame Machine Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the 51-variant `ValueInstr`/`ValueTerm` IR and the native-recursive interpreter with a single STG-like statement form and one explicit-frame trampoline machine.

**Architecture:** The value track becomes a block graph whose only statement is `Stmt::Let { dst, rhs }`; every operation is data in `Rhs::Prim { op, args }`, control is `Term::Case`/`Term::Return`/`Term::Fault`, and forcing happens when the machine enters a value (never as a separate instruction). The interpreter becomes one `Machine` loop with an explicit `Vec<Frame>` stack in `WorldState`; closures, thunks, applications, primitives and foreign/effect callbacks all transition the machine instead of recursively calling `run_call`/`force`.

**Tech Stack:** Rust 2018, `rill-lang`, `rill-core`; existing arena/RC/`Value` representation unchanged.

**Spec:** `docs/superpowers/specs/2026-12-16-stg-machine-design.md`

## Global Constraints

- Haskell 2010 Report is normative; GHC 9.10.3 is measurement only. No new language surface, parser or AST changes.
- No `unsafe`; `rill-lang` has `#![deny(unsafe_code)]`. No blanket `#[allow(...)]`.
- No parallel representation for simple types: literals use the existing `#`-types (`Int#`, `Double#`, `Char#`, `ByteArray#`) and the existing `Value` payloads (`IntHash`, `DoubleHash`, `CharHash`, `Bytes`).
- A call is unary; `ValueApply`/`App` takes at most one argument.
- Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --lib`; also `cargo test -p rill-core --lib`.
- Judge behaviour regressions by failing-name SET (`comm -13` against `/tmp/opencode/gate-reg1.txt`), never by counts.
- Never use `git checkout <file>` or `git restore <file>`; keep backups in `/tmp/opencode`.
- Probe files use `zz_*.rs` and MUST be deleted before commit.
- Documentation and code comments in English. Run `cargo fmt` before every commit.
- Commit messages: one line, single quotes, English.

## Review Focus

1. **Thunk update ownership**: after memoizing a forced thunk, its cell owns the result and the frame stack owns no stale refs; two thunks sharing a cell both see the memo (no double force).
2. **Fault propagation through frames**: `error`/non-exhaustive/array-hole/arena-exhaustion travels as `Fault`, unwinding frames and releasing fragment registers/cells exactly once.
3. **Lazy application of a non-closure callee**: applying a `BuiltinCallable`/effect/`Bottom`/already-thunk must give the same observable result as before in both `Complete` and `Realtime` (effects still run, thunks still memoize).
4. **Higher-order primitive callbacks**: `map`, `filter`, `concatMap`, `arrayAccum`, STM/IO/stream continuations call back into language closures without returning to the native stack.
5. **Strict mode**: `{-# MODE realtime #-}` emits no lazy closure/thunk and still rejects recursion; the explicit stack stays statically bounded.

---

### Task 0: Record baseline

**Files:** none (measurement).

- [ ] **Step 1: Run the release gate and save output**

```bash
cd /home/mikek/Projects/digitalrats/rill
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --lib > /tmp/opencode/stg-baseline-gate.txt 2>&1
grep -E '^test result:' /tmp/opencode/stg-baseline-gate.txt
```

Expected: `0 failed; 0 ignored` and the same passed count as `/tmp/opencode/gate-reg1.txt` (1439 at plan time).

- [ ] **Step 2: Record the debug stack overflow**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --lib array_from_assocs_wide_range_with_few_assocs_builds_cheaply 2>&1 | tail -5
```

Expected: `has overflowed its stack` (this is the defect Task 4 fixes).

- [ ] **Step 3: Commit nothing**

---

### Task 1: Define the STG core IR types

**Files:**
- Modify: `rill-lang/src/ir.rs` (add core types; keep `ValueInstr`/`ValueTerm` until Task 2)
- Test: `rill-lang/src/ir.rs` `#[cfg(test)] mod stg_core_tests`

**Interfaces:**
- Produces:
  ```rust
  pub enum Lit { Int(i64), Double(f64), Char(u32), Bytes(Vec<u8>) }
  pub enum Atom { Reg(usize), Lit(Lit) }
  pub enum Rhs {
      Atom(Atom),
      Con { tag: u32, fields: Vec<Atom> },
      Closure { fragment: u32, captures: Vec<Atom>, lazy: bool },
      Prim { op: Op, args: Vec<Atom> },
  }
  pub struct Alt { pub tag: Option<u32>, pub target: usize } // None = wildcard/else
  pub enum Stmt { Let { dst: Option<usize>, rhs: Rhs } }
  pub enum Term {
      Jump(usize),
      Case { scrut: Atom, alts: Vec<Alt> },
      Halt, // no successor; the walk's held value is the body result
  }
  ```
  `Op` is pure operation kind; atoms travel in `Rhs::Prim.args`. There is no
  arithmetic/comparison/conversion variant family: those operations already
  live in `ValueBuiltinOp` (the per-track instance-body primitives) and are
  reached through `Op::Builtin`:
  ```rust
  pub enum Op {
      Apply { lazy: bool },
      Compare(CmpOp), // structural total order (literal pattern tests)
      CallForeign,
      CreateBuiltin(usize),
      CreateBuiltinCallable(crate::arena::PrimOp),
      ReadParam(usize),
      ReadCell(usize),
      WriteCell { cell: usize },
      BindCell,
      Project(usize),
      UpdateField { field: usize },
      Unwrap,
      Move,
      Drop,
      Demand,
      Fault,
      SetError,
      ArrayHoleFault,
      StringLit(String),
      IntegerLit(Box<BigInt>),
      Opaque(u32),
      Nil,
      BufferConst(f64),
      BufferUn(UnOp),
      BufferBin(BinArith),
      BufferFill,
      BufferScan,
      Builtin(ValueBuiltinOp),
      Effect(ValueEffectOp),
  }
  ```
  `Op::Demand` and `Op::Nil` are temporary shims for the mechanical migration; Task 4 deletes `Demand`, Task 5 audits `Nil` (kept only if the list's dedicated `Value::Nil` needs it). `Op::Apply { lazy }` keeps `ValueInstr::ValueApply`'s four-way decision unchanged until Task 3/4. The `ValueBuiltinOp` primitives are the operation values for arithmetic.

- [ ] **Step 1: Add the types to `rill-lang/src/ir.rs`** with English doc comments. `Lit` comments must state it uses the existing `#`-types (`Int#`/`Double#`/`Char#`/`ByteArray#`) and that lifted values are `Con` over these atoms.
- [ ] **Step 2: Add unit test** in `ir.rs`:
  ```rust
  #[test]
  fn stg_core_constructs() {
      let s = Stmt::Let { dst: Some(1), rhs: Rhs::Prim { op: Op::Builtin(ValueBuiltinOp::AddInt), args: vec![Atom::Reg(0), Atom::Lit(Lit::Int(1))] } };
      let t = Term::Case { scrut: Atom::Reg(1), alts: vec![Alt { tag: Some(0), target: 2 }] };
      let _ = (s, t, Op::Builtin(ValueBuiltinOp::EqInt));
  }
  ```
- [ ] **Step 3: Run `cargo test -p rill-lang --lib stg_core_constructs`** — PASS.
- [ ] **Step 4: Commit**

```bash
cargo fmt
git add rill-lang/src/ir.rs
git commit -m 'feat(rill-lang): add STG core IR types and unified Op table'
```

---

### Task 2: Switch IR blocks to Stmt + Term and migrate lowering/interpreter mechanically

**Files:**
- Modify: `rill-lang/src/ir.rs` (delete `ValueInstr`, `ValueTerm`, `ValueInstr` methods; `ValueBlock.instrs: Vec<Stmt>`, `ValueBlock.term: Term`; `FragmentBody`/`FragmentIr` unchanged shape)
- Modify: `rill-lang/src/lower.rs` (replace every `emit_value(ValueInstr::…)` with the new `emit_*` helpers; replace `set_value_term(ValueTerm::…)` with `Term::…`)
- Modify: `rill-lang/src/backend/interp.rs` (`run_blocks`/`exec_value_instr` → `run_blocks`/`exec_stmt`; still recursive calls to existing helpers in this task)
- Modify tests in `rill-lang/src/tests/{closes,product_pattern,ffi,atan2_lang_op,integer_constructors,fractional_transformer,bang_patterns,data_strict_fields,strict_policy}.rs`, `rill-lang/tests/{literals_are_constructed.rs,smooth_is_a_block_scan.rs}`, and `rill-lang/src/lib.rs` (instruction-shape assertions)

**Interfaces:**
- Consumes `Stmt`/`Rhs`/`Atom`/`Lit`/`Term`/`Alt`/`Op` from Task 1.
- Produces lowerer helpers in `lower.rs` (used by all lowering sites):
  ```rust
  fn atom(r: usize) -> Atom { Atom::Reg(r) }
  fn emit_let(&mut self, dst: Option<usize>, rhs: Rhs)
  fn emit_prim(&mut self, dst: usize, op: Op, args: Vec<Atom>)
  fn emit_con(&mut self, dst: usize, tag: u32, fields: Vec<Atom>)
  fn emit_closure(&mut self, dst: usize, fragment: u32, captures: Vec<Atom>, lazy: bool)
  ```
- `ValueBlock`:
  ```rust
  pub struct ValueBlock { pub instrs: Vec<Stmt>, pub term: Term }
  ```
  `Stmt` has only the `Let` form; control forms live in `Term` (emitted
  through `set_term`). This keeps block-level control explicit and removes the
  old `Fallthrough`/`BranchCtor`/`Halt` names.

**Mapping (exact, no heuristics):**
- `ValueConstInt/Double/Bytes` (unlifted payload) → `Rhs::Atom(Atom::Lit(Lit::Int/Double/Bytes))`; a lifting `ValueConstructSum` over that payload becomes `Rhs::Con { tag, fields: vec![Atom::Lit(...)] }`. `ValueConstChar` uses `Lit::Char`.
- `ValueConstVoid` → `Rhs::Con { tag: 0, fields: vec![] }` (unit is `Sum(0, [])`).
- `ValueConstString` → `Rhs::Prim { op: Op::StringLit(String), args: vec![] }` (runtime builds the `[Char]` cons chain once).
- `ValueConstOpaque` → `Rhs::Prim { op: Op::Opaque(u32), args: vec![] }`.
- `ValueConstInteger` → `Rhs::Prim { op: Op::IntegerLit(Box<BigInt>), args: vec![] }` (runtime existing `alloc_integer`, preserving the exact `IS`/`IP`/`IN` value shape).
- `ValueProject/UpdateField/Unwrap/Move/Drop/BindCell/ReadCell/WriteCell` → `Stmt::Let` with `Op::…` mapping above.
- `ValueApply` → `Rhs::Prim { op: Op::Apply { lazy }, args: vec![callee, arg?] }` (the machine interprets `lazy` exactly as `ValueInstr::ValueApply` did; Task 4 removes the flag when thunking is expressed by `Closure`/`Case`).
- `ValueMakeClosure` → `Rhs::Closure { fragment, captures: env_fields.map(Atom::Reg), lazy }`.
- `ValueForce` → `Rhs::Prim { op: Op::Demand(Atom::Reg(src)), args: vec![] }` (Task 4 removes it by making `Case`/`App`/`Prim` force their atoms).
- `ValueAdd..ValueMod`, `ValueCompare3`, `ValueCompareBigInt` → **deleted** (the class-method `ValueBuiltinOp` primitives execute these operations already; 0 lowering emission sites).
- `ValueCompare` (only emitted by the literal-pattern test) → `Rhs::Prim { op: Op::Compare(op), args: vec![Atom::Reg(a), Atom::Reg(b)] }` (structural total order, used only by literal pattern tests).
- `ValueNot` → **deleted**: `not` becomes an ordinary Prelude definition (`not b = if b then False else True`) and the by-name lowering arm in `lower.rs` is removed.
- `ValueFromInteger`/`ValueFromRational` → `Rhs::Prim { op: Op::Builtin(FromInteger* / FromRationalDouble), args: vec![Atom::Reg(src)] }`; the negated-literal `ValueSub` → `Op::Builtin(SubInt/SubInteger/SubDouble)` on the operand's track. Pattern literal lifting uses `Rhs::Con { tag: 0, fields: [lit] }`.
- `ValueConstructSum` → `Rhs::Con { tag: ctor, fields: payload.map(Atom::Reg) }`.
- `ValueConstructCons` → `Rhs::Prim { op: Op::Builtin(ValueBuiltinOp::LazyCons), args: vec![head, tail] }`.
- `ValueConstructNil` → `Rhs::Prim { op: Op::Nil, args: vec![] }` (lists are dedicated `Value::Nil`/`Cons` variants; `Op::Nil` allocates `Value::Nil`).
- `ValueBufferConst/Un/Bin/Fill/Scan` → `Op::BufferConst/BufferUn/BufferBin/BufferFill/BufferScan`.
- `ValueCallForeign` → `Rhs::Prim { op: Op::CallForeign, args: vec![callee, arg?] }`.
- `ValueCreateBuiltin`/`ValueCreateBuiltinCallable` → `Rhs::Prim { op: Op::CreateBuiltin(recipe) / Op::CreateBuiltinCallable(prim), args: vec![] }`.
- `ValueReadParam` → `Rhs::Prim { op: Op::ReadParam(idx), args: vec![] }`.
- `ValueFault` → `Rhs::Prim { op: Op::Fault, args: vec![Atom::Reg(src)] }` (message atom; leaves dst unset, as before).
- `ValueSetError`/`ValueArrayHoleFault` → `Stmt::Let { dst: None, rhs: Rhs::Prim { op: Op::SetError / Op::ArrayHoleFault, args: vec![] } }` (faults latch and stop the walk; they are operations, not terminator variants).
- `ValueEffectOp` → `Op::Effect(op)` with args as atoms.
- `ValueTerm::Fallthrough(n)` → `Term::Jump(n)`; `BranchCtor { slot, ctor, then, els }` → `Term::Case { scrut: Atom::Reg(slot), alts: vec![Alt { tag: Some(ctor), target: then }, Alt { tag: None, target: els }] }`; `Halt` → `Term::Halt` (no payload: the body's result is the value the walk holds — the last produced result or the incoming argument; there is no `Return` instruction).

- [ ] **Step 1: Migrate `ir.rs` types** and delete `ValueInstr`/`ValueTerm` and their `for_each_*` methods; keep `result_of_entry` reading `Stmt` operands/results via new small helpers on `Stmt`/`Rhs`/`Term` (`stmt_reads`, `stmt_writes`).
- [ ] **Step 2: Migrate `lower.rs`** mechanically with the helper methods above. Every `emit_value` call becomes one `emit_let`/`emit_prim`/`emit_app`/`emit_con`/`emit_closure`; every `set_value_term` call becomes `set_term`. Literal tests in lowering (`lower_tests` module) that match text `"ValueConstSum"` etc. are updated to match `Rhs::Con`/`Rhs::Atom` via helper predicates (not Debug strings).
- [ ] **Step 3: Migrate `backend/interp.rs` execution in this task without changing recursion**: rename `exec_value_instr` to `exec_stmt`; add `Op::…` dispatch that calls the existing operation functions (`exec_value_call_builtin`, `exec_effect`, buffer executors, etc.) — including the per-track arithmetic primitives that replace the deleted `ValueAdd..ValueMod`; make `run_blocks` dispatch `Term::Jump`/`Term::Case`/`Term::Halt` (answer on `Halt` is the held value) and stop on latched faults; preserve `run_call`/`force` recursion for now.
- [ ] **Step 4: Migrate tests** listed in Files. Aliases for common predicates in each test local module are acceptable; do not change behavioural assertions. `strict_policy.rs` counts `Rhs::Closure { lazy: true }` and `Op::Apply { lazy: true }` consistently with the mapping chosen in Step 3.
- [ ] **Step 5: Run unit tests and the release gate**, compare failing set against `/tmp/opencode/gate-reg1.txt` with `comm -13` (must be empty). Run the targeted debug test to confirm the stack overflow still reproduces (it is Task 4's job).
- [ ] **Step 6: Commit**

```bash
cargo fmt
git add rill-lang/src/ir.rs rill-lang/src/lower.rs rill-lang/src/backend/interp.rs rill-lang/src/lib.rs rill-lang/src/tests rill-lang/tests
git commit -m 'refactor(rill-lang): replace ValueInstr/ValueTerm with STG statements and Op primitives'
```

---

### Task 3: Introduce the explicit-frame machine (no native recursion depth)

**Files:**
- Modify: `rill-lang/src/backend/interp.rs` (add `Frame`/`FrameKind` and `Machine` driver; rewrite `run_blocks`, `run_call`, `force`, `apply_callable`, `exec_stmt` to transition through it)
- Modify: `rill-lang/src/program.rs` (add `frames: Vec<crate::backend::interp::Frame>`, cleared in `seat`/`reset`)
- Test: `rill-lang/src/tests/stg_machine.rs` (new)

**Interfaces:**
- Produces:
  ```rust
  pub(crate) enum FrameKind {
      Update { cell: ArenaRef },
      Case { scrut: Atom, alts: Vec<Alt>, base: usize },
      Apply { arg: Option<ArenaRef>, base: usize },
      Prim { op: Op, ... }, // awaiting forced argument(s) for a strict primitive
      Continue { dst: usize, base: usize }, // resume caller of a nested body
  }
  pub(crate) struct Frame { pub kind: FrameKind }
  ```
  Machine entry: `pub(crate) fn run_machine<T, const BUF: usize>(ir, world) -> Result<Option<ArenaRef>, Fault>` (top-level entry) and internal `step_enter`, `step_return`, `step_apply`, `step_prim`. Shared result register `world.machine_result` (add to `WorldState`) carries final value.
- Rule: no machine helper calls another machine helper recursively. A helper returns a `Next` action (`Enter(ArenaRef)`, `Continue { block, base }`, `Return(ArenaRef)`, `Fault(Fault)`), and only the top `loop` dispatches. `enter(ref)` forces a value in the loop: `Update` frame memoizes; `Forced`/`Forcing`/`Bottom` handled as current `force`; lazy `Value::Callable { cell: Unforced }` marks `Forcing`, pushes `Update`, and runs its fragment body; `Apply` frame binds the closure's env and argument and runs the body; `Bottom` returns `Value::Bottom`.
- `Case { scrut, alts }`: `enter(scrut)` to WHNF, then route by constructor tag (or wildcard `Alt::Ctor { tag: None, .. }`), matching current `value_reg_ctor` including `Value::Cons`=1/`Value::Nil`=0.
- Primitive operations that invoke language closures (`Map`, `Filter`, `ConcatMap`, `ArrayAccum`, STM/IO/stream callbacks, `forkIO`, `modifySTRef`/`modifyArrayFlat`) push a `Prim` continuation frame and return `Next::Enter(closure)` (or call `enter` action) rather than calling `apply_callable` recursively. A `Prim` continuation frame stores the operation and its already-evaluated arguments; when the closure result arrives, it resumes the primitive loop (which may issue the next `Enter`).
- `run_call` no longer calls `run_blocks` recursively; it pushes a frame/enters the fragment and lets the loop return the result. `force` is expressed inside the loop; keep a thin `pub(crate) fn force` wrapper that runs the machine for external callers/tests.
- Effect/stream/ST helpers that currently recurse (`run_io_action`, `run_stm_value`, `exec_atomically`, `exec_runst`, `run_forked`, `stream_read`) likewise become machine actions or callback frames. Where a helper needs a language closure result, the machine resumes it via a frame.

- [ ] **Step 1: Write the failing stack test** `rill-lang/src/tests/stg_machine.rs`:
  ```rust
  #[path = "../tests/common/mod.rs"]
  mod common;
  use common::*;

  #[test]
  fn deep_fold_over_thousand_elements_runs_on_a_small_stack() {
      let h = std::thread::Builder::new().stack_size(256 * 1024).spawn(|| {
          let src = "import Data.Array\nmain = length (arrayElems (array ((0, 999)) [(999, 3.5)]));";
          let (decls, expr) = src.rsplit_once("main = ").unwrap();
          let ir = crate::compile_eval::<f32, 256>(decls, expr.trim().trim_end_matches(';'), crate::Mode::default()).unwrap();
          let mut prog = WorldState::<f32, 256>::new(crate::program::WorldConfig {
              ffi: Some(crate::ffi::ForeignRegistry::<f32>::new()),
              params: rill_core::Params::new(common::RATE),
              ..Default::default()
          });
          crate::test_eval(&ir, &mut prog).unwrap();
          assert_eq!(un_int(&prog, prog.arena().get(prog.result().unwrap()).unwrap()), Some(1000));
      }).unwrap();
      h.join().expect("interpreter must not overflow the native stack");
  }
  ```
  Add `#[path = "stg_machine.rs"] mod stg_machine;` to `rill-lang/src/tests/mod.rs`.
- [ ] **Step 2: Run it on the current tree — FAIL with stack overflow** (proves the test measures the defect).
- [ ] **Step 3: Implement the machine loop** per Interfaces; convert `run_blocks`/`run_call`/`force`/`apply_callable`/`exec_error_latches` and the callback sites. Add `frames` to `WorldState` and clear it in `seat`/`reset` and at run end (`debug_assert!(world.frames.is_empty())`).
- [ ] **Step 4: Run the new test (256 KiB) — PASS.** Then run it with `RUST_MIN_STACK=1048576` for `array_from_assocs_wide_range_with_few_assocs_builds_cheaply` — PASS without env override.
- [ ] **Step 5: Run full release gate and compare failing sets**; also run `cargo test -p rill-core --lib`.
- [ ] **Step 6: Commit**

```bash
cargo fmt
git add rill-lang/src/backend/interp.rs rill-lang/src/program.rs rill-lang/src/tests/mod.rs rill-lang/src/tests/stg_machine.rs
git commit -m 'refactor(rill-lang): execute the value track on an explicit-frame machine'
```

---

### Task 4: Collapse forcing and buffer demand into machine entry

**Files:**
- Modify: `rill-lang/src/backend/interp.rs` (remove `buffer_page` forcing/duplicate force in `ValueBufferScan`; buffer `Op` execution receives WHNF `Value::Buffer`)
- Modify: `rill-lang/src/ir.rs` / `rill-lang/src/lower.rs` (delete `Op::Demand` and `ValueForce`-equivalent emissions: force is done by `Case`, `App`, and strict `Op`s in the machine; `buffer_page` becomes `buffer_value` over an already-entered atom, or is folded into `Op::Buffer*` handlers)
- Test: extend `rill-lang/src/tests/stg_machine.rs`

**Interfaces:**
- `Op::Demand` is deleted. Any `Stmt::Let` that existed only to force an atom is replaced by `Case` entry, or by the consumer `Op` requesting its argument value from the machine.
- `Op::Buffer*` handlers take `&Value`/`RegionHandle` obtained after the machine has entered the atom to WHNF; the buffer operand is a WHNF `Value::Buffer(handle)` (or another kind → existing `"buffer operand is not a buffer value"` fault). No `buffer_page(ir, world, Option<ArenaRef>)` sleeps in the interpreter; a `buffer_handle(&Value<T>) -> Option<RegionHandle<T>>` helper suffices.
- Remove the redundant `force_owned` in `ValueBufferScan`; the machine's strict `BufferScan` entry is the single demand point.

- [ ] **Step 1: Add tests** in `stg_machine.rs`:
  - `lazy_buffer_operand_is_forced_once`: `let b = bufferFromDouble 0.5 in bufferMul (sine ...) b` produces the right samples in `Mode::Complete`; assert no `ValueBufferScan`-style duplicate side effects (use a foreign counter or `bufferFromArray` check).
  - `buffer_op_on_scalar_operand_faults_with_buffer_message`: compile/run a buffer op at a scalar only if typing allows (hand-built IR test) → latched fault text is `buffer operand is not a buffer value`.
- [ ] **Step 2: Run tests — FAIL before the cleanup** (or pin current behavior then refactor).
- [ ] **Step 3: Remove `Op::Demand`/force instructions for buffers, rewrite buffer ops to operate on WHNF operands**; keep eager `ValueForce` semantics only where bang patterns demand them (a bang is still a strict `Op`/`Case` on entry).
- [ ] **Step 4: Gate + commit**

```bash
cargo fmt
git add rill-lang/src/backend/interp.rs rill-lang/src/ir.rs rill-lang/src/lower.rs rill-lang/src/tests/stg_machine.rs
git commit -m 'refactor(rill-lang): force operands by machine entry, not buffer_page'
```

---

### Task 5: Remove remaining legacy operation wrappers and update docs

**Files:**
- Modify: `rill-lang/src/ir.rs` (ensure sole IR forms are `Stmt`/`Rhs`/`Atom`/`Lit`/`Term`/`Op`; delete dead variants from `ValueBuiltinOp`/`ValueEffectOp` wrappers if merged)
- Modify: `rill-lang/src/backend/interp.rs` (remove dead exec paths and old comments referencing `ValueInstr`/`ValueForce`/`ValueBuffer*`)
- Modify: `docs/superpowers/specs/2026-12-16-stg-machine-design.md` (mark implemented; record actual type names)
- Test: update any remaining `format!("{instr:?}")` string checks to structural matches (`matches!(stmt.rhs, Rhs::…)`).

- [ ] **Step 1: Audit dead names** with `grep -RIn 'ValueInstr\|ValueTerm\|ValueForce\|ValueBuffer\|buffer_page' rill-lang/src rill-lang/tests` — every remaining hit must be a historical comment or gone.
- [ ] **Step 2: Delete dead variants/helpers** compiled out or unreachable; keep `ValueBuiltinOp`/`ValueEffectOp` only as sub-vocabularies of `Op` if still useful, otherwise merge fully into `Op`.
- [ ] **Step 3: Add structural pin test** in `stg_machine.rs`:
  ```rust
  #[test]
  fn no_legacy_instruction_names_in_ir_debug() {
      let ir = crate::compile_eval::<f32, 256>("", "(1.0 + 2.0 :: Double)", crate::Mode::Realtime).unwrap();
      let text = format!("{ir:?}");
      assert!(!text.contains("ValueInstr") && !text.contains("ValueTerm"));
  }
  ```
  and a test that every emitted statement is uniquely a `Stmt::Let` (construct an IR with a branch and check the IR's Debug / type-level shape).
- [ ] **Step 4: Run gate, `cargo test -p rill-core --lib`, `cargo check --workspace`, `cargo fmt --check`**, compare failing-name set.
- [ ] **Step 5: Commit**

```bash
cargo fmt
git add -u rill-lang docs
git commit -m 'refactor(rill-lang): finish STG IR cleanup and update machine docs'
```

---

## Self-Review

- **Spec coverage:** spec §1 IR core → Tasks 1–2; §2 machine → Task 3; §3 buffers → Task 4; acceptance 1–5 → Tasks 2–5.
- **Step scan:** each step names exact files, symbols and tests; no TBD/hand-wave steps.
- **Type consistency:** `Stmt`, `Rhs`, `Atom`, `Lit`, `Term`, `Alt`, `Op`, `Frame` names are defined once in Tasks 1/3 and referenced consistently.
- **Review Focus coverage:** thunk update → Task 3 `force_*` tests + stack test; fault propagation → Task 2/3 existing fault tests plus `stg_machine`; lazy non-closure callee → existing `lazy_mode`/`bang_patterns`/`strict_policy` tests plus Task 3; higher-order callbacks → existing `map`/`streams`/`stm` tests in gate; strict mode → `strict_policy.rs` updated in Task 2; buffer demand → Task 4 tests.
- **Proportion:** plan is shorter than the code it changes and contains no function bodies beyond the machine interfaces and tests.
