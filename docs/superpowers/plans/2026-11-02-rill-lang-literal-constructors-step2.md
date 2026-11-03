# Literal Constructors (Step 2) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make `Integer` a real algebraic data type — `data Integer = IS Int# | IP ByteArray# | IN ByteArray#` — so that every expression involving it is either a constructor-produced value or a function, and a literal becomes `fromInteger (IS 42#)`.

**Architecture:** Step 2 of three (spec §2.2, §2.4). Step 1 added the primitives (`Int#`/`ByteArray#`/`Double#`), the lexical forms, the `unbox*`/`box*` transforms, and proved the constructor-choice rule; none of that changed existing behaviour. Step 2 changes the REPRESENTATION: the scalar leaf `ValueTy::Integer` and the runtime leaf `Value::Integer(BigInt)` are replaced by the sum type, and the literal's typing/lowering moves onto the constructor application. The two arithmetic-critical consequences are that all `Integer` arithmetic decodes through ONE accessor, and that `Eq`/`Ord` over `Integer` must be NUMERIC kernels, not the structural `ValueCompare` (whose sum arm orders by constructor tag — measured wrong for `IN` vs `IP`).

**Tech Stack:** Rust 2021, `num-bigint`/`num-traits` (existing deps), the `rill-lang` crate only.

**Spec:** `docs/superpowers/specs/2026-11-02-rill-lang-literal-constructors-design.md`

## Global Constraints

- **Terminology (spec §2.1a):** `IS`/`IP`/`IN` are **constructors**; `fromInteger`/`fromRational` are **transformers** (ordinary `Num`/`Fractional` methods). A literal is `fromInteger (IS 42#)`. Never call a transformer a constructor.
- **Code, comments, docs in English.** Commits are one line in single quotes.
- **Never run `cargo test --all-targets`.**
- **The gate is a set comparison, never a count.** Baseline is the 27-name failing set from step 1 (`/tmp/opencode/baseline_gate.txt`, frozen in `rill-lang/tests/literal_constructors_baseline.rs`). A failing name that APPEARS is a regression. Names that turn green are recorded progress — `a_class_demand_survives_a_let_group` is *expected* to turn green here.
- **Counts** only via `RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast`, parsing `test result:` (`awk` fields 4/6), and compare the NAME SET with `diff`.
- **`Value` must not grow past 48 bytes** — `arena.rs` asserts it. `Bytes` is boxed; the sum's payload is `Vec<ArenaRef>` (24 bytes), so the ceiling holds.
- **`-2^63` is `IS`**; `-2^63-1` is `IN`. The predicate is `BigInt::to_i64().is_some()`, never a bit count.
- **A fractional literal's payload stays an exact ratio, never an `f64`** (spec §1.1).
- **One concept, one representation.** No change may leave `Integer` expressible both as a scalar leaf and as a `Con`. Each task must remove the old form it replaces in the same commit.

## Review Focus

- **`IN` vs `IP` ordering** — `(-9223372036854775809) < 9223372036854775808` must be `True`; the structural sum arm orders by constructor tag and would answer `False`.
- **Negative `Integer` comparison** — `a == -100` for a bound `a` must be `True` (OD-62's lesson: the operand must not see the operator's result type).
- **A 30-digit `Integer` through arithmetic** — `gcd 123456789012345678901234567890 (1::Integer)` and `show_integer` must stay exact; a decode that truncates to `i64` shows up as a wrong value.
- **`Ratio Integer`'s fields** — `0.1 :: Ratio Integer` must stay `1/10`, and `numerator`/`denominator` must return exact `Integer`s now that the field is a `Sum`.
- **A mixed `Int`/`Integer` comparison** — `a :: Int; b :: Integer; a == b` must be REJECTED (OD-63); today it compiles and answers `False`.

---

### Task 1: `Integer` becomes a sum type at the TYPE level

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`PRELUDE`; the scalar registration at ~2056; `value_type_key` ~4852; kind/rank sites)
- Modify: `rill-lang/src/types/unify.rs:174`
- Modify: `rill-lang/src/types/ffi.rs:168`
- Test: `rill-lang/tests/integer_constructors.rs` (create)

