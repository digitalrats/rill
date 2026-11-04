# rill-lang: `bufferFromDouble` and the removal of the buffer argument exemption (OD-69)

> **Status:** Measured and specified; NOT implemented.
> **Date:** 2026-11-04
> **Registry:** `OD-69` in `docs/superpowers/DOCS-GAPS.md`.
> **Decision source:** the user — "Для буферов не должно быть исключений.
> Нужен конструктор `Double -> Buffer`. Неявные преобразования недопустимы."
> Naming: local convention is `<target>From<source>` (`arrayFromBuffer`,
> `bufferFromArray`, `arrayFromAssocs` — all present in the prelude and all
> Haskell-shaped). `mkBuffer` would introduce the ONLY `mk` in the tree.

---

## 1. The rule this restores

rill's own conformance rule says a buffer is an ordinary first-class value:

> A buffer is an ordinary value. It participates in `Eq`, `Ord`, `Num`,
> `Fractional`, `Show`, `Semigroup` — the **same** classes, through
> **instances**, exactly like `Int` or `Double`. Do not introduce a
> buffer-specific class, a buffer-specific operator, a buffer branch in operator
> lowering, or a marker that routes buffers around the class system.

An ordinary value does not coerce to and from a scalar. `Double` does not become
`Int` implicitly, `Int` does not become `String`, and a user type does not become
anything. `Double → FixedBuffer Double` must therefore be an explicit
CONSTRUCTOR, exactly like `Ratio`'s `:%` (and like `bufferFromArray`, which
already exists for the array case).

---

## 2. What is exempt today — measured

`def_arg_widens_to` (`src/types/infer.rs:10201`):

```rust
match (formal, actual) {
    (ValueTy::Buffer(_), _) => true,
    (ValueTy::Double | ValueTy::Int, ValueTy::Buffer(_)) => true,
    _ => false,
}
```

Both arms are wrong, and they are wrong in OPPOSITE directions:

| # | Shape | Arm | Measured |
|---|---|---|---|
| 1 | a `Double` argument into a `FixedBuffer Double` parameter | `(Buffer(_), _)` | **ACCEPT** (literal `0.5` AND a bound `x :: Double`) |
| 2 | a `Buffer` argument into a scalar parameter | `(Double \| Int, Buffer(_))` | **ACCEPT** |
| 3 | `osc * gain` where `osc :: Buffer`, `gain :: Double` (bound) | `(Double, Buffer(_))` | **ACCEPT** |
| 4 | `osc * 0.5` (a LITERAL scalar) | `(Double, Buffer(_))` | **ACCEPT** |
| 5 | `a * b`, both `Buffer` | ordinary `Num` instance | **ACCEPT** — legitimate, must stay |

Control that must NOT change: a user type does not get this treatment —
`MyB * boundDouble` where `instance Num MyB` is already a type error
(`argument 1 of 'f' has type Double, but the parameter has type MyB`).

Row 4 is the subtle one. It is *not* the same exemption: a literal is
`fromInteger`/`fromRational`-polymorphic, so `x * 1` at a `Num` type is
legitimate Haskell and GHC accepts it. Rows 1–3 are the exemption; row 4 must
keep working through the ORDINARY polymorphism once the literal has a buffer
instance to land on.

---

## 3. The constructor

### 3.1 Signature

```
bufferFromDouble :: Double -> FixedBuffer Double
```

Sibling of the existing `bufferFromArray :: Array i Double -> Buffer`
(`src/types/ty.rs:2604`). Both are `builtin_sigs` entries, so both are ordinary
named functions in a program — no operator, no class, no special syntax.

### 3.2 Semantics

Fill every live sample of the block with the scalar — the whole-buffer constant
behaviour `ValueBufferConst` already performs at run time
(`src/backend/interp.rs:2831`). So the runtime side already exists; what is new
is a NAME for it and a TYPE for it.

### 3.3 Why not a class method

A `Double -> FixedBuffer Double` conversion could be spelled as a class
(`class ToBuffer a where toBuffer :: a -> FixedBuffer a`), but that is a
buffer-specific class — forbidden by §1. A constructor is the Haskell 2010 shape
for building a value (`Just`, `:%`, `I#`), and `bufferFromArray` already sets the
precedent for the array case.

---

## 4. Migration

| Step | Work | Gate |
|---|---|---|
| **1** | Add `bufferFromDouble` to `builtin_sigs` with the §3.1 signature; no lowering change (the instruction exists). | no new failures |
| **2** | Make row 1 an ERROR: `(Buffer(_), ValueTy::Double)` stops widening. `g :: FixedBuffer Double -> …; g 0.5` becomes a type error naming both types. | expect failures; each must be FIXED by writing `bufferFromDouble` at the call site, not by restoring the exemption |
| **3** | Make row 3 an ERROR: `(ValueTy::Double, Buffer(_))` stops widening. `osc * gain` becomes a type error; the fix is `osc * bufferFromDouble gain`. | same |
| **4** | Audit row 4: a scalar LITERAL in buffer arithmetic must still work, through ordinary `Num (FixedBuffer Double)` polymorphism, not through the removed arm. | row 4 must stay ACCEPT |
| **5** | Remove the now-dead `_ => false` arms and the whole `def_arg_widens_to` helper if both arms are gone. | `grep` proves it is gone |

**Rows 2 and 3 are the same arm** (`(Double | Int, Buffer(_))`), so step 3
removes both at once: a `Buffer` argument into a scalar parameter becomes an
error too. That is the honest reading of "no implicit conversions" — the
direction must not matter.

---

## 5. Expected blast radius, measured

The exemption is heavily used: **20 test files** exercise buffer arithmetic, and
2 tests depend on it outright:
- `types::infer::tests::function_with_params_is_not_caf`
- `caf_free_variables::user_function_captures_shared_free_variable`

Those are the tests to convert FIRST (they encode the old behaviour, and per the
project rule a test that encodes a divergence is corrected, not preserved).

---

## 6. Acceptance, measured not asserted

1. `g :: FixedBuffer Double -> Int; g 0.5` → **REJECT** naming `Double` and
   `FixedBuffer Double`.
2. `g (bufferFromDouble 0.5)` → **ACCEPT**, and the value is a full block of
   `0.5`.
3. `osc * gain` with `gain :: Double` → **REJECT**; `osc * bufferFromDouble gain`
   → **ACCEPT**.
4. `osc * 0.5` (literal) → **ACCEPT** through the ordinary instance, and the
   arithmetic result is element-wise (`0.5` scaling), not a coerced block.
5. `a * b` with both `Buffer` → **ACCEPT** (unchanged).
6. A user type still gets NO widening: `MyB * boundDouble` → **REJECT**.
7. The gate's failing-NAME set shows no additions beyond the tests being
   converted (compared with `comm -13` against the frozen baseline, run WITH
   `RUST_MIN_STACK=33554432` so the unrelated runtime-depth tests do not abort).
8. `cargo clippy -p rill-lang --features dsp --lib` → 0 warnings.

---

## 7. What this does NOT do

- It does not touch `Eq`/`Ord`/`Show`/`Semigroup` for buffers (no exemption
  there).
- It does not give `Buffer` a `Double`-specific operator.
- It does not change the `Buffer` class itself. `Num (FixedBuffer e)` stays the
  single instance that makes element-wise arithmetic legal.
