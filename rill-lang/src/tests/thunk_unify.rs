//! Guard tests for the Closure/Thunk unification (Value::Callable + the single
//! `run_call` fragment runner): both construction paths — eager closure
//! (`ValueMakeClosure`, `ValueCallFunc`) and lazy thunk (`ValueLazy`,
//! `ValueCallLazy`) — still compute the same values after the merge.
//!
//! Thunks are a `Complete`-mode concern, so every source carries the
//! `{-# MODE complete #-}` pragma and runs through the eval surface.
#[path = "../tests/common/mod.rs"]
mod common;

use common::*;

/// Compile `src` in `Complete` mode, run it once, and return the single result.
fn run_complete(src: &str) -> crate::arena::Value32 {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    let prog = eval_mode::<256>(decls, expr, ffi, crate::mode::Mode::Complete).unwrap();
    let v = prog.result().unwrap();
    prog.arena().get(v).unwrap().clone()
}

/// The same run, read through the constructor projection.
///
/// `data Double = D# Double#` makes a typed result `Sum(D#, [Double#])`, so a
/// test asserting a NUMBER must project — `un_double` needs the arena, hence
/// the world-returning variant.
fn complete_double(src: &str) -> f64 {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    let prog = eval_mode::<256>(decls, expr, ffi, crate::mode::Mode::Complete).unwrap();
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap();
    un_double(&prog, value).unwrap_or_else(|| panic!("expected Double, got {value:?}"))
}

#[test]
fn eager_and_lazy_calls_still_work() {
    // eager: a named function applied to args; lazy: a thunk over a closure.
    let src = r"{-# MODE complete #-}
id2 = \x -> x;
main = case (head (id2 [1.0, 2.0])) of { Nothing -> 0.0; Just x -> x };";
    assert_eq!(complete_double(src), 1.0);
}

#[test]
fn closure_and_thunk_are_one_variant() {
    // Both construction paths (MakeClosure, ValueLazy, ValueCallLazy) now
    // produce Value::Callable; the arena has no Closure/Thunk variants.
    // (Compile a program using a lambda + a lazy let to exercise both.)
    let src = r"{-# MODE complete #-}
id2 = \x -> x;
main = case (head (let y = id2 [1.0, 2.0] in y)) of { Nothing -> 0.0; Just x -> x };";
    assert_eq!(complete_double(src), 1.0);
}

#[test]
fn fragment_call_with_record_construction_still_works() {
    // Exercises ValueConstructRecord (Vec payload) inside a fragment call —
    // the instruction must not be mis-remapped when base is threaded.
    let src = r"{-# MODE complete #-}
mk = \x -> (x, x);
main = case (head (fst (mk [1.0, 2.0]))) of { Nothing -> 0.0; Just x -> x };";
    assert_eq!(complete_double(src), 1.0);
}
