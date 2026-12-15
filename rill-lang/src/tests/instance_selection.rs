//! Instance selection: which registered instance a method call resolves to.
//!
//! Every row is a MEASURED verdict pair (`Strict`, `Complete`). Selection must
//! not depend on the evaluation mode — `Mode` is eager vs lazy (`Strict` vs
//! `Complete`), never "strict vs loose typing" — so a row whose two verdicts
//! disagree is a defect this file records, and the tasks that follow must make
//! the disagreeing rows agree without moving any other row.

use crate::{compile_eval, mode::Mode};

/// `true` when the program typechecks in `mode`.
fn accepts(decls: &str, entry: &str, mode: Mode) -> bool {
    compile_eval::<f32, 256>(decls, entry, mode).is_ok()
}

/// The verdict pair for one program: (`Strict`, `Complete`).
fn verdict(decls: &str, entry: &str) -> (bool, bool) {
    (
        accepts(decls, entry, Mode::Realtime),
        accepts(decls, entry, Mode::Complete),
    )
}

/// A user class with ONE instance, so `c` at a non-`Int` type must be rejected.
const ONE_INSTANCE: &str = "class C a where { c :: a -> String; }\n\
                            instance C Int where { c n = \"i\"; }";

/// An empty `Array Integer Integer` — the case where the structurally derived
/// `Eq Array` (keyed by the bare HEAD) answers a fully applied request.
///
/// `import Data.Array` is REQUIRED: `Array`/`array` are that module's names, not
/// the Prelude's, and `Data.Array` is a compiler-owned module but not an
/// IMPLICIT one (`implicit_imports` is the Prelude alone, §5.6.1). Without the
/// line the row measures `unknown identifier 'array'` rather than the instance
/// question it exists to ask.
const EMPTY_ARRAY: &str = "import Data.Array\n\
                           a :: Array Integer Integer;\n\
                           a = array ((0, 0)) [];";

/// The frozen matrix. Measured on `970c885`; `true` means the program typechecks.
///
/// Four rows are RED (both modes false) and two DISAGREE (`Strict` rejects what
/// `Complete` accepts). The reds are the work: `pct`/`fint` are the transformer's
/// unknown-result defect, `mix`/`str` are the `Complete`-mode signature loss.
fn rows() -> Vec<(&'static str, &'static str, &'static str, bool, bool)> {
    vec![
        (
            "annotated Double",
            "",
            "show (fromInteger 5 :: Double)",
            true,
            true,
        ),
        (
            "annotated Int",
            "",
            "show (fromInteger 5 :: Int)",
            true,
            true,
        ),
        (
            "annotated Integer",
            "",
            "show (fromInteger 5 :: Integer)",
            true,
            true,
        ),
        (
            "operand of +",
            "",
            "show ((fromInteger 5 + 2.0) :: Double)",
            true,
            true,
        ),
        (
            // ACCEPTED: `%` pins the whole operand pair to `Ratio Integer`
            // through its `Integral a` context, so `fromInteger 2` has its
            // answer without an annotation. GHC 9.10.3 compiles it (measured);
            // the row used to record an abort.
            "operand of %",
            "",
            "show (numerator ((1::Integer) % fromInteger 2))",
            true,
            true,
        ),
        (
            // `show` is polymorphic, so the mixed `fromIntegral 3 + 2.0` program
            // now defaults like GHC 9.10.3 measures it (`5.0`) instead of being
            // rejected by a monomorphic `show_double`'s pinned `Double`.
            "via fromIntegral",
            "",
            "show (fromIntegral (3::Int) + 2.0)",
            true,
            true,
        ),
        (
            "polymorphic at Int",
            ONE_INSTANCE,
            "c (1 :: Int)",
            true,
            true,
        ),
        (
            "polymorphic at Double",
            ONE_INSTANCE,
            "c (1.0 :: Double)",
            false,
            false,
        ),
        // OD-65 closed: a declared signature is honoured in BOTH modes, so
        // these no longer disagree — they are the GHC answers.
        (
            "bound Int mixed with Double",
            "x :: Int;\nx = 1;",
            "show ((x + 2.0) :: Double)",
            false,
            false,
        ),
        (
            "bound String into Int",
            "y :: String;\ny = \"s\";",
            "show (((\\z -> z) y) :: Int)",
            false,
            false,
        ),
        (
            "Array head-keyed Eq",
            EMPTY_ARRAY,
            "show (a == a)",
            true,
            true,
        ),
    ]
}

#[test]
fn the_selection_matrix_is_what_it_is_measured_to_be() {
    for (label, decls, entry, strict, complete) in rows() {
        assert_eq!(
            verdict(decls, entry),
            (strict, complete),
            "`{label}` changed verdict"
        );
    }
}

