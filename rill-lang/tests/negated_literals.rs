//! A negated literal takes its type from the LITERAL, not from the surrounding
//! expression's RESULT type.
//!
//! OD-62. A negated literal (`-100`) lowers through a different path from its
//! positive form: the positive one reads the literal's recorded instance first,
//! while the negated one read the expression's `expected` type first. In
//! `a == -100` the `expected` seen by the operand is the COMPARISON's result
//! (`Bool`), so the literal was converted to `Bool` and never compared as an
//! `Int` — every negative literal therefore compared unequal to an equal value.
//!
//! Measured against GHC 9.10.3: each row below is `True` there.

use rill_lang::ffi::ForeignRegistry;

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

#[test]
fn a_negative_int_literal_equals_an_equal_bound_value() {
    assert_eq!(
        run("a :: Int;\na = 0 - 100;\nmain = do { write (Just (show (a == (-100)))) stdout; return () };"),
        "True"
    );
}

#[test]
fn a_negative_int_literal_is_not_equal_to_a_different_value() {
    // The other direction: a fix that made every comparison `True` would pass
    // the first test and fail this one.
    assert_eq!(
        run("a :: Int;\na = 0 - 100;\nmain = do { write (Just (show (a == (-99)))) stdout; return () };"),
        "False"
    );
}

#[test]
fn the_same_holds_for_inequality_and_for_the_other_numeric_tracks() {
    assert_eq!(
        run("a :: Int;\na = 0 - 100;\nmain = do { write (Just (show (a /= (-99)))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("a :: Integer;\na = 0 - 100;\nmain = do { write (Just (show (a == (-100)))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("a :: Double;\na = 0.0 - 1.5;\nmain = do { write (Just (show (a == (-1.5)))) stdout; return () };"),
        "True"
    );
}

#[test]
fn a_negative_literal_on_the_left_compares_by_value_too() {
    // The operand order matters: with the literal on the LEFT the `expected`
    // type reaches it the same way, so this is a second, independent index on the
    // same defect (measured: `False` before the fix).
    assert_eq!(
        run("a :: Int;\na = 0 - 100;\nmain = do { write (Just (show ((-100) == a))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("main = do { write (Just (show ((-100) == (-100)))) stdout; return () };"),
        "True"
    );
    // Ordering, not just equality: `-101 < -100` must hold against the bound
    // value as well (`False` before the fix).
    assert_eq!(
        run("a :: Int;\na = 0 - 100;\nmain = do { write (Just (show ((-101) < a))) stdout; return () };"),
        "True"
    );
}

#[test]
fn the_literal_keeps_its_type_where_the_context_requires_another() {
    // The rule is "the literal's own type wins", NOT "ignore the context": a
    // position that requires `Integer` or `Double` must still convert. If the
    // fix pinned every negated literal to `Int`, these two would stop compiling
    // or print the wrong value.
    assert_eq!(
        run("x :: Integer;\nx = -100;\nmain = do { write (Just (show (x :: Integer))) stdout; return () };"),
        "-100"
    );
    assert_eq!(
        run("x :: Double;\nx = -1.5;\nmain = do { write (Just (show (x :: Double))) stdout; return () };"),
        "-1.5"
    );
    // And an argument position still receives the parameter's type.
    assert_eq!(
        run("f :: Integer -> Integer;\nf y = y;\nmain = do { write (Just (show ((f (-100)) :: Integer))) stdout; return () };"),
        "-100"
    );
}
