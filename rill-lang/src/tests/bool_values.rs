//! Value-track Bool: literals, comparisons, logic, `not`, and predicates.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use common::*;

#[test]
fn not_negates_bool() {
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with("", "not true", ffi).unwrap();
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &crate::arena::Value::bool(false)
    );
}

#[test]
fn not_rejects_non_bool_at_compile_time() {
    assert!(eval("", "not 1.0").is_err());
    assert!(eval("", "not true false").is_err());
}

#[test]
fn comparisons_and_logic() {
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with("", "1.0 < 2.0 && 3.0 > 1.0", ffi).unwrap();
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &crate::arena::Value::bool(true)
    );
}
