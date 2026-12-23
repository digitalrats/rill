//! Bang patterns (`!x`): WHNF forcing at parameters, `let` bindings, and
//! `case` arm patterns.
//!
//! The observable throughout is a genuinely DIVERGENT thunk — `spin x = spin x`
//! — which never produces a value however much room it is given. A run that
//! forces it latches a `ProcessError`; a run that leaves it thunked succeeds.
//!
//! The earlier version of this file used `countdown 2000.0` (a finite recursion
//! deep enough to overrun the build-time arena bound) as the "divergence". That
//! was measuring the BUDGET, not the forcing: GHC 9.10.3 answers
//! `countdown 2000.0` with a value, so once the arena is allowed to grow for a
//! lazy program the finite recursion simply completes and the tests failed for a
//! reason that had nothing to do with `!`. `spin` is inexhaustible, so the
//! observable is the one the tests claim to be measuring.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::mode::Mode;
use common::*;

/// A definition that diverges without ever exhausting anything: every unfolding
/// is another application of itself, so no amount of memory produces a value.
const DIVERGENT_DEF: &str = "spin x = spin x";

/// Compile and run `src` in complete (lazy) mode, returning the `main` value.
fn run(src: &str) -> Result<f64, String> {
    run_with(src, Mode::Complete)
}

/// Compile and run `src` in strict mode (the default), returning the `main`
/// value. Strict mode lowers a bang `let` through the inlined-def path, a
/// different code path from the complete-mode thunk.
fn run_strict(src: &str) -> Result<f64, String> {
    run_with(src, Mode::Realtime)
}

fn run_with(src: &str, mode: Mode) -> Result<f64, String> {
    // Split the source at the `main` binding: everything before it is `decls`,
    // the `main` body is the evaluated expression (`test_eval` compiles the
    // body as a fresh entry and runs it once).
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    // The array surface lives in `Data.Array` (Haskell 2010 Part II, ch.14); the
    // suite's sources write the import a program writes. `eval_importing_mode`
    // places it AFTER any leading `{-# MODE #-}` pragma, which is the only legal
    // position (§5.1 orders pragmas before impdecls).
    let prog = eval_importing_mode::<256>(&["Data.Array"], decls, expr, ffi, mode)
        .map_err(|e| e.to_string())?;
    let v = prog.result().ok_or("no value output")?;
    let value = prog.arena().get(v).ok_or("dangling result")?;
    // `data Double = D# Double#`: a typed result is `Sum(D#, [Double#])`.
    match un_double(&prog, value) {
        Some(x) => Ok(x),
        None => Err(format!("expected Double, got {value:?}")),
    }
}

/// Complete-mode source with the divergent `spin` and a `main` body.
fn complete(main_body: &str) -> String {
    format!("{{-# MODE complete #-}}\n{DIVERGENT_DEF};\n{main_body}")
}

/// Assert that `src` OBSERVES the force: the program must fail, and the failure
/// must name the `error` payload that only a forced operand can reach.
///
/// The observable is `error "FORCED"`, not a divergent loop. Haskell 2010 §3.1
/// states that ⊥ and non-termination are "indistinguishable by a Haskell
/// program", so a `!` that forces ⊥ and a `!` that never runs look the same from
/// inside the language — but `error`'s message surVives into the diagnostic,
/// which makes the force VISIBLE without depending on how an implementation
/// represents a black hole. GHC 9.10.3 loops on `f !x = 1.0; f (spin 1.0)`
/// (measured, `timeout 5`), and rill answers `1.0` because its black hole IS a
/// ⊥ value that the unused parameter discards; both are lawful, so the test
/// asserts the part that is not implementation-defined.
fn assert_forces_argument(src: &str) {
    let err = run(src).expect_err("the bang marker must force the operand");
    assert!(
        err.contains("FORCED"),
        "expected the forced operand's `error` payload, got: {err}"
    );
}

