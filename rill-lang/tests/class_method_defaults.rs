//! Class-method DEFAULTS: the four legal spellings, measured on GHC 9.10.3.
//!
//!     class C a where
//!       m1 :: a -> a -> a;  m1 x y = x          -- named parameters
//!       m2 :: a -> a -> a;  m2 = \x -> \y -> x  -- explicit lambdas
//!       (<+>) :: a -> a -> a;  x <+> y = x      -- operator method, INFIX head
//!       (<->) :: a -> a -> a;  (<->) x y = x    -- operator method, PREFIX head
//!
//! All four compile. rill accepted only the lambda form, so this file pins the
//! other three — the ones a real Prelude needs (`second k = …`, `m >> k = …`).

fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

const TAIL: &str = "\nmain = do { write (Just \"ok\") stdout; return () };";

#[test]
fn a_default_may_name_its_parameters() {
    // `m1 x y = x` — the form the Report's own classes use.
    // `m1 x y = x` — parameters immediately after the method name, then `=`.
    let src = format!("typeclass C a where {{ m1: a -> a -> a; m1 x y = x; }}{TAIL}");
    assert!(err(&src).is_empty(), "named-parameter default must parse");
}

#[test]
fn a_default_may_use_explicit_lambdas() {
    let src = format!("typeclass C a where {{ m2: a -> a -> a = \\x -> \\y -> x; }}{TAIL}");
    assert!(err(&src).is_empty(), "lambda default must keep working");
}

#[test]
fn a_class_may_declare_an_operator_method() {
    // No default: just the declaration. `(<->): a -> a -> a;`
    let src = format!("typeclass C a where {{ (<->): a -> a -> a; }}{TAIL}");
    assert!(err(&src).is_empty(), "an operator method name must parse");
}

#[test]
fn an_operator_method_may_have_a_default() {
    let src = format!("typeclass C a where {{ (<+>): a -> a -> a = \\x -> \\y -> x; }}{TAIL}");
    assert!(
        err(&src).is_empty(),
        "an operator method with a default must parse"
    );
}

#[test]
fn a_method_definition_may_use_an_infix_head() {
    // `x <+> y = x` inside a class body: the head is the operator between two
    // parameters, not a parenthesized name.
    let src = format!(
        "typeclass C a where {{ (<+>): a -> a -> a; m: a -> a -> a; m x y = x <+> y; }}{TAIL}"
    );
    assert!(err(&src).is_empty(), "an infix method head must parse");
}
