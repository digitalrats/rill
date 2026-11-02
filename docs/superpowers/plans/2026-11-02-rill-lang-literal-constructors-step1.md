# Literal Constructors (Step 1) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add the primitive half of the literal-constructor model — the opaque primitives `Int#`/`ByteArray#`/`Double#`, the lexical forms `2#` and `2.5##`, the `unbox*`/`box*` transforms, and the two functions that prove the constructor-choice rule — without changing any existing literal behaviour and without declaring any wrapper ADT.

**Architecture:** Step 1 of three (spec §2.2, §2.3). The new structure is additive and PARALLEL: nothing old is deleted or rewired, and no type named `Integer`/`Int`/`Double` changes meaning. What step 1 must prove is the RULE that decides which constructor a value gets, and a rule is provable by a function over the existing `Integer` leaf (`integerTag`, `integerMagnitudeBytes`) — so step 1 introduces no ADT and no rename for step 2 to undo. `ByteArray#` is a real byte container whose arithmetic is `BigInt`'s (spec §2.6).

**Tech Stack:** Rust 2021, `num-bigint`/`num-rational` (existing workspace deps), the `rill-lang` crate only.

**Spec:** `docs/superpowers/specs/2026-11-02-rill-lang-literal-constructors-design.md`

## Global Constraints

- **Terminology (binding, spec §2.1a):** `IS`/`IP`/`IN`/`I#`/`D#` will be **constructors** (step 2); `fromInteger`/`fromRational` are **transformers** (ordinary `Num`/`Fractional` methods). A literal is `fromInteger (IS 42#)` — a transformer applied to a constructor-produced argument. Never call a transformer a constructor in code, comments, or messages.
- **Step 1 declares NO ADT.** No `IntegerRep`, no `IS`/`IP`/`IN`, no `I#`/`D#`. The constructor-choice rule is proven by functions over the existing `Integer`.
- **Code, comments, docs in English.** Commits are one line in single quotes.
- **Never run `cargo test --all-targets`.**
- **The gate is a set comparison, never a count.** Baseline on `f83aa50`: `passed=1259 failed=26`, which is 27 failing test NAMES. A failing name that APPEARS is a regression and stops the task. A name that turns green is recorded progress.
- **Test counts and gate diffs** only via `RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast`, parsing `test result:` with `awk` fields 4/6.
- **`Value` must not grow past 48 bytes** — `arena.rs` asserts it. A `ByteArray#` payload is a `u32` index into a side table, or the variant is boxed.
- **`-2^63` must classify as "fits `Int#`".** The rule is `BigInt::to_i64().is_some()`, never a bit count (spec §1.2, measured).
- **A `ByteArray#` payload is zero-padded to a multiple of 8 bytes.** `to_bytes_be()` alone is wrong (`2^64` → 9, GHC has 16).
- **A fractional literal's payload is an exact ratio, never an `f64`** (spec §1.1). `0.1 :: Ratio Integer` stays `1/10`; `1e-99998`'s denominator stays 99 999 digits.

## Review Focus

- **`2#` outside `i64`** — must be a loud LEX error naming the primitive, not a silently truncated machine word.
- **Exactly `-2^63`** — must classify as fits-`Int#`; `-2^63-1` must not.
- **A magnitude that is a word multiple** (`2^64`, `2^128`) — must be `16`/`24` bytes, not minimal `9`/`17`.
- **`0.1 :: Ratio Integer`** — must stay exactly `1/10`; any `f64` route is a regression.
- **A 30-digit `Integer`** — the byte round trip must return it exactly, and the existing literal path must be untouched by the new code.

---

### Task 1: Freeze the failing-name baseline

**Files:**
- Create: `rill-lang/tests/literal_constructors_baseline.rs`
- Create: `/tmp/opencode/baseline_gate.txt` (scratch)

**Interfaces:**
- Consumes: nothing.
- Produces: the frozen set of 27 failing names; `/tmp/opencode/baseline_gate.txt` is the diff target every later task uses.

- [ ] **Step 1: Record the baseline**

From `rill/`:

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast \
  > /tmp/opencode/baseline_raw.txt 2>&1
grep -E '^test result:' /tmp/opencode/baseline_raw.txt \
  | awk '{p+=$4; f+=$6} END {print "passed="p" failed="f}'
grep -E '^test .* FAILED' /tmp/opencode/baseline_raw.txt | grep -v '^test result' \
  | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/baseline_gate.txt
