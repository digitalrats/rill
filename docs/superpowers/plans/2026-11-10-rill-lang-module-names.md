# Module-scoped names and shadowing — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give rill module-scoped name resolution: a name declared twice in one module is an error, and a name that an imported module already declares is ambiguous rather than silently shadowed.

**Architecture:** A module is a list of declarations registered into `TypeEnv`. Today every registry is a flat `insert`, so the LAST declaration silently wins and a stale entry from an earlier declaration stays in the tables that the new form does not write. The fix adds one per-module name table (`ModuleNames`) built by each registration call, used for two independent decisions: (1) two declarations of one name in the SAME call are a `Multiple declarations` error; (2) a name already present from an earlier module is recorded as ambiguous and reported when the program's type/value is USED, matching GHC's "ambiguity is discovered at the use site" rule.

**Tech Stack:** Rust, `rill-lang` crate. No new dependencies.

**Spec:** `docs/superpowers/DOCS-GAPS.md` row OD-107, plus the GHC 9.10.3 measurements recorded in it and repeated under each task.

## Global Constraints

- **The criterion is GHC 9.10.3** (`/home/mikek/.ghcup/bin/ghc`). Every rule below was measured; no rule may be invented from intuition.
- **Gate:** `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`. Compare the **set** of failing test names, never the count. Baseline at plan time is **1523 passed / 31 failed**; the 31 are pre-existing and must not change.
- **A test encoding divergence from GHC is fixed to GHC's wording/behaviour**, not implemented.
- Commit messages: one line, single-quoted, English.
- No leftover `rill-lang/tests/zz_*.rs`; back up to `/tmp/opencode` before destructive actions.
- `rill-core` is not touched.
- Every deviation from the baseline must be zero. A new failure is a bug in the task, not an accepted cost.

## The three measured rules

| # | Rule | GHC 9.10.3 measurement |
|---|---|---|
| 1 | Two declarations of one name **within a module** | `Multiple declarations of 'P'` — for `data`→`data`, `data`→`newtype`, `type`→`type`, `type`→`data`, `data`→`type`, and for a constructor name shared by two types (`Multiple declarations of 'Mk'`) |
| 2 | A user name colliding with an **imported** module's name | `Ambiguous occurrence 'Maybe'` / `'map'` — reported at the USE site, not the declaration. A type AND a value are both affected. |
| 3 | An explicit **hiding** import | Makes the collision legal: `import Prelude hiding (Maybe(..))` then `data Maybe a = …` compiles, and `Prelude.Maybe` stays reachable as a qualified name |

rill has no user `import` syntax (measured: no `KwImport` token, no `Decl::Import`). So rule 2 reduces to "a user declaration whose name an implicit module already declares is ambiguous", and rule 3 has no surface syntax yet — it is out of scope, recorded as a follow-up.

## Review Focus

1. **A name that is legal in BOTH spaces.** A `data P = P` declares a TYPE `P` and a CONSTRUCTOR `P`. Rule 1 must fire for two type-level `P`s and two constructor-level `P`s, but a type `P` and a term binding `P` are different spaces — Haskell 2010 §1.4 puts types and constructors in separate namespaces from values.
2. **A stale table entry after a redeclaration.** `newtype ST s a = …` does not remove the earlier `data ST` entry from `data_types` (measured: after registration `newtypes[ST]` is present AND `data_types[ST]` still holds the OLD field list). Whatever the ambiguity rule does, the ambiguous name must not also answer queries from the stale table.
3. **Names registered by the Prelude twice.** A module list is registered in `IMPLICIT_MODULES` order and each module's declarations must not collide with an EARLIER module's — `primitives` and `prelude` are separate modules, so a shared name there is rule 2, not rule 1.
4. **Value shadowing is rill's existing contract.** Six test files pin that a user definition WINS over a Prelude definition (`prelude_shadowing.rs`, `ratio.rs`, `collections_map_set.rs`, and others). Rule 2 changes that contract for values as well as types, so those tests are corrected to GHC's rule, not preserved.
5. **An empty or export-filtered module.** `register_prelude_with` filters a module by its export list before registering, so the duplicate check must run on the FILTERED list — otherwise a module declaring a private helper that another module also declares would be reported.

---

## File structure

| File | Responsibility |
|---|---|
| `rill-lang/src/types/ty.rs` | `ModuleNames` table, duplicate detection inside one module, ambiguity detection across modules, accessor queries |
| `rill-lang/src/types/infer.rs` | Report the ambiguity at the use site for types and values |
| `rill-lang/src/types/tcx.rs` | Pass the module boundary through `compile_module` |
| `rill-lang/src/lower.rs` | Report the ambiguity at the use site for values (lowering has its own name resolution) |
| `rill-lang/tests/module_names.rs` | New pins for all three rules |

