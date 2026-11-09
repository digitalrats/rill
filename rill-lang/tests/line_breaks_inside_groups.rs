//! A line break inside a bracket group is WHITESPACE, not a statement boundary.
//!
//! Haskell 2010 §3 makes the offside rule govern LAYOUT STRUCTURES (`do`,
//! `where`, `let`, `of`). Inside `( … )`, `[ … ]` or `{ … }` a break carries no
//! meaning, so this is ONE application of three arguments:
//!
//! ```text
//! atomically (orElse
//!        (return 3.0)
//!        (return 7.0))
//! ```
//!
//! Measured on GHC 9.10.3: compiles and runs.
//!
//! rill rejected EVERY multi-line application — even at top level — with
//! `expected RParen, found LParen`, because the argument loop tested the RAW
//! token and stopped at the `Newline`. That is a divergence from the Report, so a
//! test that happened to work only because it was written on one line was
//! hiding a defect rather than pinning behaviour.

pub mod common;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::program_runner::ProgramRunner;

fn parses(src: &str) -> bool {
    match rill_lang::lexer::tokenize(src) {
        Ok(toks) => rill_lang::parser::parse(&toks, src.as_bytes()).is_ok(),
        Err(_) => false,
    }
}

fn runs(src: &str) -> Vec<String> {
    let mut runner: ProgramRunner<f32, 256> = ProgramRunner::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    runner.run().expect("run");
    runner.stdout().to_vec()
}

/// A top-level application may be spread over lines.
#[test]
fn an_application_may_span_lines() {
    assert!(
        parses("main = atomically (orElse\n  (return 3.0)\n  (return 7.0));"),
        "a break inside the parentheses is whitespace"
    );
}

/// The same inside a BRACED `do`.
#[test]
fn a_braced_do_statement_may_span_lines() {
    assert!(parses(
        "main = do { v <- atomically (orElse\n  (return 3.0)\n  (return 7.0)); return () };"
    ));
}

/// The same inside a LAYOUT `do`.
#[test]
fn a_layout_do_statement_may_span_lines() {
    assert!(
        parses("main = do\n  v <- atomically (orElse\n    (return 3.0)\n    (return 7.0))\n  return ()"),
        "an indented continuation inside the group is still whitespace"
    );
}

/// And it EVALUATES to the same answer as the one-line spelling.
#[test]
fn the_multi_line_form_evaluates_correctly() {
    assert_eq!(
        runs(
            "main = do { v <- atomically (orElse\n  (return 3.0)\n  (return 7.0)); write (Just (show (v :: Double))) stdout; return () };"
        ),
        vec!["3.0".to_string()],
        "line breaks must not change which branch wins"
    );
}

/// A break at STATEMENT level still separates statements.
///
/// This is the guard the fix must not break: outside any bracket group, a
/// newline ends the expression, so two `do` statements cannot merge into one
/// application.
#[test]
fn a_break_outside_a_group_still_separates_statements() {
    // Two statements that WOULD not type if merged into one application: the
    // second `write` would become an argument of the first.
    assert_eq!(
        runs("main = do\n  write (Just \"a\") stdout\n  write (Just \"b\") stdout\n  return ()"),
        vec!["a".to_string(), "b".to_string()],
        "two statements must stay two; merging them would drop or misapply one"
    );
}

/// Two top-level declarations stay separate.
#[test]
fn a_break_still_separates_declarations() {
    assert_eq!(
        runs("f = 1.0\n\ng = 2.0\n\nmain = do { write (Just \"ok\") stdout; return () };"),
        vec!["ok".to_string()]
    );
}
