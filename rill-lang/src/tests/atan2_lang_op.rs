//! `atan2` as a language operation (mono buffer algebra), not an FFI builtin.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use crate::register;
use common::*;

/// A constant +1.0 buffer: a zero-frequency square wave at phase 0 stays in the
/// positive half-period, so it is the DC source for elementwise buffer ops.
const DC_ONE: &str = "square 0.0 1.0 0.0";

fn ffi() -> ForeignRegistry<f32> {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    register::register_foreign_filters(&mut ffi);
    ffi
}

#[test]
fn atan2_over_buffers_is_elementwise() {
    // `atan2 a b : Buffer` is a curried value function over buffers
    // (elementwise). Feeding a known constant pair: (1.0, 1.0) → π/4.
    // The fixture must NAME its module. A headerless file IS `module Main`
    // (Haskell 2010 §5.1), whose `main` owes `IO t` — and `atan2` over buffers
    // yields a `FixedBuffer`, which GHC 9.10.3 rejects as `No instance for
    // Fractional (IO t0)` when it is the entry. A module named `Test` has no
    // such contract.
    let src = format!("module Test where\nmain = atan2 ({DC_ONE}) ({DC_ONE});");
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ffi();
    let prog = eval_with(decls, expr, ffi).unwrap();
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 64];
    assert!(prog.copy_buffer(r, &mut out));
    let expect = std::f32::consts::FRAC_PI_4;
    assert!(
        (out[0] - expect).abs() < 1e-4,
        "atan2(1,1) must be π/4, got {}",
        out[0]
    );
    assert!(out.iter().all(|v| (v - expect).abs() < 1e-4));
}

#[test]
fn atan2_in_value_position_lowers_to_buffer_bin() {
    // `atan2` over buffers lowers to `ValueBufferBin(Atan2)` — the curried
    // binary value function emits the buffer bin op when an operand is a
    // Buffer (here both, from the two DC generators).
    use crate::ir::{Atom, Op, Rhs, Stmt};
    use crate::lower::lower_with_cafs;

    // A named module: a headerless file is `Main`, whose `main :: IO t`.
    let src = format!("module Test where\nmain = atan2 ({DC_ONE}) ({DC_ONE});");
    let toks = crate::lexer::tokenize(&src).unwrap();
    let mut prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    // `square` is an ordinary catalog name the source IMPORTS (§5.3); this test
    // types a parsed fragment directly, so it states the dependency.
    crate::add_import(&mut prog, crate::tests::CATALOG_MODULE);
    let typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    let ir = lower_with_cafs(&typed).unwrap();
    assert!(
        ir.entry_body()
            .expect("entry track")
            .blocks_ref()
            .iter()
            .chain(ir.fragments.iter().flat_map(|f| f.blocks_ref()))
            .flat_map(|b| &b.instrs)
            .any(|i| matches!(
                i,
                Stmt::Let {
                    rhs: Rhs::Prim {
                        op: Op::BufferBin(crate::ir::BinArith::Atan2),
                        ..
                    },
                    ..
                }
            )),
        "atan2 must lower to ValueBufferBin(Atan2)"
    );
}
