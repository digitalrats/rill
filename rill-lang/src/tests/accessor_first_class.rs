//! Signature-less curried accessors are first-class λ-parameters: a def like
//! `at a i = a ! i` must type its λ-parameters from the recovered body and
//! specialize per call site in lowering, exactly like a class-constrained def.
//!
//! Today the specialized lowering does not exist: the accessor body reaches
//! the `Ix` class dispatch with an unsolved index var and dies in lowering
//! with `no instance of `Ix` for type `Tuple2` and no default for `inRange``.
//! The first six tests pin the target behavior (Task 2's per-call-site
//! specialization made them pass); the last two pin Task 3: the definition's
//! SCHEME must carry the retry-recovered λ-parameter types (so a
//! genuinely-unbound scalar stays `Double` while a structured parameter becomes
//! first-class), which is what lets a later task delete the `anchor_param_tys`
//! side-channel.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use common::*;

/// Compile and evaluate the `main` expression of `src` in a single run,
/// returning the world and its result value.
fn run_value(src: &str) -> (WorldState<f32, 256>, Value) {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    let prog = eval_importing_with(&["Data.Array"], decls, expr, ffi).unwrap();
    let v = prog.result().expect("the run must produce a single result");
    let value = prog.arena().get(v).unwrap().clone();
    (prog, value)
}

/// Compile and run `src`, returning `main`'s value as a number.
///
/// A lifted `Double`/`Int` is `Sum(D#, [Double#])` / `Sum(I#, [Int#])`, so the
/// number is read through the constructor (`un_double`/`un_int`) rather than
/// from the bare payload variant.
fn run_num(src: &str) -> f64 {
    let (prog, value) = run_value(src);
    match (un_double(&prog, &value), un_int(&prog, &value)) {
        (Some(x), _) => x,
        (None, Some(i)) => i as f64,
        _ => panic!("expected a number, got {value:?}"),
    }
}

#[test]
fn signature_less_array_accessor_reads_a_cell_in_strict() {
    // park10: today this dies in lowering with
    // "no instance of `Ix` for type `Tuple2` and no default for `inRange`": the
    // λ-body's `a ! i` reaches the `index`/`Ix` dispatch with `i` unsolved.
    // Target: the accessor specializes per call site and reads the cell.
    let src = "at a i = a ! i;\n\
                main = at (listArray ((0, 2)) [1.0, 2.0, 3.0]) 1;";
    assert_eq!(run_num(src), 2.0);
}

#[test]
fn signature_less_st_accessor_reads_a_cell_in_strict() {
    // `readAt st i = readArray st i` over ST — see st_array.rs for the ST
    // surface. R4-deferred: at Task 1-2 time this curried signature-less ST
    // form crashed lowering with infinite recursion/SIGSEGV. The branch's
    // scheme-carried λ-param types + per-call-site specialization now let the
    // strict shape compile and read the cell. (The complete-mode variant still
    // stack-overflows in lowering — a separately-tracked latent bug.)
    let src = "readAt st i = readArray st i;\n\
               main = runST (do { a <- newArrayFlat ((0, 2)) 3 1.0; readAt a 1 });";
    assert_eq!(run_num(src), 1.0);
}

#[test]
fn signature_less_array_accessor_reads_a_cell_in_complete() {
    // Same accessor under `Mode::Complete` (the mode region/ST programs use).
    let (decls, expr) = (
        "at a i = a ! i;",
        "at (listArray ((0, 2)) [1.0, 2.0, 3.0]) 1",
    );
    let ffi = ForeignRegistry::<f32>::new();
    let prog =
        eval_importing_mode::<256>(&["Data.Array"], decls, expr, ffi, Mode::Complete).unwrap();
    let v = prog.result().expect("the run must produce a single result");
    let value = prog.arena().get(v).unwrap().clone();
    match un_double(&prog, &value) {
        Some(x) => assert_eq!(x, 2.0),
        None => panic!("expected a Double, got {value:?}"),
    }
}

#[test]
fn signature_less_accessor_works_with_a_2d_index_pair() {
    // The specialized body must discharge `Ix (Tuple2 Int Int)` like the prelude
    // accessor does for the annotated case (array_immutable's 2-D spell): the
    // accessor reads the center cell of a 3x3 row-major matrix through a
    // `Tuple2` index.
    // The bounds are the ordinary tuple `((0,0),(2,2))`. The record spelling
    // `Tuple2 { first: …, second: … }` that stood here was not Haskell at all:
    // a tuple has no named fields, and GHC 9.10.3 answers `Not in scope: data
    // constructor 'Tuple2'`. It also served no purpose — the REPORT form is a
    // `Tuple2 (Tuple2 Int Int) (Tuple2 Int Int)` just the same, which is what the
    // `Ix (Tuple2 a b)` head matches.
    let src = "at a i = a ! i;\n\
                main = at (listArray ((0, 0), (2, 2)) \
                           [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0]) \
                           ((1, 1));";
    assert_eq!(run_num(src), 5.0);
}

