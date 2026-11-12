# Module-owned name tables

## Intent

A user declaration must not be able to erase a compiler-seeded declaration.
Today it can, and the erasure is permanent.

Measured on the current tree:

```
data Pair = Pair { x: Double, y: Double }
```

```
seen     = ["first", "second"]   ← the Prelude's own `Pair` body
declared = ["x", "y"]            ← data_types["Pair"] after the user's data
```

The Prelude's instance bodies were written against `Pair { first, second }`; the
user's `data Pair` replaced the `DataInfo` they were written against, so
re-typing them reports `missing field 'first' in 'Pair' constructor` from a
position inside the Prelude's own source.

This is not a validation-order problem. The Prelude is already typed in its own
`Ctx` (`infer.rs:3968`) and already validated there (`infer.rs:3973`). By the
time anything else runs, the correct shape is **gone**: `TypeEnv::data_types` is
`HashMap<String, DataInfo>` — one slot per name, last writer wins.

## What the REPORT says (not just GHC)

The deciding norm is Haskell 2010 §5.5.2 ("Name clashes"):

> If a module contains a **bound occurrence** of a name … it must be possible
> unambiguously to resolve which entity is thereby referred to; that is, there
> must be only one binding for `f` or `A.f` respectively. **It is not an error
> for there to exist names that cannot be so resolved, provided that the program
> does not mention those names.**

And, in its own example, a name reachable through two imports is ONE entity:

> The reference to `d` is unambiguously resolved to `d` declared in `D`. In this
> case **the same entity is brought into scope by two routes** (the import of `B`
> and the import of `C`), and can be referred to in `A` by the names `d`, `B.d`,
> and `C.d`.

§4.4.1 supplies the other half — the rule is scoped to ONE declaration list:

> Each `v_i` must have a value binding in the **same declaration list** that
> contains the type signature … it is invalid to give more than one type
> signature for one variable.

**There is no notion of "identical declarations" in the Report, and no
content comparison anywhere.** Identity of an ENTITY is its ORIGIN. Two modules
declaring the same text are two entities; reaching one entity by two imports is
one entity.

Measured on GHC 9.10.3, consistent with the above:

| program | GHC |
|---|---|
| `f x = x + 1.0` in modules `A` and `B`, both imported, `f` never used | **0 errors, exit 0** |
| …and then `r = f 1.0` | `Ambiguous occurrence 'f'` at the USE |
| `data Maybe a = …` with no import control | `Ambiguous occurrence 'Maybe'` at the use |
| own `data Maybe`, then unqualified `Just` | 0 errors — the Prelude's `Just` survives |
| `f x = x + 1.0` twice in ONE module | compiles; only a redundancy warning |
| `data T = A \| B` and `data T = C` in one module | `Multiple declarations of 'T'` |

## DECISION: entity identity is (ModuleId, name)

Identity is provenance, never text. Consequences that the rest of this document
depends on:

- `Decl` gains `module: ModuleId` **for identity**, not for comparison. `PartialEq`
  on `Decl` is a rill-internal convenience used by tests; the Report has no such
  notion, and no resolution decision may consult it.
- Ambiguity is reported **at the use**, never at the declaration. Declaring a
  colliding name is legal (§5.5.2).
- Two import routes to ONE entity resolve to that entity, not to `Ambiguous`.
- `Resolution` therefore returns the *entity*, and ambiguity is a property of a
  resolution ATTEMPT, not of the table.

## THE SECOND DISTINCTION: capability vs declaration

A builder check measured a conflict that a naive "local wins" rule cannot
express. Two tests want OPPOSITE answers:

| test | source | wants |
|---|---|---|
| `module_names::a_user_type_colliding_with_a_prelude_type_is_ambiguous` | `data Ratio a = R a` | **`Ambiguous occurrence`** at the use |
| `hof::map_combinator_over_fixed_shape` | `data Pair = Pair { x, y }` | **shadow**, no ambiguity |

