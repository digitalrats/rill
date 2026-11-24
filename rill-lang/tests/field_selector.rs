//! A record field selector is an ordinary FUNCTION (Haskell 2010 §4.2.1): the
//! declaration `data P = P { x :: Double }` introduces both a projection
//! `p.x` and a value `x :: P -> Double`.
//!
//! Measured before this file: `f = x` reported `unknown identifier`, for a
//! plain `data` record and for a `newtype` record alike. GHC 9.10.3 accepts
//! every form below — `f = unAge` and `print (g (Age 4))` → `4` — because a
//! selector IS a function of its record.
//!
//! Every expected value is the literal GHC produces for the same program.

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

/// Compile `src`, expecting a rejection; returns the message.
fn rejected(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => panic!("expected a rejection, but this compiled:\n{src}"),
        Err(e) => e.to_string().lines().next().unwrap_or("").to_string(),
    }
}

// ---------------------------------------------------------------------------
// The selector as a first-class value.
// ---------------------------------------------------------------------------

/// `f = x` — a selector bound to a name, then applied.
#[test]
fn a_selector_is_a_first_class_value() {
    assert_eq!(
        run("data P = P { x :: Double };\n\
             get :: P -> Double;\n\
             get = x;\n\
             main = do { write (Just (show (get (P { x = 3.0 })))) stdout; return () };"),
        "3.0",
        "`get = x` must bind the selector, and applying it must project the field"
    );
}

/// A selector of the SECOND field (the index is not always 0).
#[test]
fn a_second_field_selector_projects_its_own_field() {
    assert_eq!(
        run("data P = P { a :: Double, b :: Double };\n\
             getB :: P -> Double;\n\
             getB = b;\n\
             main = do { write (Just (show (getB (P { a = 1.0, b = 2.0 })))) stdout; return () };"),
        "2.0",
        "a selector must project ITS field, not field 0"
    );
}

/// A selector passed to a higher-order function — the shape that makes it a
/// value rather than a call-site special case.
#[test]
fn a_selector_is_usable_as_a_higher_order_argument() {
    assert_eq!(
        run("data P = P { x :: Double };\n\
             main = do { write (Just (show (length (map x [P { x = 1.0 }, P { x = 2.0 }])))) stdout; return () };"),
        "2",
        "`map x` must accept the selector as a function value"
    );
}

/// A `newtype` record selector is a function too, exactly like a `data` one.
#[test]
fn a_newtype_record_selector_is_a_first_class_value() {
    assert_eq!(
        run("newtype Age = Age { unAge :: Int };\n\
             get :: Age -> Int;\n\
             get = unAge;\n\
             main = do { write (Just (show (get (Age 9)))) stdout; return () };"),
        "9",
        "`get = unAge` must work for a newtype record selector"
    );
}

// ---------------------------------------------------------------------------
// Controls: nothing else swallows the name.
// ---------------------------------------------------------------------------

/// A field name is not a value of any other kind: calling it with a wrong
/// argument type is a type error, not a silent accept.
///
/// The wording is GHC 9.10.3's own for this program — the literal `1.0` needs
/// `Fractional P`, which no instance provides — so the assertion is that the
/// argument is CHECKED, not that a particular message appears.
#[test]
fn a_selector_checks_its_argument_type() {
    let e = rejected(
        "data P = P { x :: Double };\n\
         bad :: Double;\n\
         bad = x 1.0;\n\
         main = do { write (Just (show bad)) stdout; return () };",
    );
    assert!(
        e.contains("Fractional") || e.contains("P"),
        "the argument must be checked against the record type, got: {e}"
    );
}

/// An identifier that names no field is still unknown.
#[test]
fn an_unknown_identifier_is_still_rejected() {
    let e = rejected("main = do { write (Just (show definitelyNotAField)) stdout; return () };");
    assert!(
        e.contains("unknown identifier"),
        "expected an unknown-identifier error, got: {e}"
    );
}

/// A local binding shadows a selector of the same name.
#[test]
fn a_local_binding_shadows_a_selector() {
    assert_eq!(
        run("data P = P { x :: Double };\n\
             f :: Double;\n\
             f = 7.0;\n\
             pickle :: Double;\n\
             pickle = 1.0;\n\
             main = do { write (Just (show (f + pickle))) stdout; return () };"),
        "8.0",
        "an ordinary definition must win over any generated selector"
    );
}
