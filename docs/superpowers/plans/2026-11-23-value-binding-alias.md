# A Binding Is an Alias: Plan for the Value-Model Change

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make a lazily-bound name — a λ-parameter, a `let` name, and a pattern variable — an ALIAS to a value it does not own, so the value is read where it is used and never copied into a register just because it was bound.

**Architecture:** Today `value_locals` maps a name to `(register, type)`, and reading the name returns that register. A pattern variable is worse: `ValueMatch` allocates one register per CONSTRUCTOR ARITY and copies every field, even unused ones. GHC measures the opposite — `P x y -> x` marks `y` dead and never loads it. So the change replaces the placeholder with a three-case enum, `Local { Reg | Proj | Thunk }`, and reads a name by MATERIALISING from its description. `Reg` stays for everything that already works; `Proj` (a field of a value) and `Thunk` (a fragment plus captures) are new and are added strictly in that order, so every task leaves the suite green.

**Tech Stack:** Rust, `rill-lang` crate, `cargo test -r -p rill-lang --features dsp`.

**Spec:** This plan implements the decision recorded in the mind memory `allocation-is-identity-at-runtime` (points 1-5 plus the "pattern binding is an ALIAS" section). That memory is the design; this document is the sequence.

## Global Constraints

- Every behavioural claim is measured against GHC 9.10.3 at `/home/mikek/.ghcup/bin/ghc` with `-XHaskell2010`; the rill probe and the GHC probe must be the same program.
- Regressions are judged by comparing the SET of failing test names, never by pass/fail counts: `comm -13 /tmp/opencode/baseline.txt <failing-now>` must be empty.
- The baseline is the three known failures, recorded in `/tmp/opencode/baseline.txt`:
  `a_builtin_sig_is_a_curried_value`, `bang_lambda_param_forces_argument`, `nested_region_cannot_use_an_outer_region_cell`.
- Gate command: under `ulimit -v 12582912`, `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`.
- `git commit -m` uses single quotes; commit bodies come from a file via `-F`.
- Temporary probe files are named `zz_*.rs` under `rill-lang/tests/` and MUST be deleted before every commit.
- Never roll back without a diagnosis and explicit permission.
- A method must stay indistinguishable from a free function at every stage.
- `ValueSpill`, `ValueReload`, `ValuePushScope`, `ValuePopScope` are GONE (commit `abbbe2e`); do not reintroduce them.
- Do not touch `ValueProject`'s semantics: an applied record selector IS a projection (`lower.rs:3124`), and field reads are ordinary instructions.

## Review Focus

- **A `Proj` local read in a bang context.** `let !v = p.x` and a bang sub-pattern must FORCE the projection to WHNF. A `Proj` that materialises without forcing would silently stop forcing, and `bang_patterns.rs` is the only place that notices.
- **A `Proj` local captured by a closure.** `map (\_ -> p.x) xs` — `free_vars`/`capture_tys` see the NAME, but the name is not a register. If capture copies the placeholder rather than materialising on entry, the fragment reads a stale register.
- **A `Proj` local whose scrutinee is not a record.** A constructor with several fields read by index is fine; a NEWTYPE has no runtime node, so a projection must not appear where an unwrap is needed.
- **Discarding a local.** `lower_value` returns a register the CALLER may drop (`ValueDrop`) when the value is unused. A `Proj` must be materialised before that drop, or the drop names a register that was never written.
- **Error paths.** A projection of a value that turned out to be bottom must propagate bottom, not panic and not produce a field.
- **`incoming_operand_count` and `verify_stack_depths`.** `FragmentIr::ty` is the source of truth for the body's shape; a task that adds a local kind must not make those two disagree.

---

### Task 1: `Local` names a place, and `Reg` is its only kind so far

Pure refactor: introduce the enum and route every existing site through it. No behaviour change, no new kinds. This exists so Tasks 2 and 3 add a VARIANT instead of rewriting call sites under pressure.

