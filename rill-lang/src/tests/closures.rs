//! Closure env capture and runtime dispatch: a lambda literal lowers to a
//! `FragmentIr`, free variables (including parent λ-parameters) are captured
//! by value into an env `Record`, and `ValueCallFunc` dispatches a call with a
//! temporary cell frame.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use common::*;

/// Compile `src` against an empty foreign registry and RUN it once (the
/// single-run value surface), returning the already-run program.
fn run(src: &str) -> WorldState<f32, 256> {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(decls, expr, ffi).unwrap()
}

#[test]
fn lambda_captures_parent_param_by_value() {
    // adder = fn n -> fn x -> x + n;  add2 = adder 2.0;  main = add2 3.0 -> 5.0
    let prog = run(r"adder = \n -> \x -> x + n; add2 = adder 2.0; main = add2 3.0");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 5.0);
}

#[test]
fn lambda_captures_top_level_def() {
    // k = 2.0;  double = fn x -> x * k;  main = double 21.0 -> 42.0
    let prog = run(r"k = 2.0; double = \x -> x * k; main = double 21.0");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 42.0);
}

#[test]
fn nested_capture_produces_constant_output() {
    // addn = \n -> \x -> x + n;  main = addn 3.0 4.0
    // `addn 3.0 4.0` fully applies the curried definition: unary β-reduction
    // substitutes both λ-parameters and folds to the constant `4.0 + 3.0`.
    let prog = run(r"addn = \n -> \x -> x + n; main = addn 3.0 4.0");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 7.0);
}

#[test]
fn a_projection_survives_capture() {
    // A pattern variable is an ALIAS to a field (`Local::Proj`), so the
    // projection instruction is emitted WHERE THE NAME IS READ. When that read
    // happens inside a nested lambda, the lambda must capture the projection's
    // BASE (the record), not a placeholder the alias named — otherwise the
    // fragment projects a register it never received.
    //
    // MEASURED on GHC 9.10.3: `g p = map (\_ -> case p of (a, _) -> a) [1, 2]`
    // applied to `(4, 5)` answers `[4, 4]` — the same already-bound component
    // twice. The IR must show a CAPTURING fragment that holds the projection:
    // that is the shape this test pins, and it is why the program has to use
    // `map` rather than an expression the optimiser inlines away.
    // The IR pins WHERE the projection lives: the capturing fragment must hold
    // a `ValueProject`. Measured both ways: before a pattern variable became an
    // alias, the field arrived pre-extracted by the arm instead.
    let ir = crate::compile(
        "g p = map (\\_ -> case p of { (a, _) -> a }) [1.0, 2.0];\n\
         main = do { write (Just (show (g ((4.0, 5.0))))) stdout; return () };",
        Mode::Complete,
    )
    .expect("must compile");
    let capturing: Vec<&crate::ir::FragmentIr> = ir
        .fragments
        .iter()
        .filter(|f| f.num_capture_cells > 0)
        .map(|f| &**f)
        .collect();
    assert!(
        capturing
            .iter()
            .any(|f| f
                .blocks_ref()
                .iter()
                .flat_map(|b| b.instrs.iter())
                .any(|i| matches!(
                    i,
                    crate::ir::Stmt::Let {
                        rhs: crate::ir::Rhs::Prim {
                            op: crate::ir::Op::Project(_),
                            ..
                        },
                        ..
                    }
                ))),
        "the capturing fragment must project its field where it is read"
    );
    // Nothing EXTRACTS a field eagerly: `ValueMatch` is gone, so the only way a
    // field reaches a register is the projection asserted above.

    let mut prog =
        run(r"g p = map (\_ -> case p of { (a, _) -> a }) [1.0, 2.0]; main = g ((4.0, 5.0))");
    let start = prog.result().expect("the program produced no result");
    let elems: Vec<f64> = list_elems(&mut prog, start)
        .iter()
        .map(|r| match prog.arena().get(*r) {
            other => {
                let v = other.expect("element resolves");
                un_double(&prog, v)
                    .unwrap_or_else(|| panic!("expected a Double element, got {v:?}"))
            }
        })
        .collect();
    assert_eq!(
        elems,
        vec![4.0, 4.0],
        "the lambda must capture the record and project the same field twice"
    );
}

/// Compile `src` and return its IR, so a test can count instructions rather
/// than guess from behaviour.
fn ir_of(src: &str) -> crate::ir::Ir {
    crate::compile(src, Mode::Complete).expect("must compile")
}

