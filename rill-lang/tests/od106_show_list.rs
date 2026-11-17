//! OD-106 — CLOSED: the Prelude declares `instance Show a => Show [a]`.
//!
//! GHC 9.10.3 prints `[1.0,2.0]` for `print ([1.0, 2.0] :: [Double])` because
//! the Report (§11) gives `instance Show a => Show [a]`. rill used to declare
//! `Show` only for the scalars, so a list could not be shown at all.
//!
//! The instance landed with the `String = [Char]` work: `String` is `[Char]`,
//! which forced the LIST instance to exist (§4.3.2 forbids `Show String` — a
//! synonym head — and `Show [Char]` — a concrete argument — so the standard's
//! `Show Char` + `Show a => Show [a]` pair is what the Prelude now has).
//!
//! This file therefore pins the WORKING behaviour, and the old "rejected today"
//! pin is gone with the defect.

use rill_lang::mode::Mode;

/// The error a rejected program produces (first line), empty when it compiles.
fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string().lines().next().unwrap_or("").to_string(),
    }
}

/// Showing a list works — the OD-106 gap is closed.
#[test]
fn showing_a_list_works() {
    assert!(
        err("main = do { write (Just (show [1.0, 2.0])) stdout; return () };").is_empty(),
        "`show [1.0, 2.0]` must compile: `instance Show a => Show [a]`"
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

/// `String` is `[Char]`, so its rendering goes through `Show Char` + `Show [a]`
/// and comes out QUOTED (`"ab"`, §6.1.2) — the same path, a different element.
#[test]
fn showing_a_string_works_through_its_own_instance() {
    assert!(
        err("main = do { write (Just (show \"ab\")) stdout; return () };").is_empty(),
        "a String must be showable"
    );
}
