# rill-lang: GHC-representation arrays over hidden primitives

Date: 2026-12-19
Status: design draft, pending approval
Branch: `feature/rill-lang-haskell2010-conformance`

## Context

`rill-lang` currently exposes an internal flat-storage array layer as if it
were part of the language surface:

- `Data.Array` re-exports ten rill-only flat primitives
  (`arrayFromList`, `arrayBounds`, `arrayElems`, `arrayIndexFlat`,
  `arrayUpdate`, `arrayAccum`, `arrayFromAssocs`, `arraySeed`,
  `arrayFromListChecked`, `arrayFromBuffer`, `bufferFromArray`) and six ST
  effect primitives (`newArrayFlat`, `newArrayFromListFlat`, `getBounds`,
  `getElems`, `readArrayFlat`, `writeArrayFlat`, `modifyArrayFlat`).
- `Array` and `STArray` are compiler-seeded opaque `Container`/`Handle`
  shapes with a bespoke runtime `Value::Array { bounds, elems }` and a side
  table of mutable cells.
- `STArray` and `Array` therefore do not have GHC's representation, the
  primitive layer inspects/stores `bounds` and flat offsets outside the
  language, and the internal names are part of `Data.Array`'s public export
  list.

The Haskell 2010 Report (Part II, chapter 14) is normative for the public
surface (`Data.Array`/`Data.Ix`); GHC 9.10.3's `array` package
(`GHC.Arr`/`Data.Array.Base`/`GHC.Prim`) is the measurement reference for
the implementation technique. None of the flat primitives above is a
Haskell 2010 name; they must be replaced by GHC's representation and hidden
primitives.

## Goals

- `Array` and `STArray` have GHC's declaration shapes:
  ```haskell
  data Array i e = Array !i !i !Int (Array# e)
  data STArray s i e = STArray !i !i !Int (MutableArray# s e)
  ```
  written in the language's text modules (`Data.Array` and
  `RLC.Internal.ST`), with `Array# e` and `MutableArray# s e` declared as
  hidden unlifted type constructors in the compiler's primitive module.
- Hidden primitive functions mirror `GHC.Prim`'s array operations:
  `__new_array`, `__read_array`, `__write_array`, `__index_array`,
  `__unsafe_freeze_array`, `__unsafe_thaw_array`, `__sizeof_array`,
  `__sizeof_mutable_array`. They are `Decl::Foreign { body:
  ForeignBody::Primitive(op) }` declarations in `RLC.base`, unimportable
  from a program, and not re-exported by Prelude. No `#` appears in any text
  module.
- Unboxed tuples `(# ... #)` exist as runtime/compiler values
  (`Value::UnboxedTuple1/2/3`, `ValueTy::UnboxedTuple1/2/3`,
  `MaterializedValue`) but are NOT lexed or parsed: `#` stays rejected in
  source text. Rust-defined compiler modules (`RLC.prim`/`RLC.base`/
  `RLC.Internal.ST`/compiler code) build them.
- The `Data.Array`/`STArray` public surface (`array`, `listArray`, `(!)`,
  `bounds`, `elems`, `assocs`, `indices`, `accumArray`, `ixmap`, `update`,
  `accum`, `Eq`/`Ord` instances, `newArray`, `newListArray`, `readArray`,
  `writeArray`, `modifyArray`, `runST`, `runSTArray`) is written in the
  language over the hidden primitives, using `Array#`/`MutableArray#` and
  the existing `ST` monad, mirroring `GHC.Arr`/`Data.Array.Base`.
- The `FixedBuffer` bridge (`arrayFromBuffer`/`bufferFromArray`) stays an
  explicit pair of conversions, reimplemented over the new array
  representation through the hidden primitives (`__new_array` /
  `__read_array` on the array side, a buffer-sample reader on the buffer
  side), with no specialized flat array ops.
- All legacy flat array primitives, their `ValueBuiltinOp`/`ValueEffectOp`
  variants, interpreter arms, STG `Prim` variants, lowering/typing special
  cases, and their tests are removed or migrated to the new representation.
- Machine instruction set stays minimal: no specialized array instruction
  is added. The hidden primitives are ordinary function-table entries
  (`FuncKind::Prim`) in the unified operation registry.

## Non-goals

- No `#` lexing/parsing: source text cannot spell `Array#`, `MutableArray#`,
  `__new_array` (the name is compiler-only), or `(# ... #)`.
- No new `ValueTy::Prim`-style variant for `Array#`; hidden array types use
  a parameterized unlifted type constructor kind (like `State#`), built only
  in Rust.