#[test]
fn genuinely_unbound_params_stay_float() {
    // A signature-less def whose parameters never bind a class demand keeps the
    // ordinary `Double` treatment — no per-call-site specialization, no change.
    let src = "add a b = a + b;\nmain = add 2.0 3.0;";
    assert_eq!(run_num(src), 5.0);
}

#[test]
fn signature_less_list_accessor_keeps_working() {
    // A signature-less accessor over list functions involves no class demand
    // and must keep working unchanged. `head (tail [10.0, 20.0])` is
    // `Just 20.0` — `head` returns a `Maybe`, so the invocation is deref'd
    // through the same `case` idiom the lazy-mode suites use.
    let src = "nth xs k = head (tail xs);\n\
                main = case nth [10.0, 20.0] 0 of { Nothing -> 0.0; Just x -> x };";
    assert_eq!(run_num(src), 20.0);
}

#[test]
fn mismatching_call_still_names_the_annotation() {
    // PARK M10 stays: a mismatching call to the signature-less accessor still
    // names `at` and points at the missing parameter annotation.
    let (decls, expr) = ("at a i = a ! i;", "at (0, 9) 9");
    let ffi = ForeignRegistry::<f32>::new();
    let msg = match eval_importing_with(&["Data.Array"], decls, expr, ffi) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("the mismatching call must fail to compile"),
    };
    assert!(
        msg.contains("annotate the parameter's type"),
        "the diagnostic must suggest the missing annotation: {msg}"
    );
    assert!(
        msg.contains("`at`"),
        "the diagnostic must name the definition: {msg}"
    );
}

#[test]
fn mixed_structured_and_unbound_params_recover_independently() {
    // `atk a k = a ! k`: the recovered body resolves `a : Array i e` from the
    // index demand while `k` — the index parameter, present but never bound to
    // a structured type — stays a plain scalar in the scheme. Task 3 pins that
    // the recovered `Array` param is FIRST-CLASS in the scheme while the index
    // keeps its scalar treatment (the `add` pin above pins the same for two
    // fully-unbound params). Task 2's specialization already covers this
    // mixed-arity call site.
    let src = "atk a k = a ! k;\n\
                main = atk (listArray ((0, 2)) [1.0, 2.0, 3.0]) 1;";
    assert_eq!(run_num(src), 2.0);
}

#[test]
fn signature_less_single_param_scheme_carries_recovered_type() {
    // `first p = p.x`: a NON-curried signature-less def whose λ-parameter type
    // is recovered by the value-track retry (`p : Point` from the field
    // projection). The scheme must carry the recovered type (`Thunk([Point],
    // [Double])`), not the `Double` fallback — that is the load-bearing
    // deliverable that lets a later task delete `anchor_param_tys`.
    let src = "data Point = Point { x :: Double, y :: Double };\n\
                first p = p.x;\n\
                main = first (Point { x = 5.0, y = 1.0 });";
    assert_eq!(run_num(src), 5.0);
}

#[test]
fn bare_ref_to_a_signature_less_accessor_is_a_compile_error() {
    // `g = at` is a bare VALUE reference to the deferred accessor: it has no
    // call site at which the body's index class variable could be solved.
    // Report it like a class-constrained def (`cannot use … without applying
    // it`) instead of lowering the absent body against an unsolved variable
    // and surfacing a misleading `no instance of `Ix` for type `Tuple2``.
    let (decls, expr) = ("at a i = a ! i;\ng = at;", "g");
    let ffi = ForeignRegistry::<f32>::new();
    let msg = match eval_importing_with(&["Data.Array"], decls, expr, ffi) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("a bare reference to the accessor must fail to compile"),
    };
    assert!(
        msg.contains("`at`"),
        "the diagnostic must name the definition: {msg}"
    );
    assert!(
        msg.contains("without applying it"),
        "the diagnostic must say the definition must be applied: {msg}"
    );
}