Both are correct, because they are different kinds of name. Measured:

```
Pair    bindings=[]  data_types=true   ctor_kinds=Some(2)  data_arities=None
Ratio   bindings=[]  data_types=true   ctor_kinds=None     data_arities=None
Maybe   bindings=[]  data_types=true   ctor_kinds=Some(1)
Set     bindings=[]  data_types=FALSE  ctor_kinds=Some(1)
STRef   bindings=[]  data_types=true   ctor_kinds=None     data_arities=Some(2)
STArray bindings=[]  data_types=true   ctor_kinds=Some(3)  data_arities=Some(3)
```

Every seeded name has `bindings == []`. The compiler seeds them as a CAPABILITY
TABLE, not as module declarations. That tier is rill-specific (the Report has no
equivalent because it has no builtin types), and it is stated as such:

- a **capability** has NO module owner; it is shadowable by any module that
  declares the name;
- a **declaration** has a module owner; two DECLARATIONS of one name are
  ambiguous at the use.

`Ratio` is the control: it is a DECLARATION in the Prelude module (measured: it
comes from `PRELUDE` text), so `data Ratio` in `Main` is declaration-vs-declaration
and must stay ambiguous. `Pair` is a capability, so `data Pair` shadows.

## Goal of this stage

Give declarations a module owner, split the capability tier explicitly, and carry
the owner through **inference AND lowering** — they are one change, because
lowering resolves through the same tables that inference fills.

## Non-goals

- `import` as a language primitive. No syntax, no `hiding`, no qualified names in
  source. The import relation is INFRASTRUCTURE: each module records its list,
  today `[prelude]`.
- Filtering `ModuleOut.schemes` by `Module::exports`. Without the filter every
  scheme stays visible — strictly more permissive than GHC, so it cannot make a
  legal program illegal.
- `instances` module ownership. Measured: a user instance REPLACES the Prelude
  entry for the same `(class, type)` key, which is correct — instance selection
  is GLOBAL in Haskell, not name resolution, so §5.5.2 does not apply to it.
- `builtin_sigs` module ownership. Measured owner is mode-dependent
  (`4` in Complete, `3` in Strict), which proves it is a capability table.

## Measured starting point

### One table already has an owner

```rust
pub struct NameBinding { pub module: ModuleId, pub space: NameSpace, pub kind: NameKind }
pub bindings: HashMap<String, Vec<NameBinding>>,
```

`bindings` is the only table that records a module. It makes a collision
*diagnosable* (`binding_count("Pair") == 2`) while leaving it *unresolvable*
(`data_types["Pair"]` holds one entry).

### Four tables are subsets of `NameKind` — with two exceptions

```rust
pub enum NameKind {
    Record(DataInfo), Sum(DataInfo), Abstract,
    Newtype(NewtypeInfo), Alias(TypeExpr),
    Class(TypeclassInfo), BuiltinCtor,
}
```

| table | missing from `bindings` |
|---|---|
| `newtypes` | none |
| `typeclasses` | none |
| `data_types` | 18 of 18 (7 declared, 11 seeded) |

But `name → NameKind` does NOT cover everything, measured:

| name | in `data_types` | in `ctor_kinds` | shape to carry |
|---|---|---|---|
| `Pair`, `Maybe`, `List`, `Either` | yes (`Data`) | yes | shape + arity |
| `Set`, `Map`, `Array`, `FixedBuffer` | **NO** | yes | arity only — **no shape exists** |
| `STRef`, `World`, `TVar`, `InputStream`, `OutputStream` | yes (`Opaque`) | – | `Abstract` + arity |
| `STArray` | yes (`Opaque`) | yes (3) | in BOTH — real drift |

So `NameKind::BuiltinCtor` and `NameKind::Abstract` both need an arity payload,
and `data_of` must be allowed to return `None` for a name that is nevertheless a
type constructor.

### Four representations of ARITY

`type_ctor_arity` stitches them:

```rust
ctor_kinds.get(name) ?? data_arities.get(name) ?? newtypes.get(name).arity() ?? data_types.get(name).map(|_| 0)
```

Measured drift: `Tape` and `STArray` in BOTH `ctor_kinds` and `data_arities`. The
merge must preserve the current winner order (builtin first).

### Spike measurement of the merge

A throwaway spike (copy of the tree, `BuiltinCtor{arity}` + `Abstract{arity}`
added, build green) produced the real size of the merge across the four tables
that disappear:

```
136 total references
├─  13  insert/entry        → DISAPPEAR into one bind()
├─  77  get/contains_key    → become accessors
└─  46  keys/values/iter/direct field
```

Distribution of the 77:

| where | count | is `from` available? |
|---|---|---|
| `ty.rs` (inside `TypeEnv`) | ~35 | yes — `current_module` |
| `infer.rs` | ~33 | yes — `ctx.reading_from` (one new field) |
| `lower.rs` | ~38 (of all 136 forms) | **NO — needs provenance** |

This is why the stage includes `Decl` provenance and lowering: 38 references in
lowering cannot be served without it.

### Lowering is IN scope, and why

`Lowerer` holds `env` plus ONE merged `decls` map and inlines Prelude bodies at
user call sites. Those bodies contain `Pair { first, second }`. A single
`reading_from` on the `Lowerer` cannot be right for a Prelude body and a user
body at the same call site, and spans cannot disambiguate (the code notes this
itself for `dict_selections`).

The tree already admits this: `lower.rs` carries a `debug_assert` whose message
is «merged definition list carries a duplicate value-definition name: inference
dropped no Prelude shadow, so lowering would run one body while inference typed
the other». Per-declaration provenance is what removes the need for that assert.

### Seeded names are attributed inconsistently — measured

`import_module` registers `Decl::Data`/`Abstract`/`Newtype` BEFORE
`begin_named_module(name)` (`ty.rs:2807-2903`), so:

- `Ratio`, `Tape`, `Kleisli`, `Bool` are attributed to module `1` (`primitives`)
  though they come from `PRELUDE` text;
- `EqConfig`, `EqBand` land in module `2` (`prelude`) though they come from
  `LAZY_PRELUDE`;
- value and class declarations land correctly (module `2`).

In scope only for the seven `data`-declared Prelude types: they must be
attributed to `prelude` so `data Ratio` in `Main` stays
declaration-vs-declaration.

## Design

### 1. Capabilities get their own table

```rust
/// Names the compiler seeds. NOT module declarations: ownerless, globally
/// visible, shadowable by any module that declares the name.
pub capabilities: HashMap<String, Capability>,

pub enum Capability {
    /// A shape with constructors (`Pair`, `Maybe`, `List`, `Either`).
    Shape { arity: usize, data: DataInfo },
    /// An arity only (`Set`, `Map`, `Array`, `FixedBuffer`) — no shape exists.
    Arity { arity: usize },
    /// An opaque handle (`World`, `STRef`, `TVar`, …, `STArray`).
    Opaque { arity: usize },
    /// A builtin function signature (`runST`, `smooth`, …).
    Signature { sig: TypeExpr },
}
```

`capabilities` replaces `ctor_kinds`, the seeded half of `data_types`, and
`builtin_sigs`.

### 2. `bindings` becomes the one DECLARATION table

`data_types`, `newtypes`, `typeclasses`, `data_arities` are removed; their
contents move into `NameKind`, which already has the variants. `Abstract` and
`BuiltinCtor` gain an arity (the latter is then DELETED — seeded shapes are
capabilities, not declarations).

### 3. `Decl` carries its module

```rust
pub enum Decl {
    Eval { module: ModuleId, /* … */ },
    Data { module: ModuleId, /* … */ },
    Newtype { module: ModuleId, /* … */ },
    Class { module: ModuleId, /* … */ },
    Instance { module: ModuleId, /* … */ },
    // …
}
```

