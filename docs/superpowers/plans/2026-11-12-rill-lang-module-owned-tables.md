# Module-owned name tables Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Give every type-name declaration a module owner, split the compiler-seeded name tier explicitly, and carry that owner through inference and lowering, so a user declaration can never erase a compiler-seeded one.

**Architecture:** `bindings` (already `name → Vec<NameBinding{module}>`) becomes the ONE declaration table; `data_types`/`newtypes`/`typeclasses`/`data_arities` are removed and their contents move into `NameKind`. Compiler-seeded names move to a separate ownerless `capabilities` table. `Decl` gains `module: ModuleId` for entity identity. Resolution is a sequential search (own module, then imports) returning `Resolution::{Declared, Ambiguous, Capability, Unknown}`, and both `Ctx` (inference) and `Lowerer` use it.

**Tech Stack:** Rust, crate `rill-lang`, Cargo workspace. Tests are integration tests under `rill-lang/tests/` plus `#[cfg(test)]` modules in `rill-lang/src/`.

**Spec:** `docs/superpowers/specs/2026-11-12-rill-lang-module-owned-tables-design.md`

## Global Constraints

- Criterion of behaviour is GHC 9.10.3 at `/home/mikek/.ghcup/bin/ghc`. Every claim about language behaviour must be measured before it is written.
- **Entity identity is `(ModuleId, name)`** — Haskell 2010 §5.5.2. Never compare declaration TEXT to decide identity. `PartialEq` on `Decl` is a test convenience and no resolution decision may consult it.
- **A declaration collision is legal; the ambiguity is reported at the USE** (§5.5.2).
- **Two import routes to ONE entity resolve to that entity**, not to `Ambiguous` (§5.5.2, the Report's `d` example).
- **A capability is not an entity.** A module declaring a name that the compiler seeds SHADOWS it; there is no ambiguity with a capability.
- `MagicHash` must NOT be added. `IO`/`ST`/`STM` stay `newtype`s. Every function is unary; only constructors are n-ary. No `Entry` parameter may be added anywhere.
- Any global variable is forbidden — this is an embeddable language. `Symbol` stays `u32` + `Copy`. `Symbol`/its table belong to the compilation context.
- No `String` in `DeclIr.ty`.
- Code, comments and docs in **English**. Commit messages: one line, single quotes, English.
- Gate command: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`. Judge it by `cargo exit=N`, NEVER by counting error lines.
- Never hardcode `Test` inside `infer` or any shared helper. A module header belongs in the individual test source.
- Do not create `rill-lang/tests/zz_*.rs` leftovers. `rill-core` stays untouched.
- Baseline for regressions is commit `58c5291` (30 failures), NOT `HEAD`: HEAD is a mid-session commit of this same work.

## Review Focus

The five input classes most likely to bite a user of this software, each pinned by a test in the task that owns the code:

1. **A user `data` whose name the compiler seeds** (`data Pair`, `data Maybe`) — must shadow, and the compiler's own bodies must keep reading the compiler's shape. Pinned in Task 4.
2. **A user `data` whose name the PRELUDE declares** (`data Ratio`) — must stay `Ambiguous` at the use, never shadow. Pinned in Task 4.
3. **A name reachable through two routes to one entity** — must resolve to that entity, not to `Ambiguous`. Pinned in Task 4.
4. **A Prelude body inlined at a user call site** — lowering must resolve its names against the PRELUDE's module, not the user's. Pinned in Task 6.
5. **Two declarations of one name inside ONE module** — must stay `Multiple declarations of 'X'`. Pinned in Task 2.

---

## File Structure

| file | responsibility | change |
|---|---|---|
| `rill-lang/src/types/ty.rs` | `TypeEnv`: the tables, `bind`, new accessors, `Resolution` | major |
| `rill-lang/src/types/infer.rs` | `Ctx`: `reading_from`, all resolution call sites | moderate |
| `rill-lang/src/lower.rs` | `Lowerer`: per-declaration resolution | moderate |
| `rill-lang/src/ast.rs` | `Decl` gains `module`; `Decl::module()` accessor | moderate |
| `rill-lang/src/parser.rs` | sets `module` on every `Decl` it builds | mechanical |
| `rill-lang/src/desugar.rs` | preserves `module` when rewriting `Decl`s | mechanical |
| `rill-lang/src/reduce.rs` | preserves `module` | mechanical |
| `rill-lang/src/render.rs` | ignores `module` | mechanical |
| `rill-lang/src/dicts.rs` | resolution call sites | small |
| `rill-lang/src/types/ffi.rs` | one resolution call site | small |

---

### Task 1: `Resolution` and the capability tier

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (add `capabilities`, `Capability`, `Resolution`)
- Test: `rill-lang/src/types/ty.rs` (unit tests in the existing `#[cfg(test)] mod`)

**Interfaces:**
- Produces:
  - `pub enum Capability { Shape { arity: usize, data: DataInfo }, Arity { arity: usize }, Opaque { arity: usize }, Signature { sig: crate::ast::TypeExpr } }`
  - `pub enum Resolution<'a> { Declared(&'a NameBinding), Ambiguous(Vec<&'a NameBinding>), Capability(&'a Capability), Unknown }`
  - `TypeEnv::capabilities: HashMap<String, Capability>`
  - `TypeEnv::capability_sig(&self, name: &str) -> Option<&crate::ast::TypeExpr>`

- [ ] **Step 1: Write the failing test**

In `rill-lang/src/types/ty.rs`'s test module:

```rust
#[test]
fn a_seeded_shape_is_a_capability_not_a_declaration() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    assert!(matches!(env.capabilities.get("Pair"), Some(Capability::Shape { arity: 2, .. })));
    assert_eq!(env.binding_count("Pair"), 0, "a capability is not a declaration");
}

#[test]
fn an_arity_only_seeded_name_has_no_shape() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    assert!(matches!(env.capabilities.get("Set"), Some(Capability::Arity { arity: 1 })));
    assert!(!env.data_types.contains_key("Set"), "Set has no shape to carry");
}

#[test]
fn an_opaque_seeded_handle_keeps_its_arity() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    assert!(matches!(env.capabilities.get("STRef"), Some(Capability::Opaque { arity: 2 })));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib types::ty::tests::a_seeded_shape_is_a_capability`
Expected: FAIL — `no field capabilities on type TypeEnv`.

- [ ] **Step 3: Add `Capability`, `Resolution` and the `capabilities` field**

Add the two enums exactly as given in Interfaces. In `TypeEnv`, add `pub capabilities: HashMap<String, Capability>`. In `with_builtins_mode`, populate it from the existing `ctor_kinds` literal list (keep that list as the source, do not retype it): `List`, `Maybe`, `Set`, `Map`, `Pair`, `Either`, `Array`, `STArray`, `FixedBuffer`, `Tape`. A name that also has a `data_types` entry becomes `Shape { arity, data }`; one without becomes `Arity { arity }`; `STRef`/`World`/`TVar`/`InputStream`/`OutputStream`/`STArray` become `Opaque { arity }`. `builtin_sigs` entries become `Signature { sig }`.

Do NOT yet remove the old tables — this task only ADDS the tier. Both exist at the end of this task.

- [ ] **Step 4: Run tests to verify they pass**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib types::ty::tests::`
Expected: PASS for the three new tests.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/types/ty.rs
git commit -m 'feat(rill-lang): a capability tier separate from module declarations'
```

---

### Task 2: `resolve` and `Resolution` semantics

**Files:**
- Modify: `rill-lang/src/types/ty.rs`
- Test: `rill-lang/src/types/ty.rs`

**Interfaces:**
- Consumes: `Capability`, `Resolution`, `capabilities` from Task 1.
- Produces: `TypeEnv::resolve(&self, name: &str, space: NameSpace, from: ModuleId) -> Resolution<'_>`; `TypeEnv::data_of(&self, name: &str, from: ModuleId) -> Option<&DataInfo>`; `TypeEnv::newtype_of`, `class_of`, `arity_of` with the same `from` parameter.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn two_declarations_of_one_name_in_one_module_is_still_an_error() {
    let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    env.begin_named_module("Test");
    env.bind("X", NameKind::Abstract { arity: 0 }).expect("first is fine");
    let err = env.bind("X", NameKind::Abstract { arity: 0 });
    assert!(err.is_err(), "§4.4.1: one declaration list may declare a name once");
}

#[test]
fn a_capability_is_shadowed_by_a_declaration_not_ambiguous() {
    let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    let m = env.begin_named_module("Test");
    env.bind("Pair", NameKind::Record(DataInfo::Data(vec![]))).expect("bind");
    assert!(matches!(env.resolve("Pair", NameSpace::Type, m), Resolution::Declared(_)));
}

#[test]
fn two_declaration_routes_to_one_entity_resolve_to_that_entity() {
    // §5.5.2: the same entity via two imports is ONE answer.
    let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    let prelude = env.begin_named_module("prelude");
    env.bind("Ratio", NameKind::Abstract { arity: 1 }).expect("bind");
    let _main = env.begin_named_module("Main");
    env.add_import(prelude);
    assert!(matches!(env.resolve("Ratio", NameSpace::Type, _main), Resolution::Declared(_)));
}

#[test]
fn two_distinct_declarations_are_ambiguous() {
    let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    let a = env.begin_named_module("A");
    env.bind("X", NameKind::Abstract { arity: 0 }).expect("bind");
    let b = env.begin_named_module("B");
    env.bind("X", NameKind::Abstract { arity: 0 }).expect("bind");
    let m = env.begin_named_module("Main");
    env.add_import(a);
    env.add_import(b);
    assert!(matches!(env.resolve("X", NameSpace::Type, m), Resolution::Ambiguous(_)));
}

#[test]
fn a_declaration_of_a_capability_name_is_not_ambiguous() {
    let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::Complete);
    let m = env.begin_named_module("Main");
    env.bind("Maybe", NameKind::Abstract { arity: 1 }).expect("bind");
    assert!(matches!(env.resolve("Maybe", NameSpace::Type, m), Resolution::Declared(_)));
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib types::ty::tests::two_declarations_of_one_name`
Expected: FAIL — `no method named resolve` / `add_import`.

- [ ] **Step 3: Implement**

Add `pub imports: Vec<ModuleId>` to a `ModuleInfo` struct and `pub modules: HashMap<ModuleId, ModuleInfo>` to `TypeEnv`; `begin_named_module` inserts a `ModuleInfo { name, imports: vec![] }`. Add:

```rust
pub fn add_import(&mut self, module: ModuleId) {
    let cur = self.current_module;
    if let Some(info) = self.modules.get_mut(&cur) {
        if !info.imports.contains(&module) {
            info.imports.push(module);
        }
    }
}
```

`resolve` follows the spec's rule exactly: collect the declarations of `name` in `from` and in every import of `from`; deduplicate by `(module, name)` — that deduplication is what makes two routes to one entity collapse; `1` → `Declared`, `>1` → `Ambiguous`, `0` → `Capability` if present else `Unknown`.

The four `*_of` accessors call `resolve` and return the payload, mapped to the requested kind.

- [ ] **Step 4: Run tests to verify they pass**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib types::ty::tests::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/types/ty.rs
git commit -m 'feat(rill-lang): resolve a name by module ownership and imports'
```

---

### Task 3: `Decl` carries its module

**Files:**
- Modify: `rill-lang/src/ast.rs` (field + accessor), `rill-lang/src/parser.rs`, `rill-lang/src/desugar.rs`, `rill-lang/src/reduce.rs`, `rill-lang/src/render.rs`
- Test: `rill-lang/src/parser.rs` (test module)

**Interfaces:**
- Produces: `Decl::module(&self) -> ModuleId`; every `Decl` variant gains `module: ModuleId`.
- Consumes: `ModuleId` from Tasks 1-2.

- [ ] **Step 1: Write the failing test**

In `rill-lang/src/parser.rs`'s test module:

```rust
#[test]
fn every_parsed_decl_knows_its_module() {
    let src = "module Test where\ndata D = D;\nf x = x;";
    let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
    assert!(p.decls.iter().all(|d| d.module() != 0), "every decl carries a real module id");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib parser::tests::every_parsed_decl_knows_its_module`
Expected: FAIL — `no method named module`.

- [ ] **Step 3: Add the field and thread it**

Add `module: ModuleId` to every `Decl` variant and `pub fn module(&self) -> ModuleId` on `Decl`. In `ast.rs`, document on the field: *identity is `(module, name)` per Haskell 2010 §5.5.2; `PartialEq` is structural and no resolution decision may consult it.*

`Parser` gets a `module: ModuleId` field, set from a `ModuleId` the caller supplies; `parse` gains a module parameter — use `ModuleId::default()` until Task 5 wires the real ids, and let the compiler list every construction site to fix (measured: 109 sites across 9 files).

`desugar.rs`, `reduce.rs`, `render.rs`: preserve `module` on every rebuilt `Decl`; `render` ignores it.

- [ ] **Step 4: Run tests to verify they pass**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib parser::tests::every_parsed_decl_knows_its_module`
Expected: PASS. Then Run: `RUST_MIN_STACK=33554432 cargo build -p rill-lang --features dsp --lib`
Expected: exit 0.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/ast.rs rill-lang/src/parser.rs rill-lang/src/desugar.rs rill-lang/src/reduce.rs rill-lang/src/render.rs
git commit -m 'feat(rill-lang): a declaration carries the module that declared it'
```

---

### Task 4: Remove the four tables; route every read through the accessors

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (delete fields, `bind` writes `NameKind` only), `rill-lang/src/types/infer.rs`, `rill-lang/src/lower.rs`, `rill-lang/src/dicts.rs`, `rill-lang/src/types/ffi.rs`
- Test: `rill-lang/tests/module_names.rs`, `rill-lang/tests/hof.rs`

**Interfaces:**
- Consumes: `resolve`, `data_of`, `newtype_of`, `class_of`, `arity_of` from Task 2.
- Produces: no table fields named `data_types`, `newtypes`, `typeclasses`, `data_arities`.

- [ ] **Step 1: Write the failing test**

In `rill-lang/tests/module_names.rs`, keep `a_user_type_colliding_with_a_prelude_type_is_ambiguous` UNCHANGED — it is the control. It must stay green through every task.

In `rill-lang/src/types/infer.rs`'s test module, pin the INFERENCE-level result this task owns (the end-to-end VALUE of `hof::map_combinator_over_fixed_shape` belongs to Task 6, because it needs lowering):

```rust
#[test]
fn a_user_data_shadows_a_capability_in_inference() {
    // The Prelude's `Pair` body must still type against the Prelude's shape
    // even after a user `data Pair` exists. This is the inference half.
    let src = "module Test where\ndata Pair = Pair { x: Double, y: Double };\n\
               main = Pair { x: 1.0, y: 2.0 };";
    let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
    let tp = infer_module(&p, crate::mode::Mode::Complete)
        .expect("a user `data Pair` must not break the Prelude's own bodies");
    assert!(tp.decl_schemes.contains_key("main"));
}
```

- [ ] **Step 2: Run tests to verify the control passes and the target fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib types::infer::tests::a_user_data_shadows_a_capability_in_inference`
Expected: FAIL — the Prelude's `Pair` body reports `missing field 'first' in 'Pair' constructor`.
Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test module_names a_user_type_colliding_with_a_prelude_type_is_ambiguous`
Expected: PASS (the control already holds, and must keep holding).

- [ ] **Step 3: Delete the fields and convert call sites**

Delete `pub data_types`, `pub newtypes`, `pub typeclasses`, `pub data_arities`, `pub ctor_kinds`, `pub builtin_sigs` from `TypeEnv`. `bind` remains the only writer of `bindings`; every one of the measured 13 `insert`/`entry` calls becomes a `bind` with the right `NameKind`.

Convert the measured 77 reads mechanically:

| was | becomes |
|---|---|
| `env.data_types.get(n)` | `env.data_of(n, from)` |
| `env.data_types.contains_key(n)` | `env.data_of(n, from).is_some()` |
| `env.newtypes.get(n)` | `env.newtype_of(n, from)` |
| `env.newtypes.contains_key(n)` | `env.newtype_of(n, from).is_some()` |
| `env.typeclasses.get(n)` | `env.class_of(n, from)` |
| `env.builtin_sigs.get(n)` | `env.capability_sig(n)` — add this accessor in Task 1 |
| `env.type_ctor_arity(n)` | `env.arity_of(n, from)` |

Add to Task 1's Interfaces: `TypeEnv::capability_sig(&self, name: &str) -> Option<&crate::ast::TypeExpr>` — the signature out of `Capability::Signature`. It takes NO `from` because a capability has no owner.

`from` at each call site:

| file | `from` |
|---|---|
| `ty.rs` | `self.current_module` |
| `infer.rs` | `ctx.reading_from` (Task 5; use `ctx.env.current_module` until then) |
| `lower.rs` | `self.reading_from` (Task 6; use `self.env.current_module` until then) |
| `dicts.rs` | the `ModuleId` of the declaration whose dictionary is being built; it is reachable from the `Decl` whose body produced it (Task 3), so pass that `Decl::module()` |
| `types/ffi.rs` | `self.current_module` — the foreign catalog is registered during seeding |

Keep `type_ctor_arity` as a thin wrapper over `arity_of`, preserving the measured winner order: capability first, then declaration.

- [ ] **Step 4: Run tests to verify the target passes and nothing regressed**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib types::infer::tests::a_user_data_shadows_a_capability_in_inference --test module_names`
Expected: both PASS — the new inference pin and the `Ratio` control.
Run the full gate and compare against `/tmp/base_names.txt` (the 30 failures at `58c5291`):
`RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`
Expected: every name in that file that this stage explains is gone; NO new name appears.
NOTE: `hof::map_combinator_over_fixed_shape` is NOT expected to pass yet — it needs Task 6. Its absence from the "explained" set is normal here.

- [ ] **Step 5: Commit**

```bash
git add -A rill-lang/src
git commit -m 'refactor(rill-lang): one declaration table, resolved by module ownership'
```

---

### Task 5: `Ctx.reading_from`

**Files:**
- Modify: `rill-lang/src/types/infer.rs` (`Ctx`, `for_module_with_entry`, the Prelude boundary at 3968, `Main` at 4118)
- Test: `rill-lang/src/types/infer.rs` test module

**Interfaces:**
- Produces: `Ctx::reading_from: ModuleId`, set by `for_module_with_entry`.
- Consumes: `ModuleInfo`, `add_import`, `resolve` from Task 2.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn the_prelude_is_typed_in_the_prelude_module() {
    let src = "module Test where\nx = 1.0;";
    let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
    let tp = infer_module(&p, crate::mode::Mode::Complete).unwrap();
    assert_eq!(tp.type_env.module_name(tp.prelude_module), "prelude");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib types::infer::tests::the_prelude_is_typed_in_the_prelude_module`
Expected: FAIL — `no field prelude_module`.

- [ ] **Step 3: Implement**

Add `pub reading_from: ModuleId` to `Ctx`; `for_module_with_entry` takes it and stores it. Move `env.begin_named_module("prelude")` to BEFORE the `Ctx` is built at `infer.rs:3968` (measured: today it inherits `foreign-catalog`). Record the id as `TypedProgram::prelude_module`. Every declaration's `module` is set from `ctx.reading_from` when the module's bodies are registered. `Main` gets `add_import(prelude_module)`.

Also fix the measured mis-attribution in `import_module` (`ty.rs:2807-2903`): the `begin_named_module(name)` call must come BEFORE `register_data_decls` so `Ratio`/`Tape`/`Kleisli`/`Bool` are attributed to `prelude` rather than `primitives`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib types::infer::tests::`
Expected: PASS.
Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test module_names`
Expected: all PASS, including the `Ratio` control.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/types/infer.rs rill-lang/src/types/ty.rs
git commit -m 'fix(rill-lang): the prelude is typed in the prelude module'
```

---

### Task 6: `Lowerer` resolves per declaration

**Files:**
- Modify: `rill-lang/src/lower.rs`
- Test: `rill-lang/src/lower.rs` test module

**Interfaces:**
- Consumes: `Decl::module()` from Task 3, `data_of`/`newtype_of`/`arity_of` from Task 2.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn a_prelude_body_reads_the_prelude_shape_at_a_user_call_site() {
    let ir = ir_of(
        "module Test where\n\
         data Pair = Pair { x: Double, y: Double };\n\
         entry = Pair { x: 1.0, y: 2.0 };",
    );
    assert!(track_of(&ir, "entry").value_blocks[0].instrs.len() > 0);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib lower::tests::a_prelude_body_reads_the_prelude_shape`
Expected: FAIL — a fault naming the `Pair` constructor.

- [ ] **Step 3: Implement**

`Lowerer` gains `reading_from: ModuleId`, switched to `decl.module()` whenever it begins lowering a declaration's body, and restored after. Every `self.env.*` lookup in the measured 38 places passes `self.reading_from`. Remove the `debug_assert` about a duplicate value-definition name once it can no longer fire, or leave it and note why it is now unreachable.

- [ ] **Step 4: Run tests to verify they pass**

Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --lib lower::tests::`
Expected: PASS.
Run: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --test hof map_combinator_over_fixed_shape`
Expected: PASS — the end-to-end value is `Pair { x: 2.0, y: 4.0 }`. This is the acceptance criterion that needed lowering, which is why it lands here and not in Task 4.
Run the full gate and compare with base `58c5291`: no new failure names.

- [ ] **Step 5: Commit**

```bash
git add rill-lang/src/lower.rs
git commit -m 'fix(rill-lang): lowering resolves a body against its own module'
```

---

### Task 7: Record the two tiers as documentation

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (module docs on `TypeEnv`)
- Modify: `docs/superpowers/specs/2026-11-12-rill-lang-module-owned-tables-design.md` (mark what shipped)

- [ ] **Step 1: Write the failing check**

There is no test; the check is that the doc names both tiers and the Report sections.

Run: `grep -c 'capability' rill-lang/src/types/ty.rs`
Expected: `0` before the change (so the grep is a real check).

- [ ] **Step 2: Write the doc**

Document on `TypeEnv`: the two tiers (`capabilities` ownerless and shadowable; `bindings` module-owned), that identity is `(ModuleId, name)` per §5.5.2, that ambiguity is reported at the USE, and that `PartialEq` on `Decl` is test-only.

- [ ] **Step 3: Verify**

Run: `grep -c 'capability' rill-lang/src/types/ty.rs`
Expected: at least 3.

- [ ] **Step 4: Commit**

```bash
git add rill-lang/src/types/ty.rs docs/superpowers/specs/2026-11-12-rill-lang-module-owned-tables-design.md
git commit -m 'docs(rill-lang): the two name tiers and entity identity'
```
