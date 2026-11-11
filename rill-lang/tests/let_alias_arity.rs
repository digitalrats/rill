//! OD-113: a `let`-bound ALIAS of a parameter must keep the aliased value's
//! SHAPE, so applying it is legal.
//!
//! `let f = g in f x` binds `f` to a bare name; the λ-count of that body is 0,
//! so the placeholder made `f` a VALUE and the call site answered "`f` expects 0
//! argument(s), got 1". GHC 9.10.3 accepts it — a binding's type is the type of
//! its body, and an alias body is the aliased name's type. A TOP-LEVEL function
//! aliased this way was rescued by that function's already-visible scheme; a
//! PARAMETER's type is still a variable, so nothing repaired the 0.
//!
//! This is what broke every multi-statement `do` block: `(>>)`'s default goes
//! through `(*>)`, whose `IO` instance body binds `let p = case mf of { IO runf
//! -> runf w }`, and `p` aliases a pattern-bound parameter.

#[test]
fn a_let_bound_alias_of_a_parameter_is_applied() {
    assert_eq!(
        compile_ok("module Test where\nh g x = let f = g in f x;\nmain = 0.0;"),
        true,
        "`let f = g in f x` must type: the alias keeps `g`'s (function) shape"
    );
}

#[test]
fn a_let_bound_alias_of_a_lambda_is_applied() {
    assert_eq!(
        compile_ok("module Test where\nh x = let f = \\a -> a in f x;\nmain = 0.0;"),
        true
    );
}

#[test]
fn a_let_bound_alias_of_a_top_level_function_is_applied() {
    assert_eq!(
        compile_ok("module Test where\nk a = a;\nh g x = let f = k in f x;\nmain = 0.0;"),
        true
    );
}

#[test]
fn a_concrete_non_function_still_rejects_an_argument() {
    // The unresolved-call arm must NOT swallow this: a CONCRETE type really does
    // fix the arity, so applying it stays the arity error it was.
    let src = "module Test where\nx :: Double;\nx = 1.0;\ny = x 1.0;\nmain = 0.0;";
    let err = rill_lang::compile(src, rill_lang::mode::Mode::Complete)
        .expect_err("`x :: Double` applied to an argument must be rejected");
    let msg = err.to_string();
    assert!(
        msg.contains("expects"),
        "the diagnostic must stay an arity error, got: {msg}"
    );
}

fn compile_ok(src: &str) -> bool {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => true,
        Err(e) => panic!("program must compile:\n{src}\ngot: {e}"),
    }
}
