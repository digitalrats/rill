//! `Ratio a` / `Rational` — Haskell 2010 §9.5's `Data.Ratio`, as far as the
//! classes rill has allow. See design A2/A4/A6.

use crate::{compile, ffi::ForeignRegistry};

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

/// Run `src` expecting a FAILURE, and return its detail.
///
/// Both channels are accepted, because either is a loud, correct answer where
/// GHC raises `Ratio has zero denominator` at run time: a compile error, or a
/// program that compiles and then faults while running (rill's clean fault
/// channel — the array surface documents the same policy instead of GHC's
/// `error`/bottom). What is NOT accepted is a program that runs to completion:
/// that is the silent `den = 0` wrong value this helper exists to catch.
fn run_faults(src: &str) -> String {
    let mut prog = match crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    ) {
        Ok(p) => p,
        Err(e) => return e.to_string(),
    };
    match prog.run() {
        Ok(()) => panic!(
            "must fault, but the program ran:\n{src}\ngot: {:?}",
            prog.stdout()
        ),
        Err(e) => e.to_string(),
    }
}

/// Assert `src` is rejected and that the error text names `reason`.
///
/// `is_err()` alone is not evidence: an unknown name is also an error. The
/// reason is what pins WHY the program is rejected — the omitted `fromInteger`
/// must fail at the call site, not through a stale name.
fn rejects_with(src: &str, reason: &str) {
    match compile(src, crate::mode::Mode::Complete) {
        Ok(_) => panic!("must be a compile error:\n{src}"),
        Err(e) => assert!(
            e.to_string().contains(reason),
            "must fail for the stated reason (`{reason}`), not another:\n{src}\ngot: {e}"
        ),
    }
}

/// The two rationals the equality/ordering tests use, at `Integer` fields.
const HALF: &str = "r = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\n";
const THIRD: &str = "s = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (3 :: Integer) };\n";
const OVER_HALF: &str = "t = Ratio { __ratioNum = (2 :: Integer), __ratioDen = (4 :: Integer) };\n";

#[test]
fn ratio_equality_is_a_value_comparison() {
    // The two values are equal but not structurally equal: a derived instance
    // answers False. GHC: True.
    assert_eq!(
        run(&format!(
            "{HALF}{OVER_HALF}main = do {{ write (Just (show (r == t))) stdout; return () }};"
        )),
        "True"
    );
}

#[test]
fn ratio_equality_control_is_false_for_unequal_values() {
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (r == s))) stdout; return () }};"
        )),
        "False"
    );
}

#[test]
fn ratio_ordering_is_numeric_not_structural() {
    // Structural order compares `num` then `den`: 1/2 vs 1/3 gives num equal,
    // den 2 > 3 false — the wrong answer. GHC: 1/2 > 1/3.
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (r > s))) stdout; return () }};"
        )),
        "True"
    );
}

// --- The instances the task supplies ---------------------------------------
//
// Every method below is spelled OUT in the instance rather than inherited from
// a class default. MEASURED: a class default body does not resolve in rill —
// its stored parameter list is empty, so a default that calls a sibling method
// reports "cannot resolve method `compare` of `Ord`: the argument type is not
// concrete". `(/=)`, `<`, `<=`, `>`, `>=`, `min` and `max` ARE such defaults, so
// an instance supplying only `(==)`/`compare` would leave them unusable. That
// is a pre-existing defect of the default mechanism, not something `Ratio`
// introduces: the same program over a MONOMORPHIC user record fails
// identically, and `min 1.0 2.0` on the primitive `Ord Double` reports
// "primitive instance `Ord Double` has no kernel for method `min`".

#[test]
fn ratio_inequality_is_the_value_comparison_too() {
    // `1/2 /= 2/4` is False (the values are equal); GHC agrees.
    assert_eq!(
        run(&format!(
            "{HALF}{OVER_HALF}main = do {{ write (Just (show (r /= t))) stdout; return () }};"
        )),
        "False"
    );
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (r /= s))) stdout; return () }};"
        )),
        "True"
    );
}

#[test]
fn every_ordering_operator_is_numeric_and_agreeing() {
    // All six come from the instance and each answers the VALUE relation:
    // 1/2 is greater than 1/3, so `< <=` are False and `> >=` are True. A
    // structural order would flip all four (num equal, den 2 < 3).
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (r < s))) stdout; return () }};"
        )),
        "False"
    );
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (r <= s))) stdout; return () }};"
        )),
        "False"
    );
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (r >= s))) stdout; return () }};"
        )),
        "True"
    );
    // `compare` is the class's own method and returns `Ordering`
    // (Haskell 2010 §6.3.3), rendered by `Show Ordering`.
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (compare r s))) stdout; return () }};"
        )),
        "GT"
    );
    assert_eq!(
        run(&format!(
            "{THIRD}{HALF}main = do {{ write (Just (show (compare s r))) stdout; return () }};"
        )),
        "LT"
    );
    assert_eq!(
        run(&format!(
            "{HALF}{OVER_HALF}main = do {{ write (Just (show (compare r t))) stdout; return () }};"
        )),
        "EQ"
    );
}

#[test]
fn min_and_max_compare_by_value() {
    // `min 1/2 1/3 = 1/3` (the smaller VALUE), `max` the larger. A structural
    // `min` would answer by `num` then `den` and pick 1/2 for both.
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (((min r s).__ratioDen) :: Integer))) stdout; return () }};"
        )),
        "3"
    );
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (((max r s).__ratioDen) :: Integer))) stdout; return () }};"
        )),
        "2"
    );
}

#[test]
fn ratio_arithmetic_combines_the_fields() {
    // 1/2 + 1/3 = 5/6, 1/2 - 1/3 = 1/6, 1/2 * 1/3 = 1/6 — each already in
    // lowest terms, so GHC's answer and the unreduced cross-product agree here
    // (the reduction is pinned where it DIFFERS, in
    // `arithmetic_results_are_in_lowest_terms`).
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (((r + s).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((r + s).__ratioDen) :: Integer))) stdout; return () }};"
        )),
        "5/6"
    );
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (((r - s).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((r - s).__ratioDen) :: Integer))) stdout; return () }};"
        )),
        "1/6"
    );
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (((r * s).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((r * s).__ratioDen) :: Integer))) stdout; return () }};"
        )),
        "1/6"
    );
}

#[test]
fn ratio_division_and_recip_are_fractional() {
    // 1/2 / 1/3 = 3/2 (GHC: `3 % 2`), recip 1/2 = 2/1.
    assert_eq!(
        run(&format!(
            "{HALF}{THIRD}main = do {{ write (Just (show (((r / s).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((r / s).__ratioDen) :: Integer))) stdout; return () }};"
        )),
        "3/2"
    );
    assert_eq!(
        run(&format!(
            "{HALF}main = do {{ write (Just (show (((recip r).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((recip r).__ratioDen) :: Integer))) stdout; return () }};"
        )),
        "2/1"
    );
}

