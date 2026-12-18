//! `Bool` is an ordinary data type: `data Bool = False | True` (Haskell 2010
//! §4.1.1).
//!
//! There is no boolean primitve in the language: `Bool` is `Data("Bool", [])`,
//! a boolean value is the nullary constructor `Sum(0|1, [])`, `True`/`False` are
//! constructors usable in expression AND pattern position, and `&&`/`||` are
//! ordinary Prelude FUNCTIONS written with the Report's equations. Their
//! short-circuiting is not a mechanism — `False && _ = False` simply never
//! looks at its second argument, and rill evaluates arguments lazily.
//!
//! `true`/`false` remain accepted as ALIASES of the two constructors, so a
//! program written with the legacy lowercase spelling needs no respelling; the
//! Report's `True`/`False` is the canonical form the renderer quotes.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::{Value32 as Value, BOOL_FALSE_TAG, BOOL_TRUE_TAG};
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use common::*;

/// Compile `decls` + `expr` in complete (lazy) mode and run it once.
fn run(decls: &str, expr: &str) -> Result<Value, String> {
    match eval_mode::<256>(decls, expr, ForeignRegistry::new(), Mode::Complete) {
        Ok(world) => Ok(out_value(&world)),
        Err(e) => Err(e.to_string()),
    }
}

/// Assert `decls` + `expr` evaluates to the LIFTED `Double` `want`.
///
/// `data Double = D# Double#` makes a typed result `Sum(D#, [Double#])`, so the
/// number is one projection down (`un_double`) — never a bare `DoubleHash`.
fn assert_float(decls: &str, expr: &str, want: f64) {
    let world = eval_mode::<256>(decls, expr, ForeignRegistry::new(), Mode::Complete)
        .unwrap_or_else(|e| panic!("`{expr}` must run: {e}"));
    let v = out_value(&world);
    match un_double(&world, &v) {
        Some(got) => assert_eq!(got, want, "`{expr}` produced {v:?}"),
        None => panic!("expected a Double for `{expr}`, got {v:?}"),
    }
}

/// The host boolean a run denotes.
fn boolean(decls: &str, expr: &str) -> bool {
    let v = run(decls, expr).unwrap_or_else(|e| panic!("`{expr}` must run: {e}"));
    v.as_bool()
        .unwrap_or_else(|| panic!("`{expr}` must be a Bool constructor, got {v:?}"))
}

// ---------------------------------------------------------------------------
// 1. The value model: `Bool` is a two-constructor sum, not a primitive.
// ---------------------------------------------------------------------------

#[test]
fn a_boolean_is_a_nullary_sum_constructor() {
    assert_eq!(
        run("", "True").unwrap(),
        Value::Sum(BOOL_TRUE_TAG, vec![]),
        "`True` is the sum constructor with tag 1"
    );
    assert_eq!(
        run("", "False").unwrap(),
        Value::Sum(BOOL_FALSE_TAG, vec![]),
        "`False` is the sum constructor with tag 0 (declaration order)"
    );
    // The tags are the declaration order `data Bool = False | True`, so a
    // comparison against `Ord`-free tag order is stable.
    assert_eq!((BOOL_FALSE_TAG, BOOL_TRUE_TAG), (0, 1));
}

#[test]
fn bool_is_unified_with_its_declared_data_type() {
    // `Bool` is `Data("Bool", [])`: a signature naming it type-checks a
    // constructor argument and a value definition of it, with no special type.
    assert!(boolean("idB x :: Bool -> Bool = x;", "idB True"));
    assert!(!boolean("idB x :: Bool -> Bool = x;", "idB False"));
    assert!(boolean("", "True"));
}

// ---------------------------------------------------------------------------
// 2. `True` / `False` work in BOTH expression and pattern position.
// ---------------------------------------------------------------------------

