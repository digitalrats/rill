# Module-owned symbol tables Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make each module own its symbol tables, so no module can erase another's declarations, and resolve names by Haskell 2010 §5.5.2.

**Architecture:** A new `ModuleSymbols` value holds one module's declarations and instance entries; `TypeEnv` maps `ModuleId → ModuleSymbols`. The mutable `current_module` pointer is deleted, so a module is always an explicit parameter. Resolution is the Report's rule: own module first, then imports, deduplicated by entity, with ambiguity reported at the use. Compiler-seeded names live in a separate, disjoint `capabilities` tier.

**Tech Stack:** Rust, crate `rill-lang`. Integration tests under `rill-lang/tests/`, unit tests in `#[cfg(test)]` modules.

**Spec:** `docs/superpowers/specs/2026-11-12-rill-lang-module-owned-tables-design.md`

## Global Constraints

- Criterion of behaviour is GHC 9.10.3 at `/home/mikek/.ghcup/bin/ghc`. Measure every language claim before writing it.
- **Identity is `(ModuleId, name)`** (§5.5.2). Never compare declaration TEXT for identity. `PartialEq` on `Decl` is a test convenience; no resolution decision may consult it.
- **Ambiguity is reported at the USE**, never at the declaration.
- **Two routes to one entity are one entity.**
- **A capability is not an entity**: a module declaring that name answers first, with no ambiguity.
- `MagicHash` must NOT be added. `IO`/`ST`/`STM` stay `newtype`s. Every function is unary; only constructors are n-ary. No `Entry` parameter anywhere.
- No global variables — this is an embeddable language. **`current_module` is a global-in-disguise and is being deleted.**
- `Symbol` stays `u32` + `Copy`; `Symbol`/its table belong to the compilation.
- No `String` in `DeclIr.ty`.
- English in code, comments, docs. Commit messages: one line, single quotes, English.
- Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`. Judge by `cargo exit=N`, NEVER by counting error lines.
- Baseline for regressions is `58c5291` (30 failures). Current clean state is `8e9ff1f` (1606 passed / 39 failed).
- No `rill-lang/tests/zz_*.rs` leftovers. `rill-core` untouched.

## Review Focus

The input classes most likely to bite a user, each pinned by a test in its task:

1. **A user `data` naming a compiler-seeded shape** (`data Pair`, `data Maybe`) — shadows; the compiler's own bodies keep reading the compiler's shape. Task 5.
2. **A user `data` naming a Prelude DECLARATION** (`data Ratio`) — stays `Ambiguous` at the use. Task 5.
3. **One entity behind two import routes** — resolves to that entity. Task 4.
4. **A constructor referenced in value position** (`main = False`) — must work; requires the ctor's own binding to carry only itself. Task 2.
5. **A boolean match missing a constructor** — must be rejected as non-exhaustive, which requires `Bool` to be a `Sum`. Task 2.

---

## File Structure

| file | responsibility | change |
|---|---|---|
| `rill-lang/src/types/ty.rs` | `ModuleSymbols`, `TypeEnv.symbols`, `resolve`, accessors, seeding | major |
| `rill-lang/src/types/infer.rs` | `Ctx.reading_from`, resolution call sites | moderate |
| `rill-lang/src/lower.rs` | `Lowerer.reading_from` per declaration | moderate |
| `rill-lang/src/types/tcx.rs` | `ModuleOut.id` | small |
| `rill-lang/src/ast.rs` | `Decl::module()` (already done) | none |
| `rill-lang/src/dicts.rs`, `types/ffi.rs` | resolution call sites | small |

Strategy is **expand → migrate → contract**: add the new structure and write it in parallel, switch readers over, then delete the old fields. Every task ends green, so a failure is attributable to one commit.

---

### Task 1: `NameKind` carries its arity

**Files:**
- Modify: `rill-lang/src/types/ty.rs`
- Test: `rill-lang/src/types/ty.rs` (`#[cfg(test)] mod arity_tests`)

