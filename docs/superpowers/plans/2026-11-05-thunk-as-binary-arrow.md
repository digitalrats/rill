# `Thunk` as a Binary Arrow — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `ValueTy::Thunk` mean exactly `* -> *` — one argument type and one result type — by deleting the vector form and every workaround that exists because of it.

**Architecture:** `Thunk(Vec<ValueTy>, Vec<ValueTy>)` is the TYPE-LEVEL encoding of an arrow, and it encodes four different things in one variant (arrow, flat n-ary function, constant, unknown). Replace it with `Thunk(Box<ValueTy>, Box<ValueTy>)` — exactly `* -> *`. Multi-arity becomes nesting, which the codebase already produces everywhere except one site.

**Scope boundary (load-bearing).** This plan changes the TYPE encoding only. `FuncSig { value_ins: usize }` in the IR is NOT touched: at that level arity is a FRAME SIZE, not a type, so a count is the right representation there. `Thunk` is how a function type is spelled in the type checker and in lowering's type records; it is not "a function in the program".

**Tech Stack:** Rust, `rill-lang` crate, no new dependencies.

**Spec:** This plan's design note is `docs/superpowers/specs/2026-11-05-thunk-as-binary-arrow.md`, written in Task 1.

## Global Constraints

- Haskell 2010 + GHC 9.10.3 is the behavioural reference; every claim about behaviour needs a measurement (`ghc -fno-code` / `cargo test … -- --nocapture`).
- English for all code, comments, and docs.
- No `unsafe`.
- Gate for every task: `RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast`, compared by the SET of failing test names against `/tmp/opencode/head_fails.txt` (27 names). A COUNT is not a gate.
- Never leave `rill-lang/tests/zz_*.rs` behind; a stray probe file hangs the gate.
- One-line commit messages in single quotes.

## Review Focus

- **A bare named reference** (`main = double`) types as an "unknown" function value today (`Thunk([], [])`). It must keep working after the empty-vector form is gone.
- **Partial application** (`g = f 1.0` of a two-parameter `f`) must stay a function value with the remaining parameter.
- **A signature whose result is an arrow** (`f :: Double -> (Double -> Double)`) must accept two arguments, because its type has two.
- **A constructor** applied with a surplus argument must be a type mismatch, not an arity verdict.
- **Dictionary slots** (`ValueTy::Dict`) appear inside function arguments and must survive the change untouched.
- **`FuncSig::value_ins` must not change.** It is the IR's arity and is a frame size; a refactor of the TYPE encoding that touches it has crossed the scope boundary.
- **A constant is already a plain value** (`c = 1.5` → `Value::Double`, not a callable). This must stay true; the plan must not turn it into a nullary function while removing the empty-vector form.

---

### Task 1: Write the design note

**Files:**
- Create: `docs/superpowers/specs/2026-11-05-thunk-as-binary-arrow.md`

**Interfaces:**
- Consumes: nothing.
- Produces: the document Tasks 2–7 cite for "why".

- [ ] **Step 1: Write the note**

It must record, each with its measurement:
1. `Ty::arity_out()` returns `1` unconditionally while `Thunk` carries a result vector (`rill-lang/src/types/ty.rs:214`) — the vector is ignored, so it is not rappresentation of arity.
2. `Thunk(vec![a, b], vec![r])` is produced by exactly one site (`rill-lang/src/lower.rs:6760`); every other construction is nested unary.
3. No site ever builds a result vector with more than one element (measured: two matches for `Thunk(…vec![[^]]*,…)`, both the same line).
4. `Thunk([], [t])` means "constant" (`ty.rs:153`) and `Thunk([], [])` means "unknown" (`infer.rs:10688`) — two non-arrow meanings in the arrow variant.
5. THREE flatten copies exist from reconciling flat and nested forms: `ty.rs:5245` `flatten_thunk`, `infer.rs:1059` `flatten_thunk`, `lower.rs:585` `flatten_value_thunk`. The lowering copy's doc comment says it mirrors `types::infer::flatten_thunk`, and `lower.rs:605` adds `is_curried_thunk` — a predicate that exists only because a flat `Thunk` and a curried nest are two spellings of one thing.
6. `Scheme::lam_count` duplicates arity a fourth way — 45 mentions (42 in `infer.rs`, 3 in `ty.rs`); measured divergence: `f :: Double -> (Double -> Double); f x = \y -> x + y` has `lam_count == 1`, type arity 2, and `f 1.0 2.0` is ACCEPTED by GHC 9.10.3.
7. Target: `Thunk(Box<ValueTy>, Box<ValueTy>)` = GHC's `* -> *`; n-arity is nesting.
8. The IR represents arity independently: `FuncSig { value_ins: usize }` is a frame size, not a type, and `run_call` reads it (`interp.rs:7119`). MEASURED: inside a program `value_ins` is ALWAYS `0` or `1` — the parser curries every application, so a multi-argument call never reaches lowering as one fragment (`f x y z; f 1.0 2.0 3.0`, `(f 1.0) 2.0 3.0`, `compose f g = \x -> f (g x)` all produce ONE fragment with `value_ins == 1`). It is `>1` only where the FFI arrow is built (`lower.rs:9001`, `n_buf_args`) — the world boundary, where vectors are legitimate. So the field is a leftover of the multi-arity architecture, but it is NOT dead: `run_call` splits the lazy env by it and copies arguments by it. It stays out of this plan and is recorded as its own gap (see Task 8). `ValueFunc { arity: usize }` is DEAD — measured: `value_funcs` is `Vec::new()` at every construction site and has no `.push` anywhere, so its `arity` is never read by anything. `FragmentIr::output_value_regs` is a `Vec<usize>` read only as `.first()` / `.is_empty()` (`interp.rs:7202, 7209`).
9. Therefore a constant and the empty-vector form are TYPE-level questions only; the runtime's `apply_callable` is already unary, so "a callable with no argument" is inexpressible at run time and needs no type-level representation to forbid it.

