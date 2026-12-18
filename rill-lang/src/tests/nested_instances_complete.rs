//! NESTED derived instances under the LAZY (Complete) evaluation policy.
//!
//! `derived_list_eq.rs` pins the VALUES of list comparison, but every case there
//! runs under `Mode::RelaxedRT`: EAGER evaluation (so the dictionary chain is
//! INLINED away — no thunk cells) with recursion ALLOWED (so the library's own
//! `foldl`/`show` are expressible). Strict `Mode::Realtime` bans recursion, and
//! a `show` of a list is a fold — that is the one path this file cannot use.
//! The lazy policy keeps it as real runtime structure — a call, a thunk, a
//! capture — so it exercises a path the strict runs never reach.
//!
//! MEASURED DEFECT this file exists to catch: in Complete mode a nested
//! comparison or rendering faulted with `match is non-exhaustive at runtime`
//! while the strict run of the very same expression answered correctly. The
//! cause was a REGISTER number leaking between frames: `lower_fragment` restored
//! `value_locals`/`fragment_captures`/`next_value_reg` on the way out but left
//! the `anchor_*` maps (a NAME → REGISTER cache) global, so a nested frame read
//! a register that belonged to another frame's numbering. Its body then read a
//! capture that was never bound.
//!
//! Every expected value below was MEASURED on GHC 9.10.3 with `-XHaskell2010`
//! and the same expression, so a regression here is a divergence from the
//! Report's own instances, not a preference.
//!
//! A dictionary chain is only real when it has TWO levels or more: `[Int]` needs
//! `Eq [Int]` → `Eq Int`, while `[[Int]]` needs `Eq [[Int]]` → `Eq [Int]` →
//! `Eq Int`, and it is the middle level — a generated body being applied to
//! another generated body — that the strict policy used to flatten away.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::mode::Mode;
use common::*;

/// Evaluate `expr` under BOTH policies and return the answers as text.
///
/// The mode is a policy of one evaluator, so the two MUST agree on a value: a
/// disagreement is the defect class this file pins, and comparing them here
/// means a case cannot pass by only being measured in one policy.
fn both(expr: &str) -> (String, String) {
    let run = |mode: Mode| {
        let mut world = eval_mode::<256>("", expr, crate::ffi::ForeignRegistry::new(), mode)
            .unwrap_or_else(|e| panic!("run failed under {mode:?}: {e}\nexpr: {expr}"));
        let v = world.result().expect("the run produced no result");
        world
            .test_text_of(v)
            .unwrap_or_else(|| panic!("the result is not a String\nmode: {mode:?}\nexpr: {expr}"))
    };
    (run(Mode::RelaxedRT), run(Mode::Complete))
}

/// [`both`] for a `Bool` expression: the answer is the constructor tag.
fn bool_both(expr: &str) -> (bool, bool) {
    let run = |mode: Mode| {
        let world = eval_mode::<256>("", expr, crate::ffi::ForeignRegistry::new(), mode)
            .unwrap_or_else(|e| panic!("run failed under {mode:?}: {e}\nexpr: {expr}"));
        out_value(&world)
            .as_bool()
            .unwrap_or_else(|| panic!("expected a Bool from `{expr}`"))
    };
    (run(Mode::RelaxedRT), run(Mode::Complete))
}

/// Assert a `Bool` expression answers `want` under BOTH policies.
///
/// The message names the policy that disagreed, because "the lazy run differs
/// from the strict one" is the whole subject of this file.
fn assert_bool(expr: &str, want: bool) {
    let (strict, complete) = bool_both(expr);
    assert_eq!(
        strict, want,
        "Strict answered {strict} for `{expr}`, GHC answers {want}"
    );
    assert_eq!(
        complete, want,
        "Complete answered {complete} for `{expr}`, GHC answers {want}"
    );
}

/// Assert `show expr` is `want` under BOTH policies.
fn assert_show(expr: &str, want: &str) {
    let (strict, complete) = both(&format!("show ({expr})"));
    assert_eq!(
        strict, want,
        "Strict rendered `show ({expr})` as {strict:?}, GHC renders {want:?}"
    );
    assert_eq!(
        complete, want,
        "Complete rendered `show ({expr})` as {complete:?}, GHC renders {want:?}"
    );
}

// ---------------------------------------------------------------------------
// `Eq` at three levels. GHC: True, False, True, False.
// ---------------------------------------------------------------------------

