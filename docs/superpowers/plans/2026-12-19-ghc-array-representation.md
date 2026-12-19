# GHC-Representation Arrays Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the legacy flat-array primitives (`arrayFromList`, `arrayIndexFlat`, `arrayUpdate`, `arrayAccum`, `arrayFromAssocs`, `arraySeed`, `arrayFromListChecked`, `arrayBounds`, `arrayElems`, `newArrayFlat`, `readArrayFlat`, `writeArrayFlat`, `modifyArrayFlat`, `getBounds`, `getElems`, `newArrayFromListFlat`, `ArrayFromBuffer`/`BufferFromArray` flat ops) with GHC's array representation (`Array`/`STArray` over `Array#`/`MutableArray#`), unboxed tuples, and eight hidden `__`-function primitives; write the public `Data.Array`/`STArray` surface in the language over them.

**Architecture:** `Array#` (arity 1) and `MutableArray#` (arity 2) become hidden unlifted type constructors in the compiler's primitive module, built only in Rust. `ValueTy`/`Value`/`MaterializedValue` gain fixed arity-1/2/3 unboxed tuples (built only by compiler modules; `#` stays rejected by the lexer/parser). `Array` and `STArray` become ordinary declared data types in text modules with GHC's fields `!i !i !Int (Array# e)` / `!i !i !Int (MutableArray# s e)`. Eight hidden primitives in `RLC.base` (`Decl::Foreign { body: ForeignBody::Primitive(op) }`) are the only array operations; the `Data.Array`/`STArray` surface is language definitions over them. The legacy flat primitives and their interpreter/lowering/STG arms are deleted.

**Tech Stack:** Rust (`rill-lang`), existing type checker/lowering/interpreter and STG backend; tests under `rill-lang/src/tests/`.

**Spec:** `docs/superpowers/specs/2026-12-19-ghc-array-representation-design.md`

## Global Constraints

- Haskell 2010 Report normative; GHC 9.10.3 measurement only; libraries (Part II) are standard.
- `#` forbidden in source text; no `#` names in text modules; unboxed tuples not added to lexer/parser; lexer stays rejecting `#`.
- Hidden `__`-function role for GHC.Prim `#`-functions: declared in `RLC.base` as `Decl::Foreign { body: ForeignBody::Primitive(op) }`, unimportable, not re-exported by Prelude.
- Preserve minimal instruction set: no specialized array machine ops; arrays over hidden `__`-functions + unboxed tuples.
- Preserve AST size ceilings (`Expr <= 80`, `Pattern <= 72`, `Value <= 48`).
- No `unsafe`; no blanket `#[allow(...)]`; docs/comments English.
- Every real divergence = RED test; never `#[ignore]`.
- Gate: `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast --lib`; `cargo test -p rill-core --lib`; `cargo fmt`; failing-name SET comparison via `comm -13`.
- Never `git checkout/restore <file>`; restore via `git show HEAD:<file>` or `/tmp/opencode` copy.
- Probe files `rill-lang/src/tests/zz_*.rs` deleted before commit.

## Review Focus

- Unboxed tuple values (`ValueTy::UnboxedTuple1/2/3`, `Value::UnboxedTuple1/2/3`, `MaterializedValue`) are unlifted, non-bindable by type variables, non-comparable, and built only in compiler/Rust code; no text spelling.
- `Array#`/`MutableArray#` kinds are `unlifted: true`, hidden (unimportable), and their values are region-owned for ST with freeze/thaw by refcount transfer or copy as designed.
- `Array`/`STArray` have GHC's exact fields (`!i !i !Int (Array# e)` / `!i !i !Int (MutableArray# s e)`) and constructors; public surface is language text.
- Legacy flat primitives are fully removed (enum variants, interpreter arms, STG prims, lowering/typing special cases, `Compiler` storage builtins, `Data.Array` exports/text, tests migrated or deleted).
- All public-surface tests keep passing: `array`, `listArray`, `(!)`, `bounds`, `elems`, `assocs`, `indices`, `accumArray`, `ixmap`, `update`, `accum`, `Eq`/`Ord`, lenient list construction (short pads with shared lazy hole, long truncates), out-of-range cell faults, `newArray`/`newListArray`/`readArray`/`writeArray`/`modifyArray`, `runSTArray`, buffer bridge round-trip.

---