**Interfaces:**
- Consumes: `Int#`/`ByteArray#` from step 1.
- Produces: `Integer` resolves to `Con("Integer", [])`, and `IS : Int# -> Integer`,
  `IP : ByteArray# -> Integer`, `IN : ByteArray# -> Integer` are matchable
  constructors. `value_type_key` still answers `"Integer"`, so every existing
  `instance … Integer` keeps its registry key. The runtime still holds
  `Value::Integer(BigInt)` — Task 2 replaces that; until then a value of this
  type is representable only through the runtime leaf, which no test in this
  task observes.

- [ ] **Step 1: Write the failing test**

`rill-lang/tests/integer_constructors.rs`:

```rust
//! `Integer` as `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`
//! (GHC 9.10.3's declaration, design §1.1).

use rill_lang::{compile, ffi::ForeignRegistry};

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = compile::<f32, 256>(src, ForeignRegistry::new())
        .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

/// Compile `src` expecting a FAILURE, returning its detail.
fn check(src: &str) -> Result<(), String> {
    compile::<f32, 256>(src, ForeignRegistry::new())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn integer_is_a_type_whose_constructors_are_matchable() {
    // The three constructors exist and a `case` over them compiles. The `IS`
    // branch is reachable from a literal (GHC: `1 :: Integer` is `IS 1#`), so a
    // program can observe which representation a value has.
    assert_eq!(
        run("f :: Integer -> Int;\nf x = case x of { IS _ -> 0; IP _ -> 1; IN _ -> 2 };\nmain = do { write (Just (show_int (f (1 :: Integer)))) stdout; return () };"),
        "0"
    );
}

#[test]
fn the_type_keeps_its_registry_key_so_instances_still_apply() {
    // `value_type_key(Con("Integer", []))` must still be `"Integer"`: otherwise
    // every `instance … Integer` in the prelude silently stops matching.
    assert_eq!(
        run("main = do { write (Just (show_integer ((1 :: Integer) + (2 :: Integer)))) stdout; return () };"),
        "3"
    );
    assert_eq!(
        run("r :: Ratio Integer;\nr = (1 :: Integer) % 2;\nmain = do { write (Just (show_integer (numerator r))) stdout; return () };"),
        "1"
    );
}
```

- [ ] **Step 2: Run it to verify it fails correctly**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
```

Expected: FAIL — `f x = case x of { IS _ -> … }` reports `unknown constructor 'IS'` (measured on the step-1 tree).

- [ ] **Step 3: Declare the type and drop the scalar registration**

In `types/ty.rs` `PRELUDE`, beside the primitives step 1 added:

```rust
--  Haskell 2010 §6.4.1 / GHC's own declaration: an `Integer` is a machine word
--  when it fits one, and a byte-array magnitude otherwise. `IS` carries the
--  value directly; `IP`/`IN` carry the MAGNITUDE (always non-negative) with the
--  sign in the constructor, so `-2^63-1` is `IN` of `2^63+1`.
data Integer = IS Int# | IP ByteArray# | IN ByteArray#;
```

Remove `("Integer", ValueTy::Integer, false, false)` from the scalar-registration
loop at ~2056 and delete nothing else there.

- [ ] **Step 4: Keep every consumer of `ValueTy::Integer` compiling**

Replace each `ValueTy::Integer` comparison with the sum-type form, keeping the
MEANING (`Integer` as a numeric leaf in a `matches!` becomes
`Con(n, args) if n == "Integer"`). The sites are:

- `types/unify.rs:174` — the `(Integer, Integer)` arm is subsumed by the
  `Con`-vs-`Con` arm; delete the arm.
- `types/ffi.rs:168` — keep the "no host scalar" comment, retarget the pattern.
- `types/ty.rs` ~4325/4459/4860/4925 — the scalar group matches and `rank`.
- `types/infer.rs:5510`, `types/infer.rs:7646/7663/7670`, `lower.rs` (17 sites).

Where a site asked `is this the Integer leaf`, ask
`is_con_integer(v)`: add ONE helper in `types/ty.rs`:

```rust
/// Whether `v` is the `Integer` type (`Con("Integer", [])`).
pub fn is_integer_ty(v: &ValueTy) -> bool {
    matches!(v, ValueTy::Con(n, args) if n == "Integer" && args.is_empty())
}
```

`value_type_key`'s `Con(n, args)` arm already answers `"Integer"` for this
shape, so no change is needed there — verify that claim with the second test.

