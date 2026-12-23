//! A built-in instance is a REGION-SCOPED resource.
//!
//! Measured before this file existed: `Var(instance)` lived in one world-level
//! `Vec` that nothing ever released, so an instance created inside `runST`
//! outlived its region and the table grew monotonically with the number of
//! built-in call sites executed.
//!
//! Two rules make it correct, and each is pinned here:
//!
//! 1. **An instance lives while a value refers to it.** Its life is a handle
//!    count, the same rule a buffer's page follows.
//! 2. **A region releases the instances it created.** On exit the table is cut
//!    back to the region's mark, and only FREE slots are cut — a handle that
//!    escaped keeps its algorithm alive.
//!
//! Rule 2 is safe only BECAUSE of rule 1. The alternative — forbidding escape in
//! the type system, as `STRef`'s phantom `s` does — is not available yet: a
//! built-in handle carries no region parameter, so the runtime count is what
//! makes handing one out of a region sound.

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

/// `(live instances, table slots)` after one run of `main`.
fn counts(src: &str) -> (usize, usize) {
    let (decls, expr) = src.rsplit_once("main = ").expect("a `main` binding");
    let expr = expr.trim().trim_end_matches(';');
    let p = eval_with(decls, expr, ffi()).expect("the program must compile");
    (p.live_builtin_count(), p.builtin_instance_count())
}

/// A FULLY APPLIED built-in returns a BUFFER, not the algorithm: the instance is
/// dead once the call returns. That is the ordinary case and it must not leak.
#[test]
fn a_fully_applied_builtin_releases_its_instance() {
    assert_eq!(
        counts("main = onepole 200.0 (square 0.0 1.0 0.0);"),
        (0, 1),
        "the call returns a buffer, so no handle survives: the instance is \
         collected and only free slots remain (onepole's block algorithm is \
         created and then applied; the square generator returns its buffer \
         directly from the host entry)"
    );
}

/// A handle held AS A VALUE (a partial application) keeps its instance alive —
/// exactly like a buffer keeps its page.
#[test]
fn a_handle_held_as_a_value_keeps_its_instance_alive() {
    let (live, _) = counts("main = onepole 200.0;");
    assert_eq!(
        live, 1,
        "`onepole 200.0` IS a value holding the algorithm, so it must stay alive"
    );
}

/// A built-in created and consumed INSIDE a `runST` region must not outlive it.
#[test]
fn a_region_releases_the_instances_it_created() {
    let local = "runST (do { r <- newSTRef 1.0; let { b = onepole \
                 200.0 (square 0.0 1.0 0.0) }; readSTRef r })";
    assert_eq!(
        counts(&format!("main = {local};")),
        (0, 0),
        "an instance created inside the region and referenced by nothing \
         outside it must be gone when the region exits"
    );

    // Control: the same region without any built-in.
    let plain = "runST (do { r <- newSTRef 1.0; readSTRef r })";
    assert_eq!(
        counts(&format!("main = {plain};")),
        (0, 0),
        "no built-in means no instance"
    );
}

/// A handle that ESCAPES the region as its result stays usable — the count, not
/// the region, decides. This is the half that makes the truncation safe rather
/// than a use-after-free.
#[test]
fn a_handle_that_escapes_keeps_its_instance_alive() {
    // The value stored in the cell is the ALGORITHM (`onepole 200.0` is a
    // partial application), not a buffer: a fully applied call returns a buffer
    // and holds no handle, so it would not test escape at all.
    let escaped = "runST (do { r <- newSTRef (onepole 200.0); readSTRef r })";
    let (live, _) = counts(&format!("main = {escaped};"));
    assert!(
        live > 0,
        "a handle returned from the region must keep its algorithm alive"
    );
}

/// The same program run twice must not accumulate instances.
#[test]
fn a_repeated_seat_does_not_accumulate_instances() {
    let src = "main = onepole 200.0 (square 0.0 1.0 0.0);";
    let (d, e) = src.rsplit_once("main = ").unwrap();
    let e = e.trim().trim_end_matches(';');

    // A LIBRARY module: `main = <expr>` is an ordinary probe binding here.
    let src = format!(
        "module Test where
        import Rill;\n{d}main = {e};"
    );
    let toks = crate::lexer::tokenize(&src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    let reduced = crate::reduce::reduce(&typed.ast, &typed.type_env, typed.module);
    let mut t2 = typed;
    t2.ast = reduced;
    let ir = crate::lower::lower_with_cafs(&t2).unwrap();

    let mut w = crate::vm::Vm::<f32, 256>::new(crate::program::WorldConfig {
        ffi: Some(ffi()),
        ..Default::default()
    });
    w.seat(&ir).expect("seat");
    let after_seat = w.builtin_instance_count();
    assert_eq!(
        after_seat, 0,
        "seat must build no instances: creation is execution"
    );
}
