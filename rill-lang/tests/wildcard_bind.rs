//! `_ <- e` binds NOTHING and is legal.
//!
//! Haskell 2010 §3.17 makes `_` a pattern, and a `do` statement's left side is
//! a pattern, so `_ <- e` is a bind whose result is discarded. Measured on GHC
//! 9.10.3: `do { _ <- return 5; print "ok" }` runs and prints `ok`.
//!
//! rill PARSE-REJECTED it (`unexpected token Wire`) because the `do`-statement
//! parser looked for a bind target only under `Tok::Ident`, and `_` lexes as
//! `Tok::Wire`. The wildcard was already supported as a PATTERN (`\_ -> e`,
//! `f _ = e`) and as "binds nothing" downstream (`Param { name: "_" }`), so this
//! was a hole in one of the two places a pattern can appear, not a design
//! choice.
//!
//! `_` remains unusable as a VALUE: a reserved identifier never names anything.

pub mod common;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::program_runner::ProgramRunner;

fn run(src: &str) -> Result<Vec<String>, String> {
    let mut runner: ProgramRunner<f32, 256> = ProgramRunner::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .map_err(|e| format!("{e:?}"))?;
    runner.run().map_err(|e| format!("{e:?}"))?;
    Ok(runner.stdout().to_vec())
}

#[test]
fn a_braced_underscore_bind_is_legal() {
    assert_eq!(
        run(r#"main = do { _ <- write (Just "a") stdout; write (Just "b") stdout; return () };"#),
        Ok(vec!["a".into(), "b".into()]),
        "`_ <- e` must parse and run; the discarded result must not stop the block"
    );
}

#[test]
fn a_layout_underscore_bind_is_legal() {
    assert_eq!(
        run(
            "main = do\n    _ <- write (Just \"a\") stdout\n    write (Just \"b\") stdout\n    return ()"
        ),
        Ok(vec!["a".into(), "b".into()]),
        "the layout (no braces) form must accept `_ <-` too"
    );
}

#[test]
fn a_leading_underscore_name_is_still_a_bind() {
    // A name that merely STARTS with `_` is an ordinary identifier, not the
    // wildcard: it binds a usable value.
    assert_eq!(
        run(
            r#"main = do { _x <- fromList (cons "hello" (list)); foo <- toList _x; write (Just "ok") stdout; return () };"#
        ),
        Ok(vec!["ok".into()]),
        "`_x` is an identifier, so the block that binds it runs"
    );
}

#[test]
fn the_wildcard_is_not_a_value() {
    // `_` binds nothing, so using it as a value must be rejected — otherwise
    // the "binds nothing" rule would quietly become "binds something unnamed".
    assert!(
        run(
            r#"main = do { _ <- return (); write (Just (show (_ :: Double))) stdout; return () };"#
        )
        .is_err(),
        "`_` is a reserved identifier and must not be readable as a value"
    );
}
