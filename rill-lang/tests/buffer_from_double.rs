//! `bufferFromDouble :: Double -> FixedBuffer Double` — the EXPLICIT constructor
//! for the `Double → Buffer` conversion (OD-69).
//!
//! A buffer is an ordinary value, so no scalar may flow into a buffer parameter
//! on its own: the conversion needs a name, exactly as `bufferFromArray` gives
//! the array case one. These tests pin the constructor itself; the removal of
//! the implicit widening is a separate step, because it changes call sites that
//! today rely on it.
pub mod common;

use common::*;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::register;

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
    let world = eval_ffi("", "bufferFromDouble 0.5", ffi()).expect("must compile and run");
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
    let world = eval_ffi(
        "g :: FixedBuffer Double -> Double;\ng b = 0.0;",
        "g (bufferFromDouble 0.5)",
        ffi(),
    )
    .expect("an explicit buffer must satisfy a buffer parameter");
    assert!(world.result().is_some());
}

/// Buffer arithmetic through the constructor is ELEMENT-WISE, because the
/// constructor produces an ordinary `Num (FixedBuffer Double)` value.
#[test]
fn arithmetic_over_a_constructed_buffer_is_element_wise() {
    let world = eval_ffi(
        "osc = bufferFromDouble 3.0;\ngain :: Double;\ngain = 0.5;",
        "osc * bufferFromDouble gain",
        ffi(),
    )
    .expect("must compile and run");
    let r = world.result().expect("a buffer result");
    let mut out = [0.0f32; 4];
    assert!(world.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|v| (*v - 1.5).abs() < 1e-6),
        "3.0 * 0.5 must be 1.5 everywhere, got {out:?}"
    );
}

/// The constructor takes a SCALAR only. A buffer argument is a type error —
/// the signature is the only thing that decides, with no widening in either
/// direction.
#[test]
fn the_constructor_rejects_a_buffer_argument() {
    let r = eval_ffi("osc = bufferFromDouble 1.0;", "bufferFromDouble osc", ffi());
    assert!(
        r.is_err(),
        "`bufferFromDouble` takes a Double, so a buffer argument must be rejected"
    );
}
