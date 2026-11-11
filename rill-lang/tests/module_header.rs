//! The MODULE HEADER and the `Main` contract (Haskell 2010 §5.1).
//!
//! `main :: IO t` is a property of the MODULE named `Main`, not of the
//! identifier `main`. GHC 9.10.3 measures both directions:
//!
//!     module Test where main = 0.0   →  main :: Double (accepted)
//!     module Main where main = 0.0   →  No instance for 'Fractional (IO t0)'
//!     a file with NO header          →  compiled as `Main` (contract applies)
//!
//! so the header decides, and its absence means `Main`.

#[test]
fn a_headerless_module_is_main_and_gets_the_io_contract() {
    // A headerless file IS `Main`, so a numeric `main` is `Fractional (IO t)`.
    let err = compile_err("main = 0.0;");
    assert!(
        err.contains("no instance"),
        "the entry contract must reject a non-IO `main`, got: {err}"
    );
}

#[test]
fn a_renamed_module_frees_main_from_the_contract() {
    // `Test` is not `Main`, so `main` is an ordinary value: `main :: Double`.
    assert_compiles("module Test where\nmain = 0.0;");
    assert_compiles("module Test where\nmain = 1;");
}

#[test]
fn module_main_keeps_the_contract() {
    let err = compile_err("module Main where\nmain = 0.0;");
    assert!(err.contains("no instance"), "got: {err}");
}

#[test]
fn an_export_list_is_accepted() {
    // `module M (x) where …` — the list is parsed and not enforced yet.
    assert_compiles("module Test (main) where\nmain = 0.0;");
}

#[test]
fn a_dotted_module_name_parses() {
    assert_compiles("module Data.Internal.Test where\nmain = 0.0;");
}

fn assert_compiles(src: &str) {
    if let Err(e) = rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        panic!("program must compile:\n{src}\ngot: {e}");
    }
}

fn compile_err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => panic!("program must be rejected:\n{src}"),
        Err(e) => e.to_string(),
    }
}