#[test]
fn every_arithmetic_method_keeps_the_denominator_positive() {
    // Sign normalisation is required of `+ - * /` (and `recip`), not just `/`:
    // each can produce a negative denominator when an INPUT is negative, and a
    // negative denominator is exactly what makes `Ord`/`signum` wrong. Each
    // body now also REDUCES through the `ratio_percent` kernel, so these are
    // GHC's own answers, measured: `1/2 + (-1)/2` is `0%1`;
    // `1/2 - 3/(-2)` is `2%1`; `1/2 * ((-1)/2)` is `(-1)%4`.
    assert_eq!(
        run("a = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (-1 :: Integer), __ratioDen = (2 :: Integer) };\nmain = do { write (Just (show (((a + b).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((a + b).__ratioDen) :: Integer))) stdout; return () };"),
        "0/1"
    );
    assert_eq!(
        run("a = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (3 :: Integer), __ratioDen = (-2 :: Integer) };\nmain = do { write (Just (show (((a - b).__ratioDen) :: Integer))) stdout; return () };"),
        "1"
    );
    // `1/2 * ((-1)/2)` = `(-1) % 4`: without normalisation the product's
    // denominator is `-4` and `q > 0` answers `True` where the value is
    // negative. (This case happens to be irreducible, so it pins the SIGN half
    // on its own.)
    assert_eq!(
        run("a = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (-1 :: Integer), __ratioDen = (2 :: Integer) };\nq = a * b;\nzero = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (1 :: Integer) };\nmain = do { write (Just (show (q.__ratioNum :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (q.__ratioDen :: Integer))) stdout; write (Just (show (q > zero))) stdout; return () };"),
        "-1/4False"
    );
}

#[test]
fn ratio_negate_and_signum_use_the_instances_own_equations() {
    // OD-56 CLOSED: a `let` now receives the expected type of the position it
    // fills, so `signum`'s `let one = z + fromInteger 1` knows the field is
    // `Int` and works at `Ratio Int` exactly as at `Rational`.

    // A `Ratio` is a two-`Integer` record, so H2010's `negate`/`abs`/`signum`
    // for it are ordinary equations over its fields — not the primitive
    // kernels (those serve `Int`/`Integer`/`Double`/`Buffer`). The instance
    // spells the results with `-`, `+` and `<`, which `Integer` has.
    assert_eq!(
        run("r = Ratio { __ratioNum = (3 :: Integer), __ratioDen = (4 :: Integer) };\nmain = do { write (Just (show (((negate r).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((negate r).__ratioDen) :: Integer))) stdout; return () };"),
        "-3/4"
    );
    assert_eq!(
        run("r = Ratio { __ratioNum = (-3 :: Integer), __ratioDen = (4 :: Integer) };\nmain = do { write (Just (show (((signum r).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((signum r).__ratioDen) :: Integer))) stdout; return () };"),
        "-1/1"
    );
    assert_eq!(
        run("r = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (4 :: Integer) };\nmain = do { write (Just (show (((signum r).__ratioNum) :: Integer))) stdout; return () };"),
        "0"
    );
    assert_eq!(
        run("r = Ratio { __ratioNum = (3 :: Integer), __ratioDen = (4 :: Integer) };\nmain = do { write (Just (show (((signum r).__ratioNum) :: Integer))) stdout; return () };"),
        "1"
    );
    // `negate`'s zero is built FROM THE FIELDS (`x.__ratioNum - x.__ratioNum`), so the method
    // is not pinned to an `Integer` field: the same instance serves `Ratio Int`.
    // A `(0 :: Integer)` literal in the body would fail this with "cannot unify
    // value type Int with Integer".
    assert_eq!(
        run("r :: Ratio Int;\nr = Ratio { __ratioNum = 3, __ratioDen = 4 };\nmain = do { write (Just (show (((negate r).__ratioNum) :: Int))) stdout; return () };"),
        "-3"
    );
    // `signum` builds its field through `fromInteger`, and the `let` channel
    // (OD-56, closed) gives it the field's type, so `Ratio Int` answers like
    // GHC: 1, -1 and 0 for a positive, negative and zero numerator.
    for (num, want) in [(3, "1"), (-3, "-1"), (0, "0")] {
        assert_eq!(
            run(&format!(
                "r :: Ratio Int;\nr = Ratio {{ __ratioNum = {num}, __ratioDen = 4 }};\nq = signum r;\n\
                 main = do {{ write (Just (show (q.__ratioNum :: Int))) stdout; return () }};"
            )),
            want,
            "`signum` of a `Ratio Int` with numerator {num}"
        );
    }
}

#[test]
fn rational_is_a_synonym_for_ratio_integer() {
    // `type Rational = Ratio Integer` (Report §9.5). The synonym is
    // transparent: a `Rational`-annotated binding is an ordinary `Ratio Integer`
    // record and its fields project.
    // `Rational` AND `Ratio` are both Prelude declarations, so this test uses
    // private names for the same shape: a synonym is transparent, so a binding
    // annotated with it is an ordinary record whose fields project. The record
    // spelling names its constructor (Haskell 2010 §4.1.2).
    assert_eq!(
        run("data MyRat a = MR { mn :: a, md :: a };\ntype MyRatio = MyRat Integer;\na :: MyRatio;\na = MR { mn = (1 :: Integer), md = (2 :: Integer) };\nmain = do { write (Just (show (a.mn :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (a.md :: Integer))) stdout; return () };"),
        "1/2"
    );
}

#[test]
fn the_polymorphic_head_beats_the_derived_structural_marker() {
    // The load-bearing measurement (spec §1.3b). `derive_eq_ord` gives every
    // COMPARABLE declared type a structural `Eq`/`Ord` marker, and `Ratio` is
    // comparable, so the marker exists. A POLYMORPHIC explicit instance
    // (`Ratio a`) replaces it; a CONCRETE one (`Ratio Integer`) keys a
    // different registry entry and the marker keeps answering `False`.
    //
    // `Ratio Int` proves the head is genuinely polymorphic: the SAME instance
    // serves a field type that is not `Integer`, and still compares by value.
    assert_eq!(
        run("r :: Ratio Int;\nr = Ratio { __ratioNum = 1, __ratioDen = 2 };\ns :: Ratio Int;\ns = Ratio { __ratioNum = 2, __ratioDen = 4 };\nmain = do { write (Just (show (r == s))) stdout; return () };"),
        "True"
    );
    // The structural answer really is different, so the assertion above cannot
    // pass by accident: the two records differ in BOTH fields.
    assert_eq!(
        run("r = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\ns = Ratio { __ratioNum = (2 :: Integer), __ratioDen = (4 :: Integer) };\nmain = do { write (Just (show (r.__ratioNum == s.__ratioNum))) stdout; return () };"),
        "False"
    );
}

