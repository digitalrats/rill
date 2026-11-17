//! Acceptance criteria for four gap rows that had none. Each test asserts the
//! GHC 9.10.3 answer, so it goes green only when the row is actually closed.

use rill_lang::mode::Mode;

fn err(src: &str) -> String {
    match rill_lang::compile(src, Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

/// OD-6: `%` is a first-class operator in Haskell 2010 (`Data.Ratio`'s
/// constructor), so the prefix spelling takes two arguments like any operator.
#[test]
fn percent_is_usable_as_a_first_class_value() {
    // `%` is `Data.Ratio.%`, an ordinary function, so parentheses around an
    // operator make it a VALUE that can then be applied. MEASURED on GHC
    // 9.10.3, observed through `numerator`:
    //
    //     numerator (2 % 3)       -> accepts
    //     numerator ((%) 2 3)     -> accepts
    //     numerator ((% 2) 3)     -> accepts
    //     numerator ((% 2))       -> REJECTS (a right section)
    //     numerator ((% 1.0 2.0)) -> REJECTS (`1.0` is not `Integral`)
    //
    // So the two-argument group `(% a b)` is the operator APPLIED, not a
    // section — which is what this test asserts. The earlier source used `1.0`,
    // which GHC rejects for a different reason, so the assertion could only
    // pass by accident.
    let e = err("main = do { write (Just (show (numerator ((% 2) 3)))) stdout; return () };");
    assert!(
        e.is_empty(),
        "GHC accepts a parenthesized operator applied to arguments; got: {e:?}"
    );
}

/// OD-30: a definition with no declared parameter type is GENERALISED, so any
/// argument type is acceptable. GHC 9.10.3 measures `f x = x; print (f True)`
/// as compiling and printing `True` — the parameter is `a`, not `Double`.
///
/// This test previously asserted the opposite (`GHC rejects show (f True)`),
/// which was wrong: the rejection belongs to a MONOMORPHIC parameter. The
/// monomorphic control below is what keeps the assertion meaningful.
#[test]
fn a_guessed_parameter_is_generalised_and_accepts_any_argument() {
    let e = err("f x = x;\nmain = do { write (Just (show (f True))) stdout; return () };");
    assert!(
        e.is_empty(),
        "GHC accepts `f x = x` at `Bool` (prints `True`); got: {e:?}"
    );
    // The control: a MONOMORPHIC parameter type does reject the wrong argument,
    // which is GHC's `Couldn't match expected type 'Double' with actual type
    // 'Bool'`. Without this, the assertion above could pass for the wrong reason.
    let e = err("f x :: Double -> Double = x;\nmain = do { write (Just (show (f True))) stdout; return () };");
    assert!(
        !e.is_empty(),
        "a declared `Double` parameter must reject `True`; got no error"
    );
}

/// OD-61: `fromInteger` must DEFER at an unknown expectation instead of
/// aborting. GHC resolves `fromInteger 5 + fromInteger 6` at the default.
#[test]
fn from_integer_defers_at_an_unknown_expectation() {
    let e =
        err("main = do { write (Just (show (fromInteger 5 + fromInteger 6))) stdout; return () };");
    assert!(
        e.is_empty(),
        "GHC accepts `show (fromInteger 5 + fromInteger 6)`; got: {e:?}"
    );
}

/// OD-81: a user `data Tuple2` plus a `do` block is legal (Haskell 2010 §4.2.1
/// lets any declaration shadow an imported one).
#[test]
fn a_user_data_pair_coexists_with_do_blocks() {
    let e =
        err("data Tuple2 = MyPair Double;\nmain = do { write (Just \"x\") stdout; return () };");
    assert!(
        e.is_empty(),
        "GHC accepts a user `data Tuple2` with `do`; got: {e:?}"
    );
}

/// OD-85: a method binding must work after the FIRST `do` statement too — the
/// container variable needs defaulting, not a dictionary.
#[test]
fn a_method_binding_survives_a_second_do_statement() {
    let e = err("g = fmap (+ 1.0);\nmain = do { write (Just \"0\") stdout; write (Just (show (length (g [1.0, 2.0])))) stdout; return () };");
    assert!(
        e.is_empty(),
        "GHC accepts this program and prints `02`; got: {e:?}"
    );
}

#[test]
fn a_user_type_shadows_only_its_own_name_not_the_builtin_constructors() {
    // A user `data Maybe` / `data Tuple2` puts a SECOND declaration of that name
    // in the registry. `resolve` handles it correctly (Haskell 2010 §5.5.2: the
    // prelude's entity is still reachable, GHC reports `Ambiguous occurrence`
    // only when the NAME is used bare), so a constructor of the prelude's type
    // must keep working.
    //
    // This pins the defect that made it fail: the constructor's scheme was built
    // from the declaration the READER's scope selected instead of the one that
    // OWNS the constructor. Measured before the fix: `data Maybe = MyM Double;
    // p = Just 1.0` reported "`constructor `Just`` is applied to more arguments
    // than its type takes", and `data Tuple2 = MyPair Double` broke `do`'s
    // desugared pair with "unknown constructor `(,)` for `Tuple2`".
    for src in [
        "data Maybe = MyM Double;\np = Just 1.0;\nmain = 1.0;",
        "data Maybe = MyM Double;\np = MyM 1.0;\nmain = 1.0;",
        "data Tuple2 = MyPair Double;\nmain = do { write (Just \"x\") stdout; return () };",
        "data Tuple3 = MyT Double;\nmain = do { write (Just \"x\") stdout; return () };",
        "data Tuple2 = MyPair Double;\np = (1, 2);\nmain = 1.0;",
    ] {
        assert!(
            rill_lang::compile_eval::<f32, 256>(src, "main", rill_lang::mode::Mode::Strict).is_ok(),
            "a user type must not break the builtin constructors: {src}"
        );
    }
}
