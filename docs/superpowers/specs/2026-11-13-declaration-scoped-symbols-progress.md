# Declaration-scoped symbols — progress ledger

Worktree: `/home/mikek/Projects/digitalrats/rill/.worktrees/symbol-owner`
Branch: `feature/rill-lang-symbol-owner`
Base: `2aad102`. Gate measured IN THE WORKTREE: **1628 passed / 39 failed**
(the 39 are the known baseline set; additions were only our own tests).

Command: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`

## The question this branch answers

`rill-lang` addressed types by `Symbol`, a `u32` into ONE `Interner`, and kept
FIVE flat tables beside the ownership structure. The flat tables are keyed by
SPELLING and shared, so a user `data Pair` overwrote the compiler's `Pair` and
the already-typed prelude then projected `.first` against the user's fields:
**`no field 'first' in 'Pair'` at a PRELUDE span.**

The fix is to make each declaration live in exactly ONE module's table, and to
answer every query by walking ownership.

## What is done, with the measurement that justifies each step

Every step was measured against the gate before and after. The rule that kept
the tree working, learned the hard way three times:

```
1. add the accessor over the OLD store        (no behaviour change)
2. move the readers to the accessor           (gate unchanged)
3. delete the writers and the field           (gate unchanged)
```

Removing a store before its readers were moved fell to 355/1312 and 521/1146.

### `Compiler` is a module and owns every seeded name — `7ff7c0a`, `b4c83f4`

`Compiler` (id 1) declares all 54 seeded names as `NameKind` bindings: 8 shapes
and arity-only constructors (`Pair`, `Maybe`, `List`, `Either`, `Set`, `Map`,
`Array`, `FixedBuffer`) and 46 signatures (`runST`, `newSTRef`, …). Every module
imports it; `prelude` does NOT, because the dependency runs the other way.

Measured: a module that declares a seeded name becomes `Ambiguous` at the USE,
which is exactly GHC 9.10.3 (`import Prelude` + user `data Maybe` →
`Ambiguous occurrence 'Maybe'`). The old tier made it a silent SHADOW; the
measurement corrected that.

### `capabilities` deleted — `b4c83f4`

Measured: `capabilities.len() == symbols[Compiler].len() == 54`, and the two
agreed name-for-name (`in capabilities but NOT in Compiler = 0`, likewise the
reverse). It was the same fact twice. `Resolution::Capability` deleted with it,
so there are three answers, not four, and no ownerless tier.

### `data_arities` deleted — `86c73d0`

Measured: all 11 entries were declared by `PRELUDE`/`PRIMITIVES`, and every one
agreed with its `NameKind`. `data_arities` was a projection, not a store.
`NameKind::arity()` is now the one arity answer.

### `bindings` deleted — `ce47fd9`

The flat `HashMap<String, Vec<NameBinding>>` was written in parallel with
`symbols[m].declared`. `bind` now writes ONE table. The by-name query is
`declarations_of(name)`, which walks the owners in SORTED module order — so an
ambiguity diagnostic cannot depend on hash order.

### `newtype_ctors` deleted — `66c1994`

Measured: `NewtypeInfo` already carries its constructor. The reverse index was
the same fact twice. Removing it EXPOSED a bug the table had masked: the first
version returned `n.ctor` when every caller wants the WRAPPER name, and two
tests caught it.

### `type_aliases` deleted — `06eff24`

The identity `type A = B` is the DECLARATION — `NameKind::Alias(B)` on the
owner. Measured: the table's one entry (`Rational`) agreed with its `NameKind`.

This took three attempts, and the reason is worth recording: the table had TWO
writers (`import_module` pre-registered it so a fragment could name its own
synonym in a signature, and `register_decls_into` registered it again), and the
readers lived in `type_entry`/`alias_final_expr`/`expand_alias_application`.
Every half-migration produced either `Multiple declarations of 'Rational'` or
`unknown type name 'Rational'`. Only after ALL readers moved did the writers
become removable.

`alias_target`, `is_alias`, `alias_count` derive from ownership.

### `builtin_sigs` deleted, `seeded` removed — `1c37cae`

Measured: all 46 entries were already `NameKind::Signature` on `Compiler`.

`seeded` was a `Vec<(String, NameKind)>` buffer feeding `bind`, guarded by a
`declared` closure. PROBE measurement: the guard skipped **zero** names, because
`Compiler` is created FIRST and nothing can own a seeded name before it. The
guard was dead code masking the fact that the order was wrong; both are gone.

`Foreign` declarations were deliberately NOT routed through `bind`: doing so
made `sine` ambiguous against the FFI catalog and broke four FFI tests
(`signal argument 1 of onepole must be a Buffer`). Measured on baseline, then
reverted.

### Compiler modules compile by RECURSION — `1c37cae`

The human's rule: compilation must be a recursive walk from the root, not a loop
over a list. `IMPLICIT_IMPORTS` no longer carries order; the registry does:

```
foreign-catalog  →  lazy-prelude  →  prelude  →  primitives  →  Compiler
```

Measured: every module's `imports` names exactly what it needs, each is compiled
after its dependencies, and `prelude` resolves `Integer` through the chain.

### `trait Module` — `3921485`

`name`, `dependencies`, `declares`, `allows_hash_names`, `exports`,
`applies_to`, plus `own_declaration`/`own_shape`/`own_arity`. Three
implementations: `TextModule` (parses), `BuiltinModule` (Rust-assembled,
`Compiler`), `FileModule` (reads a file). Added WITHOUT changing behaviour:
gate 1628/39 before and after.

The accessors are named `own_*` on purpose: "what does THIS module declare" is a
module's business, while "what is visible from here" is the import GRAPH's and
stays on `TypeEnv`.

## What is left, and why it is not mechanical

### Deleted so far — nine tables

`capabilities`, `data_arities`, `bindings`, `newtype_ctors`, `type_aliases`,
`builtin_sigs`, `ctor_kinds`, `scalars`, `newtypes`, and then `data_types`
(`2a2c4c9`) and `typeclasses` (`34c82f4`) and `instances` (`748bb38`).

Each was deleted only after its readers moved, and every step ended at
**1628 passed / 39 failed, zero new** — the SET of failing test names compared
against `/tmp/opencode/wt_base_names.txt`, never a count.

### The ruling that unlocked `data_types`

Root cause of every earlier attempt: a `module: u32` field on a flat table is an
ANNOTATION, not OWNERSHIP. A table can say which module declared a name and
still let any reader consult it. The fix was not "add the module id" but "the
only store is the module's own table, and every query is a resolution over the
import chain".

Consequences, each measured:

- A constructor NAMES ITS OWNER (`NameKind::Constructor { of, index }`). Giving it
  the type's `DataInfo` made `data_of("False")` answer with a type shape, which
  produced `cannot unify Bool with False`.
- A reader must resolve arity IN THE OWNER'S MODULE (`arity_of(name, owner)`),
  not from its own chain.
- Scans ("which type has field `x`") go over `data_entries_from(from)` — the
  visible modules — not over every module in the registry.
- `visible_modules(from)` returns the IMPORT CHAIN order, a module's own
  declarations LAST, so a caller folding with last-wins gives its own definition
  precedence. Sorting by id interleaved them and picked the wrong body.

### `deriving` is an explicit stage — `748bb38`

`derive_eq_ord` used to give EVERY comparable declared type a structural
`Eq`/`Ord`. That is a divergence, measured on GHC 9.10.3: `data MyB = Off | On`
with `Off < On` is `No instance for (Ord MyB)`; with `deriving (Eq, Ord)` it
compiles. rill accepted the first form — a test (`type_ctor_app::user_sum_orders_
by_tag`) encoded the divergence and was corrected to the standard value.

The stage now has exactly three sources, each recording the module that OWNS the
resulting instance: the compiler's own vocabulary (scalars and builtin
containers), the Prelude's clauses, and a user `deriving` clause. Without a
clause a declared type gets nothing.

`deriving` also exposed a defect of its own: `begin_named_module` gave a module
NO implicit imports, although the comment beside `implicit_imports()` claimed
every module needs the library. `Test` therefore could not see `prelude`, and
`Eq Bool` was invisible. The import is now added at CREATION, never including the
module itself (that self-import was the measured defect of the first attempt).

### Still open

| what | why it is not mechanical |
|---|---|
| `foreign_sigs` | `Decl::Foreign`, keyed by name with no module. Written from a frame that HAS the module — the same shape `constrained_sigs` had before it went. |
| `buffer_ctors` | recorded as **OD-117**: a parallel flag set, with a separate arithmetic path, that duplicates what the instance mechanism already answers. Not this branch's work. |

### Deleted in the second pass — `08bdd01`, `a38488e`

- **`prelude_decls`** — a filtered duplicate of the Prelude module's bodies.
  Replaced by `compiler_module_bodies()`, which walks the DECLARED dependency
  graph (`Compiler` → `primitives` → `prelude` → …) and returns the value
  definitions of each module in that order.
- **`constrained_sigs`** — a name-keyed copy of signatures that the DECLARATION
  already carries (`Decl::Eval { sig }`). Replaced by `constrained_sig(name,
  from)` / `is_constrained(name, from)`, which resolve through the import chain.
  Its own doc comment said it existed because «`TypeEnv` does not hold the
  program's `Decl`s» — after `ModuleInfo::bodies` that was no longer true.
- **the merged `program.decls`** — one vector holding several modules'
  declarations. Replaced by `visible_bodies(from)` (what the module can see) and
  `own_bodies(module)` (what it declares). Lowering's definition map and every
  inference walk read the visible set, in import-chain order with the reader's
  own bodies LAST.

### Two defects the second pass exposed

1. **`register_decls` registered NAMES but not BODIES.** A module whose names
   resolved but whose declarations could not be read — so a `deriving` clause or
   a constrained signature was unreachable. The bodies are now stored, stamped
   with the module's id.
2. **Lowering UNROLLED currying and then rejected the surplus.** `f a b` is
   `(f a) b` (Haskell 2010 §4.3.3); there is no "too many arguments", the extras
   apply to the RESULT. Two sites rejected it by arity. GHC 9.10.3 accepts
   `f x = x` at two function arguments (`a := b -> b`, measured). Both now apply
   the surplus to the result.

**Gate at the end of this branch: 1628 passed / 39 failed, ZERO new.**

## Rulings (do not re-litigate)

- A seeded name is the `Compiler` module's DECLARATION. It has an owner, so a
  user declaration of the same name is `Ambiguous` at the use, per §5.5.2 and
  measured on GHC.
- `Symbol` stays `u32` + `Copy`, one `Interner` per compilation. Unification is
  bounded by ONE DEFINITION, and a definition lives in ONE module, so both sides
  of a cross-module comparison name the same owner. A `{module, id}` `Symbol`
  was proposed and correctly rejected.
- `Capability` is gone. There is no ownerless tier.
- A table is deleted only after its readers are moved. The reverse order fell to
  355/1312 three times.
- Diagnostics must be deterministic: `declarations_of` sorts by module id, and
  `validate_instances` sorts its keys, because an unsorted `HashMap` walk
  reported a different defect per run (measured: 9 distinct orders in 12 passes).
- A DERIVED instance belongs to the module that declares the TYPE, exactly like a
  written `instance` belongs to the module that writes it. `derive_eq_ord`
  therefore records `(name, owner)` and inserts into the owner's table, and it is
  IDEMPOTENT because it runs once per compiled module.
- `deriving` is required by Haskell 2010 §4.3.3, measured on GHC 9.10.3. A test
  that needs a structural `Eq`/`Ord` for a USER type must write the clause; a
  test that omits it is asserting a divergence from the standard.
- A module gets the implicit library (`Compiler`, `primitives`, `prelude`,
  `foreign-catalog`) AT CREATION, never itself. Both halves were measured
  defects: without the import `Test` could not see `prelude`; with a scan that
  runs after insertion, `prelude` imported its own id.
- When a name is declared by two modules the USE is `Ambiguous` (§5.5.2), and
  that is what GHC reports — not "unknown identifier" and not "declared in
  multiple sum types". A method is a declared VALUE name, so a user
  `typeclass Show` collides with the Prelude's `show` instead of replacing it.
- **A call is UNARY.** `f a b` IS `(f a) b` (Haskell 2010 §4.3.3), so "too many
  arguments" is not a judgement the compiler may make: the surplus arguments
  apply to the RESULT. GHC 9.10.3 accepts `f x = x` applied to two functions,
  solving `a := b -> b` (measured). A site that unrolls currying and then
  rejects a surplus is reporting a defect of its own.
- **A table is deleted only after its readers move — and the readers are found
  by DELETION.** Removing the field and letting `cargo build` enumerate the
  call sites found 30+ readers of `instances` in one pass, with their exact
  lines. That is faster and more complete than grepping for `.instances`, which
  also matches comments.
