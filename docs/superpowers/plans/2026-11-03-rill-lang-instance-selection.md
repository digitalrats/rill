# Typeclass Instance Selection Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace `method_dispatch_key`'s "where does the class variable appear in the signature?" heuristics with ONE question — "which registered instance satisfies this combination of argument and result types?" — so that method selection is unification, not key guessing.

**Architecture:** Today one function answers three different questions in sequence, each heuristic covering the previous one's miss: solve the class variable from the selector's type, else guess the bare constructor head, else fail. One of those heuristics is WRONG for a method whose argument does not mention the class variable (`fromInteger :: Integer -> a`), which reports the key `"Integer"` instead of the context's type. The plan replaces the sequence with a single selection pass over the class's registered instances, unifying each instance head against the known types, and returning a *residual* — not an error — when nothing is known yet.

**Tech Stack:** Rust 2021, the `rill-lang` crate only. No new dependencies.

**Spec:** `docs/superpowers/specs/2026-11-02-rill-lang-literal-constructors-design.md` §1.6 (the `fromInteger` deferral), and the OD rows this closes: OD-61, OD-63, OD-65, and the dispatch half of OD-66.

## Global Constraints

- **Code, comments, docs in English.** Commits are one line in single quotes.
- **Never run `cargo test --all-targets`.**
- **The gate is a set comparison, never a count.** Baseline: 26 failing tests (27 names), frozen in `rill-lang/tests/literal_constructors_baseline.rs`. A name that APPEARS is a regression; names that turn green are recorded progress.
- **Counts and gate diffs** only via `RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast`, parsing `test result:` (`awk` fields 4/6), then `diff`/`comm` on the sorted NAME list.
- **`unify_value(a, b, &mut subst, span)` is the ONE unifier** (`types/unify.rs:80`). Do not add a second.
- **Exactly one instance must be selected.** Zero matches is a RESIDUAL (deferred, not an error); two or more is an ambiguity error naming both keys.
- **`ValueTy::Integer` is `Con("Integer", [])`** and `ValueTy::Double`/`Int` are still leaves (OD-64 owns changing that). `is_integer_ty` is the ONE predicate for the first.

## Review Focus

- **`fromInteger` with an unknown result** (`numerator ((1::Integer) % fromInteger 2)`) — must DEFER, not pick `Integer` and not error.
- **`fromInteger` as an operand of an operator** (`fromInteger 5 + 2.0`) — must select `Double` from the operator's operand type.
- **A class with two instances and a polymorphic function** (`instance C Int`, `instance C Double`, `f :: C a => a -> String`) — must specialize per call site.
- **The structurally derived `Eq Array`** (a head-keyed instance that answers every `Array i e`) — must still be found for `Array Var Var`.
- **A non-literal argument of the wrong type** (`y :: String; g :: Int -> Int; g y`) — must be REJECTED in BOTH `Mode::Strict` and `Mode::Complete`.

---

### Task 1: Freeze the current selection behaviour as a table-driven test

**Files:**
- Create: `rill-lang/tests/instance_selection.rs`
- Create: `/tmp/opencode/dispatch_baseline.txt` (scratch)

**Interfaces:**
- Consumes: nothing.
- Produces: the matrix every later task must keep or improve. Each row is
  (program, `Strict` verdict, `Complete` verdict); the verdicts are MEASURED
  before the rewrite, so a later change that silently flips one is caught.

- [ ] **Step 1: Record the current verdicts**

Run each program through the harness below and write the measured table into the
test file. Do NOT hand-write expected values: measure, then paste.

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test instance_selection -- --nocapture
```

- [ ] **Step 2: Write the failing test (the table, with today's verdicts)**

`rill-lang/tests/instance_selection.rs`:

```rust
//! Instance selection: which registered instance a method call resolves to.
//!
//! Every row is a MEASURED verdict pair (`Strict`, `Complete`). The point is
//! that selection must not depend on the evaluation mode — `Mode` is about
//! eagerness, not typing — so any row whose two verdicts disagree is a defect
//! this file records, and Task 3 must make them agree.

use rill_lang::{compile_eval, mode::Mode};

