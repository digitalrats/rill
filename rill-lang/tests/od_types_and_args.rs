//! Acceptance criteria for gap rows that had none. Each asserts the GHC 9.10.3
//! answer so the test goes green only when the row is closed.

use rill_lang::mode::Mode;

fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

/// OD-14: an ambiguous class context (a variable that appears only in the
/// context) must be rejected. GHC: `The type variable 'i0' is ambiguous`.
#[test]
fn a_context_variable_absent_from_the_type_is_ambiguous() {
    // The rejection must be ABOUT the ambiguous context, not any other error:
    // "the module did not compile" is satisfied by a typo, and was — this
    // assertion passed while `Ix i => Int` compiled, because the filler
    // `main = 0.0` was itself invalid (`main :: IO t`).
    let e = err("module Test where\nf :: Ix i => Int = 1;");
    assert!(
        e.contains("ambigu"),
        "GHC rejects `f :: Ix i => Int` as ambiguous; got: {e:?}"
    );
}

/// OD-19: the `List` NAME must not resolve — the Report spells it `[a]`.
/// GHC: `Not in scope: type constructor or class 'List'`.
#[test]
fn the_list_name_is_not_in_scope() {
    let e = err("module Test where\nf :: List Int -> Int;\nf x = 1;");
    assert!(
        e.contains("List"),
        "GHC has no `List` type constructor; got: {e:?}"
    );
}

/// OD-23: tuple-constructor syntax `(,)` (Haskell 2010 §3.7).
#[test]
fn tuple_constructor_syntax_is_available() {
    let e = err("typeclass F f where { fm: f Int; }\ninstance F ((,) Int) where { };");
    assert!(
        e.is_empty(),
        "GHC accepts `instance F ((,) Int)`; got: {e:?}"
    );
}
