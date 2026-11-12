//! B3-1: the unary value model — a process type carries a single `ValueTy`,
//! with no `Rate`/`Channel`/`Scalar`. Signals are the ordinary
//! `ValueTy::Buffer`, which carries its sample element. These are the
//! source-of-truth tests for the type system.

use rill_lang::lexer::tokenize;
use rill_lang::parser::parse;
use rill_lang::types::infer::infer_module;
use rill_lang::types::ty::ValueTy;

/// The resolved `foo` type together with the environment its `Symbol`s were
/// minted in — a spelling can only be read through that same table.
fn arrowty_typed(src: &str) -> (rill_lang::types::ty::TypeEnv, rill_lang::types::ty::ArrowTy) {
    let p = parse(&tokenize(src).unwrap(), src.as_bytes()).unwrap();
    let tp = infer_module(&p, rill_lang::mode::Mode::default()).unwrap();
    (tp.type_env.clone(), tp.decl_schemes["foo"].ty.clone())
}

fn arrowty(src: &str) -> rill_lang::types::ty::ArrowTy {
    arrowty_typed(src).1
}

#[test]
fn arrowty_is_plain_value_types() {
    // The process type is a single value type — no Channel/Rate/Scalar vector.
    let t = arrowty("foo = 1.0");
    assert!(matches!(t.vty, ValueTy::Double));
}

#[test]
fn list_and_float_are_equal_data() {
    // All data is equal: a List-typed arrow and a Double-typed arrow are the
    // same ArrowTy shape, differing only in the ValueTy element.
    let t = arrowty(r"foo = case (head [1.0, 2.0]) of { Nothing -> 0.0; Just x -> x }");
    assert!(matches!(t.vty, ValueTy::Double));
}

#[test]
fn record_is_an_ordinary_value_type() {
    let (env, t) = arrowty_typed(
        "data Point = Point { x: Double, y: Double }; foo = Point { x: 1.0, y: 2.0 }",
    );
    assert!(matches!(&t.vty, ValueTy::Con(name, _) if name.is(&env, "Point")));
}