---

### Task 1: Duplicate declaration inside one module is an error

**Files:**
- Modify: `rill-lang/src/types/ty.rs` — `TypeEnv::register_decls` (currently line ~3417) and `TypeEnv::register_data_decls` (~3591)
- Test: `rill-lang/tests/module_names.rs` (create)

**Interfaces:**
- Consumes: nothing from earlier tasks.
- Produces: `TypeEnv::register_decls(&mut self, decls: &[Decl])` keeps its signature; it now returns early with an error through the calling inference path. A new private helper `fn check_duplicate_names(decls: &[Decl], span_of: impl Fn(&Decl) -> Span) -> Result<(), CompileError>` is introduced in `ty.rs`.

- [ ] **Step 1: Write the failing test**

Create `rill-lang/tests/module_names.rs` with the six duplicate forms GHC rejects, plus two controls:

```rust
//! Module-scoped names: a duplicate declaration inside ONE module is an error
//! (Haskell 2010 §4.1.2), while a name from an IMPORTED module is only
//! ambiguous at its use (§5.5.2).
//!
//! Every rule and every expected message was measured on GHC 9.10.3.

/// The rejection message, or an empty string when the program compiled.
fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

fn assert_duplicate(src: &str, what: &str) {
    let e = err(src);
    assert!(
        e.contains("Multiple declarations") || e.contains("multiple declarations"),
        "{what}: expected a duplicate-declaration error, got: {e:?}"
    );
}

#[test]
fn two_data_declarations_of_one_name_collide() {
    // GHC: Multiple declarations of 'P'
    assert_duplicate(
        "data P = { x: Double };\ndata P = { y: Double };\nmain = 1.0;",
        "data then data",
    );
}

#[test]
fn a_data_then_a_newtype_of_one_name_collide() {
    // GHC: Multiple declarations of 'P'
    assert_duplicate(
        "data P = P Double;\nnewtype P = P Double;\nmain = 1.0;",
        "data then newtype",
    );
}

#[test]
fn two_type_synonyms_of_one_name_collide() {
    // GHC: Multiple declarations of 'P'
    assert_duplicate(
        "type P = Double;\ntype P = Int;\nmain = 1.0;",
        "type then type",
    );
}

#[test]
fn a_type_synonym_and_a_data_declaration_collide() {
    // GHC: Multiple declarations of 'P' (both directions)
    assert_duplicate(
        "type P = Double;\ndata P = P Double;\nmain = 1.0;",
        "type then data",
    );
    assert_duplicate(
        "data P = P Double;\ntype P = Double;\nmain = 1.0;",
        "data then type",
    );
}

#[test]
fn one_constructor_name_in_two_types_collides() {
    // GHC: Multiple declarations of 'Mk'
    assert_duplicate(
        "data A = Mk Double;\ndata B = Mk Double;\nmain = 1.0;",
        "constructor in two types",
    );
}

#[test]
fn distinct_names_are_unaffected() {
    assert!(
        err("data A = { x: Double };\ndata B = { y: Double };\nmain = 1.0;").is_empty(),
        "two differently-named records must still compile"
    );
}

#[test]
fn a_type_and_a_value_may_share_a_name() {
    // Haskell 2010 §1.4: types and values are separate namespaces.
    assert!(
        err("data P = { x: Double };\nP = 1.0;\nmain = 1.0;").is_empty(),
        "a type `P` and a value `P` are different spaces"
    );
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: the five `assert_duplicate` tests FAIL with "expected a duplicate-declaration error, got: \"\"" (the programs compile). The two controls PASS.

- [ ] **Step 3: Implement `check_duplicate_names` and call it from both registration entry points**

In `rill-lang/src/types/ty.rs`, add a private helper next to `register_decls`:

```rust
/// Reject a name declared more than once in ONE module.
///
/// Haskell 2010 §4.1.2 gives a module one namespace per space: GHC 9.10.3
/// answers `Multiple declarations of 'P'` for a repeated `data`/`newtype`/`type`
/// head, and the same for one constructor name in two types. Types and
/// constructors are one space here (a constructor belongs to its type), VALUES
/// are the other — §1.4 keeps them apart, so `data P = P` plus a binding `P` is
/// legal and must not be reported.
fn check_duplicate_names(decls: &[Decl]) -> Result<(), CompileError> { … }
```

It walks `decls` once, collecting type-level names (`Decl::Data`, `Decl::Abstract`, `Decl::Sum`, `Decl::Newtype`, `Decl::TypeAlias`, `Decl::Typeclass` → the declared name; `Decl::Data`/`Decl::Sum` → also every constructor name) and value-level names (`Decl::Eval` → its name) into a `HashMap<&str, Span>`, returning `CompileError::Type` with message `format!("Multiple declarations of `{name}`")` on the second occurrence. Do NOT include `Decl::Instance`/`Decl::Foreign`/`Decl::Eval` signatures in the type space.

Call it at the top of `register_decls` (which receives the USER module's declarations in `infer.rs` and the module's declarations in `tcx.rs`) and at the top of `register_data_decls`. Both currently return `()`; change `register_decls` to return `Result<(), CompileError>` and update its three callers (`infer.rs:3737`, `infer.rs:12072`, `tcx.rs:99`, `ty.rs:2502`) — the prelude call site uses `.expect(...)` on an already-panicking path. Leave `register_data_decls` returning `()` and give it the check as an `expect`, because its callers run after `register_decls` has already validated the same list.

- [ ] **Step 4: Run the test to verify it passes**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: 7 passed.

- [ ] **Step 5: Run the full gate and diff the failing set**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast 2>&1 | grep -E '^test .+ \.\.\. FAILED' | sed 's/^test //; s/ \.\.\. FAILED//' | sort > /tmp/opencode/after_t1.txt`
Then: `comm -13 /tmp/opencode/base_names.txt /tmp/opencode/after_t1.txt`
Expected: **empty**. Any name here is a regression to fix before committing.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/types/ty.rs rill-lang/src/types/infer.rs rill-lang/src/types/tcx.rs rill-lang/tests/module_names.rs
git commit -m 'fix(rill-lang): reject a name declared twice in one module'
```

---

### Task 2: A name from an imported module is ambiguous at its use site

**Files:**
- Modify: `rill-lang/src/types/ty.rs` — `ModuleNames` table, `TypeEnv` field, accessor
- Modify: `rill-lang/src/types/infer.rs` — report at the use site
- Test: `rill-lang/tests/module_names.rs`

**Interfaces:**
- Consumes: `check_duplicate_names` from Task 1.
- Produces: `TypeEnv::ambiguous_types: HashSet<String>` plus `TypeEnv::type_is_ambiguous(&self, name: &str) -> bool` for the TYPE space. The VALUE space is a different structure — values live in `infer::Ctx::decls: HashMap<String, Scheme>`, NOT in `TypeEnv` (measured: `TypeEnv` has no value-name table at all), so the value ambiguity is carried on `Ctx` as `ambiguous_values: HashSet<String>` with the same accessor pair.

- [ ] **Step 1: Write the failing test**

Append to `rill-lang/tests/module_names.rs`:

```rust
#[test]
fn a_user_type_colliding_with_a_prelude_type_is_ambiguous() {
    // GHC 9.10.3: Ambiguous occurrence 'Maybe' — the use site is an error.
    let e = err("data Maybe a = Nope | Yep a;\nf :: Maybe Int -> Int;\nf _ = 1;\nmain = 1.0;");
    assert!(
        e.contains("Ambiguous") || e.contains("ambiguous"),
        "expected an ambiguity error at the type's use, got: {e:?}"
    );
}