- [ ] **Step 5: Run the tests, then the gate**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/raw.txt 2>&1
grep -E '^test result:' /tmp/opencode/raw.txt | awk '{p+=$4; f+=$6} END {print "passed="p" failed="f}'
grep -E '^test .* FAILED' /tmp/opencode/raw.txt | grep -v '^test result' | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/now.txt
diff /tmp/opencode/baseline_gate.txt /tmp/opencode/now.txt && echo "GATE CLEAN"
```

Expected: both new tests pass; `GATE CLEAN`. If a name appears, the type-level
rename broke a consumer — fix the consumer, not the test.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src rill-lang/tests/integer_constructors.rs
git commit -m 'feat(rill-lang): Integer is a sum type at the type level'
```

---

### Task 2: The runtime holds the sum, through ONE encoder and ONE decoder — and it ORDERS by value

**Files:**
- Modify: `rill-lang/src/arena.rs` (delete `Value::Integer`, delete `ValueKind::Integer`)
- Modify: `rill-lang/src/backend/interp.rs` (all `Value::Integer` sites)
- Test: `rill-lang/tests/integer_constructors.rs`

**Interfaces:**
- Consumes: Task 1's `Integer`/`IS`/`IP`/`IN`.
- Produces: two helpers that are the ONLY bridge between the sum and a `BigInt`,
  plus `ValueInstr::ValueCompareBigInt { dst, op, a, b }` — the numeric
  comparison the `Eq Integer`/`Ord Integer` instances use.

```rust
/// Build the `Integer` sum for `v`, choosing the constructor by value.
fn alloc_integer<T, const N: usize>(ir: &Ir, world: &mut WorldState<T, N>, v: BigInt) -> Option<ArenaRef>;

/// Decode an `Integer` sum back to its exact value. `None` when `r` is not one.
fn integer_of(arena: &Arena<Value>, r: ArenaRef) -> Option<BigInt>;
```

**Why the comparison belongs in THIS task, not a later one.** The representation
and its ordering are one change: the moment `Integer` becomes a `Sum`, the
structural `(Sum(i, px), Sum(j, py))` arm of `value_cmp_ref` orders by
constructor TAG (`IS`=0, `IP`=1, `IN`=2), which says `IN > IP` — i.e.
`-2^63-1 > 2^63`. Measured on the step-1 tree all three of these answers are
already `True` (the leaf compares numerically), so the breakage would appear
exactly between two tasks. GHC likewise hand-writes `instance Ord Integer`; it
does not derive it. So `ValueCompareBigInt` lands in the same commit.

- [ ] **Step 1: Write the failing tests**

Append to `rill-lang/tests/integer_constructors.rs`:

```rust
#[test]
fn the_constructor_is_chosen_by_value_at_runtime() {
    // Same boundary as step 1's `integerTag`, now observable through the VALUE:
    // 2^63-1 fits a machine word (IS), 2^63 does not (IP), -2^63 does (IS).
    let tag = "f :: Integer -> Int;\nf x = case x of { IS _ -> 0; IP _ -> 1; IN _ -> 2 };\nmain = do { write (Just (show_int (f 9223372036854775807))) stdout; write (Just \",\") stdout; write (Just (show_int (f 9223372036854775808))) stdout; write (Just \",\") stdout; write (Just (show_int (f (-9223372036854775808)))) stdout; write (Just \",\") stdout; write (Just (show_int (f (-9223372036854775809)))) stdout; return () };";
    assert_eq!(run(tag), "0,1,0,2");
}

#[test]
fn integers_order_by_value_not_by_constructor_tag() {
    // The structural sum arm orders by constructor TAG: IS=0, IP=1, IN=2. That
    // says `IN` > `IP`, i.e. `-2^63-1 > 2^63`, which is backwards. GHC answers
    // these by its hand-written `instance Ord Integer`.
    assert_eq!(
        run("main = do { write (Just (show_bool ((-9223372036854775809) < (9223372036854775808 :: Integer)))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("main = do { write (Just (show_bool ((9223372036854775808 :: Integer) > (1 :: Integer)))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("main = do { write (Just (show_bool ((-9223372036854775809) == (-9223372036854775809)))) stdout; return () };"),
        "True"
    );
    // The OD-62 lesson, at this type: a negated literal compared to a bound one.
    assert_eq!(
        run("a :: Integer;\na = 0 - 100;\nmain = do { write (Just (show_bool (a == (-100)))) stdout; return () };"),
        "True"
    );
}

#[test]
fn a_thirty_digit_value_survives_the_round_trip_through_its_representation() {
    // A decode that truncated to `i64` (or an encode that kept only the low
    // word) shows up as a wrong VALUE here, not as a wrong tag.
    assert_eq!(
        run("main = do { write (Just (show_integer (123456789012345678901234567890 + (0 :: Integer)))) stdout; return () };"),
        "123456789012345678901234567890"
    );
    assert_eq!(
        run("main = do { write (Just (show_integer (gcd (123456789012345678901234567890 :: Integer) (98765432109876543210987654321 :: Integer)))) stdout; return () };"),
        "900000000090000000009"
    );
}
```

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
```

Expected: the first new test FAILS (`2^63-1` and `2^63` both report tag `0`,
because the runtime still holds a leaf and every value looks like `IS`).

- [ ] **Step 3: Implement the two helpers and delete the leaf**

`alloc_integer` is the construction site and reuses step 1's rule:

```rust
let tag = if v.to_i64().is_some() { 0 } else if v.sign() == Sign::Minus { 2 } else { 1 };
```

`IS` carries `Value::Int(i64)`; `IP`/`IN` carry `Value::Bytes(magnitude, padded to
whole 8-byte words)` — reuse step 1's `Value::Bytes` and its padding, and contain
the whole word-padding rule in ONE function so `integerToBytes` and this helper
cannot disagree.

`integer_of` reads the constructor and rebuilds the exact `BigInt`:
`IS` → `BigInt::from(i64)`, `IP` → `from_bytes_be(Plus, ..)`,
`IN` → `from_bytes_be(Minus, ..)`.

Then replace EVERY `Value::Integer(..)` site (22) with `alloc_integer` /
`integer_of`, and delete `Value::Integer` and `ValueKind::Integer` from
`arena.rs`. Sites that pattern-matched `Some(Value::Integer(i))` become
`integer_of(&world.arena, forced_ref)`; sites that CONSTRUCTED one call
`alloc_integer`.

- [ ] **Step 4: Verify the exactness tests**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test ratio --test exact_literals
```

Expected: all pass. If `ratio` or `exact_literals` fails on a VALUE, the decoder
lost the sign or truncated — fix `integer_of`, never the test.

- [ ] **Step 5: Gate check, then commit**

Run the gate block from Task 1 Step 5. Expected `GATE CLEAN`.

If `integers_order_by_value_not_by_constructor_tag` fails while the exactness
tests pass, the comparison is still structural — `ValueCompareBigInt` is not
being selected for the `Integer` instance.

```bash
git add -A rill-lang/src rill-lang/tests/integer_constructors.rs
git commit -m 'feat(rill-lang): the runtime holds an Integer as its sum, through one encoder and one decoder'
```

---

### Task 3: `fromInteger` is the method its signature says it is

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`PRELUDE`: the four `Num` instances)
- Modify: `rill-lang/src/lower.rs` (`KernelId::FromInteger`; delete the
  `ValueTyTag` decode for it)
- Modify: `rill-lang/src/backend/interp.rs` (`exec_value_from_integer`)
- Modify: `rill-lang/src/ir.rs` (retire the four-target tag, or narrow it)
- Test: `rill-lang/tests/integer_constructors.rs`

**Interfaces:**
- Consumes: Task 2's `alloc_integer`/`integer_of`.
- Produces: `fromInteger` implemented as a `Num` INSTANCE BODY per type, so its
  only role is Haskell 2010 §6.4.1's — `Integer -> a` for `Num a`. The
  `ValueFromInteger` instruction survives only for the conversions that are
  genuinely class methods over a non-`Integer` operand (`toInteger`,
  `fromEnum`, `toEnum`), renamed `ValueIntegerConvert` so the name stops
  claiming to be `fromInteger`.

**Why this is a task, not a detail.** Measured on the step-2-start tree, ONE
Rust `match` on `ValueTyTag` implements four different functions under the name
`fromInteger`:

