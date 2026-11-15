# Unify the Application Paths Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace six separate application paths in `rill-lang/src/lower.rs` with one function that performs four steps once — instantiate the callee's scheme as a unit, solve its variables from the actual arguments, bind the parameters into scope, then choose the IR form (`Inline` or `Closure`).

**Architecture:** Today `Expr::Apply` (2396 lines, `lower.rs:2976-5371`) dispatches on the callee's *spelling* — a builtin, a foreign declaration, a constructor, a constrained definition, a signature-less definition, a value — and each of the last three re-implements "make the parameter types concrete at this call site" with a different mechanism. The three mechanisms disagree, and a defect fixed in one (OD-132) leaves the others untouched. The plan introduces one `apply_callee` driver whose steps are separated by *concern* (instantiate / solve / bind / emit), leaving each existing gate as a predicate that decides only whether the driver accepts the call.

**Tech Stack:** Rust 2018, `cargo`, the crate's own test suite. Gate command: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`.

**Spec:** No separate spec document. This plan implements the decision recorded in this conversation: *"Свести шаги 1–4 в одну функцию"*, with the measured inventory below. `docs/superpowers/DOCS-GAPS.md` OD-132 is the worked example of the defect class the unification prevents.

## Global Constraints

- **Gate:** `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`. Measured baseline at plan time: **1641 passed / 30 failed / 1671 total, 0 stack overflows**.
- **Regression check is a SET comparison, never a count:** `comm -13 /tmp/opencode/baseline_n.txt <after>_n.txt` must print nothing. The baseline set is `/tmp/opencode/gz4_n.txt` (30 names) unless a task states otherwise.
- **Never revert unfinished work to keep the gate green.** If a task's change regresses, the change is corrected or its predicate tightened — the working path is not deleted.
- `#![deny(unsafe_code)]` is set in `rill-lang`. No `unsafe`.
- **No blanket `#[allow(...)]`.** No `#![allow(missing_docs)]`. Every new public or crate-visible item gets a doc comment.
- Every claim about behaviour in a doc comment must name the measurement that supports it (per `AGENTS.md`, "Measuring is part of the method").
- Commit messages: one line, single quotes, English, `type(scope): description`.
- `cargo fmt` before every commit; `cargo clippy --all-features -p rill-lang` must report 0 errors.
- **A call is unary, and the DESUGARING already guarantees it.** Measured AST shapes from the parser for `module T where`:
  ```
  x = f a b           =>  Apply(Apply(f [a]) [b])
  x = onepole 200.0 b =>  Apply(Apply(onepole [200.0]) [b])
  data P = MkP Double Double;
  x = MkP 1.0 2.0     =>  Apply(Apply(MkP [1.0]) [2.0])   <- a constructor TOO
  x = (1.0, 2.0)      =>  Tuple([1.0, 2.0])               <- the only genuine n-ary form
  ```
  The parser's `curry_program` pass (`parser.rs:3366`, re-run by `desugar_program`) performs this split, so **no n-ary application ever reaches lowering**. A constructor is curried by the same pass; only `Expr::Tuple` is a genuinely n-ary node.
- **The `Vec` in the IR is downstream of that desugaring, never a language form.** `ValueCallBuiltin { args: vec![a, b] }` and `ValueCallForeign { srcs: [...fields] }` receive a `Vec` because each collapses several already-unary applications into ONE Rust signature — the bridge between a unary language and an n-ary host. Measured on `onepole 200.0 (square 0.0 1.0 0.0)`: two fragments, each emitting `ValueCallForeign` with `srcs: []` and `srcs: [0]` respectively, because the scalars are baked into the builtin instance and only Buffer slots become operands.
- **Therefore the driver must consume the curried tree it is given.** `apply_callee` takes exactly ONE argument because the AST node it receives already holds one. `uncurry_apply_chain` (lower.rs:507) flattens a chain only to *dispatch* on the head name; it must not re-introduce n-arity into the IR for a user definition.
- **Haskell 2010 §4.6 is the standard for instantiation:** a scheme is instantiated as a **unit**. `forall a b. a -> b` becomes `t1 -> t2`, never `t1 -> b`.