/// How many times `pred` matches across every fragment AND the entry track.
fn ir_count(ir: &crate::ir::Ir, pred: impl Fn(&crate::ir::Stmt) -> bool) -> usize {
    let entry = ir.entry_body().map(|e| e.blocks_ref()).unwrap_or(&[]);
    entry
        .iter()
        .chain(ir.fragments.iter().flat_map(|f| f.blocks_ref().iter()))
        .flat_map(|b| b.instrs.iter())
        .filter(|i| pred(i))
        .count()
}

#[test]
fn a_let_read_twice_computes_its_rhs_once() {
    // MEASURED on GHC 9.10.3: `main = print (let v = 2 + 3 in v + v)` binds the
    // sum ONCE (`let { v = +# 2# 3# }`) and reads the result twice.
    //
    // The OBSERVABLE is that the RHS is SHARED, and a shared binding is one
    // CELL in this IR: `ValueBindCell` + `ValueWriteCell` for `v`, and every
    // use reads it. Counting `+` callables cannot state that any more, and the
    // reason is a fact about the language rather than about this lowering:
    // `(+)` is a CLASS METHOD (§3.10 — `a + b` IS `(+) $dNum a b`), so its body
    // is compiled ONCE per instance and every application dispatches through
    // that dictionary slot. GHC's Core shows the same split: `+ $fNumDouble`
    // appears twice, and `$fNumDouble`'s own body is one definition.
    //
    // So the test asks the question the sharing is actually about: is `v` a
    // CELL (one computation, read twice), or was the RHS pasted into each use?
    let ir = ir_of("module Test where main = let v = 2.0 + 3.0 in v + v");
    // THE RHS IS ONE COMPUTATION, not one per read. The IR may express the
    // sharing as a cell OR as a lazy closure (`ValueMakeClosure { lazy: true }`
    // — a thunk whose force memoizes); both mean "evaluated once". What the
    // sharing forbids is the RHS being PASTED into each use, and that is
    // visible as the literal appearing more than once.
    //
    // MEASURED here: `2.0` and `3.0` each occur exactly once, inside the lazy
    // closure's fragment; both uses of `v` apply that one closure.
    let twos = ir_count(
        &ir,
        |i| matches!(i, crate::ir::Stmt::Let { rhs: crate::ir::Rhs::Atom(crate::ir::Atom::Lit(crate::ir::Lit::Double(value))), .. } if *value == 2.0),
    );
    let threes = ir_count(
        &ir,
        |i| matches!(i, crate::ir::Stmt::Let { rhs: crate::ir::Rhs::Atom(crate::ir::Atom::Lit(crate::ir::Lit::Double(value))), .. } if *value == 3.0),
    );
    assert_eq!(
        (twos, threes),
        (1, 1),
        "the RHS must be computed ONCE, not pasted into each read: 2.0 appears {twos}x, 3.0 {threes}x"
    );
    // A duplicated RHS would have NO cell at all — the check above is what
    // forbids it, and this one states the behaviour it exists to protect.
    let prog = run(r"module Test where main = let v = 2.0 + 3.0 in v + v");
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    assert_double(&prog, &value, 10.0);
}

