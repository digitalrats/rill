//! Closure env capture and runtime dispatch: a lambda literal lowers to a
//! `FragmentIr`, free variables (including parent λ-parameters) are captured
//! by value into an env `Record`, and `ValueCallFunc` dispatches a call with a
//! temporary cell frame.
pub mod common;

use common::*;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;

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
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &rill_lang::arena::Value::Double(5.0)
    );
}

#[test]
fn lambda_captures_top_level_def() {
    // k = 2.0;  double = fn x -> x * k;  main = double 21.0 -> 42.0
    let prog = run(r"k = 2.0; double = \x -> x * k; main = double 21.0");
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &rill_lang::arena::Value::Double(42.0)
    );
}

#[test]
fn nested_capture_produces_constant_output() {
    // addn = \n -> \x -> x + n;  main = addn 3.0 4.0
    // `addn 3.0 4.0` fully applies the curried definition: unary β-reduction
    // substitutes both λ-parameters and folds to the constant `4.0 + 3.0`.
    let prog = run(r"addn = \n -> \x -> x + n; main = addn 3.0 4.0");
    let v = prog.result().unwrap();
    assert_eq!(
        prog.arena().get(v).unwrap(),
        &rill_lang::arena::Value::Double(7.0)
    );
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
    // a `ValueProject` and the match must extract NOTHING. Measured both ways:
    // before a pattern variable became an alias, the arm's field arrived from
    // `ValueMatch { dst }` instead, so the fragment projected nothing.
    let ir = rill_lang::compile(
        "g p = map (\\_ -> case p of { (a, _) -> a }) [1.0, 2.0];\n\
         main = do { write (Just (show (g ((4.0, 5.0))))) stdout; return () };",
        Mode::Complete,
    )
    .expect("must compile");
    let capturing: Vec<&rill_lang::ir::FragmentIr> = ir
        .fragments
        .iter()
        .filter(|f| f.num_capture_cells > 0)
        .map(|f| &**f)
        .collect();
    assert!(
        capturing.iter().any(|f| f
            .value_blocks
            .iter()
            .flat_map(|b| b.instrs.iter())
            .any(|i| matches!(i, rill_lang::ir::ValueInstr::ValueProject { .. }))),
        "the capturing fragment must project its field where it is read"
    );
    for f in &ir.fragments {
        for b in &f.value_blocks {
            for i in &b.instrs {
                if let rill_lang::ir::ValueInstr::ValueMatch { dst, .. } = i {
                    assert!(
                        dst.is_empty(),
                        "a plain pattern variable must not be extracted, got {dst:?}"
                    );
                }
            }
        }
    }

    let prog =
        run(r"g p = map (\_ -> case p of { (a, _) -> a }) [1.0, 2.0]; main = g ((4.0, 5.0))");
    let start = prog.result().expect("the program produced no result");
    let elems: Vec<f64> = list_elems(&prog, start)
        .iter()
        .map(|r| match prog.arena().get(*r) {
            Some(rill_lang::arena::Value::Double(f)) => *f,
            other => panic!("expected a Double element, got {other:?}"),
        })
        .collect();
    assert_eq!(
        elems,
        vec![4.0, 4.0],
        "the lambda must capture the record and project the same field twice"
    );
}