#[test]
fn division_normalises_the_sign() {
    // GHC: `(1%2) / ((-3)%4)` is `(-2) % 3` — the sign lives on the numerator
    // AND the pair is in lowest terms. Both halves come from the same
    // `ratio_percent` kernel the bodies call, so this is GHC's own answer.
    assert_eq!(
        run("a = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (-3 :: Integer), __ratioDen = (4 :: Integer) };\nq = a / b;\nmain = do { write (Just (show (q.__ratioNum :: Integer))) stdout; write (Just (show (q.__ratioDen :: Integer))) stdout; return () };"),
        "-23"
    );
    assert_eq!(
        run("a = Ratio { __ratioNum = (-1 :: Integer), __ratioDen = (2 :: Integer) };\nq = recip a;\nmain = do { write (Just (show (q.__ratioNum :: Integer))) stdout; write (Just (show (q.__ratioDen :: Integer))) stdout; return () };"),
        "-21"
    );
    // OD-24/A6 CLOSED: `Integral` exists, so the normalisation kernel is
    // `Integral a =>` and `Ratio Int` division works. GHC 9.10.3 measures
    // `recip (1 % 2) :: Ratio Int` as `2 % 1`, and so does rill now. This
    // assertion used to REQUIRE a loud rejection, pinned as "adding `Integral`
    // is what removes it" — which is exactly what happened.
    assert_eq!(
        run("a :: Ratio Int;\na = Ratio { __ratioNum = 1, __ratioDen = 2 };\nq = recip a;\nmain = do { write (Just (show (q.__ratioNum :: Int))) stdout; write (Just \"/\") stdout; write (Just (show (q.__ratioDen :: Int))) stdout; return () };"),
        "2/1"
    );
    // `Ratio Double` has no `Integral` field, so the normalisation is not
    // available — GHC rejects this with `No instance for Integral Double`
    // (measured), because `Fractional (Ratio a)` carries `Integral a`, and so
    // does rill now.
    let err = match crate::compile_eval::<f32, 256>(
        "module Test where\na :: Ratio Double;\na = Ratio { __ratioNum = 1.0, __ratioDen = 2.0 };\nq = recip a;\nmain = 0.0;",
        "main",
        crate::mode::Mode::Realtime,
    ) {
        Ok(_) => panic!("`recip` at `Ratio Double` must be rejected (GHC rejects it)"),
        Err(e) => e.to_string(),
    };
    assert!(
        err.contains("no instance of `Integral`"),
        "expected a missing-instance error, got: {err}"
    );
    // `negate` does NOT go through the kernel (H2010's `negate` does not
    // re-normalise), so it stays payload-generic and answers at `Ratio Int`.
    assert_eq!(
        run("a :: Ratio Int;\na = Ratio { __ratioNum = 1, __ratioDen = 2 };\nq = negate a;\nmain = do { write (Just (show (q.__ratioNum :: Int))) stdout; write (Just \"/\") stdout; write (Just (show (q.__ratioDen :: Int))) stdout; return () };"),
        "-1/2"
    );
}

#[test]
fn ordering_is_correct_for_a_negative_denominator_input() {
    // The value is 1/2 / (-3/4) = -2/3, so it is BELOW zero. A cross-multiplying
    // `compare` on an unnormalised 4/-6 answers True — the silent wrong answer
    // that sign normalisation removes.
    assert_eq!(
        run("a = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (-3 :: Integer), __ratioDen = (4 :: Integer) };\nq = a / b;\nzero = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (1 :: Integer) };\nmain = do { write (Just (show (q > zero))) stdout; return () };"),
        "False"
    );
}

#[test]
fn a_zero_denominator_faults() {
    // GHC: "Ratio has zero denominator". Both accepted channels are loud (a
    // compile error, or a run-time fault on rill's clean fault channel); what
    // is rejected is a program that RUNS, which is the old `den = 0` answer.
    // The message is asserted, not any failure: an unrelated fault would also
    // stop the program.
    let msg = run_faults("a = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (1 :: Integer) };\nq = recip a;\nmain = do { write (Just (show (q.__ratioDen :: Integer))) stdout; return () };");
    assert!(
        msg.contains("Ratio has zero denominator"),
        "expected the zero-denominator fault, got: {msg}"
    );
    // `(/)` reaches the same fault when the divisor's numerator is zero —
    // `1/2 / 0/1` is GHC's `Ratio has zero denominator` too, not `4/0`.
    let msg = run_faults("a = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (1 :: Integer) };\nq = a / b;\nmain = do { write (Just (show (q.__ratioDen :: Integer))) stdout; return () };");
    assert!(
        msg.contains("Ratio has zero denominator"),
        "expected the zero-denominator fault from `/`, got: {msg}"
    );
}

#[test]
fn a_user_error_definition_shadows_the_prelude_error() {
    // `error` is Prelude §9.1's ordinary, SHADOWABLE binding — a user program
    // that defines its own `error` must get its own function, not a fault.
    // This is the control that keeps the builtin from behaving like a keyword.
    //
    // Note the Ratio fault does NOT depend on this name any more: the instance
    // bodies spell their bottom `__fault` (the prelude-internal reserved
    // spelling, resolved before any definition-site arm), so shadowing `error`
    // is safe — see `a_user_error_does_not_hijack_the_ratio_fault`.
    assert_eq!(
        run("error x = x + 1.0;\nmain = do { write (Just (show ((error 1.0) :: Double))) stdout; return () };"),
        "2.0"
    );
    // A non-String message is a type error, not an ignored argument.
    rejects_with("main = error 1.0;", "`error` expects a String message");
}

#[test]
fn a_user_error_does_not_hijack_the_ratio_fault() {
    // The Ratio instance's bottom must not be reachable through a shadowable
    // name: `recip (0/1)` has to fault even when the program defines `error`.
    // MEASURED before the fix: `q` was `7/1` — the instance body's `error` was
    // inlined BY NAME and the user's binding answered it. `run_faults` accepts
    // either loud channel but rejects "the program ran", so a `7/1` answer
    // panics; the message check additionally rules out an unrelated failure.
    let msg = run_faults("error x = Ratio { __ratioNum = (7 :: Integer), __ratioDen = (1 :: Integer) };\na = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (1 :: Integer) };\nq = recip a;\nmain = do { write (Just (show (q.__ratioNum :: Integer))) stdout; return () };");
    assert!(
        msg.contains("Ratio has zero denominator"),
        "the Ratio zero-denominator fault must survive a user `error`, got: {msg}"
    );
}