#[test]
fn render_accessor_def_is_idempotent() {
    // The plan never writes a synthesized signature into the AST: typing the
    // signature-less accessor (`at a i = a ! i`) must leave its `sig` at
    // `None`, so the typed-program render emits no `::` on the def and the
    // accessor def alone is a fixed point across render → parse → render.
    // A LIBRARY module: `main = <scalar>` below is a probe binding, not the
    // `Main` entry (`main :: IO t`, Haskell 2010 §5.1).
    // `(!)` and `listArray` are `Data.Array`'s (§14), so the module imports it.
    let src = "module Test where\n\
               import Data.Array\n\
               at a i = a ! i;\n\
               main = at (listArray ((0, 2)) [1.0, 2.0, 3.0]) 1;";
    let toks = crate::lexer::tokenize(src).unwrap();
    let program = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = crate::types::infer::infer_module(&program, program.mode).unwrap();
    // The structural pin: after inference the accessor def still carries no
    // `sig` — the per-call-site specialization must not fall back to writing
    // an annotation into the AST.
    let at_def = typed
        .ast
        .decls
        .iter()
        .find(|d| d.name() == "at")
        .expect("the typed program keeps the accessor def");
    match at_def {
        crate::ast::Decl::Eval { sig, .. } => assert!(
            sig.is_none(),
            "typing must not synthesize a signature for `at`"
        ),
        other => panic!("expected an Eval def, got {other:?}"),
    }
    // Render the accessor and its call site exactly as the typed program
    // carries them (the `main` body's record-arg application hits a pre-existing
    // ApplyExpr re-parse gap in the renderer, so the fixed-point assertion
    // below is scoped to the accessor def the plan touches).
    let render_prog = crate::ast::Module {
        module: program.module.clone(),
        exports: None,
        export_members: Vec::new(),
        imports: Vec::new(),
        mode: program.mode,
        mode_explicit: program.mode_explicit,
        decls: typed
            .ast
            .decls
            .iter()
            .filter(|d| matches!(d.name(), "at" | "main"))
            .cloned()
            .collect(),
    };
    let first = crate::render::render(&render_prog).unwrap();
    assert!(
        !first.contains("::"),
        "no synthesized `::` may appear on the signature-less accessor render: {first}"
    );
    assert!(
        first.contains("at = "),
        "the accessor def must render signature-less: {first}"
    );
    // The accessor def alone is a fixed point: render → parse → render is
    // byte-identical.
    let at_prog = crate::ast::Module {
        module: typed.ast.module.clone(),
        exports: None,
        export_members: Vec::new(),
        imports: Vec::new(),
        mode: typed.mode,
        mode_explicit: false,
        decls: vec![at_def.clone()],
    };
    let at_first = crate::render::render(&at_prog).unwrap();
    let toks2 = crate::lexer::tokenize(&at_first).unwrap();
    let reparsed = crate::parser::parse(&toks2, at_first.as_bytes()).unwrap();
    let at_second = crate::render::render(&reparsed).unwrap();
    assert_eq!(
        at_first, at_second,
        "render → parse → render is not idempotent for the typed accessor def\nfirst: {at_first}\nsecond: {at_second}"
    );
}

#[test]
fn recursive_signature_less_accessor_is_a_compile_error() {
    // THE INPUT IS A HARD-REAL-TIME CONTRACT, not a language rule: this test is
    // about the mode that BANS recursion, so the mode is stated explicitly
    // rather than inherited. Under `Complete` (Haskell 2010) the same definition
    // is legal and `check_recursion` does not run, so the diagnostic this test
    // asks for does not exist there.
    //
    // A recursive accessor would re-specialize itself at every application,
    // expanding forever: its cycle has no shared cell to anchor on (only the
    // eager path makes one), and its index class demand needs concrete
    // argument types at each step. Report the definition instead of looping.
    // NOTE: the natural `at a i = … else at a (i - 1)` shape never reaches
    // lowering — Double-only arithmetic pins `i : Double`, so the `Int` index
    // demand dies in inference (`cannot unify Int with Double`). This reachable
    // shape keeps `i` on the class-variable track and lands in lowering.
    let (decls, expr) = (
        "at a i = if 0.0 == (a ! i) then a ! i else at a i;",
        "at (listArray ((0, 2)) [1.0, 2.0, 3.0]) 1",
    );
    let ffi = ForeignRegistry::<f32>::new();
    let msg = match eval_importing_mode::<256>(
        &["Data.Array"],
        decls,
        expr,
        ffi,
        crate::Mode::Realtime,
    ) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("a recursive accessor must fail to compile"),
    };
    assert!(
        msg.contains("`at`"),
        "the diagnostic must name the definition: {msg}"
    );
    assert!(
        msg.contains("recursive"),
        "the diagnostic must say the definition is recursive: {msg}"
    );
}