**Interfaces:**
- Produces: `NameKind::Record { data: DataInfo, arity: usize }`, `NameKind::Sum { data: DataInfo, arity: usize }`, `NameKind::Abstract { arity: usize }`.
- Produces: `TypeEnv::arity_of(&self, name: &str) -> Option<usize>` (this task only; Task 4 adds the module parameter).

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn a_declared_shape_carries_its_arity_on_the_kind() {
    let mut env = TypeEnv::with_builtins();
    let m = env.begin_named_module("Test");
    env.bind("Box", NameKind::Record { data: DataInfo::Data(vec![]), arity: 1 })
        .expect("bind");
    assert_eq!(env.arity_of("Box"), Some(1));
}

#[test]
fn an_opaque_declaration_carries_its_arity() {
    let mut env = TypeEnv::with_builtins();
    env.begin_named_module("Test");
    env.bind("Cell", NameKind::Abstract { arity: 2 }).expect("bind");
    assert_eq!(env.arity_of("Cell"), Some(2));
}
```

- [ ] **Step 2: Run to verify failure**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib arity_tests`
Expected: FAIL — `no variant named Record { … }` / `no method named arity_of`.

- [ ] **Step 3: Add the payloads and the transitional accessor**

Give `Record`, `Sum`, `Abstract` an `arity: usize` field. `arity_of` answers from the binding when present, else from the measured cascade still in `type_ctor_arity` (`ctor_kinds` → `data_arities` → `newtypes` → 0) so nothing regresses before Task 6 removes that cascade. Every `NameKind::Record(d)`/`Sum(d)` match becomes `Record { data: d, .. }`/`Sum { data: d, .. }`; every constructor site passes `arity: tyvars.len()`.

- [ ] **Step 4: Run to verify pass, then the full gate**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib arity_tests` — PASS.
Run the full gate; compare the failing SET with `/tmp/exec_base_names.txt`. Expected: no new names.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/types/ty.rs
git commit -m 'refactor(rill-lang): a declaration carries its arity on the name kind'
```

---

### Task 2: Fix the two seeding defects

Measured in the failed attempt; independent of module ownership.

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`import_module`)
- Test: `rill-lang/src/types/ty.rs`, plus `rill-lang/tests/bool_data_type.rs`

**Interfaces:**
- Consumes: `NameKind` arity payloads from Task 1.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn a_two_constructor_declaration_is_a_sum_not_a_record() {
    let env = TypeEnv::with_builtins();
    let bool_mod = env
        .modules
        .iter()
        .find(|(_, m)| m.name == "prelude")
        .map(|(id, _)| *id)
        .expect("the prelude module exists");
    let kind = env
        .bindings
        .get("Bool")
        .and_then(|bs| bs.iter().find(|b| b.module == bool_mod))
        .map(|b| &b.kind)
        .expect("Bool is declared");
    assert!(
        matches!(kind, NameKind::Sum { .. }),
        "`data Bool = False | True` has two constructors, so it is a Sum; got {kind:?}"
    );
}

#[test]
fn a_constructor_binding_carries_only_itself() {
    let env = TypeEnv::with_builtins();
    let false_binding = env
        .bindings
        .get("False")
        .and_then(|bs| bs.first())
        .expect("False is bound");
    let data = match &false_binding.kind {
        NameKind::Sum { data, .. } | NameKind::Record { data, .. } => data,
        other => panic!("expected a shape, got {other:?}"),
    };
    assert_eq!(
        data.constructors().len(),
        1,
        "a constructor's own binding must not carry its siblings"
    );
}
```

- [ ] **Step 2: Run to verify failure**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib a_two_constructor_declaration_is_a_sum`
Expected: FAIL — got `Record`.
Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib a_constructor_binding_carries_only_itself`
Expected: FAIL — `2` constructors, not `1`.

- [ ] **Step 3: Fix both**

In `import_module`, choose the kind by the same rule `register_data_decls` uses: `ctors.len() == 1 && ctors[0].is_record` → `Record`, else `Sum`. For each constructor binding, build `DataInfo::Data(vec![built[i].clone()])` — that constructor alone — in BOTH `import_module` and `register_data_decls`.

- [ ] **Step 4: Run to verify pass**

Run the two new tests — PASS.
Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test bool_data_type`
Expected: all PASS (this is Review Focus 5).
Run the full gate; no new failing names.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/types/ty.rs
git commit -m 'fix(rill-lang): a multi-constructor declaration is a sum, and a constructor binds alone'
```

---

### Task 3: Introduce `ModuleSymbols` and write it in parallel

**Files:**
- Modify: `rill-lang/src/types/ty.rs`
- Test: `rill-lang/src/types/ty.rs` (`#[cfg(test)] mod module_symbols_tests`)

