//! `()` is the UNIT type: it has exactly one inhabitant, so its name must say
//! unit, not `Void`.
//!
//! Measured on GHC 9.10.3: `:kind ()` is `data Unit = ()` (inhabited) while
//! `Void` is `data Void` (EMPTY), and both `f :: () -> Int` and
//! `g :: Void -> Int` typecheck in one module — they are different types. rill
//! has only the unit type, so the variant is misnamed.

pub mod common;
use common::*;
use rill_lang::types::ty::TypeEnv;
use rill_lang::types::ValueTy;

#[test]
fn the_unit_type_is_named_unit() {
    let env = TypeEnv::with_builtins();
    assert_eq!(env.vty_of_name("()"), Some(ValueTy::Unit));
}

#[test]
fn a_unit_value_can_be_passed_and_read() {
    // `()` is an ordinary value: a function takes it.
    let w = eval("f x = 1.0;", "f ()").expect("a unit argument is a value");
    assert!(w.result().is_some());
}