#[test]
fn constructors_work_in_expression_and_pattern_position() {
    // Expression position.
    assert!(boolean("", "True"));
    assert!(!boolean("", "False"));

    // Pattern position: `case` over both constructors, no wildcard.
    assert_float("", "case True of { True -> 1.0; False -> 0.0; }", 1.0);
    assert_float("", "case False of { True -> 1.0; False -> 0.0; }", 0.0);

    // Function equations: this is what made `&&` expressible at all.
    let my_and = "myAnd True y = y;\nmyAnd False _ = False;";
    assert!(boolean(my_and, "myAnd True True"));
    assert!(!boolean(my_and, "myAnd False True"));
    assert!(!boolean(my_and, "myAnd True False"));

    let my_or = "myOr True _ = True;\nmyOr False y = y;";
    assert!(boolean(my_or, "myOr True False"));
    assert!(boolean(my_or, "myOr False True"));
    assert!(!boolean(my_or, "myOr False False"));

    // A nullary constructor pattern in a later argument position parses as its
    // OWN argument (Haskell 2010 §4.4.3.1 gives each LHS position an `apat`),
    // so `f True False` is TWO arguments and reaches the first equation. The
    // second value distinguishes it from an `f True`-then-`False` reading.
    let two_args = "f True False = 1.0;\nf _ _ = 0.0;";
    assert_float(two_args, "f True False", 1.0);
    assert_float(two_args, "f False True", 0.0);
}

#[test]
fn a_boolean_match_is_checked_for_totality_as_a_sum() {
    // `Bool` is a sum type, so TOTALITY is the sum rule, not a boolean-literal
    // rule. In `Realtime` it is a compile error; in `Complete` the uncovered
    // alternative is ⊥ as Haskell 2010 §3.13 defines, so the program is legal.
    assert!(
        eval_mode::<256>(
            "",
            "case True of { True -> 1.0; }",
            ForeignRegistry::new(),
            Mode::Realtime
        )
        .is_err(),
        "a boolean match missing `False` must be non-exhaustive in Realtime"
    );
    assert!(
        eval_mode::<256>(
            "",
            "case True of { True -> 1.0; }",
            ForeignRegistry::new(),
            Mode::Complete
        )
        .is_ok(),
        "Complete takes the Report's ⊥ reading"
    );
    assert!(
        run("", "case True of { True -> 1.0; False -> 0.0; }").is_ok(),
        "both constructors cover the type"
    );
}

/// Haskell 2010 §3.1's «WHEN EVALUATED» governs ⊥: a partial match is a VALUE
/// until it is demanded.
///
/// MEASURED against GHC 9.10.3: `let bad = f Nothing` followed by `putStrLn`
/// exits 0, and `print (seq bad 1)` terminates. §3.13 gives the ⊥, §3.1 says the
/// termination happens only on evaluation, and §3.1 also allows the
/// implementation's own message («only suggestions»).
#[test]
fn a_partial_match_is_lazy_bottom_not_a_strict_fault() {
    let partial = "f :: Maybe Double -> Double;\nf x = case x of { Just v -> v; };\n";

    // BOUND and never demanded: the program RUNS, exactly as in GHC.
    let src = format!(
        "{partial}bad = f Nothing;\nmain = do {{ write (Just \"before\") stdout; write (Just \"after\") stdout }}"
    );
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        &src,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("a partial match is a legal Complete program");
    prog.run().expect("binding ⊥ must not fault");
    assert_eq!(prog.stdout(), ["before", "after"]);

    // DEMANDED: the run faults instead of answering.
    let forced = format!("{partial}main = write (Just (show (f Nothing))) stdout");
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        &forced,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("partial match is still a legal program");
    assert!(
        prog.run().is_err(),
        "demanding the uncovered alternative must terminate the run"
    );

    // A COVERED alternative is unaffected.
    let hit = format!("{partial}main = write (Just (show (f (Just 3.0)))) stdout");
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        &hit,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap();
    prog.run().unwrap();
    assert_eq!(prog.stdout(), ["3.0"]);
}

#[test]
fn the_lowercase_spellings_are_aliases_of_the_constructors() {
    // The Report's spelling is canonical and the two are the SAME values.
    assert_eq!(run("", "true").unwrap(), run("", "True").unwrap());
    assert_eq!(run("", "false").unwrap(), run("", "False").unwrap());

    // In pattern position too.
    assert_float("", "case True of { true -> 1.0; false -> 0.0; }", 1.0);
    assert_float("", "case false of { true -> 1.0; false -> 0.0; }", 0.0);

    // And in a function equation.
    assert!(boolean(
        "myNot true = false;\nmyNot false = true;",
        "myNot False"
    ));
}

// ---------------------------------------------------------------------------
// 3. `&&` / `||` are Prelude functions, and OD-25 is fixed.
// ---------------------------------------------------------------------------

#[test]
fn logic_operators_compute_the_haskell_table() {
    for (expr, want) in [
        ("True && True", true),
        ("True && False", false),
        ("False && True", false),
        ("False && False", false),
        ("True || True", true),
        ("True || False", true),
        ("False || True", true),
        ("False || False", false),
    ] {
        assert_eq!(boolean("", expr), want, "`{expr}`");
    }
}