#[test]
fn the_internal_bottom_cannot_be_shadowed_by_a_user_binding() {
    // `__fault` is the PRELUDE's internal bottom, compared by exact spelling at
    // the FIRST arm of application lowering. A user definition of that name must
    // not intercept it: if the arm ever moves after the definition-site arms,
    // this program stops faulting and reports a type error instead.
    //
    // The user binding carries a CONFLICTING signature on purpose — that is the
    // shape a lookup-based (rather than ordering-based) guard would honour.
    let msg = run_faults("__fault :: Int -> Int;\n__fault x = x;\na = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (1 :: Integer) };\nq = recip a;\nmain = do { write (Just (show (q.__ratioDen :: Integer))) stdout; return () };");
    assert!(
        msg.contains("Ratio has zero denominator"),
        "a user `__fault` must not intercept the Ratio zero-denominator fault, got: {msg}"
    );
}

#[test]
fn a_lambda_parameter_named_error_is_captured() {
    // H2010: a parameter shadows a Prelude name, including inside a nested
    // lambda. This compiled before `error` became a special form and must keep
    // compiling. MEASURED before the fix: "`error` expects a String message,
    // got Double" — the special form ran before the capture set was consulted.
    assert_eq!(
        run("f error = \\y -> error y;\ninc x = x + 1.0;\nmain = do { write (Just (show (((f inc) 1.0) :: Double))) stdout; return () };"),
        "2.0"
    );
}

// --- `gcd`, `%`, `numerator` and `denominator` (Data.Ratio's surface) ------
//
// Task 4. `%` is a real operator now (`infixl 7`, the Report's precedence for
// `Data.Ratio.%`), `gcd` is a builtin at `Integer`, and `numerator`/
// `denominator` are ordinary PRELUDE field projections — NOT builtins, because
// a builtin beside `.__ratioNum` would be a second mechanism for reading a field.

#[test]
fn gcd_is_an_arbitrary_precision_integer_gcd() {
    // GHC: `gcd 12 18` is 6, and `gcd` of a negative pair is NON-NEGATIVE
    // (`gcd (-4) 6` is 2) — the sign is a property of the algorithm, not of
    // the inputs.
    assert_eq!(
        run("main = do { write (Just (show (gcd (12 :: Integer) (18 :: Integer)))) stdout; return () };"),
        "6"
    );
    assert_eq!(
        run("main = do { write (Just (show (gcd ((0 :: Integer) - 4) (6 :: Integer)))) stdout; return () };"),
        "2"
    );
    assert_eq!(
        run("main = do { write (Just (show (gcd (0 :: Integer) (0 :: Integer)))) stdout; return () };"),
        "0"
    );
    // Both-negative and mixed-sign pairs are non-negative too, and the parity
    // cases are where a hand-rolled binary GCD usually breaks: `gcd 48 18` (both
    // even, common factor of two), `gcd 17 5` (both odd), `gcd 0 7` / `gcd 7 0`
    // (one zero), `gcd (-12) (-18)` (both negative).
    assert_eq!(
        run("main = do { write (Just (show (gcd (48 :: Integer) (18 :: Integer)))) stdout; write (Just (show (gcd (17 :: Integer) (5 :: Integer)))) stdout; write (Just (show (gcd (0 :: Integer) (7 :: Integer)))) stdout; write (Just (show (gcd (7 :: Integer) (0 :: Integer)))) stdout; write (Just (show (gcd ((0 :: Integer) - 12) ((0 :: Integer) - 18)))) stdout; return () };"),
        "61776"
    );
    // The kernel works on `BigInt`, so a gcd far outside `i64` is exact.
    // GHC: `gcd 123456789012345678901234567890 98765432109876543210987654321`
    // is `900000000090000000009`.
    assert_eq!(
        run("main = do { write (Just (show (gcd (123456789012345678901234567890 :: Integer) (98765432109876543210987654321 :: Integer)))) stdout; return () };"),
        "900000000090000000009"
    );
}

#[test]
fn gcd_is_an_ordinary_shadowable_prelude_binding() {
    // H2010 Prelude §6.4.2: `gcd` is a function, not a keyword, so a program
    // may define its own — exactly like `error`. The public `gcd` is therefore
    // a PRELUDE DEFINITION over the reserved `__gcd` kernel, not a builtin (a
    // builtin would have reserved the spelling, which H2010 does not allow).
    assert_eq!(
        run("import Prelude hiding (gcd);\ngcd a b = (99 :: Integer);\nmain = do { write (Just (show (gcd (4 :: Integer) (6 :: Integer)))) stdout; return () };"),
        "99"
    );
    assert_eq!(
        run("import Prelude hiding (gcd);\ngcd a b = (99 :: Integer);\nf x = gcd x (6 :: Integer);\nmain = do { write (Just (show (f (4 :: Integer)))) stdout; return () };"),
        "99"
    );
    // The kernel is NOT shadowable: it is spelled `__gcd` and resolved by
    // reserved spelling ahead of every definition-site arm, so the Prelude's
    // own `gcd` definition still answers 2. (Without that ordering the kernel
    // was a plain name and MEASURED `gcd 4 6` answered 99.)
    assert_eq!(
        run("__gcd a b = (99 :: Integer);\nmain = do { write (Just (show (gcd (4 :: Integer) (6 :: Integer)))) stdout; return () };"),
        "2"
    );
}

#[test]
fn percent_normalizes() {
    // GHC: numerator (3 % 6) is 1, denominator is 2.
    assert_eq!(
        run("r = 3 % 6;\nmain = do { write (Just (show ((numerator r) :: Integer))) stdout; return () };"),
        "1"
    );
    assert_eq!(
        run("r = 3 % 6;\nmain = do { write (Just (show ((denominator r) :: Integer))) stdout; return () };"),
        "2"
    );
}

#[test]
fn the_sign_lives_on_the_numerator() {
    // GHC: `1 % (-2)` prints as `(-1) % 2`.
    assert_eq!(
        run("r = (1 :: Integer) % (-2);\nmain = do { write (Just (show ((numerator r) :: Integer))) stdout; write (Just (show ((denominator r) :: Integer))) stdout; return () };"),
        "-12"
    );
}

#[test]
fn numerator_and_denominator_are_field_projections() {
    // They read the fields, they do not normalise: a hand-written unreduced
    // record reports its fields as written. This is what makes them
    // projections rather than a second construction mechanism, and it is why
    // the ARITHMETIC bodies must reduce for their answers to match GHC.
    assert_eq!(
        run("r = Ratio { __ratioNum = (6 :: Integer), __ratioDen = (8 :: Integer) };\nmain = do { write (Just (show ((numerator r) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator r) :: Integer))) stdout; return () };"),
        "6/8"
    );
}