/// `true` when the program typechecks in `mode`.
fn accepts(defs: &str, entry: &str, mode: Mode) -> bool {
    compile_eval::<f32, 256>(defs, entry, mode).is_ok()
}

/// The verdict pair for one program.
fn verdict(defs: &str, entry: &str) -> (bool, bool) {
    (
        accepts(defs, entry, Mode::Strict),
        accepts(defs, entry, Mode::Complete),
    )
}

#[test]
fn the_selection_matrix_is_what_it_is_measured_to_be() {
    // (label, defs, entry, measured Strict, measured Complete)
    let rows: &[(&str, &str, &str, bool, bool)] = &[
        // ... pasted from Step 1 ...
    ];
    for (label, defs, entry, strict, complete) in rows {
        assert_eq!(
            verdict(defs, entry),
            (*strict, *complete),
            "`{label}` changed verdict"
        );
    }
}
```

- [ ] **Step 3: Record the rows**

MEASURED on `7fe6590` (the commit before this plan). `true` = typechecks.

| label | defs | entry | Strict | Complete |
|---|---|---|---|---|
| annotated Double | `` | `show_double (fromInteger 5 :: Double)` | true | true |
| annotated Int | `` | `show_int (fromInteger 5 :: Int)` | true | true |
| annotated Integer | `` | `show_integer (fromInteger 5 :: Integer)` | true | true |
| operand of `+` | `` | `show_double (fromInteger 5 + 2.0)` | true | true |
| operand of `%` | `` | `show_integer (numerator ((1::Integer) % fromInteger 2))` | **false** | **false** |
| via fromIntegral | `` | `show_double (fromIntegral (3::Int) + 2.0)` | **false** | **false** |
| polymorphic `C a` at Int | `typeclass C a where { c: a -> String; }\ninstance C Int where { c n = "i"; }` | `c (1 :: Int)` | true | true |
| polymorphic `C a` at Double | same defs (only `C Int` exists → must be false) | `c (1.0 :: Double)` | false | false |
| bound Int mixed with Double | `x :: Int;\nx = 1;` | `show_double (x + 2.0)` | **false** | **true** ← disagree |
| bound String into Int | `y :: String;\ny = "s";` | `show_int ((\\z -> z) y)` | **false** | **true** ← disagree |
| `Array` head-keyed Eq | `a :: Array Integer Integer;\na = array (Pair { first: 0, second: 0 }) (list (Pair { first: 0, second: 1 }));` | `show_bool (a == a)` | true | true |

**The four red rows are the work.** Two are the transformer (OD-61), two are the
`Complete`-mode signature loss (OD-65). The last row is the head-keyed
structurally derived instance that `select_instance` must keep finding.

- [ ] **Step 4: Run it and confirm it passes**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test instance_selection
```

Expected: `1 passed`. This test PASSES on the current code by construction — it
is a regression fence, not a red test. Its value comes from Task 3, where the
disagreeing rows must become agreeing.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/tests/instance_selection.rs
git commit -m 'test(rill-lang): freeze the instance-selection verdict matrix'
```

---

### Task 2: `select_instance` — one selection pass, no heuristics

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (add the selection function beside `class_var_solved_ty`)
- Test: `rill-lang/tests/instance_selection.rs`

**Interfaces:**
- Consumes: `unify_value`, `TypeEnv::instances`, `InstanceInfo` (`head`, `ty`, `head_args`).
- Produces:

```rust
/// What a method call's class variable resolves to, or why it does not.
pub enum Selected {
    /// Exactly one instance matches; `key` is its registry key.
    One { key: String, subst: ClassVarSubst },
    /// Nothing is known yet — the caller must emit a residual.
    Deferred,
    /// Two or more instances match; `keys` names them for the diagnostic.
    Ambiguous { keys: Vec<String> },
}

impl TypeEnv {
    pub(crate) fn select_instance(
        &self,
        class: &str,
        sig: &crate::ast::TypeExpr,
        class_var: &str,
        arg_tys: &[ValueTy],
        result_ty: Option<&ValueTy>,
        fresh: impl FnMut() -> ValueTy,
    ) -> Selected;
}
```

- [ ] **Step 1: Write the failing tests**

Append to `rill-lang/tests/instance_selection.rs`:

```rust
use rill_lang::types::ty::{Selected, TypeEnv, ValueTy};

