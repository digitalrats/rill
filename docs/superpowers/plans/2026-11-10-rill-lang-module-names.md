# Module-scoped names: one binding table — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace `TypeEnv`'s eight per-kind name tables with ONE `bindings` table that records each name once per module, so a duplicate declaration is an error, a cross-module collision is ambiguous at its use, and `merge_prelude_decls` (the prelude special case) is deleted.

**Architecture:** A name resolves through `TypeEnv::bindings: HashMap<String, Vec<NameBinding>>`. Each `NameBinding` carries the declaration's MODULE id, its KIND (record / sum / abstract / newtype / alias / class / builtin-ctor), and that kind's payload (fields, target, methods, arity). Registration happens once per module, so two bindings with the same module are a duplicate and two bindings from different modules are a collision. The Prelude is registered exactly like a user module; nothing filters it. Because `TypeEnv` already outlives inference and is handed to `Lowerer` as `&tp.type_env`, both stages resolve names through the same table with no second implementation.

**Tech Stack:** Rust, `rill-lang` crate. No new dependencies.

**Spec:** `docs/superpowers/DOCS-GAPS.md` row OD-107, and the GHC 9.10.3 measurements recorded there.

## Global Constraints

- **The criterion is GHC 9.10.3** (`/home/mikek/.ghcup/bin/ghc`). Every rule below was measured; never invent one.
- **Gate:** `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`. Compare the **set** of failing names, never the count. Baseline at plan time is **1523 passed / 31 failed**; the 31 are pre-existing and must not change. The baseline set lives at `/tmp/opencode/base_names.txt`.
- **A test encoding divergence from GHC is corrected to GHC's behaviour**, not preserved.
- Commit messages: one line, single quotes, English.
- No leftover `rill-lang/tests/zz_*.rs`. Back up to `/tmp/opencode` before any destructive action.
- `rill-core` is not touched.
- Every deviation from the baseline set is zero. A new failing name is a bug in the task.

## The three measured rules

| # | Rule | GHC 9.10.3 measurement |
|---|---|---|
| 1 | Duplicate name **within one module** | `Multiple declarations of 'P'` — for `data`→`data`, `data`→`newtype`, `type`→`type`, `type`→`data`, `data`→`type`, and one constructor name in two types (`Multiple declarations of 'Mk'`) |
| 2 | A name colliding **across modules** | `Ambiguous occurrence 'Maybe'` / `'map'` — reported at the USE site. An explicit import LIST does **not** fix it (`import Helper (helperName)` still ambiguous). |
| 3 | An explicit **`hiding`** import | Fixes it: `import Prelude hiding (map)` then `map x = x` compiles; `import Helper hiding (helperName)` behaves identically |

**Prelude is not special** (measured, four ways): `NoImplicitPrelude` + explicit `import Prelude (…)` compiles; `import Prelude hiding (map)` is legal exactly like `import Helper hiding (helperName)`; `import qualified Prelude as P` works (`P.fromInteger 3` → `3`) exactly like `import qualified Helper as H`. It is an implicit import, nothing more.

rill has no user `import` syntax (measured: no `KwImport` token, no `Decl::Import`), so rule 3 has no surface form yet — the data model must be ready for it, but no task implements the syntax.

## Review Focus

1. **A name legal in more than one space.** `data P = P` declares a TYPE `P` and a CONSTRUCTOR `P`; Haskell 2010 §1.4 keeps types/constructors in one space and values in another, so `data P = P` plus a binding `P` is legal and must not be reported.
2. **A stale table entry after a redeclaration.** Measured today: `newtype ST s a = …` leaves the earlier `data ST` record in `data_types`, so the name answers from a shape its declaration no longer has. With one table this cannot happen, but the cross-KIND collision (data → newtype) must still be reported as ambiguity, not merged.
3. **Modules registered earlier.** `IMPLICIT_MODULES` are registered one module at a time; a name shared between `primitives` and `prelude` is rule 2 (ambiguity), not rule 1 (duplicate).
4. **Value shadowing is rill's current contract.** Six test files pin that a user definition WINS over a Prelude definition. Rule 2 changes that contract for values too, so those tests are corrected to GHC's rule in Task 5, not preserved.
5. **Export-filtered modules.** `register_prelude_with` filters a module by its export list before registering, so the duplicate check must run on the FILTERED list.
6. **Lowering must not re-derive.** Lowering today calls `self.env.{data_types, newtypes, type_entry, …}` 34 times (inference: 21). Every one of those must go through the new queries, or the two stages can disagree about the same name — the failure mode already hit twice on field selectors.

