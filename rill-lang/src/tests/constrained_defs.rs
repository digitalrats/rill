//! Constrained (`C v => T`) definitions: the signature drives parameter typing,
//! the body is NOT inferred eagerly, and each call site specializes the body
//! with the concrete class-variable type and the bound instance — β-substitution
//! at compile time, never a runtime dictionary.
//!
//! **Where the class variable comes from.** A numeric literal is polymorphic
//! (`fromInteger`, Haskell 2010 §6.4.1), so a bare `(0, 9)` does NOT fix the
//! class variable: `mk (0, 9)` leaves `i` open and GHC rejects the program with
//! `Ambiguous type variable 'i0'` — measured, and it stays ambiguous even when a
//! `ProbeIx Integer` instance exists, because defaulting never applies to a
//! non-numeric constraint. These tests therefore pin the index type the way the
//! Haskell source must, with an annotation or a signature-carrying helper.
//!
//! The probe class `ProbeIx` is a purpose-built stand-in that stays OUT of the
//! prelude's way: the real `Ix` class (with `range`/`index`/`inRange`/
//! `rangeSize`) now ships in `CATEGORY_PRELUDE` with its `Int` and
//! `Tuple2 Int Int` instances, so a probe class of that name (or a probe method
//! named `rangeSize`) would collide with real machinery — and a method name
//! declared by two classes is deliberately ambiguous. Its method takes a
//! `Tuple2`-shaped index, so the class variable is only recoverable by unifying
//! the method's parameter pattern (`Tuple2 i i`) against the concrete index
//! type.
#[path = "../tests/common/mod.rs"]
mod common;

use crate::ast::TypeExpr;
use crate::compile_eval;
use crate::mode::Mode;
use crate::types::infer::infer_module;
use crate::types::ty::TypeEnv;
use common::*;

/// Probe index class: `Int` (1-D) and `Tuple2 Int Int` (2-D) instances. Each
/// instance's `probeSize` returns a distinct marker so the test can tell which
/// one a call site specialized to.
// UNINDENTED on purpose: it is concatenated with lines written at column 0
// (`format!("{PROBE_IX}\nmk p …")`), and Haskell 2010 §10.3 fixes a module
// body's column from its FIRST token — a second, shallower column would close
// the block. GHC 9.10.3 rejects that shape (`parse error on input '='`), so an
// indented constant here would make the fixture illegal, not the compiler wrong.
const PROBE_IX: &str = r#"
data Ix2 = Ix2 { lo2 :: Int, hi2 :: Int };
data Ix4 = Ix4 { a4 :: Ix2, b4 :: Ix2 };
class ProbeIx i where { probeSize :: i -> Double; }
instance ProbeIx Int where { probeSize b = 1.0; }
instance ProbeIx Ix2 where { probeSize b = 2.0; }
instance ProbeIx Ix4 where { probeSize b = 3.0; }
"#;

/// A constrained definition whose body calls the `ProbeIx` method: it can only be
/// typed AFTER a call site solves `i`.
const PROBE_DEF: &str = "mk p v :: ProbeIx i => i -> Double -> Double = probeSize p;\n";

