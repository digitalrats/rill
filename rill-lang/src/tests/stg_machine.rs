//! STG backend machine tests: explicit frames, forcing, memoization, fault
//! unwinding, and materialization.

use crate::backend::stg::ir::{
    CoreBlock, CoreBody, CoreDecl, CoreFragment, CoreProgram, FuncDef, FuncId, FuncKind, FuncTable,
    Prim, StgOp, StgStmt,
};
use crate::ir::{Alt, Atom, Fault, Lit, Term};
use crate::program::WorldConfig;
use crate::vm::Vm;

fn empty_vm() -> Vm<f32, 256> {
    Vm::<f32, 256>::new(WorldConfig::default())
}

fn compile_test_program() -> CoreProgram {
    let ir = crate::compile_eval::<f32, 256>(
        "double = \\x -> x * 2.0",
        "double (1.0 + 2.0)",
        crate::Mode::Complete,
    )
    .expect("compile test IR");
    CoreProgram::from_ir(&ir)
}

#[test]
fn stg_machine_constructs_case_and_halts() {
    // A hand-built core program: one declaration whose entry block builds a
    // 2-field constructor `Sum(0, [I# 7, I# 8])`, cases on its tag and returns
    // field 1 in the matching alternative.
    let constructor = FuncId(0);
    let prog = CoreProgram {
        funcs: FuncTable {
            funcs: vec![FuncDef {
                name: "__ctor#0".into(),
                arity: 2,
                kind: FuncKind::Builtin {
                    symbol: "__ctor#0".into(),
                },
            }],
        },
        decls: vec![CoreDecl {
            name: "main".into(),
            fragment: Some(CoreFragment {
                ty: crate::ir::FragmentIr::test_ty(),
                body: CoreBody::Blocks {
                    blocks: vec![
                        CoreBlock {
                            stmts: vec![StgStmt {
                                dst: Some(0),
                                op: StgOp::Call(constructor),
                                args: vec![Atom::Lit(Lit::Int(7)), Atom::Lit(Lit::Int(8))],
                            }],
                            term: Term::Case {
                                scrut: Atom::Reg(0),
                                alts: vec![
                                    Alt {
                                        tag: Some(1),
                                        target: 2,
                                    },
                                    Alt {
                                        tag: Some(0),
                                        target: 1,
                                    },
                                ],
                            },
                        },
                        CoreBlock {
                            stmts: vec![StgStmt {
                                dst: Some(1),
                                op: StgOp::Copy,
                                args: vec![Atom::Lit(Lit::Int(42))],
                            }],
                            term: Term::Halt,
                        },
                        CoreBlock {
                            stmts: vec![],
                            term: Term::Halt,
                        },
                    ],
                    entry: 0,
                },
                num_value_regs: 4,
                num_capture_cells: 0,
            }),
        }],
        fragments: vec![],
        array_hole_frag: None,
        suspends_calls: false,
        param_names: Vec::new(),
    };
    let mut vm = empty_vm();
    let r = crate::backend::stg::machine::run_core_for_tests(&prog, &mut vm, "main")
        .expect("machine evaluates");
    let v = crate::backend::stg::materialize::materialize(&prog, &mut vm, r).expect("materialize");
    assert_eq!(
        crate::backend::stg::materialize::int_payload(&v),
        Some(42),
        "case must select the tag-0 branch: got {v:?}"
    );
}

#[test]
fn stg_machine_applies_closure_captures_and_argument() {
    // `double = \x -> x * 2.0; entry = double (1.0 + 2.0)` compiles a closure
    // with one argument and a lazy call chain; the new machine evaluates it to
    // 6.0.
    let prog = compile_test_program();
    let mut vm = empty_vm();
    let r = crate::backend::stg::machine::run_core_for_tests(&prog, &mut vm, "entry")
        .expect("machine evaluates");
    let v = crate::backend::stg::materialize::materialize(&prog, &mut vm, r).expect("materialize");
    let payload = crate::backend::stg::materialize::double_payload(&v);
    assert_eq!(payload, Some(6.0), "closure application: got {v:?}");
}

