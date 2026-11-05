//! Call arity comes from the TYPE, never from a λ-count.
//!
//! Measured on GHC 9.10.3:
//!
//! ```haskell
//! f :: Double -> (Double -> Double)
//! f x = \y -> x + y
//! g :: Double
//! g = f 1.0 2.0          -- ACCEPTED
//!
//! h x y = x + y
//! bad :: Double
//! bad = h 1.0 2.0 3.0    -- No instance for Num (t0 -> Double)
//! ```
//!
//! The first has ONE λ in its head and TWO arrows in its type. Any code that
//! treats the λ-count as the call's arity rejects it.

use rill_lang::compile_eval;
use rill_lang::mode::Mode;

#[test]
fn a_signature_whose_result_is_an_arrow_accepts_two_arguments() {
    let src = "f :: Double -> (Double -> Double); f x = \\y -> x + y; main = f 1.0 2.0";
    assert!(
        compile_eval::<f32, 256>(src, "main", Mode::Strict).is_ok(),
        "the type has two arrows, so two arguments are legal"
    );
}

#[test]
fn a_genuinely_over_applied_definition_is_rejected() {
    // GHC: "No instance for Num (t0 -> Double)" — a type mismatch, which is
    // what a surplus argument against a non-function result IS.
    let src = "h x y = x + y; main = h 1.0 2.0 3.0";
    assert!(
        compile_eval::<f32, 256>(src, "main", Mode::Strict).is_err(),
        "a surplus argument must not be swallowed"
    );
}

#[test]
fn arrow_arity_counts_the_nest() {
    // `Double -> Double -> Double` is two arrows, so it takes two arguments.
    let src = "f :: Double -> Double -> Double; f x y = x + y; main = f 1.0 2.0";
    assert!(
        compile_eval::<f32, 256>(src, "main", Mode::Strict).is_ok(),
        "a flat two-argument signature takes two arguments"
    );
}

#[test]
fn a_surplus_argument_may_instantiate_an_unknown_result_as_a_function() {
    // Measured on GHC 9.10.3: ACCEPTED, because `a := b -> b`.
    // `f x = x` has type `a -> a`; applying it to TWO function arguments is
    // legal and the surplus instantiates the result variable at an arrow.
    // A concrete non-function result still refuses the surplus (the other
    // two tests).
    for src in [
        "f x = x; main = f (\\y -> y) (\\z -> z)",
        "f :: a -> a; f x = x; main = f (\\y -> y) (\\z -> z)",
        "ap g = g; main = ap (\\x -> x) (\\y -> y)",
    ] {
        assert!(
            compile_eval::<f32, 256>(src, "main", Mode::Strict).is_ok(),
            "the result is an unresolved variable, so the surplus may make it a function: {src}"
        );
    }
}