wc -l < /tmp/opencode/baseline_gate.txt
```

Expected: `passed=1259 failed=26`, and `27` names (a test target can hold two failures, which is why the NAME set is the gate).

- [ ] **Step 2: Write the baseline snapshot test**

`rill-lang/tests/literal_constructors_baseline.rs` — it does not re-run the suite; it records what "the gate did not grow" means:

```rust
//! The failing-name baseline this design's gate compares against.
//!
//! Step 1 adds a PARALLEL structure; it must not change which tests fail. These
//! names were measured on `f83aa50` (passed=1259 failed=26) and are the diff
//! target for every task. A name that DISAPPEARS is recorded progress; a name
//! that APPEARS is a regression.
#[test]
fn the_frozen_failing_names_are_the_ones_measured_on_the_baseline() {
    let frozen: &[&str] = &[
        "a_buffer_from_integer_reached_through_a_function_definition_fills_its_own_block",
        "a_class_demand_survives_a_let_group",
        "a_fractional_flat_offset_is_rejected_at_compile_time",
        "a_fractional_pattern_carries_the_same_exact_value",
        "an_expected_type_flows_through_a_chain_of_polymorphic_calls",
        "arrow_default_both_composes",
        "arrow_default_fan_composes",
        "a_synonym_is_transparent_in_an_instance_head",
        "capacity_bound_does_not_count_prelude_definition_bodies",
        "complete_fibs_zipwith_infinite",
        "dispatch_selects_the_class_var_argument_when_it_is_not_first",
        "dispatch_solves_class_var_from_pair_shaped_index",
        "fold_rejects_wrong_arity_closure_at_compile_time",
        "forall_two_arg_method_compiles",
        "frozen_array_is_immutable_after_the_region_closes",
        "func_key_is_compile_error",
        "higher_order_argument_is_checked",
        "index_is_the_ix_offset_method_only",
        "instance_heads_register_under_distinct_full_type_keys",
        "int_index_position_rejects_a_float_offset",
        "io_executable_path::a_failed_list_operation_never_prints_zero",
        "map_result_element_type_comes_from_closure_return",
        "q1_user_ix_instances_keep_reads_working_but_array_construction_faults",
        "resolve_method_uses_the_full_applied_type_as_key",
        "st_new_list_array_pads_a_short_list_with_faulting_holes",
        "types::infer::tests::partial_application_types_as_remaining_func",
        "types::infer::tests::value_channel_arithmetic_infers",
    ];
    assert_eq!(frozen.len(), 27);
}
```

- [ ] **Step 3: Verify**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors_baseline
```

Expected: `1 passed`.

- [ ] **Step 4: Commit**

```bash
git add rill-lang/tests/literal_constructors_baseline.rs
git commit -m 'test(rill-lang): freeze the failing-name baseline that step 1 must not grow'
```

---

### Task 2: Lex `2#` and `2.5##`

**Files:**
- Modify: `rill-lang/src/lexer.rs` (the `Tok` enum near line 17; the identifier branch at ~656; the digit loop at ~600–655)
- Test: `rill-lang/tests/lexer_primitive_literals.rs` (create)

**Interfaces:**
- Consumes: nothing.
- Produces: (a) identifiers may end in ONE `#`, so `Int#`/`ByteArray#`/`Double#` lex as `Tok::Ident("Int#")` — Task 3 needs this or its declarations cannot be written; (b) `Tok::IntHash(BigInt)` and `Tok::DoubleHash(BigRational, String)`. The `2#` form is pinned but not yet lowered (step 2).

- [ ] **Step 1: Write the failing tests**

`rill-lang/tests/lexer_primitive_literals.rs` — a lexer-only test file, so no program harness is needed:

```rust
//! `2#` / `2.5##` — primitive literal payloads (design §2.3).

use rill_lang::lexer::{tokenize, Tok};

fn first_tok(src: &str) -> Tok {
    tokenize(src).expect("lexes").first().expect("one token").tok.clone()
}

#[test]
fn an_integer_hash_literal_lexes_as_an_int_hash_payload() {
    assert_eq!(first_tok("2#"), Tok::IntHash(2.into()));
    assert_eq!(
        first_tok("9223372036854775807#"),
        Tok::IntHash(9223372036854775807_i64.into())
    );
}