For IDENTITY. `PartialEq` documents that equality is structural and that no
resolution decision may consult it. Measured cost: 109 construction sites across
9 files (`parser` 17, `lower` 20, `ast` 13, `ty` 10, `infer` 8, `render` 8,
`desugar` 8, `reduce` 5, `lib` 1).

### 4. Resolution

```rust
pub enum Resolution<'a> {
    Declared(&'a NameBinding),          // ONE entity
    Ambiguous(Vec<&'a NameBinding>),    // declared by two modules
    Capability(&'a Capability),
    Unknown,
}

impl TypeEnv {
    pub fn resolve(&self, name: &str, space: NameSpace, from: ModuleId) -> Resolution<'_>;
    pub fn data_of(&self, name: &str, from: ModuleId) -> Option<&DataInfo>;
    pub fn newtype_of(&self, name: &str, from: ModuleId) -> Option<&NewtypeInfo>;
    pub fn class_of(&self, name: &str, from: ModuleId) -> Option<&TypeclassInfo>;
    pub fn arity_of(&self, name: &str, from: ModuleId) -> Option<usize>;
}
```

```
resolve(name, from):
    // §5.5.2: one entity reachable by many routes is ONE answer.
    routes = declarations of `name` in `from` ++ declarations in imports(from)
    entities = distinct ENTITIES among those declarations      // (ModuleId, name)
    if entities.len() == 1  -> Declared(that entity)
    if entities.len() >  1  -> Ambiguous(entities)             // use reports it
    if capabilities has `name` -> Capability
    else                    -> Unknown
```

Two import routes to one entity collapse to `Declared` — the Report's `d` case.
Two DISTINCT entities are `Ambiguous` — the Report's `x` case. A capability is
`Capability`, and a declaration of the same name simply wins (it is not a second
entity, because a capability is not an entity).

### 5. `Ctx` records the module it types

```rust
pub struct Ctx { pub reading_from: ModuleId, /* … */ }
```

`infer.rs:3968` must begin the Prelude's module BEFORE building its `Ctx`
(measured: it currently inherits `foreign-catalog`).

### 6. `Lowerer` resolves per declaration

`Lowerer` looks a name up together with the `ModuleId` of the declaration whose
body it is lowering, so a Prelude body reads the Prelude's `Pair`.

## Acceptance

NOT "the 18 regressions go green". A builder check measured that only TWO of
seven named tests fail for name-ownership reasons; the rest fail for unrelated
causes (a literal dictionary table missing `Fractional`, a dangling arena ref in
lowering, two unimplemented expectations introduced by `8e6d17a`). Claiming them
here would hide other defects.

1. `hof::map_combinator_over_fixed_shape` — green.
2. `module_names::a_declaration_colliding_with_the_prelude_is_legal_on_its_own` — green.
3. `module_names::a_user_type_colliding_with_a_prelude_type_is_ambiguous` — STAYS green (the `Ratio` control).
4. No new failures against base `58c5291` (30 failures), measured by
   `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`
   and `cargo exit=N`, never by counting error lines.
5. Every newly-accepted program cross-checked on GHC 9.10.3.

## Risks

| risk | mitigation |
|---|---|
| 109 `Decl` construction sites | compiler-checked, mechanical |
| `PartialEq` on `Decl` | documented as test-only; no decision consults it |
| 77 accessor conversions | compiler-checked; 13 registrations vanish first |
| lowering's merged `decls` | per-declaration `ModuleId` is exactly what removes it |
| capability/declaration split | `Ratio` is the explicit control |
| `Ctx.reading_from` | set once at construction |

## Deferred by decision

1. Export-list filtering.
2. `import` syntax and `hiding`.
3. Instance module ownership (global by the Report).
4. `begin_module()` (unnamed) — removed or unified with `begin_named_module`.
5. `imported_modules: HashSet<&'static str>` — kept consistent with the module
   import list.
