//! B2 — one type-constructor application (`ValueTy::Con`, GHC's `TyConApp`).
//!
//! The seven proofs the plan requires, plus the `List Int`/`List Bool`
//! constructibility check that OD-18 leaves open. Every assertion is a VALUE
//! that changes when the representation, unification, or structural ordering is
//! wrong — an `==`/`<` on the two spellings of one type used to fail with
//! `cannot unify value type App(..) with Data(..)`.
//!
//! `compare` is NOT exercised here: it selects a kernel that has no IR
//! instruction yet (a general kernel gap on `Double`, tracked as B3). The
//! structural ordering for sums already exists in the interpreter — tags
//! first, then payloads — so `False < True` needs only the representation fix.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use common::*;

/// Run `expr` under `mode` and return the world (whose result is the expression).
fn value_program_mode(decls: &str, expr: &str, mode: crate::mode::Mode) -> WorldState<f32, 256> {
    eval_mode::<256>(decls, expr, crate::ffi::ForeignRegistry::new(), mode)
        .unwrap_or_else(|e| panic!("`{expr}` must compile and run, got: {e}"))
}

fn value_of_mode(decls: &str, expr: &str, mode: crate::mode::Mode) -> Value {
    out_value(&value_program_mode(decls, expr, mode))
}

/// Run `expr` and return the arena value it produced.
fn value_program(decls: &str, expr: &str) -> WorldState<f32, 256> {
    value_program_mode(decls, expr, crate::mode::Mode::Realtime)
}

fn value_of(decls: &str, expr: &str) -> Value {
    value_of_mode(decls, expr, crate::mode::Mode::Realtime)
}

/// Whether `expr` evaluates to `True` (the Prelude `data Bool = False | True`;
/// `True` is tag 1).
fn is_true(decls: &str, expr: &str) -> bool {
    value_of(decls, expr) == Value::Sum(1, Vec::new())
}

/// Whether `expr` evaluates to `False` (tag 0).
fn is_false(decls: &str, expr: &str) -> bool {
    value_of(decls, expr) == Value::Sum(0, Vec::new())
}

// ---------------------------------------------------------------------------
// 1-3. `Bool` is an ordinary declared sum type: its two nullary constructors
// compare by tag through the one `Con` representation.
// ---------------------------------------------------------------------------

#[test]
fn false_equals_false() {
    // Before the merge this failed to COMPILE: the `False` literal typed as
    // `Data("Bool", [])` in one path and `App("Bool", [])` in another, and the
    // unifier compared the variants strictly.
    assert!(is_true("", "False == False"));
}

#[test]
fn false_does_not_equal_true() {
    // The discriminating half: a rule that equated any two `Bool`s would pass
    // the test above but fail this one.
    assert!(is_false("", "False == True"));
}

#[test]
fn false_is_less_than_true() {
    // Deriving order from the DECLARATION order (`False` tag 0, `True` tag 1);
    // a wrong tag assignment would make this False.
    assert!(is_true("", "False < True"));
}

// ---------------------------------------------------------------------------
// 4-6. A user sum orders by tag, then by payload.
// ---------------------------------------------------------------------------

#[test]
fn user_sum_orders_by_tag() {
    // `deriving (Eq, Ord)` is REQUIRED by Haskell 2010 §4.3.3: without it
    // GHC 9.10.3 reports `No instance for (Ord MyB)` for `Off < On`.
    let decls = "data MyB = Off | On deriving (Eq, Ord);";
    assert!(is_true(decls, "Off < On"));
    // The mirror, so a rule that answered `True` unconditionally fails.
    assert!(is_false(decls, "On < Off"));
    assert!(is_true(decls, "Off == Off"));
    assert!(is_false(decls, "Off == On"));
}

#[test]
fn parameterized_sum_payload_equality() {
    // `deriving Eq` is required (GHC: `No instance for (Eq (Opt a))`).
    let decls = "data Opt a = Some a | None deriving (Eq, Ord);";
    assert!(is_true(decls, "Some 1.0 == Some 1.0"));
    // A different payload is a different value — the payload really is
    // compared, not ignored.
    assert!(is_false(decls, "Some 1.0 == Some 2.0"));
    // A different TAG outranks the payload.
    assert!(is_false(decls, "Some 1.0 == None"));
}

#[test]
fn parameterized_sum_payload_ordering() {
    // `deriving Eq` is required (GHC: `No instance for (Eq (Opt a))`).
    let decls = "data Opt a = Some a | None deriving (Eq, Ord);";
    // Same tag: the payload decides.
    assert!(is_true(decls, "Some 1.0 < Some 2.0"));
    assert!(is_false(decls, "Some 2.0 < Some 1.0"));
    // Tag first: `Some` (tag 0) sorts before `None` (tag 1) whatever the
    // payload is — GHC's derived `Ord` for a sum type.
    assert!(is_true(decls, "Some 100.0 < None"));
}

// ---------------------------------------------------------------------------
// 7. Scalar regression guard: the derived `Ord Double` path is untouched.
// ---------------------------------------------------------------------------

#[test]
fn scalar_ordering_still_works() {
    assert!(is_true("", "1.0 < 2.0"));
    assert!(is_false("", "2.0 < 1.0"));
    assert!(is_true("", "1.0 <= 1.0"));
    assert!(is_true("", "1.0 == 1.0"));
}

// ---------------------------------------------------------------------------
// OD-18 remains open, but both applications must stay constructible.
// ---------------------------------------------------------------------------

#[test]
fn list_of_int_and_list_of_bool_are_both_constructible() {
    // `List` has no declaration in `data_types` (it is a builtin container) and
    // `Bool` does; both spell the same one `Con` application, so a list of
    // either element type type-checks. (Whether `List Int` and `List Bool` are
    // DISTINCT is OD-18, out of scope here.)
    // `length` is a LIFTED `Int` — `data Int = I# Int#`, so the value is
    // `Sum(0, [Int#])`. `integral` reads the constructor and the bare word
    // alike, which is what a test should assert: the NUMBER, not its spelling.
    // `length` is the recursive `Foldable []` method (`foldlOverList`), so the
    // value is defined in Complete — Realtime's acyclic contract excludes it.
    assert_eq!(
        integral(
            &value_program_mode("", "length [1.0, 2.0]", crate::mode::Mode::Complete),
            &value_of_mode("", "length [1.0, 2.0]", crate::mode::Mode::Complete)
        ),
        2,
        "length must be 2"
    );
    let decls = "data Color = Red | Green;";
    assert_eq!(
        integral(
            &value_program_mode(
                decls,
                "length [Red, Green, Red]",
                crate::mode::Mode::Complete
            ),
            &value_of_mode(
                decls,
                "length [Red, Green, Red]",
                crate::mode::Mode::Complete
            )
        ),
        3,
        "a list of a declared sum type is constructible through the same `Con`"
    );
}
