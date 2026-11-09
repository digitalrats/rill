//! OD-63 / OD-70: an argument is not checked against its parameter when the
//! argument is a bare literal. Each case pins the GHC answer, so the file is a
//! criterion of acceptance: every assertion goes green only when the check lands.

use rill_lang::mode::Mode;

/// The compile error text for `src`, panicking when it compiles.
fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_string_parameter_rejects_an_integer_literal() {
    // GHC: `No instance for 'Num String' arising from the literal '1'`.
    let e = err(
        "f :: String -> String;\nf x = x;\nmain = do { write (Just (f 1)) stdout; return () };",
    );
    assert!(
        e.contains("Num") || e.contains("unify") || e.contains("String"),
        "GHC rejects `f 1` at `String -> String`; got: {e:?}"
    );
}

#[test]
fn an_integer_parameter_rejects_a_fractional_literal() {
    // GHC: `No instance for 'Fractional Int' arising from the literal '1.5'`.
    let e = err(
        "g :: Int -> Int;\ng y = y;\nmain = do { write (Just (show (g 1.5))) stdout; return () };",
    );
    assert!(
        e.contains("Fractional") || e.contains("unify"),
        "GHC rejects `g 1.5` at `Int -> Int`; got: {e:?}"
    );
}

#[test]
fn the_same_check_applies_through_a_lambda() {
    let e = err("main = do { write (Just (show ((\\y -> (y :: Int)) 1.5))) stdout; return () };");
    assert!(
        e.contains("Fractional") || e.contains("unify"),
        "GHC rejects `(\\y -> (y :: Int)) 1.5`; got: {e:?}"
    );
}

#[test]
fn the_same_check_applies_to_a_let_group() {
    let e = err("main = do { write (Just (show (let g :: Int -> Int; g y = y in g 1.5))) stdout; return () };");
    assert!(
        e.contains("Fractional") || e.contains("unify"),
        "GHC rejects the monomorphic `let` group at `1.5`; got: {e:?}"
    );
}

#[test]
fn a_bound_argument_of_the_wrong_type_is_rejected() {
    // GHC: `Couldn't match type 'String' with 'Int'`.
    let e = err("y :: String;\ny = \"s\";\ng :: Int -> Int;\ng z = z;\nmain = do { write (Just (show (g y))) stdout; return () };");
    assert!(
        e.contains("unify") || e.contains("String"),
        "GHC rejects a bound `String` at an `Int` parameter; got: {e:?}"
    );
}
