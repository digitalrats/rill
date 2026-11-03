//! Instance selection: which registered instance a method call resolves to.
//!
//! Every row is a MEASURED verdict pair (`Strict`, `Complete`). Selection must
//! not depend on the evaluation mode — `Mode` is eager vs lazy (`Strict` vs
//! `Complete`), never "strict vs loose typing" — so a row whose two verdicts
//! disagree is a defect this file records, and the tasks that follow must make
//! the disagreeing rows agree without moving any other row.

use rill_lang::{compile_eval, mode::Mode};

/// `true` when the program typechecks in `mode`.
fn accepts(defs: &str, entry: &str, mode: Mode) -> bool {
    compile_eval::<f32, 256>(defs, entry, mode).is_ok()
}

/// The verdict pair for one program: (`Strict`, `Complete`).
fn verdict(defs: &str, entry: &str) -> (bool, bool) {
    (
        accepts(defs, entry, Mode::Strict),
        accepts(defs, entry, Mode::Complete),
    )
}

/// A user class with ONE instance, so `c` at a non-`Int` type must be rejected.
const ONE_INSTANCE: &str = "typeclass C a where { c: a -> String; }\n\
                            instance C Int where { c n = \"i\"; }";

/// An empty `Array Integer Integer` — the case where the structurally derived
/// `Eq Array` (keyed by the bare HEAD) answers a fully applied request.
const EMPTY_ARRAY: &str = "a :: Array Integer Integer;\n\
                           a = array (Pair { first: 0, second: 0 }) (list);";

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
            "show_double (fromInteger 5 :: Double)",
            true,
            true,
        ),
        (
            "annotated Int",
            "",
            "show_int (fromInteger 5 :: Int)",
            true,
            true,
        ),
        (
            "annotated Integer",
            "",
            "show_integer (fromInteger 5 :: Integer)",
            true,
            true,
        ),
        (
            "operand of +",
            "",
            "show_double (fromInteger 5 + 2.0)",
            true,
            true,
        ),
        (
            "operand of %",
            "",
            "show_integer (numerator ((1::Integer) % fromInteger 2))",
            false,
            false,
        ),
        (
            "via fromIntegral",
            "",
            "show_double (fromIntegral (3::Int) + 2.0)",
            false,
            false,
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
        (
            "bound Int mixed with Double",
            "x :: Int;\nx = 1;",
            "show_double (x + 2.0)",
            false,
            true,
        ),
        (
            "bound String into Int",
            "y :: String;\ny = \"s\";",
            "show_int ((\\z -> z) y)",
            false,
            true,
        ),
        (
            "Array head-keyed Eq",
            EMPTY_ARRAY,
            "show_bool (a == a)",
            true,
            true,
        ),
    ]
}

#[test]
fn the_selection_matrix_is_what_it_is_measured_to_be() {
    for (label, defs, entry, strict, complete) in rows() {
        assert_eq!(
            verdict(defs, entry),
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
    let disagreeing = rows()
        .into_iter()
        .filter(|(_, _, _, s, c)| s != c)
        .map(|(label, ..)| label)
        .collect::<Vec<_>>();
    assert_eq!(
        disagreeing,
        vec!["bound Int mixed with Double", "bound String into Int"],
        "the two mode-dependent rows are the OD-65 defect"
    );
}

use rill_lang::types::ty::{Selected, TypeEnv, ValueTy};

/// Select for `fromInteger :: Integer -> a` given what is known about `a`.
fn select_from_integer(env: &TypeEnv, result: Option<&ValueTy>) -> Selected {
    let info = env.typeclasses.get("Num").expect("Num exists");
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
        &[ValueTy::Con("Integer".into(), vec![])],
        result,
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
    let env = TypeEnv::with_builtins();
    assert!(
        matches!(select_from_integer(&env, None), Selected::Deferred),
        "nothing is known about `a` yet, so selection must defer"
    );
}

#[test]
fn a_known_result_selects_that_instance() {
    let env = TypeEnv::with_builtins();
    for (want, key) in [
        (ValueTy::Double, "Double"),
        (ValueTy::Int, "Int"),
        (ValueTy::Con("Integer".into(), vec![]), "Integer"),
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
    let env = TypeEnv::with_builtins();
    let info = env.typeclasses.get("Num").expect("Num exists");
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
        &[ValueTy::Double, ValueTy::Double],
        None,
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