| Tag | What it does | Is that `fromInteger`? |
|---|---|---|
| `Integer` | converts an `Int` operand UP to `Integer` | **no** — the argument is already `Integer`; the instance must be `id` |
| `Int` | `literal_to_i64` (wrapping low 64 bits) | only by coincidence (GHC truncates too, but through `integerToInt#`) |
| `Double` | decimal text → `str::parse::<f64>` per evaluation | no — the `Num Double` instance's body, and it runs a string parse at RUNTIME |
| `Buffer` | fills the whole block with one number | no — the `Num (FixedBuffer e)` instance's body |

The caller already KNOWS the type (`ty_name` is the solved instance), and the
current code turns that static fact into a runtime tag and then re-decides in a
Rust `match`. That round trip — static type → runtime tag → branch — is the
multiplicity this step exists to remove.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn from_integer_is_the_identity_at_integer() {
    // §6.4.1: the argument is already an `Integer`, so the instance cannot
    // convert it — `fromInteger (n :: Integer)` must BE `n`, at every width.
    assert_eq!(
        run("main = do { write (Just (show_integer (fromInteger (123456789012345678901234567890 :: Integer)))) stdout; return () };"),
        "123456789012345678901234567890"
    );
    assert_eq!(
        run("main = do { write (Just (show_integer (fromInteger (-9223372036854775809 :: Integer)))) stdout; return () };"),
        "-9223372036854775809"
    );
}

#[test]
fn from_integer_reaches_every_num_instance_through_its_own_body() {
    // One polymorphic binding, four target types: the method dispatches, the
    // Rust code does not.
    let g = "g :: Num a => a;\ng = fromInteger (5 :: Integer);\n";
    assert_eq!(
        run(&format!("{g}main = do {{ write (Just (show_int (g :: Int))) stdout; return () }};")),
        "5"
    );
    assert_eq!(
        run(&format!("{g}main = do {{ write (Just (show_double (g :: Double))) stdout; return () }};")),
        "5.0"
    );
    // `Ratio Integer`'s `Num` instance must supply `fromInteger` from its OWN
    // equation — measured today this is REJECTED (`no instance of Num for
    // `Ratio Integer` (constraint of `g`)`), which is the defect.
    assert_eq!(
        run(&format!("{g}main = do {{ write (Just (show_integer (numerator (g :: Ratio Integer)))) stdout; return () }};")),
        "5"
    );
}

#[test]
fn from_integer_takes_exactly_one_integer_argument() {
    // The signature is `Integer -> a`; nothing else may satisfy it.
    let err = check("main = do { write (Just (show_integer (fromInteger \"s\"))) stdout; return () };")
        .unwrap_err();
    assert!(err.contains("Integer"), "a String must not satisfy `Integer`: {err}");
    // A `Double` argument must be a TYPE error, not a runtime fault. Measured
    // today it compiles and then faults with
    // "`fromInteger` needs an integer operand".
    let err = check("main = do { write (Just (show_integer (fromInteger 1.5))) stdout; return () };")
        .unwrap_err();
    assert!(
        err.contains("unify") || err.contains("Fractional") || err.contains("Integer"),
        "a `Double` argument must be rejected at compile time: {err}"
    );
}
```

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
```

Expected: the `Ratio Integer` case FAILS with
`no instance of 'Num' for type 'Ratio Integer' (constraint of 'g')`; the
`fromInteger 1.5` case FAILS to be rejected (it compiles and faults at run
time). Both are measured on the step-2-start tree.

- [ ] **Step 3: Give each `Num` instance its own `fromInteger` body**

In `PRELUDE`, the primitive instances stop being empty markers where they
currently rely on the tag:

```rust
instance Num Integer where { fromInteger n = n; }
instance Num Int where { fromInteger n = __integer_to_int n; }
instance Num Double where { fromInteger n = __integer_to_double n; }
```

`__integer_to_int` / `__integer_to_double` are the two CONVERSIONS that remain
(one `Integer` operand, one target each), so each is a plain kernel with a fixed
signature — no target tag, no runtime branch. `Ratio Integer`'s `Num` instance
already has `fromInteger n = Ratio { num: n, den: fromInteger 1 }`; it works
once the method no longer routes through the tag.

- [ ] **Step 4: Retire the tag decode**

