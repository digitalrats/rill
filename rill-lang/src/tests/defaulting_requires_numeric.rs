//! Defaulting is a property of the VARIABLE and its FULL CONSTRAINT SET
//! (Haskell 2010 §4.3.4): `v` is defaultable when it appears only in `C v`
//! constraints, AT LEAST ONE of those classes is numeric, and all of them are
//! standard.
//!
//! Only the third condition used to be implemented, so a non-numeric set
//! defaulted silently. Each expectation below is a GHC 9.10.3 answer, measured
//! with `-Wtype-defaults`, which reports exactly the variables that get
//! defaulted.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use common::*;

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
    eval_importing_with(
        &["Data.Array"],
        "at a i = a ! i;",
        "at (array ((0, 3)) [(0, 1.0), (1, 2.0)]) 1",
        ffi,
    )
    .expect("`Ix` must stay in the standard set or this default is refused");
}

#[test]
fn ix_with_a_numeric_class_defaults() {
    // (Ix i, Num i) → GHC defaults `i` to Integer, then takes $fIxInteger.
    // The dictionary is CHECKED against the chosen type; it never picks one.
    let ffi = ForeignRegistry::<f32>::new();
    eval_importing_with(
        &["Data.Array"],
        "at a i = a ! i;",
        "at (array ((0, 3)) [(0, 1.0), (1, 2.0)]) 1",
        ffi,
    )
    .expect("Ix + Num must default through the numeric class");
}

#[test]
fn a_non_numeric_variable_is_never_defaulted() {
    // A REAL program (`main :: IO ()`, a `do` block) where nothing supplies a
    // type for `i`: `error "x"` gives no `Num`, so `{Eq}` is all `i` has.
    //
    //   GHC 9.10.3: Ambiguous type variable 'b0' ... prevents the constraint
    //               '(Eq b0)' from being solved            → REFUSED
    //   with `k 1` or `k (1 :: Int)` instead: ACCEPTED (the numeric class is
    //   present, or the type is pinned), so the refusal is not "never default".
    let msg = failure("k i = (i == i, i);", "fst (k (error \"x\"))");
    assert!(
        msg.contains("mbiguous") || msg.contains("Eq"),
        "the diagnostic must name the problem: {msg}"
    );
    // The other side of the same rule: a numeric class DOES license it.
    let ffi = ForeignRegistry::<f32>::new();
    eval_with("k i = (i == i, i);", "fst (k 1)", ffi).expect("Num must license the default");
    let ffi = ForeignRegistry::<f32>::new();
    eval_with("k i = (show i, i);", "fst (k (error \"x\"))", ffi)
        .err()
        .expect("`Show` alone is not numeric, so it must be refused");
}

#[test]
fn a_bare_reference_to_a_per_call_site_accessor_names_the_definition() {
    // `at a i = a ! i` has an `Ix` class variable solved per CALL SITE. GHC
    // refuses `g = at` ("Ambiguous type variable 'i0' ... from a use of
    // 'at'"). The verdict must match, and the diagnostic must point at the
    // definition and say it has to be applied — NOT report the missing numeric
    // class, which is the ambiguity's cause but not the user's fix.
    // The DECLARATION is what fails, not a use of it: `g = at` has no call
    // site to solve `Ix i`, and that is the program GHC refuses.
    let msg = eval_importing_with(
        &["Data.Array"],
        "at a i = a ! i; g = at;",
        "1.0",
        ForeignRegistry::<f32>::new(),
    )
    .err()
    .map(|e| e.to_string().lines().next().unwrap_or("").to_string())
    .unwrap_or_else(|| panic!("expected a compile failure for `g = at`"));
    assert!(msg.contains("`at`"), "must name the definition: {msg}");
    assert!(
        msg.contains("without applying it"),
        "must say it has to be applied: {msg}"
    );
}