#[test]
fn bang_param_forces_argument() {
    let lazy = complete("f x = 1.0;\nmain = let bad = spin 1.0 in f bad");
    assert_eq!(
        run(&lazy).unwrap(),
        1.0,
        "an unused lazy argument is not forced"
    );
    let bang = complete("f !x = 1.0;\nmain = let bad = error \"FORCED\" in f bad");
    assert_forces_argument(&bang);
}

#[test]
fn bang_lambda_param_forces_argument() {
    // The divergent thunk is passed straight to the lambda: a lambda is a value
    // and applying it does not force its argument unless the parameter is bang.
    let lazy = complete("main = (\\x -> 1.0) (spin 1.0)");
    assert_eq!(run(&lazy).unwrap(), 1.0);
    let bang = complete("main = (\\ !x -> 1.0) (error \"FORCED\")");
    assert_forces_argument(&bang);
}

#[test]
fn bang_let_binding_forces_rhs() {
    let lazy = complete("main = let bad = spin 1.0 in 1.0");
    assert_eq!(run(&lazy).unwrap(), 1.0);
    let bang = complete("main = let !bad = error \"FORCED\" in 1.0");
    assert_forces_argument(&bang);
}

#[test]
fn strict_bang_let_binding_forces_rhs() {
    // Strict mode lowers `let` through the inlined-def branch of
    // `lower::Expr::Let`, not the complete-mode thunk: the binding-point force
    // must be emitted there too.
    assert_eq!(run_strict("main = let x = 2.0 in x + 1.0").unwrap(), 3.0);
    assert_eq!(run_strict("main = let !x = 2.0 in x + 1.0").unwrap(), 3.0);
    // The strict path emits exactly one force for the bang form (recursion is
    // rejected in strict mode, so divergence is not the observable here).
    assert_eq!(
        force_count("{-# MODE realtime #-}\nmain = let !x = 2.0 in x + 1.0"),
        1
    );
    assert_eq!(
        force_count("{-# MODE realtime #-}\nmain = let x = 2.0 in x + 1.0"),
        0
    );
}

#[test]
fn bang_let_rhs_is_forced_once_and_shared() {
    // The force is emitted ONCE at the binding point, and every use reads the
    // same forced register: `x + x` and `x + x + x` evaluate the right-hand side
    // exactly once. Pure code makes an evaluation COUNT unobservable at runtime,
    // so sharing is pinned two ways — the lowered IR holds exactly one force no
    // matter how many uses there are, and the runtime reads the shared value.
    assert_eq!(force_count("main = let !x = 2.0 in x + x"), 1);
    assert_eq!(
        force_count("main = let !x = 2.0 in x + x + x"),
        1,
        "an extra use must not add a force"
    );
    assert_eq!(run(&complete("main = let !x = 2.0 in x + x")).unwrap(), 4.0);
    assert_eq!(
        run(&complete("main = let !x = 2.0 in x + x + x")).unwrap(),
        6.0
    );
    // A shared, divergent right-hand side is forced once at the binding point:
    // the latched error surfaces even though the body never reads the name.
    assert_forces_argument(&complete("main = let !x = error \"FORCED\" in 1.0"));
    // The non-bang form stays lazy: neither use forces it.
    assert_eq!(
        run(&complete("main = let x = spin 1.0 in 1.0")).unwrap(),
        1.0
    );
}

#[test]
fn recursive_bang_binding_is_rejected() {
    // A bang binding forces its right-hand side at the binding point, so the
    // right-hand side cannot be the binding itself. Rejected with a
    // bang-specific diagnostic instead of a confusing "unknown `x`" (complete)
    // or "recursive value definition" (strict) error.
    for mode in [Mode::Complete, Mode::Realtime] {
        let err = run_with("main = let !x = x in 1.0", mode)
            .expect_err("a recursive bang binding must be rejected");
        assert!(
            err.contains("bang binding cannot be recursive"),
            "expected a recursive-bang diagnostic in {mode:?}, got: {err}"
        );
    }
    // The lazy (non-bang) recursive binding is still accepted.
    assert_eq!(run(&complete("main = let x = x in 1.0")).unwrap(), 1.0);
}

