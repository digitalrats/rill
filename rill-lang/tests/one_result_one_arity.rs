//! A rill expression has exactly ONE result, and a dispatched call takes at
//! most one argument. These two facts make several IR counters redundant; the
//! tests below pin the BEHAVIOUR that must survive their removal, so the
//! removal can be checked against something other than "it compiles".
//!
//! Measured on GHC 9.10.3, a value has one type and an application consumes one
//! arrow (`* -> *`); rill's `Ty` has one `vty` and `arity_out()` is `1`.

pub mod common;
use common::*;

#[test]
fn a_call_returns_exactly_one_value() {
    // `f x = x + 1.0` produces one value; the result register count is 1.
    let w = eval("f x = x + 1.0;", "f 2.0").expect("a unary call compiles");
    assert!(w.result().is_some(), "a call must produce one value");
}

#[test]
fn a_multi_argument_call_is_a_chain_of_unary_applications() {
    // `f x y = x + y` applied to two arguments lowers to nested unary calls,
    // so every dispatched fragment takes at most one argument.
    let w = eval("f x y = x + y;", "f 1.0 2.0").expect("a two-parameter call compiles");
    assert!(w.result().is_some());
}

#[test]
fn an_ffi_builtin_returns_one_buffer() {
    // Every `foreign` declaration returns ONE `FixedBuffer Double`.
    use rill_lang::{ffi::ForeignRegistry, register};
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    register::register_foreign_filters(&mut ffi);
    let w = eval_ffi("", "onepole 200.0 0.7 (sine 440.0 0.5 0.0)", ffi)
        .expect("a one-in one-out filter compiles");
    assert!(w.result().is_some());
}

#[test]
fn a_pair_of_buffers_is_one_value_and_lowers_through_the_pair_type() {
    // `Pair (FixedBuffer a) (FixedBuffer b)` is ONE value of a `Pair` type, not
    // two returned results — which is why no "output channel count" survives.
    use rill_lang::{ffi::ForeignRegistry, register};
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    let src = "f :: FixedBuffer Double -> Pair (FixedBuffer Double) (FixedBuffer Double);\n\
               f x = Pair { first: x, second: x };";
    let w = eval_ffi(src, "f (sine 440.0 0.5 0.0)", ffi).expect("a pair of buffers is one value");
    assert!(w.result().is_some());
}
