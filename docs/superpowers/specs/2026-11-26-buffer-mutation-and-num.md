# Buffers are mutated, not rebuilt — `Num` for a buffer is the wrong shape

**Status:** SPECIFICATION — no implementation yet. Recorded 2026-11-26 from a
measurement session; the code is unchanged except where noted as temporary.

## The claim

A buffer is mutated in place; `Num` builds a NEW value. `instance Num
(FixedBuffer a)` therefore expresses the wrong thing: `(+)`, `(*)` and
`fromInteger` promise a fresh value, while a block's whole point is that its
samples are written where they already live.

This contradicts a rule currently written in `rill/AGENTS.md`:

> **There is no signal path.** … A **buffer is an ordinary first-class value**,
> exactly like a scalar. … Buffer arithmetic is the `Num`/`Fractional`
> **instance** for the buffer type.

That rule is not being ignored — it is being **replaced**. When this spec is
implemented, the sentence above must be rewritten, not worked around. Until
then, code that follows it is correct against the rule as it stands today.

## Measured: what removing the instance costs right now

Removing `instance Num a => Num (FixedBuffer a) where { }` from the Prelude
(`ty.rs`, beside the `Tape` instance) and running the gate:

| | failing tests |
|---|---|
| with the instance (today) | 4 (the plan's baseline + RED tests) |
| without `Num (FixedBuffer a)` | **27** |

The 23 new failures are not about `abs`:

```
two_buffers_still_multiply
arithmetic_over_a_constructed_buffer_is_element_wise
a_scalar_literal_in_buffer_arithmetic_still_works
a_double_buffer_works_end_to_end
a_literal_at_a_builtin_buffer_parameter_is_that_buffers_constant
a_buffer_negate_is_the_element_wise_inverse
…
```

So the instance is carrying `(*)`, `(+)` and `fromInteger` — the operations the
language genuinely needs for signal constants (`sine 440 0.5 0.0 * 0.5`) — not
just `abs`/`signum`, which are meaningless for a block. The instance cannot be
deleted on its own without deleting the arithmetic with it.

**Therefore the replacement must land BEFORE the removal, in one change.** A
step that removes the instance first would break 23 tests that assert real
behaviour.

## The replacement: `ST`, modelled on the existing `STArray`

rill already has the pattern this spec needs, and it works (measured:
`a_region_releases_the_instances_it_created`, `region_owns_its_state`,
`st_real`):

| element | where |
|---|---|
| `data STArray s i e` with the region phantom `s` | `types/ty.rs` |
| `data STRef s a` | `types/ty.rs` |
| `newSTRef :: a -> ST s (STRef s a)` | `types/compiler.rs` |
| `readSTRef` / `writeSTRef` / `modifySTRef` | `types/compiler.rs` |
| `runST :: (forall s. ST s a) -> a` | `types/compiler.rs` |
| `runSTArray` — freezes the mutable array into an immutable `Array` | `types/compiler.rs` |
| the phantom `s` stops an `STArray` escaping its `runST` region | enforced by the kind/scope checks |

A buffer follows the same shape:

```haskell
data Buffer s a                              -- region phantom, like STArray
newBuffer   :: Int -> ST s (Buffer s a)
readBuffer  :: Buffer s a -> Int -> ST s a
writeBuffer :: Buffer s a -> Int -> a -> ST s ()
scaleBuffer :: Buffer s a -> a -> ST s ()    -- what `* 0.5` becomes
addBuffer   :: Buffer s a -> Buffer s a -> ST s ()
fillBuffer  :: Buffer s a -> a -> ST s ()
runBuffer   :: (forall s. ST s (Buffer s a)) -> Array a   -- the freeze, like runSTArray
```

Why `ST` and not `IO` or a bare function: the region phantom is what makes
mutation SAFE without a runtime check. `scaleBuffer` cannot be called outside a
`runST` region, and the buffer cannot escape one, so a mutated block is never
observed half-written by a consumer that did not ask for it. `IO` would give the
same operations with no such guarantee.

## Why `Num` cannot simply be extended

`class Num a` requires all seven methods. For `FixedBuffer`:

| method | meaningful for a block? |
|---|---|
| `(+)`, `(-)`, `(*)` | the operations, but they build a new block |
| `fromInteger` | yes — a constant fill (`sine 440 0.5 0.0 * 0.5`'s `0.5`) |
| `negate` | yes — a phase inversion, expressible as `scaleBuffer b (-1)` |
| `abs`, `signum` | **no** |

`Num` as a class cannot express "these three are effects, those two are
pointless", so the type that needs mutation cannot be its instance. This is the
same reason GHC gives `Num` to neither lists nor arrays.

## Temporary measures to mark in code, when they appear

The spec's implementation is a later task. Anything that bridges the gap
meanwhile must be marked, in the code, as temporary — the same way this
repository already marks its transitional machinery. Concretely, when a function
is added to let existing programs keep working (a `bufferFromDouble`-style
constructor, a shim that scales a block in place, a compatibility arm in
lowering), its doc comment must open with a line of this form:

```rust
/// TEMPORARY (see docs/superpowers/specs/2026-11-26-buffer-mutation-and-num.md):
/// <what this shim does> — <what replaces it>.
```

and a matching entry belongs in `docs/superpowers/DOCS-GAPS.md` so the removal is
tracked rather than forgotten.

**No such function has been added yet.** This section exists so that the first
one carries the marker instead of becoming permanent by default.

## What this spec does NOT cover

- **`Vintage`/`Tape` buffering.** `instance Num a => Num (Tape a)` has the same
  shape question and is left alone; it is a separate decision.
- **Scalars.** `Num Int`/`Integer`/`Double` are unaffected — they are values and
  `Num` builds values, which is correct.
- **The unary-instruction split.** `abs`/`negate`/`signum` needing separate
  `Int`/`Integer`/`Double` instructions (because `I# Int#` and `IS Int#` are
  structurally identical — measured on GHC 9.10.3: `a = I# 42#`, `b = IS 42#`)
  is a DIFFERENT defect with a different fix. See the plan's Task 5.

## Order of work

1. `Buffer s a` with the region phantom; the six `foreign fn` signatures.
   This is additive: nothing is removed yet, and 23 tests keep passing.
2. Port the 23 tests to the mutating API. Each ported test stops using `Num`
   for a block; the port is what proves the API is sufficient.
3. Only when no test needs `Num (FixedBuffer a)`: remove the instance, and
   rewrite the AGENTS.md rule that currently prescribes it.
4. Remove `abs_slice`-as-a-buffer-instruction if it has no remaining caller.

Step 3 must be last: until every caller is ported, the instance is load-bearing.