#[test]
fn stg_force_frame_forces_bang() {
    // A strict binding (`let !x = error "boom" in x`) must fault even though x
    // is never used in a strict position later; forcing happens at the bang.
    let ir = crate::compile_eval::<f32, 256>(
        "",
        "let !x = error \"boom\" in 1.0",
        crate::Mode::Complete,
    )
    .expect("compile");
    let prog = CoreProgram::from_ir(&ir);
    let mut vm = empty_vm();
    let res = crate::backend::stg::machine::run_core_for_tests(&prog, &mut vm, "entry");
    match res {
        Err(Fault::User { message }) => assert_eq!(message, "boom"),
        other => panic!("expected the bang to force the error, got {other:?}"),
    }
}

#[test]
fn stg_force_timing_matches_old_backend() {
    // An unused lazy binding (`let x = error "boom" in 1.0`) must NOT fault in
    // the new backend, matching the old evaluator.
    let ir =
        crate::compile_eval::<f32, 256>("", "let x = error \"boom\" in 1.0", crate::Mode::Complete)
            .expect("compile");
    let prog = CoreProgram::from_ir(&ir);
    let mut vm = empty_vm();
    let r = crate::backend::stg::machine::run_core_for_tests(&prog, &mut vm, "entry")
        .expect("lazy binding must not be forced");
    let v = crate::backend::stg::materialize::materialize(&prog, &mut vm, r).expect("materialize");
    assert_eq!(
        crate::backend::stg::materialize::double_payload(&v),
        Some(1.0),
        "unused lazy binding: got {v:?}"
    );
}

#[test]
fn stg_fault_unwinds_frames_once() {
    // A fault inside a nested application unwinds the machine and leaves no
    // registers or frames behind.
    let ir = crate::compile_eval::<f32, 256>(
        "f = \\x -> error \"boom\"",
        "f 1.0",
        crate::Mode::Complete,
    )
    .expect("compile");
    let prog = CoreProgram::from_ir(&ir);
    let mut vm = empty_vm();
    let res = crate::backend::stg::machine::run_core_for_tests(&prog, &mut vm, "entry");
    assert!(matches!(res, Err(Fault::User { .. })), "got {res:?}");
    assert!(vm.machine.frames.is_empty(), "frame stack must be empty");
}

#[test]
fn stg_thunk_update_and_black_hole() {
    // A shared lazy binding is memoized; forcing it twice yields the same value.
    let ir =
        crate::compile_eval::<f32, 256>("", "let x = 1.0 + 2.0 in x + x", crate::Mode::Complete)
            .expect("compile");
    let prog = CoreProgram::from_ir(&ir);
    let mut vm = empty_vm();
    let r = crate::backend::stg::machine::run_core_for_tests(&prog, &mut vm, "entry")
        .expect("shared thunk evaluates");
    let v = crate::backend::stg::materialize::materialize(&prog, &mut vm, r).expect("materialize");
    assert_eq!(
        crate::backend::stg::materialize::double_payload(&v),
        Some(6.0),
        "x + x with shared x: got {v:?}"
    );

    // A self-cycle is bottom, not a hang.
    let ir = crate::compile_eval::<f32, 256>("", "let a = a in a", crate::Mode::Complete)
        .expect("compile");
    let prog = CoreProgram::from_ir(&ir);
    let mut vm = empty_vm();
    let res = crate::backend::stg::machine::run_core_for_tests(&prog, &mut vm, "entry");
    match res {
        Ok(r) => {
            let v = crate::backend::stg::materialize::materialize(&prog, &mut vm, r)
                .expect("materialize");
            assert_eq!(
                v,
                crate::backend::stg::materialize::MaterializedValue::Bottom
            );
        }
        Err(Fault::Exhausted { .. }) => {
            // The old path reports arena exhaustion for an unbounded cycle; a
            // clean bottom is preferred, but never a hang.
        }
        other => panic!("expected bottom/exhaustion for `a = a`, got {other:?}"),
    }
}

#[test]
fn stg_test_runner_smoke_eval_materialize() {
    use crate::test_runner::TestRunner;
    let mut runner = TestRunner::<f32, 256>::from_source(
        "double = \\x -> x * 2.0",
        "double (1.0 + 2.0)",
        crate::Mode::Complete,
        WorldConfig::default(),
    )
    .expect("compile");
    let r = runner.eval("entry").expect("eval");
    assert_eq!(runner.result(), Some(r));
    let v = runner.materialize(r).expect("materialize");
    assert_eq!(
        crate::backend::stg::materialize::double_payload(&v),
        Some(6.0),
        "TestRunner materializes the evaluated expression: {v:?}"
    );
}
