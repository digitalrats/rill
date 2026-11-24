//! A `newtype` constructor works in PATTERN position, like any other
//! constructor (Haskell 2010 §4.2.3).
//!
//! OD-31 recorded the half-implemented constructor: `N x` built a wrapper in
//! expression position but `case w of { N q -> … }` reported `unknown
//! constructor`. The cause was two name resolvers reading different tables —
//! the expression path consults `env.newtypes`, the pattern path scanned
//! declared data shapes only. These pins lock the pattern half on both the
//! inference and the lowering side, and keep the sum path untouched.

use rill_lang::ffi::ForeignRegistry;
use rill_lang::WorldConfig;

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

/// A newtype constructor unwraps in a `case` pattern.
#[test]
fn a_newtype_constructor_matches_in_a_case() {
    assert_eq!(
        run("newtype Hz = Hz Double;\n\
             f :: Hz -> Double;\n\
             f w = case w of { Hz q -> q };\n\
             main = do { write (Just (show (f (Hz 2.0)))) stdout; return () };"),
        "2.0",
        "`case w of {{ Hz q -> q }}` unwraps the newtype"
    );
}

/// The same constructor in a FUNCTION-EQUATION pattern (desugared to a match).
#[test]
fn a_newtype_constructor_matches_in_a_function_equation() {
    assert_eq!(
        run("newtype Hz = Hz Double;\n\
             f (Hz q) = q;\n\
             main = do { write (Just (show (f (Hz 2.0)))) stdout; return () };"),
        "2.0"
    );
}

/// The pattern's bound variable has the wrapper's DECLARED target type, so a
/// field of a record target is reachable through it.
#[test]
fn a_newtype_pattern_binds_the_declared_target_type() {
    assert_eq!(
        run("data P = P { x :: Double };\n\
             newtype N = N P;\n\
             f (N q) = q.x;\n\
             main = do { write (Just (show (f (N (P { x = 1.0 }))))) stdout; return () };"),
        "1.0"
    );
}

/// Wrong arity is a type error, not a silent accept.
#[test]
fn a_newtype_pattern_takes_exactly_one_sub_pattern() {
    let err = rill_lang::compile(
        "newtype Hz = Hz Double;\nf (Hz p q) = 1.0;\nmain = do { write (Just \"h\") stdout; return () };",
        rill_lang::mode::Mode::Complete,
    )
    .err()
    .expect("a two-pattern newtype constructor must be rejected");
    assert!(
        err.to_string().contains("expects 1 pattern"),
        "expected an arity error, got: {err}"
    );
}

/// A newtype pattern must not disturb ordinary SUM matching.
#[test]
fn a_sum_match_is_unaffected() {
    assert_eq!(
        run("data B = Off | On;\n\
             f :: B -> Double;\n\
             f Off = 1.0;\n\
             f On = 2.0;\n\
             main = do { write (Just (show (f On))) stdout; return () };"),
        "2.0"
    );
}