### Task 1: Hidden unlifted `Array#`/`MutableArray#` types and unboxed tuple values

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`ValueTy` unboxed tuple variants, `Kind`/kind registry for `Array#`/`MutableArray#`, `is_unlifted_ty`, `type_spelling_named`, `is_comparable_vty`, `value_type_key`, `resolve_value`, `kind_rank`, `validate_type_expr`)
- Modify: `rill-lang/src/types/compiler.rs` (`Compiler::kinds`/`scalar_kinds`/`is_unlifted_primitive` for `Array#`/`MutableArray#`; shapes where needed)
- Modify: `rill-lang/src/types/unify.rs` (unboxed tuple unification arms)
- Modify: `rill-lang/src/types/boundary.rs` (`BoundTy` variants)
- Modify: `rill-lang/src/arena.rs` (`Value::UnboxedTuple1/2/3`, size test)
- Modify: `rill-lang/src/backend/stg/materialize.rs` (`MaterializedValue` variants)
- Modify: `rill-lang/src/types/infer.rs`/`lower.rs`/`dicts.rs` (structural arms)
- Test: `rill-lang/src/tests/array_hash.rs` (new module, registered in `tests/mod.rs`)

**Interfaces:**
- Consumes: existing `ValueTy`, `Kind`, `Value`, `MaterializedValue`.
- Produces:
  ```rust
  // ValueTy gains
  UnboxedTuple1(Box<ValueTy>),
  UnboxedTuple2(Box<ValueTy>, Box<ValueTy>),
  UnboxedTuple3(Box<ValueTy>, Box<ValueTy>, Box<ValueTy>),
  // Value gains (ArenaRef fields)
  UnboxedTuple1(ArenaRef),
  UnboxedTuple2(ArenaRef, ArenaRef),
  UnboxedTuple3(ArenaRef, ArenaRef, ArenaRef),
  ```
  and hidden kinds `Array#` (arity 1, unlifted) and `MutableArray#` (arity 2, unlifted) in the primitive module.

- [ ] **Step 1: Write failing tests** in `array_hash.rs`:
  - `hash_names_are_not_writable_in_source`: `x :: Array# Int; x = x; probe = 0.0;` fails (lexer rejects `#` or unknown identifier); `x :: MutableArray# Int Int` fails.
  - `unboxed_tuple_values_round_trip_in_rust`: build `ValueTy::UnboxedTuple2(Int#, Double#)` and `Value::UnboxedTuple2` in Rust tests; check unlifted (not bindable by a type variable), non-comparable, materialization.
  - `hash_kinds_are_unlifted_and_hidden`: env query shows `Array#`/`MutableArray#` kinds `unlifted: true`, arity 1/2, and a program cannot import/resolve them.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement** the variants, kind entries, unify/boundary/materialize/lower/infer arms, and `Compiler` hidden type names.
- [ ] **Step 4: Run tests + `cargo check`; commit.**
```bash
git add rill-lang/src/types/ty.rs rill-lang/src/types/compiler.rs rill-lang/src/types/unify.rs rill-lang/src/types/boundary.rs rill-lang/src/arena.rs rill-lang/src/backend/stg/materialize.rs rill-lang/src/types/infer.rs rill-lang/src/lower.rs rill-lang/src/dicts.rs rill-lang/src/tests/array_hash.rs rill-lang/src/tests/mod.rs
git commit -m "feat(rill-lang): add hidden Array#/MutableArray# kinds and unboxed tuple values"
```

---

### Task 2: Hidden array primitives (`__new_array` … `__sizeof_mutable_array`)

**Files:**
- Modify: `rill-lang/src/ir.rs` (`ValueBuiltinOp` variants for the eight primitives or a new unified op entry)
- Modify: `rill-lang/src/types/compiler.rs` (`Decl::Foreign` declarations in `RLC.base` with `ForeignBody::Primitive(op)`, unimportable from programs)
- Modify: `rill-lang/src/backend/interp.rs` and `rill-lang/src/backend/stg/{ir.rs,prim.rs}` (implement the eight ops over `Value::MutableArray#`/`Array#` storage)
- Modify: `rill-lang/src/arena.rs` (array storage variants for `Array#`/`MutableArray#`, region ownership)
- Modify: `rill-lang/src/lower.rs` (primitive call lowering, unboxed tuple construction/projection)
- Test: `rill-lang/src/tests/array_hash.rs`

