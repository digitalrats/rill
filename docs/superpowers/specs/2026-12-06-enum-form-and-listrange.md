# `Enum` in the Report's exact shape; `ListRange` deleted

**Status:** IMPLEMENTED (partly). `Enum`'s shape and defaults landed; `Integral`'s
reshape and `ListRange`'s deletion did NOT. Recorded 2026-12-06 from a
measurement session.

## Intent

Two coupled decisions:

1. **Class shape follows Haskell 2010 §9 exactly.** `Integral` and `Enum` are to
   match the Report's declaration, including every method and the classes'
   superclasses.
2. **`ListRange` is deleted, not used.** It is a debt: a kernel that
   materialises a list whose length is known only at run time. It exists to put
   back into `Strict` the unbounded structure that `Strict` is defined not to
   have.

The second decision is the harder one and it is what makes the first non-trivial:
the Report's `Enum` defaults are written over lists, and the Report's `Integral`
defaults need `quotRem`/`divMod`.

## The why (the partner's words, recorded)

- "The form of the class must be brought into exact correspondence with the
  standard."
- "Lists are not needed in Strict at all. The problem is allocating an unbounded
  data structure in hard-RT."
- "`ListRange` is a hack to get around Strict's restrictions, but it should be
  deleted rather than used, because it is an attempt to return infinite
  recursive structures to Strict, where they should not exist."
- "No body ⇒ honest error on call" is the right `Strict` behaviour for
  `enumFrom*` (agreed in conversation).

## Measured facts this design rests on

All measured in this session; each is a probe, not a reading.

| probe | result |
|---|---|
| recursive `enumTo lo hi = if lo > hi then [] else cons lo (enumTo (lo+1) hi)` | **Complete: compiles. Strict: `recursive function call: enumTo calls itself`** |
| list literal, `cons`, `map`, `length` | work in **both** modes |
| `succ`, `toEnum`, `fromEnum` at `Int` | work in **both** modes |
| `enumFromTo` / `enumFrom` / `enumFromThen` at `Int` | **fail in both**: `no instance of Enum for type` |
| `[1..3]` | parse error: no `[n..]` in the lexer |
| a language-level `error`/fault primitive | **absent** |
| a class method returning `(a, a)` | compiles |
| a class default calling another method (same class or superclass) | compiles |
| an instance with no method bodies, inheriting all defaults | compiles |
| `class C a where { p, q :: a -> a -> a }` (two names, one signature) | **parse error** |
| `where (q, r) = …` / `let (q, r) = … in` (pattern binding) | **parse error** |
| `qr@(q, r)` (as-pattern) | **parse error** |
| GHC: `instance Enum` with only `toEnum`/`fromEnum` | the four `enumFrom*` **defaults** produce the right list |
| GHC: `enumFromTo @Integer` in Core | `$fEnumInteger` — an INSTANCE body; no `$dmenumFromTo` |
| GHC: `enumFromTo @Integer` value | equals `map toInteger (enumFromTo @Int …)` |
| GHC `:i Integral` | `class (Real a, Enum a)`, 7 methods, `MINIMAL quotRem, toInteger` |
| Report §9 `Real` | one method `toRational`, `MINIMAL toRational` |
| rill `instance Real Int where { }` | **empty** → `Real` has no dictionary → `Integral` falls with it |
| `ListRange` in the runtime | builds the whole list up front via `take_buf(n)`, bounded by free arena slots |
| `Value::Cons` | a dedicated LAZY variant: "the tail is a thunk, which is what makes an infinite list representable" |

## The core observation

Haskell's `Enum` fuses two unrelated things:

- **successor/predecessor and conversions** — `succ`, `pred`, `toEnum`,
  `fromEnum`. No allocation. Already work in `Strict`.
- **enumeration** — `enumFrom`, `enumFromThen`, `enumFromTo`, `enumFromThenTo`.
  These RETURN `[a]`: they ALLOCATE A LIST. Two of them (`enumFrom`,
  `enumFromThen`) are INFINITE by definition.

`enumFromTo` and `enumFrom` sit in one class but have opposite requirements:
finite length versus infinite. That is why `ListRange` appears to be needed —
it is a way to satisfy the finite ones without recursion. Deleting it exposes
the real split.

The Report says so itself, in §9's preamble: "the default method for `enumFrom`
in class `Enum` will not work properly for types whose range exceeds that of
`Int`."

## The shape to implement

### `Enum` — form exactly Report §9