/// Infer `src` and return its type environment.
fn env_of(src: &str) -> TypeEnv {
    // A LIBRARY module: the sources below bind `probe = <scalar>` as a probe.
    // A headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`, so the entry contract would answer about the entry instead of the
    // constraint registration these cases inspect.
    let src = format!("module Test where\n{src}");
    let toks = crate::lexer::tokenize(&src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    infer_module(&prog, Mode::Realtime).unwrap().type_env
}

/// Compile and evaluate the `main` expression of `src` in a single run,
/// returning its Double value.
fn run(src: &str) -> f64 {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = crate::ffi::ForeignRegistry::<f32>::new();
    let prog = eval_with(decls, expr, ffi).unwrap();
    let v = prog.result().expect("the run must produce a single result");
    let value = prog.arena().get(v).unwrap();
    un_double(&prog, value).unwrap_or_else(|| panic!("expected Double, got {value:?}"))
}

#[test]
fn constrained_def_registers_without_eager_body_inference() {
    // The body `probeSize p` is only dispatchable once a call site pins the
    // class variable: eagerly typing it would bind `p` to `Double` and fail
    // (`no instance of ProbeIx for Double`). A successful load therefore proves the
    // body was DEFERRED, not inferred.
    let src = format!("{PROBE_IX}\n{PROBE_DEF}\nprobe = mk (Ix2 {{ lo2 = 0, hi2 = 9 }}) 0.0;");
    let env = env_of(&src);
    let from = env
        .module_named("Test")
        .or_else(|| env.module_named("<registered>"))
        .expect("the program module is registered");
    let sig = env
        .constrained_sig("mk", from)
        .expect("a `=>` definition is a DECLARED constrained name");
    // The registry holds the signature and nothing else: the definition stays the
    // single record of its body and parameters, which are the body's own leading
    // λ-nest. What is asserted here is that the registration KEPT the class
    // context, which is the fact that makes the definition deferred.
    assert!(
        matches!(sig, TypeExpr::TConstrained(_, _)),
        "the registered signature keeps its class context: {sig:?}"
    );
    assert_eq!(
        sig.arg_count(),
        2,
        "the signature declares both parameters of `mk`"
    );
}

#[test]
fn unconstrained_defs_do_not_register_as_constrained() {
    // The array surface is a set of `C v => T` definitions, and they are
    // visible through the module that DECLARES them: `listArray` lives in
    // `Data.Array` (Haskell 2010 §14), not in the Prelude — the same rule that
    // makes `rangeSize` `Variable not in scope` without `import Data.Ix`
    // (measured on GHC 9.10.3). MEASURED here: with no import,
    // `constrained_sig("listArray")` is `None` and `value_decl` finds nothing;
    // with `import Data.Array` all four resolve.
    //
    // The assertion is that the USER's plain def did not join them.
    let src = "import Data.Array;\ng x = x + 1.0;\nprobe = g 1.0;";
    let env = env_of(src);
    let from = env
        .module_named("Test")
        .or_else(|| env.module_named("<registered>"))
        .expect("the program module is registered");
    assert!(
        !env.is_constrained("g", from),
        "a plain signature is inferred eagerly and must not be deferred"
    );
    assert!(
        env.is_constrained("listArray", from),
        "the standard prelude's array surface is a constrained definition"
    );
}

#[test]
fn call_site_specializes_the_body_to_the_index_instance() {
    // The index type is written out because the literals alone are
    // `Num`-polymorphic: `i` would stay unsolved (GHC reports the same
    // ambiguity), so the annotation is what makes the choice a compile-time one.
    let one_d = format!("{PROBE_IX}\n{PROBE_DEF}\nprobe = mk (Ix2 {{ lo2 = 0, hi2 = 9 }}) 0.0;");
    assert_eq!(
        run(&one_d),
        2.0,
        "`Ix2` must select the `ProbeIx Ix2` body (marker 2)"
    );

    let two_d = format!(
        "{PROBE_IX}\n{PROBE_DEF}\nprobe = mk (Ix4 {{ a4 = Ix2 {{ lo2 = 0, hi2 = 0 }}, b4 = Ix2 {{ lo2 = 2, hi2 = 2 }} }}) 0.0;"
    );
    assert_eq!(
        run(&two_d),
        3.0,
        "a nested index type must solve `i` and take its own instance body"
    );
}

#[test]
fn every_call_site_specializes_independently() {
    // The SAME definition applied at the two index types in one program: a
    // compile-time dispatch is per call site, never a shared (first-call) body.
    // Two call sites, two index types, one definition. Both index types are
    // annotated: the literal pair alone leaves `i` open at each site.
    let src = format!(
        "{PROBE_IX}\n{PROBE_DEF}\nprobe = mk (Ix2 {{ lo2 = 0, hi2 = 9 }}) 0.0 \
+ mk (Ix4 {{ a4 = Ix2 {{ lo2 = 0, hi2 = 0 }}, b4 = Ix2 {{ lo2 = 2, hi2 = 2 }} }}) 0.0;"
    );
    assert_eq!(run(&src), 5.0);
}

#[test]
fn non_instanced_index_type_is_a_compile_error() {
    // `Bool` is a legal index TYPE, but no `ProbeIx Bool` instance is registered:
    // the constraint cannot be discharged and must fail at COMPILE time
    // (never fall back to a runtime dictionary).
    // Annotated, so the failure is the MISSING INSTANCE and not an unsolved
    // class variable — exactly the error GHC reports for this source.
    let src = format!("{PROBE_IX}\n{PROBE_DEF}\nprobe = mk true 0.0;");
    let err = match compile_eval::<f32, 256>(&src, "probe", Mode::Realtime) {
        Ok(_) => panic!("`ProbeIx Bool` has no instance, so the program must not compile"),
        Err(e) => e,
    };
    let msg = format!("{err}");
    assert!(
        msg.contains("no instance of `ProbeIx` for type `Bool`"),
        "expected a missing-instance error, got: {msg}"
    );
}

#[test]
fn unconstrained_defs_are_still_inferred_eagerly() {
    // Deferral is only for constrained signatures: an ordinary def with a
    // garbage body must still fail at load, not silently compile.
    let err =
        match compile_eval::<f32, 256>("g x = missing x;\nprobe = 1.0;", "probe", Mode::Realtime) {
            Ok(_) => panic!("an unconstrained body is still type-checked eagerly"),
            Err(e) => e,
        };
    let msg = format!("{err}");
    assert!(
        msg.contains("unknown identifier `missing`"),
        "expected the eager body error, got: {msg}"
    );
}

#[test]
fn partial_application_specializes_and_applies_later() {
    // `mk` applied to one of its two arguments must still specialize `i` from
    // that argument, and the returned closure must dispatch the body against
    // the same instance when the second argument arrives (the class variable is
    // solved at the FIRST call site, not at the closure's invocation).
    //
    // Partial application is bound at top level: a `let`-bound function value
    // is not yet supported by the v1 lowering (same for plain definitions).
    let src =
        format!("{PROBE_IX}\n{PROBE_DEF}\np1 = mk (Ix2 {{ lo2 = 0, hi2 = 9 }});\nprobe = p1 0.0;");
    assert_eq!(run(&src), 2.0);

    let src_2d = format!(
        "{PROBE_IX}\n{PROBE_DEF}\np1 = mk (Ix4 {{ a4 = Ix2 {{ lo2 = 0, hi2 = 0 }}, b4 = Ix2 {{ lo2 = 2, hi2 = 2 }} }});\nprobe = p1 0.0;"
    );
    assert_eq!(run(&src_2d), 3.0);
}

#[test]
fn where_block_of_a_constrained_def_is_in_scope() {
    // A `where`-binding of the definition is visible in the (deferred) body and
    // is inlined at its use site — the same scoping plain definitions have.
    let src = format!(
        "{PROBE_IX}\nmk p v :: ProbeIx i => i -> Double -> Double = probeSize p + off where {{ off = 0.5; }};\nprobe = mk (Ix2 {{ lo2 = 0, hi2 = 9 }}) 0.0;"
    );
    assert_eq!(run(&src), 2.5);
}

/// Compile `src`, expecting an error; return its rendered message.
fn compile_err(src: &str) -> String {
    match compile_eval::<f32, 256>(src, "probe", Mode::Realtime) {
        Ok(_) => panic!("expected a compile error, but the program compiled"),
        Err(e) => format!("{e}"),
    }
}

#[test]
fn constrained_def_can_call_another_constrained_def() {
    // The `listArray` → index-helper chain shape: an outer constrained
    // definition delegates to an inner one. Each call site specializes BOTH,
    // and the class variable solved by the outermost argument flows through the
    // inner call (its argument is the outer definition's `Tuple2 i i` parameter).
    let src = format!(
        "{PROBE_IX}\n\
inner p :: ProbeIx i => i -> Double = probeSize p;\n\
outer q :: ProbeIx i => i -> Double = inner q;\n\
probe = outer (Ix2 {{ lo2 = 0, hi2 = 9 }}) + outer (Ix4 {{ a4 = Ix2 {{ lo2 = 0, hi2 = 0 }}, b4 = Ix2 {{ lo2 = 2, hi2 = 2 }} }});"
    );
    assert_eq!(run(&src), 5.0);
}

#[test]
fn the_position_solves_a_class_variable_the_arguments_leave_open() {
    // A class variable that appears ONLY in the result cannot be solved by any
    // argument, so the call's POSITION must solve it: `x :: Int; x = lab3 0.0`
    // is the `i := Int` judgement. GHC 9.10.3 accepts this program; it is the
    // legal counterpart of the ambiguous `mk (0, 9)` case above.
    //
    // `pin_result_to_expected` used to pin only a `Con`/`Newtype` expectation.
    // `Int`, `Double`, `Integer`, `String` and `()` are their own `ValueTy`
    // VARIANT (no `Con`), so the class variable was unified with nothing, its
    // `ProbeIx` residual stayed open, and the program was rejected as ambiguous
    // although the annotation determines the instance.
    // Unindented: glued to lines at column 0 below, so the module body's column
    // must be 0 (§10.3; GHC rejects a shallower second column).
    let ix = r#"
class LabIx i where { labSize :: Double -> i; }
instance LabIx Int where { labSize x = 7; }
"#;
    // Positive: the annotation determines the instance, so this must compile.
    let pinned = format!(
        "module Test where\n{ix}\nlab3 :: LabIx i => Double -> i\nlab3 v = labSize v\nx :: Int\nx = lab3 0.0\nprobe = 0.0;"
    );
    assert!(
        compile_eval::<f32, 256>(&pinned, "probe", Mode::Realtime).is_ok(),
        "an annotated position must solve the class variable: {pinned}"
    );
    // Negative: an UNAPPLIED definition is legal (the constraint is a parameter
    // nothing has supplied yet), but a USE with no position is genuinely
    // ambiguous — the same judgement Haskell 2010 §4.3.4 makes, since `LabIx` is
    // not a standard class. GHC rejects `y = lab3 0.0` with
    // `Ambiguous type variable 'i0'`.
    let open = format!(
        "module Test where\n{ix}\nlab3 :: LabIx i => Double -> i\nlab3 v = labSize v\ny = lab3 0.0\nprobe = 0.0;"
    );
    let msg = compile_err(&open);
    assert!(
        msg.contains("Ambiguous type variable"),
        "an unsolved user-class variable must be reported, got: {msg}"
    );
}

#[test]
fn specialized_body_result_must_match_the_signature() {
    // The body is typed ONCE against the signature's declared result (design
    // §3.0), so a body of another type is rejected at LOAD — before any call
    // site exists. This is stronger than the old per-specialization check in
    // lowering: the mismatch is now a plain inference error naming both types.
    //
    // The diagnostic spells the string type with BOTH its names, `[Char]
    // (String)`: `type String = [Char]` is a SYNONYM (Haskell 2010 §6.1.2), so
    // the two are one type and neither alone tells a reader who wrote the other
    // that the error is about their code. GHC 9.10.3 prints both for the same
    // program (`Couldn't match type ‘[Char]’ with ‘Double’` plus
    // `Actual: String`). The assertion requires both spellings and the
    // conflicting type, not one exact rendering.
    let src =
        format!("{PROBE_IX}\nmk p :: ProbeIx i => Tuple2 i i -> Double = \"nope\";\nprobe = mk 9;");
    let msg = compile_err(&src);
    assert!(
        msg.contains("cannot unify value type")
            && msg.contains("[Char]")
            && msg.contains("String")
            && msg.contains("Double"),
        "expected the body/signature result mismatch naming both types, got: {msg}"
    );
    // The canonical spelling stays first, so the message still reads as
    // "`[Char]` (also written `String`) is not `Double`".
    assert!(
        msg.contains("[Char] (String)"),
        "a synonym must be named after the form it abbreviates, got: {msg}"
    );
}

#[test]
fn recursive_constrained_def_is_a_compile_error() {
    // A recursive call's class variable is only solved by the enclosing call
    // site — the very expansion in flight. Specializing it would not terminate,
    // so it is diagnosed. Direct self-recursion is caught by the general
    // fragment-recursion check, which runs before lowering.
    let src = format!("{PROBE_IX}\nmk p :: ProbeIx i => i -> Double = mk p;\nprobe = mk 9;");
    let msg = compile_err(&src);
    assert!(
        msg.contains("recursive function call: `mk` calls itself"),
        "expected the recursion diagnostic, got: {msg}"
    );
}

#[test]
fn self_recursion_through_a_where_binding_is_a_compile_error() {
    // A `where` binding that calls back into the definition it belongs to is
    // recursion, and the class variable of the recursive call is only solved by
    // the enclosing call site — the very expansion in flight. The `where`
    // clause is desugared to an `Expr::Let` INSIDE the definition body (so its
    // bindings see the definition's parameters), which puts the back-reference
    // on the ordinary fragment call graph: the general recursion check now
    // reports it directly instead of leaving it to lowering's specialization
    // guard. Either way the program must not compile.
    let src = format!(
        "{PROBE_IX}\nmk p :: ProbeIx i => Tuple2 i i -> Double = g p where {{ g x = mk x; }};\nprobe = mk (Ix2 {{ lo2 = 0, hi2 = 9 }});"
    );
    let msg = compile_err(&src);
    assert!(
        msg.contains("recursive"),
        "expected a recursion diagnostic, got: {msg}"
    );
    assert!(
        msg.contains('`') && msg.contains("mk`"),
        "the diagnostic must name the recursing definition `mk`, got: {msg}"
    );
}

#[test]
fn bare_reference_to_a_constrained_def_is_ambiguous_only_without_a_use() {
    // TWO shapes, and GHC 9.10.3 answers them differently — measured on this
    // exact source with `-XHaskell2010` as the only flag:
    //
    //   f = mk                          -> REJECT
    //     "Ambiguous type variable 'i0' arising from a use of 'mk' prevents the
    //      constraint '(ProbeIx i0)' from being solved"
    //
    //   f = mk; probe = f (Ix2 …) 0.0    -> ACCEPT
    //     f :: Ix2 -> Double -> Double
    //
    // The USE is what solves `i`, so the decision belongs to the program, not to
    // the binding. This test previously asserted the first shape's verdict on
    // the SECOND shape's source — a divergence from GHC, now corrected.
    //
    // rill reaches the same decision through `default_residuals`; the phrasing
    // differs (`Ambiguous type variable: 'a' is constrained by 'ProbeIx' but no
    // default applies`). Wording is a separate, tracked debt — this test pins
    // the behaviour, not the sentence.
    let without_use = format!("{PROBE_IX}\n{PROBE_DEF}\nf = mk;\nprobe = 1.0;");
    let msg = compile_err(&without_use);
    assert!(
        msg.contains("ProbeIx"),
        "an unused `f = mk` must name the unsolvable constraint, got: {msg}"
    );

    // The SAME binding with a use that fixes `i` compiles — GHC does too.
    let with_use =
        format!("{PROBE_IX}\n{PROBE_DEF}\nf = mk;\nprobe = f (Ix2 {{ lo2 = 0, hi2 = 9 }}) 0.0;");
    let typed = infer_module(
        &crate::parser::parse(
            &crate::lexer::tokenize(&format!("module Test where\n{with_use}")).unwrap(),
            format!("module Test where\n{with_use}").as_bytes(),
        )
        .unwrap(),
        Mode::Realtime,
    )
    .unwrap_or_else(|e| panic!("a USE that fixes `i` must compile (GHC accepts it): {e}"));
    // `f :: Ix2 -> Double -> Double`, exactly as GHC reports it.
    let spelling = typed
        .type_env
        .type_spelling(&typed.decl_schemes["f"].ty.vty);
    assert!(
        spelling.contains("Ix2"),
        "`f` must take the index the use fixed, got `{spelling}`"
    );
}
