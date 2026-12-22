//! The symbol-keyed builtin registry: metadata lookup, uniqueness, unknown
//! symbol faults, and coverage of every compiler-declared primitive.

use crate::ast::{Decl, ForeignBody};
use crate::backend::registry::{all_meta, invoke, meta, Capabilities, ProgramView};
use crate::backend::stg::runtime::PrimResult;
use crate::ir::Fault;
use crate::mode::Mode;
use crate::program::WorldConfig;
use crate::types::ty::TypeEnv;
use crate::vm::Vm;

fn legacy_ir(decls: &str, expr: &str) -> crate::ir::Ir {
    crate::compile_eval::<f32, 256>(decls, expr, Mode::Complete).expect("compile legacy IR")
}

fn empty_vm() -> Vm<f32, 256> {
    Vm::<f32, 256>::new(WorldConfig::default())
}

#[test]
fn registry_meta_lookup_and_uniqueness() {
    let mut seen = std::collections::HashSet::new();
    for m in all_meta() {
        assert!(
            seen.insert(m.symbol),
            "builtin symbol `{}` appears twice in the registry",
            m.symbol
        );
        assert!(!m.symbol.is_empty(), "a builtin symbol must not be empty");
    }
    let add = meta("__add_int").expect("`__add_int` is a registered builtin");
    assert_eq!(add.arity, 2, "`__add_int` takes two operands");
    assert_eq!(add.capabilities, Capabilities::Pure);
    let show = meta("__show_int").expect("`__show_int` is a registered builtin");
    assert_eq!(show.arity, 1, "`__show_int` takes one operand");
    assert_eq!(show.capabilities, Capabilities::Pure);
    assert!(meta("__no_such_symbol").is_none());
}

#[test]
fn registry_unknown_symbol_faults() {
    let ir = legacy_ir("", "1.0");
    let mut vm = empty_vm();
    let out = invoke("__no_such_symbol", ProgramView::Legacy(&ir), &mut vm, &[]);
    match out {
        PrimResult::Fault(Fault::User { message }) => assert!(
            message.contains("__no_such_symbol"),
            "the fault must name the unknown symbol, got: {message}"
        ),
        _ => panic!("an unknown builtin symbol must fault with a user fault"),
    }
}

#[test]
fn registry_every_compiler_symbol_is_present() {
    let env = TypeEnv::with_builtins_mode(Mode::Complete);
    let mut checked = 0usize;
    for (id, module) in env.modules.iter() {
        let name = env.module_name(*id);
        if name != "RLC.base" && name != "RLC.Internal.ST" {
            continue;
        }
        for decl in &module.bodies {
            let Decl::Foreign { name, body, .. } = decl else {
                continue;
            };
            let symbol = match body {
                ForeignBody::Host { symbol } => symbol.clone(),
                _ => name.clone(),
            };
            assert!(
                meta(&symbol).is_some(),
                "compiler primitive `{name}` (symbol `{symbol}` in {module_name}) has no registry entry",
                module_name = name
            );
            checked += 1;
        }
    }
    assert!(
        checked >= 70,
        "expected the compiler's primitive declarations, checked only {checked}"
    );
}

/// Dispatch a pure numeric builtin through the registry itself (not the legacy
/// bridge): `__add_int 1 2` produces a lifted `Int` 3.
#[test]
fn registry_invokes_pure_numeric_builtin() {
    use crate::backend::stg::prim::{alloc_int, un_int};

    let ir = legacy_ir("", "1.0");
    let mut vm = empty_vm();
    vm.seat(&ir).expect("seat the VM");
    let a = alloc_int(&mut vm, 1).expect("alloc Int");
    let b = alloc_int(&mut vm, 2).expect("alloc Int");
    let out = invoke("__add_int", ProgramView::Legacy(&ir), &mut vm, &[a, b]);
    match out {
        PrimResult::Value(r) => {
            assert_eq!(
                un_int(&vm.heap.arena, r),
                Some(3),
                "1 + 2 through the registry"
            );
        }
        _ => panic!("`__add_int` must return a value"),
    }
}