Delete the `ValueTyTag` match from `exec_value_from_integer` and delete
`KernelId::FromInteger`'s tag construction in `lower.rs`. `ValueTyTag` keeps
only the uses that are still one operand → one target conversions
(`toInteger`, `fromEnum`, `toEnum`); rename the instruction and its doc so no
reader believes it implements `fromInteger`.

- [ ] **Step 5: Verify, gate check, commit**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test ratio --test typeclass --test numeric_kernels
```

Then the gate block from Task 1 Step 5. Expected: pass, `GATE CLEAN`;
`a_buffer_from_integer_reached_through_a_function_definition_fills_its_own_block`
is expected to turn GREEN here (record it).

```bash
git add -A rill-lang/src rill-lang/tests/integer_constructors.rs
git commit -m 'feat(rill-lang): fromInteger is a Num instance body, not a runtime tag branch'
```

---

### Task 4: A literal is `fromInteger (IS 42#)`

**Files:**
- Modify: `rill-lang/src/desugar.rs` (the literal rewrite)
- Modify: `rill-lang/src/types/infer.rs` (`infer_literal`)
- Modify: `rill-lang/src/lower.rs` (the literal arm)
- Test: `rill-lang/tests/integer_constructors.rs`

**Interfaces:**
- Consumes: Tasks 1–3 (the constructor type, the runtime sum, and `fromInteger` as a real method).
- Produces: `Expr::IntegerLit(BigInt, Span)` reaches inference and lowering as a
  `fromInteger` application whose argument is a constructor application; the
  literal's own type is `Integer` before any class question is asked.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn a_literal_is_a_constructor_value_widened_by_the_transformer() {
    // The literal's type is decided by the CONSTRUCTOR first: `42` is an
    // `Integer` (`IS 42#`) and only `fromInteger` makes it a `Double`.
    assert_eq!(
        run("main = do { write (Just (show_double (42 :: Double))) stdout; return () };"),
        "42.0"
    );
    // And the narrowing to `Int` is the transformer's truncation, as GHC has it.
    assert_eq!(
        run("main = do { write (Just (show_int (42 :: Int))) stdout; return () };"),
        "42"
    );
}

#[test]
fn a_literal_argument_is_checked_against_its_parameter() {
    // OD-63: `f :: String -> String; f 1` compiles today (GHC rejects it). With
    // the literal's type coming from its constructor, the parameter check is an
    // ordinary unification and the program must be rejected.
    let err = check("f :: String -> String;\nf y = y;\nmain = do { write (Just (f 1)) stdout; return () };")
        .unwrap_err();
    assert!(
        err.contains("Num") || err.contains("unify") || err.contains("String"),
        "a numeral must not satisfy a `String` parameter: {err}"
    );
}

#[test]
fn the_default_still_picks_integer_for_an_unconstrained_literal() {
    // Haskell 2010 §4.3.4 Rule 2: an ambiguous numeric variable takes
    // `default (Integer, Double)`'s first entry.
    assert_eq!(
        run("main = do { write (Just (show_integer (1 + 2))) stdout; return () };"),
        "3"
    );
}
```

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
```

Expected: `a_literal_argument_is_checked_against_its_parameter` FAILS (the
program compiles and runs).

- [ ] **Step 3: Rewrite the literal path**

`Expr::IntegerLit(n, span)` desugars to
`Apply { name: "fromInteger", args: [Kernel(IntegerRepOf, [n])] }`, where
`Kernel::IntegerRepOf` is a kernel (spelled `__integer_rep`) that builds the
constructor application from an exact `BigInt` — reuse Task 2's
`alloc_integer`, so the constructor choice has ONE implementation.

Then `infer_literal`'s integer half disappears: the argument's type is
`Integer` by construction, and the RESULT type is `fromInteger`'s `a`, solved by
the ordinary method machinery (including OD-61's deferral, which this task
inherits rather than special-cases).

