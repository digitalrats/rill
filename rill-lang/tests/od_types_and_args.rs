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
    // `Ix` lives in `Data.Ix` (chapter 14) and the Prelude does not re-export
    // it, so the module names it only after importing that module — otherwise
    // the rejection would be about an unknown class, not about ambiguity.
    let e = err("module Test where\nimport Data.Ix\nf :: Ix i => Int = 1;");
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
///
/// The SYNTAX is available — `(,)` parses as the tuple constructor and can be
/// named — but `instance F ((,) Int)` is ILLEGAL under §4.3.2: a head argument
/// must be a type VARIABLE, and `Int` is not. Measured on GHC 9.10.3 with
/// `-XHaskell2010` as the only flag: `Illegal instance declaration for
/// 'F ((,) Int)' … All instance types must be of the form (T a1 ... an) where
/// a1 ... an are distinct type variables`. This test used to assert GHC ACCEPTED
/// it, which was measured without `-XHaskell2010`.
#[test]
fn tuple_constructor_syntax_is_available() {
    // The syntax itself: `(,) a` is the pair constructor applied to ONE
    // argument, so the head still has kind `* -> *` — exactly `F`'s kind.
    // Measured on GHC 9.10.3 with -XHaskell2010: `instance F ((,) a)` compiles
    // while `instance F ((,) a b)` is a KIND error (`()`-saturated is `*`).
    let e = err("class F f where { fm :: f Int; }\ninstance F ((,) a) where { };");
    assert!(
        e.is_empty(),
        "`instance F ((,) a)` must be legal: the head has kind `* -> *`; got: {e:?}"
    );
    // The CONCRETE-argument form is not.
    let e = err("class F f where { fm :: f Int; }\ninstance F ((,) Int) where { };");
    assert!(
        e.contains("not a type variable"),
        "`instance F ((,) Int)` is illegal under §4.3.2; got: {e:?}"
    );
}