---

## Target model

```rust
/// Which space a binding occupies. Types and constructors share one space
/// (Haskell 2010 §1.4); values are the other.
pub enum NameSpace { Type, Value }

/// One module's declaration of a name.
pub struct NameBinding {
    pub module: ModuleId,
    pub space: NameSpace,
    pub kind: NameKind,
}

pub enum NameKind {
    Record(DataInfo),            // data … = { … }
    Sum(DataInfo),               // data … = A | B
    Abstract,                    // data World;
    Newtype(NewtypeInfo),
    Alias(TypeExpr),
    Class(TypeclassInfo),
    BuiltinCtor { arity: usize }, // List, Pair, Maybe, …
    Value(Scheme),               // a definition's scheme
}

pub struct TypeEnv {
    bindings: HashMap<String, Vec<NameBinding>>,
    // unchanged, NOT name tables:
    scalars: Vec<(String, ScalarType)>,
    instances: HashMap<String, HashMap<String, InstanceInfo>>,
    foreign_sigs / builtin_sigs / constrained_sigs: HashMap<String, TypeExpr>,
    imported_modules: HashSet<&'static str>,
    …
}
```

`data_arities`, `ctor_kinds`, `buffer_ctors` become derived: arity lives in the binding (`Record`/`Sum`/`Newtype`/`BuiltinCtor` carry it), and `buffer_ctors` stays a `HashSet` seeded by `with_builtins` (it is a capability marker, not a declaration).

Resolution queries return `Result` where ambiguity matters:

```rust
fn type_bindings(&self, name: &str) -> &[NameBinding]        // all, in registration order
fn resolve_type(&self, name: &str) -> Option<&NameBinding>   // None if ambiguous
fn type_is_ambiguous(&self, name: &str) -> bool
fn field_owner(&self, field: &str) -> Option<(&str, usize, ValueTy)>
```

---

## File structure

| File | Responsibility |
|---|---|
| `rill-lang/src/types/ty.rs` | `NameBinding`/`NameKind`/`ModuleId`, `bindings`, the queries, registration rewritten onto them, the derived-arity shims |
| `rill-lang/src/types/infer.rs` | delete `merge_prelude_decls`; register the prelude as a module; report ambiguity at use sites |
| `rill-lang/src/types/tcx.rs` | allocate the user module's `ModuleId` |
| `rill-lang/src/lower.rs` | switch its 34 name lookups to the queries |
| `rill-lang/tests/module_names.rs` | new pins for all three rules |

---

### Task 1: Add `NameBinding` and register every declaration kind through it

**Files:**
- Modify: `rill-lang/src/types/ty.rs`
- Test: `rill-lang/tests/module_names.rs` (create)

**Interfaces:**
- Consumes: nothing.
- Produces: `pub struct NameBinding { pub module: ModuleId, pub space: NameSpace, pub kind: NameKind }`, `pub type ModuleId = u32`, `TypeEnv::bindings: HashMap<String, Vec<NameBinding>>`, and `TypeEnv::bind(&mut self, module: ModuleId, decl: &Decl)`.

- [ ] **Step 1: Write the failing test**

Create `rill-lang/tests/module_names.rs`:

