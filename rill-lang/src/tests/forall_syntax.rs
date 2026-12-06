#[path = "../tests/common/mod.rs"]
mod common;

use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::lexer::tokenize;
use crate::mode::Mode;
use crate::parser::parse;
use crate::render::render;
use crate::CompileError;
use common::*;

/// Compile and evaluate the `main` expression of `src` in a single run,
/// returning its numeric value.
///
/// Value arithmetic preserves the `Int` track (an `Int` operand stays `Int`),
/// so an instance body that adds projected integer fields yields `Int` while a
/// float-literal body yields `Double`; both are compared as `f64`.
fn run(src: &str) -> f64 {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).expect("the program must compile and run");
    let v = prog.result().expect("the run must produce a single result");
    // A LIFTED scalar is a constructor (`D#`/`I#`), so the number is one
    // projection down; an `Integer` is a sum too, and decodes to a number.
    let value = prog.arena().get(v).unwrap();
    match (un_double(&prog, value), un_int(&prog, value)) {
        (Some(x), _) => x,
        (None, Some(i)) => i as f64,
        _ => f64::from(
            common::integer_value(&prog, value)
                .to_string()
                .parse::<f64>()
                .unwrap_or_else(|_| panic!("expected a number, got {value:?}")),
        ),
    }
}

#[test]
fn forall_parses_and_roundtrips() {
    let src = "class C a where { f :: forall b. a -> b -> a; }; probe = 1.0;";
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes());
    assert!(
        prog.is_ok(),
        "forall in a type expression must parse: {prog:?}"
    );

    let out = render(&prog.unwrap()).unwrap();
    assert!(
        out.contains("forall b."),
        "rendered program must keep the forall quantification: {out}"
    );
    let toks2 = tokenize(&out).unwrap();
    let prog2 = parse(&toks2, out.as_bytes());
    assert!(
        prog2.is_ok(),
        "rendered program must re-parse: {prog2:?} (rendered: {out})"
    );
}

#[test]
fn forall_requires_at_least_one_type_variable() {
    // Spec: `forall . T` (an empty binder) is a parse error, not a
    // degenerate quantification that silently absorbs the whole type.
    let src = "class C a where { f :: forall . a; }; probe = 1.0;";
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes());
    assert!(
        prog.is_err(),
        "`forall . T` with no type variables must fail to parse: {prog:?}"
    );
    match prog.expect_err("parse must fail") {
        CompileError::Parse { msg, .. } => {
            assert!(
                msg.contains("at least one type variable"),
                "expected the empty-binder diagnostic, got: {msg}"
            );
        }
        other => panic!("expected a Parse error, got {other:?}"),
    }
}

#[test]
fn forall_render_is_fixed_point() {
    // Render must be idempotent: re-rendering the re-parse of the rendered
    // program reproduces the same text. (Module's PartialEq includes spans, so
    // assert the render fixed point, not structural equality.) Covers multi-var
    // binders, a nested binder, and a forall used as a function ARGUMENT — the
    // binder must be parenthesized there so it does not absorb the surrounding
    // arrow chain on re-parse.
    let src = r#"
        class C a where {
            f :: forall b c. a -> b -> c;
            g :: forall b. forall c. b -> c;
            h :: (forall b. a) -> a -> a;
        };
        probe = 1.0;
    "#;
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes());
    assert!(prog.is_ok(), "forall type expressions must parse: {prog:?}");
    let out1 = render(&prog.unwrap()).unwrap();
    let toks2 = tokenize(&out1).unwrap();
    let prog2 = parse(&toks2, out1.as_bytes());
    assert!(
        prog2.is_ok(),
        "rendered program must re-parse: {prog2:?} (rendered: {out1})"
    );
    let out2 = render(&prog2.unwrap()).unwrap();
    assert_eq!(
        out1, out2,
        r"render must be a fixed point: re-render of the re-parse must case"
    );
}

#[test]
fn forall_two_arg_method_compiles() {
    // A 2-arg method whose signature is universally quantified
    // (`f: forall b. a -> b -> a`) must report arity 2 — not the `_ => 1`
    // wildcard's 1 — so `f 1 2` dispatches by its arguments (Issue 1).
    // The arguments are ANNOTATED because the call is genuinely ambiguous
    // without them: `f 1 2` leaves BOTH `a` and `b` open, and GHC 9.10.3
    // rejects it with "Ambiguous type variable" for exactly that reason. What
    // this test pins is the METHOD'S ARITY (2, not the wildcard's 1), which the
    // annotated call still exercises.
    let src = r#"
        class C a where { f :: forall b. a -> b -> a; }
        instance C Int where { f x y = x; }
        probe = f (1 :: Int) (2 :: Integer);
    "#;
    let res = compile_eval::<f32, 256>(src, "probe", Mode::Realtime);
    assert!(
        res.is_ok(),
        "2-arg forall method must compile (arity mis-report regression): {:?}",
        res.err(),
    );
}

#[test]
fn forall_with_class_context_parses_and_discharges() {
    // `forall i. Ix i => Tuple2 i i -> i -> Int` — the quantified spelling of a
    // class context (Haskell 2010), the same shape the unquantified
    // `constrained_signatures.rs` suites exercise. `Ix` and its `Int`/`Tuple2
    // Int Int` instances come from `Data.Ix` (Haskell 2010 chapter 14), which
    // the Prelude does NOT re-export — so the module imports it. A class
    // context after the binder was previously a parse error:
    // `parse_forall_type` parsed only a bare type expression after the `.`, so
    // the `Ix i =>` context made the parser fail on the `=>`.
    let src = r#"
        import Data.Ix
        off b ix :: forall i. Ix i => Tuple2 i i -> i -> Int = index b ix;
        probe = off (0, 9) 9;
    "#;
    // The call discharges the prelude `Ix Int` instance: `index b i = i -
    // b.first` with `b = (0,9)` gives `9 - 0 = 9`.
    assert_eq!(run(src), 9.0);
}