**Interfaces:**
- Produces: `pub struct ModuleSymbols { pub declared: HashMap<String, NameBinding>, pub instances: HashMap<String, HashMap<String, InstanceInfo>> }`
- Produces: `TypeEnv::symbols: HashMap<ModuleId, ModuleSymbols>`
- Produces: `TypeEnv::declared_in(&self, module: ModuleId, name: &str) -> Option<&NameBinding>`

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn each_module_keeps_its_own_declarations() {
    let mut env = TypeEnv::with_builtins();
    let a = env.begin_named_module("A");
    env.bind("X", NameKind::Abstract { arity: 0 }).expect("A.X");
    let b = env.begin_named_module("B");
    env.bind("X", NameKind::Abstract { arity: 1 }).expect("B.X");
    assert!(env.declared_in(a, "X").is_some());
    assert!(env.declared_in(b, "X").is_some());
    assert_eq!(
        env.declared_in(a, "X").map(|x| x.module),
        Some(a),
        "A's own entry must be A's, not the last writer's"
    );
}
```

- [ ] **Step 2: Run to verify failure**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib each_module_keeps_its_own_declarations`
Expected: FAIL — `no method declared_in` / `no field symbols`.

- [ ] **Step 3: Add the structure, dual-write**

Add `ModuleSymbols` and `TypeEnv::symbols`. In `bind`, ALSO insert into `symbols[current_module].declared`. Instance registration likewise writes `symbols[current_module].instances`. `bindings`, `data_types` and the rest stay and remain the readers — this task only starts the second copy, so nothing can break.

- [ ] **Step 4: Run to verify pass**

Run the new test — PASS. Run the full gate; no new failing names.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/types/ty.rs
git commit -m 'feat(rill-lang): a module keeps its own declaration table'
```

---

### Task 4: `resolve` by §5.5.2, reading `ModuleSymbols`

**Files:**
- Modify: `rill-lang/src/types/ty.rs`
- Test: `rill-lang/src/types/ty.rs` (`#[cfg(test)] mod resolution_tests`)

**Interfaces:**
- Consumes: `ModuleSymbols`, `declared_in` (Task 3); `Capability`/`Resolution` (already present).
- Produces: `TypeEnv::resolve(&self, name: &str, from: ModuleId) -> Resolution<'_>`; `data_of`, `newtype_of`, `class_of`, `arity_of` all taking `from`; `add_import`.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn one_entity_behind_two_routes_is_one_answer() {
    let mut env = TypeEnv::with_builtins();
    let d = env.begin_named_module("D");
    env.bind("d", NameKind::Abstract { arity: 0 }).expect("D.d");
    let m = env.begin_named_module("M");
    env.add_import(d);
    assert!(
        matches!(env.resolve("d", m), Resolution::Declared(_)),
        "Haskell 2010 §5.5.2: the same entity by two routes is ONE entity"
    );
}

#[test]
fn two_distinct_entities_are_ambiguous() {
    let mut env = TypeEnv::with_builtins();
    let b = env.begin_named_module("B");
    env.bind("x", NameKind::Abstract { arity: 0 }).expect("B.x");
    let c = env.begin_named_module("C");
    env.bind("x", NameKind::Abstract { arity: 0 }).expect("C.x");
    let a = env.begin_named_module("A");
    env.add_import(b);
    env.add_import(c);
    assert!(matches!(env.resolve("x", a), Resolution::Ambiguous(_)));
}

