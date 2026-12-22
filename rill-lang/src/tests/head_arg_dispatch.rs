//! Head-arg-aware instance matching: `C Int`, `C (Tuple2 Int Int)` and
//! `C (Tuple2 Int (Tuple2 Int Int))` coexist as distinct instances and dispatch by
//! the FULL applied type, not by the selector's head constructor.
//!
//! The probe class `C` mirrors the shape of the standard prelude's `Ix` (whose
//! `Int` and `Tuple2 Int Int` instances now ship with the language) without
//! colliding with it: its method takes a `Tuple2`-shaped index, so the class
//! variable is only recoverable by unifying the method's parameter pattern
//! (`Tuple2 a a`) against the concrete argument type.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ast::Expr;
use crate::mode::Mode;
use crate::types::infer::infer_module;
use crate::types::ty::TypeEnv;
use common::*;

/// Infer `src` and return its type environment (the instance registry).
fn env_of(src: &str) -> TypeEnv {
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    infer_module(&prog, Mode::Realtime).unwrap().type_env
}

/// Compile and evaluate the `main` expression of `src` in a single run,
/// returning its numeric value.
///
/// Value arithmetic preserves the `Int` track (an `Int` operand stays `Int`),
/// so an instance body that adds projected integer fields yields `Int` while a
/// float-literal body yields `Double`; both are compared as `f64`.
fn run(src: &str) -> f64 {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).unwrap();
    let v = prog.result().expect("the run must produce a single result");
    let value = prog.arena().get(v).unwrap();
    match (un_double(&prog, value), un_int(&prog, value)) {
        (Some(x), _) => x,
        (None, Some(i)) => i as f64,
        _ => panic!("expected a number, got {value:?}"),
    }
}

/// The expression inside a body's leading λ-nest.
///
/// A method equation's parameters are the body's leading λs (Haskell 2010
/// §4.4.3.1), so the body a registry returns is the nest itself.
fn lambda_body(e: &Expr) -> &Expr {
    let mut cur = e;
    while let Expr::Lambda { body, .. } = cur {
        cur = body;
    }
    cur
}

/// Three instances of one probe class whose index types are distinct NOMINAL
/// types — the shape Haskell 2010 §4.3.2 requires.
///
/// It used to be `instance C (Tuple2 Int Int)` and
/// `instance C (Tuple2 Int (Tuple2 Int Int))`: heads with CONCRETE arguments,
/// which GHC 9.10.3 rejects under `-XHaskell2010` as "All instance types must
/// be of the form (T a1 ... an) where a1 ... a1 are distinct type variables"
/// (`FlexibleInstances`). The GUARANTEE this file pins — that an instance is
/// keyed and dispatched by its FULL index type, not by a shared head
/// constructor — is unchanged; only the spelling is now the standard's.
const THREE_INDEX_INSTANCES: &str = r#"
    data Idx1 = Idx1 { lo1 :: Int, hi1 :: Int };
    data Idx2 = Idx2 { lo2 :: Int, hi2 :: Int };
    data Idx3 = Idx3 { lo3 :: Int, hi3 :: Int };
    class C a where { size :: a -> Double; }
    instance C Int where { size p = 1.0; }
    instance C Idx1 where { size p = 2.0; }
    instance C Idx2 where { size p = 3.0; }
"#;

