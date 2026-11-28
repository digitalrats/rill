//! OD-72: a recursive definition reached through a CURRIED application must
//! compile. Regression pin for the `reduce::ApplyExpr` β-reduction arm, which
//! checked `reducing` but never INSERTED into it, so a recursive definition was
//! inlined forever and the compiler aborted with a stack overflow.
//!
//! The distinguishing shape: the parser's currying pass turns `f a b` into
//! `((f a) b)`, i.e. `ApplyExpr` nodes, while a definition written with an
//! explicit lambda body is reached through a `Ref` callee — the SAME arm. A
//! one-parameter definition is reached through `Expr::Apply` instead, which had
//! the guard, which is why only ARITY >= 2 reproduced.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::mode::Mode;

fn compiles(src: &str) -> bool {
    let (decls, expr) = src.rsplit_once("probe = ").expect("source must bind probe");
    let expr = expr.trim().trim_end_matches(';').trim();
    crate::compile_eval::<f32, 256>(decls, expr, Mode::Complete).is_ok()
}

/// The reported shape: two parameters, recursive call, curried application.
#[test]
fn a_recursive_two_arg_definition_compiles() {
    assert!(
        compiles(
            "rep g x = cons x (rep g x);\n\
             probe = case (head (rep 0.0 42.0)) of { Nothing -> 0.0; Just x -> x };"
        ),
        "a recursive 2-arg definition must compile, not β-reduce forever"
    );
}

/// The uncurried form of the same program must keep working.
#[test]
fn a_recursive_two_arg_definition_with_explicit_lambdas_compiles() {
    assert!(compiles(
        "rep = \\g -> \\x -> cons x (rep g x);\n\
         probe = case (head (rep 0.0 42.0)) of { Nothing -> 0.0; Just x -> x };"
    ));
}

/// A NON-recursive two-argument definition must still β-reduce (the guard must
/// not turn into "never inline").
#[test]
fn a_non_recursive_two_arg_definition_still_reduces() {
    let (decls, expr) = "add2 g x = g + x;\nprobe = add2 1.0 2.0;"
        .rsplit_once("probe = ")
        .expect("bind probe");
    let expr = expr.trim().trim_end_matches(';').trim();
    let ir = crate::compile_eval::<f32, 256>(decls, expr, Mode::Complete)
        .expect("non-recursive must compile");
    // β-reduction inlines `add2`, so no closure fragment survives for it.
    assert_eq!(
        ir.fragments.len(),
        0,
        "a non-recursive call must still be inlined by β-reduction"
    );
}
