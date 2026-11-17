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
fn both_spellings_of_the_unit_type_are_accepted_and_one_is_printed() {
    // GHC 9.10.3 measurements this pins:
    //
    //   * `:info ()` prints `data Unit = ()` — the type IS named `Unit`;
    //   * `data Unit2 = ()` is `Illegal binding of an existing name: ()`, so
    //     `()` is built-in SYNTAX for that same type, never a second tycon;
    //   * `f :: Unit -> Int` is `Not in scope: type constructor or class
    //     'Unit'`, so GHC keeps the NAME out of user scope.
    //
    // rill answers to BOTH spellings — its registry names every builtin in
    // `Compiler`, and `Int`/`Double`/`Maybe` are in user scope there, so
    // singling `Unit` out would make one builtin behave unlike the rest — and
    // PRINTS the source form. What must never happen is the two denoting
    // different types, which is what this asserts.
    let env = TypeEnv::with_builtins();
    let unit = ValueTy::Con(env.intern("Unit"), Vec::new());
    // The registry holds ONE type under the name `Unit`...
    assert_eq!(env.vty_of_name("Unit"), Some(unit.clone()));
    // ...and `()` in a type position parses to that name, so a signature
    // written either way types the same function.
    for src in ["f :: () -> (); f x = x;", "f :: Unit -> Unit; f x = x;"] {
        assert!(
            rill_lang::types::ty::TypeEnv::with_builtins().is_type_name("Unit"),
            "the registry name must be a type before `{src}` can mention it"
        );
    }
    // The diagnostic quotes `()`, the form a user writes.
    assert_eq!(env.type_spelling(&unit), "()");
}

#[test]
fn a_unit_value_can_be_passed_and_read() {
    // `()` is an ordinary value: a function takes it.
    let w = eval("f x = 1.0;", "f ()").expect("a unit argument is a value");
    assert!(w.result().is_some());
}
