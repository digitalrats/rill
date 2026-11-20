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

use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;
use rill_lang::{ProgramRunner, WorldConfig};

/// The error a rejected program produces (first line), empty when it compiles.
fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string().lines().next().unwrap_or("").to_string(),
    }
}

/// Run `src` and return what it wrote, joined by newlines.
///
/// A COMPILING program that faults at run time is the failure mode this helper
/// exists to catch: the earlier version of this file asserted only
/// `err(..).is_empty()`, so `show [1.0,2.0]` passed every check while every run
/// of it latched `show_list: an element is not rendered text`.
fn run(src: &str, mode: Mode) -> String {
    let mut runner = ProgramRunner::<f32, 256>::from_source(
        src,
        WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
    runner
        .run()
        .unwrap_or_else(|e| panic!("`{src}` must run: {e}"));
    runner.stdout().join("\n")
}

/// Showing a list works — the OD-106 gap is closed, and it RUNS.
#[test]
fn showing_a_list_works() {
    for mode in [Mode::Strict, Mode::Complete] {
        let src = "main = do { write (Just (show [1.0, 2.0])) stdout; return () };";
        assert_eq!(
            run(src, mode),
            "[1.0,2.0]",
            "`show [1.0, 2.0]` (mode {mode:?})"
        );
    }
}

/// The list renderer is the language's, not a kernel's: `showList` folds the
/// ELEMENT-rendered strings and brackets them (§6.1.2). These are the values
/// GHC 9.10.3 prints for the same programs.
#[test]
fn a_list_renders_every_element_by_its_own_dictionary() {
    for (src, want) in [
        (
            "main = do { write (Just (show ([1, 2] :: [Int]))) stdout; return () };",
            "[1,2]",
        ),
        (
            "main = do { write (Just (show ([\"ab\"] :: [[Char]]))) stdout; return () };",
            "[\"ab\"]",
        ),
        (
            "main = do { write (Just (show [True, False])) stdout; return () };",
            "[True,False]",
        ),
        (
            "main = do { write (Just (show ([] :: [Int]))) stdout; return () };",
            "[]",
        ),
    ] {
        for mode in [Mode::Strict, Mode::Complete] {
            assert_eq!(run(src, mode), want, "mode {mode:?}: {src}");
        }
    }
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
    for mode in [Mode::Strict, Mode::Complete] {
        assert_eq!(
            run(
                "main = do { write (Just (show \"ab\")) stdout; return () };",
                mode
            ),
            "\"ab\"",
            "a String must be showable, and RUN (mode {mode:?})"
        );
    }
}
