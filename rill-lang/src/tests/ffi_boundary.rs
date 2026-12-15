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
    // The output page the algorithm writes is the page the result value names:
    // a probe that records the `output` pointer sees the same address the
    // arena result exposes through `copy_buffer`'s page. Replacing the direct
    // write with a scratch round-trip would still pass a "nonzero samples"
    // check, so this pins the pointer identity instead.
    use rill_core::traits::{Algorithm, ParameterWrite};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    struct AddrProbe(Arc<AtomicUsize>);
    impl<T: rill_core::math::Transcendental> Algorithm<T> for AddrProbe {
        fn process(
            &mut self,
            _input: Option<&[T]>,
            output: &mut [T],
        ) -> rill_core::ProcessResult<()> {
            self.0.store(output.as_ptr() as usize, Ordering::Relaxed);
            output.fill(T::ONE);
            Ok(())
        }
        fn reset(&mut self) {}
    }
    impl ParameterWrite for AddrProbe {
        fn write_parameter(
            &mut self,
            _name: &str,
            _value: rill_core::traits::ParamValue,
        ) -> rill_core::ProcessResult<()> {
            Ok(())
        }
    }

    let addr = Arc::new(AtomicUsize::new(0));
    let a = Arc::clone(&addr);
    let mut f = ForeignRegistry::<f32>::new();
    f.register_block("addr_probe", move |_p, _sr, _alloc| {
        Box::new(AddrProbe(Arc::clone(&a)))
    });
    let src = "module Test where\nimport Rill;\nforeign addr_probe : FixedBuffer Double -> FixedBuffer Double;\nmain = addr_probe (bufferFromDouble 0.0);";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';');
    let w = eval_with(decls, expr, f).expect("runs");
    let r = w.result().expect("one result");
    let ptr = addr.load(Ordering::Relaxed);
    assert_ne!(ptr, 0, "Algorithm::process must be called");
    // The page the result value names is the very slice the algorithm wrote:
    // its pointer equals the `output` pointer `process` observed.
    match w.arena().get(r) {
        Some(crate::arena::Value::Buffer(handle)) => {
            handle.with_data(|s| {
                assert_eq!(
                    s.as_ptr() as usize,
                    ptr,
                    "the algorithm writes directly into the result page"
                )
            });
        }
        other => panic!("expected a buffer value, got {other:?}"),
    }
    let mut out = [0.0f32; 4];
    assert!(w.copy_buffer(r, &mut out));
    assert_eq!(out, [1.0; 4], "the result must be what the algorithm wrote");
}