#[test]
fn the_matrix_has_the_rows_the_plan_names() {
    // A guard on the table itself: a row silently dropped from `rows()` would
    // make the fence weaker without any test failing.
    assert_eq!(rows().len(), 11);
    // OD-65 closed: NO row may disagree any more — the evaluation mode must not
    // decide typing.
    let disagreeing = rows()
        .into_iter()
        .filter(|(_, _, _, s, c)| s != c)
        .map(|(label, ..)| label)
        .collect::<Vec<_>>();
    assert!(
        disagreeing.is_empty(),
        "the evaluation mode must not decide typing, but these disagree: {disagreeing:?}"
    );
}

use crate::types::ty::{ModuleId, Selected, TypeEnv, ValueTy};

/// The widest reading scope `with_builtins` builds.
fn top_scope(env: &TypeEnv) -> ModuleId {
    env.module_named("lazy-prelude")
        .or_else(|| env.module_named("Prelude"))
        .expect("the registry has a top prelude module")
}

/// Select for `fromInteger :: Integer -> a` given what is known about `a`.
fn select_from_integer(env: &TypeEnv, result: Option<&ValueTy>) -> Selected {
    // The chain start for instance lookup. `prelude` is where the builtin
    // instances are declared, so asking from there sees them all.
    let from = env
        .modules
        .iter()
        .find(|(_, m)| m.name == "Prelude")
        .map(|(id, _)| *id)
        .expect("the prelude module exists");
    let info = env.class_of("Num", top_scope(&env)).expect("Num exists");
    let sig = info
        .methods
        .iter()
        .find(|(m, _)| m == "fromInteger")
        .map(|(_, s)| s.clone())
        .expect("fromInteger exists");
    let mut next = 0usize;
    env.select_instance(
        "Num",
        &sig,
        &info.var,
        &[ValueTy::builtin_ty(&env, "Integer", vec![])],
        result,
        from,
        || {
            next += 1;
            ValueTy::Var(10_000 + next as u32)
        },
    )
}

#[test]
fn an_unknown_result_defers_instead_of_guessing() {
    // THE defect: today the key comes out as `Integer` — the ARGUMENT's type —
    // because `fromInteger`'s parameter does not mention the class variable.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    assert!(
        matches!(select_from_integer(&env, None), Selected::Deferred),
        "nothing is known about `a` yet, so selection must defer"
    );
}

#[test]
fn a_known_result_selects_that_instance() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    for (want, key) in [
        (ValueTy::double_ty(&env), "Double"),
        (ValueTy::int_ty(&env), "Int"),
        (ValueTy::builtin_ty(&env, "Integer", vec![]), "Integer"),
    ] {
        match select_from_integer(&env, Some(&want)) {
            Selected::One { key: got, .. } => assert_eq!(got, key),
            other => panic!("expected exactly `{key}`, got {other:?}"),
        }
    }
}

