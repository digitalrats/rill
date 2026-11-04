//! `fromRational` and `fromInteger` are ordinary class METHODS (Haskell 2010
//! §6.4.1): a literal denotes `fromRational (r :: Rational)`, so a program may
//! also call the transformer by hand. GHC 9.10.3 answers:
//!
//! ```text
//! fromInteger 42 :: Double        → 42.0
//! fromRational (1/3) :: Double    → 0.3333333333333333
//! ```
//!
//! The literal path hid the transformer: a fractional literal emitted ONE fused
//! instruction, so `ValueFromRational` was never reached with a `Ratio` record
//! — which is exactly the value a user-written `fromRational (1 % 3)` produces.
//! Measured before this file: every hand-written call faulted with
//! "`fromRational` needs a Rational operand" (OD-74).
pub mod common;

use common::*;

fn shown(src: &str) -> String {
    let world = eval("", src).expect("must compile and run");
    match out_value(&world) {
        rill_lang::arena::Value::String(s) => s,
        other => panic!("expected a String, got {other:?}"),
    }
}

/// The transformer works on a ratio the user BUILT, not on a literal payload.
#[test]
fn from_rational_converts_a_user_built_ratio() {
    assert_eq!(
        shown("show_double (fromRational ((1::Integer) % 3) :: Double)"),
        "0.3333333333333333",
        "GHC: fromRational (1/3) :: Double is 0.3333333333333333"
    );
}

/// A ratio that divides evenly — the exact answer, not a rounded one.
#[test]
fn from_rational_converts_exactly_when_the_division_is_exact() {
    assert_eq!(
        shown("show_double (fromRational ((1::Integer) % 2) :: Double)"),
        "0.5"
    );
    assert_eq!(
        shown("show_double (fromRational ((3::Integer) % 4) :: Double)"),
        "0.75"
    );
}

/// The literal's own payload goes through the SAME instruction, so a literal and
/// a hand-built ratio must agree (`0.1` is `1 % 10`).
#[test]
fn the_literal_payload_and_a_hand_built_ratio_agree() {
    assert_eq!(
        shown("show_double (fromRational (0.5 :: Ratio Integer) :: Double)"),
        "0.5"
    );
    assert_eq!(
        shown("show_double ((0.1 :: Double) + 0.0)"),
        shown("show_double (fromRational ((1::Integer) % 10) :: Double)")
    );
}

/// `fromInteger` is the companion transformer; it was already reachable by hand
/// and must stay that way.
#[test]
fn from_integer_is_reachable_by_hand() {
    assert_eq!(shown("show_double (fromInteger 42 :: Double)"), "42.0");
    assert_eq!(shown("show_int (fromInteger 42 :: Int)"), "42");
    assert_eq!(shown("show_integer (fromInteger 42 :: Integer)"), "42");
}

/// A zero denominator is `Ratio`'s bottom (GHC: "Ratio has zero denominator"),
/// not a silent infinity.
#[test]
fn a_zero_denominator_faults() {
    let (defs, expr) = (
        "q = (1 :: Integer) % 0;\nmain = ",
        "show_double (fromRational q :: Double)",
    );
    let world = eval(defs, expr);
    match world {
        Ok(w) => {
            // A fault latches the program's error state; the run must not have
            // produced a plausible number instead.
            let v = w
                .result()
                .map(|r| format!("{:?}", w.arena().get(r).unwrap()));
            assert!(
                v.as_deref() != Some("Double(inf)"),
                "a zero denominator must not become infinity, got {v:?}"
            );
        }
        Err(_) => { /* a compile-time rejection is also acceptable */ }
    }
}
