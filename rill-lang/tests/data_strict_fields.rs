//! Haskell 2010 strict data fields: `data P = P { x: !Double, y: Double }` and
//! `data T = C !Int` force their arguments to WHNF at construction. A lazy
//! field stores the argument as a thunk, unforced; strictness never changes
//! the result of a terminating program.

pub mod common;

use common::*;
use rill_lang::arena::{ArenaRef, Value};
use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;

/// Compile `src`, run it once under `mode`, and return the world plus the
/// single run result's arena ref.
fn eval_main(src: &str, mode: Mode) -> (WorldState<f32, 256>, ArenaRef) {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_mode::<256>(decls, expr, ForeignRegistry::new(), mode)
        .unwrap_or_else(|e| panic!("run failed: {e}\nsrc:\n{src}"));
    let v = prog.result().expect("the run must produce a single result");
    (prog, v)
}

#[test]
fn strict_record_field_divergence_is_bottom() {
    // `a = a` diverges; a strict `x` must force it AT CONSTRUCTION. In this
    // VM bottom is a first-class value: the force detects the divergence and
    // the field ends up WHNF (`Bottom`) — never an observable thunk.
    let (prog, v) = eval_main(
        "data P = P { x :: !Double, y :: Double }; a = a; main = P { x = a, y = 1.0 }",
        Mode::Complete,
    );
    let fields = match prog.arena().get(v).unwrap() {
        Value::Sum(_, fs) => fs.clone(),
        other => panic!("expected a Record, got {other:?}"),
    };
    match prog.arena().get(fields[0]).unwrap() {
        Value::Bottom => {}
        other => {
            panic!("expected the strict field to be Bottom (forced at construction), got {other:?}")
        }
    }
    match prog.arena().get(fields[1]).unwrap() {
        Value::DoubleHash(y) => assert_eq!(*y, 1.0),
        other => panic!("expected y = 1.0, got {other:?}"),
    }
}

#[test]
fn lazy_record_field_stores_divergence_unforced() {
    // The SAME program without `!` on `x` stores the SUSPENDED computation:
    // the record is WHNF, the field is a thunk. This pins that strictness is
    // per-field, not whole-ctor.
    let (prog, v) = eval_main(
        "data P = P { x :: Double, y :: Double }; a = a; main = P { x = a, y = 1.0 }",
        Mode::Complete,
    );
    let fields = match prog.arena().get(v).unwrap() {
        Value::Sum(_, fs) => fs.clone(),
        other => panic!("expected a Record, got {other:?}"),
    };
    match prog.arena().get(fields[0]).unwrap() {
        Value::Callable { cell: Some(_), .. } => {}
        other => panic!("expected an unforced thunk in the lazy field, got {other:?}"),
    }
}

#[test]
fn strict_sum_ctor_divergence_is_bottom() {
    let (prog, v) = eval_main(
        "data Opt = Has !Double | None; a = a; main = Has a",
        Mode::Complete,
    );
    let payload = match prog.arena().get(v).unwrap() {
        Value::Sum(0, ps) => ps.clone(),
        other => panic!("expected Sum(0, _), got {other:?}"),
    };
    match prog.arena().get(payload[0]).unwrap() {
        Value::Bottom => {}
        other => panic!(
            "expected the strict payload to be Bottom (forced at construction), got {other:?}"
        ),
    }
}

#[test]
fn lazy_sum_ctor_stores_payload_unforced() {
    let (prog, v) = eval_main(
        "data Opt = Has Double | None; a = a; main = Has a",
        Mode::Complete,
    );
    let payload = match prog.arena().get(v).unwrap() {
        Value::Sum(0, ps) => ps.clone(),
        other => panic!("expected Sum(0, _), got {other:?}"),
    };
    match prog.arena().get(payload[0]).unwrap() {
        Value::Callable { cell: Some(_), .. } => {}
        other => panic!("expected an unforced thunk in the lazy payload, got {other:?}"),
    }
}

