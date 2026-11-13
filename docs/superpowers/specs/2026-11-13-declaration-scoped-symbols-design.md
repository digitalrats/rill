# Nominal identity at compilation-unit boundaries — a parallel path

Date: 2026-11-13
Branch: `feature/rill-lang-symbol-owner`
Base: `2aad102` (1619 passed / 39 failed, verified)

## Intent

`rill-lang` addresses types by `Symbol`, a `u32` index into ONE `Interner`
owned by the whole compilation. That single table is the current mechanism for
making two declarations agree that `Color` is `Color`.

This experiment builds a SECOND inference path beside the working one, in which:

- a `Symbol` never leaves the compilation unit that minted it;
- what crosses a boundary is a **nominal identity** — the declaration's PATH
  (`<module>.<name>`), not a digit and not a bare spelling;
- a receiver re-establishes its own numbering by that path.

The question: **is connectivity-at-boundaries sufficient for the three
composite forms, replacing connectivity-through-global-numbering?**

## What the measurements settled

**1. Ownership already distinguishes; the flat table is what collapses.**

```
A.Pair fields = ["first", "second"]
B.Pair fields = ["x", "y"]
distinct entities = true
flat data_types entries named Pair = 1     ← string-keyed
flat Pair fields = ["first", "second"]     ← the builtin one won
```

The defect is that `data_types: HashMap<String, DataInfo>` keys on SPELLING.
A user `data Pair` overwrites the builtin entry by name
(`ty.rs:4557` in `register_data_decls`), and already-typed prelude bodies then
project `.first` against the user's field list (`lower.rs:2054`). Changing
`Symbol`'s numbering does NOT fix this: the key is a `String` either way.

So the fix and the experiment are the same step: stop reading a shared
spelling-keyed table; read the OWNING unit and follow the import chain.

**2. A boundary re-intern by spelling works, but is weaker than required.**

Measured with two genuinely divergent tables (`Pair` = `#6` in A, `#12` in B):

```
unify after re-intern  => OK
unify WITHOUT re-intern => cannot unify value
```

So a translation at the boundary is sufficient. But spelling-keyed identity
merges `A.Pair` with `B.Pair` — which the measurement above shows are DISTINCT
entities. Spelling is therefore only a LOCATOR; identity must be the path.

**3. `lower` is NOT boundary-only today.** It compares `Symbol` ids minted in
different declarations at `lower.rs:8929` (`unify_value(ret, exp)` where `ret`
comes from another declaration's scheme), `lower.rs:328/337`
(`bind_pattern_vars`), `lower.rs:75/51/55` (`match_field_expected`), and
`lower.rs::decl_result_tys` is built from EVERY declaration's scheme.

**4. `TypeVarId` is the same global-numbering assumption.** The code states it:
the counter "keeps counting across modules so a `TypeVarId` is unique
program-wide", because otherwise "two modules agree on `Var(3)` for unrelated
variables" (`infer.rs:370-375`).

**5. A nested call needs no translation at all.** Measured:
`add : Thunk(Var, Thunk(Var, Var))` — zero symbols. The constructor and
class-method forms DO carry symbols and need the boundary.

## Design

```
main path (untouched):
    TypeEnv { names: Interner, … }        one per compilation
    infer_module_into → declaration_groups → infer_decl_group

alt path (new, alongside):
    UnitScope { names: Interner, path: Path }  ONE PER COMPILATION UNIT
    infer_unit_2(unit, imports) -> UnitOut2 {
        exports: Vec<(String, ExportedTy)>,   what leaves the unit
        body:    …,
    }

    ExportedTy = nominal identity (Path) + structure (arrow shape, arity)
                 — NEVER a bare Symbol, never a bare spelling as identity
```

### Identity

```
Entity = Path        // <module>.<name>, Haskell 2010 §5.5.2
```

`Path` is stable across units; `Symbol` is local and never crosses. A receiver
resolves a `Path` to ITS OWN `Symbol` on entry — one lookup, at the boundary,
once per imported name.

### What the boundary carries

| kind | crosses as |
|---|---|
| monomorphic type | `Path` + arity 0 |
| parameterized type | `Path` + arity |
| function | arrow shape: argument/result are themselves boundary types |
| class | `Path` + method list (names + arrow shapes) |
| instance | `(class Path, type Path/head)` + constraints + method bodies |

A `data`/`record`'s FIELD types are boundary types too, so `A.Pair`'s fields are
expressible without A's table.

### Where the evidence `a === a'` is produced

- Inside one unit: its own table, so `Symbol` equality is sound.
- Across units: by comparing `Path`s at the boundary, then re-minting locally.
  The caller's declared arrow is what pins the composition:
  `h : a -> b'; h = g . f` checks `f`'s result `Path` against `a`, and `g`'s
  argument `Path` against the same.

## Acceptance

One test per form, identical results on both paths.

Measured baseline on the main path:

| form | expression | today |
|---|---|---|
| nested call | `add (add 1.0 2.0) 3.0` | compiles |
| constructor | `Point { x = 1.0, y = 2.0 }` | compiles |
| constructor (colliding name) | `Pair { x = …, y = … }` with `data Pair` | **ERR `no field found`** |
| class method | `mine 3.0` under `instance Mine Double` | **ERR ambiguous `a`** |

The alt path must reproduce the first two and, for the third, must NOT
reproduce the leak: a unit that declares `Pair` reads ITS OWN fields, because
the prelude's `Pair` is a different `Path`.

**Success is not "all rows compile".** Success is: for each form, both paths
agree on the RESULT (compiles/fails and the value), and where they disagree the
alt path's answer is the one that matches GHC 9.10.3.

## Non-goals

- Replacing the main path.
- Reworking all 36k lines. The alt path is an inference-path experiment; the
  boundary payload is designed so `lower` can consume it, but reworking `lower`
  is a follow-up once the experiment reports.
- Changing `Symbol` (`u32`, `Copy`, 8 bytes — measured).

## Left to the builder

- `Path`'s representation: interned id per module plus the module's name, or a
  `(ModuleId, Symbol)` pair. Must stay cheap to compare and hash.
- Whether `TypeVarId` also becomes unit-local (argument says yes; the code's own
  comment explains why it was made global).
- How far the alt path runs before reporting: it must type enough units to build
  each of the three forms.