#[test]
fn an_int_hash_payload_outside_i64_is_a_loud_lex_error() {
    // `Int#` is 64-bit: `9223372036854775808#` has no value of the type, so the
    // error must name the primitive rather than truncate the payload.
    let err = tokenize("9223372036854775808#").unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("Int#"), "diagnostic must name Int#: {msg}");
    assert!(msg.contains("9223372036854775808"), "must quote the literal: {msg}");
}

#[test]
fn a_double_hash_literal_lexes_as_an_exact_double_hash_payload() {
    assert_eq!(
        first_tok("2.5##"),
        Tok::DoubleHash(num_rational::BigRational::new(5.into(), 2.into()), "2.5".into())
    );
}

#[test]
fn a_bare_hash_without_digits_is_still_a_lex_error() {
    assert!(tokenize("#").is_err());
}

#[test]
fn an_identifier_may_end_in_one_hash_so_primitive_type_names_lex() {
    // Measured today: `#` is a lex error EVERYWHERE, so `data Int#;` cannot even
    // be written. A trailing `#` is the one new identifier shape.
    assert_eq!(first_tok("Int#"), Tok::Ident("Int#".into()));
    assert_eq!(first_tok("ByteArray#"), Tok::Ident("ByteArray#".into()));
    assert_eq!(first_tok("Double#"), Tok::Ident("Double#".into()));
    // Interior `#` stays illegal: only the trailing form is a primitive name.
    assert!(tokenize("In#t").is_err());
    // And an ordinary identifier is untouched.
    assert_eq!(first_tok("Int"), Tok::Ident("Int".into()));
}

#[test]
fn an_ordinary_literal_is_unaffected_by_the_new_suffixes() {
    assert_eq!(first_tok("2"), Tok::Int(2.into()));
    assert!(matches!(
        first_tok("2.5"),
        Tok::FractionalLit(v, t) if t == "2.5" && v == num_rational::BigRational::new(5.into(), 2.into())
    ));
}
```

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test lexer_primitive_literals
```

Expected: FAIL to compile — no `Tok::IntHash` / `Tok::DoubleHash`.

- [ ] **Step 3: Implement the two token kinds**

Add to `Tok` in `lexer.rs`:

```rust
    /// `<digits>#` — an `Int#` payload (Haskell's unboxed machine integer).
    /// Distinct from `Int(BigInt)`: this is a PRIMITIVE payload whose range is
    /// `i64`, so an out-of-range value has no representation at all.
    IntHash(BigInt),
    /// `<digits>.<digits>##` — a `Double#` payload: the exact value its digits
    /// spell, plus the source text (the same shape as `FractionalLit`).
    DoubleHash(BigRational, String),
```

In the digit branch, after `let text = &src[start..i];`, before the `is_float`
split: count the `#` suffix at `bytes[i]`, then

- `1` → parse `text` as `BigInt`. If `to_i64()` is `None`, return
  `CompileError::Lex` with
  `format!("`Int#` literal `{text}#` is outside the 64-bit range of `Int#`")`.
  Otherwise push `Tok::IntHash(v)` and advance `i` by 1.
- `2` → require `is_float` (a `##` on an integer is a lex error naming the
  form), build the exact value with the existing `decimal_rational(text)`, push
  `Tok::DoubleHash(v, text.to_string())`, and advance `i` by 2.

The suffix check must run BEFORE the `'i'` imaginary check so `2#` cannot be
mistaken for anything else, and the existing `2` / `2.5` paths must be unchanged.

Second, in the IDENTIFIER branch (~line 656: `if is_ident_start(c)`), extend the
scan so ONE trailing `#` is part of the name:

```rust
while i < bytes.len() && is_ident_cont(bytes[i]) {
    i += 1;
}
// A primitive type name (`Int#`, `ByteArray#`, `Double#`) ends in ONE `#`.
// Interior `#` stays illegal — only the trailing form is a name.
if i < bytes.len() && bytes[i] == b'#' && !bytes[i + 1..].starts_with(b"#") {
    i += 1;
}
```

The keyword table must not see the `#` form as a keyword (none of the keywords
ends in `#`, so `text` simply falls through to `Tok::Ident`). Block comments are
handled earlier in the loop and are unaffected.

- [ ] **Step 4: Run the tests**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test lexer_primitive_literals
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test lexer
```

Expected: both pass. `2` still lexes as `Tok::Int`, `2.5` as `Tok::FractionalLit`.

- [ ] **Step 5: Check the gate has not grown**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/raw.txt 2>&1
grep -E '^test .* FAILED' /tmp/opencode/raw.txt | grep -v '^test result' \
  | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/now.txt
diff /tmp/opencode/baseline_gate.txt /tmp/opencode/now.txt && echo "GATE CLEAN"
```