- [ ] **Step 2: Commit**

```bash
git add docs/superpowers/specs/2026-11-05-thunk-as-binary-arrow.md
git commit -m 'Document why Thunk is an arrow rather than a vector pair'
```

---

### Task 2: Introduce the binary variant alongside the vector one

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (the `ValueTy` enum, ~line 68)
- Test: `rill-lang/tests/thunk_shape.rs` (new)

**Interfaces:**
- Consumes: nothing.
- Produces: `ValueTy::Thunk(Box<ValueTy>, Box<ValueTy>)`; helper `ValueTy::thunk(arg, ret)`; helper `ValueTy::thunk_parts(&self) -> Option<(&ValueTy, &ValueTy)>`.

**Measured decision: NO sentinel type.** An "unknown" type is already `ValueTy::Var` — a bare reference to `double x = x * 2.0` types as `Thunk([Var(7)], [Var(7)])`, exactly GHC's `id :: a -> a`. The `Thunk([], [])` form that `is_unknown_thunk` looks for is NEVER CONSTRUCTED (measured: `grep -rn 'Thunk(vec![], vec![])' rill-lang/src/` is empty), so both the empty form and the predicate are dead. Do NOT add a `ValueTy::Unknown` variant; delete the dead path instead. (Scala's `Nothing` is a BOTTOM type, not an "unknown" marker, so it is the wrong analogy here.)

- [ ] **Step 1: Write the failing test**

```rust
// rill-lang/tests/thunk_shape.rs
use rill_lang::types::ValueTy;

#[test]
fn a_thunk_is_one_argument_and_one_result() {
    let t = ValueTy::thunk(ValueTy::Int, ValueTy::Double);
    let (a, r) = t.thunk_parts().expect("a thunk has parts");
    assert_eq!(a, &ValueTy::Int);
    assert_eq!(r, &ValueTy::Double);
}

#[test]
fn arity_is_nesting_not_a_length() {
    // `\x -> \y -> r` is ONE argument whose result is another one-argument thunk.
    let t = ValueTy::thunk(ValueTy::Int, ValueTy::thunk(ValueTy::Double, ValueTy::Void));
    let (_, r) = t.thunk_parts().unwrap();
    assert!(r.thunk_parts().is_some(), "the result is itself an arrow");
}

#[test]
fn an_unknown_type_is_a_var_not_a_sentinel_thunk() {
    // "Not known yet" is `Var` (GHC's `a` in `a -> a`), and a bare named
    // reference types as `Thunk(Var, Var)`. There is no empty-argument form:
    // the binary variant cannot express one, which is the point.
    let t = ValueTy::thunk(ValueTy::Var(7), ValueTy::Var(7));
    let (a, r) = t.thunk_parts().expect("a bare reference is still an arrow");
    assert!(matches!(a, ValueTy::Var(_)));
    assert!(matches!(r, ValueTy::Var(_)));
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p rill-lang --test thunk_shape`
Expected: FAIL — `thunk`, `thunk_parts`, `unknown_thunk`, `is_unknown_thunk` do not exist.

- [ ] **Step 3: Add the variant and the four helpers**

