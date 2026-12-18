//! `Int` and `Integer` arithmetic differ BY NATURE.
//!
//! A single operation with a `target` tag cannot express that: the unary
//! operations carry no tag and read their operand untagged, so `Int`'s
//! `abs`/`negate` silently compute as `Integer`. Every value below was measured
//! on GHC 9.10.3 (`-XHaskell2010 -O0`) and is the behaviour rill must reproduce.

#[path = "../tests/common/mod.rs"]
mod common;
use common::*;

/// `Int` wraps and stays `Int`; `Integer` is exact, on the SAME digits.
#[test]
fn int_negate_wraps_and_integer_negate_is_exact() {
    let w = eval("f x = negate x :: Int;", "f (-9223372036854775808)").unwrap();
    assert_int(&w, &out_value(&w), i64::MIN);

    let w = eval("g x = negate x :: Integer;", "g (-9223372036854775808)").unwrap();
    assert_eq!(
        integer_value(&w, &out_value(&w)),
        num_bigint::BigInt::from(9223372036854775808i128)
    );
}

/// `abs` of `Int`'s minimum stays NEGATIVE — GHC does that, and so must rill.
#[test]
fn int_abs_of_minimum_stays_negative() {
    let w = eval("f x = abs x :: Int;", "f (-9223372036854775808)").unwrap();
    assert_int(&w, &out_value(&w), i64::MIN);
}

/// Binary arithmetic: `Int` wraps, `Integer` is exact, on IDENTICAL operands.
#[test]
fn int_add_wraps_and_integer_add_is_exact() {
    let w = eval("f x y = x + y :: Int;", "f 9223372036854775807 1").unwrap();
    assert_int(&w, &out_value(&w), i64::MIN);

    let w = eval("g x y = x + y :: Integer;", "g 9223372036854775807 1").unwrap();
    assert_eq!(
        integer_value(&w, &out_value(&w)),
        num_bigint::BigInt::from(9223372036854775808i128)
    );
}

/// `Ratio` is the MODEL: its `Num` is already a source body, so it must keep
/// working unchanged after its siblings stop being compiler kernels.
#[test]
fn ratio_arithmetic_still_works() {
    let mut w = eval("", "show ((1 % 2) + (1 % 3) :: Rational)").unwrap();
    assert_eq!(out_text(&mut w), "5 % 6");
}

/// No instance slot is a compiler kernel any more: every method has a body.
///
/// This is a compile-time assertion as much as a runtime one — with
/// `DictSlot` reduced to its `Fragment` variant, a `Kernel` slot cannot be
/// constructed at all.
#[test]
fn every_instance_method_has_a_body() {
    let ir =
        crate::compile_eval::<f32, 256>("", "1 + 2 :: Int", crate::mode::Mode::Realtime).unwrap();
    for d in &ir.dicts {
        for slot in &d.methods {
            assert!(
                matches!(slot, crate::arena::DictSlot::Fragment { .. }),
                "every method slot must be a compiled body, got {slot:?}"
            );
        }
    }
}

/// A call inside a definition sees the argument its parameter NAMES.
///
/// `f a b = a` is `f = \\a -> \\b -> a`, so `f "X" "Y"` is `"X"`. GHC 9.10.3
/// answers `"X"` (measured). rill answers `"Y"` — the LAST argument — because the
/// callee is inlined from a PRE-reduction body while the definition's own track
/// uses the post-reduction one.
#[test]
fn an_inlined_call_keeps_its_first_argument() {
    let mut w = eval("f a b = a;\ng = f \"X\" \"Y\";", "g").unwrap();
    assert_eq!(out_text(&mut w), "X");
}

/// The same, one arity up — the defect is not specific to two parameters.
#[test]
fn an_inlined_call_of_three_keeps_its_first_argument() {
    let mut w = eval("f a b c = a;\nh = f \"X\" \"Y\" \"Z\";", "h").unwrap();
    assert_eq!(out_text(&mut w), "X");
}

/// The COMPILED body lives beside the source, never in place of it.
///
/// `ModuleInfo::bodies` is the text every `span` points at, and the reducer
/// INLINES across call sites — measured, `even2` grew 1133 -> 2078 characters
/// because `odd2` was unfolded into it. Writing that back makes `bodies` a mix
/// of original and unfolded text, so "the declaration at index i" means two
/// different bodies depending on when it is read, and a later inlining of
/// `odd2` sees a body that already contains a copy of itself.
///
/// The fix is two tables: the source stays, the compiled form is keyed by the
/// source's index.
#[test]
fn the_source_body_survives_reduction() {
    use crate::mode::Mode;

    let src = "module M where\nf a b = a;\ng = f 1.0 2.0;";
    let toks = crate::lexer::tokenize(src).unwrap();
    let mut p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    crate::desugar::desugar_program(&mut p, crate::types::ty::ModuleId::default()).unwrap();
    let mut typed = crate::types::infer::infer_module(&p, Mode::Realtime).unwrap();

    let before: Vec<String> = typed
        .type_env
        .own_bodies(typed.module)
        .iter()
        .map(|d| format!("{:?}", d.body()))
        .collect();
    typed.ast = crate::reduce::reduce_with_cafs_mode(
        &typed.ast,
        &typed.type_env,
        typed.module,
        &|n: &str| typed.type_env.is_caf(n, typed.module),
        typed.mode,
    );
    let after: Vec<String> = typed
        .type_env
        .own_bodies(typed.module)
        .iter()
        .map(|d| format!("{:?}", d.body()))
        .collect();

    assert_eq!(
        before, after,
        "reduction must not rewrite the source a span points at"
    );
}

/// An `Int` operation keeps the `Int` TRACK even when the exact result does not
/// fit — the payload decides nothing, the STATIC type decides everything.
///
/// `data Int = I# Int#` and `data Integer = IS Int# | IP ByteArray# | IN ByteArray#`
/// both hold an `Int#` under tag 0 (measured on GHC 9.10.3: `a = I# 42#`,
/// `b = IS 42#`), so the runtime payload CANNOT tell the two types apart. GHC
/// does not try: the choice is static, made where the type is known.
///
/// Measured before this: `abs ((-9223372036854775808) :: Int)` produced
/// `Sum(tag=1, [Bytes([128,0,…])])` — the big `IP` form of `+2^63` — because the
/// interpreter decoded every `Int#` payload as an `Integer`. `wrapping_abs`,
/// which is the correct `Int` answer, was therefore unreachable for exactly the
/// operand it exists for.
#[test]
fn an_int_unary_operation_stays_on_the_int_track() {
    let w = eval("f x = abs x :: Int;", "f (-9223372036854775808)").unwrap();
    assert_int(&w, &out_value(&w), i64::MIN);

    let w = eval("f x = negate x :: Int;", "f (-9223372036854775808)").unwrap();
    assert_int(&w, &out_value(&w), i64::MIN);

    // The SAME digits as `Integer` are exact and must not wrap.
    let w = eval("g x = abs x :: Integer;", "g (-9223372036854775808)").unwrap();
    assert_eq!(
        integer_value(&w, &out_value(&w)),
        num_bigint::BigInt::from(9223372036854775808i128)
    );
}
