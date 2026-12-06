#[path = "../tests/common/mod.rs"]
mod common;
use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use crate::register;
use common::*;

/// Run a pure value program over literal data and read back its single output
/// as a list of floats.
fn run_values(src: &str) -> Vec<f64> {
    // A `where` block belongs to the `main` DEFINITION: `test_eval`'s entry
    // `__rill_eval = (expr)` cannot carry one (the parenthesised expression
    // must not contain a parse-level `where`), so keep the whole definition in
    // `decls` and evaluate `main` itself.
    let (decls, expr) = match src.rsplit_once("probe = ") {
        Some((decls, tail)) if !tail.contains(" where ") => {
            (decls, tail.trim().trim_end_matches(';'))
        }
        _ => (src.trim().trim_end_matches(';'), "probe"),
    };
    let ffi = ForeignRegistry::<f32>::new();
    let prog =
        eval_with(decls, expr, ffi).unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let v = prog.result().expect("the run must produce a single result");
    match prog.arena().get(v).unwrap() {
        _ => list_elems(&prog, v)
            .iter()
            .map(|r| {
                let v = prog.arena().get(*r).unwrap();
                un_double(&prog, v)
                    .unwrap_or_else(|| panic!("expected a List of floats, got element {v:?}"))
            })
            .collect(),
    }
}

#[test]
fn dc_offset() {
    assert_eq!(
        run_values("probe = map (\\x -> x + 1.0) [0.0, 1.0, 2.0]"),
        vec![1.0, 2.0, 3.0]
    );
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
#[test]
fn math_builtin_abs() {
    // `abs` is a buffer-algebra builtin: it is exercised over a constant -1.0
    // buffer (a zero-frequency square wave at amplitude -1).
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    let src = "probe = abs (square 0.0 (-1.0) 0.0)";
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog =
        eval_with(decls, expr, ffi).unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 4];
    assert!(prog.copy_buffer(r, &mut out));
    assert_eq!(out, [1.0, 1.0, 1.0, 1.0]);
}

/// The `_` input wire is gone from the unary value model, so "fanout" is now
/// expressed as a definition applied to literal data: the where-defined
/// `scale` maps its transform over the list.
#[test]
fn application_in_fanout_lowers_correctly() {
    assert_eq!(
        run_values("probe = scale 0.5 where { scale k = map (\\x -> x * k) [2.0, 4.0, 8.0]; }"),
        vec![1.0, 2.0, 4.0]
    );
}

// Legacy application test — keep-compiled

#[test]
fn type_error_is_reported() {
    assert!(compile_eval::<f32, 256>("probe = !", "probe", Mode::Realtime).is_err());
}

#[test]
fn parse_error_is_reported() {
    assert!(compile_eval::<f32, 256>("_", "probe", Mode::Realtime).is_err());
}

#[test]
fn plain_expression_rejected() {
    assert!(compile_eval::<f32, 256>("_ * 0.5", "probe", Mode::Realtime).is_err());
}