#[test]
fn percent_is_a_fixity_table_operator() {
    // `infixl 7` (Data.Ratio). Precedence is pinned against the COMPARISON
    // level (4): `%` binds tighter, so this parses as `(1%2) == (2%4)` and
    // answers True. Were `%` looser, the parse would be `1 % (2 == 2) % 4` — a
    // type error, not a True.
    assert_eq!(
        run("main = do { write (Just (show ((1 :: Integer) % 2 == 2 % 4))) stdout; return () };"),
        "True"
    );
    // ... and against the ADDITIVE level (6): `1 % 2 + 1 % 2` is
    // `(1%2) + (1%2)` = `1 % 1`. A looser `%` would parse
    // `1 % (2 + 1) % 2`, a type error — so the value changes with the level.
    assert_eq!(
        run("main = do { write (Just (show (numerator ((1 :: Integer) % 2 + 1 % 2)))) stdout; write (Just \"/\") stdout; write (Just (show (denominator ((1 :: Integer) % 2 + 1 % 2)))) stdout; return () };"),
        "1/1"
    );
    // ... and it is NOT looser than `*` either: `2 * 1 % 4` is `(2*1) % 4` =
    // `2 % 4` = `1 % 2`. Under a `%` TIGHTER than `*` that would be
    // `2 * (1 % 4)`, a type error.
    assert_eq!(
        run("main = do { write (Just (show (numerator (2 * (1 :: Integer) % 4)))) stdout; write (Just \"/\") stdout; write (Just (show (denominator (2 * (1 :: Integer) % 4)))) stdout; return () };"),
        "1/2"
    );
    // Associativity at `%`'s OWN level is not observable: both readings of
    // `a % b % c` are type errors, because `%`'s operands are `Integral` and a
    // `Ratio` is not. `infixl 7` is therefore recorded in the fixity table (and
    // here) rather than pinned by a program.
    rejects_with(
        "q :: Ratio Integer;\nq = (12 :: Integer) % 8 % 2;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; return () };",
        "no instance of `Integral` for type `Ratio Integer`",
    );
}

/// A bottom payload reaches a PROJECTION through a lazy application: the
/// argument register holds no value, so the thunk's env record must still keep
/// its slot. Measured regression pin — WITHOUT the `ValueCallLazy` fix the env
/// lost the argument (0 fields for a fragment taking 1) and the
/// `run_call` env-split assert fires: "lazy call env has 0 field(s) but the
/// fragment takes 1 argument(s)". In release the split is arithmetic, so the
/// same truncation silently shifts `[captures…, arguments…]` instead of
/// faulting — which is why this must be caught in debug.
#[test]
fn a_bottom_payload_keeps_its_env_slot() {
    let msg = run_faults(
        "q = (1 :: Integer) % 0;\n\
         main = do { write (Just (show ((numerator q) :: Integer))) stdout; return () };",
    );
    assert!(
        msg.contains("Ratio has zero denominator"),
        "the fault must survive the projection; got: {msg}"
    );
}

#[test]
fn a_zero_denominator_percent_faults() {
    // GHC: `1 % 0` is "Ratio has zero denominator". rill's own partial
    // operations spell that bottom `__fault`, which a user `error` cannot
    // hijack — so the message must survive a shadowing `error` as well.
    let msg = run_faults("q = (1 :: Integer) % 0;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; return () };");
    assert!(
        msg.contains("Ratio has zero denominator"),
        "expected the zero-denominator fault from `%`, got: {msg}"
    );
    let msg = run_faults("error x = (7 :: Integer);\nq = (1 :: Integer) % 0;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; return () };");
    assert!(
        msg.contains("Ratio has zero denominator"),
        "the `%` zero-denominator fault must survive a user `error`, got: {msg}"
    );
}

#[test]
fn arithmetic_results_are_in_lowest_terms() {
    // GHC: `(1%2) / ((-3)%4)` is `(-2) % 3`.
    assert_eq!(
        run("a = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (-3 :: Integer), __ratioDen = (4 :: Integer) };\nq = a / b;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; write (Just (show ((denominator q) :: Integer))) stdout; return () };"),
        "-23"
    );
    // GHC: `numerator (1%2 + 1%2)` is 1, denominator 1.
    assert_eq!(
        run("a = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nq = a + a;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; write (Just (show ((denominator q) :: Integer))) stdout; return () };"),
        "11"
    );
    // `recip` reduces too: `recip (6%8)` is `4 % 3` (GHC), not `8 % 6`.
    assert_eq!(
        run("q = recip (Ratio { __ratioNum = (6 :: Integer), __ratioDen = (8 :: Integer) });\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator q) :: Integer))) stdout; return () };"),
        "4/3"
    );
    // ... and so do `-` and `*`: `3/6 - 1/6` is `1 % 3` (GHC), `2/3 * 3/4` is
    // `1 % 2`.
    assert_eq!(
        run("a = Ratio { __ratioNum = (3 :: Integer), __ratioDen = (6 :: Integer) };\nb = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (6 :: Integer) };\nq = a - b;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator q) :: Integer))) stdout; return () };"),
        "1/3"
    );
    assert_eq!(
        run("a = Ratio { __ratioNum = (2 :: Integer), __ratioDen = (3 :: Integer) };\nb = Ratio { __ratioNum = (3 :: Integer), __ratioDen = (4 :: Integer) };\nq = a * b;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator q) :: Integer))) stdout; return () };"),
        "1/2"
    );
}

