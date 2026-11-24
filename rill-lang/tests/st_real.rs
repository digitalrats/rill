//! Real ST: `runST` runs its body in a fresh, isolated region and the `STRef`
//! family allocates, reads, writes, and modifies cells inside it at runtime.
//!
//! These tests exercise the whole pipeline (infer → reduce → lower → executor)
//! through `compile`, asserting the resulting run values.
pub mod common;

use common::*;
use rill_lang::arena::Value32 as Value;
use rill_lang::compile_eval;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;

/// Compile `src`, run it once, and return the single run result's arena value
/// (cloned out of the program's arena).
fn run_value_output(src: &str) -> Value {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).unwrap();
    let v = prog.result().unwrap();
    prog.arena().get(v).unwrap().clone()
}

#[test]
fn stref_read_write_modify_roundtrip() {
    // One region: allocate a cell at 0.0, write 42.0, modify by +1.0, then read
    // it back. The whole `do` block runs through `bind` of `Monad (ST s)`.
    let v = run_value_output(
        "{-# MODE complete #-}\nmain = runST (do { r <- newSTRef 0.0; writeSTRef r 42.0; modifySTRef r (\\x -> x + 1.0); readSTRef r });",
    );
    assert_eq!(v, Value::DoubleHash(43.0));
}

#[test]
fn two_runst_regions_are_isolated() {
    // Each `runST` allocates a FRESH region: the two cells never share state,
    // so the pair holds each region's own initial value.
    let src = "{-# MODE complete #-}\nmain = (runST (do { r <- newSTRef 1.0; readSTRef r }), runST (do { r <- newSTRef 2.0; readSTRef r }));";
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).unwrap();
    let v = prog.result().unwrap();
    let fields = match prog.arena().get(v).unwrap() {
        Value::Sum(_, fields) => fields.clone(),
        other => panic!("expected the Tuple2 record, got {other:?}"),
    };
    assert_eq!(fields.len(), 2, "the Tuple2 must have two fields");
    let first = prog.arena().get(fields[0]).unwrap().clone();
    let second = prog.arena().get(fields[1]).unwrap().clone();
    assert_eq!(first, Value::DoubleHash(1.0), "region A kept its own cell");
    assert_eq!(second, Value::DoubleHash(2.0), "region B kept its own cell");
}

#[test]
fn stref_escaping_region_is_compile_error() {
    // `return r` makes the region result an `STRef s a`, which mentions the
    // phantom `s`: it must not escape the region.
    let err = match compile_eval::<f32, 256>(
        "{-# MODE complete #-}\nmain = runST (do { r <- newSTRef 0.0; return r });",
        "main",
        Mode::Strict,
    ) {
        Ok(_) => panic!("an escaping STRef must be a compile error"),
        Err(err) => err,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("ST region result escapes the phantom type s"),
        "expected the escaping-region type error, got: {msg}"
    );
}

#[test]
fn nested_region_cannot_use_an_outer_region_cell() {
    // Region isolation: a cell created in region A must not be reachable from a
    // NESTED region B. `writeSTRef`'s `STRef s a` parameter and its `ST s ()`
    // result must share ONE region phantom — that shared `s` is what links the
    // operation to the region it runs in. If the signature's `s` were
    // instantiated independently for the parameter and the result, the inner
    // `writeSTRef r 99.0` would type-check against region B while mutating
    // region A's cell (the cell table is global).
    let err = match compile_eval::<f32, 256>("{-# MODE complete #-}\nmain = runST (do { r <- newSTRef 1.0; c <- newSTRef (runST (writeSTRef r 99.0)); v <- readSTRef r; return v });", "main", Mode::Strict) {
        Ok(_) => panic!("a nested region must not be able to use an outer region's cell"),
        Err(err) => err,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("ST region result escapes the phantom type s"),
        "expected the region-isolation type error, got: {msg}"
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
    let v = run_value_output(
        "{-# MODE complete #-}\nclass Hold a where { hold :: a -> Double; }\ninstance Hold Double where { hold x = runST (let act = ST (\\t -> (t, x)) in act); }\nmain = hold (5.0 :: Double);",
    );
    assert_eq!(v, Value::DoubleHash(5.0));
}