Expected: `GATE CLEAN`.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/lexer.rs rill-lang/tests/lexer_primitive_literals.rs
git commit -m 'feat(rill-lang): lex primitive literal payloads as `2#` and `2.5##`'
```

---

### Task 3: Declare the three opaque primitives

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`PRELUDE`, beside the opaque declarations at ~line 1312)
- Test: `rill-lang/tests/literal_constructors.rs` (create)

**Interfaces:**
- Consumes: nothing.
- Produces: the prelude type names `Int#`, `ByteArray#`, `Double#`, all ABSTRACT (no constructors, no fields). Also produces the program-level test harness the remaining tasks use.

- [ ] **Step 1: Create the test file with the project's own harness**

`rill-lang/tests/literal_constructors.rs`. The helpers are copied from `tests/ratio.rs` — rill's tests go through `compile`; there is no `rill_lang::run`:

```rust
//! Step 1 of the literal-constructor design: the primitive half.
//!
//! Nothing here changes existing behaviour; every test either exercises the new
//! primitives/transforms or pins a guarantee step 1 must not touch.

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
```

- [ ] **Step 2: Add the failing declaration tests**

Append to the same file:

```rust
#[test]
fn the_three_primitive_types_are_declared_and_nameable() {
    check("f :: Int# -> Int;\nf x = 1;\nmain = do { write (Just \"ok\") stdout; return () };")
        .expect("Int# is a registered type name");
    check("f :: ByteArray# -> Int;\nf x = 1;\nmain = do { write (Just \"ok\") stdout; return () };")
        .expect("ByteArray# is a registered type name");
    check("f :: Double# -> Int;\nf x = 1;\nmain = do { write (Just \"ok\") stdout; return () };")
        .expect("Double# is a registered type name");
}

#[test]
fn a_primitive_is_opaque_so_program_text_cannot_construct_one() {
    // `Int#` has no constructor and no literal, so a value of the type cannot be
    // written. The observable consequence: an `Int` is not an `Int#`, and there
    // is nothing else to put in its place. This is what will make a literal's
    // constructor unforgeable in step 2 (spec §1.4).
    let err = check("f :: Int# -> Int;\nf x = x;\nmain = do { write (Just (show_int (f 1))) stdout; return () };")
        .unwrap_err();
    assert!(
        err.contains("unify") || err.contains("Int#") || err.contains("Int"),
        "an `Int` must not satisfy an `Int#` parameter: {err}"
    );
}
```

- [ ] **Step 3: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
```

Expected: FAIL — `Int#` is an unknown type name.

- [ ] **Step 4: Declare the primitives in `PRELUDE`**

In `types/ty.rs`, in the primitive-opaque block beside `data World;`:

```rust
--  --- Literal-constructor primitives (design 2026-11-02) -------------------
--  `Int#`, `ByteArray#` and `Double#` are the UNBOXED payload types a numeric
--  literal's constructor will carry (step 2). They are opaque in the same sense
--  as `World`: no program text constructs one and no source can spell a value,
--  so a literal's constructor will be unforgeable. The runtime builds the
--  payload from the exact value the lexer read.
--
--  `ByteArray#` is a real byte container, and its MATHEMATICS is `BigInt`'s:
--  the bytes are the magnitude, big-endian, zero-padded to a multiple of 8
--  bytes, and any arithmetic decodes to `BigInt` first. One arithmetic
--  implementation, two representations of one magnitude (design §2.6).
data Int#;
data ByteArray#;
data Double#;
```

- [ ] **Step 5: Run the tests**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --lib types::ty
```

Expected: pass. If the prelude's own kind check rejects the declarations, read
the error before changing anything — `data P;` is the established form
(`data World;`, `data STRef s a;`), so a rejection means the spelling is wrong,
not the concept.