/// The runtime-layer entry (`stg::runtime::run_symbol`) dispatches by symbol
/// through the same registry, so both backends share one invocation path.
#[test]
fn runtime_run_symbol_uses_the_registry() {
    use crate::backend::stg::prim::{alloc_int, un_int};
    use crate::backend::stg::runtime::run_symbol;

    let prog = crate::backend::stg::ir::CoreProgram::empty();
    let mut vm = empty_vm();
    vm.seat(&legacy_ir("", "1.0")).expect("seat the VM");
    let a = alloc_int(&mut vm, 4).expect("alloc Int");
    let b = alloc_int(&mut vm, 5).expect("alloc Int");
    match run_symbol("__mul_int", &prog, &mut vm, &[a, b]) {
        PrimResult::Value(r) => assert_eq!(un_int(&vm.heap.arena, r), Some(20)),
        _ => panic!("`__mul_int` must return a value"),
    }
}

#[test]
fn foreign_body_is_symbol_only() {
    let src = "module Test where\nforeign foo : Double -> Double;\n";
    let toks = crate::lexer::tokenize(src).expect("lex");
    let prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
    let decl = prog.decl_named("foo").expect("`foo` is declared");
    match decl {
        Decl::Foreign { body, .. } => match body {
            ForeignBody::Host { symbol } => assert_eq!(symbol, "foo"),
            _ => panic!("a parsed `foreign` declaration must carry `ForeignBody::Host`"),
        },
        _ => panic!("`foo` must be a `Decl::Foreign`"),
    }
    let env = TypeEnv::with_builtins_mode(Mode::Complete);
    let compiler = env
        .module_named(crate::types::ty::COMPILER_MODULE)
        .expect("RLC.base exists");
    let (_, decl) = env
        .value_decl("__add_int", compiler)
        .expect("`__add_int` is declared in RLC.base");
    match decl {
        Decl::Foreign { body, sig, .. } => {
            match body {
                ForeignBody::Host { symbol } => assert_eq!(symbol, "__add_int"),
                _ => panic!("a compiler primitive must be symbol-only"),
            }
            assert!(
                matches!(sig, crate::ast::TypeExpr::TFunc(_, _)),
                "`__add_int` must have a declared function signature"
            );
        }
        _ => panic!("`__add_int` must be a `Decl::Foreign`"),
    }
}

#[test]
fn builtin_decl_answers_for_builtin_symbols() {
    let env = TypeEnv::with_builtins_mode(Mode::Complete);
    let compiler = env
        .module_named(crate::types::ty::COMPILER_MODULE)
        .expect("RLC.base exists");
    assert!(
        env.builtin_decl("__add_int", compiler).is_some(),
        "`__add_int` must be a builtin declaration"
    );
    assert_eq!(
        env.binding_count("__add_int", crate::types::ty::NameSpace::Var),
        1,
        "`__add_int` is declared once, in RLC.base"
    );
}

#[test]
fn primitive_call_types_from_declared_signature() {
    // `__gcd` and `show (1 :: Int)` still type and evaluate with the op enums
    // out of the typing path: the declared signature is the authority.
    let ok = crate::compile_eval::<f32, 256>("", "gcd 12 18", Mode::Complete);
    assert!(ok.is_ok(), "`gcd 12 18` must type from declared signatures");
    let ok = crate::compile_eval::<f32, 256>("", "show (1 :: Int)", Mode::Complete);
    assert!(
        ok.is_ok(),
        "`show (1 :: Int)` must type from declared signatures"
    );
}

fn program_ops(ir: &crate::ir::Ir) -> Vec<&crate::ir::Op> {
    let mut out = Vec::new();
    for f in &ir.fragments {
        for b in f.blocks_ref() {
            for s in &b.instrs {
                if let crate::ir::Stmt::Let {
                    rhs: crate::ir::Rhs::Prim { op, .. },
                    ..
                } = s
                {
                    out.push(op);
                }
            }
        }
    }
    for d in &ir.decls {
        if let Some(f) = &d.fragment {
            for b in f.blocks_ref() {
                for s in &b.instrs {
                    if let crate::ir::Stmt::Let {
                        rhs: crate::ir::Rhs::Prim { op, .. },
                        ..
                    } = s
                    {
                        out.push(op);
                    }
                }
            }
        }
    }
    out
}

