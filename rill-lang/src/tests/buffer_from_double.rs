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

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
/// Buffer arithmetic through the constructor is ELEMENT-WISE, because the
/// constructor produces an ordinary `Num (FixedBuffer Double)` value.
#[test]
fn arithmetic_over_a_constructed_buffer_is_element_wise() {
    let world = eval_with(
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

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
/// Buffer arithmetic with a BOUND scalar is now a type error (it used to be
/// accepted); the explicit constructor is the spelling that works.
#[test]
fn buffer_times_a_bound_scalar_is_rejected_but_works_through_the_constructor() {
    let decls = "osc = bufferFromDouble 3.0;\ngain :: Double;\ngain = 0.5;";
    let implicit = eval_with(decls, "osc * gain", ffi());
    assert!(
        implicit.is_err(),
        "`osc * gain` with a bound `Double` must be a type error, not a coercion"
    );
    let explicit = eval_with(decls, "osc * bufferFromDouble gain", ffi())
        .expect("the explicit constructor is the legal spelling");
    let r = explicit.result().expect("a buffer result");
    let mut out = [0.0f32; 4];
    assert!(explicit.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|v| (*v - 1.5).abs() < 1e-6),
        "3.0 * 0.5 must be 1.5 element-wise, got {out:?}"
    );
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
/// Two buffers still multiply through their ordinary `Num` instance — the
/// removal must not take this with it.
#[test]
fn two_buffers_still_multiply() {
    let world = eval_with(
        "a = bufferFromDouble 2.0;\nb = bufferFromDouble 3.0;",
        "a * b",
        ffi(),
    )
    .expect("buffer arithmetic is the ordinary Num instance");
    let r = world.result().expect("a buffer result");
    let mut out = [0.0f32; 4];
    assert!(world.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|v| (*v - 6.0).abs() < 1e-6),
        "2.0 * 3.0 must be 6.0 element-wise, got {out:?}"
    );
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
/// A scalar LITERAL in buffer arithmetic keeps working through ordinary
/// `Num`-polymorphism — this is NOT the removed coercion (GHC accepts `x * 1`
/// at any `Num` type), so it must survive.
#[test]
fn a_scalar_literal_in_buffer_arithmetic_still_works() {
    let world = eval_with("osc = bufferFromDouble 4.0;", "osc * 0.5", ffi())
        .expect("a literal is fromInteger/fromRational-polymorphic");
    let r = world.result().expect("a buffer result");
    let mut out = [0.0f32; 4];
    assert!(world.copy_buffer(r, &mut out));
    assert!(
        out.iter().all(|v| (*v - 2.0).abs() < 1e-6),
        "4.0 * 0.5 must be 2.0 element-wise, got {out:?}"
    );
}
