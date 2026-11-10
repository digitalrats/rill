# Literals Are Constructed: `I#` / `D#` as Declared Constructors — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Every value of a lifted type is built by that type's constructor, exactly as GHC builds it. `Int` becomes `data Int = I# Int#` and `Double` becomes `data Double = D# Double#`, so a literal of either type is a constructor over an unboxed payload — the shape `Integer` (`IS Int#`) already has — instead of a bare arena constant that no constructor produced.

**Architecture:** rill's `PRIMITIVES` module is tokenized with `allow_hash_names: true`, which is the compiler-spelling channel GHC's own `ghc-prim` uses: it may write `Int#` where user code may not. `Integer` already proves the mechanism end to end (`data Integer = IS Int# | …`, registered as `Con("Integer", [])`, literal emitted as `ValueConstructSum { ctor: 0, payload: [leaf] }`). This plan extends that same declaration to `Int` and `Double`, removes the scalar registrations that would shadow them, and rebuilds the box/unbox pair as ordinary functions over the constructor — which is what they are in GHC (`box w = I# w`, `unbox (I# w) = w`). No `MagicHash` is added to rill: user code still cannot spell `Int#`, which is also true of GHC without `-XMagicHash`.

**Tech Stack:** Rust, `rill-lang`. No new dependencies.

**Spec:** `docs/superpowers/DOCS-GAPS.md` rows OD-110 (brace literal with no constructor) and OD-111 (literals bypass the constructor shape `Integer` already uses).

## Global Constraints

- **The criterion is GHC 9.10.3** (`/home/mikek/.ghcup/bin/ghc`). Every rule below was measured, not reasoned.
- **No `MagicHash` is added to rill.** `#`-names remain legal only inside `PRIMITIVES`. A user program cannot spell `Int#`, `Double#` or `Addr#` — GHC without `-XMagicHash` cannot either.
- **Gate:** `RUST_MIN_STACK=33554432 cargo test -r -p rill-lang --features dsp --no-fail-fast`. Compare the **set** of failing names, never the count. Baseline is **1543 passed / 31 failed**, set at `/tmp/opencode/base_names.txt`.
- **A test encoding divergence from GHC is corrected to GHC's behaviour**, not preserved.
- Commit messages: one line, single quotes, English. Code, comments and docs in English.
- No leftover `rill-lang/tests/zz_*.rs`. Back up to `/tmp/opencode` before any destructive action.
- `rill-core` is not touched.
- **Every deviation from the baseline set is zero.** A name that starts passing is recorded as progress; a name that starts failing is a defect in this work.

## Measured facts

| # | Fact | Measurement |
|---|---|---|
| 1 | `#`-names ARE legal inside `PRIMITIVES` | `data ZInt = ZI# Int#;` → `tokenize_with(src, true)` yields `Ident("ZI#") Ident("Int#")`, `parse` yields `1 decls` |
| 2 | A `data` declaration over a `Prim` payload REGISTERS fully | `env.vty_of_name("ZInt")` → `Con("ZInt", [])`; `env.type_of_ctor("ZI#")` → `Some("ZInt")`; the field is `Prim("Int#")` |
| 3 | A scalar registration SHADOWS the `data` declaration | `type_entry` (`ty.rs:4346`) checks `scalars` first: with `data Int = I# Int#;` AND `("Int", ValueTy::Int, …)` both live, `vty_of_name("Int")` was `Some(Int)`. Removing the scalar row made it `Some(Con("Int", []))` |
| 4 | GHC declares both as constructors over unlifted payloads | `:t I#` → `Int# -> Int`; `:t D#` → `Double# -> Double`; `type Int :: *; data Int = I# Int#`; `type Double :: *; data Double = D# Double#` |
| 5 | box/unbox are ordinary FUNCTIONS, not extra primitives | `box :: Int# -> Int; box w = I# w` and `unbox :: Int -> Int#; unbox (I# w) = w` both compile; Core is `box = \w -> I# w`, `unbox = \ds -> case ds of { I# w -> w }` |
| 6 | A function may take, return and compose an unlifted type | `use :: Int -> Int#; arith :: Int -> Int#; arith n = unbox n +# 1#` both ACCEPTED |
| 7 | A LIFTED value does NOT satisfy an unlifted slot | GHC: `I# (1 :: Int)` → `Couldn't match expected type 'Int#' with actual type 'Int'`; `IS 1` → `Couldn't match a lifted type with an unlifted type`. rill: identical rejection |
| 8 | A string literal does NOT satisfy `Addr#` without `MagicHash` | GHC: `g :: Addr# -> Int; a = g "abc"` → `Couldn't match type '[Char]' with 'Addr#'`; `g "abc"#` → ACCEPTED |
| 9 | `Integer` is the working model | `emit_integer_constructor` (`lower.rs:946`) emits the payload leaf, then `ValueConstructSum { ctor: 0, payload: vec![payload] }` |
| 10 | The property is already pinned by a failing test | `gap_od64_double_is_a_constructor::a_double_literal_is_a_constructor_over_an_unboxed_payload` FAILS today: `got: ["ValueConstDouble { dst: 0, value: 1.5 }"]`. It is line 21 of `/tmp/opencode/base_names.txt` |
| 11 | `ValueTy::Int` is genuinely the LIFTED `Int` | `unify_value(Var, Int)` → ok; `unify_value(Var, Prim("Int#"))` → error; `unify_value(Int, Prim("Int#"))` → error |
| 12 | A brace literal is not a standalone expression | GHC: `z = { x = 1.0 }` → `parse error on input '{'`, with or without a signature |
| 13 | A bare type name is illegal in term position when the constructor differs | GHC: `data R = MkR { x }`; `z = R` → `Illegal term-level use of the type constructor 'R'` |