#[test]
fn ir_call_uses_builtin_table() {
    let ir = legacy_ir("f x = x + 1.0", "f 2.0");
    let ops = program_ops(&ir);
    // The arithmetic call references its builtin through an ordinary closure
    // over a builtin fragment (`FragmentBody::Builtin { symbol }`); the
    // fragment's TYPE states how many arguments it takes.
    let add_frag = ir
        .fragments
        .iter()
        .position(|f| f.builtin_symbol() == Some("__add_double"));
    assert!(
        add_frag.is_some(),
        "the compiled arithmetic must intern a builtin fragment for `__add_double`"
    );
    let mut closures = Vec::new();
    for f in ir.fragments.iter() {
        for b in f.blocks_ref() {
            for s in &b.instrs {
                if let crate::ir::Stmt::Let {
                    rhs:
                        crate::ir::Rhs::Closure {
                            fragment, captures, ..
                        },
                    ..
                } = s
                {
                    closures.push((*fragment, captures.is_empty()));
                }
            }
        }
    }
    assert!(
        closures.iter().any(|(frag, empty)| *empty
            && ir.fragments.get(*frag as usize).is_some_and(|f| f.builtin_symbol() == Some("__add_double"))),
        "the arithmetic call must reference the builtin through an ordinary closure over its fragment: {closures:?}"
    );
    assert!(
        !ops.iter().any(|op| matches!(
            op,
            crate::ir::Op::Builtin(_)
                | crate::ir::Op::Effect(_)
                | crate::ir::Op::CreateBuiltinCallable(_)
        )),
        "the compiled arithmetic must not emit any legacy op variant, got {ops:?}"
    );
    let prog = crate::backend::stg::ir::CoreProgram::from_ir(&ir);
    assert!(
        prog.funcs.funcs.iter().any(|f| {
            matches!(&f.kind, crate::backend::stg::ir::FuncKind::Closure { .. })
                && prog
                    .fragments
                    .iter()
                    .any(|cf| cf.builtin_symbol() == Some("__add_double"))
        }),
        "STG function table must carry a closure over the `__add_double` builtin fragment"
    );
}

#[test]
fn stg_builtin_symbol_call_runs() {
    use crate::backend::stg::machine::run_core_for_tests;
    use crate::backend::stg::materialize::{int_payload, materialize};

    let ir = legacy_ir("", "(1 :: Int) + 2");
    let prog = crate::backend::stg::ir::CoreProgram::from_ir(&ir);
    let mut vm = empty_vm();
    let r = run_core_for_tests(&prog, &mut vm, "entry").expect("run");
    let v = materialize(&prog, &mut vm, r).expect("materialize");
    assert_eq!(
        int_payload(&v),
        Some(3),
        "(1 :: Int) + 2 through the STG builtin table"
    );
}