#[test]
fn a_user_value_colliding_with_a_prelude_value_is_ambiguous() {
    // GHC 9.10.3: Ambiguous occurrence 'map'.
    let e = err("map :: Double -> Double;\nmap x = x;\nmain = do { write (Just (show (map 1.0))) stdout; return () };");
    assert!(
        e.contains("Ambiguous") || e.contains("ambiguous"),
        "expected an ambiguity error at the value's use, got: {e:?}"
    );
}

#[test]
fn a_declaration_that_collides_is_not_itself_an_error() {
    // GHC accepts the DECLARATION and reports the USE.
    let e = err("data Maybe a = Nope | Yep a;\nmain = 1.0;");
    assert!(
        e.is_empty(),
        "declaring a colliding name is legal; only its use is ambiguous. Got: {e:?}"
    );
}
```

- [ ] **Step 2: Run the test to verify it fails**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: the two ambiguity tests FAIL (the programs compile today); `a_declaration_that_collides_is_not_itself_an_error` PASSES.

- [ ] **Step 3: Record ambiguity during registration**

For the TYPE space, add `pub ambiguous_types: HashSet<String>` to `TypeEnv` (initialise to `HashSet::new()`), and in `register_decls` mark a declared type-level name ambiguous when it is ALREADY present in `data_types`/`newtypes`/`type_aliases`/`typeclasses` from an EARLIER call. `check_duplicate_names(decls)` from Task 1 already builds the per-call set; reuse it as the "declared here" set so an earlier module's entry is the only thing that triggers ambiguity.

For the VALUE space, `Ctx` already receives its value names from `decls`; add `ambiguous_values: HashSet<String>` there and populate it where the user's schemes are installed, comparing against the names the Prelude merge contributed.

- [ ] **Step 4: Report the ambiguity at the use site**

In `rill-lang/src/types/infer.rs`, at the two places a name is resolved — `infer_ref_inner`'s final fallback (the `unknown identifier` error, ~line 7738) and the type-name resolver — report `Ambiguous occurrence \`{name}\`` when `type_is_ambiguous`/`ambiguous_values` holds. For the type side, put the guard in `validate_type_names_in` so the error names the ambiguity instead of "unknown type".