**Fact 7 and fact 8 together close OD-111 as NOT-A-DEFECT:** rill already matches GHC on every shape the language can spell. There is nothing to implement there; the row is corrected rather than coded.

## rill's position, measured

| form | rill today | `ValueTy` rill gives it | GHC |
|---|---|---|---|
| `1 :: Integer` | `Sum(0, [Value::Int])` ✅ | `Con("Integer",[])` | `IS 1#` |
| `1 :: Int` | leaf `Value::Int(i64)` ❌ | `Int` (lifted scalar) | `I# 1#` |
| `1.0 :: Double` | leaf `Value::Double(f64)` ❌ | `Double` (lifted scalar) | `D# 1.0##` |
| `"abc"` | leaf `Value::String` | `String` (lifted scalar) | `unpackCString# "abc"#` |
| `z = { x: 1.0 }` | accepted, defaults to `Double` ❌ | — | parse error |
| `z = R`, `data R = MkR {…}` | accepted ❌ | — | `Illegal term-level use` |
| `IS 1` / `I# 1` | rejected ✅ | — | rejected |
| `__integer_from_bytes "abc"` | rejected ✅ | — | rejected without `MagicHash` |

## Review Focus

1. **`ValueTy::Int` is read in 71 places and `ValueTy::Double` in 231** (`rill-lang/src`; 16 + 76 of them in `infer.rs`). They denote the LIFTED types and stay — the change is which arena node the literal produces, not what the type means. Fact 11 is the reason: `ValueTy::Int` unifies with a `*` variable, so it is `Int`, never `Int#`.
2. **A hardcoded `ValueTy::Int` in a kernel is the real blocker.** `Kernel::UnboxInt` / `BoxInt` (`infer.rs` ~8691) state `(ValueTy::Int, ValueTy::Prim("Int#"))` as a fixed pair. Once `Int` is a declared `data` type, a mismatched pair makes the Prelude fail to type-check against itself — measured: `__unbox_int` then reports `` cannot unify value type Con("Int", []) with Int `` on the Prelude's own `unboxInt` signature.
3. **`is_ffi_scalar` / `is_buffer_element` are read by name, not by `vty`.** `Double` is the buffer element (`is_buffer_element("Double")` is asserted in `type_names.rs`). Removing the scalar row must keep those predicates answering for `Double`, or `FixedBuffer Double` stops being a buffer.
4. **The arena is fixed-capacity.** Wrapping each literal adds a slot. `subtree_size` must account for it or programs that fit today exhaust the arena.
5. **Fact 7 forbids the convenient shortcut.** A literal must not be handed to `I#` as-is: `I# (1 :: Int)` is an error in GHC. The literal's payload comes from desugaring (`fromInteger`), which rill already models in `emit_integer_constructor`.