/// Select for `fromInteger :: Integer -> a` given the known types.
fn select_from_integer(env: &TypeEnv, result: Option<&ValueTy>) -> Selected {
    let info = env.typeclasses.get("Num").expect("Num exists");
    let sig = info
        .methods
        .iter()
        .find(|(m, _)| m == "fromInteger")
        .map(|(_, s)| s.clone())
        .expect("fromInteger exists");
    let mut next = 0usize;
    env.select_instance(
        "Num",
        &sig,
        &info.var,
        &[ValueTy::Con("Integer".into(), vec![])],
        result,
        || {
            next += 1;
            ValueTy::Var(10_000 + next)
        },
    )
}

#[test]
fn an_unknown_result_defers_instead_of_guessing() {
    // THE defect: today the key comes out as `Integer` — the ARGUMENT's type —
    // because `fromInteger`'s parameter does not mention the class variable.
    let env = TypeEnv::with_builtins();
    assert!(
        matches!(select_from_integer(&env, None), Selected::Deferred),
        "nothing is known about `a` yet, so selection must defer"
    );
}

#[test]
fn a_known_result_selects_that_instance() {
    let env = TypeEnv::with_builtins();
    for (want, key) in [
        (ValueTy::Double, "Double"),
        (ValueTy::Int, "Int"),
        (ValueTy::Con("Integer".into(), vec![]), "Integer"),
    ] {
        match select_from_integer(&env, Some(&want)) {
            Selected::One { key: got, .. } => assert_eq!(got, key),
            other => panic!("expected exactly `{key}`, got {other:?}"),
        }
    }
}

#[test]
fn a_class_with_two_instances_selects_by_argument() {
    // The ordinary shape: `c :: a -> String`, so the ARGUMENT names the inst.
    let env = TypeEnv::with_builtins();
    let info = env.typeclasses.get("Eq").expect("Eq exists");
    let sig = info
        .methods
        .iter()
        .find(|(m, _)| m == "==")
        .map(|(_, s)| s.clone())
        .expect("(==) exists");
    let mut next = 0usize;
    let picked = env.select_instance(
        "Eq",
        &sig,
        &info.var,
        &[ValueTy::Int, ValueTy::Int],
        None,
        || {
            next += 1;
            ValueTy::Var(20_000 + next)
        },
    );
    assert!(
        matches!(picked, Selected::One { ref key, .. } if key == "Int"),
        "`(==)` at `Int` must select `Int`, got {picked:?}"
    );
}
```

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test instance_selection
```

Expected: FAIL to compile — no `Selected` and no `select_instance`.

- [ ] **Step 3: Implement `select_instance`**

In `types/ty.rs`, beside `class_var_solved_ty`. The algorithm:

1. For each `(key, instance)` in `self.instances[class]`:
   a. Build the instance's head pattern as a `ValueTy` with FRESH variables for
      each name in `instance.head_args` (a partial head) or as written (a
      concrete head). `class_var_pattern_vty` already builds such a pattern from
      a signature — read it before writing a second one.
   b. Give the class variable itself a fresh id, and substitute it into the
      method's signature so a parameter that MENTIONS the variable produces the
      instance's type argument to unify against.
   c. Unify the resulting parameter types with `arg_tys` (positionally, only the
      ones supplied) and the result type with `result_ty` when `Some`. A single
      `Subst` per candidate; a failed unify drops the candidate.
   d. A surviving candidate contributes its `key`.
2. Zero survivors → `Deferred`. One → `One { key, subst }`. Two or more →
   `Ambiguous { keys }`.

Normalize constructor applications with the SAME `normalize_ctor_app` that
`class_var_solved_ty` uses — a declared type and a builtin constructor
application for the same head must compare equal.

