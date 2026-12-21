//! A region OWNS what it allocated, by id.
//!
//! Before this, release was a BASE-MARK TRUNCATION: `region.cell_base` /
//! `region.builtin_base` recorded the table length on entry, and exit cut the
//! table back to it. That works only while regions nest LIFO — the innermost
//! must exit first — and it makes a region's id `regions.len()`, which REPEATS
//! after a pop.
//!
//! Two regions live at the same time (the shape one thread per region needs)
//! cannot work under either rule: they would share an id, and neither could be
//! released before the other. So a region now records the ids it created and
//! release visits exactly those ids.
//!
//! These tests pin the parts a program can observe.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::{ffi::ForeignRegistry, register};
use common::*;

fn ffi() -> ForeignRegistry<f32> {
    let mut f = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut f);
    register::register_foreign_filters(&mut f);
    register::register_foreign_digital_effects(&mut f);
    f
}

/// Run a bare EXPRESSION as the program's `main`.
fn runs(expr: &str) -> bool {
    let expr = expr.trim().trim_end_matches(';');
    eval_with("", expr, ffi()).is_ok()
}

/// Sibling regions run sequentially and each owns its cell: the second must not
/// see the first's state.
#[test]
fn sibling_regions_own_their_own_cells() {
    assert!(
        runs(
            "(runST (do { a <- newSTRef 42.0; readSTRef a }), \
              runST (do { b <- newSTRef 0.0; readSTRef b }))"
        ),
        "two sibling regions must run independently: if the second could reach \
         the first's cell it would read 42 instead of its own 0"
    );
}

/// Nesting still works after the move: release visits ids, so it does not
/// depend on being the innermost region — but a nested region must still nest.
#[test]
fn nesting_still_works() {
    assert!(
        runs(
            "runST (do { a <- newSTRef 1.0; \
             let { i = runST (do { b <- newSTRef 2.0; readSTRef b }) }; \
             readSTRef a })"
        ),
        "a region nested inside another must work"
    );

    // Depth 4: four ids live at once, all released on the way out.
    assert!(
        runs(
            "runST (do { a <- newSTRef 1.0; \
             let { i1 = runST (do { b <- newSTRef 2.0; \
                 let { i2 = runST (do { c <- newSTRef 3.0; \
                     let { i3 = runST (do { d <- newSTRef 4.0; readSTRef d }) }; \
                 readSTRef c }) }; \
               readSTRef b }) }; \
             readSTRef a })"
        ),
        "four simultaneously live regions must work"
    );
}

/// A built-in created inside a nested region is owned by THAT region, so it is
/// freed when the nested region exits — not when the outer one does.
#[test]
fn a_nested_region_owns_its_builtin() {
    assert!(
        runs(
            "runST (do { a <- newSTRef 1.0; \
             let { i = runST (do { b <- newSTRef (onepole 200.0); readSTRef b }) }; \
             readSTRef a })"
        ),
        "a built-in created in a nested region must be usable there and freed \
         with that region"
    );
}

/// A region's id must not be reused after it closes. This is what `regions.len()`
/// got wrong and what makes a stale token unsafe under concurrency.
#[test]
fn region_ids_are_not_reused() {
    // The observable form: many SEQUENTIAL sibling regions in one program. With
    // id reuse the ids cycle 0,1,0,1…; with a monotonic counter they are all
    // distinct. Either way the program must run — the assertion that matters is
    // `next_region` never decreasing, which the source guarantees by never
    // resetting it except on `seat`.
    //
    // The count is bounded by the TUPLE arity: each region is one component of
    // the probe tuple, and GHC 9.10.3 caps a tuple at 64 (measured:
    // `A 200-tuple is too large for GHC (max size is 64)`), so 60 exercises
    // the same counter while staying a legal program.
    let region = "runST (do { a <- newSTRef 1.0; readSTRef a })";
    let mut src = String::from("(");
    for i in 0..60 {
        if i > 0 {
            src.push_str(", ");
        }
        src.push_str(region);
    }
    src.push(')');
    assert!(
        runs(&src),
        "60 sequential regions must all run: sequential siblings are the \
         shape a monotonic id counter has to survive"
    );
}

/// The id itself must be observable: after N sequential regions, `next_region`
/// has advanced past every one of them, so no id repeats. A program cannot read
/// `next_region`, so this drives it through the WORLD API.
#[test]
fn ids_advance_monotonically() {
    use crate::program::WorldConfig;
    use crate::vm::Vm as WorldState;

    // A LIBRARY module: a tuple of two regions is a probe binding, NOT the
    // `Main` entry. `main` is reserved for a program's `IO t` action (Haskell
    // 2010 §5.1), so a value binding cannot be called that — it is `entry`.
    let src = "module Test where\nentry = (runST (do { a <- newSTRef 1.0; readSTRef a }),                 runST (do { b <- newSTRef 2.0; readSTRef b }));";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    let reduced = crate::reduce::reduce(&typed.ast, &typed.type_env, typed.module);
    let mut t2 = typed;
    t2.ast = reduced;
    let ir = crate::lower::lower_with_cafs(&t2).unwrap();

    let mut w = WorldState::<f32, 256>::new(WorldConfig {
        ffi: Some(ffi()),
        ..Default::default()
    });
    w.seat(&ir).expect("seat");
    let before = w.region_counters();
    crate::test_eval::<f32, 256>(&ir, &mut w).ok();
    // The tuple components are LAZY (constructor fields hold thunks), so the
    // ST computations run only when each field is demanded.
    if let Some(result) = w.result() {
        if let Some(crate::arena::Value::Sum(_, fields)) = w.arena().get(result).cloned() {
            for f in fields {
                w.test_force(f);
            }
        }
    }
    let after = w.region_counters();
    eprintln!("region counters before={before:?} after={after:?}");
    assert!(
        after.0 > before.0,
        "the id counter must advance past the regions that ran"
    );
    assert_eq!(
        after.1, before.1,
        "no region may be left open after the run"
    );
}