```haskell
class Enum a where {
    succ, pred       :: a -> a;
    toEnum           :: Int -> a;
    fromEnum         :: a -> Int;
    enumFrom         :: a -> [a];
    enumFromThen     :: a -> a -> [a];
    enumFromTo       :: a -> a -> [a];
    enumFromThenTo   :: a -> a -> a -> [a];

    succ x       = toEnum (fromEnum x + 1);      -- already present, works
    pred x       = toEnum (fromEnum x - 1);      -- already present, works
    enumFrom x   = …;                            -- see "defaults" below
    enumFromTo x y = …;
    enumFromThen x y = …;
    enumFromThenTo x y z = …;
}
```

The four `enumFrom*` defaults cannot be copied verbatim: the Report writes them
as `map toEnum [fromEnum x ..]`, and `[n..]` does not exist. They are expressed
recursively instead, which is the SAME function (measured on GHC: the
`Integer` instance's `enumFromTo` equals the `Int`-conversion form).

### `Integral` — form exactly Report §9

```haskell
class (Real a, Enum a) => Integral a where {
    quot, rem        :: a -> a -> a;
    div, mod         :: a -> a -> a;
    quotRem, divMod  :: a -> a -> (a, a);
    toInteger        :: a -> Integer;
}
```

### `Real` — bodies, not shape

The shape is already right; the instances are empty. `Real` requires
`toRational`, and with no `default` declarations an empty instance has no body
at all. Report §9 gives no default for `toRational`, so every instance must
supply it: `toRational x = Ratio { __ratioNum = x, __ratioDen = 1 }` for the
integer leaves.

## The decisions

### 1. `Strict` and `Complete` differ by METHOD AVAILABILITY for `enumFrom*`

This is the one place the two modes will differ in something other than
evaluation policy, and it is deliberate.

- `Complete`: `enumFrom*` have bodies, written recursively. No kernel, no
  `ListRange`.
- `Strict`: `enumFrom*` have **no body**. A call reports an honest error naming
  the method and saying a list of run-time length cannot be built under the
  hard-RT contract.

**Why not "just don't declare them in Strict"?** Because the class shape would
then differ between modes, and the requirement is exact correspondence with the
Report. The METHODS exist in both modes; only their BODIES do in `Complete`.

**Why an error at call, not at compile?** `succ`/`pred` share the class and must
keep working in `Strict`. Removing the whole class is not possible; removing
four methods from the class breaks the shape; and rejecting the DECLARATION
would make `Enum` undeclarable in `Strict`. The call site is the first place
where the impossible operation is actually requested.

**Consequence to accept:** a user cannot write their own `enumFromTo` instance
body in `Strict` either — that body would have to build a list of run-time
length, which is exactly what the contract forbids. This is consistent, but it
must be stated in the error and in the docs.

### 2. `Data.Ix.range` becomes `Complete`-only; the rest of `Data.Ix` stays

`range :: (i, i) -> [i]` has the same problem. `rangeSize`, `index`, `inRange`
do not: they return `Int`/`Bool`, allocate nothing, and keep working in
`Strict`.

### 3. `ListRange` is deleted

The kernel variant, its IR op, its `builtin op name`, its lowerer arm, and the
`Data.Ix` bodies that call it all go. The tests that exercise `range` move to
`Complete`; the `rangeSize`/`index`/`inRange` tests stay in `Strict`.

### 4. `Integral` defaults need pattern bindings — this is the blocker

The Report's five defaults are all of the form:

```haskell
n `quot` d = q  where (q, r) = quotRem n d
```

A pattern binding in a `where` (and in a `let`) is **not parseable today**
(measured). That is a language gap, not a Prelude gap. Two honest options, and
the choice belongs to the partner:

- **(a)** implement pattern bindings in bindings (`where (q,r) = …`, `let (q,r) = …`).
  Then the defaults are the Report's verbatim, and `Integral`'s form is exact.
- **(b)** give the defaults a `case` body instead
  (`quot n d = case quotRem n d of { (q, r) -> q; }`), which parses today.
  The class shape is exact; the default's SPELLING differs from the Report's
  while its meaning does not.

The design recommends **(b) now, (a) as a separate item**: (b) unblocks
`Integral` without touching the parser, and (a) is a conformance gap in its own
right that should be recorded rather than smuggled in.

### 5. `class C a where { p, q :: … }` (several names, one signature)

Measured: parse error. The Report writes `quot, rem :: a -> a -> a`. This is a
SECOND parser gap, independent of `Integral`'s defaults. The class shape can be
written one-name-per-signature (already legal and used throughout the Prelude),
which is semantically identical. The multi-name form is recorded as a gap and
not required for this work.

## Non-goals

- Adding `[n..]` range syntax to the lexer.
- Removing lists from `Strict` wholesale. The partner's decision was about
  `ListRange` and unbounded allocation; list LITERALS that fit the arena work
  today and are not touched.
- `Bounded`, `Floating`, `RealFrac`, `RealFloat`.
- `Data.Array`.

## Anti-goals (what would make this a failure even if it compiles)

- Keeping `ListRange` under another name.
- Expressing any `enumFrom*` default through a kernel/list-generating primitive.
- Making `Strict` and `Complete` differ in the SHAPE of a class.
- Papering over the `Integral` pattern-binding gap by writing `Integral`'s
  defaults in a shape the Report does not use AND calling that "exact
  correspondence".

## What is left to the builder

The order, the test rewrites, and whether (4) is done before or after (1)–(3).
The measured baseline for this work is the gate at **11 failing, 0 regressions,
56/56 complete**; the work must not add a name to that set without recording
why.

## Open items recorded separately

- Pattern bindings in `where`/`let` (OD-169's blocker for verbatim defaults).
- `class C a where { p, q :: sig }` multi-name signatures.
- `realToFrac`/`fromIntegral` remain absent (OD-163).


## What was implemented, and what changed against this design

**Implemented**

- `Enum`'s four `enumFrom*` now HAVE the Report's defaults, written recursively
  (`enumFromTo x y = if fromEnum x > fromEnum y then [] else x : enumFromTo (succ x) y`)
  instead of over `[fromEnum x ..]`. MEASURED: a PRELUDE instance supplying only
  `toEnum`/`fromEnum` answers `enumFromTo (MkT 0) (MkT 4)` = `5`.
- A recursive class default compiles and runs in `Complete` (the compiler
  previously overflowed — OD-173).
- Recursive methods are refused in `Realtime` at EVERY level by the ONE call
  graph check (OD-172). This replaces the design's "the four `enumFrom*` have no
  body in `Strict`" — the method EXISTS with a body in both modes; the
  RESTRICTION is the call-graph analysis, not a missing body.

**Changed against the design**

- The design said `Strict` would give an "honest error at the call". The
  partner's rule is stronger and simpler: `Realtime` is a DAG, recursion is
  forbidden at every level, and a METHOD is an ordinary function. So the
  diagnostic is the call-graph one (`recursive method call: … calls itself`),
  raised before lowering, and NO new `DictSlot` variant is needed.
- `enumerate the mode names`: this session renamed `Strict` to `Realtime` and
  made `Complete` (Haskell 2010) the DEFAULT. `{-# MODE strict #-}` is now a
  compile error naming `realtime`.

**Still open**

- `Integral`'s Report shape (`quotRem`/`divMod`, defaults over `quotRem`) —
  needs pattern bindings in `where`/`let` (measured: parse error) or a `case`
  spelling.
- `Data.Ix.range` still uses `ListRange`; OD-171.


## Layout: the §10.3 pass (same session, same design)

While implementing the `Integral` defaults, the Report's own spelling
(`n \`quot\` d = q where (q, r) = quotRem n d`) turned out to be UNPARSEABLE,
and the cause was not the pattern form: layout was applied inline at every block
parser (`parse_where_block`, `parse_do_block`, the `case` arms, the `data`
payload) with a `layout_col`, PLUS a `type_layout_col` with no Report
counterpart.

Layout is now ONE pass, `src/layout.rs`:

- `{n}` inserted after `where`/`let`/`do`/`of` and at the start of a module body;
- `;` at the block's column, `}` when a line is shallower;
- ONE stack whose entries say what each open brace IS
  (`Implicit(n, is_let)` / `ExplicitLayout` / `Record`), so record braces
  (`data R = R { x :: Int }`) and layout braces cannot be confused — the bug that
  made the `}` of a record pop the module context;
- `in` closes the `let` block it belongs to, not the innermost one.

The parser consumes a layout-free stream and no longer knows a column.
`type_layout_col`, `layout_col`, `cur_col`, `at_line_start`, `layout_closes` and
`layout_continues` are deleted. Verified end to end (all `Mode::Complete`):
layout `do` with a `let` group, layout `where`, `let (q, r) = e in`, a type
signature continued on a deeper line, and a layout `class`/`instance` body.

A recursive class default — the shape `enumFromTo` needs — also compiles now:
`reserve_fragment` publishes every dictionary slot BEFORE any body compiles, so a
body can reach its own method and its siblings.