#[test]
fn a_user_percent_cannot_hijack_the_arithmetic_normalisation() {
    // The instance bodies reduce through the PRELUDE-INTERNAL `__ratio_percent`
    // kernel, not through the surface `%`. That is load-bearing for the same
    // reason Task 3's `__fault` is: an instance body is inlined BY NAME, so if
    // the bodies called `%`, a program's own definition would answer them.
    // MEASURED with the surface spelling: `a / b` answered `7/1`.
    assert_eq!(
        run("import Prelude hiding ((%));\n(%) a b = Ratio { __ratioNum = (7 :: Integer), __ratioDen = (1 :: Integer) };\na = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (3 :: Integer), __ratioDen = (4 :: Integer) };\nq = a / b;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator q) :: Integer))) stdout; return () };"),
        "2/3"
    );
    // ... and the zero-denominator fault still faults under that shadow, so the
    // bottom is not reachable through the operator either.
    let msg = run_faults("import Prelude hiding ((%));\n(%) a b = Ratio { __ratioNum = (7 :: Integer), __ratioDen = (1 :: Integer) };\na = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (1 :: Integer) };\nq = recip a;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; return () };");
    assert!(
        msg.contains("Ratio has zero denominator"),
        "the reduction kernel must not be reachable through a user `%`, got: {msg}"
    );
    // A PROGRAM'S OWN `__ratio_percent` IS ITS OWN BINDING (§5.5.2), so a
    // direct call answers the program's `7`. What it must NOT do is change what
    // the PRELUDE's `a / b` computes — and it does not: the assertion below
    // still yields `2/3`, because the Prelude's body resolves
    // `Compiler.__ratio_percent`, a different entity.
    //
    // This replaces an earlier reading in which the spelling was globally
    // reserved and a program's own call reached the kernel (`1`, not `7`). With
    // the kernel vocabulary rebuilt as ordinary `Compiler` declarations, the
    // protection is modular visibility, and the spelling is a normal name in
    // the module that declares it.
    assert_eq!(
        run("__ratio_percent a b = Ratio { __ratioNum = (7 :: Integer), __ratioDen = (1 :: Integer) };\nf x y = __ratio_percent x y;\nj = f (1 :: Integer) (2 :: Integer);\nmain = do { write (Just (show ((numerator j) :: Integer))) stdout; return () };"),
        "7"
    );
    assert_eq!(
        run("__ratio_percent a b = Ratio { __ratioNum = (7 :: Integer), __ratioDen = (1 :: Integer) };\na = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (2 :: Integer) };\nb = Ratio { __ratioNum = (3 :: Integer), __ratioDen = (4 :: Integer) };\nq = a / b;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator q) :: Integer))) stdout; return () };"),
        "2/3"
    );
    // The SURFACE `%` is a shadowable Prelude binding too (H2010: `(%)` is a
    // function, not a keyword), so a program's own `(%)` DOES replace what
    // `3 % 6` means — while still not reaching the arithmetic above.
    assert_eq!(
        run("import Prelude hiding ((%));\n(%) a b = Ratio { __ratioNum = (7 :: Integer), __ratioDen = (1 :: Integer) };\nq = (3 :: Integer) % (6 :: Integer);\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; return () };"),
        "7"
    );
}

#[test]
fn percent_and_gcd_reject_a_non_integer_payload() {
    // `%` is `Integer -> Integer -> Ratio Integer` and `gcd` is
    // `Integer -> Integer -> Integer`, because rill has no `Integral` class
    // (design A6 / A4, OD-24). The narrowing is a RECORDED OPEN DEFECT, not a
    // settled behaviour — so a call at another payload is a loud rejection,
    // never a silent `f64` computation. Both names are ordinary Prelude
    // DEFINITIONS, so the diagnostic is the shared call-checking one, naming
    // the offending argument and both types.
    // GHC 9.10.3 (measured): `gcd 1.0 2.0 :: Integer` is
    //
    //     No instance for 'Fractional Integer'
    //     arising from the literal '1.0'
    //     In the first argument of 'gcd', namely '1.0'
    //
    // — the DECIMAL literal pins `a` to `Integer` through `gcd :: Integral a =>
    // a -> a -> a`, and `Integer` has no `Fractional` instance, so the literal
    // itself is rejected before any `Integral` question is asked. rill reports
    // the same thing at the same place.
    rejects_with(
        "main = do { write (Just (show ((gcd 1.0 2.0) :: Integer))) stdout; return () };",
        "no instance of `Fractional` for type `Integer`",
    );
    rejects_with(
        "main = do { write (Just (show ((numerator (1.0 % 2.0)) :: Integer))) stdout; return () };",
        "no instance of `Fractional` for type `Integer`",
    );
    // GHC accepts `Ratio Int` arithmetic (`Integral Int` holds there) and
    // rejects `Ratio Double` (`No instance for 'Integral Double'`). rill
    // rejects BOTH, because the kernel is `Integer`-only — that is the A6 cost,
    // and it is loud in both directions rather than silently unreduced.
    // `Ratio Int` arithmetic WORKS now: `%` and the normalisation are
    // `Integral a =>`, so an `Int` field is accepted. GHC accepts it too.
    assert_eq!(
        run("r :: Ratio Int;\nr = 1 % 2;\nq = r + r;\nmain = do { write (Just (show ((numerator q) :: Int))) stdout; return () };"),
        "1"
    );
}

