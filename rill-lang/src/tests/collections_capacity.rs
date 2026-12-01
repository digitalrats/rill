//! Arena capacity accounting for container-typed value subexpressions.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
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
fn map_result_capacity_is_accounted() {
    // `map f xs` allocates cap(xs) element slots + the result container. The
    // result type must carry the SOURCE cap (not Cap(0)) so the arena bound
    // is exact: a single 20-element map run must not exhaust the arena.
    let prog = run(
        r"xs = [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0, 14.0, 15.0, 16.0, 17.0, 18.0, 19.0, 20.0]; main = length (map (\x -> x * 2.0) xs);",
    );
    let v = prog.result().unwrap();
    // `length` is `I# n#` — a LIFTED `Int`; read the payload, not the word.
    assert_eq!(common::integral(&prog, prog.arena().get(v).unwrap()), 20);
}

#[test]
fn tail_and_filter_preserve_capacity() {
    // `tail` drops the head (2.0 and 3.0 survive), `filter` keeps the elements
    // satisfying the predicate (both do), so the length is 2 — the point is
    // that tail/filter work end-to-end and preserve the source capacity.
    let prog = run(r"main = length (filter (\x -> x > 1.0) (tail [1.0, 2.0, 3.0]));");
    let v = prog.result().unwrap();
    assert_eq!(common::integral(&prog, prog.arena().get(v).unwrap()), 2);
}
