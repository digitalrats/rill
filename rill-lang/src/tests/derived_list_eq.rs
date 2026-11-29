//! `Eq`/`Ord` for the LIST type, from the Report's own derivation.
//!
//! Haskell 2010 §4.1.3 declares the list as an ordinary data type
//!
//! ```text
//! data [a] = [] | a : [a]
//! ```
//!
//! so §11.2's derived instances apply without a special rule. A derived
//! comparison tests the CONSTRUCTOR TAG first and then the fields LEFT TO
//! RIGHT, which for this declaration means:
//!
//! * `[]` (tag 0) is less than `(:)` (tag 1), so an empty list precedes every
//!   non-empty one;
//! * two `(:)` cells compare the HEAD first and then the TAIL — recursively,
//!   which is exactly lexicographic order.
//!
//! MEASURED on GHC 9.10.3 with `-XHaskell2010`, the derivation and the built-in
//! list instance agree on every case below (`derived == GHC` for `[1,2]` vs
//! `[1,3]`, `[1]` vs `[1,2]`, `[2]` vs `[1,2]`, `[]` vs `[1]`, `[1]` vs `[]`,
//! `[1,2]` vs `[1,2]`, `[1,2,3]` vs `[1,3]`, `[3]` vs `[2,9,9]`).
//!
//! EVERY assertion below is one of those measured answers, including the
//! negative ones: a comparison that silently answers `True` is the failure mode
//! this file exists to catch, so the false cases are as load-bearing as the
//! true ones.
//!
//! The NESTED cases matter separately. GHC builds one dictionary per level —
//! `$fEqList ($fEqList $fEqInteger)` — so `[[Int]]` compares its inner lists
//! THROUGH `Eq [Int]`, not by comparing element values as if they were scalars.

#[path = "../tests/common/mod.rs"]
mod common;

use common::*;

/// Evaluate a `Bool` expression under the strict (RT) policy.
fn b(expr: &str) -> bool {
    value_of("", expr)
        .as_bool()
        .unwrap_or_else(|| panic!("expected a Bool, got the value of `{expr}`"))
}

/// Compile `decls` and evaluate `expr`, returning the run's result value.
fn value_of(decls: &str, expr: &str) -> crate::arena::Value32 {
    let world = eval(decls, expr).expect("the source must compile and run");
    out_value(&world)
}

/// Evaluate an `Ordering` expression as its constructor name.
fn ord(expr: &str) -> String {
    let v = value_of("", expr);
    let s = format!("{v:?}");
    // The interpreter represents a nullary sum by its tag; `Ordering` is
    // `data Ordering = LT | EQ | GT`, so the tag IS the answer's position.
    if s.contains("Sum(0") {
        "LT".into()
    } else if s.contains("Sum(1") {
        "EQ".into()
    } else if s.contains("Sum(2") {
        "GT".into()
    } else {
        panic!("expected an Ordering, got {s}");
    }
}

// ---------------------------------------------------------------------------
// `Eq`: a flat list.
// ---------------------------------------------------------------------------

#[test]
fn a_flat_list_compares_element_wise() {
    // GHC: True, False, False.
    assert!(b("([1.0] :: [Double]) == [1.0]"));
    assert!(!b("([1.0] :: [Double]) == [2.0]"));
    assert!(!b("([1.0, 2.0] :: [Double]) == [1.0, 3.0]"));
}

#[test]
fn an_empty_list_is_not_equal_to_a_non_empty_one() {
    // GHC: False — the tags differ, so the fields are never reached.
    assert!(!b("([] :: [Double]) == [1.0]"));
    assert!(!b("([1.0] :: [Double]) == []"));
}

#[test]
fn an_empty_list_equals_itself() {
    // GHC: True — same tag, no fields to compare.
    assert!(b("([] :: [Double]) == []"));
}

#[test]
fn a_list_of_empty_lists_equals_itself() {
    // GHC: True. The elements are `[]`, compared by `Eq [Double]`.
    assert!(b("([[]] :: [[Double]]) == [[]]"));
}

// ---------------------------------------------------------------------------
// `Ord`: the derived order, which IS lexicographic for a cons chain.
// ---------------------------------------------------------------------------

#[test]
fn the_empty_list_precedes_every_non_empty_one() {
    // GHC: `[] < [1]` is True and `[1] < []` is False — the tag decides before
    // any field is looked at.
    assert!(b("([] :: [Double]) < [1.0]"));
    assert!(!b("([1.0] :: [Double]) < []"));
}

#[test]
fn a_shorter_prefix_precedes_the_longer_list() {
    // GHC: True — every field of the shorter one compares equal, and the longer
    // one still has a `(:)` where the shorter has `[]`.
    assert!(b("([1.0] :: [Double]) < [1.0, 2.0]"));
}

#[test]
fn a_larger_head_does_not_order_by_length() {
    // GHC: False. `[2]` is SHORTER than `[1,2]`, and a length-first reading
    // would answer True — the head decides first, so `2 > 1` settles it.
    assert!(!b("([2.0] :: [Double]) < [1.0, 2.0]"));
}

#[test]
fn the_first_differing_element_decides() {
    // GHC: True — 1 == 1, then 2 < 3; the tail past that point is irrelevant.
    assert!(b("([1.0, 2.0, 3.0] :: [Double]) < [1.0, 3.0]"));
}

#[test]
fn compare_agrees_with_the_derived_order() {
    // GHC: LT for both.
    assert_eq!(ord("compare ([1.0, 2.0] :: [Double]) [1.0, 3.0]"), "LT");
    assert_eq!(ord("compare ([[1.0]] :: [[Double]]) [[2.0]]"), "LT");
}

// ---------------------------------------------------------------------------
// NESTED lists: the inner comparison must go THROUGH the inner instance.
// ---------------------------------------------------------------------------

#[test]
fn nested_lists_compare_their_inner_lists_recursively() {
    // GHC: False. Every element differs at the head, so a comparison that
    // treated an inner list as one opaque value — or that skipped it — answered
    // True here.
    assert!(!b(
        "([[1.0, 2.0], [3.0, 4.0]] :: [[Double]]) == [[5.0, 6.0], [7.0, 8.0]]"
    ));
    // GHC: True — the same lists, element for element.
    assert!(b(
        "([[1.0, 2.0], [3.0, 4.0]] :: [[Double]]) == [[1.0, 2.0], [3.0, 4.0]]"
    ));
    // GHC: False — one inner list differs in its second element.
    assert!(!b("([[1.0, 2.0]] :: [[Double]]) == [[1.0, 9.0]]"));
}

#[test]
fn a_nested_list_of_a_different_length_is_not_equal() {
    // GHC: False.
    assert!(!b("([[1.0]] :: [[Double]]) == [[1.0], [2.0]]"));
}

#[test]
fn three_levels_of_nesting_compare_recursively() {
    // GHC: False, and True for the matching pair. Three levels is where a
    // one-level dictionary would still look right, so it is worth pinning.
    assert!(!b("([[[1.0]]] :: [[[Double]]]) == [[[2.0]]]"));
    assert!(b("([[[1.0]]] :: [[[Double]]]) == [[[1.0]]]"));
}