- [ ] **Step 6: Gate check, then commit**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/raw.txt 2>&1
grep -E '^test .* FAILED' /tmp/opencode/raw.txt | grep -v '^test result' | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/now.txt
diff /tmp/opencode/baseline_gate.txt /tmp/opencode/now.txt && echo "GATE CLEAN"
git add rill-lang/src/types/ty.rs rill-lang/tests/literal_constructors.rs
git commit -m 'feat(rill-lang): declare the opaque Int#, ByteArray# and Double# primitives'
```

Expected: `GATE CLEAN`.

---

### Task 4: Prove the constructor-choice rule with `integerTag`

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`PRELUDE`: the function header)
- Modify: `rill-lang/src/ast.rs` (`Kernel`: one variant)
- Modify: `rill-lang/src/lower.rs` (kernel lowering + result type)
- Modify: `rill-lang/src/ir.rs` (`ValueInstr`: one instruction)
- Modify: `rill-lang/src/backend/interp.rs` (its execution)
- Test: `rill-lang/tests/literal_constructors.rs`

**Interfaces:**
- Consumes: nothing.
- Produces: `integerTag : Integer -> Int` returning `0` (fits `Int#`, would be
  `IS`), `1` (positive and too large, `IP`), `2` (negative and too small, `IN`).
  Task 5's byte-length function is its sibling; step 2's constructor choice will
  be this same predicate.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn the_constructor_choice_rule_is_pinned_on_both_sides_of_the_boundary() {
    // GHC 9.10.3 (design §1.2): 2^63-1 -> IS, 2^63 -> IP, -2^63 -> IS,
    // -2^63-1 -> IN. `-2^63` is the row that catches a bit-count rule.
    let src = r#"
main = do {
  write (Just (show_int (integerTag 9223372036854775807))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerTag 9223372036854775808))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerTag (-9223372036854775808)))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerTag (-9223372036854775809)))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerTag 0))) stdout; return () };
"#;
    assert_eq!(run(src), "0,1,0,2,0");
}
```

Note: rill's `Neg` keeps the operand's type, so `-9223372036854775808` is one
negative literal, not `negate` applied to a positive one.

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
```

Expected: FAIL — `integerTag` is not in scope.

- [ ] **Step 3: Implement the rule as a kernel**

There is no source-level test for "does this `BigInt` fit an `i64`", and the
answer must be exactly `to_i64().is_some()`, so the rule is a kernel:

1. `ast.rs` — add to `Kernel`:

```rust
    /// Which literal constructor a value's magnitude maps to
    /// (`__integer_tag`): 0 = fits `Int#`, 1 = positive and too large,
    /// 2 = negative and too small. The ONE definition of the boundary.
    IntegerTag,
```

Add `"__integer_tag"` to `Kernel::spelling` and `from_reserved_spelling`
(the same table `Kernel::RatioPercent` uses).

2. `types/ty.rs` `PRELUDE` — declare the surface name:

```rust
--  Which constructor a literal's value maps to: 0 = fits `Int#` (will be `IS`),
--  1 = positive beyond `Int#` (`IP`), 2 = negative beyond `Int#` (`IN`). It is a
--  FUNCTION over the existing `Integer`, not a class method: the choice depends
--  on the value, never on a type variable.
integerTag n :: Integer -> Int = __integer_tag n;
```

3. `ir.rs` — add `ValueInstr::ValueIntegerTag { dst: usize, src: usize }`;
`lower.rs` lowers the kernel to it, and reports `ValueTy::Int` for the call;
`backend/interp.rs` executes:

```rust
Value::Integer(big) => {
    let tag = if big.to_i64().is_some() { 0 } else if big.sign() == Sign::Minus { 2 } else { 1 };
    Value::Int(tag)
}
```

- [ ] **Step 4: Verify the boundary is exact**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
```

Expected: `0,1,0,2,0`. If the third number is `2`, the predicate is a bit count
where it must be `to_i64()`.

- [ ] **Step 5: Gate check, then commit**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/raw.txt 2>&1
grep -E '^test .* FAILED' /tmp/opencode/raw.txt | grep -v '^test result' | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/now.txt
diff /tmp/opencode/baseline_gate.txt /tmp/opencode/now.txt && echo "GATE CLEAN"
git add rill-lang/src/ast.rs rill-lang/src/lower.rs rill-lang/src/ir.rs \
        rill-lang/src/backend/interp.rs rill-lang/src/types/ty.rs \
        rill-lang/tests/literal_constructors.rs
git commit -m 'feat(rill-lang): pin the literal constructor-choice rule as one kernel'
```

Expected: `GATE CLEAN`.

---

### Task 5: Prove the `ByteArray#` length rule with `integerMagnitudeBytes`

**Files:**
- Modify: `rill-lang/src/ast.rs` (`Kernel`)
- Modify: `rill-lang/src/lower.rs`, `rill-lang/src/ir.rs`, `rill-lang/src/backend/interp.rs`
- Modify: `rill-lang/src/types/ty.rs` (`PRELUDE`: the function header)
- Test: `rill-lang/tests/literal_constructors.rs`