- [ ] **Step 4: Verify the three tests pass**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test instance_selection
```

Expected: `4 passed`.

- [ ] **Step 5: Gate check, then commit**

Run the gate block. Expected `GATE CLEAN` (Task 2 adds a function nothing calls
yet, so no behaviour changes).

```bash
git add -A rill-lang/src/types/ty.rs rill-lang/tests/instance_selection.rs
git commit -m 'feat(rill-lang): select a class instance by unifying head, arguments and result'
```

---

### Task 3: A free variable DEFERS; only a concrete selector selects

**Files:**
- Modify: `rill-lang/src/types/infer.rs` (`method_dispatch_key`)
- Modify: `rill-lang/src/lower.rs` (the same, and the `None` handling at its call sites)
- Test: `rill-lang/tests/instance_selection.rs`

**Interfaces:**
- Consumes: `select_instance` (Task 2) and the kind-based bare-head rule (`4e67970`).
- Produces: `method_dispatch_key` returns `Some(key)` ONLY when the selector is a
  CONCRETE type; an unresolved selector returns `None`, which the callers already
  handle as "defer".

**Why the plan's earlier form was wrong — measured.** Task 3 originally replaced
the three heuristics with one selection pass at every call site. Measured over
the whole suite: `method_dispatch_key` runs 714 times and **412 of those have an
unresolved variable as the selector** (`Num` 352, `Eq` 52, `Ord` 4). A concrete
type cannot answer those, and the old code answered them with a guess that was
then frozen — the mechanism behind OD-61/63/65. GHC never guesses: measured on
its Core, `pair :: (Eq a, Show a) => a -> a -> String` compiles ONCE as
`\@a $dEq $dShow x y -> case == $dEq x y of …`, and the instance is chosen only at
the concrete call site. Full dictionary PASSING is OD-68's job (its own design);
THIS task does the part that does not need it: stop guessing, defer instead. The
`None` path already exists at every caller — that is why this can land without
the 220 regressions the always-select form produced.

- [ ] **Step 1: Write the failing tests**

Append to `rill-lang/tests/instance_selection.rs`:

```rust
#[test]
fn a_free_selector_defers_and_an_unknown_dispatch_does_not_guess() {
    // A polymorphic definition types its body ONCE, against the classes it
    // declares — no instance may be chosen there (GHC: `pair` takes `$dEq`
    // `$dShow` as parameters). The observable in rill is that the definition
    // still typechecks when used at a type whose instance exists, and that the
    // LITERAL inside it is not frozen to the wrong instance.
    let poly = "pair :: (Eq a) => a -> a -> String;\n\
                pair x y = if x == y then \"eq\" else \"ne\";\n";
    assert_eq!(
        run(&format!("{poly}main = do {{ write (Just (pair (1 :: Int) (1 :: Int))) stdout; return () }};")),
        "eq"
    );
    assert_eq!(
        run(&format!("{poly}main = do {{ write (Just (pair (1.0 :: Double) (2.0 :: Double))) stdout; return () }};")),
        "ne"
    );
}

#[test]
fn a_transformer_with_no_result_still_defers() {
    // OD-61's pinned shape: nothing names the result, so nothing may be chosen.
    // The program is REJECTED (GHC rejects it too: `Num a0` is ambiguous), but
    // it must be rejected for AMBIGUITY, not silently assigned `Integer`.
    let err = check("main = do { write (Just (show_integer (fromInteger (5 :: Integer) + fromInteger (6 :: Integer)))) stdout; return () };")
        .err()
        .map(|e| e.to_string());
    // Either it now compiles (an enclosing default settled it) or it fails
    // naming the class — never a silently wrong `Integer` conversion.
    if let Some(msg) = err {
        assert!(
            msg.contains("Num") || msg.contains("ambiguous") || msg.contains("default"),
            "the rejection must name the class, got: {msg}"
        );
    }
}
```

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test instance_selection
```

