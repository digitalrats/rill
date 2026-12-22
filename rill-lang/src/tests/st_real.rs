//! Real ST: `runST` runs its body in a fresh, isolated region and the `STRef`
//! family allocates, reads, writes, and modifies cells inside it at runtime.
//!
//! These tests exercise the whole pipeline (infer → reduce → lower → executor)
//! through `compile`, asserting the resulting run values.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use common::*;

/// Compile `src`, run it once, and return the world plus its single result.
///
/// The WORLD is what a test needs, not just the value: a LIFTED `Double` is
/// `Sum(D#, [Double#])`, so reading the number requires the arena the sum's
/// payload lives in. A `runST` region is closed by the time this returns — the
/// world is the OUTER one, never a live region.
fn run_world(src: &str) -> (WorldState<f32, 256>, Value) {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).unwrap();
    let v = prog.result().unwrap();
    let value = prog.arena().get(v).unwrap().clone();
    (prog, value)
}

/// Assert `src` evaluates to the LIFTED `Double` `want`.
fn assert_out_double(src: &str, want: f64) {
    let (world, v) = run_world(src);
    match un_double(&world, &v) {
        Some(got) => assert_eq!(got, want, "got {v:?}"),
        None => panic!("expected Double, got {v:?}"),
    }
}

/// The single run result's value (the common case).
fn run_value_output(src: &str) -> Value {
    run_world(src).1
}

#[test]
fn stref_read_write_modify_roundtrip() {
    // One region: allocate a cell at 0.0, write 42.0, modify by +1.0, then read
    // it back. The whole `do` block runs through `bind` of `Monad (ST s)`.
    let (world, v) = run_world(
        "{-# MODE complete #-}\nprobe = runST (do { r <- newSTRef 0.0; writeSTRef r 42.0; modifySTRef r (\\x -> x + 1.0); readSTRef r });",
    );
    assert!(matches!(un_double(&world, &v), Some(x) if x == 43.0));
}

#[test]
fn two_runst_regions_are_isolated() {
    // Each `runST` allocates a FRESH region: the two cells never share state,
    // so the pair holds each region's own initial value.
    let src = "{-# MODE complete #-}\nprobe = (runST (do { r <- newSTRef 1.0; readSTRef r }), runST (do { r <- newSTRef 2.0; readSTRef r }));";
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).unwrap();
    let mut prog = prog;
    let v = prog.result().unwrap();
    let fields = match prog.arena().get(v).unwrap() {
        Value::Sum(_, fields) => fields.clone(),
        other => panic!("expected the Tuple2 record, got {other:?}"),
    };
    assert_eq!(fields.len(), 2, "the Tuple2 must have two fields");
    // The tuple components are LAZY (constructor fields hold thunks), so each
    // `runST` region is entered only when its field is demanded.
    let f0 = prog.test_force(fields[0]);
    let first = prog.arena().get(f0).unwrap().clone();
    let f1 = prog.test_force(fields[1]);
    let second = prog.arena().get(f1).unwrap().clone();
    assert_eq!(
        un_double(&prog, &first),
        Some(1.0),
        "region A kept its own cell"
    );
    assert_eq!(
        un_double(&prog, &second),
        Some(2.0),
        "region B kept its own cell"
    );
}

#[test]
fn stref_escaping_region_is_compile_error() {
    // `return r` makes the region result an `STRef s a`, which mentions the
    // phantom `s`: it must not escape the region.
    let err = match compile_eval::<f32, 256>(
        "{-# MODE complete #-}\nprobe = runST (do { r <- newSTRef 0.0; return r });",
        "probe",
        Mode::Realtime,
    ) {
        Ok(_) => panic!("an escaping STRef must be a compile error"),
        Err(err) => err,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("rigid type variable `s`") && msg.contains("escapes its scope"),
        "expected the general rigid-variable escape error, got: {msg}"
    );
    assert!(
        msg.contains("STRef"),
        "the escaping result must name the STRef handle, got: {msg}"
    );
}

#[test]
fn nested_region_cannot_use_an_outer_region_cell() {
    // Region isolation: a cell created in region A must not be reachable from a
    // NESTED region B.
    //
    // The mechanism is the TOKEN, not the result: `ST s a` carries `State# s` in
    // its body, so a computation built at one region has that region in its type
    // and `runST :: (forall s. ST s a) -> a` supplies a FRESH one. When
    // `writeSTRef r 99.0` is reached from the inner region, the inner
    // computation's region IS the enclosing one — one region with two runners,
    // which is exactly what the rule refuses.
    //
    // GHC says the same thing structurally (measured on this program's shape):
    // `Couldn't match type 's1' with 's'` between the inner
    // `forall s1. ST s1 ()` and the outer `forall s. ST s Double`.
    //
    // WHAT THE MESSAGE MUST NOT BE: an assertion that read like the ESCAPE check
    // ("ST region result escapes the phantom type s"). That check answers a
    // different question — whether the RESULT is a handle — and this program's
    // result is a plain `Double`, so pinning that text would have been pinning
    // the wrong mechanism.
    let err = match compile_eval::<f32, 256>("{-# MODE complete #-}\nprobe = runST (do { r <- newSTRef 1.0; c <- newSTRef (runST (writeSTRef r 99.0)); v <- readSTRef r; return v });", "probe", Mode::Realtime) {
        Ok(_) => panic!("a nested region must not be able to use an outer region's cell"),
        Err(err) => err,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("rigid type variable `s`") && msg.contains("escapes its scope"),
        "expected the general rigid-variable scope error, got: {msg}"
    );
}

#[test]
fn runst_forces_a_thunk_argument() {
    // A class instance body is re-inlined at LOWERING (`method_lifting`), so
    // its `let` survives `reduce` and lowers to `Expr::Let` → a `ValueLazy`
    // thunk. The register handed to `runST` therefore holds a THUNK, not the
    // `ST` record. (`runST` must force it to WHNF before unwrapping; otherwise
    // the region produces no result at all and the output stays unbound.) A
    // top-level `let` would be inlined by `reduce` and never reach this path,
    // which is why the body lives in an instance method.
    //
    // The constructor is POSITIONAL, as the Prelude declares it:
    // `newtype ST s a = ST (STState -> Tuple2 STState a)` — GHC's own spelling,
    // and it has no `unST` field. Measured on GHC 9.10.3: `ST { unST = … }`
    // answers "Not in scope: 'unST'", so the record spelling this test used was
    // never part of the language.
    let (world, v) = run_world(
        "{-# MODE complete #-}\nclass Hold a where { hold :: a -> Double; }\ninstance Hold Double where { hold x = runST (let act = newSTRef x >>= \\r -> readSTRef r in act); }\nprobe = hold (5.0 :: Double);",
    );
    assert!(matches!(un_double(&world, &v), Some(x) if x == 5.0));
}