**Interfaces:**
- Produces `Decl::Foreign` entries in `RLC.base`:
  ```haskell
  -- in Rust TypeExpr terms (never source text):
  __new_array            :: Int -> a -> State# s -> UnboxedTuple2(State# s, MutableArray# s a)
  __read_array           :: MutableArray# s a -> Int -> State# s -> UnboxedTuple2(State# s, a)
  __write_array          :: MutableArray# s a -> Int -> a -> State# s -> State# s
  __index_array          :: Array# a -> Int -> UnboxedTuple1(a)
  __unsafe_freeze_array  :: MutableArray# s a -> State# s -> UnboxedTuple2(State# s, Array# a)
  __unsafe_thaw_array    :: Array# a -> State# s -> UnboxedTuple2(State# s, MutableArray# s a)
  __sizeof_array         :: Array# a -> Int
  __sizeof_mutable_array :: MutableArray# s a -> Int
  ```
- [ ] **Step 1: Failing tests**: a Rust-built module (in tests) using the primitives through `Decl::Foreign` bodies works; a program cannot name `__new_array`; out-of-range read/write faults cleanly; freeze/thaw semantics; region release.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement** primitives in interpreter and STG runtime, lowering/unboxed-tuple handling; add region ownership for mutable storage.
- [ ] **Step 4: Run tests + gate; commit.**

---

### Task 3: GHC-shape `Array`/`STArray` declarations and text `Data.Array` surface

**Files:**
- Modify: `rill-lang/src/types/compiler.rs` (replace `Array`/`STArray` opaque shapes with GHC `Decl::Data` shapes whose fields name `Array#`/`MutableArray#`)
- Modify: `rill-lang/src/types/ty.rs` (`DATA_ARRAY`, `RLC.Internal.ST` text: GHC surface over primitives; remove all flat primitive exports and calls)
- Modify: `rill-lang/src/lower.rs`/`infer.rs` (remove old array special cases; adapt `array_type_args` etc. to declared `Array`)
- Test: `rill-lang/src/tests/array_hash.rs`, migrate `rill-lang/src/tests/{array_storage,array_immutable,ix,st_array,array_buffer}.rs`

**Interfaces:**
- Produces text `Data.Array`/`STArray` definitions:
  `array`, `listArray`, `(!)`, `bounds`, `elems`, `assocs`, `indices`, `accumArray`, `ixmap`, `update`, `accum`, `Eq`/`Ord (Array i e)`, `newArray`, `newListArray`, `readArray`, `writeArray`, `modifyArray`, `runSTArray` (library wrapper over `runST` + freeze), buffer bridge.
- [ ] **Step 1: Failing tests**: existing public-surface tests plus new ones for constructor shape (`Array l u n arr#` pattern match / fields), `runSTArray` as library wrapper, no flat primitives reachable.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement** declarations and text; remove legacy flat ops from `ValueBuiltinOp`/`ValueEffectOp`/`Prim`/interpreter/lowering/`Compiler` storage builtins and `Data.Array` exports; migrate tests.
- [ ] **Step 4: Run targeted tests; commit.**

---

### Task 4: Buffer bridge over the new representation and full cleanup

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`Data.Array` bridge text), `rill-lang/src/types/compiler.rs`, `rill-lang/src/backend/interp.rs`, `rill-lang/src/backend/stg/prim.rs`
- Modify tests: `rill-lang/src/tests/array_buffer.rs`, `ix.rs`, `array_immutable.rs`
- Docs: update `docs/superpowers/specs/2026-12-19-ghc-array-representation-design.md` status and `docs/superpowers/DOCS-NON-STANDARD.md`/`DOCS-GAPS.md` rows about flat array primitives.

**Interfaces:**
- Produces `arrayFromBuffer`/`bufferFromArray` over the new array primitives (no flat array ops), with the same round-trip/fault semantics.
- [ ] **Step 1: Failing tests** for bridge round-trip/faults through new representation.
- [ ] **Step 2: Run tests — fail.**
- [ ] **Step 3: Implement** bridge; delete remaining legacy flat array ops and dead code; update docs/OD notes.
- [ ] **Step 4: Full gate + `rill-core` lib + `cargo fmt`; compare failing-name set via `comm -13`; commit.**
