//! OD-77: a buffer created inside a function FRAME used to index the page table
//! with an absolute register address (`reg + base`), so it read outside the
//! table and panicked:
//!
//! ```text
//! index out of bounds: the len is 12 but the index is 19
//! ```
//!
//! A buffer is an ordinary value naming a PAGE of the world's pool, so the
//! frame's register numbering no longer addresses memory. These tests pin that.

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

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
/// OD-77's panic is gone: a buffer built inside a CALL FRAME no longer indexes
/// the page table with a register address. The frame's closure body runs and
/// yields the multiplied samples.
#[test]
fn a_buffer_built_inside_a_frame_does_not_panic() {
    let world = eval_importing_with(
        &["Data.Array"],
        "",
        "(\\b -> b * bufferFromDouble 2.0) (bufferFromDouble 1.0)",
        ffi(),
    )
    .expect("a buffer built inside a closure must not panic");
    let r = world.result().expect("the expression yields a buffer");
    let mut out = [0.0f32; 8];
    assert!(
        world.copy_buffer(r, &mut out),
        "the result must be a buffer"
    );
    assert!(
        out.iter().all(|&v| v == 2.0),
        "1.0 * 2.0 element-wise must be 2.0 everywhere, got {out:?}"
    );
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
/// The same shape with a different multiplier, so the assertion pins the VALUE
/// and not a coincidence.
#[test]
fn the_frame_buffer_holds_the_multiplied_samples() {
    let world = eval_importing_with(
        &["Data.Array"],
        "",
        "(\\b -> b * bufferFromDouble 3.0) (bufferFromDouble 1.0)",
        ffi(),
    )
    .expect("must run");
    let mut out = [0.0f32; 8];
    assert!(world.copy_buffer(world.result().unwrap(), &mut out));
    assert!(out.iter().all(|&v| v == 3.0), "got {out:?}");
}

/// Each constructor call gets its OWN page, so two buffers cannot alias.
#[test]
fn two_constructed_buffers_do_not_share_a_page() {
    let a =
        eval_importing_with(&["Data.Array"], "", "bufferFromDouble 1.0", ffi()).expect("must run");
    let b =
        eval_importing_with(&["Data.Array"], "", "bufferFromDouble 5.0", ffi()).expect("must run");
    let mut oa = [0.0f32; 8];
    let mut ob = [0.0f32; 8];
    assert!(a.copy_buffer(a.result().unwrap(), &mut oa));
    assert!(b.copy_buffer(b.result().unwrap(), &mut ob));
    assert!(oa.iter().all(|&v| v == 1.0), "got {oa:?}");
    assert!(ob.iter().all(|&v| v == 5.0), "got {ob:?}");
    assert_ne!(oa, ob, "two constructors must not produce the same samples");
}

/// A scalar program must not carve buffer pages at all.
#[test]
fn a_scalar_program_does_not_carve_buffer_pages() {
    let world = eval_importing_with(&["Data.Array"], "", "1.0 + 2.0", ffi()).expect("must run");
    assert_eq!(
        world.buffer_pages(),
        0,
        "a program that never builds a buffer must not carve pages for registers"
    );
}