**Interfaces:**
- Consumes: nothing (independent of Task 4).
- Produces: `integerMagnitudeBytes : Integer -> Int` == `ceil(bits / 64) * 8`,
  the `ByteArray#` length GHC's `IP`/`IN` has (spec §1.2).

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn the_payload_length_is_whole_words_never_minimal_bytes() {
    // GHC 9.10.3 (design §1.2): 2^63 -> 8 bytes, 2^64 -> 16, 2^128 -> 24.
    // Minimal big-endian would answer 9 and 17 for the last two, so those rows
    // are what forbid the unpadded conversion (§2.6).
    let src = r#"
main = do {
  write (Just (show_int (integerMagnitudeBytes 9223372036854775808))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerMagnitudeBytes 18446744073709551616))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerMagnitudeBytes 340282366920938463463374607431768211456))) stdout; write (Just ",") stdout;
  write (Just (show_int (integerMagnitudeBytes 123456789012345678901234567890))) stdout; return () };
"#;
    assert_eq!(run(src), "8,16,24,16");
}
```

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
```

Expected: FAIL — `integerMagnitudeBytes` is not in scope.

- [ ] **Step 3: Implement it**

Same shape as Task 4: `Kernel::IntegerMagnitudeBytes` (`"__integer_magnitude_bytes"`),
`ValueInstr::ValueIntegerMagnitudeBytes { dst, src }`, and in the interpreter

```rust
Value::Integer(big) => Value::Int(((big.bits() + 63) / 64 * 8) as i64)
```

`big.bits()` is the magnitude's bit length, which is why `-2^63` and `2^63` give
the same answer for the magnitude and differ only in `integerTag`.

The `PRELUDE` header:

```rust
--  The `ByteArray#` length a value's magnitude would occupy: whole 8-byte limbs,
--  never a minimal byte string (design §1.2, §2.6).
integerMagnitudeBytes n :: Integer -> Int = __integer_magnitude_bytes n;
```

- [ ] **Step 4: Verify**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
```

Expected: `8,16,24,16`.

- [ ] **Step 5: Gate check, then commit**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/raw.txt 2>&1
grep -E '^test .* FAILED' /tmp/opencode/raw.txt | grep -v '^test result' | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/now.txt
diff /tmp/opencode/baseline_gate.txt /tmp/opencode/now.txt && echo "GATE CLEAN"
git add rill-lang/src/ast.rs rill-lang/src/lower.rs rill-lang/src/ir.rs \
        rill-lang/src/backend/interp.rs rill-lang/src/types/ty.rs \
        rill-lang/tests/literal_constructors.rs
git commit -m 'feat(rill-lang): pin the ByteArray# payload length to whole 8-byte limbs'
```

Expected: `GATE CLEAN`.

---

### Task 6: The `unbox*`/`box*` transforms round-trip

**Files:**
- Modify: `rill-lang/src/types/ty.rs` (`PRELUDE`)
- Modify: `rill-lang/src/ast.rs`, `rill-lang/src/lower.rs`, `rill-lang/src/ir.rs`, `rill-lang/src/backend/interp.rs`
- Test: `rill-lang/tests/literal_constructors.rs`

**Interfaces:**
- Consumes: the primitives from Task 3.
- Produces: `unboxInt : Int -> Int#`, `boxInt : Int# -> Int`,
  `unboxDouble : Double -> Double#`, `boxDouble : Double# -> Double`. These are
  the whole convert-to-primitive surface step 1 needs; step 2 reuses them.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn the_box_round_trip_is_the_identity() {
    let src = r#"
main = do {
  write (Just (show_bool (boxInt (unboxInt 7) == 7))) stdout; write (Just ",") stdout;
  write (Just (show_bool (boxInt (unboxInt (-9223372036854775808)) == (-9223372036854775808)))) stdout; write (Just ",") stdout;
  write (Just (show_bool (boxDouble (unboxDouble 1.5) == 1.5))) stdout; return () };
"#;
    assert_eq!(run(src), "True,True,True");
}

#[test]
fn a_primitive_value_cannot_be_read_by_source_text_alone() {
    // `unboxInt` is the ONLY way into the primitive and `boxInt` the only way
    // out: a boxed `Int` is not an `Int#`, so the conversion cannot be skipped.
    let err = check("main = do { write (Just (show_int (boxInt 1))) stdout; return () };").unwrap_err();
    assert!(
        err.contains("unify") || err.contains("Int"),
        "a boxed `Int` must not be usable as an `Int#`: {err}"
    );
}
```

- [ ] **Step 2: Run to verify failure**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
```