fn compile_ir(src: &str, mode: Mode) -> rill_lang::Ir {
    // A LIBRARY module, so `main = <scalar>` is an ordinary binding: a
    // headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t` and would stop at the entry contract before the behaviour these
    // tests measure.
    let src = format!("module Test where\n{src}");
    let tokens = rill_lang::lexer::tokenize(&src).expect("lex");
    let mut program = rill_lang::parser::parse(&tokens, src.as_bytes()).expect("parse");
    program.mode = mode;
    let typed = rill_lang::types::infer::infer_module(&program, mode).expect("infer");
    rill_lang::lower::lower_with_cafs(&typed, &typed.cafs).expect("lower")
}

/// Count the `ValueForce` instructions in a lowered program, fragments included.
fn force_count(ir: &rill_lang::Ir) -> usize {
    ir.entry_body()
        .expect("entry track")
        .blocks_ref()
        .iter()
        .chain(ir.fragments.iter().flat_map(|f| f.blocks_ref()))
        .flat_map(|b| &b.instrs)
        .filter(|i| matches!(i, rill_lang::ir::ValueInstr::ValueForce { .. }))
        .count()
}

#[test]
fn strict_record_field_emits_value_force() {
    let ir = compile_ir(
        "data P = P { x :: !Double, y :: Double }; p = P { x = 1.0, y = 2.0 }; main = p.y",
        Mode::Complete,
    );
    assert_eq!(force_count(&ir), 1);
}

#[test]
fn lazy_record_field_emits_no_force() {
    let ir = compile_ir(
        "data P = P { x :: Double, y :: Double }; p = P { x = 1.0, y = 2.0 }; main = p.y",
        Mode::Complete,
    );
    assert_eq!(force_count(&ir), 0);
}

#[test]
fn strict_sum_payload_emits_value_force() {
    assert_eq!(
        force_count(&compile_ir(
            "data T = C !Double; main = C 1.5",
            Mode::Complete
        )),
        1
    );
    assert_eq!(
        force_count(&compile_ir(
            "data T = C Double; main = C 1.5",
            Mode::Complete
        )),
        0
    );
}

#[test]
fn strict_fields_are_behavioral_noop_in_strict_mode() {
    // `MODE strict` with strict data fields is behaviorally identical to no
    // `!`: the emitted force is a VM no-op (registers already hold WHNF).
    let (prog, v) = eval_main(
        "data P = P { x :: !Double, y :: Double }; p = P { x = 1.0, y = 2.0 }; main = p.y",
        Mode::Strict,
    );
    match prog.arena().get(v).unwrap() {
        Value::DoubleHash(y) => assert_eq!(*y, 2.0),
        other => panic!("expected Double(2.0) in strict mode, got {other:?}"),
    }
    let (prog, v) = eval_main(
        "data T = C !Double; main = case C 2.0 of { C x -> x }",
        Mode::Strict,
    );
    match prog.arena().get(v).unwrap() {
        Value::DoubleHash(x) => assert_eq!(*x, 2.0),
        other => {
            panic!("expected Double(2.0) from a strict ctor case in strict mode, got {other:?}")
        }
    }
}

#[test]
fn strict_and_lazy_fields_agree_when_value_terminates() {
    // Strictness changes WHEN evaluation happens, never the result.
    let (prog, v) = eval_main(
        "data P = P { x :: Double, y :: Double }; p = P { x = 2.0, y = 3.0 }; main = p.y",
        Mode::Complete,
    );
    match prog.arena().get(v).unwrap() {
        Value::DoubleHash(y) => assert_eq!(*y, 3.0),
        other => panic!("expected Double(3.0) with lazy x, got {other:?}"),
    }
    let (prog, v) = eval_main(
        "data P = P { x :: !Double, y :: Double }; p = P { x = 2.0, y = 3.0 }; main = p.y",
        Mode::Complete,
    );
    match prog.arena().get(v).unwrap() {
        Value::DoubleHash(y) => assert_eq!(*y, 3.0),
        other => panic!("expected Double(3.0) with strict x, got {other:?}"),
    }
}