**Files:**
- Modify: `rill-lang/src/lower.rs:767` (the `value_locals` field), `:10031` (`lower_value_ref_inner`'s scope walk), `:10624` (`capture_tys`), and every `scope.get(...)`/`insert(...)` site the compiler flags.
- Test: `rill-lang/tests/match_patterns.rs`, `rill-lang/tests/product_pattern.rs`, `rill-lang/tests/closures.rs` (existing; they must stay green).

**Interfaces:**
- Consumes: nothing.
- Produces:
  ```rust
  /// Where a bound name lives. A name does NOT own its value.
  enum Local {
      /// The value is in this value register.
      Reg(usize),
      // Proj(..) and Thunk(..) arrive in later tasks.
  }
  ```
  and `value_locals: Vec<HashMap<String, (Local, ValueTy)>>`.
  A new helper on `Lowerer`:
  ```rust
  /// The register holding `name`'s value, materialising it if the description
  /// is not already a register. Today only `Local::Reg` exists, so this is a
  /// pass-through; later kinds will emit here.
  fn read_local(&mut self, local: &Local, ty: &ValueTy) -> Result<usize, CompileError>
  ```

- [ ] **Step 1: Confirm the gate is green before touching anything**

Run the gate command from Global Constraints.
Expected: 1678 passed, 3 failed; `comm -13 /tmp/opencode/baseline.txt <failing>` empty.

- [ ] **Step 2: Add the enum and change the map's value type**

Add `enum Local { Reg(usize) }` beside `value_locals`, and change the field to `Vec<HashMap<String, (Local, ValueTy)>>`. Do not add `Default`; construct with `Local::Reg`.

- [ ] **Step 3: Route reads through `read_local`**

In `lower_value_ref_inner`, replace
```rust
if let Some(&(reg, ref vty)) = scope.get(name) {
    return Ok((reg, vty.clone()));
}
```
with a lookup that hands the `Local` to `read_local` and returns its register plus the stored type.

- [ ] **Step 4: Fix every construction and pattern site the compiler reports**

Every `insert(name, (reg, ty))` becomes `insert(name, (Local::Reg(reg), ty))`. Every `if let Some((reg, ty)) = ...` becomes a destructure of `Local::Reg(reg)`. `capture_tys` only needs the type, so it keeps reading `.1`.

- [ ] **Step 5: Run the gate**

Expected: 1678/3, `comm -13` empty. If any test fails, the refactor changed a read — fix it before proceeding.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/lower.rs
git commit -F /tmp/opencode/commit_local_reg.txt
```

---

### Task 2: A pattern variable is a projection, not an extraction

The measured defect: `P x _ -> x` extracts 2 fields, and `P x y -> x` extracts 2 where GHC loads only one (`_ [Occ=Dead]`).

**Files:**
- Modify: `rill-lang/src/lower.rs:12043` (`Pattern::Var` arm of the flat binding path), `:12076-12115` (the per-argument binding loop), `:12065` (`payload_regs` allocation), and the `ValueMatch` emission at `:12274`.
- Modify: `rill-lang/src/lower.rs:12079` where the sub-pattern of a constructor is bound.
- Test: `rill-lang/tests/product_pattern.rs`, `rill-lang/tests/match_patterns.rs`, `rill-lang/tests/bang_patterns.rs`.

**Interfaces:**
- Consumes: `Local`, `read_local` from Task 1.
- Produces:
  ```rust
  enum Local {
      Reg(usize),
      /// A FIELD of a value: `Proj { base, field }` is `base.field`, read by
      /// `ValueProject` when the name is used.
      Proj { base: usize, field: usize },
  }
  ```
  `read_local` gains its first real case: for `Proj`, allocate a fresh register and emit `ValueInstr::ValueProject { dst, slot: base, field }`, then return `dst`.

- [ ] **Step 1: Write the failing test**

In `rill-lang/tests/product_pattern.rs`, add a test that pins the measured behaviour: a two-field record where the arm uses one field yields a body whose fragment contains exactly ONE `ValueProject` (or zero, if the field is used directly), and asserts the program's RESULT is unchanged. Name it `binding_a_pattern_variable_does_not_extract_every_field`. Assert on the IR count, not on timing: find the arm's fragment and count `ValueInstr::ValueProject` occurrences.

- [ ] **Step 2: Run it to verify it fails**

Run: `cargo test -r -p rill-lang --features dsp --test product_pattern binding_a_pattern_variable_does_not_extract_every_field`
Expected: FAIL — the count is 2 (or the extraction is a `ValueMatch` copy, so the count is 0 and the assertion on one projection fails).

- [ ] **Step 3: Bind a constructor sub-pattern as a projection**

In the per-argument binding loop, replace the `payload_regs[idx]` binding with `Local::Proj { base: scrutinee_reg, field: idx }`. The payload registers `payload_regs` are then needed only for a NESTED pattern that must test its own constructor; keep them for that case and construct them lazily.

- [ ] **Step 4: Stop extracting what the pattern does not bind**

`ValueMatch` must no longer allocate one `dst` per constructor arity. Emit it with `dst: Vec::new()` when no field is needed as a REGISTER (a nested test still reads via `ValueProject`), and only include a field's register when a bang marker forces it.

- [ ] **Step 4a: Write the failing test for the bang case**

Add `a_forced_pattern_variable_still_forces` to `rill-lang/tests/bang_patterns.rs`: `f p = case p of P !x _ -> x` applied to a record whose first field is `error "boom"` must fault, proving the `Proj` was forced at the binding point and not lazily deferred.

- [ ] **Step 4b: Write the failing test for the capture case**

Add `a_projection_survives_capture` to `rill-lang/tests/closures.rs`: `g p = map (\_ -> p.x) [1.0, 2.0]` — the lambda captures `p`, the projection happens inside the fragment, and the result is `[px, px]`. This pins that capture copies the BASE, not the placeholder.

- [ ] **Step 4c: Write the failing test for the discard case**

Add `a_discarded_projection_is_still_written` to `rill-lang/tests/product_pattern.rs`: an arm whose bound variable is never used must not leave a `ValueDrop` naming an unwritten register. Assert the program runs and produces the arm's result.


- [ ] **Step 5: Run the new test, then the three pattern suites**

Run: the single test, then `--test product_pattern --test match_patterns --test bang_patterns`.
Expected: PASS on all four.

- [ ] **Step 6: Run the gate**

Expected: 1678/3, `comm -13` empty. Bang patterns are the risk: a forced pattern variable must still force.

- [ ] **Step 7: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/product_pattern.rs
git commit -F /tmp/opencode/commit_proj.txt
```

---

### Task 3: `let` binds a thunk, and a thunk is a description

Measured: `let x = act in x; x` prints twice (correct), and a `let` whose RHS is a lambda is inlined (also correct). What is missing is the case GHC names with `let v = case … of …` — a value used more than once whose RHS is not a lambda. Today that is inlined (re-computed); a name that is read twice should be computed once.

**Files:**
- Modify: `rill-lang/src/lower.rs:5842` (the `Expr::Let` binding of a non-local-function RHS).
- Test: `rill-lang/tests/closures.rs`, plus a new test asserting the RHS runs once.

**Interfaces:**
- Consumes: `Local`, `read_local`.
- Produces:
  ```rust
  enum Local {
      Reg(usize),
      Proj { base: usize, field: usize },
      /// A DEFERRED value: the fragment that computes it, plus the registers it
      /// captures. Reading it emits one `ValueApply` of that fragment.
      Thunk { fragment: usize, captures: Vec<usize> },
  }
  ```
  `read_local` for `Thunk` materialises a closure with `ValueMakeClosure { lazy: true }` and applies it.

- [ ] **Step 1: Write the failing test**

Add `a_let_read_twice_computes_its_rhs_once` to `rill-lang/tests/closures.rs`: a `let` whose RHS prints, read twice, must print twice (this already passes — pin it), AND a probe counter proves the RHS FRAGMENT is entered once. Assert on the IR: the RHS appears as ONE fragment shared by both reads, not duplicated.

- [ ] **Step 2: Run it to verify it fails**

Expected: FAIL — the RHS is duplicated per read today.

- [ ] **Step 3: Bind a read-twice RHS as a thunk**

Count the name's occurrences in the body before lowering it. When it is read more than once and its body is not a lambda, lower the RHS into a `lower_fragment`, and store `Local::Thunk { fragment, captures }`.

- [ ] **Step 3a: Write the failing test for the bottom case**

Add `a_thunk_of_bottom_faults_once` to `rill-lang/tests/closures.rs`: `let v = error "boom" in v + v` must fault, and the fault must be reachable from a single thunk rather than two independent `error` calls. Assert on the IR: one `ValueFault` in the shared fragment, not two in the body.


- [ ] **Step 4: Materialise on read**

Extend `read_local`: for `Thunk`, emit `ValueMakeClosure { dst, env_fields: captures, fragment, lazy: true }` and `ValueApply { dst, closure_slot: dst, arg: None, lazy: true }`, returning the register.

- [ ] **Step 5: Run the new test and the closure/eval suites**

Run: `--test closures --test ratio --test st_real`.
Expected: PASS.

- [ ] **Step 6: Run the gate**

Expected: 1678/3, `comm -13` empty. The effectful-`let` behaviour must stay "AA".

- [ ] **Step 7: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/closures.rs
git commit -F /tmp/opencode/commit_thunk.txt
```

---

### Task 4: A parameter is a local of the same kind

λ-parameters and fragment arguments bind through the same `value_locals` machinery, but the fragment's INCOMING operand is a register the caller wrote. Make that explicit as `Local::Reg`, and prove that no kind-specific handling is needed.

**Files:**
- Modify: `rill-lang/src/lower.rs:11087` (`lower_fragment`'s parameter binding).
- Test: `rill-lang/tests/closures.rs`, `rill-lang/tests/stack_depths.rs`.

**Interfaces:**
- Consumes: `Local` from Tasks 1-3.
- Produces: nothing new; this task proves the model closes over parameters.

- [ ] **Step 1: Write the failing test**

Add `a_parameter_binds_as_a_plain_local` to `rill-lang/tests/closures.rs`: a one-argument lambda whose body uses the parameter twice must read the SAME register both times and must not produce a `ValueProject`.

- [ ] **Step 2: Run it to verify it fails or passes**

Expected: PASS already (a parameter is a `Reg`). If it fails, the parameter path is not routed through `Local` — fix that first.

- [ ] **Step 3: Pin the shape**

Assert in the test that the fragment's `incoming_operand_count()` is 1 and that the body has no `ValueProject` of the parameter.

- [ ] **Step 4: Run the gate**

Expected: 1678/3.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/tests/closures.rs
git commit -F /tmp/opencode/commit_param.txt
```

---

### Task 5: `ValueMatch` no longer re-tests the tag

Measured: the terminator's `slot` and the arm's `ValueMatch { slot }` are the SAME register in every case, so the tag is compared twice. Task 2 already removes the extraction; this removes the redundant test.

**Files:**
- Modify: `rill-lang/src/ir.rs` (`ValueMatch`), `rill-lang/src/backend/interp.rs:3040` (its execution), `rill-lang/src/lower.rs:12274` (its emission).
- Test: `rill-lang/tests/match_patterns.rs`, `rill-lang/tests/stack_depths.rs`.

**Interfaces:**
- Consumes: `Local`, `read_local`.
- Produces: no new API. `ValueMatch` either disappears or becomes an unconditional field fetch — decide from the measurement in Step 1, and state which in the commit message.

- [ ] **Step 1: Measure whether anything still needs `ValueMatch`**

Write `zz_probe_match.rs` that compiles five pattern-heavy programs and reports, for each `ValueMatch`, whether its `ctor` equals the dominating `BranchCtor`'s `ctor`. If every one does, the test is redundant and the instruction can go.

- [ ] **Step 2: Write the failing test**

Add `matching_does_not_compare_the_tag_twice` to `rill-lang/tests/match_patterns.rs`, asserting the emitted IR contains at most one tag comparison per `case`.

- [ ] **Step 3: Remove the redundancy**

If `ValueMatch` carries nothing else, delete it and its interpreter arm; the arm's fields are read by `ValueProject` (Task 2). If a corner still needs it, keep it and drop only the `ctor` field, documenting why.

- [ ] **Step 4: Delete the probe**

Delete `zz_probe_match.rs`.

- [ ] **Step 5: Run the gate**

Expected: 1678/3, `comm -13` empty.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/ir.rs rill-lang/src/backend/interp.rs rill-lang/src/lower.rs rill-lang/tests/match_patterns.rs
git commit -F /tmp/opencode/commit_nomatch.txt
```

---

### Task 6: Name the remaining debt, and stop

This task produces no code. It records what the plan deliberately did NOT do, so the next session does not rediscover it.

**Files:**
- Create: `docs/superpowers/specs/2026-11-23-value-model-remaining-debt.md`.

**Interfaces:**
- Consumes: the measurements from Tasks 1-5.
- Produces: nothing.

- [ ] **Step 1: Write the debt document**

Record, each with its measurement and the commit that established it: (a) `BranchCtor.slot` is still a register number; (b) `value_regs`/`pick`/`base`/`num_value_regs`-as-size still exist; (c) rill keeps unreachable arms and one `SetError` per alternative where GHC drops them (3 guards → 4 `SetError` vs GHC's 1); (d) the polymorphic-`show` family (`a_builtin_sig_is_a_curried_value`, `show [(1 % 2)]`, `head` without a concrete type) is expected to disappear when method application is unified, and settles that expectation only if it does.

- [ ] **Step 2: Run the gate one last time**

Expected: 1678/3 or better, `comm -13` empty.

- [ ] **Step 3: Commit**

```bash
git add docs/superpowers/specs/2026-11-23-value-model-remaining-debt.md
git commit -F /tmp/opencode/commit_debt.txt
```