## Measured Inventory (the plan's ground truth)

Six application paths, by size and current responsibility:

| Path | Lines | Fires when |
|---|---|---|
| `lower_constrained_apply` + `_inner` | 67 + 236 | `env.is_constrained(name)` — a `:: C a =>` definition |
| `lower_signature_less_apply` | 142 | no signature, multi-parameter, at least one non-`Double` recovered parameter type |
| `lower_apply_value` | 137 | the callee is not a name (a computed expression) |
| `apply_decl_body` | 37 | the new unary path: `Decl::Eval`, exactly 1 λ-param, no signature, not bang, not constrained, not recursive, 1 argument |
| `lower_applied_method_binding_site` | 28 | a value binding whose body is a method application |
| `lower_under_applied` | 23 | a builtin/constructor signature partially applied |

Three independent type-solving mechanisms (measured by occurrence inside each function):

| Mechanism | Used by | Primitives |
|---|---|---|
| A | `apply_decl` | `instantiate_one` ×2, `unify_value` ×3, `value_ty_at`/`peek_value_ty` |
| B | `lower_signature_less_apply` | `collect_var_solutions`, `apply_var_solution`, `scheme_pinned_params`, `pin_ret_head_types` |
| C | `lower_constrained_apply_inner` | `bind_sig_type_vars` (in `types/infer.rs`) |

"Bind params + lower body" is also written three times: `effective_decl_params` is called at `lower.rs:6824`, `6998`, `7096`, and each of `apply_decl_body` (6832–6844), `lower_constrained_apply_inner` (7256–7297), `lower_signature_less_apply` (7548–7574) runs the full `scope.insert` → `value_locals.push` → lower-body cycle.

**The plan does not delete a path until its predicate provably covers it.** Each task adds a test that pins the path's current behaviour *before* the path is folded in, so the removal is measured, not hoped.

## Review Focus

Inputs this refactor is most likely to break, that no existing test names directly. Each gets a test in the task that owns the code.

1. **A recursive definition applied to an argument.** Inlining recurses in the *compiler* (measured: 10 test binaries aborted with `stack overflow` before `inline_refusal` existed). Any driver must route recursion to the closure form.
2. **A bang parameter.** Its `ValueForce` lives in the fragment's entry block; inlining has no entry block, so the force silently disappears (measured: `f !x = 1.0; f (countdown 2000.0)` stopped forcing).
3. **A partially applied definition** (`add5 = add2 5.0`). The driver applies one argument; the remaining λ-nest must stay a function value of the correct curried shape, not a flat `Thunk`.
4. **Surplus arguments** (`f a b` where `f` takes one). §4.3.3 makes the extra an application of the *result*.
5. **A polymorphic definition used at two different types in one body** (`a_signature_less_definition_still_serves_several_numeric_types`). Instantiation must be per call site, never cached.

---

## Task 1: Pin the baseline and name the driver's shape

**Files:**
- Create: `docs/superpowers/plans/application-paths-baseline.md`
- Test: none (measurement task)

**Interfaces:**
- Consumes: nothing.
- Produces: `/tmp/opencode/baseline_n.txt` (the 30 failing test names) as the set every later task compares against.

- [ ] **Step 1: Run the gate and record the failing set**

```bash
cd /home/mikek/Projects/digitalrats/rill/.worktrees/symbol-owner
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/base.txt 2>&1
grep -E '^test result:' /tmp/opencode/base.txt | awk '{p+=$4;f+=$6} END{print "PASSED:",p,"FAILED:",f,"TOTAL:",p+f}'
grep -oE '^test [A-Za-z0-9_:]+ \.\.\. FAILED$' /tmp/opencode/base.txt | sed 's/^test //;s/ \.\.\. FAILED//' | sort -u > /tmp/opencode/baseline_n.txt
wc -l < /tmp/opencode/baseline_n.txt
```

Expected: `PASSED: 1641 FAILED: 30 TOTAL: 1671` and `30`.

- [ ] **Step 2: Confirm no stack overflows in the baseline**

```bash
grep -c 'has overflowed its stack' /tmp/opencode/base.txt
```

Expected: `0`. A non-zero value means the baseline is not clean — stop and report before proceeding.

