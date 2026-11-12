# Module-owned symbol tables

## What this document replaces

An earlier draft of this design proposed adding a `ModuleId` FIELD to six name
tables and resolving through a `resolve(name, from)` function. That draft was
implemented as far as Task 3 and then failed: measured, deleting the four
declaration tables produced **485 passed / 1162 failed** (1121 new failures),
and reverting restored 1606/39.

The failure was not a coding mistake. It was a design mistake, and the reason is
worth stating precisely, because it is the whole point of this rewrite:

**A field saying which module owns an entry is an ANNOTATION, not OWNERSHIP.**
The table was still one flat `HashMap` shared by every module, and the module was
still named by a MUTABLE GLOBAL POINTER (`current_module`, measured: 14
assignments). Resolution therefore had to be told `from` at every call site — and
during seeding the pointer pointed somewhere else, so every lookup returned
`Unknown` and the whole compiler came apart:

```
unknown type name `List`  →  `STState`  →  unknown constructor `True`  →  unknown identifier `Pair`
```

No amount of fixing `resolve` can repair that, because the problem is not how the
lookup is written — it is that there is one table where there should be one per
module.

## Intent

A module OWNS its declarations. A module's body resolves names against its own
tables first, then against the tables of the modules it imports (Haskell 2010
§5.5.2). A user declaration can therefore never erase a compiler-seeded one,
because there is no shared slot for it to overwrite.

## What the Report says

§5.5.2 ("Name clashes") is the binding authority:

> If a module contains a **bound occurrence** of a name … it must be possible
> unambiguously to resolve which entity is thereby referred to … **It is not an
> error for there to exist names that cannot be so resolved, provided that the
> program does not mention those names.**

and, in its own example, a name reachable through two imports is ONE entity:

> The reference to `d` is unambiguously resolved to `d` declared in `D`. In this
> case **the same entity is brought into scope by two routes** … and can be
> referred to in `A` by the names `d`, `B.d`, and `C.d`.

§4.4.1 scopes the duplicate rule to ONE declaration list:

> Each `v_i` must have a value binding in the **same declaration list** … it is
> invalid to give more than one type signature for one variable.

Measured on GHC 9.10.3, consistent with the above:

| program | GHC |
|---|---|
| `f x = x + 1.0` in modules `A` and `B`, both imported, `f` never used | 0 errors, exit 0 |
| …and then `r = f 1.0` | `Ambiguous occurrence 'f'` at the USE |
| `data Maybe a = …` with no import control | `Ambiguous occurrence 'Maybe'` at the use |
| own `data Maybe`, then unqualified `Just` | 0 errors — the Prelude's `Just` survives |
| `f x = x + 1.0` twice in ONE module | compiles; only a redundancy warning |
| `data T = A \| B` and `data T = C` in one module | `Multiple declarations of 'T'` |

Consequences the design depends on:

1. **Identity is `(module, name)`** — provenance, never declaration TEXT.
2. **Ambiguity is reported at the USE**, never at the declaration.
3. **Two routes to one entity are one entity.**
4. A name may be unresolvable as long as nobody mentions it.

## The structure: a module owns its tables

```rust
/// Every symbol ONE module declares.
pub struct ModuleSymbols {
    /// This module's own declarations, by name.
    pub declared: HashMap<String, NameBinding>,
    /// Instance entries this module declares: class → type → info.
    pub instances: HashMap<String, HashMap<String, InstanceInfo>>,
}
```

`TypeEnv` stops holding shared tables and holds modules:

```rust
pub struct TypeEnv {
    /// One entry per module. THE OWNERSHIP: a name written here belongs to
    /// exactly one module and cannot be erased by another.
    pub symbols: HashMap<ModuleId, ModuleSymbols>,
    /// Module identity and imports.
    pub modules: HashMap<ModuleId, ModuleInfo>,
    /// Names the COMPILER supplies — not a module's. Ownerless and globally
    /// visible, therefore shadowable (see `Capability`).
    pub capabilities: HashMap<String, Capability>,
    /// Scalars and buffer constructors: properties of the language, not of a
    /// module. They stay global for the same reason `capabilities` do.
    pub scalars: Vec<(String, ScalarType)>,
    pub buffer_ctors: HashSet<String>,
    /// The one name table every module's `Symbol`s were minted in.
    pub names: Interner,
    pub prelude_decls: Vec<crate::ast::Decl>,
}
```

**`current_module` is DELETED.** Compiling a module is a RECURSIVE CALL: a
module imports others, those compile in the process, and while its body is typed
the module is a stack frame. That removes the measured 14 assignments and, with
them, the class of bug where a lookup asks the wrong module because a pointer was
left pointing elsewhere.

