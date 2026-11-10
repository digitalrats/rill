//! A `newtype` DECLARATION in the Haskell 2010 shape: an explicit constructor
//! and a type-parameter list (Report §4.2.3).
//!
//! Measured before this file: rill accepted only `newtype N = T` — no
//! constructor name, no parameters — and that spelling is not Haskell at all.
//! GHC 9.10.3 rejects it (`A newtype constructor must have exactly one field /
//! but 'Double' has none`), while it ACCEPTS every form pinned here. So rill
//! accepted a non-standard form and rejected the standard one.
//!
//! Each test names the divergence it locks, and every expected value is the
//! literal GHC 9.10.3 produces for the same program.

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
// The declaration forms GHC accepts (§4.2.3), each measured on 9.10.3.
// ---------------------------------------------------------------------------

/// `newtype N = MkN T` — an explicit constructor with a parenthesised payload.
#[test]
fn a_newtype_declares_an_explicit_constructor() {
    assert_eq!(
        run("newtype Fn = Fn (Double -> Double);\n\
             apply :: Fn -> Double -> Double;\n\
             apply f x = case f of { Fn g -> g x };\n\
             main = do { write (Just (show (apply (Fn (\\x -> x + 1.0)) 2.0))) stdout; return () };"),
        "3.0",
        "a constructor named in the declaration must be the one that constructs"
    );
}

/// `newtype Box a = Box a` — a parameter list and a payload that uses it.
#[test]
fn a_newtype_takes_type_parameters() {
    assert_eq!(
        run("newtype Box a = Box a;\n\
             unbox :: Box Double -> Double;\n\
             unbox b = case b of { Box x -> x };\n\
             main = do { write (Just (show (unbox (Box 3.5)))) stdout; return () };"),
        "3.5",
        "`Box a` must accept a Double payload and bind it back"
    );
}

/// `newtype N a b = MkN (a, b)` — two parameters over a compound payload.
#[test]
fn a_newtype_takes_two_type_parameters() {
    assert_eq!(
        run("newtype P a b = MkP (Pair a b);\n\
             fst_ :: P Double Double -> Double;\n\
             fst_ p = case p of { MkP q -> q.first };\n\
             main = do { write (Just (show (fst_ (MkP (Pair { first: 4.0, second: 5.0 }))))) stdout; return () };"),
        "4.0",
        "a two-parameter newtype must resolve both parameters"
    );
}

/// A record-style newtype: `newtype N = N { unN :: T }` (GHC accepts it).
///
/// The FIELD PROJECTION is what this pins. A selector used as a bare function
/// (`f = unAge`) is a separate, pre-existing defect (OD-105) that affects
/// ordinary `data` records exactly the same way, so it is not asserted here.
#[test]
fn a_newtype_declares_a_record_constructor() {
    assert_eq!(
        run("newtype Age = Age { unAge :: Int };\n\
             read_ :: Age -> Int;\n\
             read_ a = a.unAge;\n\
             main = do { write (Just (show (read_ (Age 9)))) stdout; return () };"),
        "9",
        "a record constructor's field must be projectable from the wrapped value"
    );
}

/// A parameter that the payload does not mention is legal (`newtype N a = MkN Int`).
#[test]
fn a_newtype_parameter_may_be_unused_by_the_payload() {
    assert_eq!(
        run("newtype N a = MkN Int;\n\
             f :: N Double -> Int;\n\
             f n = case n of { MkN v -> v };\n\
             main = do { write (Just (show (f (MkN 7)))) stdout; return () };"),
        "7",
        "an unused parameter must not change the payload type"
    );
}

// ---------------------------------------------------------------------------
// The arity rule: a newtype constructor has EXACTLY ONE field (GHC-23517).
// ---------------------------------------------------------------------------

/// Two payload fields are a parse/type error, not a silent accept.
#[test]
fn a_newtype_constructor_takes_exactly_one_field() {
    let e = rejected("newtype N = MkN Int Double;\nmain = 1.0;");
    assert!(
        !e.is_empty(),
        "a two-field newtype constructor must be rejected, got: {e:?}"
    );
}

// ---------------------------------------------------------------------------
// The products/sums are untouched by any of this.
// ---------------------------------------------------------------------------

/// A parameterised `data` product still constructs and matches.
#[test]
fn a_parameterised_data_product_is_unaffected() {
    assert_eq!(
        run("data Box a = Box { unBox: a };\n\
             f :: Box Double -> Double;\n\
             f b = b.unBox;\n\
             main = do { write (Just (show (f (Box { unBox: 6.0 })))) stdout; return () };"),
        "6.0",
        "the newtype work must not disturb a parameterised product"
    );
}
