//! A product (`data P = P { … }`) must be CONSTRUCTIBLE and MATCHABLE: the value
//! its constructor builds has to be the shape its pattern destructures.
//!
//! Measured on the tree before this file: `data P = P { x: Double }` built a
//! TAGLESS value, while `ValueMatch`/`BranchCtor` read a constructor TAG. (That
//! second representation, `Value::Record`, has since been removed: a product is
//! `Value::Sum(0, fields)` like every other constructor, so there is one shape
//! to read and no tag/field disagreement to have.) `f (P r) = 1.0` therefore passed (the body never reads `r`) while
//! `f (P r) = r` silently produced no value and the first use of it faulted
//! with "operand is absent". `data S = MkS Double` — the same program as a
//! one-constructor sum — worked, so the defect was the representation, not the
//! matcher.
//!
//! GHC 9.10.3 answers `3.0` for every case below.

use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;

/// Evaluate `expr` with `decls` in scope and return the rendered result.
fn value_of(decls: &str, expr: &str) -> String {
    let ir = rill_lang::compile_eval::<f32, 256>(decls, expr, Mode::Complete)
        .unwrap_or_else(|e| panic!("must compile: {e}\nsrc:\n{decls}\n{expr}"));
    let mut world = rill_lang::WorldState::<f32, 256>::new(rill_lang::WorldConfig {
        ffi: Some(ForeignRegistry::new()),
        ..Default::default()
    });
    rill_lang::test_eval(&ir, &mut world).unwrap_or_else(|e| panic!("must run: {e}"));
    let r = world.result().expect("a result");
    format!("{:?}", world.arena().get(r))
}

#[test]
fn a_product_pattern_binds_its_field() {
    assert_eq!(
        value_of(
            "data P = P { x: Double };",
            "case (P { x: 7.0 }) of { P r -> r }"
        ),
        "Some(Double(7.0))"
    );
}

#[test]
fn a_product_pattern_binds_every_field_in_order() {
    assert_eq!(
        value_of(
            "data P = P { a: Double, b: Double };",
            "case (P { a: 1.0, b: 2.0 }) of { P x y -> x + y }"
        ),
        "Some(Double(3.0))"
    );
}

#[test]
fn a_pair_pattern_binds_both_halves() {
    // A tuple's TYPE is `Tuple2` and its CONSTRUCTOR is `(,)` — two names for
    // two entities, exactly as `Maybe`/`Just` are (Haskell 2010 §3.8: "The
    // constructor for an n-tuple is denoted by `(,…,)`"). So a tuple pattern is
    // spelled `(a, b)`, NOT `Tuple2 a b`: measured on GHC 9.10.3, the latter is
    // `Not in scope: data constructor 'Tuple2'` while the former evaluates to
    // `3.0`.
    assert_eq!(
        value_of("", "case ((1.0, 2.0)) of { (a, b) -> a + b }"),
        "Some(Double(3.0))"
    );
    assert_eq!(
        value_of("f (a, b) = a + b;", "f ((3.0, 4.0))"),
        "Some(Double(7.0))"
    );
}

#[test]
fn a_single_constructor_sum_is_unchanged() {
    // The control: a one-constructor SUM worked before and must still work.
    assert_eq!(
        value_of("data S = MkS Double;", "case (MkS 5.0) of { MkS r -> r }"),
        "Some(Double(5.0))"
    );
}

#[test]
fn a_multi_constructor_sum_is_unchanged() {
    assert_eq!(
        value_of("data B = Off | On; f Off = 1.0; f On = 2.0;", "f On"),
        "Some(Double(2.0))"
    );
}

#[test]
fn a_record_projection_still_reads_each_field() {
    assert_eq!(
        value_of(
            "data P = P { a: Double, b: Double };",
            "(P { a: 1.0, b: 2.0 }).b"
        ),
        "Some(Double(2.0))"
    );
}