- [ ] **Step 5: Run the test to verify it passes**

Run: `cargo test -p rill-lang --features dsp --test module_names`
Expected: 10 passed.

- [ ] **Step 6: Run the full gate and diff the failing set**

Run the gate, then `comm -13 /tmp/opencode/base_names.txt /tmp/opencode/after_t2.txt`
Expected: only the six shadowing tests named in Review Focus 4, which Task 3 corrects. If any OTHER name appears, it is a regression.

- [ ] **Step 7: Commit**

```bash
git add rill-lang/src/types/ty.rs rill-lang/src/types/infer.rs rill-lang/tests/module_names.rs
git commit -m 'feat(rill-lang): report a name ambiguous when an imported module already declares it'
```

---

### Task 3: Correct the tests that pin rill's old silent-shadowing contract

**Files:**
- Modify: `rill-lang/tests/prelude_shadowing.rs`, `rill-lang/tests/ratio.rs`, `rill-lang/tests/collections_map_set.rs`, and any other file the Task 2 gate diff names
- Test: same files

**Interfaces:**
- Consumes: the ambiguity reporting from Task 2.
- Produces: no new API.

- [ ] **Step 1: List the tests the gate now fails**

Run the Task 2 Step 6 diff and write the exact names down. For each, read what it asserts.

- [ ] **Step 2: Correct each one to GHC's rule**

A test that asserts "a user `gcd` wins over `Prelude.gcd`" becomes: such a program is REJECTED with `Ambiguous occurrence`. A test whose PURPOSE is unrelated (it used a Prelude name incidentally) is changed to avoid the collision, keeping its original assertion — the guarantee it pins is still valid, only the spelling changes.

- [ ] **Step 3: Run the corrected tests**

Run: `cargo test -p rill-lang --features dsp --test prelude_shadowing --test ratio --test collections_map_set`
Expected: all pass.

- [ ] **Step 4: Run the full gate and diff the failing set**

Expected: **empty** against `/tmp/opencode/base_names.txt`.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/tests/
git commit -m 'test(rill-lang): correct the shadowing pins to the ambiguity rule GHC measures'
```

---

### Task 4: Close OD-107 and pin the whole rule set

**Files:**
- Modify: `docs/superpowers/DOCS-GAPS.md` — the OD-107 row's status cell
- Test: `rill-lang/tests/module_names.rs`

**Interfaces:**
- Consumes: everything above.
- Produces: no API.

- [ ] **Step 1: Add the stale-registry pin**

Append to `rill-lang/tests/module_names.rs`:

```rust
#[test]
fn a_colliding_newtype_does_not_leave_the_old_data_shape_reachable() {
    // Measured before this work: `newtype ST s a = …` left the Prelude's
    // `data ST` entry in `data_types`, so the name answered from a shape its
    // declaration no longer had. The ambiguity must be reported, not resolved
    // through the stale table.
    let e = err("newtype ST s a = ST (STState -> Pair STState a);\nmain = 1.0;");
    assert!(
        e.contains("Ambiguous") || e.contains("ambiguous"),
        "a colliding newtype must be ambiguous, not silently merged with the stale data shape. Got: {e:?}"
    );
}
```

- [ ] **Step 2: Run it to verify it fails, then make it pass**

Run: `cargo test -p rill-lang --features dsp --test module_names`
If it fails, the ambiguity record must also be set when the SAME name arrives in a DIFFERENT form (data → newtype, newtype → data), not only when both declarations are of one kind. Fix registration so the cross-form case records ambiguity before the new form writes its table.

- [ ] **Step 3: Run the full gate**

Expected: zero new failures.

- [ ] **Step 4: Update the register**

Change OD-107's status cell to start with `closed —` and add the three measured rules, the gate numbers, and the test file name.

- [ ] **Step 5: Commit**

```bash
git add docs/superpowers/DOCS-GAPS.md rill-lang/tests/module_names.rs rill-lang/src/types/ty.rs
git commit -m 'docs(rill-lang): close OD-107 with the measured module name rules'
```

---

## Follow-up, out of scope

- **`import`/`hiding` syntax.** Rule 3 has no surface form in rill (`hiding` is measured on GHC but unspellable here). When user modules land, `import M hiding (n)` must remove the name from the ambiguity set.
- **Qualified names** (`Prelude.Maybe`) — GHC keeps the shadowed name reachable; rill has no qualified-name syntax.