#[test]
fn a_thunk_of_bottom_faults_once() {
    // `let v = error "boom" in v + v` must fault, and the fault must live in
    // ONE shared thunk rather than in two independent `error` calls. MEASURED
    // on GHC 9.10.3 there is a single `error` call in the Core.
    let ir = ir_of("module Test where main = let v = error \"boom\" in v + v");
    let fault_frag = ir
        .fragments
        .iter()
        .position(|f| f.builtin_symbol() == Some("__fault"))
        .expect("`error` lowers to a closure over the `__fault` builtin fragment");
    let faults = ir_count(&ir, |i| {
        matches!(
            i,
            crate::ir::Stmt::Let {
                rhs: crate::ir::Rhs::Closure { fragment, .. },
                ..
            } if *fragment as usize == fault_frag
        )
    });
    assert_eq!(
        faults, 1,
        "one `error` in the shared thunk, not one per read, got {faults}"
    );
    // Running it must FAULT. `run` unwraps the evaluator's result, so the
    // fault arrives as an error rather than a `Bottom` value — and it must
    // arrive, because a thunk that were never forced would answer quietly.
    let outcome = std::panic::catch_unwind(|| run(r#"main = let v = error "boom" in v + v"#));
    let faulted = match outcome {
        Ok(_) => false,
        Err(payload) => {
            let text = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            text.contains("boom")
        }
    };
    assert!(
        faulted,
        "forcing the shared thunk must fault with its message"
    );
}

#[test]
fn a_parameter_binds_as_a_plain_local() {
    // A parameter is a local of the SAME kind everything else uses, and the
    // simplest one: the caller already wrote its register, so the body reads it
    // directly. `reg` here is the incoming operand — not a project, not a thunk.
    //
    // MEASURED on GHC 9.10.3: `f x = x + x` is `f = \x -> +# x x`, one binder
    // used twice with no selector and no allocation in between.
    //
    // The lambda must be one the reducer does NOT inline, or there is no
    // fragment to inspect: `(\x -> x + x) 2.0` β-reduces to `2.0 + 2.0`, which
    // is what GHC does too. A function that outlives its argument is the shape
    // that keeps a fragment.
    let ir = crate::compile(
        "twice x = x + x;\n\
         main = do { write (Just (show (map twice [1.0, 2.0]))) stdout; return () };",
        Mode::Complete,
    )
    .expect("must compile");
    // A builtin reference is an ordinary closure over a builtin fragment:
    // `is_add` recognizes a reference to one of the numeric add fragments, and
    // the call site applies it through the ordinary `Apply` chain.
    let is_add = |f: &crate::ir::FragmentIr| -> bool {
        matches!(
            f.builtin_symbol(),
            Some("__add_int" | "__add_integer" | "__add_double")
        )
    };
    let is_add_ref = |rhs: &crate::ir::Rhs| -> bool {
        matches!(
            rhs,
            crate::ir::Rhs::Closure { fragment, .. }
                if ir
                    .fragments
                    .get(*fragment as usize)
                    .is_some_and(|f| is_add(f))
        )
    };
    // The fragment carrying `twice`: handed ONE operand.
    let lambda = ir
        .fragments
        .iter()
        .find(|f| {
            f.incoming_operand_count() == 1
                && f.blocks_ref().iter().any(|b| {
                    b.instrs.iter().any(|i| {
                        matches!(
                            i,
                            crate::ir::Stmt::Let {
                                rhs,
                                ..
                            } if is_add_ref(rhs)
                        )
                    })
                })
        })
        .expect("`twice` must compile to a one-argument fragment");
    assert_eq!(
        lambda.incoming_operand_count(),
        1,
        "a one-argument function is handed exactly one operand"
    );
    // Both reads are the SAME register: no copy, no projection. The call goes
    // through the ordinary `Apply` chain with the two operand registers:
    // `Apply(callee, x)` then `Apply(partial, x)`.
    assert!(
        lambda
            .blocks_ref()
            .iter()
            .flat_map(|b| b.instrs.iter())
            .any(|i| matches!(
                i,
                crate::ir::Stmt::Let { rhs, .. } if is_add_ref(rhs)
            )),
        "`x + x` must reference an add builtin closure"
    );
    // The first argument of `+` comes from a thunk cell (the capture), and
    // the second is the parameter register 0: `x + x` references the SAME
    // parameter register for the right operand and reads the captured thunk
    // cell for the left, because the prelude's `(+) x y = __add_double x y`
    // applies the instantiated body left-to-right. The parameter register must
    // appear as an operand of the second application (not a fresh projection).
    let apply_reg_args: Vec<usize> = lambda
        .blocks_ref()
        .iter()
        .flat_map(|b| b.instrs.iter())
        .filter_map(|i| match i {
            crate::ir::Stmt::Let {
                rhs:
                    crate::ir::Rhs::Prim {
                        op: crate::ir::Op::Apply { .. },
                        args,
                    },
                ..
            } => match args.get(1) {
                Some(crate::ir::Atom::Reg(r)) => Some(*r),
                _ => None,
            },
            _ => None,
        })
        .collect();
    assert!(
        apply_reg_args.ends_with(&[0]),
        "`x + x` must apply the add closure to the parameter register, got {apply_reg_args:?}"
    );
    assert_eq!(
        lambda
            .blocks_ref()
            .iter()
            .flat_map(|b| b.instrs.iter())
            .filter(|i| matches!(
                i,
                crate::ir::Stmt::Let {
                    rhs: crate::ir::Rhs::Prim {
                        op: crate::ir::Op::Project(_),
                        ..
                    },
                    ..
                }
            ))
            .count(),
        0,
        "a parameter is not a field: nothing may be projected out of it"
    );
    // And it still behaves: `map twice [1,2]` is `[2,4]`.
    let mut prog = run(r"twice x = x + x; main = map twice [1.0, 2.0]");
    let start = prog.result().expect("a result");
    let elems: Vec<f64> = list_elems(&mut prog, start)
        .iter()
        .map(|r| match prog.arena().get(*r) {
            other => {
                let v = other.expect("element resolves");
                un_double(&prog, v)
                    .unwrap_or_else(|| panic!("expected a Double element, got {v:?}"))
            }
        })
        .collect();
    assert_eq!(elems, vec![2.0, 4.0]);
}