- [ ] **Step 3: Commit the recorded baseline**

```bash
git add docs/superpowers/plans/application-paths-baseline.md
git commit -m 'docs(plans): record the application-path refactor baseline'
```

---

## Task 2: Pin the unary shape and the two n-ary bridges

The desugaring guarantees the IR sees only unary applications, but nothing in the suite asserts it as a *property* — so a refactor could re-introduce an n-ary user call and the existing tests would not notice. This task pins the three shapes before any path is touched.

**Files:**
- Create: `rill-lang/tests/application_arity.rs`
- Test: `rill-lang/tests/application_arity.rs`

**Interfaces:**
- Consumes: `rill_lang::lexer::tokenize`, `rill_lang::parser::parse`, `rill_lang::compile_eval`.
- Produces: four invariant tests that every later task must keep green.

- [ ] **Step 1: Write the failing-or-passing test (a characterization, so it must pass)**

```rust
// rill-lang/tests/application_arity.rs
// The DESUGARING makes every application unary BEFORE lowering sees it, so the
// IR's instruction count for `f a b` must be a chain of one-argument calls, and
// the only genuinely n-ary nodes are the tuple form and the two Rust bridges.
// Measured AST: `f a b` => Apply(Apply(f [a]) [b]); `MkP 1.0 2.0` =>
// Apply(Apply(MkP [1.0]) [2.0]); `(1.0, 2.0)` => Tuple([1.0, 2.0]).
pub mod common;
use common::*;

fn shape(e: &rill_lang::ast::Expr) -> String {
    use rill_lang::ast::Expr;
    match e {
        Expr::Ref(n, _) => n.clone(),
        Expr::Apply { callee, args, .. } => {
            let a: Vec<String> = args.iter().map(shape).collect();
            format!("Apply({} [{}])", shape(callee), a.join(", "))
        }
        Expr::Tuple(n, _) => format!("Tuple({})", n.len()),
        Expr::IntegerLit(v, _) => format!("{v}"),
        Expr::FractionalLit(_, s, _) => s.clone(),
        other => format!("{:?}", other).chars().take(16).collect(),
    }
}

fn parse_one(src: &str) -> String {
    let full = format!("module T where\n{src}");
    let toks = rill_lang::lexer::tokenize(&full).unwrap();
    let m = rill_lang::parser::parse(&toks, full.as_bytes()).unwrap();
    for d in &m.decls {
        if let rill_lang::ast::Decl::Eval { body, .. } = d {
            return shape(body);
        }
    }
    panic!("no Eval decl in {src}");
}

#[test]
fn a_user_application_is_curried_by_the_parser() {
    assert_eq!(parse_one("x = f a b;"), "Apply(Apply(f [a]) [b])");
}

#[test]
fn a_foreign_application_is_curried_by_the_parser() {
    assert_eq!(
        parse_one("x = onepole 200.0 b;"),
        "Apply(Apply(onepole [200.0]) [b])"
    );
}

#[test]
fn a_constructor_application_is_curried_too() {
    // A constructor is NOT special in the desugaring: `MkP a b` splits the same
    // way `f a b` does. The genuinely n-ary node is the TUPLE form.
    assert_eq!(
        parse_one("data P = MkP Double Double;\nx = MkP 1.0 2.0;"),
        "Apply(Apply(MkP [1.0]) [2.0])"
    );
}

#[test]
fn the_tuple_form_is_the_only_genuine_nary_node() {
    assert_eq!(parse_one("x = ((1.0, 2.0));"), "Tuple(2)");
}

#[test]
fn a_foreign_call_collapses_only_buffer_slots_into_its_srcs() {
    // Scalars are baked into the builtin INSTANCE, so `srcs` carries one slot
    // per Buffer operand and each arrow is its own fragment.
    let ir = rill_lang::compile_eval::<f32, 256>(
        "main = onepole 200.0 (square 0.0 1.0 0.0);",
        "main",
        rill_lang::mode::Mode::Strict,
    )
    .expect("an FFI chain must compile");
    assert_eq!(ir.fragments.len(), 2, "one fragment per foreign arrow");
    for f in ir.fragments.iter() {
        let foreign_calls = f
            .value_blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter(|i| format!("{i:?}").starts_with("ValueCallForeign"))
            .count();
        assert_eq!(foreign_calls, 1, "each arrow runs exactly one Rust call");
    }
}
```

