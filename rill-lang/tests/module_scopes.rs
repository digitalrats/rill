//! A MODULE is the unit of declaration and of shadowing, and the PRELUDE is one.
//!
//! GHC 9.10.3 measures this directly: a user `map` gives `Ambiguous occurrence
//! 'map'`, listing `Prelude.map` and `Use5.map` as EQUALS; the same holds for a
//! user type colliding with an imported one. The declaration is accepted — only
//! the USE is ambiguous.
//!
//! Because the Prelude's bodies are ordinary code, their LOCAL bindings must die
//! with them: a Prelude method body that binds `let p = …` must not make a later
//! top-level `p` a duplicate.

#[test]
fn a_user_name_that_a_prelude_body_binds_locally_is_not_a_duplicate() {
    // `Monad IO`'s `(>>=)` body binds `let p = …`. Before scopes were honoured
    // per group, this made a user `p` a `duplicate definition`.
    assert_compiles(
        "module Test where\np = 1.0;\nmain = 0.0;",
        "a top-level `p` beside the Prelude",
    );
    assert_compiles(
        "module Test where\nq = 1.0;\nmain = 0.0;",
        "a top-level `q` beside the Prelude",
    );
}

#[test]
fn a_duplicate_in_one_module_is_still_rejected() {
    let err = rill_lang::compile(
        "module Test where\nf = 1.0;\nf = 2.0;\nmain = 0.0;",
        rill_lang::mode::Mode::Complete,
    )
    .expect_err("two declarations of one value in a module must be rejected");
    // GHC 9.10.3 says exactly this — `error: [GHC-29916] Multiple declarations of
    // 'f'` — and rill answers with the same words now that a value binding
    // occupies the VALUE space and `bind` catches the second one. The assertion
    // used to look for "duplicate", which was the registry's old wording; the
    // standard's phrasing is the one worth pinning.
    assert!(
        err.to_string().contains("Multiple declarations"),
        "got: {err}"
    );
}

#[test]
fn a_prelude_newtype_is_usable_by_its_own_name() {
    // `IO`/`ST`/`STM` are newtypes declared in the prelude MODULE, so their
    // names resolve exactly like a user module's would.
    assert_compiles(
        "module Test where\nf :: IO Double;\nf = return 1.0;\nmain = 0.0;",
        "`IO Double` in a signature",
    );
    assert_compiles(
        "module Test where\nf :: ST s Double;\nf = return 1.0;\nmain = 0.0;",
        "`ST s Double` in a signature",
    );
}

fn assert_compiles(src: &str, what: &str) {
    if let Err(e) = rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        panic!("{what} must compile:\n{src}\ngot: {e}");
    }
}