---

## File structure

| File | Responsibility |
|---|---|
| `rill-lang/src/parser.rs` | reject a brace literal with no left-hand constructor (OD-110) |
| `rill-lang/src/types/ty.rs` | `data Int = I# Int#;` / `data Double = D# Double#;` in `PRIMITIVES`; remove the two scalar rows; keep `is_ffi_scalar`/`is_buffer_element` answering |
| `rill-lang/src/types/infer.rs` | `infer_ref_inner`'s bare-type-name guard; the box/unbox kernels state the constructor's types |
| `rill-lang/src/lower.rs` | `emit_int_constructor` / `emit_double_constructor` modelled on `emit_integer_constructor`; the bare-type-name guard's mirror |
| `rill-lang/src/backend/interp.rs` | readers that see through `I#`/`D#` |
| `rill-lang/tests/brace_literal.rs`, `rill-lang/tests/literals_are_constructed.rs` | new pins |

---

### Task 1: Reject a brace literal that has no constructor (OD-110)

**Files:**
- Modify: `rill-lang/src/parser.rs` (the `LBrace` arm of the primary-expression parser, ~2424 `parse_record_or_map`, caller ~2646)
- Test: `rill-lang/tests/brace_literal.rs` (create)

**Interfaces:**
- Consumes: nothing.
- Produces: no new API.

- [ ] **Step 1: Write the failing test**

```rust
//! OD-110: a brace literal is a SUFFIX, not an expression (Haskell 2010 §3.15).
//! GHC 9.10.3: `z = { x = 1.0 }` is `parse error on input '{'`, with or without
//! a signature; `z = { }` likewise.

fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_brace_literal_without_a_constructor_is_rejected() {
    assert!(!err("data R = R { x: Double };\nz = { x: 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn a_signature_does_not_make_a_brace_literal_legal() {
    assert!(!err("data R = R { x: Double };\nz :: R;\nz = { x: 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn an_empty_brace_literal_is_rejected() {
    assert!(!err("data R = R { };\nz = { };\nmain = 1.0;").is_empty());
}

#[test]
fn a_constructed_brace_literal_still_works() {
    assert!(err("data R = R { x: Double };\nz = R { x: 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn a_map_literal_still_works() {
    // rill's own `{ "k": v }` spelling — the control that says the map arm is
    // not the record arm.
    assert!(err("m = { \"a\": 1.0 };\nmain = 1.0;").is_empty());
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p rill-lang --features dsp --test brace_literal`
Expected: the three rejection tests FAIL (`got: ""`); the two controls PASS.

- [ ] **Step 3: Require a left-hand constructor**

In `parser.rs` the primary-expression parser has an `LBrace` arm calling `parse_record_or_map`. The record spelling is only legal in the `constr { … }` SUFFIX position, which the APPLY loop reaches. Remove the primary `LBrace` arm for the RECORD case, keeping the map case (its first token inside the brace is a STRING). If the two cannot be told apart before the name is read, distinguish them by the first inner token, as the map arm already does.

- [ ] **Step 4: Run to verify it passes**

Run: `cargo test -p rill-lang --features dsp --test brace_literal`
Expected: 5 passed. Then `--test collections_map_set --test data_records` must stay green.

- [ ] **Step 5: Run the gate and diff**

Run the gate, then `comm -13 /tmp/opencode/base_names.txt /tmp/opencode/after_t1.txt`
Expected: **empty**.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/parser.rs rill-lang/tests/brace_literal.rs
git commit -m 'fix(rill-lang): reject a brace literal that has no constructor'
```

---

### Task 2: A bare type name is not a value

**Files:**
- Modify: `rill-lang/src/types/infer.rs` (`infer_ref_inner`'s `DataInfo` arm ~7480), `rill-lang/src/lower.rs` (the `is a data type, not a value` guard ~8221)
- Test: `rill-lang/tests/literals_are_constructed.rs` (create)

**Interfaces:**
- Consumes: Task 1.
- Produces: no new API.

- [ ] **Step 1: Write the failing test**

```rust
//! A type name is not a value (Haskell 2010 §1.4). GHC 9.10.3:
//!   data R = MkR { x } ; z = R   →  Illegal term-level use of the type
//!                                   constructor 'R'
//! while the CONSTRUCTOR name is an ordinary function: `:t R` → `Double -> R`.

fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_type_name_whose_constructor_differs_is_not_a_value() {
    assert!(!err("data R = MkR { x: Double };\nz = R;\nmain = 1.0;").is_empty());
}

#[test]
fn a_sum_type_name_is_not_a_value() {
    assert!(!err("data R = A Int | B Int;\nz = R;\nmain = 1.0;").is_empty());
}

#[test]
fn an_opaque_type_name_is_not_a_value() {
    assert!(!err("data World;\nz = World;\nmain = 1.0;").is_empty());
}

#[test]
fn a_constructor_sharing_the_type_name_is_not_reported_as_a_type_name() {
    let e = err("data R = R { x: Double };\nz = R;\nmain = 1.0;");
    assert!(!e.contains("is a data type"), "got: {e}");
}
```

- [ ] **Step 2: Run to verify it fails**

Expected: the three rejection tests FAIL; the control PASSES.

- [ ] **Step 3: Report the bare type name**

In `infer_ref_inner`'s `DataInfo` arm, the `ctors.len() == 1` case returns the type as a value. Make it: if the single constructor's name equals `name`, treat it as the constructor (a function value — Task 5 gives it a type); otherwise `` format!("illegal term-level use of the type constructor `{name}`") ``. Mirror the decision in `lower.rs`.

- [ ] **Step 4: Run to verify it passes**

Expected: 4 passed.

- [ ] **Step 5: Run the gate and diff.** Expected: **empty**.

- [ ] **Step 6: Commit**

```bash
git add rill-lang/src/types/infer.rs rill-lang/src/lower.rs rill-lang/tests/literals_are_constructed.rs
git commit -m 'fix(rill-lang): report a bare type name used as a value'
```

---

### Task 3: `Int` and `Double` are declared constructors over their payloads

This is the task that closes the literal defect. Measured basis: facts 1–5, 9, 10, 11.

**Files:**
- Modify: `rill-lang/src/types/ty.rs` — add `data Int = I# Int#;` and `data Double = D# Double#;` to `PRIMITIVES` (beside `data Integer = …`); delete the `("Int", ValueTy::Int, true, false)` and `("Double", ValueTy::Double, true, true)` rows from the scalar table (`~2826`); make `is_ffi_scalar`/`is_buffer_element` still answer for both names
- Modify: `rill-lang/src/types/infer.rs` — the `UnboxInt`/`BoxInt` and `UnboxDouble`/`BoxDouble` kernel arms (`~8691`) must name the constructor type, not a hardcoded `ValueTy::Int`
- Modify: `rill-lang/src/lower.rs` — `emit_int_constructor` / `emit_double_constructor`, modelled on `emit_integer_constructor` (`~946`)
- Modify: `rill-lang/src/backend/interp.rs` — readers that must see through `I#`/`D#`
- Test: `rill-lang/tests/literals_are_constructed.rs`

**Interfaces:**
- Consumes: `emit_integer_constructor` (`lower.rs:946`) — the exact shape to copy.
- Produces: `Lowerer::emit_int_constructor(&mut self, v: i64) -> usize`, `Lowerer::emit_double_constructor(&mut self, v: f64) -> usize`.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn int_and_double_are_declared_data_types_over_unlifted_payloads() {
    // GHC: `data Int = I# Int#`, `data Double = D# Double#` (fact 4).
    let env = rill_lang::types::ty::TypeEnv::with_builtins_mode(rill_lang::mode::Mode::Complete);
    assert_eq!(
        env.vty_of_name("Int"),
        Some(rill_lang::types::ty::ValueTy::Con("Int".into(), vec![]))
    );
    assert_eq!(
        env.vty_of_name("Double"),
        Some(rill_lang::types::ty::ValueTy::Con("Double".into(), vec![]))
    );
    // The constructors exist and belong to their types.
    assert_eq!(env.type_of_ctor("I#"), Some("Int"));
    assert_eq!(env.type_of_ctor("D#"), Some("Double"));
}

