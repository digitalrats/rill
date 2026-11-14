//! OD-106: the Prelude has no `Show` instance for `List a`.
//!
//! GHC 9.10.3 prints `[1.0,2.0]` for `print ([1.0, 2.0] :: [Double])`, because
//! the Report (§11) gives `instance Show a => Show [a]`. rill declares `Show`
//! for `Int`, `Integer`, `Double`, `Bool` and `String` only, so a list cannot be
//! shown at all.
//!
//! These pins record the CURRENT behaviour so the gap is visible and cannot
//! silently widen: the day the instance lands, the failing pin starts passing
//! and points here.

use rill_lang::mode::Mode;

/// The error a rejected program produces (first line).
fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string().lines().next().unwrap_or("").to_string(),
    }
}

/// The DEFECT: showing a list is rejected.
#[test]
fn showing_a_list_is_rejected_today() {
    let e = err("main = do { write (Just (show [1.0, 2.0])) stdout; return () };");
    assert!(
        e.contains("Show") && e.contains(rill_lang::types::ty::LIST_TY),
        "expected the missing `Show (List a)` instance, got: {e:?}"
    );
}

/// The control that already works: a scalar is showable.
#[test]
fn showing_a_scalar_works() {
    assert!(
        err("main = do { write (Just (show (1.0 :: Double))) stdout; return () };").is_empty(),
        "a Double must be showable"
    );
}

/// The other control: `String` is shown by its own primitive, not by `Show [a]`,
/// so it passing does NOT mean list-showing works.
#[test]
fn showing_a_string_works_through_its_own_instance() {
    assert!(
        err("main = do { write (Just (show \"ab\")) stdout; return () };").is_empty(),
        "a String must be showable"
    );
}
