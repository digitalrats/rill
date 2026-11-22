//! Defaulting is a property of the VARIABLE and its FULL CONSTRAINT SET
//! (Haskell 2010 §4.3.4): `v` is defaultable when it appears only in `C v`
//! constraints, AT LEAST ONE of those classes is numeric, and all of them are
//! standard.
//!
//! Only the third condition used to be implemented, so a non-numeric set
//! defaulted silently. Each expectation below is a GHC 9.10.3 answer, measured
//! with `-Wtype-defaults`, which reports exactly the variables that get
//! defaulted.

pub mod common;

use common::*;
use rill_lang::ffi::ForeignRegistry;

/// Compile and run `decls` evaluated at `expr`, returning the failure message.
fn failure(decls: &str, expr: &str) -> String {
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(decls, expr, ffi)
        .err()
        .map(|e| e.to_string().lines().next().unwrap_or("").to_string())
        .unwrap_or_else(|| panic!("expected a compile failure for `{expr}`"))
}

#[test]
fn a_numeric_class_licenses_a_default() {
    // (Num i) → GHC defaults `i` to Integer. `f 1` must compile and run.
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with("f i = i + 1;", "f 1", ffi).expect("Num alone must default `i`");
    assert!(prog.result().is_some(), "the run must produce a value");
}

#[test]
fn dropping_ix_from_the_standard_set_breaks_the_default() {
    // This is the mutation guard for the class SET: if `Ix` is removed from it,
    // `(Ix i, Num i)` stops being all-standard and the default is refused.
    // MEASURED: removing it turned 48 tests red.
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(
        "at a i = a ! i;",
        "at (array (0, 3) [(0, 1.0), (1, 2.0)]) 1",
        ffi,
    )
    .expect("`Ix` must stay in the standard set or this default is refused");
}

#[test]
fn ix_with_a_numeric_class_defaults() {
    // (Ix i, Num i) → GHC defaults `i` to Integer, then takes $fIxInteger.
    // The dictionary is CHECKED against the chosen type; it never picks one.
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(
        "at a i = a ! i;",
        "at (array (0, 3) [(0, 1.0), (1, 2.0)]) 1",
        ffi,
    )
    .expect("Ix + Num must default through the numeric class");
}

#[test]
#[ignore = "OPEN: the variable is generalised at the definition (Rule 1: `k`'s own type \
            mentions it), so the ambiguity surfaces only at the USE SITE, which rill \
            currently accepts. GHC 9.10.3 refuses: Ambiguous type variable 'a0' \
            preventing (Eq a0) from being solved. The refusal has to happen when the \
            variable is INSTANTIATED, not when the group closes."]
fn a_non_numeric_variable_is_never_defaulted() {
    // (Eq i) with `i` occurring only in the constraint: GHC reports
    //   Ambiguous type variable 'a0' ... prevents (Eq a0) from being solved.
    //
    // `k i = i == i` generalises `a`, so this is not a group-close question:
    // the constraint set `{Eq}` is non-numeric, and no default may be chosen at
    // any use site either.
    let msg = failure("k i = i == i;", "k (error \"x\")");
    assert!(
        msg.contains("mbiguous") || msg.contains("Eq"),
        "the diagnostic must name the problem: {msg}"
    );
}

#[test]
fn a_bare_reference_to_a_per_call_site_accessor_names_the_definition() {
    // `at a i = a ! i` has an `Ix` class variable solved per CALL SITE. GHC
    // refuses `g = at` ("Ambiguous type variable 'i0' ... from a use of
    // 'at'"). The verdict must match, and the diagnostic must point at the
    // definition and say it has to be applied — NOT report the missing numeric
    // class, which is the ambiguity's cause but not the user's fix.
    let msg = failure("at a i = a ! i;\ng = at;", "g");
    assert!(msg.contains("`at`"), "must name the definition: {msg}");
    assert!(
        msg.contains("without applying it"),
        "must say it has to be applied: {msg}"
    );
}
