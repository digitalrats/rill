# `Expr::Ctor` — design note

**Status:** proposal, not implemented.
**Measured against:** `b150445` (gate 1641 / 30 / 1671, 0 new).

## The problem it would solve

A constructor application is the one n-ary form in the language that the AST does
NOT represent as such. `MkP 1.0 2.0` parses to `Apply(Apply(Ref MkP, 1.0), 2.0)`
— a spine of unary application nodes — and lowering re-assembles the payload by
flattening that spine and then CHECKING THE ARITY BY HAND:

```rust
// lower.rs:4136
if call_args.len() > payload.len() { /* error: expects N, got M */ }
// lower.rs:4146
if call_args.len() < payload.len() { return self.lower_under_applied(...) }
```

Two checks that a `Ctor { name, args: Vec<Expr> }` node would make
structurally impossible to get wrong: the arity would be `args.len()` by
construction, and a partial constructor application would be a distinguishable
node rather than a short spine.

`Expr::Kernel` already has exactly this shape (`Kernel { kernel, args: Vec<Expr> }`)
and this file follows its precedent wherever the two are analogous.

## What it does NOT solve — measured

**`flatten_apply` does not shrink.** Verified by inspecting all 11 call sites:

| Site | What it reads | Constructor? |
|---|---|---|
| `parser.rs:3416`, `3421` | kernel spelling | no |
| `lower.rs:3030` | name-dispatch argument list | no |
| `lower.rs:6517` | partial method application | no |
| `lower.rs:11027` | class-method container argument | no |
| `lower.rs:11203` | `map` / `tail` by position | no |
| `lower.rs:11257` | `insert` (3 arguments) | no |
| `lower.rs:11351` | payload slots — but from `call_args` | **reads a ctor, does not need the spine for it** |
| `lower.rs:13009` | rename walk | no |
| `infer.rs:7302` | name-dispatch argument list | no |
| `render.rs:525` | printing the source form | no |

So the stated motivation ("it may let us remove some `flatten_apply` uses") is
**not** borne out by measurement. If `Ctor` is worth doing, it is worth doing for
the structural arity guarantee above, not for removing spine reads.

## The placement problem — the real cost

`Ctor` must be built where the constructor's NAME and its field count are both
known. Two candidates:

### Option A — the parser tracks constructor names

`parse_program` would keep a `HashSet<String>` of constructors as it parses
`data` declarations, and build `Expr::Ctor` when a `Ref` names one.

**Defect:** Haskell 2010 §4.1.2 lets a declaration be used before it is written
in the file, and §5.2 lets a constructor come from an imported module. A
single-pass set therefore MISSES `x = MkP 1.0 2.0; data P = MkP Double Double;`
and misses every cross-module constructor. That is not a corner case — it is
ordinary Haskell.

### Option B — a pass after the module is assembled (recommended)

A walk in `desugar` (next to `curry_program`, which is already the module-wide
normalisation point) replaces `Apply(Apply(Ref MkP, a), b)` with
`Ctor { name: "MkP", args: [a, b] }` when `MkP` is a known constructor.

**Requirements it imposes:**

- the pass needs the module's `data` declarations AND its imports, so it runs
  after the module is complete — `desugar_program`, not `parse_program`;
- it must find the spine's head and its argument list, which is `flatten_apply`;
- it must NOT convert a PARTIAL application (`g = MkP 1.0`, legal and used by
  higher-order code) unless the resulting node can express "some fields
  supplied". Two sub-options:
  - **B1**: only convert when `args.len() == field count`; a partial application
    stays a spine. Simpler, and the `lower_under_applied` path keeps working.
  - **B2**: let `Ctor` carry fewer args than fields and give it the arity
    machinery. More uniform, more code.

B1 is recommended: a partial constructor application is a FUNCTION VALUE
(Haskell 2010 §4.2.1), not a construction, so it is not the same node.

## Shape

```rust
/// A CONSTRUCTOR application: `MkP a b`.
///
/// The n-ary form beside `Kernel` and `Tuple`. A constructor's payload is a
/// fixed field list applied in ONE step, so the arity is the TYPE's (`args`),
/// not a length check a pass has to remember.
Ctor {
    /// The constructor's name, as the registry knows it.
    name: String,
    /// The payload, in declared field order.
    args: Vec<Expr>,
    span: Span,
},
```

## Cost — measured

