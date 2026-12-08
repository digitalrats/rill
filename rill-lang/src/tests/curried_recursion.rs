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

/// The fragment TYPES a program compiles to, sorted, for set comparison.
fn fragment_types(decls: &str, expr: &str) -> Vec<String> {
    let ir = crate::compile_eval::<f32, 256>(decls, expr, Mode::Complete)
        .unwrap_or_else(|e| panic!("must compile: {decls}probe = {expr}\n{e}"));
    let mut tys: Vec<String> = ir.fragments.iter().map(|f| format!("{:?}", f.ty)).collect();
    tys.sort();
    tys
}

/// A NON-recursive two-argument definition must still β-reduce (the guard must
/// not turn into "never inline").
///
/// The bar is NOT "zero fragments": a program's fragment table holds the
/// BASELINE bodies every program carries, so `probe = 1.0 + 2.0` alone already
/// compiles to 17 of them (measured). Counting to zero therefore failed for a
/// reason that had nothing to do with `add2`, and read as "β-reduction broke"
/// when it had not.
///
/// The property that DOES isolate the reduction is that the definition leaves no
/// trace: `add2 1.0 2.0` must compile to exactly the same fragment table as the
/// same expression with `add2` never written, which is `1.0 + 2.0`. That is what
/// GHC's desugarer answers too — measured on 9.10.3, `-ddump-ds` gives
/// `main = print $fShowDouble (+ $fNumDouble (D# 1.0##) (D# 2.0##))`, with no
/// residual binding for `add2`.
#[test]
fn a_non_recursive_two_arg_definition_still_reduces() {
    let with_def = fragment_types("add2 g x = g + x;\n", "add2 1.0 2.0");
    // The SAME expression with the definition inlined by hand: if β-reduction
    // happened the two programs are indistinguishable, and if `add2` became a
    // closure the definitions' fragment would show up as an extra entry.
    let reduced = fragment_types("", "1.0 + 2.0");
    assert_eq!(
        with_def, reduced,
        "a non-recursive call must leave no trace: `add2 1.0 2.0` has to compile \
         to the same fragments as `1.0 + 2.0`"
    );
}