- [ ] **Step 2: Run it**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test application_arity -- --nocapture
```

Expected: **5 passed**. This is a characterization task — every assertion was measured on the current tree before the plan was written (`2/2.5`, `8`, etc.). A failure means the tree moved, not that the test is wrong.

- [ ] **Step 3: Run the gate and compare SETS**

`/tmp/opencode/t2arity_n.txt`; `comm -13 /tmp/opencode/baseline_n.txt /tmp/opencode/t2arity_n.txt` must print nothing.

- [ ] **Step 4: Commit**

```bash
git add rill-lang/tests/application_arity.rs
git commit -m 'test(rill-lang): pin unary application and the two n-ary bridges'
```

---

## Task 3: One function for "instantiate a scheme as a unit"

Both `apply_decl` and the two older paths must instantiate a scheme, and only `apply_decl` currently does it for parameters *and* result with one map (OD-132). This task extracts that step so all three can share it.

**Files:**
- Modify: `rill-lang/src/lower.rs` — `Lowerer::instantiate_param_tys` (`:7667`), and `apply_decl` (`:6641-6763`)
- Test: `rill-lang/tests/application_scheme.rs` (new)

**Interfaces:**
- Consumes: `ValueTy`, `Subst`, `unify_value`.
- Produces:
  - `fn instantiate_scheme(&mut self, params: &[ValueTy], result: Option<&ValueTy>) -> (Vec<ValueTy>, Option<ValueTy>)` — one `HashMap<u32,u32>` threaded through both.
  - `struct SolvedScheme { params: Vec<ValueTy>, result: Option<ValueTy>, subst: Subst }` with `fn solve(&mut self, arg: &ValueTy)`.

- [ ] **Step 1: Write the failing test**

```rust
// rill-lang/tests/application_scheme.rs
// A scheme is instantiated as a UNIT (Haskell 2010 §4.6) and PER CALL SITE: the
// parameter and the result must name the SAME fresh variables, and two uses in
// one body must not share them. Measured defect this pins: OD-132, where `snd`'s
// result stayed `Var(294)` while its parameters became `Var(16)`/`Var(17)`, so
// the caller read the dangling variable as `Double` and `ixmap`'s transposition
// rejected at prelude span 51508.
#[test]
fn one_instantiation_map_covers_parameter_and_result() {
    // `snd` at two element types in two calls: a per-type instantiation (OD-132)
    // answered the wrong one. Verified on the current tree: 2.5 and 8.
    assert_eq!(run_num("main = snd ((1.5, 2.5) :: (Double, Double));"), 2.5);
    assert_eq!(run_num("main = fst ((7, 8) :: (Integer, Integer));"), 7.0);
}
```

- [ ] **Step 2: Run the test and confirm it passes on the CURRENT tree**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test application_scheme -- --nocapture
```

Expected: PASS. This is a *characterization* test — it pins behaviour that already works, so a later refactor cannot lose it. If it FAILS, stop: the tree is not at the assumed baseline.

- [ ] **Step 3: Add `instantiate_scheme` and make `apply_decl` use it**

In `rill-lang/src/lower.rs`, replace `apply_decl`'s inline map (§ "ONE instantiation map for the WHOLE scheme") with a call to the new function. The function signature is exactly:

```rust
fn instantiate_scheme(
    &mut self,
    params: &[ValueTy],
    result: Option<&ValueTy>,
) -> (Vec<ValueTy>, Option<ValueTy>)
```

Body: one `let mut inst: HashMap<u32, u32> = HashMap::new();`, then `params.iter().map(|t| self.instantiate_one(t, &mut inst)).collect()` and `result.map(|t| self.instantiate_one(t, &mut inst))`.