Expected: FAIL — the four names are unknown.

- [ ] **Step 3: Implement the four transforms**

They are kernels (nothing in source can build or read an opaque primitive):

```rust
unboxInt n :: Int -> Int# = __unbox_int n;
boxInt   w :: Int# -> Int = __box_int w;
unboxDouble n :: Double -> Double# = __unbox_double n;
boxDouble w :: Double# -> Double = __box_double w;
```

In the interpreter, `Int#` and `Double#` payloads are stored as arena values in
the SAME numeric shape the existing leaves use (`Value::Int` / `Value::Double`),
so the four instructions are copies with a type distinction the checker enforces
and the runtime does not need to duplicate. The `Value` enum does not grow.

- [ ] **Step 4: Verify, gate check, commit**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast > /tmp/opencode/raw.txt 2>&1
grep -E '^test .* FAILED' /tmp/opencode/raw.txt | grep -v '^test result' | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/now.txt
diff /tmp/opencode/baseline_gate.txt /tmp/opencode/now.txt && echo "GATE CLEAN"
git add -A rill-lang/src rill-lang/tests/literal_constructors.rs
git commit -m 'feat(rill-lang): the unbox/box transforms convert without a second representation'
```

Expected: both pass, `GATE CLEAN`.

---

### Task 7: Record the `fromInteger` transformer's known defect

**Files:**
- Test: `rill-lang/tests/literal_constructors.rs`
- Modify: `docs/superpowers/DOCS-GAPS.md` (one new OD row)

**Interfaces:**
- Consumes: nothing — this is a measurement, not a fix.
- Produces: the pinned reproduction step 2 must turn green.

- [ ] **Step 1: Write the test that pins the defect**

```rust
#[test]
fn the_transformer_works_by_hand_except_at_an_unknown_expectation() {
    // The transformer is an ordinary method and works when the position settles
    // its type. GHC 9.10.3 agrees with all three.
    assert_eq!(
        run("main = do { write (Just (show_integer (fromInteger (5 :: Integer)))) stdout; return () };"),
        "5"
    );
    assert_eq!(
        run("main = do { write (Just (show_integer (fromInteger (5 :: Integer) + fromInteger (6 :: Integer)))) stdout; return () };"),
        "11"
    );
    // ... and it ABORTS at an unknown expectation, where GHC answers 1. Step 2
    // replaces the method-site abort with a residual (spec §1.6); this
    // assertion then flips to a successful run.
    let err = check(
        "main = do { write (Just (show_integer (numerator ((1 :: Integer) % fromInteger (2 :: Integer))))) stdout; return () };",
    )
    .unwrap_err();
    assert!(
        err.contains("expected type is not concrete"),
        "the pinned defect must be the method-site abort, got: {err}"
    );
}
```

- [ ] **Step 2: Run it**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --test literal_constructors
```

Expected: pass. If the last assertion does not mention `expected type is not
concrete`, the mechanism moved — re-measure before editing the OD row.

- [ ] **Step 3: Add the OD row**

Append to `docs/superpowers/DOCS-GAPS.md` in the table's existing shape:

> **OD-61 — the `fromInteger` transformer aborts at an unknown expectation instead of deferring.** Written by hand, `fromInteger` is an ordinary `Num` method and works whenever the enclosing position settles its type. When the expected type is unresolved — `numerator ((1::Integer) % fromInteger 2)` — the method site reports `the expected type is not concrete`, where GHC 9.10.3 answers `1`. The abort is in `infer.rs` where `method_dispatch_key` returns `None`. Step 1 of the literal-constructor design PINS this measurement; step 2 replaces the abort with a residual that stages 2/3 spend. **Owner: step 2 of `2026-11-02-rill-lang-literal-constructors-design.md`.**

- [ ] **Step 4: Commit**

```bash
git add rill-lang/tests/literal_constructors.rs docs/superpowers/DOCS-GAPS.md
git commit -m 'test(rill-lang): pin the fromInteger transformer defect that step 2 must fix'
```

---

### Task 8: Prove the parallel structure left the suite alone

**Files:**
- Test: `rill-lang/tests/literal_constructors.rs`

**Interfaces:**
- Consumes: everything above.
- Produces: the step-1 exit proof.

- [ ] **Step 1: Write the exit test**

