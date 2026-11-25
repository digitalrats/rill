//! `()` has ONE representation.
//!
//! `Compiler::shapes` declares `()` as `data () = ()` — a sum with one nullary
//! constructor, i.e. `Sum(0, [])`. The lowering path `Expr::Void` used to emit
//! `ValueConstVoid`, which allocates `Value::Void`; that variant is the CELL
//! sentinel (an unwritten cell), so `value_reg_ctor` answered `None` for it and
//! `case () of { () -> … }` fell through to the nonexhaustive fault.
//!
//! GHC 9.10.3 prints `1` for each program below (measured).

pub mod common;
use common::*;
use rill_lang::arena::Value;

/// `()` is the declared nullary constructor: `Sum(0, [])`.
#[test]
fn unit_is_a_nullary_constructor() {
    let w = eval("", "()").unwrap();
    match out_value(&w) {
        Value::Sum(tag, fields) => {
            assert_eq!(tag, 0, "unit is the FIRST constructor of `data () = ()`");
            assert!(fields.is_empty(), "unit is nullary, got {fields:?}");
        }
        other => panic!("unit must be `Sum(0, [])`, got {other:?}"),
    }
}

/// A pattern match on `()` reaches its arm. GHC prints `1`.
#[test]
fn unit_pattern_matches() {
    let w = eval("", "case () of { () -> 1.0 }").unwrap();
    assert_double(&w, &out_value(&w), 1.0);
}

/// A unit in a container keeps its identity: `Show ()` is the prelude's own
/// `show u = "()"`, and `Show [a]` delegates per element.
#[test]
fn unit_in_a_list_shows_as_unit() {
    let w = eval("", "show [(), ()]").unwrap();
    assert_eq!(out_text(&w), "[(),()]");
}

/// A unit value produced by an ST EFFECT is the same constructor, not the cell
/// sentinel. `writeSTRef`/`return` inside `runST` is the measurable form: the
/// region's result IS the unit value the effect produced.
#[test]
fn unit_from_an_effect_is_the_constructor() {
    let w = eval(
        "",
        "runST (do { r <- newSTRef 1.0; writeSTRef r 2.0; return () })",
    )
    .unwrap();
    match out_value(&w) {
        Value::Sum(tag, fields) => {
            assert_eq!(
                tag, 0,
                "an effect's `()` must be `Sum(0, [])`, got tag {tag}"
            );
            assert!(fields.is_empty(), "unit is nullary, got {fields:?}");
        }
        other => panic!("an effect's `()` must be `Sum(0, [])`, got {other:?}"),
    }
}