#[test]
fn a_fractional_literal_in_a_ratio_position_is_an_exact_rational() {
    // Report §6.4.1: a fractional literal denotes `fromRational (r :: Rational)`
    // — the value the digits spell EXACTLY — and `Fractional (Ratio a)`'s
    // `fromRational r = r` is the identity, so a `Ratio` position holds `num :%
    // den` in lowest terms. Every pair below is GHC 9.10.3's, measured with
    // `numerator`/`denominator`.
    let pair = |src: &str| {
        let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
            src,
            crate::WorldConfig {
                ffi: Some(ForeignRegistry::new()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
        prog.run()
            .unwrap_or_else(|e| panic!("`{src}` must run: {e:?}"));
        (prog.stdout()[0].clone(), prog.stdout()[2].clone())
    };
    for (literal, numerator, denominator) in [
        ("2.0", "2", "1"),
        ("0.5", "1", "2"),
        ("0.1", "1", "10"),
        ("3.0", "3", "1"),
    ] {
        let src = format!(
            "x :: Ratio Integer;\nx = {literal};\nmain = do {{ write (Just (show ((numerator x) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator x) :: Integer))) stdout; return () }};"
        );
        assert_eq!(
            pair(&src),
            (numerator.to_string(), denominator.to_string()),
            "`{literal} :: Ratio Integer`"
        );
    }
    // The exact payload is what makes `0.1` reach `1/10` rather than a rounded
    // `Double`'s field: the conversion happens on the rational, not on `f64`.
    // A `Double` position is unaffected.
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        "x :: Double;\nx = 0.1;\nmain = do { write (Just (show (x :: Double))) stdout; return () };",
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("a `Double` literal still compiles");
    prog.run().expect("a `Double` literal still runs");
    assert_eq!(prog.stdout(), vec!["0.1".to_string()]);
}

#[test]
fn from_integer_is_a_num_method_now() {
    // `Num (Ratio a)` DOES supply `fromInteger` now that `Integral` exists: the
    // body builds `n/1` through the normalisation, and the Prelude's signature
    // is `fromInteger : Integer -> a`, so the argument is the exact `Integer`
    // (Report §6.4.1). GHC 9.10.3 measures `fromInteger 2 :: Ratio Integer` as
    // `2 % 1`.
    assert_eq!(
        run("y :: Ratio Integer;\ny = fromInteger 2;\nmain = do { write (Just (show (y.__ratioNum :: Integer))) stdout; return () };"),
        "2"
    );
    // The inferred-position form reaches the same instance.
    assert_eq!(
        run("main = do { write (Just (show (((fromInteger 2).__ratioNum) :: Integer))) stdout; return () };"),
        "2"
    );
    // `fromRational` at `Ratio` answers the identity: Report §6.4.1's literal IS
    // a `Rational`, so `Fractional (Ratio a)`'s `fromRational r = r` takes the
    // value as it stands and GHC measures `2 % 1` here.
    assert_eq!(
        run("main = do { write (Just (show (((fromRational 2.0).__ratioNum) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show (((fromRational 2.0).__ratioDen) :: Integer))) stdout; return () };"),
        "2/1"
    );
}

#[test]
fn a_signed_user_kernel_spelling_cannot_change_gcd() {
    // The signed user definition is the shape `reduce` β-reduced before the node
    // existed, and the shape that made the `infer`/`lower` spelling comparisons
    // resolve against the user's body. Three operand pairs, so an answer that
    // coincides with a small literal cannot pass by luck.
    //
    // GHC has no `__gcd`; the Prelude's `gcd` answers these.
    assert_eq!(
        run("__gcd :: Integer -> Integer -> Integer;\n__gcd a b = 99;\nmain = do { write (Just (show (gcd (12 :: Integer) (18 :: Integer)))) stdout; return () };"),
        "6"
    );
    assert_eq!(
        run("__gcd :: Integer -> Integer -> Integer;\n__gcd a b = 99;\nmain = do { write (Just (show (gcd (144 :: Integer) (60 :: Integer)))) stdout; return () };"),
        "12"
    );
    assert_eq!(
        run("__gcd :: Integer -> Integer -> Integer;\n__gcd a b = 99;\nmain = do { write (Just (show (gcd (0 :: Integer) (7 :: Integer)))) stdout; return () };"),
        "7"
    );
    // The kernel reached from INSIDE a definition body must also be the kernel,
    // not the user's function — otherwise the Prelude's own `gcd` definition
    // would compute against the user's body.
    assert_eq!(
        run("__gcd :: Integer -> Integer -> Integer;\n__gcd a b = 99;\nf x y = gcd x y;\nmain = do { write (Just (show (f (12 :: Integer) (18 :: Integer)))) stdout; return () };"),
        "6"
    );
}

#[test]
fn a_signed_user_ratio_percent_spelling_cannot_change_the_normalisation() {
    // The same attack against the OTHER integer kernel. `3 % 6` must still be
    // `1/2`: the signature makes the user `__ratio_percent` β-reducible, so a
    // name-based guard let `7/1` through. MEASURED before the node existed:
    // this program printed 7.
    assert_eq!(
        run("__ratio_percent :: Integer -> Integer -> Ratio Integer;\n__ratio_percent a b = Ratio { __ratioNum = 7, __ratioDen = 1 };\nmain = do { write (Just (show (numerator ((3 :: Integer) % (6 :: Integer))))) stdout; write (Just \"/\") stdout; write (Just (show (denominator ((3 :: Integer) % (6 :: Integer))))) stdout; return () };"),
        "1/2"
    );
    // ... and the ARITHMETIC bodies must not have been rewritten to the user's
    // kernel either: `1/6 + 1/6` is `1/3` in GHC.
    assert_eq!(
        run("__ratio_percent :: Integer -> Integer -> Ratio Integer;\n__ratio_percent a b = Ratio { __ratioNum = 7, __ratioDen = 1 };\na = Ratio { __ratioNum = (1 :: Integer), __ratioDen = (6 :: Integer) };\nq = a + a;\nmain = do { write (Just (show ((numerator q) :: Integer))) stdout; write (Just \"/\") stdout; write (Just (show ((denominator q) :: Integer))) stdout; return () };"),
        "1/3"
    );
}

#[test]
fn a_signed_user_fault_spelling_cannot_replace_the_language_bottom() {
    // `__fault` has the same shape and therefore the same hole, so it is pinned
    // under the same attack. The signed user binding must not replace the
    // language's own bottom: `recip (0/1)` still faults with GHC's message.
    //
    // SCOPE OF THIS TEST (fix round 2): it pins the NODE PATH only. The PRELUDE
    // no longer contains a `__fault` call SITE — the Ratio fault is emitted
    // inline by lowering — so nothing here exercises a kernel node reached from
    // prelude source. What it does pin is that the `__fault` NODE built by
    // `parser::curry_expr` from the program's own spelling is the language's
    // bottom, and that a signed user definition of that spelling cannot be
    // substituted into the `Ratio` instance body.
    //
    // MEASURED before the node existed: `recip (0/1)` compiled against the
    // user's `__fault`, whose body was β-reduced into the instance body.
    let msg = run_faults("__fault :: String -> Integer;\n__fault x = 99;\na = Ratio { __ratioNum = (0 :: Integer), __ratioDen = (1 :: Integer) };\nq = recip a;\nmain = do { write (Just (show (q.__ratioDen :: Integer))) stdout; return () };");
    assert!(
        msg.contains("Ratio has zero denominator"),
        "a SIGNED user `__fault` must not intercept the Ratio zero-denominator fault, got: {msg}"
    );
    // A PROGRAM'S OWN CALL IS ITS OWN BINDING. The spelling is not magical:
    // §5.5.2 makes `Main.__fault` a different entity from `Compiler.__fault`,
    // and this module names its own, so `__fault "boom"` is the program's
    // `99` — NOT the language's bottom.
    //
    // MEASURED against GHC 9.10.3 for the equivalent shape: a module-level
    // definition shadows anything an imported module exports under the same
    // name, and naming the local one needs no qualification.
    //
    // What the PREVIOUS paragraph's attack still cannot do is reach the
    // PRELUDE's bottom: the case above shows `recip (0/1)` still faults with
    // GHC's message. So the protection is MODULAR VISIBILITY (§5.5.2), not a
    // reservation of the spelling — which is what lets the whole kernel
    // vocabulary be ordinary `Compiler` declarations.
    assert_eq!(
        run("__fault :: String -> Integer;\n__fault x = 99;\nmain = do { write (Just (show ((__fault \"boom\") :: Integer))) stdout; return () };"),
        "99"
    );
}

#[test]
fn percent_sections_parse_and_apply() {
    // Haskell 2010 §3.5: `(% 2)` is `\x -> x % 2` (a RIGHT section) and
    // `(2 %)` is `\x -> 2 % x` (a LEFT section). Both are valid surface
    // syntax, and GHC accepts both.
    //
    // MEASURED at HEAD: both PANICKED the compiler with
    // `panicked at parser.rs: "a bare operator name always maps to an InfixOp"`.
    // `bare_operator_name` had learned `Tok::Percent` (`(% 2)` and `(2 %)` were
    // therefore RECOGNISED as sections) while `infix_op_from_name` had not, so a
    // valid program reached an `expect` the table could not satisfy. At base
    // both were a clean parse error, so this was a NEW user-reachable panic.
    //
    // Expected values are GHC's, checked with `runghc`, not assumed:
    //     > numerator ((% 2) 3)      -- 3
    //     > denominator ((% 2) 3)    -- 2
    //     > numerator ((2 %) 3)      -- 2
    //     > denominator ((2 %) 3)    -- 3
    // i.e. `(% 2) 3` is `3 % 2` = 3/2 and `(2 %) 3` is `2 % 3` = 2/3.
    assert_eq!(
        run("main = do { write (Just (show ((numerator ((% 2) 3)) :: Integer))) stdout; return () };"),
        "3"
    );
    assert_eq!(
        run("main = do { write (Just (show ((denominator ((% 2) 3)) :: Integer))) stdout; return () };"),
        "2"
    );
    assert_eq!(
        run("main = do { write (Just (show ((numerator ((2 %) 3)) :: Integer))) stdout; return () };"),
        "2"
    );
    assert_eq!(
        run("main = do { write (Just (show ((denominator ((2 %) 3)) :: Integer))) stdout; return () };"),
        "3"
    );
    // The two sections are DIFFERENT functions: `(% 2) 3` is 3/2 and `(2 %) 3`
    // is 2/3, so a fix that made both sides of the section the same value would
    // fail here even though both single assertions above could pass.
    assert_eq!(
        run("main = do { write (Just (show ((numerator ((% 2) 3) - numerator ((2 %) 3)) :: Integer))) stdout; return () };"),
        "1"
    );
}

#[test]
fn every_bare_operator_name_a_section_can_name_has_an_infix_op() {
    // The panic in `percent_sections_parse_and_apply` was a TABLE DISAGREEMENT:
    // `bare_operator_name` (which decides what a section may name) and
    // `infix_op_from_name` (which maps that name to an operator) must accept
    // exactly the same set, or a recognised section reaches an `expect`.
    //
    // This pins the second operator the tables disagreed about so the class of
    // defect is covered, not just the instance: `/=` is what `bare_operator_name`
    // returns for `Tok::NotEq` while `infix_op_from_name` spells the same
    // operator `"!="`. Whichever spelling wins must not panic, so both section
    // forms are exercised through the public compile path.
    assert_eq!(
        run("f = (/= 2);\nmain = do { write (Just (show (f 1))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("f = (1 /=);\nmain = do { write (Just (show (f 2))) stdout; return () };"),
        "True"
    );
}

// --- Every expression walker visits a kernel's ARGUMENTS (fix round 2) ------
//
// `Expr::Kernel` has no callee name — that is what makes it interception-proof.
// The cost is that a walker with a `_ => {}` catch-all silently stops at the
// node and never sees its children. Measured at `e16de37`: the `let`-bound
// helper below was dropped by `reduce`'s binding-pruning step ("unknown `g` in
// value lowering") while the `where` spelling of the same program survived.
//
// The walkers that visit expression children are `lower::collect_decl_ref_names`
// — which ALSO backs `lower::compute_recursive_locals` and
// `lower::body_carries_class_demand` — and `infer::collect_ref_names` (the
// complete-mode recursion re-rate). Every test here uses a binding reachable
// ONLY from inside a kernel argument, so a walker that stops at the node
// answers wrong.
//
// Two of the four have NO public-surface discriminator, measured, and are
// pinned by a unit test beside the walker instead of a golden value:
//
// - `lower::compute_recursive_locals`: every program whose only path to a local
//   self-reference runs through a kernel argument fails EARLIER, in inference,
//   for unrelated `Int`/`Integer` reasons (a local `f n = case n == 0 of …`
//   gets a `Double` λ-parameter, so `gcd (f …)` is an OD-24 type error). The
//   cycle detection never runs on a shape that would expose it.
//   → `lower::tests::compute_recursive_locals_sees_a_kernel_argument`
// - `infer::collect_ref_names`: a mutual-recursion partner reachable only
//   through a kernel argument compiles and runs IDENTICALLY with and without
//   the arm (verified by mutation over the whole suite plus 20 hand-built
//   partner shapes) — the re-rate's effect is masked by later instantiation.
//   → `types::infer::tests::collect_ref_names_walks_a_kernel_arguments`

#[test]
fn a_let_bound_helper_used_only_inside_a_kernel_argument_survives() {
    // `gcd`'s argument is an `Expr::Kernel` node; a walker that ignores the
    // node's children thinks `g` is unreferenced and `reduce` drops the binding.
    // GHC: 6.
    assert_eq!(
        run("main = let { g x = (12 :: Integer); } in do { write (Just (show (gcd (g 0) (18 :: Integer)))) stdout; return () };"),
        "6"
    );
}

#[test]
fn a_where_bound_helper_used_only_inside_a_kernel_argument_survives() {
    // The same program in `where` spelling. This one happened to survive at
    // `e16de37`, which is why it is pinned BESIDE the `let` form: the two
    // spellings must not disagree.
    assert_eq!(
        run("f x = gcd (g x) (18 :: Integer);\ng y = (12 :: Integer);\nmain = do { write (Just (show ((f 0) :: Integer))) stdout; return () };"),
        "6"
    );
}

#[test]
fn a_class_method_demand_inside_a_kernel_argument_is_seen_and_discharged() {
    // `body_carries_class_demand` decides whether a signature-less curried def
    // needs per-call-site specialization. The `Ix` demand below (`a ! i`)
    // lives ONLY in `gcd`'s argument, so the walker MUST see it: a walk that
    // stops at the kernel argument would lower the body as an ordinary value
    // and die in the `Ix` dispatch with an opaque missing-default message.
    //
    // The verdict is NOT a rejection, and the earlier expectation of one was
    // wrong: `gcd` contributes `Integral`, a NUMERIC class, so this call has a
    // default and GHC 9.10.3 accepts it —
    //
    //   at :: forall {i}. Ix i => Array i Integer -> i -> Integer
    //   g  :: Array Integer Integer -> Integer -> Integer
    //   main = print (g (listArray (0,2) [8,8,3 :: Integer]) 1)   →  8
    //
    // (measured: accepted, and prints 8). The demand on `i` is discharged by
    // defaulting it to `Integer`, then `Ix Integer` holds.
    assert_eq!(
        run(
            // The array surface lives in `Data.Array` (Haskell 2010 §14): `!` and
            // `listArray` are not Prelude names, and without the import the
            // program is `unknown identifier '!'` before any `Ix` question can
            // be asked.
            "import Data.Array;\nat a i = gcd (a ! i) (16 :: Integer);\ng = at;\n\
             main = do { write (Just (show (g (listArray ((0, 2)) [(8 :: Integer), (8 :: Integer), (3 :: Integer)]) 1))) stdout; return () };"
        ),
        "8",
        "the Ix demand inside `gcd`'s argument must be seen and discharged at the call site"
    );
}