```rust
#[test]
fn step_one_added_primitives_and_changed_no_existing_behaviour() {
    // The exactness guarantees the spec forbids step 1 from touching (§8).
    assert_eq!(
        run("r :: Ratio Integer;\nr = 0.1;\nmain = do { write (Just (show_integer (numerator r))) stdout; write (Just \"/\") stdout; write (Just (show_integer (denominator r))) stdout; return () };"),
        "1/10"
    );
    // A 30-digit Integer literal is still exact through the OLD path.
    assert_eq!(
        run("main = do { write (Just (show_integer 123456789012345678901234567890)) stdout; return () };"),
        "123456789012345678901234567890"
    );
    // And the new primitives agree with it about the same value's shape.
    assert_eq!(
        run("main = do { write (Just (show_int (integerTag 123456789012345678901234567890))) stdout; write (Just \",\") stdout; write (Just (show_int (integerMagnitudeBytes 123456789012345678901234567890))) stdout; return () };"),
        "1,16"
    );
}
```

- [ ] **Step 2: Run the full gate**

```bash
RUST_MIN_STACK=33554432 cargo test -p rill-lang --features dsp --no-fail-fast \
  > /tmp/opencode/final_raw.txt 2>&1
grep -E '^test result:' /tmp/opencode/final_raw.txt | awk '{p+=$4; f+=$6} END {print "passed="p" failed="f}'
grep -E '^test .* FAILED' /tmp/opencode/final_raw.txt | grep -v '^test result' \
  | sed 's/ \.\.\. FAILED//;s/^test //' | sort > /tmp/opencode/final.txt
diff /tmp/opencode/baseline_gate.txt /tmp/opencode/final.txt && echo "GATE CLEAN"
```

Expected: `failed=26`, `GATE CLEAN`. The pass count RISES by the new tests; that
is expected — the gate is a name set.

- [ ] **Step 3: Run the other gates**

```bash
cargo clippy -p rill-lang --features dsp -- -D warnings
cargo fmt --check
```

Expected: clean. If clippy objects to a new instruction's shape, name the type
rather than adding an allow.

- [ ] **Step 4: Commit**

```bash
git add rill-lang/tests/literal_constructors.rs
git commit -m 'test(rill-lang): prove step 1 is parallel and changed no existing behaviour'
```

---

## Self-Review

**Spec coverage.** §1.1 (Core shapes) and §1.2 (boundaries, byte lengths) → Tasks 4–5, pinned as expected VALUES. §1.3 (`#`/`newtype` absent) → Task 2 (lexing) and Task 3 (`data` only). §1.4 (opaque) → Task 3. §1.6 (`fromInteger`) → Task 7 (pinned, not fixed; the fix is step 2 by spec §2.2). §2.3 (step 1 = primitives, syntax, transforms, the choice rule proven by functions, NO ADT) → Tasks 2–6. §2.6 (`BigInt` arithmetic + 8-byte padding) → Task 5. §8's test table → Tasks 2, 4, 5, 6, 8, one row each.

**Deliberate non-coverage, so it is not a gap by accident.** `IS`/`IP`/`IN`/`I#`/`D#` and the removal of the scalar `Integer` leaf belong to step 2 (spec §2.2, §2.4). The `fromInteger` deferral is step 2 (§1.6). Pattern literals are step 2 (§2.4). `Int`/`Double` becoming real ADTs is out of all three steps (§6.6). `2#`'s lowering into a stored primitive payload is step 2; step 1 lexes the form and pins its range.

**No placeholders.** No TBD. The one genuinely open item — when `D#` is introduced (spec §6.4) — does not block step 1, because step 1 needs only the `Double#` primitive and the two `Double` transforms, both of which are in Tasks 3 and 6.

**Type consistency.** `integerTag : Integer -> Int` (Task 4) and
`integerMagnitudeBytes : Integer -> Int` (Task 5) are separate functions over the
same argument shape, used by Task 8's exit test. `unboxInt`/`boxInt`/
`unboxDouble`/`boxDouble` (Task 6) take and return the named primitive types from
Task 3. None of these is the `fromInteger` transformer, and none is a
constructor — that distinction is what §2.1a fixes.

**Proportion.** The plan is the decisions an implementer cannot make alone: the
exact kernel names, the exact expected strings, the measured boundaries, and the
gate procedure. Bodies appear only where the answer is a measured constant
(`to_i64().is_some()`, `(bits + 63) / 64 * 8`).