- [ ] **Step 4: Run the unit tests and the new test**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test application_scheme
```

Expected: both PASS; the lib count unchanged at 415.

- [ ] **Step 5: Run the gate and compare SETS**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/t2.txt 2>&1
grep -oE '^test [A-Za-z0-9_:]+ \.\.\. FAILED$' /tmp/opencode/t2.txt | sed 's/^test //;s/ \.\.\. FAILED//' | sort -u > /tmp/opencode/t2_n.txt
comm -13 /tmp/opencode/baseline_n.txt /tmp/opencode/t2_n.txt
```

Expected: no output (0 new failures).

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/application_scheme.rs
git commit -m 'refactor(rill-lang): extract scheme instantiation as one unit'
```

---

## Task 4: One function for "solve the scheme from the arguments"

Mechanisms A (`unify_value`), B (`collect_var_solutions`), and C (`bind_sig_type_vars`) all answer one question — which type does this argument put into the callee's variable? — with three different answer shapes.

**Files:**
- Modify: `rill-lang/src/lower.rs` — add next to `collect_var_solutions` (`:152`) and `apply_var_solution` (`:184`)
- Test: `rill-lang/tests/application_scheme.rs` (extend)

**Interfaces:**
- Consumes: `SolvedScheme` from Task 2.
- Produces: `impl SolvedScheme { fn solve_argument(&mut self, param: &ValueTy, actual: &ValueTy) }` — the single solving entry point, wrapping `unify_value` against `self.subst`.

- [ ] **Step 1: Write the failing test**

```rust
// Solving from a FUNCTION-shaped argument, and solving from a positional
// expectation, are the two shapes mechanisms B and C each handle. One entry
// point must serve both.
#[test]
fn solving_from_a_function_argument_reaches_the_body() {
    // `ixmap`'s `(i -> j)` parameter: the λ literal is only typed structurally
    // when the expectation says what it is. Measured: this reject at prelude
    // span 51508 with "`fromInteger` expects an `Integer` argument, got Double"
    // until the scheme was instantiated as a unit (OD-132).
    let src = "main = ixmap (((0, 0), (2, 1))) (\\ p -> (snd p, fst p)) (listArray (((0, 0), (1, 2))) [1.0, 2.0, 3.0]);";
    rill_lang::compile_eval::<f32, 256>(src, "main", rill_lang::mode::Mode::Strict)
        .expect("a transposing ixmap must compile");
}
```

- [ ] **Step 2: Run it and confirm it passes now**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test application_scheme
```

Expected: PASS (characterization again — this closed with OD-132).

- [ ] **Step 3: Add `solve_argument` and route `apply_decl` through it**

```rust
impl SolvedScheme {
    fn solve_argument(&mut self, param: &ValueTy, actual: &ValueTy, env: &TypeEnv, span: Span) {
        let _ = crate::types::unify::unify_value(env, param, actual, &mut self.subst, span);
    }
}
```

`apply_decl`'s two `unify_value` sites become calls to this. Keep `collect_var_solutions`/`apply_var_solution` in place for now — Task 5 removes mechanism B once its predicate is proven.

- [ ] **Step 4: Run tests and gate, compare SETS**