#[test]
fn od_25_short_circuit_comes_from_laziness() {
    // OD-25: `&&`/`||` used to be an IR primitive that forced BOTH operands, so
    // a bottom right operand exhausted the run where GHC prints a value. With
    // `&&`/`||` written as the Report's equations over constructor patterns,
    // the short-circuit is ordinary laziness: `False && _` never evaluates its
    // second argument.
    let diverges = "loop x = loop x;";

    assert_eq!(
        run(diverges, "False && loop 1.0").unwrap(),
        Value::Sum(BOOL_FALSE_TAG, vec![]),
        "`False && loop 1.0` must be `False`, not divergence"
    );
    assert_eq!(
        run(diverges, "True || loop 1.0").unwrap(),
        Value::Sum(BOOL_TRUE_TAG, vec![]),
        "`True || loop 1.0` must be `True`, not divergence"
    );
    // The other two directions DO need the second operand, so they diverge —
    // proving the two passing cases are real short-circuits and not a blanket
    // skip.
    assert!(
        run(diverges, "True && loop 1.0").is_err(),
        "`True && loop 1.0` needs its right operand and must diverge"
    );
    assert!(
        run(diverges, "False || loop 1.0").is_err(),
        "`False || loop 1.0` needs its right operand and must diverge"
    );
}

#[test]
fn logic_operators_are_usable_as_first_class_functions() {
    // Haskell 2010 §4.4.2: an operator IS an ordinary function, so `(&&)` and
    // `(||)` are values.
    assert!(boolean("", "(&&) True True"));
    assert!(!boolean("", "(&&) True False"));
    assert!(boolean("", "(||) False True"));
    assert!(!boolean("", "(||) False False"));
    // And the fixity is §4.4.2's: `infixr 3 &&` binds tighter than `infixr 2
    // ||`, so `True || True && False` is `True || (True && False)` = True.
    assert!(boolean("", "True || True && False"));
    assert!(!boolean("", "(True || True) && False"));
}

// ---------------------------------------------------------------------------
// 4. `if` branches on the constructor tag of a `Bool` value.
// ---------------------------------------------------------------------------

#[test]
fn if_branches_on_the_constructor_tag() {
    assert_float("", "if True then 1.0 else 2.0", 1.0);
    assert_float("", "if False then 1.0 else 2.0", 2.0);
    // A runtime condition reaches the same constructor-tag branch.
    assert_float("x = 1.0;", "if x > 0.5 then 1.0 else 2.0", 1.0);
    // A boolean-valued EXPRESSION as the condition (bound first: a
    // parenthesized condition followed by an atom parses as an application).
    assert_float(
        "c = (True && False) || True;",
        "if c then 1.0 else 2.0",
        1.0,
    );
}

// ---------------------------------------------------------------------------
// 5. `show` keeps working and renders the CONSTRUCTOR.
// ---------------------------------------------------------------------------

#[test]
fn show_renders_the_constructor_spelling() {
    assert_eq!(out_text(&mut eval("", "show True").unwrap()), "True");
    assert_eq!(out_text(&mut eval("", "show false").unwrap()), "False");
    // A computed boolean is still the constructor the renderer names.
    assert_eq!(
        out_text(&mut eval("", "show (1.0 > 2.0)").unwrap()),
        "False"
    );
}

// ---------------------------------------------------------------------------
// 6. `not`, `otherwise` and the compiler's own boolean producers.
// ---------------------------------------------------------------------------

#[test]
fn not_is_the_constructor_flip() {
    assert!(!boolean("", "not True"));
    assert!(boolean("", "not False"));
    assert!(boolean("", "not (True && False)"));
}

#[test]
fn otherwise_is_the_true_constructor() {
    assert_eq!(run("", "otherwise").unwrap(), run("", "True").unwrap());
    // As a guard fallback it is the last alternative.
    assert_float("f x | x > 0.0 = 1.0 | otherwise = 2.0;", "f 0.0", 2.0);
}

#[test]
fn compiler_produced_booleans_are_constructors() {
    // A comparison produces the `Bool` constructor. The `member` half of this
    // test is gone with `Map`/`Set`: Haskell 2010 §6.3 declares neither type,
    // and they return as ordinary modules whose operations are class methods.
    assert!(boolean("", "1.0 < 2.0"));
    assert!(!boolean("", "1.0 > 2.0"));
}