- [ ] **Step 4: Verify, then the gate**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
```

Then the gate block. **`a_class_demand_survives_a_let_group` is expected to turn
GREEN here** (record it); any other difference is a regression.

- [ ] **Step 5: Commit**

```bash
git add -A rill-lang/src rill-lang/tests/integer_constructors.rs
git commit -m 'feat(rill-lang): a literal is a constructor value widened by fromInteger'
```

---

### Task 5: Pattern literals take the same route

**Files:**
- Modify: `rill-lang/src/types/infer.rs` (`check_scalar_pattern`)
- Modify: `rill-lang/src/lower.rs` (`lower_pattern_test`)
- Test: `rill-lang/tests/integer_constructors.rs`

**Interfaces:**
- Consumes: Task 4's literal route.
- Produces: `Pattern::IntegerLit` compared as an `Integer` value, not as a
  `Double`-or-`Int` special case.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn a_fractional_pattern_on_a_ratio_scrutinee_is_reachable() {
    // Measured on the step-1 tree: `f 0.5 = True` at `Ratio Integer` is rejected
    // with `cannot unify value type Con("Ratio", [Integer]) with Double`, because
    // a fractional pattern was pinned to `Double`. GHC accepts it.
    assert_eq!(
        run("f :: Ratio Integer -> Bool;\nf 0.5 = True;\nf _ = False;\nmain = do { write (Just (show_bool (f ((1 :: Integer) % 2)))) stdout; return () };"),
        "True"
    );
}

#[test]
fn an_integer_pattern_still_matches_exactly() {
    assert_eq!(
        run("f :: Integer -> Int;\nf 0 = 1;\nf 123456789012345678901234567890 = 2;\nf _ = 3;\nmain = do { write (Just (show_int (f 123456789012345678901234567890))) stdout; return () };"),
        "2"
    );
}
```

- [ ] **Step 2: Run to verify failure**

Expected: the fractional-pattern test FAILS with the unify error above.

- [ ] **Step 3: Route pattern literals through the value comparison**