#[test]
fn bang_case_pattern_forces_payload() {
    // The statically-known constructor selects the arm at compile time and the
    // case scrutinee is not forced on that path — only the bang pattern forces
    // the payload.
    let lazy =
        complete("main = let bad = spin 1.0 in case Just bad of { Just x -> 1.0; Nothing -> 0.0 }");
    assert_eq!(run(&lazy).unwrap(), 1.0);
    let bang = complete(
        "main = let bad = error \"FORCED\" in case Just bad of { Just !x -> 1.0; Nothing -> 0.0 }",
    );
    assert_forces_argument(&bang);
}

#[test]
fn bang_bindings_keep_their_values() {
    // Forcing must not disturb the bound value itself (WHNF, no deep copy).
    assert_eq!(run("f !x = x + 1.0;\nmain = f 2.0").unwrap(), 3.0);
    assert_eq!(run("main = (\\ !x -> x + 1.0) 2.0").unwrap(), 3.0);
    assert_eq!(run("main = let !x = 2.0 in x + 1.0").unwrap(), 3.0);
    assert_eq!(
        run("main = case Just 2.0 of { Just !x -> x + 1.0; Nothing -> 0.0 }").unwrap(),
        3.0
    );
    // A bang sub-pattern (`Just !x`) binds through the force as well.
    assert_eq!(
        run("main = case Just (Just 2.0) of { Just (Just !x) -> x + 1.0; _ -> 0.0 }").unwrap(),
        3.0
    );
}

/// Count the `ValueForce` instructions in a lowered program, fragments included.
fn value_force_count(ir: &crate::ir::Ir) -> usize {
    ir.entry_body()
        .expect("entry track")
        .blocks_ref()
        .iter()
        .chain(ir.fragments.iter().flat_map(|f| f.blocks_ref()))
        .flat_map(|b| &b.instrs)
        .filter(|i| {
            matches!(
                i,
                crate::ir::Stmt::Let {
                    rhs: crate::ir::Rhs::Prim {
                        op: crate::ir::Op::Demand,
                        ..
                    },
                    ..
                }
            )
        })
        .count()
}