#[test]
fn a_module_shadowing_a_capability_is_not_ambiguous() {
    let mut env = TypeEnv::with_builtins();
    let m = env.begin_named_module("M");
    env.bind("Pair", NameKind::Record { data: DataInfo::Data(vec![]), arity: 2 })
        .expect("M.Pair");
    assert!(matches!(env.resolve("Pair", m), Resolution::Declared(_)));
}

#[test]
fn two_declarations_of_one_name_in_one_module_is_an_error() {
    let mut env = TypeEnv::with_builtins();
    env.begin_named_module("T");
    env.bind("Y", NameKind::Abstract { arity: 0 }).expect("first");
    assert!(env.bind("Y", NameKind::Abstract { arity: 0 }).is_err(), "§4.4.1");
}
```

- [ ] **Step 2: Run to verify failure**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib resolution_tests`
Expected: FAIL — `no method resolve` (or an arity mismatch on the existing one).

- [ ] **Step 3: Implement `resolve` exactly as the spec's pseudocode**

`routes = [from] ++ imports(from)`; collect `declared_in(m, name)` for each; deduplicate by module; `1 → Declared`, `>1 → Ambiguous`, `0 → capabilities or Unknown`. Add `add_import(module)` writing into `ModuleInfo::imports` for `current_module`.

- [ ] **Step 4: Run to verify pass**

Run the four tests — PASS. Full gate; no new failing names.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/types/ty.rs
git commit -m 'feat(rill-lang): resolve a name by module ownership per Haskell 2010'
```

---

### Task 5: Split the capability tier and make it disjoint

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (seeding order)
- Test: `rill-lang/src/types/ty.rs` (`#[cfg(test)] mod capability_tests`)

**Interfaces:**
- Consumes: `Capability` (present); `add_import` (Task 4).
- Produces: `TypeEnv::capabilities` holding only names NO module declares; every compiler module imports its predecessors.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn the_capability_tier_is_disjoint_from_declarations() {
    let env = TypeEnv::with_builtins();
    let overlaps: Vec<&String> = env
        .capabilities
        .keys()
        .filter(|k| env.bindings.contains_key(*k))
        .collect();
    assert!(
        overlaps.is_empty(),
        "a capability is a name no module declares; measured overlap was STArray and Tape, got {overlaps:?}"
    );
}

#[test]
fn a_prelude_body_can_name_what_primitives_declares() {
    // `Integer` belongs to `primitives`; `PRELUDE` names it. Without an import
    // route the prelude's own kind check failed with `unknown type name Integer`.
    let env = TypeEnv::with_builtins();
    assert!(env.bindings.contains_key("Integer"));
}
```

- [ ] **Step 2: Run to verify failure**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib the_capability_tier_is_disjoint`
Expected: FAIL — overlap `["STArray", "Tape"]`.

- [ ] **Step 3: Implement**

Build `capabilities` from `ctor_kinds`, the `Opaque` entries of the seeded data, and `builtin_sigs`, SKIPPING any name present in `bindings`. Do it AFTER all implicit imports register, and validate each module's type names AFTER that (order: seed scalars/buffer_ctors → per import: begin module, record imports, register decls → build capabilities → validate every module). Each implicit import records the modules registered before it.

- [ ] **Step 4: Run to verify pass**

Both tests PASS. Full gate; no new failing names.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/types/ty.rs
git commit -m 'fix(rill-lang): the capability tier is disjoint, and compiler modules import their predecessors'
```

---

### Task 6: Delete `current_module` and the four duplicate tables

**Files:**
- Modify: `rill-lang/src/types/ty.rs`, `rill-lang/src/types/infer.rs`, `rill-lang/src/lower.rs`, `rill-lang/src/dicts.rs`, `rill-lang/src/types/ffi.rs`
- Test: `rill-lang/tests/hof.rs`, `rill-lang/tests/module_names.rs`

**Interfaces:**
- Consumes: `resolve` and the `*_of(name, from)` accessors (Task 4).
- Produces: `Ctx::reading_from: ModuleId`; `Lowerer::reading_from: ModuleId`.

- [ ] **Step 1: Write the failing test**

In `rill-lang/src/types/infer.rs`:

```rust
#[test]
fn a_user_data_shadows_a_capability_in_inference() {
    let src = "module Test where\ndata Pair = Pair { x: Double, y: Double };\n\
               main = Pair { x: 1.0, y: 2.0 };";
    let toks = crate::lexer::tokenize(src).unwrap();
    let p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let tp = infer_module(&p, crate::mode::Mode::Complete)
        .expect("a user `data Pair` must not break the Prelude's own bodies");
    assert!(tp.decl_schemes.contains_key("main"));
}
```

- [ ] **Step 2: Run to verify failure**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib a_user_data_shadows_a_capability_in_inference`
Expected: FAIL — `missing field 'first' in 'Pair' constructor` from a prelude span.