#[test]
fn an_int_literal_is_built_by_its_constructor() {
    // The shape `Integer` already has (fact 9), and the property the existing
    // `gap_od64_double_is_a_constructor` test pins for `Double`.
    let ir = rill_lang::compile("z :: Int;\nz = 1;\nmain = 1.0;", rill_lang::mode::Mode::Complete)
        .expect("must compile");
    let all: String = ir
        .value_blocks
        .iter()
        .flat_map(|b| b.instrs.iter())
        .map(|i| format!("{i:?}"))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        all.contains("ValueConstructSum"),
        "GHC builds `I# 1#`, so the literal must be a constructor over a payload; got:\n{all}"
    );
}

#[test]
fn integer_is_still_the_model() {
    let env = rill_lang::types::ty::TypeEnv::with_builtins_mode(rill_lang::mode::Mode::Complete);
    assert_eq!(
        env.vty_of_name("Integer"),
        Some(rill_lang::types::ty::ValueTy::Con("Integer".into(), vec![]))
    );
}

#[test]
fn a_lifted_value_still_does_not_satisfy_an_unlifted_slot() {
    // Fact 7, the negative control: `boxInt 1` must stay an error, because that
    // is exactly what GHC answers for `I# (1 :: Int)`.
    assert!(!err("z :: Int;\nz = __box_int 1;\nmain = 1.0;").is_empty());
}
```

- [ ] **Step 2: Run to verify it fails**

Expected: `int_and_double_are_declared_data_types_over_unlifted_payloads` FAILS (`Some(Int)` / `Some(Double)` today). Controls pass.

- [ ] **Step 3: Declare the wrappers, drop the scalars, rebuild the readers**

Add to `PRIMITIVES`, next to `Integer`:

```haskell
data Int = I# Int#;
data Double = D# Double#;
```

Keep the `Prim` registrations for `Int#`/`Double#`/`ByteArray#` exactly as they are — `data Int#;` would make them lifted, which is the measured defect the registry comment describes.

Delete the two lifted scalar rows. `type_entry` checks `scalars` first (fact 3), so leaving them makes the declarations dead.

Preserve `is_ffi_scalar("Double")` and `is_buffer_element("Double")`: they classify a NAME for the FFI and buffer paths, and `type_names.rs` asserts both. Answer them from the declared type rather than from the row that is going away.

In `lower.rs`, build a lifted literal exactly as `emit_integer_constructor` does — emit the payload leaf, then `ValueConstructSum { ctor: 0, payload: vec![payload] }`. In `infer.rs`, the four conversion kernels must name the constructor's types rather than hardcoding `ValueTy::Int`/`ValueTy::Double` (Review Focus 2 is the failure mode).

Convert the `backend/interp.rs` readers the gate names. A `Sum(0, [leaf])` with one payload field IS the number for arithmetic, comparison and printing; do not add a second representation.

- [ ] **Step 4: Run the test and the gate**

Expected: the new tests pass; `gap_od64_double_is_a_constructor::a_double_literal_is_a_constructor_over_an_unboxed_payload` (fact 10, failing in the baseline) PASSES; `comm -13 /tmp/opencode/base_names.txt /tmp/opencode/after_t3.txt` is **empty**. If it cannot be driven to empty, stop and report which readers cannot be converted rather than keeping two representations.

- [ ] **Step 5: Commit**

```bash
git add -A
git commit -m 'feat(rill-lang): declare Int and Double as constructors over unboxed payloads'
```

---

### Task 4: The constructor name is an ordinary function

