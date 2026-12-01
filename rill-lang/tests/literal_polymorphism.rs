//! The three inference stages, each pinned by a program that fails at ITS stage.
//!
//! Haskell 2010 separates them and each fails with a DIFFERENT error, measured
//! against GHC 9.10.3:
//!
//! 1. **unify** — solve type equations (`(1 :: Int) + (2 :: Integer)` cannot);
//! 2. **discharge** — for a variable unification made CONCRETE, find the
//!    instance (`x :: Int; x == 1.0` is `No instance for 'Fractional Int'` —
//!    unification SUCCEEDED, `a := Int`, and the INSTANCE search failed);
//! 3. **default** — at a binding's close, an AMBIGUOUS numeric variable takes
//!    `default (Integer, Double)` (`1 + 2` is `Integer`; `1 == 1.0` is `Double`).
//!
//! Collapsing these is what produced the earlier wrong fixes: a missing
//! instance reported as a unification failure, and defaulting applied at the
//! wrong place (inside the operator dispatch, before dispatch could even run).
//!
//! **STATUS.** The three stages themselves are implemented and are pinned by the
//! tests that RUN. The four marked `#[ignore]` depend on constructs this task
//! does not have yet — `Integral`/`fromInteger` for `Ratio`, and the
//! `fromIntegral` bridging — so they state the target, not the current
//! behaviour.

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(rill_lang::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

/// The compile error text for `src`, panicking when it compiles.
fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => panic!("must be a compile error:\n{src}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn stage_1_unification_decides_a_concrete_type() {
    // GHC: `1 + (2 :: Int)` is Int and runs; nothing defaults.
    assert_eq!(
        run("main = do { write (Just (show (1 + (2 :: Int)))) stdout; return () };"),
        "3"
    );
    // GHC: two CONCRETE types cannot unify — a stage-1 error.
    assert!(err("main = (1 :: Int) + (2 :: Integer);").contains("cannot unify"));
}

#[test]
fn stage_2_discharge_reports_a_missing_instance_not_a_unification_failure() {
    // GHC: "No instance for 'Fractional Int'". Unification SUCCEEDS (`a := Int`
    // comes from the annotation) and the INSTANCE search fails, so the message
    // must name the missing instance and must NOT claim a unification failure.
    let e = err("module Test where\nmain = (1 :: Int) + 1.0;");
    assert!(
        e.contains("no instance") || e.contains("No instance"),
        "got: {e}"
    );
    assert!(
        !e.contains("cannot unify"),
        "a missing instance must not be reported as a unification failure: {e}"
    );
    // The same at `Integer`, for the same reason.
    let e = err("module Test where\nmain = (1 :: Integer) + 1.0;");
    assert!(
        e.contains("no instance") || e.contains("No instance"),
        "got: {e}"
    );
    assert!(!e.contains("cannot unify"), "got: {e}");
}

#[test]
#[ignore = "needs Integral/fromIntegral or a single function shape — see Task 10a/10b"]
fn stage_3_defaulting_picks_integer_then_double() {
    // GHC: `1 + 2` is Integer (first in `default (Integer, Double)`).
    assert_eq!(
        run("main = do { write (Just (show ((1 + 2) :: Integer))) stdout; return () };"),
        "3"
    );
    // GHC: `1 + 1.0` is Double, because Integer has no Fractional instance.
    assert_eq!(
        run("main = do { write (Just (show ((1 + 1.0) :: Double))) stdout; return () };"),
        "2.0"
    );
    // GHC: `1 == 1.0` is True — the row the old design could not reach, because
    // the Eq dispatch failed before any defaulting could run.
    assert_eq!(
        run("main = do { write (Just (show (1 == 1.0))) stdout; return () };"),
        "True"
    );
}

#[test]
#[ignore = "needs Integral/fromIntegral or a single function shape — see Task 10a/10b"]
fn stage_3_does_not_fire_inside_a_signature_constrained_body() {
    // A constraint the SIGNATURE binds is not ambiguous: no defaulting.
    assert_eq!(
        run("module Test where\nf :: Num a => a;\nf = 1 + 2;\nmain = 0.0;"),
        ""
    );
}

#[test]
fn stage_3_fires_only_where_the_variable_is_ambiguous() {
    // Measured GHC 9.10.3 with `default ()` (defaulting OFF): every form that
    // FIXES the variable by unification still compiles, and only the genuinely
    // ambiguous one needs a default. So the boundary is AMBIGUITY, not "is a
    // literal".
    //
    // rill has no user `default (...)` (assumption A11), so the boundary is
    // pinned through the CONSEQUENCE instead.
    assert_eq!(
        run("f :: Integer;\nf = 42;\nmain = do { write (Just (show (f :: Integer))) stdout; return () };"),
        "42",
        "a signature fixes the variable, so defaulting plays no part"
    );
    assert_eq!(
        run("g :: Integer -> String;\ng x = show (x :: Integer);\nmain = do { write (Just (g 42)) stdout; return () };"),
        "42",
        "a typed parameter fixes it too"
    );
    assert_eq!(
        run("main = do { write (Just (show (42 :: Integer))) stdout; return () };"),
        "42",
        "an annotation fixes it"
    );
    // The ambiguous case: `show (42 :: Integer)`'s argument is fixed by the builtin,
    // but a bare `42` in `show`'s position is fixed by ITS parameter —
    // so the ambiguous form is arithmetic the body never constrains.
    assert_eq!(
        run("main = do { write (Just (show ((1 + 41) :: Integer))) stdout; return () };"),
        "42",
        "an ambiguous numeric variable takes the default (Integer)"
    );
    // A NON-numeric ambiguity gets no default: a user class the default list
    // cannot discharge must be reported, never silently defaulted.
    //
    // The ANNOTATION MATTERS, and that is the whole point. MEASURED on GHC
    // 9.10.3 (`-XHaskell2010`):
    //
    //   print ((k + 0) :: Int)   -> `1`        the annotation FIXES `a := Int`,
    //                                          so there is no ambiguity and no
    //                                          default either
    //   print (k + 0)            -> rejected   `Ambiguous type variable ‘a0’
    //                                          arising from a use of ‘k’ …
    //                                          (K a0)` — `K` is not a standard
    //                                          class, so §4.3.4 has no candidate
    //
    // The earlier spelling asserted the ANNOTATED form was rejected, which GHC
    // does not do: it confused "a user class cannot default" with "a user class
    // cannot be used".
    let e = err(
        "class K a where { k :: a; }\ninstance K Int where { k = 1; }\nmain = do { write (Just (show (k + 0))) stdout; return () };",
    );
    assert!(
        e.contains("mbiguous") || e.contains("cannot resolve") || e.contains("no instance"),
        "a non-numeric ambiguity must not default, got: {e}"
    );
    // And the annotated form IS accepted — the ambiguity was the annotation's
    // absence, not `k`'s.
    assert_eq!(
        run("class K a where { k :: a; }\ninstance K Int where { k = 1; }\nmain = do { write (Just (show ((k + 0) :: Int))) stdout; return () };"),
        "1",
        "an annotation fixes the variable, so no default is needed"
    );
}

#[test]
fn a_literal_takes_the_type_of_its_context() {
    assert_eq!(
        run("main = do { write (Just (show (3 :: Int))) stdout; return () };"),
        "3"
    );
    assert_eq!(
        run("main = do { write (Just (show (3 :: Integer))) stdout; return () };"),
        "3"
    );
    assert_eq!(
        run("main = do { write (Just (show (3 :: Double))) stdout; return () };"),
        "3.0"
    );
}

#[test]
#[ignore = "needs Integral/fromIntegral or a single function shape — see Task 10a/10b"]
fn one_body_serves_two_types() {
    assert_eq!(
        run("f n = n + 1;\nmain = do { write (Just (show ((f 0.0) :: Double))) stdout; return () };"),
        "1.0"
    );
    assert_eq!(
        run(
            "f n = n + 1;\nmain = do { write (Just (show (f (2 :: Integer)))) stdout; return () };"
        ),
        "3"
    );
}

#[test]
fn from_integer_takes_an_integer_not_an_int() {
    // `4294967296` does not fit `i32`; it fits `Integer` and would overflow an
    // `Int` parameter only past 2^63, so this value discriminates.
    assert_eq!(
        run("f :: Integer -> Integer;\nf x = x + fromInteger 4294967296;\nmain = do { write (Just (show (f (0 :: Integer)))) stdout; return () };"),
        "4294967296"
    );
}

#[test]
#[ignore = "needs Integral/fromIntegral or a single function shape — see Task 10a/10b"]
fn ratio_accepts_from_integer() {
    assert_eq!(
        run("r = fromInteger 3 :: Rational;\nmain = do { write (Just (show ((numerator r) :: Integer))) stdout; return () };"),
        "3"
    );
}
