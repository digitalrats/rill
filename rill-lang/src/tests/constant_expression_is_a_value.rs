//! A constant expression is a value, wherever it appears.
//!
//! GHC has no separate notion of "constant position": `lowpass (1000.0 * 2.0)
//! (0.5 + 0.2) x` passes the same value as `lowpass 2000.0 0.7 x`. rill's
//! scalar-parameter path used to accept only a LITERAL or a named parameter
//! reference, so any reducible expression in that position was rejected:
//!
//! ```text
//! main = lowpass (1000.0 * 2.0) (0.5 + 0.2) (square 0.0 1.0 0.0);
//! → type error: param at position 0 of `lowpass` must be a constant or
//!   parameter reference
//! ```
//!
//! The cause was a SHAPE mismatch, not a policy: the parser nests an operator
//! application (`((*) 1000.0) 2.0`), while the constant folder matched only a
//! callee with two sibling arguments. Measured on GHC 9.10.3, the value is
//! `4000.7` — so folding is the correct behaviour, not an extension.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::{ffi::ForeignRegistry, register};
use common::*;

fn ffi() -> ForeignRegistry<f32> {
    let mut f = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut f);
    register::register_foreign_filters(&mut f);
    register::register_foreign_digital_effects(&mut f);
    f
}

fn buffer(src: &str) -> Vec<f32> {
    let (decls, expr) = src.rsplit_once("main = ").expect("main binding");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi()).expect("the program must compile");
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 256];
    assert!(prog.copy_buffer(r, &mut out));
    out.to_vec()
}

/// The folded form must equal the literal form BIT FOR BIT — the point is that
/// the arithmetic happens, not that some approximate value arrives.
#[test]
fn a_constant_expression_in_a_scalar_slot_folds() {
    let literal = buffer("main = lowpass 2000.0 0.7 (square 0.0 1.0 0.0);");
    let arith = buffer("main = lowpass (1000.0 * 2.0) (0.5 + 0.2) (square 0.0 1.0 0.0);");
    assert_eq!(
        arith, literal,
        "`(1000.0 * 2.0)` and `(0.5 + 0.2)` must fold to the values `2000.0` \
         and `0.7`; identical output to the literal form is the proof"
    );
}

/// A named constant that is itself arithmetic is still a constant.
#[test]
fn a_named_arithmetic_constant_folds() {
    let literal = buffer("main = lowpass 2000.0 0.7 (square 0.0 1.0 0.0);");
    let named = buffer("k = 1000.0 * 2.0; main = lowpass k 0.7 (square 0.0 1.0 0.0);");
    assert_eq!(named, literal, "a CAF holding arithmetic must fold");
}

/// All four numeric operators fold, including division and subtraction.
#[test]
fn every_numeric_operator_folds() {
    let literal = buffer("main = lowpass 500.0 0.7 (square 0.0 1.0 0.0);");
    for (label, expr) in [
        ("+", "(250.0 + 250.0)"),
        ("-", "(750.0 - 250.0)"),
        ("*", "(100.0 * 5.0)"),
        ("/", "(1000.0 / 2.0)"),
    ] {
        let src = format!("main = lowpass {expr} 0.7 (square 0.0 1.0 0.0);");
        assert_eq!(
            buffer(&src),
            literal,
            "`{label}` must fold: {expr} is the constant 500.0"
        );
    }
}

/// A genuine PARTIAL application is not a constant and must still be rejected:
/// one operator argument is a function, not a number.
#[test]
fn a_partial_operator_application_is_not_a_constant() {
    let src = "main = lowpass (1000.0 *) 0.7 (square 0.0 1.0 0.0);";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';');
    assert!(
        eval_with(decls, expr, ffi()).is_err(),
        "`(1000.0 *)` is a partially applied operator, not a number — it must \
         not silently fold to anything"
    );
}
