//! Acceptance criteria for four gap rows that had none. Each test asserts the
//! GHC 9.10.3 answer, so it goes green only when the row is actually closed.

use rill_lang::mode::Mode;

fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

/// OD-6: `%` is a first-class operator in Haskell 2010 (`Data.Ratio`'s
/// constructor), so the prefix spelling takes two arguments like any operator.
#[test]
fn percent_is_usable_as_a_first_class_value() {
    let e = err("main = do { write (Just (show ((% 1.0 2.0)))) stdout; return () };");
    assert!(e.is_empty(), "GHC accepts `(% 1.0 2.0)`; got: {e:?}");
}

/// OD-30: a definition with no declared parameter type must still reject an
/// argument it cannot serve. GHC: `Couldn't match expected type 'Double' with
/// actual type 'Bool'`.
#[test]
fn a_guessed_parameter_rejects_a_bool_argument() {
    let e = err("f x = x;\nmain = do { write (Just (show (f True))) stdout; return () };");
    assert!(
        !e.is_empty(),
        "GHC rejects `show (f True)`; rill accepted it"
    );
}

/// OD-61: `fromInteger` must DEFER at an unknown expectation instead of
/// aborting. GHC resolves `fromInteger 5 + fromInteger 6` at the default.
#[test]
fn from_integer_defers_at_an_unknown_expectation() {
    let e =
        err("main = do { write (Just (show (fromInteger 5 + fromInteger 6))) stdout; return () };");
    assert!(
        e.is_empty(),
        "GHC accepts `show (fromInteger 5 + fromInteger 6)`; got: {e:?}"
    );
}

/// OD-81: a user `data Tuple2` plus a `do` block is legal (Haskell 2010 §4.2.1
/// lets any declaration shadow an imported one).
#[test]
fn a_user_data_pair_coexists_with_do_blocks() {
    let e =
        err("data Tuple2 = MyPair Double;\nmain = do { write (Just \"x\") stdout; return () };");
    assert!(
        e.is_empty(),
        "GHC accepts a user `data Tuple2` with `do`; got: {e:?}"
    );
}

/// OD-85: a method binding must work after the FIRST `do` statement too — the
/// container variable needs defaulting, not a dictionary.
#[test]
fn a_method_binding_survives_a_second_do_statement() {
    let e = err("g = fmap (+ 1.0);\nmain = do { write (Just \"0\") stdout; write (Just (show (length (g [1.0, 2.0])))) stdout; return () };");
    assert!(
        e.is_empty(),
        "GHC accepts this program and prints `02`; got: {e:?}"
    );
}