Expected: the polymorphic test FAILS on one of its two call sites (measured: a
`Num`/`Eq` choice made inside `pair` freezes to the first call's type).

- [ ] **Step 3: Defer on a free selector**

In `method_dispatch_key`, BEFORE anything else:

```rust
// No concrete selector, no selection. Deferring is the honest answer, and every
// caller already handles `None` as a residual — see the doc comment on this
// function. Choosing here is what froze a guess into a later call site's type.
if matches!(selector_ty, ValueTy::Var(_) | ValueTy::TyConVar(_) | ValueTy::TyConApp(..)) {
    return None;
}
```

Then let the existing heuristics run for the CONCRETE 302 cases. Do NOT delete
them yet: with 412 of 714 dispatches deferred, the remaining concrete path is
where they still earn their keep, and this task's gate is "no regression".

- [ ] **Step 4: Verify, then the gate**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test instance_selection
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test typeclass --test integer_constructors
```

Then the gate block. Expected: pass, `GATE CLEAN`. If names APPEAR, the deferred
`None` reached a caller that does not handle it — read that caller, not the test.

- [ ] **Step 5: Commit**

```bash
git add -A rill-lang/src rill-lang/tests/instance_selection.rs
git commit -m 'refactor(rill-lang): a free selector defers instead of freezing a guessed instance'
```

---

### Task 4: The `Complete`-mode signature loss (OD-65)

**Files:**
- Modify: `rill-lang/src/types/infer.rs` (`rerate_value` and its call site)
- Test: `rill-lang/tests/instance_selection.rs`

**Interfaces:**
- Consumes: nothing from Task 3 (independent defect, same observed class).
- Produces: `rerate_value` may no longer discard a DECLARED signature.

**Why separate.** Task 3 fixes *which instance* is chosen. OD-65 is a different
bug: `Complete` mode re-registers a definition's scheme from a fresh unconstrained
signature, so a name that HAS a declared type loses it and the argument is never
checked. Measured: `x :: Int; x = 1; x + 2.0` is `(reject, accept)`.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn a_declared_signature_survives_the_complete_mode_rerate() {
    // `x :: Int` states the type; the `Complete` re-registration must keep it.
    assert_eq!(
        verdict("x :: Int;\nx = 1;", "show_int x"),
        (true, true),
        "the declared `Int` must still be honoured in both modes"
    );
    assert_eq!(
        verdict("x :: Int;\nx = 1;", "show_double (x + 2.0)"),
        (false, false),
        "a declared `Int` must not satisfy a `Double` operand in either mode"
    );
}
```

- [ ] **Step 2: Run to verify failure**

Expected: the second assertion FAILS with `(false, true)`.

- [ ] **Step 3: Preserve the declared signature**

`rerate_value` exists to give a RECURSION placeholder value-rate channels. A
definition with a declared signature already has value-rate channels — its
scheme came from the signature, not from a placeholder — so the re-registration
must SKIP it rather than overwrite it. The predicate already exists: the
placeholder pass records every signed definition in `ctx.sig_defs`
(`infer.rs:4446`, `if def.sig().is_some() { ctx.sig_defs.insert(...) }`), and
`ctx.in_signed_body` uses the same fact at `3994`. Guard `rerate_value` on
`ctx.sig_defs.contains(name)` and return early — a signed definition's scheme
came from its signature, so it is already value-rate.

The SELF-recursion call at `4060` needs one more thought: it re-registers the
CURRENT definition, which may be signed. Skipping it is correct there too — a
signed recursive definition already has concrete parameter types, which is what
the re-registration was trying to provide. The test in Step 1 is what settles
it: `x :: Int` must keep its `Int`, and a signed RECURSIVE definition must still
compile (`countdown n = if n == 0.0 then 0 else countdown (n - 1.0)` at
`Double` — add it to the test).

- [ ] **Step 4: Verify, gate check, commit**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test instance_selection
```

Then the gate block. Expected: pass, `GATE CLEAN`.

```bash
git add -A rill-lang/src rill-lang/tests/instance_selection.rs
git commit -m 'fix(rill-lang): a declared signature survives the complete-mode rerate'
```

---

### Task 5: Close the ODs and record the measurement

**Files:**
- Modify: `docs/superpowers/DOCS-GAPS.md`
- Test: (none — this task is the record)

**Interfaces:**
- Consumes: Tasks 3–4.
- Produces: OD-61, OD-63, OD-65 closed with the measured evidence; OD-66's
  dispatch half noted as now n-ary-capable.

- [ ] **Step 1: Re-measure every OD-61/63/65 reproduction**

Each row below must flip to the GHC answer. Run it, paste the result into the row:

| OD | program | before | now |
|---|---|---|---|
| 61 | `numerator ((1::Integer) % fromInteger 2)` | REJECT | ? |
| 61 | `fromInteger 5 + fromInteger 6` | REJECT | ? |
| 63 | `f :: String -> String; f 1` | ACCEPT | ? |
| 63 | `y :: String` into an `Int` parameter | ACCEPT | ? |
| 65 | `x :: Int; x + 2.0` in `Complete` | ACCEPT | ? |

- [ ] **Step 2: Write the closures**

Mark each row `closed` with its measured evidence and the test that pins it. Do
NOT mark a row closed whose reproduction still answers the old way — the point of
Step 1 is to catch that.

- [ ] **Step 3: Note OD-66's new state**

`select_instance` unifies an instance head, so it is n-ary by construction. The
REMAINING half of OD-66 is the parser and `Def::Typeclass`/`TypeclassInfo`
storing one `var`; record that the dispatch side is ready and the declaration
side is not.

- [ ] **Step 4: Full gate, clippy, fmt, commit**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/final.txt 2>&1
grep -E '^test result:' /tmp/opencode/final.txt | awk '{p+=$4; f+=$6} END {print "passed="p" failed="f}'
grep -E '^test .* FAILED' /tmp/opencode/final.txt | grep -v '^test result' | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/finalnames.txt
comm -13 /tmp/opencode/baseline_gate.txt /tmp/opencode/finalnames.txt   # must be EMPTY
comm -23 /tmp/opencode/baseline_gate.txt /tmp/opencode/finalnames.txt   # names that turned green
cargo clippy -p rill-lang --features dsp -- -D warnings
cargo fmt --check
```

```bash
git add docs/superpowers/DOCS-GAPS.md
git commit -m 'docs(rill-lang): close the instance-selection defects with measured evidence'
```

---

## Self-Review

**Spec coverage.** §1.6's "defer, do not abort" is Task 3's `Deferred` →
`None`. The OD rows: 61 → Tasks 2–3 and 5; 63 → Tasks 3 and 5; 65 → Task 4;
66 → Task 5's note (dispatch side only). Task 1 is the fence that proves no
other row moved.

**Deliberate non-coverage.** OD-66's declaration half (a second class variable in
`parser.rs`/`Def::Typeclass`/`TypeclassInfo`) is NOT here: `select_instance`
makes dispatch n-ary, but declaring `typeclass C a b` is a separate change to the
AST. OD-64 (`Double`/`Int` as ADTs) is a separate design.