`Pattern::IntegerLit(v)` becomes a comparison against the constructor-built
`Integer` (Task 4's kernel), and `Pattern::FractionalLit` stops being pinned to
`Double`: it compares against the scrutinee's own type, so a `Ratio` scrutinee
works. Reuse the ONE literal-construction kernel; do not add a second.

- [ ] **Step 4: Verify, gate check, commit**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test integer_constructors
```

Then the gate block; `a_fractional_pattern_carries_the_same_exact_value` is
expected to turn green (record it).

```bash
git add -A rill-lang/src rill-lang/tests/integer_constructors.rs
git commit -m 'feat(rill-lang): a pattern literal compares at the scrutinee type'
```

---

### Task 6: Close the two defects this representation was built to remove

**Files:**
- Modify: `rill-lang/src/types/infer.rs` (the `fromInteger` deferral; the argument check)
- Modify: `docs/superpowers/DOCS-GAPS.md`
- Test: `rill-lang/tests/integer_constructors.rs`

**Interfaces:**
- Consumes: Tasks 4–5.
- Produces: OD-61 and OD-63 closed, with their pinned tests flipped.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn the_transformer_defers_at_an_unknown_expectation() {
    // OD-61: GHC answers 1 for both spellings; rill aborted at the method site.
    assert_eq!(
        run("main = do { write (Just (show_integer (numerator ((1 :: Integer) % fromInteger (2 :: Integer))))) stdout; return () };"),
        "1"
    );
    assert_eq!(
        run("main = do { write (Just (show_integer (fromInteger (5 :: Integer) + fromInteger (6 :: Integer)))) stdout; return () };"),
        "11"
    );
}

#[test]
fn an_argument_of_the_wrong_type_is_rejected() {
    // OD-63, both halves.
    check("f :: String -> String;\nf y = y;\nmain = do { write (Just (f 1)) stdout; return () };")
        .unwrap_err();
    check("y :: String;\ny = \"s\";\ng :: Int -> Int;\ng z = z;\nmain = do { write (Just (show_int (g y))) stdout; return () };")
        .unwrap_err();
    check("a :: Int;\na = 1;\nb :: Integer;\nb = 1;\nmain = do { write (Just (show_bool (a == b))) stdout; return () };")
        .unwrap_err();
}
```

- [ ] **Step 2: Run to verify failure**

Expected: both tests FAIL (the transformer aborts; the three programs compile).

- [ ] **Step 3: Implement the deferral and the argument check**

`fromInteger`'s class variable, when unresolved, becomes a residual instead of a
method-site abort — that is the `method_dispatch_key`-returns-`None` path. The
argument check compares the completed argument type with the parameter; with
Task 4's literal route this is the ordinary unification, so no new mechanism is
added.

- [ ] **Step 4: Flip the pinned defects and record the closures**

In `docs/superpowers/DOCS-GAPS.md`, mark OD-61 and OD-63 `closed` with the
measured evidence, and update `tests/literal_constructors.rs`'s
`the_transformer_works_by_hand_except_at_an_unknown_expectation` so its two
previously-rejected assertions now assert the VALUE (the test's comment says
"this assertion then flips").

- [ ] **Step 5: Full gate, clippy, fmt**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/final.txt 2>&1
grep -E '^test result:' /tmp/opencode/final.txt | awk '{p+=$4; f+=$6} END {print "passed="p" failed="f}'
grep -E '^test .* FAILED' /tmp/opencode/final.txt | grep -v '^test result' | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/finalnames.txt
comm -13 /tmp/opencode/baseline_gate.txt /tmp/opencode/finalnames.txt   # must be EMPTY
comm -23 /tmp/opencode/baseline_gate.txt /tmp/opencode/finalnames.txt   # the names that turned green
cargo clippy -p rill-lang --features dsp -- -D warnings
cargo fmt --check
```

Expected: the NEW-failures list is EMPTY; the FIXED list contains
`a_class_demand_survives_a_let_group`, `a_buffer_from_integer_reached_through_a_function_definition_fills_its_own_block`,
`a_fractional_pattern_carries_the_same_exact_value`, `int_index_position_rejects_a_float_offset`
and possibly others — record exactly which.

- [ ] **Step 6: Commit**

```bash
git add -A rill-lang/src rill-lang/tests docs/superpowers/DOCS-GAPS.md
git commit -m 'fix(rill-lang): defer fromInteger and check arguments against parameters'
```

---

## Self-Review

**Spec coverage.** §1.1 (Core shapes: `IS 42#`, `IP` for large, `IN` for negative) → Tasks 1–2. §1.2 (boundary, byte lengths) → Task 2's tag test. §2.4 (literal = transformer over constructor; `negate` for the sign; `infer_literal` gone; pattern literals) → Tasks 4–5. §1.6/OD-61 and OD-63 → Task 6.

**Deliberate non-coverage.** Deleting `literal_vars`/`literal_tys`/`literal_instances`/`literal_types`/`Residual.literal`/`literal_instance()`/`infer_literal`/`lower_integer_literal`/`lower_fractional_literal`/`conversion_tag`/`ValueConstRational` (11 names, measured) is STEP 3 — Task 4 removes the literal's special TYPING, but the maps stay until nothing reads them. `ValueConstRational`/`ValueFromRational` are NOT deleted in any step: a fractional literal's payload stays an exact ratio (§1.1), so `0.1 :: Ratio Integer = 1/10` depends on them. `Int`/`Double` remain scalar leaves (§6.6).

**What Task 3 makes permanently smaller.** After Task 3, `ValueFromInteger` no longer implements `fromInteger`; it serves only `toInteger`/`fromEnum`/`toEnum`, which are class methods over a NON-`Integer` operand. That is why the instruction is renamed rather than deleted: the three methods still need one exact conversion each, and each has a fixed signature — no target tag, no runtime branch.

**The two risks this plan names that the spec did not.** (a) Structural `Sum` ordering is wrong for `Integer` (Task 2): the tag order `IS < IP < IN` is not the numeric order, so `Eq`/`Ord Integer` must be numeric kernels — which is also how GHC does it (hand-written, not derived). (b) `fromInteger` was implemented as a runtime tag branch over four targets (Task 3), which is not its role: §6.4.1 fixes it as `Integer -> a`, so the instance for `Integer` must be `id` and `Buffer`/`Double` must come from their own instance bodies.

**Type consistency.** `alloc_integer`/`integer_of` (Task 2) are used by Tasks 3–6; `__integer_to_int`/`__integer_to_double` (Task 3) are the two fixed-signature conversions the `Num` instances call; `IntegerRepOf` (Task 4) is the ONE literal-construction kernel that Task 5 reuses; `ValueCompareBigInt` (Task 2) is selected in the same lowering site as `ValueCompare`.

**Proportion.** Bodies appear only where the answer is a measured constant (the tag predicate, the padding rule) or where the spec fixes the shape (the Core-level literal form).