### Compilation is recursive, and that is what makes ownership possible

The measured failure of the earlier design had one cause: module registration was
a FLAT LOOP over `IMPLICIT_IMPORTS`, writing every module into one environment.
With no stack frame that says "I am compiling module M", the only way to name M is
ambient state — and ambient state is wrong during seeding. Measured twice:
550/1106 and 512/1144.

The shape is therefore a recursion, not a loop:

```
compile_module(import, mode):
    id = begin_module(import.name)          // the frame exists FIRST
    for dep in import.dependencies():       // PRIMITIVES before PRELUDE
        add_import(compile_module(dep, mode))    // the recursion
    register_decls(import.decls()) into symbols[id]   // its OWN table
    infer bodies with reading_from = id     // the frame names the reader
    id
```

Order is the contract, not an implementation detail:

1. the module begins before its body is read, so its id and imports exist;
2. its dependencies compile FIRST, so a body may name what an earlier module
   supplies (`PRELUDE` names `Integer`, which `PRIMITIVES` declares);
3. its own declarations land in its OWN `ModuleSymbols`;
4. its bodies are typed with that module as the reading frame.

`with_builtins_mode` stops looping and calls this recursion, which is why the
prelude's route to `Integer` exists by the time its bodies are typed.

### Where `Capability` fits

The compiler seeds names that no module declares (`Pair`, `Maybe`, `Set`,
`runST`). Measured, the four tables and the seeded tier OVERLAPPED on exactly
`STArray` and `Tape` — the arity drift this design removes. The tier is therefore
**disjoint by construction**: it holds only names no module declares.

```rust
pub enum Capability {
    Shape { arity: usize, data: DataInfo },   // Pair, Maybe, List, Either
    Arity { arity: usize },                   // Set, Map, Array, FixedBuffer
    Opaque { arity: usize },                  // World, STRef, TVar, …
    Signature { sig: TypeExpr },              // runST, smooth, …
}
```

`ctor_kinds` and `builtin_sigs` are measured to be SEEDING-ONLY (no user
declaration path writes them), so they are capabilities, not module records.
They are absorbed into this tier rather than deleted.

## Resolution, straight from §5.5.2

```rust
pub enum Resolution<'a> {
    Declared(&'a NameBinding),         // exactly one entity
    Ambiguous(Vec<&'a NameBinding>),   // two or more DISTINCT entities
    Capability(&'a Capability),
    Unknown,
}

impl TypeEnv {
    pub fn resolve(&self, name: &str, from: ModuleId) -> Resolution<'_>;
}
```

```
resolve(name, from):
    routes = [from] ++ imports(from)
    entities = for each m in routes:
                   symbols[m].declared.get(name)          // ONE entity per module
               deduplicated by module                       // §5.5.2's `d`
    match entities.len():
        1 -> Declared(that entity)
        >1 -> Ambiguous(entities)                          // §5.5.2's `x`
        0 -> capabilities.get(name).map(Capability).unwrap_or(Unknown)
```

Three properties fall out of the structure rather than out of care:

- **One entity behind many routes** deduplicates because it lives in ONE module's
  table — the Report's `d`.
- **Two entities** are in two modules' tables, so the count is `2` — the
  Report's `x`, reported at the use.
- **A capability has no module**, so it cannot collide with a declaration at
  all; a module declaring the name simply answers first.

The `*_of` accessors are projections of `resolve`:

```rust
pub fn data_of(&self, name: &str, from: ModuleId) -> Option<&DataInfo>;
pub fn newtype_of(&self, name: &str, from: ModuleId) -> Option<&NewtypeInfo>;
pub fn class_of(&self, name: &str, from: ModuleId) -> Option<&TypeclassInfo>;
pub fn arity_of(&self, name: &str, from: ModuleId) -> Option<usize>;
pub fn capability_sig(&self, name: &str) -> Option<&TypeExpr>;  // no `from`
```

## `NameKind` carries the arity

Measured during the failed attempt: `arity_of` had to read `data_arities` because
`NameKind` had no arity for `Record`/`Sum`/`Abstract`. Keeping a second table is
the defect this design removes, so the payload moves onto the variant:

```rust
pub enum NameKind {
    Record { data: DataInfo, arity: usize },
    Sum    { data: DataInfo, arity: usize },
    Abstract { arity: usize },
    Newtype(NewtypeInfo),
    Alias(TypeExpr),
    Class(TypeclassInfo),
}
```

`type_ctor_arity(name)` becomes `arity_of(name, from)` — one answer from one
place.

