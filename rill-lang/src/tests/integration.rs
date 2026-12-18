#[path = "../tests/common/mod.rs"]
mod common;
use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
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
    let mut prog =
        eval_with(decls, expr, ffi).unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let v = prog.result().expect("the run must produce a single result");
    match prog.arena().get(v).unwrap() {
        _ => list_elems(&mut prog, v)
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
