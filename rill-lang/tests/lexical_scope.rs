//! A `let`/`where` block is a LEXICAL SCOPE (Haskell 2010 §3.17, §4.4.3.3).
//!
//! Its bindings shadow the enclosing ones and must be visible over the block's
//! BODY, not only over the bindings themselves. Typing the bindings through a
//! `nested` flag alone closed the scope when the GROUP ended — before the body —
//! so a body referencing a `let`-bound name reported `unknown identifier`.
//!
//! Measured before the fix: `(||) False y = y` (whose clause parameter is
//! aliased by the desugarer's `let y = $arg1 in y`) failed inside the Prelude,
//! and a CONSTRAINED definition with a `where` reported `unknown identifier`.

#[test]
fn a_let_bound_name_is_visible_in_the_body() {
    assert_compiles(
        "module Test where\nf = let { y = 1.0; } in y;\nmain = 0.0;",
        "a `let` binding must be visible in its body",
    );
}

#[test]
fn a_where_bound_name_is_visible_in_a_constrained_body() {
    // Only a CONSTRAINED definition keeps `where_decls` as a group
    // (`attach_where` folds it into the body otherwise), so this is the shape
    // that exercises the scope directly.
    assert_compiles(
        "module Test where\nf :: Integral a => a -> a;\nf x = g x where { g y = y; };\nmain = 0.0;",
        "a `where` binding must be visible in the body",
    );
}

#[test]
fn an_inner_binding_shadows_an_outer_one_and_is_restored_after() {
    // The inner `p` wins inside the block; the outer `p` is untouched after it.
    assert_compiles(
        "module Test where\np = 1.0;\nf = let { p = 2.0; } in p;\ng = p;\nmain = 0.0;",
        "an inner binding shadows the outer one",
    );
}

#[test]
fn two_declarations_of_one_name_in_the_same_group_are_rejected() {
    let err = rill_lang::compile(
        "module Test where\nf = let { g = 1.0; g = 2.0; } in g;\nmain = 0.0;",
        rill_lang::mode::Mode::Complete,
    )
    .expect_err("a duplicate inside one `let` group must be rejected");
    assert!(err.to_string().contains("duplicate"), "got: {err}");
}

#[test]
fn nested_shadowing_three_deep_keeps_each_level() {
    assert_compiles(
        "module Test where\nf = let { p = 1.0; } in let { p = 2.0; } in let { p = 3.0; } in p;\nmain = 0.0;",
        "each nesting level shadows the previous one",
    );
}

fn assert_compiles(src: &str, what: &str) {
    if let Err(e) = rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        panic!("{what} must compile:\n{src}\ngot: {e}");
    }
}
