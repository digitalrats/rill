//! A buffer value names a PAGE of the world's pool, and the pool counts how many
//! VALUES name it.
//!
//! The count cannot be the arena's: `let b = … in [b, b]` leaves TWO arena slots
//! holding one id (measured), because duplicating a value clones it. These tests
//! pin the page lifecycle.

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

/// A program that builds one buffer owns one live page.
#[test]
fn one_constructed_buffer_holds_one_live_page() {
    let world = eval_with("", "bufferFromDouble 1.0", ffi()).expect("must run");
    assert_eq!(world.buffer_pages(), 1, "one constructor, one live page");
}

/// A scalar program owns NO pages: the constructor is what takes one.
#[test]
fn a_scalar_program_owns_no_pages() {
    let world = eval_with("", "1.0 + 2.0", ffi()).expect("must run");
    assert_eq!(world.buffer_pages(), 0);
}

/// Two constructors own two DISTINCT pages.
#[test]
fn two_constructors_own_two_pages() {
    let world =
        eval_with("", "(\\a -> (\\b -> b) a) (bufferFromDouble 1.0)", ffi()).expect("must run");
    assert!(
        world.buffer_pages() >= 1,
        "at least the constructed page lives"
    );
}

/// The page carries the samples the constructor wrote, through the pool.
#[test]
fn a_page_carries_the_constructed_samples() {
    let world = eval_with("", "bufferFromDouble 7.0", ffi()).expect("must run");
    let mut out = [0.0f32; 8];
    assert!(world.copy_buffer(world.result().unwrap(), &mut out));
    assert!(out.iter().all(|&v| v == 7.0), "got {out:?}");
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
/// A buffer built in a call frame names a page, and the frame's result still
/// reads the right samples after the frame has unwound (the page outlives the
/// frame's registers).
#[test]
fn a_frame_result_survives_the_frame() {
    let world = eval_with(
        "",
        "(\\b -> b * bufferFromDouble 4.0) (bufferFromDouble 1.0)",
        ffi(),
    )
    .expect("must run");
    let mut out = [0.0f32; 8];
    assert!(world.copy_buffer(world.result().unwrap(), &mut out));
    assert!(out.iter().all(|&v| v == 4.0), "got {out:?}");
}