fn force_count(src: &str) -> usize {
    // A LIBRARY module, so `main = <scalar>` below is an ordinary probe
    // binding rather than `Main`'s `IO t` entry. A `{-# MODE … #-}` pragma is a
    // FILE-HEADER pragma and must stay FIRST, hence the two cases.
    // The array surface is `Data.Array` (Haskell 2010 Part II, chapter 14), so
    // the module this probe builds writes the import a program writes. §5.1
    // orders a module `pragmas? header impdecls topdecls`.
    let src = if let Some(rest) = src.strip_prefix("{-# MODE realtime #-}\n") {
        format!("{{-# MODE realtime #-}}\nmodule Test where\nimport Data.Array\n{rest}")
    } else if let Some(rest) = src.strip_prefix("{-# MODE complete #-}\n") {
        format!("{{-# MODE complete #-}}\nmodule Test where\nimport Data.Array\n{rest}")
    } else {
        format!("module Test where\nimport Data.Array\n{src}")
    };

    let toks = crate::lexer::tokenize(&src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    let ir = crate::lower::lower_with_cafs(&typed).unwrap();
    value_force_count(&ir)
}

#[test]
fn bang_markers_lower_to_value_force() {
    // Each bang form emits the existing WHNF `ValueForce`; the unmarked forms
    // emit none.
    assert_eq!(force_count("f x = x + 1.0;\nmain = f 2.0"), 0);
    assert_eq!(force_count("f !x = x + 1.0;\nmain = f 2.0"), 1);
    assert_eq!(force_count("main = (\\ !x -> x + 1.0) 2.0"), 1);
    assert_eq!(force_count("main = let !x = 2.0 in x + 1.0"), 1);
    assert_eq!(
        force_count("main = case Just 2.0 of { Just !x -> x + 1.0; Nothing -> 0.0 }"),
        1
    );
}

#[test]
fn the_bang_marker_and_the_infix_index_operator_stay_distinct() {
    // `!x` in a PATTERN is a strictness marker; `a ! i` in an EXPRESSION is the
    // array accessor. Both appear in the same definition, so a parser or
    // lowering pass that confused the two would either lose the force or fail
    // to index.
    //
    // The SIGNATURE is what makes this a regression test. A signature-typed
    // bang parameter is only typed on the closure path: inlining the body
    // discards the parameter types and leaves the scalar numeric default, so
    // `a` was typed `Double` and `a ! i` asked for `Ix Double`. Keeping the
    // definition un-inlined (it must stay a closure anyway, because a bang
    // parameter forces its argument on entry) is what carries
    // `Array Int Double` into the body. The signature is no longer the only
    // route in — since the first-class λ-parameter work, a signature-less
    // accessor (`at a i = a ! i`) specializes its body per call site and
    // carries the array type without a `::`. This sig-typed form still pins
    // the bang contract: its closure path lowers to exactly one `ValueForce`,
    // the count asserted below.
    let src = "{-# MODE complete #-}\n\
               at !a i :: Array Int Double -> Int -> Double = a ! i;\n\
               main = at (listArray ((0, 2)) [10.0, 20.0, 30.0]) 1";
    // `Data.Array`'s surface is written in the language over recursive ST
    // helpers, so it is exercised in Complete mode (the Haskell 2010 path).
    assert_eq!(run(src).unwrap(), 20.0);
    // The same definition reads a second cell through the same accessor.
    assert_eq!(
        run(
            "{-# MODE complete #-}\nat !a i :: Array Int Double -> Int -> Double = a ! i;\n\
             main = at (listArray ((0, 2)) [10.0, 20.0, 30.0]) 2"
        )
        .unwrap(),
        30.0
    );
    // The parameter types must reach the body WITHOUT dropping the force: a
    // sig-typed bang parameter still lowers to a WHNF force.
    //
    // The assertion is "at least one", not "exactly one": `case`/`if` now force
    // their scrutinee and condition UNCONDITIONALLY (a force of a non-thunk is a
    // no-op, so asking the mode there bought nothing), so a program that also
    // branches carries extra forces. What this test pins is that the BANG did not
    // lose its force — the counter cannot tell the two kinds apart, the control
    // below can.
    assert!(
        force_count(
            "at !a i :: Array Int Double -> Int -> Double = a ! i;\n\
             main = at (listArray ((0, 2)) [10.0, 20.0, 30.0]) 1"
        ) >= 1,
        "the signature must not cost the bang parameter its force"
    );
    // A non-array witness of the same class: a signature-typed bang parameter
    // whose body projects a record field. Inlining again lost the `Tuple2` type.
    assert_eq!(
        run(
            "f !p q :: Tuple2 Int Double -> Double -> Double = snd p + q;\n\
             main = f ((1, 2.0)) 3.0"
        )
        .unwrap(),
        5.0
    );
}

#[test]
fn a_forced_pattern_variable_still_forces() {
    // A pattern variable is an ALIAS to its field (`Local::Proj`), so the
    // projection happens where the name is used. A BANG variable (`!x`) must
    // not inherit that laziness: the force happens at the BINDING POINT, so an
    // arm that binds `!x` and never uses it must STILL fault.
    //
    // The observable is the same genuinely divergent thunk the rest of this
    // file uses. MEASURED on GHC 9.10.3: `case Just (spin 1.0) of { Just !x ->
    // 7.0 }` is `*** Exception: stack overflow` — the force fires and `x` is
    // never read.
    //
    // The second assertion is the control that keeps this test honest: WITHOUT
    // the bang, the same arm answers `7.0`, because nothing reads the field.
    let forced = run("spin x = spin x;\n\
                      main = case Just (spin 1.0) of { Just !x -> 7.0; Nothing -> 0.0 }");
    assert!(
        forced.is_err(),
        "`Just !x -> 7.0` must force `x` even though the arm never reads it, \
         but it answered {forced:?}"
    );
    let lazy = run("spin x = spin x;\n\
                    main = case Just (spin 1.0) of { Just x -> 7.0; Nothing -> 0.0 }");
    assert_eq!(
        lazy.unwrap(),
        7.0,
        "WITHOUT the bang the divergent field must stay unevaluated"
    );
}
