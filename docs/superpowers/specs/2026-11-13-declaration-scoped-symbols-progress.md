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

Five tables remain:

| table | reads | readers outside `ty.rs` |
|---|---|---|
| `ctor_kinds` | 11 | 0 |
| `data_types` | 55 | 33 |
| `typeclasses` | 45 | 34 |
| `instances` | 52 | 31 |
| `newtypes` | 32 | 20 |

`ctor_kinds` LOOKS like the next easy one (all reads inside `ty.rs`, 8 entries,
all agreeing with `NameKind`). Three attempts failed, and the reason is recorded
here so the next attempt starts from the measurement instead of repeating it:

1. **355/1312** — the builtin-signature kind check ran BEFORE the seeding, so
   `Pair` had no arity yet and `Pair i i` was `too many arguments`. The check
   must follow the registration.
2. **1621/46** — routing `Foreign` through `bind` made `sine` ambiguous with the
   FFI catalog.
3. **1622/45** — `derive_eq_ord` takes comparable CONSTRUCTORS. Two shapes
   reach it as `NameKind::Abstract`: an arity-only container (`Set`,
   `FixedBuffer`) and an OPAQUE handle (`World`, `STRef`). Only the first has
   values. The recorded shape in `data_types` is what distinguishes them.

So `ctor_kinds` is not a duplicate: it is the JOINT between the 8 Rust-declared
types and three subsystems (`type_ctor_arity`, `derive_eq_ord`, the seed loop),
each needing its own answer.

The remaining five all need the same thing, which is the next real step:

```
Ctx { own: ModuleSymbols, deps: Vec<ModuleSymbols> }
```

`Ctx` currently holds `env: TypeEnv` — EVERY module — so a reader cannot ask
"what is visible from MY module" without a `module` field. With `own` + `deps`
the reader asks its own context, and the four tables with outside readers become
derivable.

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