```rust
//! Module-scoped names (OD-107). A name declared twice in ONE module is an
//! error; a name declared in two different modules is ambiguous at its USE.
//! Every rule and message was measured on GHC 9.10.3.

/// The rejection message, or an empty string when the program compiled.
fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

/// The `TypeEnv` the compiler builds for `decls` — the object every consumer
/// reads, so an assertion here is about the compiler, not a test-local copy.
/// Same shape as `tests/type_names.rs::env_of`.
fn env_of(decls: &str) -> rill_lang::types::ty::TypeEnv {
    let src = format!("{decls}\nmain = 1.0;");
    let toks = rill_lang::lexer::tokenize(&src).unwrap();
    let prog = rill_lang::parser::parse(&toks, src.as_bytes()).unwrap();
    rill_lang::types::infer::infer_module(&prog, rill_lang::mode::Mode::Complete)
        .expect("the probe program must infer")
        .type_env
}

#[test]
fn every_declaration_kind_reaches_the_one_table() {
    // The registry question, not a compile question: after registration each
    // declared name has exactly one binding, whatever kind it is.
    let env = env_of(
        "data R = { x: Double };\ndata S = A | B;\ndata O;\nnewtype N = N Double;\n\
         type Al = Double;\ntypeclass C a where { m: a; };\nmain = 1.0;",
    );
    for name in ["R", "S", "O", "N", "Al", "C", "A", "B"] {
        assert_eq!(
            env.binding_count(name),
            1,
            "`{name}` must have exactly one binding, got {}",
            env.binding_count(name)
        );
    }
}
```

`binding_count` is a plain `pub` query on `TypeEnv`:
`pub fn binding_count(&self, name: &str) -> usize { self.bindings.get(name).map_or(0, |v| v.len()) }`.

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: FAIL to compile — `TypeEnv::binding_count` does not exist.

- [ ] **Step 3: Add the model and route every registration through `bind`**

In `ty.rs`, add `ModuleId`, `NameSpace`, `NameKind`, `NameBinding`, the `bindings` field, `bind`, `binding_count`. Rewrite the bodies of `register_decls` (the `TypeAlias`, `Newtype`, `Typeclass` arms) and `register_data_decls` (`Data`, `Sum`, `Abstract`) to call `bind(module, decl)` instead of inserting into the eight tables. `Decl::Data`/`Decl::Sum` also bind every CONSTRUCTOR name to the same type (a constructor resolves to its type).

Keep `ModuleId` on `TypeEnv` as `current_module: ModuleId`, bumped by `begin_module()`; `register_decls` uses it.

- [ ] **Step 4: Run the test to verify it passes**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: PASS.

- [ ] **Step 5: Run the gate; it MUST be red, and the diff tells you what remains**

Run the gate and `comm -13 /tmp/opencode/base_names.txt /tmp/opencode/after_t1.txt`.
Expected: a large red set — every reader still asks the deleted tables. This task is a migration, not a green step; record the set in the commit message body so the next task's diff is measurable. Do NOT commit a build that fails to compile: Task 1 ends when `cargo check` passes, with readers temporarily going through shim methods (see Step 6).

- [ ] **Step 6: Keep the readers compiling with derived shims**

Add private shims that answer from `bindings`, so the crate compiles while call sites migrate:

```rust
fn data_types_shim(&self) -> impl Iterator<Item = (&String, &DataInfo)>;
fn data_type(&self, name: &str) -> Option<&DataInfo>;
fn newtype_info(&self, name: &str) -> Option<&NewtypeInfo>;
```

Replace the field accesses mechanically (`self.data_types.get(n)` → `self.data_type(n)`), then delete the old fields. `cargo check -p rill-lang --features dsp` must pass at the end of this step.

- [ ] **Step 7: Commit**

```bash
git add rill-lang/src/types/ty.rs rill-lang/src/types/infer.rs rill-lang/src/lower.rs rill-lang/src/dicts.rs rill-lang/src/types/ffi.rs rill-lang/src/types/tcx.rs rill-lang/tests/module_names.rs
git commit -m 'refactor(rill-lang): register every type name in one bindings table'
```

---

### Task 2: Duplicate inside one module is an error

**Files:**
- Modify: `rill-lang/src/types/ty.rs`
- Test: `rill-lang/tests/module_names.rs`

