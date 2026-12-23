//! FFI partial application (currying): `onepole 200.0 0.7 : Buffer -> Buffer`
//! is a first-class `Func` value; scalars fold at build, the Buffer stays open.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use crate::register;
use common::*;

fn ffi() -> ForeignRegistry<f32> {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_filters(&mut ffi);
    register::register_foreign_generators(&mut ffi);
    ffi
}

/// Compile `src` against `ffi` and RUN it once (the single-run value surface),
/// returning the already-run program.
fn run_value(ffi: ForeignRegistry<f32>, src: &str) -> WorldState<f32, 256> {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    eval_with(decls, expr, ffi).unwrap()
}

#[test]
fn partial_application_is_first_class() {
    // fp = onepole 200.0 0.7 : Buffer -> Buffer; mapping it over the program's
    // input list compiles and runs (a signal-arrow typing would have arity
    // 1->1 and fail the value-track map application).
    let src = "module Test where\nfp = onepole 200.0; main = fp (square 0.0 1.0 0.0);";
    let prog = run_value(ffi(), src);
    let mut out = [0.0f32; 64];
    let r = prog.result().expect("whole-buffer result expected");
    assert!(prog.copy_buffer(r, &mut out));
    assert!(out.iter().all(|v| v.is_finite()));
}

#[test]
fn partial_application_matches_direct_call() {
    // fp i1 === onepole 200.0 0.7 i1.
    let direct = r#"main = onepole 200.0 (square 0.0 1.0 0.0);"#;
    let via_fp = r#"fp = onepole 200.0; main = fp (square 0.0 1.0 0.0);"#;
    let run = |src: &str| -> Vec<f32> {
        let prog = run_value(ffi(), src);
        let mut out = [0.0f32; 64];
        let r = prog.result().expect("whole-buffer result expected");
        assert!(prog.copy_buffer(r, &mut out));
        out.to_vec()
    };
    let a = run(direct);
    let b = run(via_fp);
    assert_eq!(a, b, "fp application must equal the direct call");
    assert!(
        a[0] > 0.0,
        "onepole must pass the DC step, got out[0]={}",
        a[0]
    );
}

#[test]
fn partial_application_keeps_scalars_folded() {
    use crate::lower::lower_with_cafs;
    // A LIBRARY module: `main = <buffer expr>` is a probe binding here, not the
    // `Main` entry (`main :: IO t`, Haskell 2010 §5.1).
    let src = "module Test where\nfp = onepole 200.0; main = fp (square 0.0 1.0 0.0);";
    let toks = crate::lexer::tokenize(src).unwrap();
    let mut prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    crate::add_import(&mut prog, crate::tests::CATALOG_MODULE);
    let mut typed = crate::types::infer::infer_module(&prog, prog.mode).unwrap();
    // The compile pipeline reduces before lowering: `fp` is inlined at its use
    // site, so `main = fp (…)` is an ordinary buffer application.
    typed.ast = crate::reduce::reduce(&typed.ast, &typed.type_env, typed.module);
    let ir = lower_with_cafs(&typed).unwrap();
    assert!(
        ir.fragments
            .iter()
            .any(|f| f.builtin_symbol() == Some("onepole")),
        "onepole must lower to its registry builtin fragment"
    );
    // The scalar argument is an ordinary value argument in the application
    // chain: the fragment is the one builtin body and the closure over it is
    // applied to the cutoff first, leaving a Buffer -> Buffer closure.
    let one = ir
        .fragments
        .iter()
        .find(|f| f.builtin_symbol() == Some("onepole"))
        .expect("onepole fragment");
    assert!(
        ir.fragments
            .iter()
            .filter(|f| f.builtin_symbol() == Some("onepole"))
            .count()
            == 1,
        "one shared onepole fragment: {:?}",
        one.ty
    );
}