#[test]
fn a_class_with_several_instances_selects_by_argument() {
    // The ordinary shape: `(*) :: a -> a -> a`, so the ARGUMENT names the
    // instance. `Num` is chosen because its registry already holds several
    // tested instances; `Eq` holds only its polymorphic `Ratio` head until a
    // derived instance is materialised.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let info = env.class_of("Num", top_scope(&env)).expect("Num exists");
    let sig = info
        .methods
        .iter()
        .find(|(m, _)| m == "*")
        .map(|(_, s)| s.clone())
        .expect("(*) exists");
    let mut next = 0u32;
    let picked = env.select_instance(
        "Num",
        &sig,
        &info.var,
        &[ValueTy::double_ty(&env), ValueTy::double_ty(&env)],
        None,
        env.modules
            .iter()
            .find(|(_, m)| m.name == "Prelude")
            .map(|(id, _)| *id)
            .expect("the prelude module exists"),
        || {
            next += 1;
            ValueTy::Var(20_000 + next)
        },
    );
    assert!(
        matches!(picked, Selected::One { ref key, .. } if key == "Double"),
        "`(*)` at `Double` must select `Double`, got {picked:?}"
    );
}

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(crate::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

/// Compile `src` expecting a FAILURE.
fn check(src: &str) -> Result<(), String> {
    crate::compile(src, crate::mode::Mode::Complete)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[test]
fn a_free_selector_defers_and_an_unknown_dispatch_does_not_guess() {
    // A polymorphic definition types its body ONCE, against the classes it
    // declares — no instance may be chosen there (GHC: `pair` takes `$dEq` as a
    // PARAMETER). The observable in rill is that the SAME definition works at
    // two different concrete types.
    let poly = "pair :: (Eq a) => a -> a -> String;\n\
                pair x y = if x == y then \"eq\" else \"ne\";\n";
    assert_eq!(
        run(&format!(
            "{poly}main = do {{ write (Just (pair (1 :: Int) (1 :: Int))) stdout; return () }};"
        )),
        "eq"
    );
    assert_eq!(
        run(&format!("{poly}main = do {{ write (Just (pair (1.0 :: Double) (2.0 :: Double))) stdout; return () }};")),
        "ne"
    );
}

#[test]
fn a_transformer_with_no_result_never_lands_on_the_argument_type() {
    // OD-61: the replaced code answered `Integer` — the ARGUMENT's type — for a
    // method whose parameter does not mention the class variable. Whatever the
    // verdict is now, it must not be a silently wrong `Integer` conversion.
    let src = "main = do { write (Just (show (fromInteger (5 :: Integer) + fromInteger (6 :: Integer)))) stdout; return () };";
    match check(src) {
        Ok(()) => assert_eq!(run(src), "11"),
        Err(msg) => assert!(
            msg.contains("Num") || msg.contains("ambiguous") || msg.contains("default"),
            "the rejection must name the class, got: {msg}"
        ),
    }
}

#[test]
fn a_declared_signature_survives_the_complete_mode_rerate() {
    // OD-65: `x :: Int` states the type; the `Complete`-mode re-registration
    // (`rerate_value`) must keep it. Measured before the fix: `(false, true)`.
    assert_eq!(
        verdict("x :: Int;\nx = 1;", "show (x :: Int)"),
        (true, true),
        "the declared `Int` must be honoured in both modes"
    );
    assert_eq!(
        verdict("x :: Int;\nx = 1;", "show ((x + 2.0) :: Double)"),
        (false, false),
        "a declared `Int` must not satisfy a `Double` operand in either mode"
    );
    assert_eq!(
        verdict("y :: String;\ny = \"s\";", "show (((\\z -> z) y) :: Int)"),
        (false, false),
        "a declared `String` must not satisfy an `Int` parameter in either mode"
    );
}

#[test]
fn a_prelude_signed_accessor_is_checked_in_both_modes() {
    // The reviewer's finding: the first form of the `rerate_value` guard closed
    // the USER case and left the PRELUDE one live. `numerator :: Ratio a -> a`
    // is a declared signature, so passing it a `String` or a `Double` must be a
    // type error in BOTH modes.
    for bad in [
        "numerator \"s\"",
        "numerator (1.0 :: Double)",
        "numerator True",
    ] {
        assert_eq!(
            verdict("", &format!("show (({bad}) :: Integer)")),
            (false, false),
            "`{bad}` must be rejected in both modes"
        );
    }
    assert_eq!(
        verdict(
            "r :: Ratio Integer;\nr = 0.1;",
            "show ((numerator r) :: Integer)"
        ),
        (true, true),
        "the valid use must keep working in both modes"
    );
}

#[test]
fn a_signed_recursive_definition_still_compiles() {
    // The guard must not break recursion: a signed recursive definition already
    // has concrete parameter types, which is what the re-registration provided.
    assert!(accepts(
        "countdown :: Double -> Double;\ncountdown n = if n == 0.0 then 0.0 else countdown (n - 1.0);",
        "show ((countdown 3.0) :: Double)",
        Mode::Complete
    ));
}

#[test]
fn an_int_argument_does_not_satisfy_a_double_parameter() {
    // Haskell 2010: `Int` and `Double` have SEPARATE `Num` instances, so the
    // fact that both are `Num` is irrelevant to applicability (GHC: "Couldn't
    // match expected type 'Double' with actual type 'Int'"). This used to be
    // allowed by a `numeric_default_widens` rule that existed only because a
    // signature-less body defaulted to a concrete `Double` instead of
    // generalising — measured, that rule is dead now.
    assert_eq!(
        verdict("x :: Int;\nx = 1;\nf :: Double -> Double;\nf y = y;", "f x"),
        (false, false),
        "a bound `Int` must not satisfy a `Double` parameter"
    );
    // The other DIRECTION is refused too (there is no narrowing either).
    assert_eq!(
        verdict("x :: Double;\nx = 1.5;\nf :: Int -> Int;\nf y = y;", "f x"),
        (false, false),
        "a bound `Double` must not satisfy an `Int` parameter"
    );
    // A numeric LITERAL still does: its type is `fromInteger`'s, decided by the
    // parameter (GHC accepts `f 1` at `Double`).
    assert_eq!(
        verdict("f :: Double -> Double;\nf y = y;", "show ((f 1) :: Double)"),
        (true, true),
        "a literal is polymorphic, so `f 1` at `Double` is legal"
    );
}

#[test]
fn a_signature_less_definition_still_serves_several_numeric_types() {
    // The reason the removed rule existed: the body's `+` must GENERALISE to
    // `Num a => …` rather than defaulting to a concrete type.
    let sum2 = "sum2 p = fst p + snd p;\n";
    assert_eq!(
        run(&format!(
            "{sum2}main = do {{ write (Just (show ((sum2 ((1, 2))) :: Int))) stdout; return () }};"
        )),
        "3"
    );
    assert_eq!(
        run(&format!("{sum2}main = do {{ write (Just (show ((sum2 ((1.5, 2.5))) :: Double))) stdout; return () }};")),
        "4.0"
    );
    assert_eq!(
        run(&format!("{sum2}main = do {{ write (Just (show (sum2 (((1::Integer), (2::Integer)))))) stdout; return () }};")),
        "3"
    );
}
