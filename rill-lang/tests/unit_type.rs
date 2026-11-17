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
    // `()` is the SOURCE spelling of the unit type, not a registry name —
    // measured on GHC 9.10.3: `data Unit2 = ()` is `Illegal binding of an
    // existing name: ()`, so `()` is built-in syntax, while the type it denotes
    // is `Unit` (`:info ()` prints `data Unit = ()`). The parser therefore
    // spells a type position `()` as `Unit`, and `Unit` is what the registry
    // holds.
    let env = TypeEnv::with_builtins();
    assert_eq!(
        env.vty_of_name("Unit"),
        Some(ValueTy::Con(env.intern("Unit"), Vec::new()))
    );
    // The two spellings denote ONE type: a `()` signature and a `Unit` one are
    // the same function type, and `()` is what a diagnostic prints back.
    let unit = ValueTy::Con(env.intern("Unit"), Vec::new());
    assert_eq!(env.type_spelling(&unit), "()");
}

#[test]
fn a_unit_value_can_be_passed_and_read() {
    // `()` is an ordinary value: a function takes it.
    let w = eval("f x = 1.0;", "f ()").expect("a unit argument is a value");
    assert!(w.result().is_some());
}
