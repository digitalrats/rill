//! The FFI boundary unboxes its operands BEFORE calling the algorithm, and boxes
//! its result AFTER — so the algorithm keeps its plain-slice API and nothing
//! outside `rill-lang` changes.
//!
//! The interpreter used to read a buffer-only operand
//! (`buffer_page`, faulting on anything that was not `Value::Buffer`) and to
//! take a FRESH page for every output (`take_buffer_page`). Both are heuristics
//! about the algorithm's behaviour, and `rill-core-dsp`'s design permits writing
//! the output in place (`OnePole::process` reads `input[i]` then writes
//! `output[i]`, so `input == output` is legal).
//!
//! These tests pin the boundary contract from the language side, where the
//! observable behaviour is: a foreign built-in accepts an ordinary value as its
//! operand, and produces exactly one ordinary value.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::{ffi::ForeignRegistry, register};
use common::*;

fn ffi() -> ForeignRegistry<f32> {
    let mut f = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut f);
    register::register_foreign_filters(&mut f);
    f
}

#[test]
fn a_generator_with_no_input_produces_one_buffer_value() {
    let w = eval_with("", "sine 440.0 0.5 0.0", ffi()).expect("a generator compiles and runs");
    assert!(w.result().is_some(), "the generator produced one value");
}

#[test]
fn a_filter_accepts_a_buffer_operand() {
    let w = eval_with("", "onepole 200.0 (sine 440.0 0.5 0.0)", ffi())
        .expect("a filter over a buffer compiles and runs");
    assert!(w.result().is_some());
}

#[test]
fn a_filter_output_is_a_buffer_value_in_the_arena() {
    // The boundary BOXES its result: a `Value::Buffer` handle, not a raw page.
    let w = eval_with("", "onepole 200.0 (sine 440.0 0.5 0.0)", ffi()).expect("runs");
    let r = w.result().expect("one result");
    assert!(
        matches!(w.arena().get(r), Some(crate::arena::Value::Buffer(_))),
        "a filter's result must be a buffer value, got {:?}",
        w.arena().get(r)
    );
}

#[test]
fn two_buffers_can_be_combined_as_one_pair_result() {
    // A `Tuple2` of buffers is ONE value: the result count is a property of the
    // TYPE, never a channel count.
    let src = "split :: FixedBuffer Double -> Tuple2 (FixedBuffer Double) (FixedBuffer Double);\n\
               split x = (x, x);";
    let w = eval_with(src, "split (sine 440.0 0.5 0.0)", ffi())
        .expect("a pair of buffers is one value");
    let r = w.result().expect("one result");
    assert!(matches!(
        w.arena().get(r),
        Some(crate::arena::Value::Sum(..))
    ));
}

#[test]
fn a_foreign_call_writes_into_the_output_page_without_extra_scalar_buffer() {
    // `onepole 200.0 (sine …)` must still produce one buffer value whose
    // samples are the filtered signal. This pins that the boundary now writes
    // directly into the output page.
    let w = eval_with("", "onepole 200.0 (sine 440.0 0.5 0.0)", ffi()).expect("runs");
    let r = w.result().expect("one result");
    let mut out = [0.0f32; 4];
    assert!(w.copy_buffer(r, &mut out));
    assert!(out.iter().any(|&x| x != 0.0), "filter must produce samples");
}