`ValueTy::Thunk(Box<ValueTy>, Box<ValueTy>)` replaces the vector pair in the enum. `Thunk(vec![a], vec![r])` → `Thunk(Box::new(a), Box::new(r))`; the one flat site at `lower.rs:6760` becomes nested. Delete `is_unknown_thunk` and both `(vec![], vec![])` fallbacks (`infer.rs:1897, 9835`) — measured dead, and inexpressible in the binary form. Delete `ValueTy::const_ty` (`ty.rs:151`) outright: measured, its only occurrence is its own definition, so it has zero callers.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p rill-lang --test thunk_shape`
Expected: PASS (3 tests).

- [ ] **Step 5: Gate, then commit**

Run the gate command from Global Constraints; diff the failing names against `/tmp/opencode/head_fails.txt`.
```bash
git add rill-lang/src rill-lang/tests/thunk_shape.rs
git commit -m 'Make Thunk one argument and one result, and give unknown its own state'
```

---

### Task 3: Delete `lam_count` and read arity from the type

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`Scheme`), `rill-lang/src/types/infer.rs`, `rill-lang/src/lower.rs`
- Test: `rill-lang/tests/arity_from_the_type.rs` (new)

**Interfaces:**
- Consumes: `ValueTy::thunk_parts` from Task 2.
- Produces: `fn arrow_arity(t: &ValueTy) -> usize` in `types/ty.rs` — the number of leading arrows in a nested thunk (`0` for a non-thunk).

- [ ] **Step 1: Write the failing test**

```rust
// rill-lang/tests/arity_from_the_type.rs
pub mod common;
use common::*;

#[test]
fn a_signature_whose_result_is_an_arrow_accepts_two_arguments() {
    // Measured on GHC 9.10.3: ACCEPTED. The lambda HEAD binds one parameter,
    // the TYPE has two arrows.
    assert_eq!(
        eval(
            "f :: Double -> (Double -> Double); f x = \\y -> x + y;",
            "f 1.0 2.0"
        )
        .and_then(|w| {
            let r = w.result().unwrap();
            Ok(integral(&w, w.arena().get(r).unwrap()))
        }),
        Ok(3)
    );
}

