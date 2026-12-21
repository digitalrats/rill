//! Higher-order function combinators: functions applied to functions,
//! static call-depth rejection of recursion, and fixed-shape container mapping.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use common::*;

/// Compile `src` (which must bind `probe` to the evaluated expression) and RUN
/// it once on the single-run value surface, returning the already-run program.
fn run(src: &str) -> WorldState<f32, 256> {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(decls, expr, ffi).unwrap()
}

#[test]
fn twice_applies_twice() {
    // twice = fn f x -> f (f x);  double = fn x -> x * 2.0;  probe = twice double 3.0 -> 12.0
    let prog =
        run(r"twice = \f -> \x -> f (f x); double = \x -> x * 2.0; probe = twice double 3.0");
    let v = prog.result().unwrap();
    assert_eq!(un_double(&prog, prog.arena().get(v).unwrap()), Some(12.0));
}

#[test]
fn recursion_is_rejected() {
    // f = fn x -> f x  -> compile error (acyclic contract)
    let res = compile_eval::<f32, 256>(r"f = \x -> f x; probe = f 1.0", "probe", Mode::Realtime);
    assert!(res.is_err());
}

#[test]
fn mutual_recursion_is_rejected() {
    // g calls h and h calls g: a static cycle in the fragment call graph.
    let res = compile_eval::<f32, 256>(
        r"g = \n -> h n; h = \m -> g m; probe = g 1.0",
        "probe",
        Mode::Realtime,
    );
    assert!(res.is_err());
}

#[test]
fn omega_combinator_is_compile_error() {
    // make = fn f -> f f  — the omega combinator: transitively self-recursive
    // through its parameter (no NAMED recursion, not even a call). The acyclic
    // contract must reject it with a clean compile error, never a compiler
    // crash (regression: self-application cycled the value unification and
    // overflowed the stack).
    let res = compile_eval::<f32, 256>(r"make = \f -> f f; probe = 1.0", "probe", Mode::Realtime);
    assert!(res.is_err());
}

#[test]
fn map_combinator_over_fixed_shape() {
    // map over a 2-field record: apply f to each element -> a 2-field result.
    // pair_map = fn f p -> Tuple2 (f p.x) (f p.y)
    // A LIBRARY module: `main` below is a probe binding holding a record, not
    // the `Main` entry (`main :: IO t`, Haskell 2010 §5.1 — GHC rejects the
    // headerless form with «Couldn't match expected type 'IO t'»).
    // The record is named `Pair`, NOT `Tuple2`: GHC 9.10.3 has no `Tuple2` in
    // scope (measured: `:i Tuple2` is `Not in scope`), so a program declaring
    // one is fine THERE — but rill's pair type IS `Tuple2`, and a declaration of
    // that name collides with it (OD-160's resolution reports the collision).
    // What this test measures is the COMBINATOR, not the spelling, so the
    // record takes a name the language does not already use.
    let mut prog = run(r"data Pair = Pair { x :: Double, y :: Double };
         pair_map = \f -> \p -> Pair { x = f p.x, y = f p.y };
         double = \x -> x * 2.0;
         probe = pair_map double (Pair { x = 1.0, y = 2.0 })");
    let v = prog.result().unwrap();
    // The record's fields are LAZY (constructor fields hold thunks), so force
    // each field before reading its `Double` payload.
    let fields = match prog.arena().get(v).unwrap() {
        crate::arena::Value::Sum(_, fields) => fields.clone(),
        other => panic!("expected Record, got {other:?}"),
    };
    assert_eq!(fields.len(), 2);
    let fx = prog.test_force(fields[0]);
    let fy = prog.test_force(fields[1]);
    let x = prog.arena().get(fx).unwrap();
    let y = prog.arena().get(fy).unwrap();
    assert_eq!(un_double(&prog, x), Some(2.0));
    assert_eq!(un_double(&prog, y), Some(4.0));
}

#[test]
fn compose_three_times_does_not_exhaust_arena() {
    // Deep HOF nesting must stay within the static capacity bound. The former
    // version re-ran the program across 10 ticks to probe cross-tick arena
    // accounting; the re-run surface is gone, so the idempotent re-assert loop
    // collapses to the single run (the value computation is unchanged).
    let prog =
        run(r"apply3 = \f -> \x -> f (f (f x)); inc = \x -> x + 1.0; probe = apply3 inc 0.0");
    let v = prog.result().unwrap();
    assert_eq!(un_double(&prog, prog.arena().get(v).unwrap()), Some(3.0));
}
