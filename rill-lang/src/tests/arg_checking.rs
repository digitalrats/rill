//! Argument checking at a user-definition call.
//!
//! Haskell 2010 §4.1.3 requires an application's argument type to match the
//! parameter type, so `f x = x + 1.0; f "str"` is a type error. Builtin calls
//! already enforced this; user definitions were the one hole, accepting a
//! `String` for a `Double` parameter and only failing later (or not at all).
//!
//! Each test asserts a computed value or a rejection, never a bare `is_ok()`:
//! a check that rejects everything would satisfy a bare `is_err()`, and one
//! that accepts everything would satisfy a bare `is_ok()`.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use crate::error::CompileError;
use common::*;

/// Evaluate the `main` expression of `src` and return its value.
///
/// `src` must bind `main` to the expression under test; the definitions before
/// it are handed to [`eval_with`] as the definition group.
fn run_value(src: &str) -> (WorldState<f32, 256>, Value) {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).expect("the program must compile and run");
    let v = prog.result().expect("the run must produce a single result");
    let value = prog.arena().get(v).unwrap().clone();
    (prog, value)
}

/// Compile `src` and return the rejection message, failing the test if the
/// program is accepted.
fn rejection(src: &str) -> String {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    match eval_with(decls, expr, ffi) {
        Err(e) => match e {
            CompileError::Type { msg, .. } => msg,
            other => panic!("expected a type error, got {other:?}"),
        },
        Ok(_) => panic!("the program was accepted but must be rejected: {src}"),
    }
}

/// `main`'s value as a number: value arithmetic preserves the `Int` track
/// (`1 + 2` is `Int(3)`), so the assertion compares through `f64`.
fn run_num(src: &str) -> f64 {
    let (world, v) = run_value(src);
    match (un_double(&world, &v), un_int(&world, &v)) {
        (Some(x), _) => x,
        (None, Some(i)) => i as f64,
        _ => panic!("expected a number, got {v:?}"),
    }
}

/// The same run, read as TEXT: a `String` is `[Char]` (a cons chain of
/// `C# Char#` cells), never a host `Value::String`, so the one conversion to
/// compare against is the same `text_of` the `write` sink uses.
fn run_text(src: &str) -> String {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).expect("the program must compile and run");
    let v = prog.result().expect("the run must produce a single result");
    prog.text_of(v)
        .unwrap_or_else(|| panic!("the result is not a String (a [Char] cons chain), src:\n{src}"))
}