#[test]
fn a_genuinely_over_applied_definition_is_a_mismatch() {
    // GHC: "No instance for Num (t0 -> Double)"; never an arity verdict.
    let err = format!("{}", eval("f x y = x + y;", "f 1.0 2.0 3.0").unwrap_err());
    assert!(err.contains("unify") || err.contains("instance"), "{err}");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p rill-lang --test arity_from_the_type`
Expected: the first test FAILS on the current tree only if `lam_count` is still consulted — verify by `grep -n lam_count rill-lang/src/types/ty.rs` before the change and record the output in the commit message.

- [ ] **Step 3: Replace every `lam_count` read with `arrow_arity`**

Delete `Scheme::lam_count`. It has 45 mentions on the current tree (42 in `infer.rs`, 3 in `ty.rs`); each call site takes the arity from the scheme's TYPE via `arrow_arity`. Two callers do NOT: the `where`-block rerate (`infer.rs` `rerate_value`) and the placeholder pass need "how many λs the head binds", which is `decl_head_arity`'s question and stays as it is. Classify every one of the 45 before editing: rerate/placeholder → `decl_head_arity`; everything else → `arrow_arity`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p rill-lang --test arity_from_the_type`
Expected: PASS (2 tests).

- [ ] **Step 5: Gate, then commit**

```bash
git add rill-lang/src rill-lang/tests/arity_from_the_type.rs
git commit -m 'Read arity from the type, and delete lam_count'
```

---

### Task 4: One `flatten_thunk`, in one place

**Files:**
- Modify: `rill-lang/src/types/ty.rs`, `rill-lang/src/types/infer.rs`, `rill-lang/src/lower.rs`
- Test: `rill-lang/tests/thunk_shape.rs` (extend)

**Interfaces:**
- Consumes: `arrow_arity` from Task 3.
- Produces: `pub fn flatten_thunk(t: &ValueTy) -> (Vec<&ValueTy>, &ValueTy)` in `types/ty.rs`, the ONLY copy; the two private copies are deleted and their callers import this one.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn flattening_a_nested_arrow_yields_its_arguments_in_order() {
    let t = ValueTy::thunk(
        ValueTy::Int,
        ValueTy::thunk(ValueTy::Double, ValueTy::Void),
    );
    let (args, ret) = rill_lang::types::ty::flatten_thunk(&t);
    assert_eq!(args, vec![&ValueTy::Int, &ValueTy::Double]);
    assert_eq!(ret, &ValueTy::Void);
}

#[test]
fn flattening_a_non_thunk_yields_no_arguments() {
    let (args, ret) = rill_lang::types::ty::flatten_thunk(&ValueTy::Int);
    assert!(args.is_empty());
    assert_eq!(ret, &ValueTy::Int);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p rill-lang --test thunk_shape flattening`
Expected: FAIL — the function is private in two modules.

- [ ] **Step 3: Make one copy public, delete the others**

Keep `types/ty.rs:5245`'s walk, rewritten for the binary variant (a loop that pushes `arg` and descends while `ret` is a `Thunk`). Delete `infer.rs:1059` `flatten_thunk`, `lower.rs:585` `flatten_value_thunk`, and `lower.rs:605` `is_curried_thunk` (the last exists only to tell a flat `Thunk` from a curried nest — a distinction the binary form cannot express, so every call site becomes the curried path). Rewrite every caller to `crate::types::ty::flatten_thunk`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p rill-lang --test thunk_shape flattening`
Expected: PASS (2 tests).

- [ ] **Step 5: Gate, then commit**

```bash
git add rill-lang/src rill-lang/tests/thunk_shape.rs
git commit -m 'Keep one flatten_thunk, in the type module'
```

---

### Task 5: Rename `Void` to `Unit`, because it is the unit type

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (the variant, the registry seed, every match arm), plus every consumer in `types/infer.rs`, `types/unify.rs`, `lower.rs`, `backend/interp.rs`
- Test: `rill-lang/tests/unit_type.rs` (new)

**Interfaces:**
- Consumes: nothing from earlier tasks.
- Produces: `ValueTy::Unit`; `ValueTy::Void` is gone.

**Measured basis.** `ValueTy::Void`'s own doc says "The unit type `()`. The only inhabitant is `Value::Void`", and the registry seeds `("()", ValueTy::Void)` (`ty.rs:2230`). GHC separates the two concepts — `:kind ()` is `data Unit = ()` (inhabited) while `Void` is `data Void` (empty) — and `()` and `Void` are distinct types (measured: both `f :: () -> Int` and `g :: Void -> Int` are legal in one module). rill has only the unit type, so the variant is misnamed. Renaming is behaviour-preserving; the compiler will find all 23 `ValueTy::Void` sites.

- [ ] **Step 1: Write the test that pins the meaning**

```rust
// rill-lang/tests/unit_type.rs
pub mod common;
use common::*;
use rill_lang::types::ty::TypeEnv;
use rill_lang::types::ValueTy;

#[test]
fn the_unit_type_is_named_unit() {
    // `()` is the unit type: it HAS an inhabitant, so it is not `Void`.
    let env = TypeEnv::with_builtins();
    assert_eq!(env.vty_of_name("()"), Some(ValueTy::Unit));
}

#[test]
fn a_unit_value_can_be_passed_and_read() {
    // `()` is an ordinary value, not a marker: a function takes it.
    let w = common::eval("f x = 1.0;", "f ()").expect("unit argument");
    assert!(w.result().is_some());
}
```

- [ ] **Step 2: Run it to verify it fails**

Run: `cargo test -p rill-lang --test unit_type`
Expected: FAIL — `ValueTy::Unit` does not exist.

- [ ] **Step 3: Rename the variant and every site**

`ValueTy::Void` → `ValueTy::Unit` throughout `rill-lang/src` (23 sites measured) and `rill-lang/tests`. The doc comment becomes: "The unit type `()`. Its only inhabitant is `Value::Void`; `IO ()` actions carry it. Measured: GHC's `()` is `data Unit = ()`, distinct from the EMPTY `data Void`, which rill does not have."

- [ ] **Step 4: Run it to verify it passes**

Run: `cargo test -p rill-lang --test unit_type`
Expected: PASS (2 tests).

- [ ] **Step 5: Gate, then commit**

```bash
git add rill-lang/src rill-lang/tests
git commit -m 'Name the unit type Unit, because it has an inhabitant'
```

**Note: why a constant is NOT typed `Thunk[Void, a]` (measured, decided).**

A constant IS the degenerate case of an arrow: `Void -> a` and `a` are isomorphic
(`to x _ = x`; `from f = f undefined`), so "you can get an `a` out of it, but it
can be applied to nothing" is a correct description. GHC nevertheless types a
constant as `a`, and the reason is the direction of that isomorphism:
`from` needs `undefined :: Void`, i.e. a LIE, because `Void` has no inhabitant.
Measured on GHC 9.10.3, both sides typecheck in one module —
`c :: Double` and `d :: Void -> Double` — and `:t c` still says `Double`.

Practical consequence: choosing the RIGHT side of the isomorphism costs
FORCEABILITY. `c :: Double` is a thunk that can be forced; `d :: Void -> Double`
is a function that is only forced when applied, and it can never be applied. rill
matches GHC: `c = 1.5` evaluates to `Value::Double(1.5)` with
`is_callable == false`, and `apply_callable` is unary, so a callable with no
argument is inexpressible at run time. Encoding a constant as
`Thunk[Void, a]` would therefore be a lossy spelling of something already
represented correctly.

`ValueTy::const_ty` (`ty.rs:151`) returns the nullary `Thunk([], [t])` and has
ZERO callers (measured: its only occurrence is its own definition) — it is dead,
and Task 2 deletes it. The empty type is a separate, unneeded gap.

---

### Task 6: Pin the four behaviours as tests

**Files:**
- Test: `rill-lang/tests/thunk_shape.rs` (extend), `rill-lang/tests/literal_constructors.rs`

**Interfaces:**
- Consumes: everything above.
- Produces: regression coverage for the Review Focus list.

- [ ] **Step 1: Add the four Review Focus tests**

```rust
#[test]
fn a_bare_named_reference_is_an_unknown_function_value() {
    let w = common::eval("double x = x * 2.0;", "double").expect("bare ref compiles");
    let r = w.result().unwrap();
    assert!(matches!(
        w.arena().get(r).unwrap(),
        rill_lang::arena::Value::Callable { .. }
    ));
}

#[test]
fn a_partial_application_keeps_the_remaining_parameter() {
    assert_eq!(
        common::eval("f x y = x + y; g = f 1.0;", "g 2.0").map(|w| {
            let r = w.result().unwrap();
            common::integral(&w, w.arena().get(r).unwrap())
        }),
        Ok(3)
    );
}

#[test]
fn a_surplus_constructor_argument_is_a_mismatch() {
    // GHC: "Couldn't match expected type `t0 -> T Int` with actual type `T a1`".
    let err = format!(
        "{}",
        common::eval("data T = J Int;", "J 1 2").unwrap_err()
    );
    assert!(err.contains("unify") || err.contains("mismatch") || err.contains("expects"), "{err}");
}
```

- [ ] **Step 2: Run them**

Run: `cargo test -p rill-lang --test thunk_shape`
Expected: PASS (all tests). A failure here is a real finding — record which Review Focus line it belongs to and fix that line's task, not the test.

- [ ] **Step 3: Gate, then commit**

```bash
git add rill-lang/tests
git commit -m 'Pin the function-value behaviours the binary arrow must keep'
```

---

### Task 7: Delete the dead arity fields the measurement found

**Files:**
- Modify: `rill-lang/src/ir.rs` (`ValueFunc`), `rill-lang/src/lower.rs`, `rill-lang/src/program.rs`, `rill-lang/src/backend/interp.rs`
- Test: covered by the gate (no behaviour changes)

**Interfaces:**
- Consumes: the measurement in the design note (item 8).
- Produces: `ValueFunc` without `arity`; `FragmentIr::output_value_regs` stays (it is read as a first-element accessor, which is a separate cleanup, recorded as a gap).

- [ ] **Step 1: Prove the field is dead**

Run: `grep -rn 'value_funcs' rill-lang/src/ | grep -v 'Vec::new()'` — expect only the struct field, the lowering field, and the move into `Ir`. Expect ZERO `.push`.

- [ ] **Step 2: Remove `ValueFunc::arity`**

It has no reader; removing it makes "arity lives in `FuncSig::value_ins`" a single statement rather than two.

- [ ] **Step 3: Gate, then commit**

```bash
git add rill-lang/src
git commit -m 'Drop ValueFunc::arity, which nothing reads'
```

---

### Task 8: Close the gap rows

**Files:**
- Modify: `docs/superpowers/DOCS-GAPS.md`

**Interfaces:**
- Consumes: the measurements from Tasks 1–6.
- Produces: updated status rows.

- [ ] **Step 1: Update the rows**

OD-64's `ValueTy` count note ("~222 `ValueTy::Double` sites") is unaffected; the rows that change are the ones citing `lam_count` or a flat `Thunk`. Add a new row only if a defect remains open, with its reproduction and owner.

- [ ] **Step 2: Verify the numbers cited still match the tree**

Run: `grep -rn 'lam_count' rill-lang/src/` — expected empty. `grep -rn 'fn flatten_thunk\|fn flatten_value_thunk\|fn is_curried_thunk' rill-lang/src/` — expected exactly one line, `ty.rs`'s `flatten_thunk`.

- [ ] **Step 3: Commit**

```bash
git add docs/superpowers/DOCS-GAPS.md
git commit -m 'Record the binary-arrow change in the gap list'
```