## `ModuleOut` becomes a real boundary

```rust
pub struct ModuleOut {
    /// The module this output belongs to.
    pub id: ModuleId,
    /// What this module makes visible to importers (§5.2: the export list).
    pub schemes: Vec<(String, Scheme, Option<Expr>)>,
    /// The next free type-variable id.
    pub next: TypeVarId,
}
```

Measured, it carries `schemes` and `next` only — the tables are shared, so there
was nothing to hand over. Once a module owns its tables, `compile_module` writes
them into `TypeEnv::symbols` under its own id, and an importer reaches them
through `resolve`.

## `Decl` carries its module

Unchanged from the earlier draft, and already implemented (Task 3, commit
`8e9ff1f`): every variant has `module: ModuleId`, for IDENTITY only.
`PartialEq` on `Decl` is a test convenience and no resolution decision may
consult it. Measured cost: 109 construction sites.

## Seeding order, stated as part of the design

The failed attempt broke because capabilities did not exist yet when a module's
bodies were validated, and because `import_module` registered declarations before
its module id and its imports were in place. The order is therefore specified:

1. Seed `scalars`, `buffer_ctors`, `capabilities`.
2. For each implicit import, IN ORDER:
   a. `begin_module` and record its import list;
   b. register its declarations into ITS OWN `symbols` entry;
   c. do NOT validate yet.
3. After ALL imports: validate each module's type names.

A module's body may name what an EARLIER module supplies (`PRELUDE` names
`Integer`, declared by `PRIMITIVES`), so every module imports its predecessors.

## Measured defects this design fixes on the way

Independent of module ownership, the failed attempt measured three real bugs in
the seeding path. They are in scope because the new structure must not carry them:

1. **`data Bool = False | True` registers as `Record`.** `import_module` hardcodes
   `NameKind::Record` for every `data`, while `register_data_decls` applies the
   correct rule (one record constructor → `Record`, else `Sum`). Measured:
   `PROBE Bool = Some(["m2:Record/0"])`, so every boolean match failed with
   "`False` is a sum type; use one of its constructors".
2. **A constructor's own binding carries the whole shape.** A value-position
   reference requires `ctors.len() == 1 && ctors[0].name == name`, so `False`
   must bind a `Data` holding THAT constructor alone.
3. **Arity has four representations** (`ctor_kinds`, `data_arities`,
   `NewtypeInfo.tyvars`, `name.len()`), stitched by a cascade in
   `type_ctor_arity`. Measured overlap: `STArray` and `Tape` appear in TWO.

## Non-goals

- `import` / `hiding` as source syntax. The import relation is infrastructure.
- Filtering `ModuleOut.schemes` by an export list. Without the filter every scheme
  stays visible — strictly more permissive than GHC, so it cannot make a legal
  program illegal.
- Making `instances` module-scoped for SELECTION. Instance selection is global in
  Haskell 2010, not name resolution. The `ModuleSymbols` entry is for PROVENANCE
  (so the Prelude's entries are not destroyed); selection still scans all modules.
- Deleting `scalars`/`buffer_ctors` — they are language properties, not
  declarations.

## Acceptance

1. `hof::map_combinator_over_fixed_shape` — green (user `data Pair` shadows the
   capability, and the Prelude keeps its own).
2. `module_names::a_declaration_colliding_with_the_prelude_is_legal_on_its_own` —
   green.
3. `module_names::a_user_type_colliding_with_a_prelude_type_is_ambiguous` — STAYS
   green (the `Ratio` control: a Prelude DECLARATION collides with a user one).
4. `bool_data_type::a_boolean_match_is_checked_for_totality_as_a_sum` — green
   (it pins defect 1 above).
5. No new failures against base `58c5291` (30 failures), measured by
   `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`
   and `cargo exit=N`, never by counting error lines.

## Risks

| risk | mitigation |
|---|---|
| `current_module` deleted: 14 sites need an explicit module | compiler-checked; the parameter is unavoidable there |
| seeding order is load-bearing | specified above as steps 1-3, not left to discovery |
| 110 call sites take `from` | the STRUCTURE answers it: at a body, `from` is the module being typed |
| `instances` provenance vs selection | selection stays global and scans all modules |
| the earlier attempt failed | the acceptance set names the exact tests; each task is separately green |

## Why this design cannot fail the way the last one did

The last draft had ONE table and a mutable pointer. During seeding the pointer was
wrong, so lookups failed and the compiler came apart. Here a module's declarations
live in that module's own entry, so a lookup from module `M` reads `symbols[M]` —
correct by construction, with no pointer to be wrong. That is the difference
between an annotation and ownership.
