//! End-to-end `type` / `newtype` tests: type synonyms substitute in field
//! types, and a newtype constructor is ERASED — it has no runtime node, so the
//! payload itself is the value.
pub mod common;

use common::*;
use rill_lang::ffi::ForeignRegistry;

/// Compile `src` (which must bind `main` to the evaluated expression) and RUN
/// it once on the single-run value surface, returning the already-run program.
fn run(src: &str) -> WorldState<f32, 256> {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(decls, expr, ffi).unwrap()
}

#[test]
fn newtype_constructor_is_erased() {
    // `h = Hz 440.0` is a newtype constructor, and a newtype has NO runtime
    // constructor: `Hz 440.0` IS the `Double`. Measured on GHC 9.10.3 —
    // `seq (N undefined)` diverges on the payload (no node for `seq` to see),
    // while a one-field `data D = D Double` returns at once (a node exists) —
    // and the Core of `mk = N` is `mk = \ds -> ds `cast``, a bare coercion.
    let prog = run("newtype Hz = Hz Double; h = Hz 440.0; main = h");
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &rill_lang::arena::Value::DoubleHash(440.0),
        "a newtype leaves no wrapper: the payload IS the value"
    );
}

#[test]
fn type_synonym_substitutes() {
    // `type Angles = Double` substitutes into the record field type: `p.x`
    // projects a Double, proving the synonym resolved to Double at compile time.
    let prog = run(
        "type Angles = Double; data Point = Point { x :: Angles, y :: Angles }; p = Point { x = 1.0, y = 2.0 }; main = p.x",
    );
    let v = prog.result().unwrap();
    let val = prog.arena().get(v).unwrap();
    assert_eq!(val, &rill_lang::arena::Value::DoubleHash(1.0));
}

#[test]
fn type_declaration_order_does_not_matter() {
    // Regression: the synonym and newtype are declared AFTER the data type
    // that uses them. Registration must be order-independent.
    let prog = run(
        "data Volt = Volt { v :: Scale }; type Scale = Double; v = Volt { v = 12.0 }; main = v.v",
    );
    let v = prog.result().unwrap();
    let val = prog.arena().get(v).unwrap();
    assert_eq!(val, &rill_lang::arena::Value::DoubleHash(12.0));
}