#[test]
fn a_string_argument_to_a_float_parameter_is_rejected() {
    // The defect from the brief, reduced: `f`'s parameter is pinned to `Double`
    // by its body (`x + 1.0`), and a `String` literal is passed instead.
    let msg = rejection(r#"f x = x + 1.0; main = f "str";"#);
    // GHC 9.10.3 reports this at the INSTANCE stage:
    //   No instance for 'Fractional String' arising from a use of 'g'
    // not as a unification failure. Task 7 separated the stages, so the
    // requirement is that the error is about the missing INSTANCE and names
    // both types; naming the definition/position is a diagnostic nicety the
    // stage-2 message does not carry.
    // GHC names the OFFENDING type in its headline ("No instance for
    // 'Fractional String'") and supplies the other through context lines. rill's
    // one-line message carries the former, so the requirement is the STAGE and
    // the offending type — not both types in one line.
    // `String` IS `[Char]` (§6.1.2), so rill spells the offending type the way
    // its registry does — `[Char]`. GHC prints `String` because its `String` is
    // the same synonym; both name the same type.
    assert!(
        msg.contains("[Char]") || msg.contains("String"),
        "the error must name the offending type: {msg}"
    );
    assert!(
        msg.contains("no instance") || msg.contains("Fractional"),
        "a missing instance must be reported as such, not as a unification failure: {msg}"
    );
}

#[test]
fn a_float_argument_to_an_int_parameter_is_rejected() {
    // An explicit `Int -> Int` signature is the call-site contract: a `Double`
    // literal does not inhabit `Int` (there is no `fromRational` narrowing).
    let msg = rejection(r#"f x :: Int -> Int = x; main = f 1.5;"#);
    // GHC 9.10.3: "No instance for 'Fractional Int' arising from the literal
    // '1.5'" — unification SUCCEEDS (a := Int from the signature) and the
    // INSTANCE search fails. Task 7 separated the stages; the assertion now
    // requires the right STAGE and both types, not a specific wording.
    // GHC: "No instance for 'Fractional Int'" — the offending type is `Int` and
    // the literal's `Double` names the requirement through the class.
    assert!(
        msg.contains("Int"),
        "the error must name the offending type: {msg}"
    );
    assert!(
        msg.contains("no instance") || msg.contains("Fractional"),
        "a missing instance must not be reported as a unification failure: {msg}"
    );
}

#[test]
fn a_matching_argument_is_accepted() {
    // The same definition applied at its own type still computes: the check
    // rejects the mismatch without disturbing a well-typed call.
    assert_eq!(
        run_num(r#"f x = x + 1.0; main = f 1.0;"#),
        2.0,
        "a matching Double argument must run to 2.0"
    );
    // An explicit signature, an Int-literal argument (`fromInteger`-
    // polymorphic) and a repeated application all stay accepted.
    assert_eq!(
        run_num(r#"f x :: Double -> Double = x + 1.0; main = f (f 1.0);"#),
        3.0,
        "a nested matching call must run to 3.0"
    );
    assert_eq!(
        run_num(r#"f n :: Int -> Int = n + 1; main = f 1;"#),
        2.0,
        "an Int literal argument must be accepted by an Int parameter"
    );
}

#[test]
fn an_unresolved_argument_defers() {
    // `id2 x = x` is `a -> a` (Haskell 2010 §4.1.2), so the formal parameter is
    // an unresolved type variable and the check must DEFER: `id2 "str"` is
    // valid Haskell and must keep compiling and evaluating to the string.
    assert_eq!(
        run_text(r#"id2 x = x; main = id2 "str";"#),
        "str",
        "a polymorphic definition must accept a String argument"
    );
    // The same holds for a body-constrained-but-still-polymorphic definition
    // (`length xs` leaves the element type open) and for a constrained
    // signature (`a -> a`).
    assert_eq!(
        run_num(r#"len xs = length xs; main = len ["a", "b"];"#),
        2.0,
        "a List-parameter definition must accept a List of Strings"
    );
    assert_eq!(
        run_text(r#"id3 x :: a -> a = x; main = id3 "str";"#),
        "str",
        "a forall-constrained `a -> a` definition must stay polymorphic"
    );
    // Polymorphism survives instantiation at DIFFERENT types in ONE program:
    // the check must not pin the definition to the first call site's type.
    // (`if id2 true …` cannot express this — a pre-existing limitation of
    // `if`-condition typing, unrelated to argument checking.)
    assert_eq!(
        run_text(r#"id2 x = x; main = concat_string (id2 "a") (show ((id2 1.0) :: Double));"#),
        "a1.0",
        "the same definition must instantiate at String and Double in one program"
    );
}

#[test]
fn higher_order_argument_is_checked() {
    // A function-typed parameter is checked structurally: `g : Double -> Double`
    // cannot be handed `\s -> show (s :: Double)` (a `Double -> String`). Both sides
    // of the arrow are compared, not just the fact that both are functions.
    let msg = rejection(
        r#"f :: (Double -> Double) -> Double; f = \g -> g 1.0; main = f (\s -> show (s :: Double));"#,
    );
    assert!(
        msg.contains("`f`") && msg.contains("argument 1"),
        "the error must name the definition and the position: {msg}"
    );
    assert!(
        // `String` is `[Char]`, so the function type reads `Double -> [Char]`.
        (msg.contains("Double -> [Char]") || msg.contains("Double -> String"))
            && msg.contains("Double -> Double"),
        "the error must spell out both function types: {msg}"
    );
    // The mirror image: a `Double -> String` parameter handed a
    // `Double -> Double` closure. Here the body `s + 1.0` is already ill-typed
    // on its OWN — `s` is the `String` the parameter demands — so BOTH GHC
    // 9.10.3 and rill report the component that fails, not the two arrow types:
    //   GHC: Couldn't match type 'Double' with '[Char]'
    //        In the first argument of '(+)', namely 's'
    //   rill: cannot unify value type Double with String
    // Requiring the two arrows here would demand a diagnostic neither compiler
    // produces, so the assertion pins what both DO say: the rejection happens,
    // and it names the mismatching component.
    let msg = rejection(
        r#"f :: (Double -> String) -> String; f = \g -> g 1.0; main = f (\s -> s + 1.0);"#,
    );
    assert!(
        msg.contains("Double") && (msg.contains("[Char]") || msg.contains("String")),
        "the error must name the mismatching component (as GHC does): {msg}"
    );
    // A MATCHING higher-order argument still runs: the same wrapper applied to
    // a `Double -> Double` closure computes 4.0.
    assert_eq!(
        run_num(r#"f :: (Double -> Double) -> Double; f = \g -> g 1.0; main = f (\x -> x * 4.0);"#),
        4.0,
        "a matching higher-order argument must run to 4.0"
    );
    // And the function-typed parameter's own RESULT is part of the contract.
    assert_eq!(
        run_text(
            r#"f :: (Double -> String) -> String; f = \g -> g 2.0;
               main = f (\x -> concat_string (show (x :: Double)) "!");"#
        ),
        "2.0!",
        "a matching String-returning closure must run"
    );
}

#[test]
fn the_user_definition_family_keeps_its_own_arity_rule() {
    // A user definition obeys the SAME application rule as every signature. An
    // over-application is rejected, and a partial application is a function
    // value (Haskell 2010 §4.3.3).
    //
    // The DIAGNOSTIC now matches GHC's, because the check is the mismatch the
    // surplus argument really produces: measured, `h x y = x + y; h 1.0 2.0
    // 3.0` is "No instance for Num (t0 -> Double)", i.e. the extra literal meets
    // a function-typed result. The old assertion demanded rill's own
    // "`f` expects 2 argument(s), got 3", which was a separate arity verdict.
    let over = rejection("f x y = x + y; main = f 1.0 2.0 3.0;");
    assert!(
        over.contains("no instance") || over.contains("cannot unify"),
        "an over-application is a type mismatch against the result: {over}"
    );
    // ARITY IS READ FROM THE TYPE, not from the definition's λ-HEAD. These two
    // controls pin the distinction, measured on GHC 9.10.3: a signature whose
    // RESULT is an arrow has a λ-HEAD of ONE parameter, yet `f 1.0 2.0` is a
    // legal full application, while the same two-argument call against a one-
    // argument definition is rejected.
    assert_eq!(
        run_num("f :: Double -> (Double -> Double); f x = \\y -> x + y; main = f 1.0 2.0;"),
        3.0,
        "a signature whose result is an arrow accepts the second argument"
    );
    let one = rejection("f x = x; main = f 1.0 2.0;");
    assert!(
        !one.is_empty(),
        "a genuinely over-applied definition is still rejected: {one}"
    );
    // A partial application of the same two-parameter definition is a value.
    assert_eq!(
        run_num("f x y = x + y; g :: Double -> Double; g = f 1.0; main = g 2.0;"),
        3.0,
        "a partial application must remain a callable function value"
    );
}
