//! `bufferFromDouble :: Double -> FixedBuffer Double` — the EXPLICIT constructor
//! for the `Double → Buffer` conversion (OD-69).
//!
//! A buffer is an ordinary value, so no scalar may flow into a buffer parameter
//! on its own: the conversion needs a name, exactly as `bufferFromArray` gives
//! the array case one. These tests pin the constructor itself; the removal of
//! the implicit widening is a separate step, because it changes call sites that
//! today rely on it.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use crate::register;
use common::*;

fn ffi() -> ForeignRegistry<f32> {
    let mut f = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut f);
    register::register_foreign_filters(&mut f);
    f
}

/// The constructed value IS the program's result: every live sample equals the
/// scalar, not just the first one.
#[test]
fn the_constructor_fills_the_whole_block() {
    let world = eval_with("", "bufferFromDouble 0.5", ffi()).expect("must compile and run");
    let r = world.result().expect("the constructor yields a buffer");
    let mut out = [0.0f32; 8];
    assert!(
        world.copy_buffer(r, &mut out),
        "the result must be a buffer"
    );
    assert!(
        out.iter().all(|v| *v == 0.5),
        "every sample must be 0.5, got {out:?}"
    );
}

/// It is a legal argument for a buffer parameter — this is the shape the
/// implicit widening used to serve.
#[test]
fn the_constructor_satisfies_a_buffer_parameter() {
    let world = eval_with(
        "g :: FixedBuffer Double -> Double;\ng b = 0.0;",
        "g (bufferFromDouble 0.5)",
        ffi(),
    )
    .expect("an explicit buffer must satisfy a buffer parameter");
    assert!(world.result().is_some());
}

/// The constructor takes a SCALAR only. A buffer argument is a type error —
/// the signature is the only thing that decides, with no widening in either
/// direction.
#[test]
fn the_constructor_rejects_a_buffer_argument() {
    let r = eval_with("osc = bufferFromDouble 1.0;", "bufferFromDouble osc", ffi());
    assert!(
        r.is_err(),
        "`bufferFromDouble` takes a Double, so a buffer argument must be rejected"
    );
}

// ---- The implicit conversions are GONE (OD-69 step 2) ----

/// A bound `Double` no longer reaches a buffer parameter on its own.
#[test]
fn a_bound_double_does_not_satisfy_a_buffer_parameter() {
    let r = eval_with(
        "g :: FixedBuffer Double -> Double;\ng b = 0.0;\ny :: Double;\ny = 0.5;",
        "g y",
        ffi(),
    );
    assert!(
        r.is_err(),
        "a buffer is an ordinary value: `Double` must not flow into `FixedBuffer Double`"
    );
}

/// A buffer no longer reaches a SCALAR parameter — the other direction of the
/// same removed arm.
#[test]
fn a_buffer_does_not_satisfy_a_scalar_parameter() {
    let r = eval_with(
        "f :: Double -> Double;\nf x = x;\nb = bufferFromDouble 1.0;",
        "f b",
        ffi(),
    );
    assert!(
        r.is_err(),
        "a buffer is an ordinary value: it must not flow into a `Double` parameter"
    );
}