- No `IOArray`/`MArray`/`IArray`/`ST` class hierarchy beyond what the
  standard's `Data.Array`/`Data.Ix` surface needs; `Data.Array`'s public
  API stays the chapter 14 surface already present.
- No change to the rank-N polymorphism work in progress (the general
  `ValueTy::Forall`/skolem machinery is being implemented separately); the
  array text signatures use ordinary outer `forall`/implicit variables like
  GHC's (`newArray :: Ix i => (i,i) -> e -> ST s (STArray s i e)`).

## Design

### 1. Hidden unlifted type constructors

`Array#` (arity 1) and `MutableArray#` (arity 2) are compiler-owned
`NameKind`s in the primitive module, built in Rust (their names contain `#`).
They carry `Kind { arity, unlifted: true }` so:
- they cannot appear in a lifted type-variable position;
- `List (Array# e)` and other lifted containers reject them;
- they are visible only to compiler modules (`RLC.base`, `RLC.Internal.ST`,
  `Data.Array`/`Data.Ix` through their compiler-module imports as needed).

`Array# e` and `MutableArray# s e` appear in compiler-built declarations'
`ValueTy`/`TypeExpr` (`TApp("Array#", [e])`). Since `#` cannot be written in
text, the declarations of `Array`/`STArray` fields are assembled in Rust
(`Compiler::shapes`) or use compiler-provided constructor field types, while
the rest of the `Data.Array`/`RLC.Internal.ST` text stays ordinary source.

### 2. Unboxed tuples

The primitives return GHC's unboxed-tuple shapes:
- `__new_array :: Int -> a -> State# s -> (# State# s, MutableArray# s a #)`
- `__read_array :: MutableArray# s a -> Int -> State# s -> (# State# s, a #)`
- `__write_array :: MutableArray# s a -> Int -> a -> State# s -> State# s`
- `__index_array :: Array# a -> Int -> (# a #)`
- `__unsafe_freeze_array :: MutableArray# s a -> State# s -> (# State# s, Array# a #)`
- `__unsafe_thaw_array :: Array# a -> State# s -> (# State# s, MutableArray# s a #)`
- `__sizeof_array :: Array# a -> Int`
- `__sizeof_mutable_array :: MutableArray# s a -> Int`

They are declared in `RLC.base` as `Decl::Foreign { body:
ForeignBody::Primitive(op) }` and resolved by the compiler's own modules
only. Their arities and types are converted through the same
`TypeExpr -> ValueTy` path as other builtins.

`ValueTy` gains `UnboxedTuple1(Box<ValueTy>)`, `UnboxedTuple2(Box<ValueTy>,
Box<ValueTy>)`, `UnboxedTuple3(Box<ValueTy>, Box<ValueTy>, Box<ValueTy>)`;
`Value` gains `UnboxedTuple1/2/3` holding `ArenaRef`s (or `UnboxedTuple2`
boxed refs); `MaterializedValue` gains the matching variants. All are
unlifted (never bind a type variable; `is_unlifted_ty` true; not comparable).
They are constructed only by runtime primitive results and consumed only by
compiler-built code (`case` patterns generated in Rust or by text-module
bodies where the pattern is produced by the compiler — not parsed from `#`
syntax). The lexer/parser remain untouched and continue to reject `#`.

### 3. Array representation and language surface

In `RLC.Internal.ST` (Rust-assembled shapes + text):
```haskell
data STArray s i e = STArray i i Int (MutableArray# s e)
```
In `Data.Array`:
```haskell
data Array i e = Array i i Int (Array# e)
```
Constructors/fields are compiler-built `Decl::Data` (fields' `TypeExpr`
uses compiler-internal `Array#`/`MutableArray#` names). `Array`/`STArray`
are ordinary declared data types with derived or hand-written `Eq`/`Ord`
instances in text, not opaque `Container`/`Handle` shapes.

The public operations are text definitions over the primitives:
- `array :: Ix i => (i,i) -> [(i,e)] -> Array i e` allocates with
  `__new_array n arrEleBottom`, writes associations through
  `__write_array` at `safeIndex` offsets, freezes with
  `__unsafe_freeze_array`, and wraps `Array l u n arr#`.
- `listArray` allocates `n = rangeSize b` cells and writes the prefix.
- `(!)` indexes with `__index_array` at a checked flat offset.
- `bounds`, `elems`, `assocs`, `indices`, `ixmap`, `update`, `accum`,
  `accumArray`, `Eq`/`Ord` are written over those.