#[test]
fn a_list_of_lists_compares_its_inner_lists() {
    // `Eq [[Int]]` = `Eq [Int]` applied to the element dictionary; the inner
    // comparison is a DERIVED body calling another derived body, which is the
    // two-level chain that the strict policy inlines.
    assert_bool(
        "([[1, 2], [3, 4]] :: [[Integer]]) == [[1, 2], [3, 4]]",
        true,
    );
    // The second inner list differs in its LAST element, so the comparison has
    // to reach the tail of the inner list rather than stopping at the head.
    assert_bool(
        "([[1, 2], [3, 4]] :: [[Integer]]) == [[1, 2], [3, 5]]",
        false,
    );
    // Three levels: `Eq [[[Int]]]` → `Eq [[Int]]` → `Eq [Int]` → `Eq Int`.
    assert_bool("([[[1]]] :: [[[Integer]]]) == [[[1]]]", true);
    assert_bool("([[[1]]] :: [[[Integer]]]) == [[[2]]]", false);
}

#[test]
fn an_empty_nested_list_equals_itself() {
    // No element is compared, so this isolates the DICTIONARY chain from the
    // element values: the fault this file was written for happened here too.
    assert_bool("([] :: [[Integer]]) == []", true);
    assert_bool("([] :: [[[Integer]]]) == []", true);
    // The falses prove the emptiness is actually read, not ignored.
    assert_bool("([] :: [[Integer]]) == [[1]]", false);
    assert_bool("([[1]] :: [[Integer]]) == []", false);
}

#[test]
fn a_list_of_pairs_compares_its_pairs() {
    // `Eq [(Int, Int)]` = `Eq (Int, Int)` → `Eq Int`, so the pair instance is
    // applied as a dictionary ARGUMENT to the list instance.
    assert_bool(
        "([(1, 2), (3, 4)] :: [(Integer, Integer)]) == [(1, 2), (3, 4)]",
        true,
    );
    assert_bool(
        "([(1, 2), (3, 4)] :: [(Integer, Integer)]) == [(1, 2), (3, 5)]",
        false,
    );
    // A pair nested INSIDE a list inside a list: three different instance heads
    // (`[]`, `Tuple2`, `[]`) on one chain.
    assert_bool("([[(1, 2)]] :: [[(Integer, Integer)]]) == [[(1, 2)]]", true);
}

#[test]
fn a_list_of_maybes_compares_its_payloads() {
    // `Eq [Maybe Int]` = `Eq (Maybe Int)` → `Eq Int`.
    assert_bool(
        "([Just 1, Nothing] :: [Maybe Integer]) == [Just 1, Nothing]",
        true,
    );
    // `Nothing` vs `Just` is a TAG difference, so the payload is never reached.
    assert_bool("([Just 1] :: [Maybe Integer]) == [Nothing]", false);
    // The payload really is compared, not ignored.
    assert_bool("([Just 1] :: [Maybe Integer]) == [Just 2]", false);
}

// ---------------------------------------------------------------------------
// `Ord` on the same chains: GHC orders lexicographically through the element
// dictionary, so a one-level implementation answers the wrong side.
// ---------------------------------------------------------------------------

#[test]
fn a_list_of_lists_orders_lexicographically() {
    assert_bool("([1, 2] :: [Integer]) < [1, 3]", true);
    assert_bool("([(1, 2)] :: [(Integer, Integer)]) < [(1, 3)]", true);
    assert_bool("([[1, 2]] :: [[Integer]]) < [[1, 3]]", true);
    // The mirror: a comparison that answered `True` unconditionally fails here.
    assert_bool("([[1, 3]] :: [[Integer]]) < [[1, 2]]", false);
    assert_bool("([[1, 2]] :: [[Integer]]) < [[1, 2]]", false);
}

// ---------------------------------------------------------------------------
// `Show` through the same chains: `showList` DEFAULT delegating to the
// element's own `show`, which is a dictionary chain again.
// ---------------------------------------------------------------------------

#[test]
fn show_reaches_through_every_level() {
    assert_show("[[1, 2], [3, 4]] :: [[Integer]]", "[[1,2],[3,4]]");
    assert_show("[[[1]]] :: [[[Integer]]]", "[[[1]]]");
    assert_show("[(1, 2), (3, 4)] :: [(Integer, Integer)]", "[(1,2),(3,4)]");
    assert_show("[Just 1, Nothing] :: [Maybe Integer]", "[Just 1,Nothing]");
    // `[Char]` is a list whose element renderer is `Show Char`'s quoting form,
    // so a String inside a list is the same chain with a different leaf.
    assert_show("[\"ab\", \"cd\"] :: [String]", "[\"ab\",\"cd\"]");
}

// ---------------------------------------------------------------------------
// The chains BELOW the faulting depth must keep working: a fix that made only
// the deep case pass, by changing the shallow one, would show up here.
// ---------------------------------------------------------------------------

#[test]
fn the_shallow_depth_still_answers() {
    assert_bool("([1, 2] :: [Integer]) == [1, 2]", true);
    assert_bool("([1, 2] :: [Integer]) == [1, 3]", false);
    assert_show("[1, 2] :: [Integer]", "[1,2]");
    assert_show("(1, 2) :: (Integer, Integer)", "(1,2)");
}