#[test]
fn instance_heads_register_under_distinct_full_type_keys() {
    // The REGISTRY is what this test is about, so the program only has to be
    // well formed: `size (0,9)` alone is AMBIGUOUS (measured on GHC 9.10.3:
    // "Ambiguous type variable 'a0' arising from a use of 'size'"), and rill
    // reports the same. Dispatch is pinned separately, on ANNOTATED calls.
    let src = format!("module Test where\n{THREE_INDEX_INSTANCES}\n main = 0.0;");
    let env = env_of(&src);
    let from = env
        .module_named("Test")
        .expect("the program module is registered");
    for key in ["Int", "Idx1", "Idx2"] {
        assert!(
            env.instance_of("C", key, from).is_some(),
            "instance `C {key}` must register under its full applied index type; \
             keys present: {:?}",
            env.instances_of("C", from)
                .iter()
                .map(|(k, _)| k.clone())
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn resolve_method_uses_the_full_applied_type_as_key() {
    // The registry lookup is by the FULL type: the nested instance's body is
    // reachable even though its head constructor (`Tuple2`) is shared with the
    // 2-D instance.
    let src = format!("module Test where\n{THREE_INDEX_INSTANCES}\n main = 0.0;");
    let env = env_of(&src);
    // The class is declared by the program itself, so the method is read from
    // the module that declares it.
    let from = env
        .module_named("Test")
        .expect("the program module is registered");
    let (_, _, body) = env
        .resolve_method("size", "Idx2", from)
        .expect("`C Idx2` resolves by its own index type");
    // The equation's parameters ARE its body's leading λ-nest (Haskell 2010
    // §4.4.3.1), so the literal sits INSIDE the nest: `size p = 3.0` is stored
    // as `\p -> 3.0`. Asserting the literal at the top would only pass while a
    // second parameter list existed beside the body.
    let inner = lambda_body(&body);
    assert!(
        matches!(inner, Expr::NumericLit(crate::ast::NumericLit::Fractional(_, t), _) if t == "3.0"),
        "expected the 3-D instance body, got {body:?}"
    );
    let (_, _, body) = env
        .resolve_method("size", "Idx1", from)
        .expect("`C Idx1` resolves by its own index type");
    let inner = lambda_body(&body);
    assert!(
        matches!(inner, Expr::NumericLit(crate::ast::NumericLit::Fractional(_, t), _) if t == "2.0"),
        "expected the 2-D instance body, got {body:?}"
    );
}

#[test]
fn dispatch_solves_class_var_from_pair_shaped_index() {
    // The class variable is solved from the SELECTOR argument's type, not from
    // its head constructor: `size` takes `a` directly, and the three instances
    // are over `Int`, `Idx1` and `Idx2`. Annotations are unnecessary — the
    // argument's own type names the instance — which is the point: a nominal
    // index type makes the call unambiguous where `Tuple2 Int Int` did not.
    let one_d = format!("{THREE_INDEX_INSTANCES}\n main = size (9 :: Int);");
    assert_eq!(run(&one_d), 1.0, "`C Int` must take `size 9`");

    let two_d = format!("{THREE_INDEX_INSTANCES}\n main = size (Idx1 {{ lo1 = 0, hi1 = 2 }});");
    assert_eq!(run(&two_d), 2.0, "`C Idx1` must take `size (Idx1 {{ … }})`");

    let three_d = format!("{THREE_INDEX_INSTANCES}\n main = size (Idx2 {{ lo2 = 0, hi2 = 9 }});");
    assert_eq!(
        run(&three_d),
        3.0,
        "`C Idx2` must take `size (Idx2 {{ … }})`"
    );
}

#[test]
fn dispatch_nullary_method_ref_with_applied_head() {
    // A bare reference to a result-directed method (`empty: a`) carries no
    // argument to select on: the expected result type does. For an applied-head
    // instance that type is `Tuple2 Int Int`, so lowering must key by the FULL
    // type — keying by the head name alone (`Tuple2`) names no instance.
    //
    // The record field pins the expected type (a plain user signature of a
    // record type reaches lowering as a bare `Tuple2`, and an unused parameter is
    // never lowered, so both would hide the dispatch).
    let src = r#"
        class C a where { empty :: a; }
        data Idx = Idx { lo :: Int, hi :: Int };
        instance C Idx where { empty = Idx { lo = 0, hi = 9 }; }
        data Holder = Holder { h :: Idx };
        inner :: Holder -> Idx;
        inner x = x.h;
        hiOf :: Idx -> Int;
        hiOf i = i.hi;
        main = hiOf (inner (Holder { h = empty }));
    "#;
    assert_eq!(run(src), 9.0, "`empty` must resolve the `C Idx` instance");
}

#[test]
fn dispatch_selects_the_class_var_argument_when_it_is_not_first() {
    // `pick`'s class-var argument is the SECOND one (`Tuple2 a a`); the `Double`
    // at 0 says nothing about the instance. Selecting on the first argument
    // would unify `Tuple2 a a` against `Double`, fail, and fall back to the wrong
    // head — the Haskell-2010-natural `index: Array a -> i -> a` shape.
    // The heads are `Pick Int` and `Pick Idx`: legal (variable-free arguments
    // are only legal when the head is a NULLARY constructor, which these are),
    // and the FIRST method argument is `Double` in both, so a selector that
    // reads argument 0 cannot tell them apart.
    let src = r#"
        data Idx = Idx { lo :: Int, hi :: Int };
        class Pick a where { pick :: Double -> a -> Double; }
        instance Pick Int where { pick b p = 1.0; }
        instance Pick Idx where { pick b p = 2.0; }
    "#;
    assert_eq!(
        run(&format!("{src}\n main = pick 1.0 (9 :: Int);")),
        1.0,
        "`Int` must select `Pick Int`"
    );
    assert_eq!(
        run(&format!(
            "{src}\n main = pick 1.0 (Idx {{ lo = 0, hi = 9 }});"
        )),
        2.0,
        "`Idx` must select `Pick Idx`"
    );
}

#[test]
fn dispatch_still_uses_the_head_name_for_bare_constructor_instances() {
    // Backward compatibility: a class whose instance head is a bare constructor
    // (`Monoid []` / a probe `C2 []`) is keyed by that head name, while the
    // selector's recovered full type is applied (`[] Double`). Resolution must
    // fall back to the head name.
    let src = r#"
        class C2 a where { describe :: a -> Double; }
        instance C2 Double where { describe x = 1.0; }
        instance C2 [b] where { describe xs = 2.0; }
        main = describe [1.0, 2.0] + describe (3.0 :: Double);
    "#;
    assert_eq!(run(src), 3.0);
}
