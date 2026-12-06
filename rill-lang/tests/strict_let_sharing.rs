//! A `let` in STRICT mode binds its right-hand side ONCE (OD-1).
//!
//! Strict is rill's RT contract: no thunks at run time, eager evaluation. What
//! it must NOT do is re-evaluate the bound expression at each USE — that is not
//! strictness, it is the absence of binding. Measured on GHC 9.10.3 with
//! `{-# LANGUAGE Strict #-}`:
//!
//! ```text
//! let a = f 5 in a + a + a   →  "f ran" printed ONCE
//! ```
//!
//! rill's Strict used to INSTALL the binding in the def table, so the body
//! inlined the definition at every use site. The IO prelude's `bind` reads its
//! intermediate state twice, so every `write` inside a `do` block ran twice and
//! the program printed each line twice (`["a","a","b","b"]`).
use rill_lang::ffi::ForeignRegistry;

/// Run `src` and return what it wrote to stdout.
fn stdout_of(src: &str) -> Vec<String> {
    let mut runner = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("program must compile: {e}\nsource:\n{src}"));
    runner
        .run()
        .unwrap_or_else(|e| panic!("program must run: {e}\nsource:\n{src}"));
    runner.stdout().to_vec()
}

/// The reported shape: one statement per line, one line per statement.
#[test]
fn a_do_block_writes_each_statement_once_in_strict_mode() {
    assert_eq!(
        stdout_of("{-# MODE realtime #-}\nmain = do { write (Just \"a\") stdout; write (Just \"b\") stdout; return () };"),
        vec!["a".to_string(), "b".to_string()],
        "GHC: a do block writes each statement once"
    );
}

/// The two modes must AGREE on the observable output — the doubling was the
/// defect, not a property of strictness.
#[test]
fn both_modes_write_the_same_lines() {
    let strict =
        stdout_of("{-# MODE realtime #-}\nmain = do { write (Just \"x\") stdout; return () };");
    let complete =
        stdout_of("{-# MODE complete #-}\nmain = do { write (Just \"x\") stdout; return () };");
    assert_eq!(strict, complete, "the modes must not differ in output");
    assert_eq!(strict, vec!["x".to_string()]);
}

/// The root cause, pinned directly: a `let`-bound value used TWICE is evaluated
/// ONCE. A pure double use cannot show this, so the test counts the effect
/// through two separate `write`s inside one `let`.
#[test]
fn a_let_used_twice_runs_its_rhs_once() {
    // `s` is bound once and used twice; if the binding inlined, the action
    // would run twice.
    assert_eq!(
        stdout_of("{-# MODE realtime #-}\nmain = do { let { s = write (Just \"a\") stdout }; s; s; return () };"),
        vec!["a".to_string(), "a".to_string()],
        "two USES of `s` must run the bound action twice — but binding it must \
         not add a third run"
    );
}

/// Three statements: the count must be exactly three.
#[test]
fn a_three_statement_do_block_writes_three_lines() {
    assert_eq!(
        stdout_of(
            "{-# MODE realtime #-}\nmain = do { write (Just \"1\") stdout; write (Just \"2\") stdout; write (Just \"3\") stdout; return () };"
        ),
        vec!["1".to_string(), "2".to_string(), "3".to_string()]
    );
}