**Files:**
- Modify: `rill-lang/src/types/infer.rs` (the `DataInfo` arm's same-name constructor) and `rill-lang/src/lower.rs`
- Test: `rill-lang/tests/literals_are_constructed.rs`

**Interfaces:**
- Consumes: Task 2, which stopped reporting the same-name case as a bare type.

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn a_constructor_name_is_not_reported_as_a_bare_type() {
    // GHC: `data R = R { x :: Double }`; `:t R` → `Double -> R` (fact 13).
    // rill currently ACCEPTS `z = R` and then recurses without bound on use.
    let e = err("data R = R { x: Double };\nz = R;\nmain = 1.0;");
    assert!(
        e.is_empty() || !e.contains("is a data type"),
        "the constructor name must not be reported as a bare type, got: {e}"
    );
}
```

- [ ] **Step 2: Run it.** It passes today; the real defect is the unbounded recursion on use, so Step 3 pins that.

- [ ] **Step 3: Give the constructor its function type and stop the recursion**

In `infer_ref_inner` the same-name case must return the constructor's curried payload type (`Double -> R` for `R`), and lowering must build the equivalent closure rather than recursing on the name. Then this must hold:

```rust
#[test]
fn a_bare_constructor_applied_to_its_payload_is_a_value() {
    assert_eq!(
        run("data R = R { x: Double };\nz = R 1.0;\nmain = do { write (Just (show (z.x))) stdout; return () };"),
        "1.0"
    );
}
```

where `run` compiles and executes, as in the neighbouring test files.

- [ ] **Step 4: Run; then the gate.** Expected: **empty**.

- [ ] **Step 5: Commit**

```bash
git add -A
git commit -m 'fix(rill-lang): type a constructor name as the function it is'
```

---

### Task 5: Close OD-110 and correct OD-111

**Files:**
- Modify: `docs/superpowers/DOCS-GAPS.md`
- Test: `rill-lang/tests/literals_are_constructed.rs`

- [ ] **Step 1: Add the summary pin**

```rust
#[test]
fn no_lifted_value_exists_without_its_constructor() {
    for (name, src) in [
        ("brace without ctor", "data R = R { x: Double };\nz = { x: 1.0 };\nmain = 1.0;"),
        ("bare type name", "data R = MkR { x: Double };\nz = R;\nmain = 1.0;"),
    ] {
        assert!(!err(src).is_empty(), "{name} must be rejected");
    }
    // and the positive side: the constructors exist and build the values
    let env = rill_lang::types::ty::TypeEnv::with_builtins_mode(rill_lang::mode::Mode::Complete);
    for (ty, ctor) in [("Int", "I#"), ("Double", "D#"), ("Integer", "IS")] {
        assert_eq!(
            env.vty_of_name(ty),
            Some(rill_lang::types::ty::ValueTy::Con(ty.into(), vec![])),
            "`{ty}` must be a declared data type"
        );
        assert_eq!(env.type_of_ctor(ctor), Some(ty), "`{ctor}` must be `{ty}`'s constructor");
    }
}
```

- [ ] **Step 2: Run it.** A failure means a path from Tasks 1–4 was not closed.

- [ ] **Step 3: Update the register**

- **OD-110** status becomes `closed —` naming the parser guard, the inference guard, the gate numbers and the test files.
- **OD-111** is CORRECTED, not closed as fixed. Measured: rill already matches GHC on every spellable shape. `I# (1 :: Int)` → `Couldn't match expected type 'Int#' with actual type 'Int'`; `IS 1` → `Couldn't match a lifted type with an unlifted type`; `g "abc"` into an `Addr#` slot → `Couldn't match type '[Char]' with 'Addr#'`; `g "abc"#` is ACCEPTED but needs `MagicHash`, which rill deliberately does not add. So "a literal's type never resolves to unlifted" is not a defect — it is GHC's behaviour without `-XMagicHash`. The defect that WAS real is the one this plan fixed: `Int`/`Double` literals bypassed the constructor shape `Integer` already used.

- [ ] **Step 4: Commit**

```bash
git add docs/superpowers/DOCS-GAPS.md rill-lang/tests/literals_are_constructed.rs
git commit -m 'docs(rill-lang): close OD-110 and correct OD-111 against GHC without MagicHash'
```

---

## Follow-up, out of scope

- **`Char` and `String = [Char]`.** GHC has `data Char = C# Char#` and `type String = [Char]`; rill has neither a `Char` type nor character literals (the lexer rejects `'`), and `String` is a scalar leaf. Measured and recorded.
- **`fromRational` for a `Rational` target.** GHC keeps `:% (IS 1#) (IS 1#)`; rill needs the same treatment `Double` gets here.
- **Infix constructors** (`data R a = a :% a`), which is how GHC declares `Ratio`.
- **Deleting the four `__box_*`/`__unbox_*` primitives.** GHC has no such primitives — `box`/`unbox` are functions over the constructor (fact 5). Measured working inside `PRIMITIVES`: `zbox w :: Int# -> ZInt = ZI# w;` is ACCEPTED and composes. Replacing the primitives with that spelling is a separate cleanup; it has no consumer pressure until the constructors exist.