#[test]
fn partial_builtin_curries_by_symbol() {
    use crate::backend::stg::ir::{
        CoreBlock, CoreBody, CoreDecl, CoreFragment, CoreProgram, FuncDef, FuncId, FuncKind,
        FuncTable, StgOp, StgStmt,
    };
    use crate::backend::stg::machine::run_core_for_tests;
    use crate::backend::stg::materialize::{double_payload, materialize};
    use crate::ir::{Atom, Lit, Term};

    let builtin = FuncId(0);
    let prog = CoreProgram {
        funcs: FuncTable {
            funcs: vec![FuncDef {
                name: "__add_double".into(),
                arity: 2,
                kind: FuncKind::Builtin {
                    symbol: "__add_double".into(),
                },
            }],
        },
        decls: vec![CoreDecl {
            name: "main".into(),
            fragment: Some(CoreFragment {
                ty: crate::ir::FragmentIr::test_ty(),
                body: CoreBody::Blocks {
                    blocks: vec![CoreBlock {
                        stmts: vec![
                            StgStmt {
                                dst: Some(0),
                                op: StgOp::Call(builtin),
                                args: vec![],
                            },
                            StgStmt {
                                dst: Some(1),
                                op: StgOp::Apply { lazy: false },
                                args: vec![Atom::Reg(0), Atom::Lit(Lit::Double(1.5))],
                            },
                            StgStmt {
                                dst: Some(2),
                                op: StgOp::Apply { lazy: false },
                                args: vec![Atom::Reg(1), Atom::Lit(Lit::Double(2.5))],
                            },
                        ],
                        term: Term::Halt,
                    }],
                    entry: 0,
                },
                num_value_regs: 3,
                num_capture_cells: 0,
            }),
        }],
        fragments: vec![],
        array_hole_frag: None,
        suspends_calls: false,
        param_names: Vec::new(),
    };
    let mut vm = empty_vm();
    vm.seat(&legacy_ir("", "1.0")).expect("seat");
    // The hand-built program needs 3 value registers; the seated scalar IR
    // only sizes 2.
    vm.machine.value_regs.resize(16, None);
    vm.machine.value_regs_top = 3;
    let r = run_core_for_tests(&prog, &mut vm, "main").expect("run");
    let v = materialize(&prog, &mut vm, r).expect("materialize");
    assert_eq!(
        double_payload(&v),
        Some(4.0),
        "a partially applied builtin callable must curry by symbol"
    );
}

#[test]
fn unknown_builtin_symbol_faults_cleanly() {
    use crate::backend::stg::ir::{
        CoreBlock, CoreBody, CoreDecl, CoreFragment, CoreProgram, FuncDef, FuncId, FuncKind,
        FuncTable, StgOp, StgStmt,
    };
    use crate::backend::stg::machine::run_core_for_tests;
    use crate::ir::Term;

    let func = FuncId(0);
    let prog = CoreProgram {
        funcs: FuncTable {
            funcs: vec![FuncDef {
                name: "__nope".into(),
                arity: 0,
                kind: FuncKind::Builtin {
                    symbol: "__nope".into(),
                },
            }],
        },
        decls: vec![CoreDecl {
            name: "main".into(),
            fragment: Some(CoreFragment {
                ty: crate::ir::FragmentIr::test_ty(),
                body: CoreBody::Blocks {
                    blocks: vec![CoreBlock {
                        stmts: vec![StgStmt {
                            dst: Some(0),
                            op: StgOp::Call(func),
                            args: vec![],
                        }],
                        term: Term::Halt,
                    }],
                    entry: 0,
                },
                num_value_regs: 1,
                num_capture_cells: 0,
            }),
        }],
        fragments: vec![],
        array_hole_frag: None,
        suspends_calls: false,
        param_names: Vec::new(),
    };
    let mut vm = empty_vm();
    vm.seat(&legacy_ir("", "1.0")).expect("seat");
    match run_core_for_tests(&prog, &mut vm, "main") {
        Err(Fault::User { message }) => assert!(
            message.contains("__nope"),
            "unknown builtin symbol fault must name the symbol, got: {message}"
        ),
        other => panic!("expected a clean user fault naming `__nope`, got {other:?}"),
    }
}

/// A literal pattern is a call of the `Eq` class method: Haskell 2010 §3.17.2
/// defines `f 2 = …` as `f x = if x == 2 then … else …`, so lowering emits
/// the `__eq_*` builtin fragment through the ordinary method path and has no
/// dedicated comparison instruction.
#[test]
fn literal_patterns_compare_through_eq_method() {
    let ir = legacy_ir("f 2 = 1.0; f _ = 2.0", "f 2");
    assert!(
        ir.fragments
            .iter()
            .any(|f| f.builtin_symbol() == Some("__eq_integer")),
        "the numeric literal pattern must call `Eq Integer`'s `(==)` (`__eq_integer`), got {:?}",
        ir.fragments
            .iter()
            .filter_map(|f| f.builtin_symbol())
            .collect::<Vec<_>>()
    );
    assert!(
        !program_ops(&ir)
            .iter()
            .any(|op| matches!(op, crate::ir::Op::Compare(_))),
        "no dedicated comparison op may remain for a literal pattern"
    );
}