- [ ] **Step 3: Migrate and contract**

Convert every remaining read of `data_types`/`newtypes`/`typeclasses`/`data_arities`/`bindings`/`ctor_kinds`/`builtin_sigs` to the accessors, passing an explicit module: `Ctx::reading_from` in `infer.rs`, `Lowerer::reading_from` in `lower.rs`, the owning `ModuleId` in `dicts.rs`, and the module being registered in `ty.rs`. Delete `current_module` and the four duplicate tables. `type_ctor_arity(name)` becomes `arity_of(name, from)`.

- [ ] **Step 4: Run to verify pass**

Run the new test — PASS.
Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test module_names` — all PASS, including the `Ratio` control.
Full gate; no new failing names.

- [ ] **Step 5: Commit**

```bash
git add -A rill-lang/src
git commit -m 'refactor(rill-lang): a module owns its tables, and no module pointer exists'
```

---

### Task 7: Lowering resolves per declaration

**Files:**
- Modify: `rill-lang/src/lower.rs`
- Test: `rill-lang/tests/hof.rs`

- [ ] **Step 1: Write the failing test**

`rill-lang/tests/hof.rs`, `map_combinator_over_fixed_shape`, with the bare source (no header):

```rust
let prog = run(r"data Pair = Pair { x: Double, y: Double };
     pair_map = \f -> \p -> Pair { x: f p.x, y: f p.y };
     double = \x -> x * 2.0;
     main = pair_map double (Pair { x: 1.0, y: 2.0 })");
```

Expected value: `Pair { x: 2.0, y: 4.0 }` (Review Focus 1).

- [ ] **Step 2: Run to verify failure**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test hof map_combinator_over_fixed_shape`
Expected: FAIL — a fault naming the `Pair` constructor.

- [ ] **Step 3: Implement**

`Lowerer` sets `reading_from = decl.module()` whenever it begins a declaration's body and restores it after, so a Prelude body reads the Prelude's tables. Remove the `debug_assert` about a duplicate value-definition name if it can no longer fire; otherwise note in place why it is unreachable.

- [ ] **Step 4: Run to verify pass**

Run the test — PASS. Full gate; no new failing names against `58c5291`.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/lower.rs rill-lang/tests/hof.rs
git commit -m 'fix(rill-lang): lowering resolves a body against its own module'
```

---

### Task 8: Record the structure in the documentation

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (module docs on `TypeEnv`)
- Modify: `docs/superpowers/specs/2026-11-12-rill-lang-module-owned-tables-design.md` (mark shipped)

- [ ] **Step 1: Write the check**

Run: `grep -c 'ModuleSymbols' rill-lang/src/types/ty.rs`
Expected: a count with no doc paragraph explaining ownership — the check is that the doc text is absent.

- [ ] **Step 2: Write the docs**

On `TypeEnv`: a module OWNS `ModuleSymbols`; identity is `(ModuleId, name)` per §5.5.2; ambiguity is reported at the use; `capabilities` are ownerless and shadowable; `PartialEq` on `Decl` is test-only; there is no `current_module` because a module is a parameter.

- [ ] **Step 3: Verify**

Run: `grep -c 'own' rill-lang/src/types/ty.rs` and confirm the new paragraph exists by reading it.

- [ ] **Step 4: Commit**

```bash
git add rill-lang/src/types/ty.rs docs/superpowers/specs/2026-11-12-rill-lang-module-owned-tables-design.md
git commit -m 'docs(rill-lang): a module owns its symbol tables'
```
