//! The unit type: `data () = ()`.
//!
//! Haskell 2010 names it `()` and nothing else — §4.1.2 puts it in the `gtycon`
//! production ("The trivial type is written as `()` … it denotes the 'nullary
//! tuple' type"), §3.9 makes `()` its only value, and §6.1.5 derives six
//! classes for it. The word `Unit` occurs in the whole Report exactly once, in
//! the §3.9 section TITLE, and never as a type name; it is GHC's internal name
//! (`:info ()` prints `data Unit = ()`), and GHC answers `f :: Unit -> Int`
//! with `Not in scope: type constructor or class 'Unit'`.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::types::ty::TypeEnv;
use crate::types::ValueTy;
use common::*;

#[test]
fn the_unit_type_is_named_parentheses_and_nothing_else() {
    // Haskell 2010, measured against the Report itself:
    //
    //   * §4.1.2 puts the unit type in the `gtycon` production — "The trivial
    //     type is written as `()` and has kind ∗ ... it denotes the 'nullary
    //     tuple' type" — so `()` IS the type's name;
    //   * §3.9 makes `()` its only value except ⊥;
    //   * the word `Unit` appears in the whole Report exactly ONCE, in the §3.9
    //     section title, and never as a type name.
    //
    // GHC agrees: `:info ()` prints `data Unit = ()` (an internal ghc-prim
    // name), while `f :: Unit -> Int` is `Not in scope: type constructor or
    // class 'Unit'`. So a language conforming to the Report has ONE spelling.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let unit = ValueTy::builtin_ty(&env, "()", Vec::new());
    assert_eq!(env.vty_of_name_in("()", 4), Some(unit.clone()));
    assert!(
        env.is_type_name("()"),
        "the type's name must resolve as a type"
    );
    assert_eq!(
        env.type_entry("Unit"),
        None,
        "`Unit` is GHC's internal name, never a Haskell 2010 type name"
    );
    // A diagnostic quotes the same spelling.
    assert_eq!(env.type_spelling(&unit), "()");
}

#[test]
fn the_unit_type_name_is_rejected_by_the_compiler_that_ghc_rejects() {
    // The other half of the same guarantee: it is not enough for the registry to
    // omit `Unit` — a signature naming it must FAIL, exactly as GHC does.
    let err = match eval("f :: Unit -> Int;\nf x = 1;", "f 1") {
        Ok(_) => panic!("`Unit` is GHC's internal name, never a Haskell 2010 type name"),
        Err(e) => e.to_string(),
    };
    assert!(
        err.contains("unknown type name `Unit`"),
        "a signature naming `Unit` must be rejected: {err}"
    );
    // Control: the Report's spelling compiles.
    assert!(eval("f :: () -> ();\nf x = x;", "f ()").is_ok());
}

#[test]
fn a_unit_value_can_be_passed_and_read() {
    // `()` is an ordinary value: a function takes it.
    let w = eval("f x = 1.0;", "f ()").expect("a unit argument is a value");
    assert!(w.result().is_some());
}