**Interfaces:**
- Consumes: `bindings`, `current_module` from Task 1.
- Produces: `TypeEnv::bind` returns `Result<(), CompileError>`; `register_decls` propagates it.

- [ ] **Step 1: Write the failing test**

Append to `rill-lang/tests/module_names.rs`:

```rust
fn assert_duplicate(src: &str, what: &str) {
    let e = err(src);
    assert!(
        e.contains("Multiple declarations"),
        "{what}: expected a duplicate-declaration error, got: {e:?}"
    );
}

#[test]
fn two_data_declarations_of_one_name_collide() {
    assert_duplicate("data P = { x: Double };\ndata P = { y: Double };\nmain = 1.0;", "data then data");
}

#[test]
fn a_data_then_a_newtype_of_one_name_collide() {
    assert_duplicate("data P = P Double;\nnewtype P = P Double;\nmain = 1.0;", "data then newtype");
}

#[test]
fn two_type_synonyms_of_one_name_collide() {
    assert_duplicate("type P = Double;\ntype P = Int;\nmain = 1.0;", "type then type");
}

#[test]
fn a_synonym_and_a_data_declaration_collide_both_ways() {
    assert_duplicate("type P = Double;\ndata P = P Double;\nmain = 1.0;", "type then data");
    assert_duplicate("data P = P Double;\ntype P = Double;\nmain = 1.0;", "data then type");
}

#[test]
fn one_constructor_name_in_two_types_collides() {
    assert_duplicate("data A = Mk Double;\ndata B = Mk Double;\nmain = 1.0;", "constructor in two types");
}

#[test]
fn a_type_and_a_value_may_share_a_name() {
    assert!(
        err("data P = { x: Double };\nP = 1.0;\nmain = 1.0;").is_empty(),
        "Haskell 2010 §1.4 keeps types and values in separate spaces"
    );
}

#[test]
fn distinct_names_are_unaffected() {
    assert!(err("data A = { x: Double };\ndata B = { y: Double };\nmain = 1.0;").is_empty());
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: the five `assert_duplicate` tests FAIL with `got: ""` (programs compile); the two controls PASS.

- [ ] **Step 3: Make `bind` reject a same-module duplicate**

In `bind`, look up `bindings[name]`; if any entry has `module == self.current_module` **and the same `space`**, return `CompileError::Type` with `` format!("Multiple declarations of `{name}`") ``. Two entries in DIFFERENT spaces are legal (Review Focus 1). Propagate the `Result` through `register_decls`, `register_data_decls`, and their callers.

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: 8 passed.

- [ ] **Step 5: Run the gate and diff**

Run the gate; `comm -13 /tmp/opencode/base_names.txt /tmp/opencode/after_t2.txt`
Expected: **empty**. Any name here is a regression.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/types/ty.rs rill-lang/src/types/infer.rs rill-lang/src/types/tcx.rs rill-lang/tests/module_names.rs
git commit -m 'fix(rill-lang): reject a name declared twice in one module'
```

---

### Task 3: Delete `merge_prelude_decls` and register the Prelude as a plain module

**Files:**
- Modify: `rill-lang/src/types/infer.rs` (delete `merge_prelude_decls`, ~3547-3572; rewrite the call at ~3757)
- Modify: `rill-lang/src/types/ty.rs` (`register_prelude_with` calls `begin_module()` first)
- Test: `rill-lang/tests/module_names.rs`

**Interfaces:**
- Consumes: `begin_module`, `bind`, `bindings`.
- Produces: no new public API; `merge_prelude_decls` ceases to exist.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn a_declaration_colliding_with_the_prelude_is_legal_on_its_own() {
    // GHC accepts the DECLARATION and reports the USE (rule 2).
    let e = err("data Maybe a = Nope | Yep a;\nmain = 1.0;");
    assert!(e.is_empty(), "declaring a colliding name is legal; got: {e:?}");
}