- `newArray`/`newListArray`/`readArray`/`writeArray`/`modifyArray` are ST
  actions over `MutableArray#` primitives.
- `runSTArray` becomes a library wrapper over `runST` +
  `unsafeFreezeSTArray`/the `STArray` constructor's `MutableArray#`, not a
  dedicated effect primitive (per the approved rank-N spec, Task 3 keeps the
  effect arm only until this array task replaces it).
- The buffer bridge (`arrayFromBuffer`, `bufferFromArray`) is written over
  `__new_array`/`__write_array`/`__index_array` plus buffer sample
  accessors, with no flat array primitive.

### 4. Runtime and machine

The runtime's `Value::Array { bounds, elems }` and the `STArray` cell side
table are replaced by:
- `Value::ArrayHash { elems: Vec<ArenaRef> }` (boxed/lifted elements) and
  `Value::MutableArrayHash { elems: Vec<ArenaRef>, ... }` (region-owned for
  ST; frozen/thawed by refcount transfer or copy-on-freeze) — or a single
  shared representation with a mutability flag if the arena accounting is
  simpler. `Array# e` and `MutableArray# s e` values are arena values
  holding a handle to this storage.
- The eight primitives are `FuncKind::Prim` entries in the STG core
  function table, dispatched through `Prim` variants implemented in
  `backend/stg/prim.rs` (and the legacy interpreter until the old path is
  removed), with no specialized machine instruction.
- `State#` remains an ordinary erased/opaque token; unboxed-tuple results
  are allocated as `Value::UnboxedTupleN` values and projected by the
  compiler-built `case` arms.

### 5. Migration and tests

- Remove the legacy flat primitives from `ValueBuiltinOp`, `ValueEffectOp`,
  `Prim`, lowering, interpreter, STG prim, `Compiler` storage builtins,
  `Data.Array` exports, and `Data.Array` text.
- Migrate tests that call flat primitives directly (`array_storage.rs`,
  parts of `array_immutable.rs`, `ix.rs`, `array_buffer.rs`) to the public
  `Data.Array`/`STArray` surface; keep the fault/laziness/lenient-construction
  behavior pinned through the public names. Delete tests that only pinned
  the internal primitive signatures.
- Keep every existing public-surface test passing (semantics unchanged).
- Add RED tests for the new representation:
  * `Array#`/`MutableArray#` hidden names cannot be named in source text
    (`unknown identifier` / lexer rejection for `#`).
  * `Array`/`STArray` constructors/fields have GHC's shape (`bounds`,
    rangeSize cache, `Array#`/`MutableArray#` payload) observable through
    pattern matching/fields as GHC allows.
  * `__new_array` etc. are not importable/reachable from a program.
  * `runSTArray` is a library wrapper over `runST` and freezing.
  * Buffer bridge round-trips through the new array representation.
- Gate: full release gate + `rill-core` lib; compare failing-name set with
  `comm -13`.

## Resolved decisions (user-confirmed)

1. **GHC representation.** `Array` and `STArray` are declared with GHC's
   fields: `data Array i e = Array !i !i !Int (Array# e)` and
   `data STArray s i e = STArray !i !i !Int (MutableArray# s e)`.
2. **Hidden types built in Rust only.** `Array# a` and `MutableArray# s a`
   are hidden unlifted type constructors with parameters
   (`Kind { arity, unlifted: true }`); their `#`-bearing names exist only in
   Rust-defined compiler modules. `State#` keeps its current
   lifted/erased-opaque form.
3. **Unboxed tuples.** Fixed separate arities
   `ValueTy::UnboxedTuple1/2/3`, `Value::UnboxedTuple1/2/3`,
   `MaterializedValue` (components may be lifted or unlifted); not added to
   the lexer or parser (`#` stays rejected); respect the AST size ceilings
   (`Expr <= 80`, `Pattern <= 72`, `Value <= 48`).
4. **Hidden primitives.** The GHC.Prim `#`-functions are declared in
   `RLC.base` as `Decl::Foreign { body: ForeignBody::Primitive(op) }`,
   unimportable, and not re-exported by Prelude.
5. **Buffer bridge.** `arrayFromBuffer`/`bufferFromArray` go through the
   hidden primitive surface (`__new_array`/`__read_array` and the array
   primitives); no flat array primitive is kept.
6. **Fault/laziness semantics unchanged.** Lenient list construction (short
   list pads one shared lazy hole; long list truncates), out-of-range cell
   faults, and `Eq`/`Ord` over `assocs` stay exactly as pinned by the
   current public-surface tests.
