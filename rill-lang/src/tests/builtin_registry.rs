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