- **8 exhaustive `match Expr` sites** would fail to compile and name themselves
  (no wildcard arm): `ast.rs:685`, `desugar.rs:616`, `lower.rs:10155`,
  `reduce.rs:376`, `infer.rs:1832`, `ty.rs:6151`, `ty.rs:7234`, `ty.rs:8132`.
  That is the guided part of the work.
- **42 `Expr::Kernel` arms** exist today; `Ctor` would need a comparable set,
  because every pass that understands a Kernel understands a payload list.
- **13 sites** in `lower.rs` currently ask `sum_ctor(name)` / `newtype_of_ctor`
  and would need to accept BOTH shapes (a `Ctor` node, and a `Ref` for the bare
  constructor-as-value case).
- **A third n-ary form** joins `Kernel` and `Tuple`. `curry_expr` must stop
  converting a `Ctor` spine (it would not see one, since the pass runs after it,
  but the ORDER between `curry_program` and the ctor pass becomes load-bearing).

## Question 1 (phase order) — SETTLED by measurement

**A single-pass parser CANNOT know the constructors.** Measured:

```
x = MkP 1.0 2.0;          -- use BEFORE the declaration
data P = MkP Double Double;
main = write (Just "") stdout;
```

→ **ACCEPTED** (Haskell 2010 §4.1.2 allows a declaration to follow its use).

So Option A is disproved, not merely discouraged: the parser would have to defer,
and a deferred decision is a second pass under another name. The pass therefore
lives in `desugar_program` (Option B), after the module's declarations are
collected.

This also means the IR a user sees before that pass is still a spine — measured
`x = MkP 1.0 2.0` parses to `A(A(MkP 1.0) 2.0)` — so the pass must
`flatten_apply` and rebuild, which is why it cannot run BEFORE `curry_program`
without also handling the parser's wide nodes.

## Question 2 (should `Tuple` fold in?) — measured, does NOT

`Expr::Tuple` is already its own n-ary node and lowers through
`tuple_name(items.len())` (`lower.rs:5705`), i.e. it is the COMPILER's spelling of
a `Tuple2`/`Tuple3` constructor, materialised at lowering rather than in the AST.
Folding it into `Ctor` would create two representations of one construct — exactly
the defect `ty.rs` warns against for the dictionary/`ValueFrom*` pair
("Any implementation that keeps them alongside … would be two representations of
one concept"). `Tuple` stays; `Ctor` covers NAMED constructors only.

## What is honestly uncertain

1. **Whether `Ctor` should absorb the `Tuple2` ctor that `record_of_field` and the
   tuple machinery synthesise** (`compiler.rs:169-182` seeds each tuple arity as a
   real constructor whose type name and constructor name are the SAME string).
   That seeding is what OD-129 records as a defect (a user `data Tuple2` breaks
   the compiler's own `do` desugaring). `Ctor` does not fix it and does not worsen
   it, but the two touch the same strings.
2. **What a bare `Ref MkP` in value position becomes.** It is legal and common
   (`map Just xs`); today it lowers to a synthesised curried λ. `Ctor` should NOT
   capture it (a reference is not a construction), so `lower_value_ref_inner`'s
   constructor arm stays as it is — worth stating explicitly so a future reader
   does not "unify" the two.

## Recommendation

**Do not implement it yet.** The measured benefit is two arity checks that the
`data` declaration already defines (`fields.len()`), while the cost is a new AST
variant across 10 files, a new pass whose placement is forced into `desugar`, and
a third n-ary form beside `Kernel` and `Tuple`.

The higher-value work in this area is the one already planned:
`docs/superpowers/plans/2026-11-14-application-paths-unification.md` — folding the
six application paths into one driver. That removes duplication from 445 lines of
lowering, which is a larger and more measurable defect than constructor arity.

**If it IS wanted**, the shape is now settled and the work is bounded:

1. Add the variant (`Ctor { name, args: Vec<Expr>, span }`).
2. Fix the 8 exhaustive matches the compiler names:
   `ast.rs:685`, `desugar.rs:616`, `lower.rs:10155`, `reduce.rs:376`,
   `infer.rs:1832`, `ty.rs:6151`, `ty.rs:7234`, `ty.rs:8132`.
3. Write the pass in `desugar_program`, AFTER the module is assembled, converting
   a spine to `Ctor` only when `args.len()` equals the field count (B1) — a
   partial application stays a spine, because it is a function value.
4. Teach the 13 `sum_ctor`/`newtype_of_ctor` sites in `lower.rs` to accept both
   shapes, deleting the two arity checks at `lower.rs:4136` and `:4146`.
5. Gate after each file. A behaviour change in any of the 1641 passing tests means
   step 3 converted something it should not have.