#[test]
fn a_prelude_name_surviving_a_user_declaration_is_still_visible() {
    // merge_prelude_decls DROPPED the Prelude decl when a user name matched it.
    // GHC keeps both; the Prelude one must still answer when no ambiguity is
    // reached, which is what `Prelude.Maybe` would be for — unreachable today,
    // so the pin is that registration keeps BOTH bindings.
    let env = env_of("data Maybe a = Nope | Yep a;\nmain = 1.0;");
    assert_eq!(
        env.binding_count("Maybe"),
        2,
        "the Prelude's `Maybe` and the user's must BOTH be registered"
    );
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: `a_prelude_name_surviving_a_user_declaration_is_still_visible` FAILS with `got 1` — `merge_prelude_decls` dropped the Prelude binding.

- [ ] **Step 3: Delete the special case**

Remove `merge_prelude_decls`. Where the whole-program path consumed its result (`let surviving: HashSet<&str> = prelude_decls.iter().map(...)` and the `prelude_schemes` filter), seed ALL of the Prelude's schemes instead of the surviving subset. Give each implicit module its own `begin_module()` in `register_prelude_with`.

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: PASS (the second pin now sees 2 bindings).

- [ ] **Step 5: Run the gate and diff**

Expected: the six value-shadowing tests from Review Focus 4 now fail (the Prelude scheme is no longer dropped, so `Prelude.gcd` and a user `gcd` are both present and the resolution must report ambiguity — Task 4 adds that report; until then they may resolve to the wrong one). That set is the input to Task 4; record it in the commit body. Any failure OUTSIDE that set is a regression.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/types/infer.rs rill-lang/src/types/ty.rs rill-lang/tests/module_names.rs
git commit -m 'refactor(rill-lang): register the prelude as a plain module and drop merge_prelude_decls'
```

---

### Task 4: Report a cross-module collision as ambiguous at its use

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (queries), `rill-lang/src/types/infer.rs` (use-site reports)
- Test: `rill-lang/tests/module_names.rs`

**Interfaces:**
- Consumes: `bindings`.
- Produces: `TypeEnv::type_is_ambiguous(&self, name: &str) -> bool`, `resolve_type(&self, name: &str) -> Option<&NameBinding>`; the same pair for values.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn a_user_type_colliding_with_a_prelude_type_is_ambiguous() {
    let e = err("data Maybe a = Nope | Yep a;\nf :: Maybe Int -> Int;\nf _ = 1;\nmain = 1.0;");
    assert!(
        e.contains("Ambiguous"),
        "expected `Ambiguous occurrence` at the type's use, got: {e:?}"
    );
}

#[test]
fn a_user_value_colliding_with_a_prelude_value_is_ambiguous() {
    let e = err("map :: Double -> Double;\nmap x = x;\nmain = do { write (Just (show (map 1.0))) stdout; return () };");
    assert!(
        e.contains("Ambiguous"),
        "expected `Ambiguous occurrence` at the value's use, got: {e:?}"
    );
}

#[test]
fn an_explicit_import_list_does_not_resolve_a_collision() {
    // Measured: `import Helper (helperName)` plus a local `helperName` is still
    // Ambiguous in GHC. rill has no import syntax, so this pins the rule that
    // only `hiding` would (follow-up).
    assert!(
        err("data Maybe a = Nope | Yep a;\nf :: Maybe Int -> Int;\nf _ = 1;\nmain = 1.0;")
            .contains("Ambiguous"),
        "an import LIST must not fix a collision"
    );
}

#[test]
fn a_colliding_newtype_does_not_merge_with_the_old_data_shape() {
    let e = err("newtype ST s a = ST (STState -> Pair STState a);\nmain = 1.0;");
    assert!(
        e.contains("Ambiguous"),
        "a cross-kind collision must be ambiguous, not merged. Got: {e:?}"
    );
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: the four tests FAIL — `a_user_type_colliding…` compiles or reports "unknown type", and the `ST` one fails inside the Prelude's `Monad (ST s)`.

- [ ] **Step 3: Add the queries and the reports**

`type_is_ambiguous(name)` = the type-space bindings for `name` come from more than one `module`. `resolve_type` returns `None` in that case. Report `CompileError::Type` with `` format!("Ambiguous occurrence `{name}`") `` from (a) `validate_type_names_in`, (b) `infer_ref_inner`'s final fallback, (c) the value-name fallback in `lower.rs` (`unknown `{name}` in value lowering`), so BOTH stages agree. Every reader migrated in Task 1 gains the guard by calling `resolve_type` instead of `data_type`.

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: 14 passed.

- [ ] **Step 5: Run the gate and diff**

Expected: only the six value-shadowing tests from Review Focus 4, corrected in Task 5.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/types/ty.rs rill-lang/src/types/infer.rs rill-lang/src/lower.rs rill-lang/tests/module_names.rs
git commit -m 'feat(rill-lang): report a cross-module name collision as ambiguous at its use'
```

---

### Task 5: Correct the tests that pin rill's old silent-shadowing contract

**Files:**
- Modify: whichever files the Task 4 diff names — expected `rill-lang/tests/prelude_shadowing.rs`, `ratio.rs`, `collections_map_set.rs`
- Test: same files

**Interfaces:** consumes Task 4; produces no API.

- [ ] **Step 1: List the failing names from the Task 4 diff and read each assertion.**

- [ ] **Step 2: Correct each to GHC's rule.** A test asserting "a user `gcd` wins over `Prelude.gcd`" becomes "such a program is REJECTED with `Ambiguous occurrence`". A test whose purpose is unrelated but which incidentally uses a Prelude name is respelled to avoid the collision, keeping its original assertion.

- [ ] **Step 3: Run them**

Run: `cargo test -p rill-lang --features dsp --test prelude_shadowing --test ratio --test collections_map_set`
Expected: all pass.

- [ ] **Step 4: Run the gate and diff**

Expected: **empty** against `/tmp/opencode/base_names.txt`.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/tests/
git commit -m 'test(rill-lang): correct the shadowing pins to the ambiguity rule GHC measures'
```

---

### Task 6: Close OD-107 and pin that lowering shares the resolution

**Files:**
- Modify: `docs/superpowers/DOCS-GAPS.md` (OD-107 status cell)
- Test: `rill-lang/tests/module_names.rs`

**Interfaces:** consumes everything; produces no API.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn lowering_and_inference_agree_on_an_ambiguous_name() {
    // Measured before this work: inference rejected a colliding name while
    // lowering found it through the old `data_types` table, so the two stages
    // disagreed. One table must make both report the same thing.
    let e = err("data Maybe a = Nope | Yep a;\nmain = do { write (Just \"x\") stdout; return () };");
    assert!(
        e.is_empty(),
        "an unused declaration is legal in both stages; got: {e:?}"
    );
    let e2 = err("data Maybe a = Nope | Yep a;\nf :: Maybe Int -> Int;\nf _ = 1;\nmain = 1.0;");
    assert!(e2.contains("Ambiguous"), "the USE must be reported, got: {e2:?}");
}
```

- [ ] **Step 2: Run it.** If it fails, a lowering-side lookup still bypasses `resolve_type`; grep `self.env.` in `lower.rs` for a remaining direct table access and route it through the query.

- [ ] **Step 3: Run the gate.** Expected: zero new failures.

- [ ] **Step 4: Update the register.** OD-107's status cell starts with `closed —`, names the one-table model, the three measured rules, the deleted `merge_prelude_decls`, the gate numbers, and the test file.

- [ ] **Step 5: Commit**

```bash
git add docs/superpowers/DOCS-GAPS.md rill-lang/tests/module_names.rs rill-lang/src/lower.rs
git commit -m 'docs(rill-lang): close OD-107 with the measured module name rules'
```

---

## Follow-up, out of scope

- **`import` / `hiding` syntax.** Rule 3 is measured but unspellable in rill. When it lands, `hiding (n)` removes that module's binding from `bindings[n]`, and the collision disappears — the data model already supports it.
- **Qualified names** (`Prelude.Maybe`): GHC keeps the shadowed name reachable through qualification; rill has no such syntax.
