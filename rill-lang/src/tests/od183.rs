#[path = "../tests/common/mod.rs"]
mod common;

/// OD-183: the class variable of a `* -> *` class is bound by DESTRUCTURING the
/// result with a constructor pattern, and the program must then run.
///
/// `data Box m a = Box (a -> m a)`, `Box (\x -> return x)`, result matched by
/// `Just`/`Nothing`. GHC 9.10.3 infers `probe :: Double` (Core keeps
/// `return $fMonadMaybe`) and prints `3.0`.
///
/// The `case` also makes the program TOTAL, so `Mode::Complete`'s laziness rule
/// (OD-184) is not what decides it: if this fails, it is the dictionary
/// selection.
#[test]
fn od183_destructuring_binds_the_class_variable() {
    let src = "data Box m a = Box (a -> m a);\n\
               probe = case (Box (\\x -> return x)) of { Box k -> case k 3.0 of { Just v -> v; Nothing -> 0.0 } };\n\
               main = write (Just (show probe)) stdout";
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(crate::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("the class variable is fixed by the `case`; GHC prints 3.0");
    prog.run().expect("must run");
    assert_eq!(prog.stdout(), ["3.0"]);
}

/// A pattern that names NO constructor binds nothing, so `m` stays free.
///
/// GHC 9.10.3: `case k 3.0 of { z -> 1.0 }` → `Ambiguous type variable 'm0'
/// arising from a use of 'return'`; `{ _ -> 1.0 }` likewise; and no
/// destructuring at all (`Box (\x -> -> x)`) likewise. This is the CONTROL that
/// keeps the fix from becoming "accept every partial program": a variable or
/// wildcard pattern is not evidence about `m`.
///
/// MEASURED TODAY: rill INFERS this program where GHC refuses it. Any divergence
/// from the standard is a DEFECT (AGENTS.md / the header of `DOCS-GAPS.md`), and
/// a defect is a RED test that names its row — never an `#[ignore]`. This is
/// OD-185: the same root as OD-183, seen from the other side — there `m` was
/// bound and the binding was not recorded; here `m` is NOT bound and nothing
/// reports it, so the program compiles and would take a dictionary choice out of
/// thin air.
#[test]
fn od185_a_variable_pattern_binds_nothing_and_must_be_refused() {
    let src = "data Box m a = Box (a -> m a);\n\
               probe = case (Box (\\x -> return x)) of { Box k -> case k 3.0 of { z -> 1.0 } };";
    let err = crate::types::infer::infer_module(
        &crate::parser::parse(&crate::lexer::tokenize(src).unwrap(), src.as_bytes()).unwrap(),
        crate::mode::Mode::Complete,
    )
    .err()
    .expect("a variable pattern binds no constructor, so `m` stays ambiguous");
    // The VERDICT is what must match GHC (refuse), and the diagnostic must be an
    // ambiguity rather than something unrelated. GHC names `m0`; rill names the
    // argument variable `a` of the same ambiguity — a diagnostic-wording debt,
    // not a different verdict.
    let msg = format!("{err}");
    assert!(
        msg.contains("Ambiguous"),
        "expected an ambiguity, got: {msg}"
    );
}