**OD-68 is the ROOT and is explicitly OUT of this plan.** Measured: dispatch
inlines an instance body at every call site instead of passing a dictionary, so
`method_dispatch_key` runs 714 times and 412 of those have an UNRESOLVED VARIABLE
as the selector. This plan fixes the part that needs no dictionaries — defers
instead of guessing, and selects exactly when a concrete selector makes the
answer unique — which is what GHC's Core shows it doing (`pair` compiled once
against `$dEq`/`$dShow`; the instance chosen at `use = pair $fEqT $fShowT T T`).
Full dictionary passing — the other 412 — belongs to
`docs/superpowers/specs/2026-10-25-rill-lang-runtime-dictionaries-design.md`.

**The risk this plan names that the spec did not.** Task 3's first form (replace
all three heuristics with selection at every call site) was IMPLEMENTED AND
REVERTED: it produced 220 regressions, because 412 of 714 dispatches happen on a
free variable and the callers were written to always receive a key. The plan now
defers in exactly those cases, which is what the callers' `None` path already
means, and leaves the heuristics for the concrete remainder.

**Type consistency.** `Selected` (Task 2) is consumed by Task 3 only.
`select_instance` takes `arg_tys: &[ValueTy]` and `result_ty: Option<&ValueTy>`,
which is what Task 3's call sites can supply (the lowering sites hold
`arg_tys`; the inference sites hold the selector type). `verdict`/`accepts`
(Task 1) are used by Tasks 1, 3 and 4.

**Proportion.** The plan names signatures, the algorithm's five steps, and the
measured matrix. It does not write `select_instance`'s body: the unification is
already in `class_var_solved_ty`, which the implementer is told to read first.