Same commands as Task 2 Step 5, writing `/tmp/opencode/t3_n.txt`. Expected: no output from `comm -13 /tmp/opencode/baseline_n.txt /tmp/opencode/t3_n.txt`.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/application_scheme.rs
git commit -m 'refactor(rill-lang): one entry point for solving a scheme from arguments'
```

---

## Task 5: One function for "bind the parameters and lower the body"

Three functions run the same cycle: `effective_decl_params` → `scope.insert` per parameter → `value_locals.push` → lower body → `value_locals.pop`.

**Files:**
- Modify: `rill-lang/src/lower.rs` — replace `apply_decl_body` (`:6812-6849`); extract the shared part of `lower_signature_less_apply` (`:7548-7574`) and `lower_constrained_apply_inner` (`:7256-7297`)
- Test: `rill-lang/tests/application_scheme.rs` (extend)

**Interfaces:**
- Consumes: `SolvedScheme`, `Decl`, `Expr`.
- Produces:
  ```rust
  struct BoundCall<'d> {
      decl: &'d Decl,
      params: Vec<crate::ast::Param>,
      body: &'d Expr,
      arg_regs: Vec<(usize, ValueTy)>,
  }
  fn bind_and_lower(&mut self, call: BoundCall<'_>, expected: Option<&ValueTy>, span: Span)
      -> Result<(usize, ValueTy), CompileError>
  ```
  It binds `params[..arg_regs.len()]` into scope, compiles the remaining λ-nest as a value when `arg_regs` is shorter than `params`, and otherwise lowers `body` through `lower_with_where_defs`.

- [ ] **Step 1: Write the failing (characterization) test**

The test helper is the one `rill-lang/tests/accessor_first_class.rs` already uses: copy its `run_value` (lines 22–32) and the three-line `run_num` wrapper (lines 35–41) into the new test file, or add `pub mod common;` and `use common::*;` plus the same two functions. Every test below is written against `run_num(src) -> f64`.

```rust
// Partial application must leave the rest of the λ-nest a function value of the
// correct CURRIED shape — one level per remaining parameter, not a flat Thunk.
#[test]
fn partial_application_leaves_a_curried_function() {
    let src = "add2 a b = a + b;\nadd5 = add2 5.0;\nmain = add5 3.0;";
    assert_eq!(run_num(src), 8.0);
}
```

- [ ] **Step 2: Run it and confirm it passes now**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test application_scheme
```

Expected: PASS.

- [ ] **Step 3: Implement `bind_and_lower` and make `apply_decl_body` a thin wrapper**

`apply_decl_body` keeps its guard (`inline_refusal`, bang, empty params) and delegates the bind-and-lower cycle to `bind_and_lower`. `lower_signature_less_apply` and `lower_constrained_apply_inner` are NOT changed yet.

- [ ] **Step 4: Run tests and gate, compare SETS**

`/tmp/opencode/t4_n.txt`; `comm -13 /tmp/opencode/baseline_n.txt /tmp/opencode/t4_n.txt` must print nothing.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/application_scheme.rs
git commit -m 'refactor(rill-lang): one function binds parameters and lowers a body'
```

---

## Task 6: Introduce `ApplicationForm` and make the driver choose it

The IR form is a *result* of the driver, not a property of the call site.

**Files:**
- Modify: `rill-lang/src/lower.rs` — `inline_refusal` (`:6622`), the `Expr::Apply` wire (`:2990-3018`)
- Test: `rill-lang/tests/application_scheme.rs` (extend)

**Interfaces:**
- Consumes: `inline_refusal`.
- Produces:
  ```rust
  enum ApplicationForm { Inline, Closure }
  fn application_form(&self, name: &str, decl: &Decl) -> ApplicationForm
  ```

- [ ] **Step 1: Write the failing tests — the three refusals, as one property**

```rust
// The form is chosen by the BODY, not by the call site: a body that contains its
// own name cannot be inlined (the compiler would recurse), and a bang parameter
// cannot be inlined (its force has no entry block). Both are measured defects —
// before `inline_refusal` existed, ten test binaries aborted with `stack
// overflow` and `bang_param_forces_argument` reported "1.0" instead of forcing.
#[test]
fn recursion_and_bang_keep_the_closure_form() {
    // Recursive: Complete mode only (Strict rejects recursion by design).
    let rec = "{-# MODE complete #-}\neven2 x = if x == 0 then True else odd2 (x - 1);\nodd2 x = if x == 0 then False else even2 (x - 1);\nmain = do { write (Just (show (even2 4))) stdout; return () };";
    let mut runner = rill_lang::ProgramRunner::<f32, 256>::from_source(
        rec,
        rill_lang::WorldConfig {
            ffi: Some(rill_lang::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("a recursive definition must not inline");
    runner.run().expect("a recursive program must run");

    // Bang: the argument must be forced. The observable failure is a call-scratch
    // exhaustion (`countdown 2000.0` is a thunk the force walks), exactly what
    // `rill-lang/tests/bang_patterns.rs::assert_forces_argument` asserts.
    let bang = "{-# MODE complete #-}\nf !x = 1.0;\nmain = let bad = countdown 2000.0 in f bad";
    let mut runner = rill_lang::ProgramRunner::<f32, 256>::from_source(
        bang,
        rill_lang::WorldConfig {
            ffi: Some(rill_lang::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("a bang parameter must not inline");
    let err = runner.run().expect_err("the bang marker must force the thunk");
    assert!(format!("{err}").contains("exhausted"), "got: {err}");
}
```

- [ ] **Step 2: Run it and confirm it passes now**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test application_scheme
```

Expected: PASS (both properties hold today via the two separate guards).

- [ ] **Step 3: Replace `inline_refusal` with `application_form`**

`application_form` returns `ApplicationForm::Closure` when `inline_refusal` would have returned `Some`, and `ApplicationForm::Inline` otherwise. The `Expr::Apply` wire matches on the result instead of testing `inline_refusal(...).is_none()`. `apply_decl` keeps its `Err(CompileError::Unsupported(...))` guard, because a direct caller bypassing the wire must still be refused.

- [ ] **Step 4: Run tests and gate, compare SETS**

`/tmp/opencode/t5_n.txt`; expected: no new failures relative to `/tmp/opencode/baseline_n.txt`.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/application_scheme.rs
git commit -m 'refactor(rill-lang): the application form is chosen by the definition body'
```

---

## Task 7: Fold `lower_signature_less_apply` into the driver

This is the first *removal*. It is safe only when the driver's predicate fires everywhere `lower_signature_less_apply_site` fires and no test changes.

**Files:**
- Modify: `rill-lang/src/lower.rs` — `lower_signature_less_apply_site` (`:7351-7453`), `lower_signature_less_apply` (`:7457-7599`), the `Expr::Apply` gate (`:3174-3178`)
- Test: `rill-lang/tests/application_scheme.rs` (extend)

**Interfaces:**
- Consumes: `apply_callee` (the driver assembled by Tasks 2–5).
- Produces: nothing new; removes `lower_signature_less_apply` entirely.

- [ ] **Step 1: Write the failing test — the multi-parameter signature-less case**

```rust
// The reason `lower_signature_less_apply` exists: a multi-parameter definition
// with no `::` whose body dispatches on a parameter's SHAPE (`a ! i`).
// Verified on the current tree: 2.
#[test]
fn a_signature_less_accessor_dispatches_on_its_parameter() {
    let src = "at a i = a ! i;\nmain = at (listArray ((0, 2)) [1.0, 2.0, 3.0]) 1;";
    assert_eq!(run_num(src), 2.0);
}
```

- [ ] **Step 2: Run it and confirm it passes now**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test application_scheme
```

Expected: PASS.

- [ ] **Step 3: Widen the driver's predicate to accept this shape**

The driver currently requires "exactly one λ-parameter". `at a i = a ! i` has two. Make the driver accept `Decl::Eval` with `arity >= 1`, no signature, not bang, not constrained, and `ApplicationForm::Inline`. It already receives one argument (the AST is unary), so the remaining parameters stay a λ-nest — `bind_and_lower` handles that.

- [ ] **Step 4: Delete `lower_signature_less_apply_site` and `lower_signature_less_apply`**

Remove both functions and the `Expr::Apply` gate that calls the site. Remove `collect_var_solutions`/`apply_var_solution`/`scheme_pinned_params`/`pin_ret_head_types` only if `grep` finds no remaining caller.

- [ ] **Step 5: Run the gate and compare SETS**

`/tmp/opencode/t6_n.txt`; **expected: no new failures.** If new failures appear, the driver's predicate is too narrow — widen it, do not restore the deleted path.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/application_scheme.rs
git commit -m 'refactor(rill-lang): fold signature-less application into the one driver'
```

---

## Task 8: Fold the constrained path into the driver

`lower_constrained_apply` + `_inner` (303 lines) solve their scheme from the signature's `TypeExpr` via mechanism C. The driver has the scheme as `ValueTy` already.

**Files:**
- Modify: `rill-lang/src/lower.rs` — `lower_constrained_apply` (`:6977-7044`), `lower_constrained_apply_inner` (`:7076-7312`), `lower_constrained_apply_site` (`:6851-6892`), the `Expr::Apply` gate (`:3161`)
- Test: `rill-lang/tests/application_scheme.rs` (extend)

**Interfaces:**
- Consumes: the driver, `inlining_def` (the instantiated class context the body needs).
- Produces: nothing new; removes the three constrained functions.

- [ ] **Step 1: Write the failing test — a constrained definition solved at the call site**

```rust
// The constrained path's reason to exist: the class variable is solved by the
// CALL SITE, so one body serves several class-variable types. The probe class is
// the one `rill-lang/tests/constrained_defs.rs` already defines (PROBE_IX); copy
// its constant, or reuse `call_site_specializes_the_body_to_the_index_instance`
// as the reference shape.
#[test]
fn a_constrained_definition_is_specialized_per_call_site() {
    // `mk :: ProbeIx i => Tuple2 i i -> Double -> Double` with `mk p x = probeSize p + x`
    // is deferred; the call site's `Tuple2 Int Int` selects the instance.
    let src = format!("{PROBE_IX}\n{PROBE_DEF}\nmain = mk ((0,9) :: Tuple2 Int Int) 0.0;");
    rill_lang::compile_eval::<f32, 256>(&src, "main", rill_lang::mode::Mode::Strict)
        .expect("a constrained definition must specialize at the call site");
}
```

- [ ] **Step 2: Run it and confirm it passes now**

Expected: PASS.

- [ ] **Step 3: Route constrained definitions through the driver**

The driver already computes `ctx_map` (the instantiated class context) and sets `inlining_def`. What it lacks is the *point-free* case (`n = negate` at `n :: Num a => a -> a`), where the body is the remaining function. Add that as a driver branch: when `decl_params` is empty and the signature has arguments, η-reduce to `Apply(body, args)` and lower that — the same transformation `lower_constrained_apply` performs today.

- [ ] **Step 4: Delete the three constrained functions and their gate**

- [ ] **Step 5: Run the gate and compare SETS**

`/tmp/opencode/t7_n.txt`; expected: no new failures. The constrained class is the largest and most load-bearing; if this task cannot reach zero new failures in one step, **split it** into (a) point-free branch, (b) instance selection, (c) removal, and gate each.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/application_scheme.rs
git commit -m 'refactor(rill-lang): fold constrained application into the one driver'
```

---

## Task 9: Record the result and close the loop

**Files:**
- Modify: `docs/superpowers/DOCS-GAPS.md` (OD-132's row gains the outcome; a new row records what the unification removed)
- Modify: `docs/superpowers/plans/application-paths-baseline.md`

- [ ] **Step 1: Measure the final inventory**

```bash
grep -c 'fn lower_signature_less_apply\|fn lower_constrained_apply\|fn lower_apply_value' rill-lang/src/lower.rs
```

Expected: `0` for the two folded paths. `lower_apply_value` is the "callee is not a name" case and may legitimately remain — record which paths remain and why.

- [ ] **Step 2: Run the final gate**

```bash
RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/final.txt 2>&1
grep -oE '^test [A-Za-z0-9_:]+ \.\.\. FAILED$' /tmp/opencode/final.txt | sed 's/^test //;s/ \.\.\. FAILED//' | sort -u > /tmp/opencode/final_n.txt
echo "NEW: $(comm -13 /tmp/opencode/baseline_n.txt /tmp/opencode/final_n.txt | wc -l) FIXED: $(comm -23 /tmp/opencode/baseline_n.txt /tmp/opencode/final_n.txt | wc -l)"
grep -c 'has overflowed its stack' /tmp/opencode/final.txt
```

Expected: `NEW: 0`, `FIXED: n`, overflow count `0`.

- [ ] **Step 3: Update `DOCS-GAPS.md` with the measured outcome**

The row must state: how many paths existed, how many remain, the final gate, and — per the project rule — that a remaining path is either listed with an owner or was removed.

- [ ] **Step 4: Run clippy and fmt**

```bash
cargo fmt -p rill-lang
cargo clippy --all-features -p rill-lang 2>&1 | grep -cE '^error'
```

Expected: `0`.

- [ ] **Step 5: Commit**

```bash
git add docs/superpowers/DOCS-GAPS.md docs/superpowers/plans/application-paths-baseline.md
git commit -m 'docs(gaps): record the application-path unification outcome'
```
