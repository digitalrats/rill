//! OD-64: a floating literal at a FIXED type commits to that type and never
//! widens to `Num`; a fractional literal at a merely-`Num` context is a type
//! error. Every assertion is the GHC 9.10.3 answer (measured with
//! `-ddump-ds-preopt`), so each goes green only when the row is closed.

use rill_lang::mode::Mode;

fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

/// A fractional literal at a `Num a` context must be REJECTED.
/// GHC: `Could not deduce 'Fractional a' arising from the literal '42.0'`.
#[test]
fn a_fractional_literal_does_not_widen_through_num() {
    let e = err("module Test where\ni :: Num a => a;\ni = 42.0;\nmain = 0.0;");
    assert!(
        !e.is_empty(),
        "GHC rejects `i :: Num a => a; i = 42.0` (needs `Fractional a`); rill accepted it"
    );
}

/// An integer literal DOES widen through `Num`. GHC:
/// `g = \@a $dNum -> fromInteger $dNum (IS 42#)`.
#[test]
fn an_integer_literal_widens_through_num() {
    let e = err("module Test where\ng :: Num a => a;\ng = 42;\nmain = 0.0;");
    assert!(
        e.is_empty(),
        "GHC accepts this and calls `fromInteger`; got: {e:?}"
    );
}

/// A fractional literal widens through `Fractional` (not `Num`). GHC:
/// `h = \@a $dFractional -> fromRational $dFractional (:% (IS 42#) (IS 1#))`.
#[test]
fn a_fractional_literal_widens_through_fractional() {
    let e = err("module Test where\nh :: Fractional a => a;\nh = 42.0;\nmain = 0.0;");
    assert!(
        e.is_empty(),
        "GHC accepts this via `fromRational`; got: {e:?}"
    );
}

/// A floating literal at a FIXED type commits through `D#`/`F#`, so the chain
/// ends there — it can never reach a class and then be widened elsewhere.
#[test]
fn a_fixed_floating_literal_does_not_reach_a_class() {
    let e = err("module Test where\na :: Double;\na = 42;\nmain = 0.0;");
    assert!(
        e.is_empty(),
        "a `Double`-annotated integer literal is `D# 42.0##`; got: {e:?}"
    );
}
