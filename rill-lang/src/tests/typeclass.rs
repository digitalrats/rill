//! Typeclass tests: `class`/`instance` declare polymorphic methods that
//! resolve **at compile time** to the concrete instance's body. The method
//! argument's static type selects the instance; the body is β-substituted at
//! compile time (zero runtime dispatch — typeclasses and instances produce no
//! arena values).
#[path = "../tests/common/mod.rs"]
mod common;

use crate::compile_eval;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use crate::types::ty::ValueTy;
use common::*;

/// `Integer` is `Con("Integer", [])` (a declared sum), not a scalar leaf.
///
/// The symbol comes from `env`: a `Symbol` is only meaningful to the table that
/// issued it, so a test builds one through the environment it asserts against.
fn integer_ty(env: &crate::types::ty::TypeEnv) -> ValueTy {
    ValueTy::Con(env.intern("Integer"), vec![])
}

/// Compile and run `src`, returning the concatenated stdout.
fn run_out(src: &str) -> String {
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile failed");
    prog.run().expect("run failed");
    prog.stdout().concat()
}

/// Compile `src` (which must bind `probe` to the evaluated expression) and RUN
/// it once on the single-run value surface, returning the already-run program.
fn run(src: &str) -> WorldState<f32, 256> {
    let (decls, expr) = src
        .rsplit_once("probe = ")
        .expect("the source must bind `probe` to the evaluated expression");
    let expr = expr.trim().trim_end_matches(';');
    let ffi = ForeignRegistry::<f32>::new();
    eval_with(decls, expr, ffi).unwrap()
}

#[test]
fn typeclass_method_resolves_at_compile_time() {
    // `probe: a` declares the method over the class variable. `probe f = f` is
    // the Double instance's identity body: `probe (1.0 :: Double)` resolves to
    // it, binds `f := 1.0`, and the value output is Double(1.0). If resolution
    // did not happen (or the param binding were lost), the call could not
    // compile.
    //
    // The argument is ANNOTATED because `Probe` is a user class: an unpinned
    // literal stays ambiguous, as Haskell 2010 §4.3.4 defaults only the
    // Prelude's class set (GHC 9.10.3: `Ambiguous type variable`).
    let src = r#"
        class Probe a where { probe :: a; }
        instance Probe Double where { probe f = f; }
        probe = probe (1.0 :: Double);
    "#;
    let prog = run(src);
    let v = prog.result().unwrap();
    let val = prog.arena().get(v).unwrap();
    assert_double(&prog, &val, 1.0);
}

#[test]
fn typeclass_selects_instance_by_argument_type() {
    // Two instances of the same class with different bodies: the argument's
    // static type must pick the right one.
    //
    // The argument is PINNED (`1 :: Int`). A bare `1` would not select anything:
    // a numeric literal is `fromInteger (n :: Integer)` (Haskell 2010 §6.4.1),
    // so the class variable is constrained only by `Num` and no instance is
    // determined. GHC 9.10.3 rejects the unpinned call with `Ambiguous type
    // variable 'a0'` — it does not default here, because `Probe` is not one of
    // the Report's standard classes (§4.3.4) — and rill must reject it too
    // (OD-47/OD-33). The pinned form is the legal Haskell module, and it is what
    // measures the claim this test is about.
    let src = r#"
        class Probe a where { probe :: a -> Double; }
        instance Probe Double where { probe _f = 1.5; }
        instance Probe Int where { probe _f = 2.5; }
        probe = probe (1 :: Int);
    "#;
    let prog = run(src);
    let v = prog.result().unwrap();
    let val = prog.arena().get(v).unwrap();
    assert_double(&prog, &val, 2.5);

    // The unpinned call is genuinely ambiguous and must NOT compile — the
    // divergence OD-47 recorded was this acceptance, not a wrong value.
    let ambiguous = r#"
        class Probe a where { probe :: a -> Double; }
        instance Probe Double where { probe _f = 1.5; }
        instance Probe Int where { probe _f = 2.5; }
        probe = probe 1;
    "#;
    let (decls, expr) = ambiguous
        .rsplit_once("probe = ")
        .expect("the source must bind `probe`");
    match eval_with(
        decls,
        expr.trim().trim_end_matches(';'),
        ForeignRegistry::<f32>::new(),
    ) {
        Ok(_) => panic!("an open class variable must not be defaulted to an instance"),
        Err(e) => assert!(
            e.to_string().contains("Ambiguous type variable"),
            "expected an ambiguity diagnostic, got: {e}"
        ),
    }
}

#[test]
fn a_self_recursive_method_compiles_without_pasting_its_body() {
    // `sh f = sh f` recurses on the SAME argument and consumes nothing, so
    // PASTING the body into itself unfolds for ever and takes the compiler down.
    // The guard that prevents that must NOT be a rejection: GHC 9.10.3 measures
    // this program as rc=0 (it compiles; the run diverges and terminates on the
    // REPL's timeout).
    //
    // So the guarantee this test pins is the COMPILER's liveness, not a
    // diagnostic. The old assertion demanded `recursive class method` and a
    // compile error, which is a rill-specific behaviour the Report does not
    // have — and it was what made `instance Eq a => Eq [a]` impossible, since
    // that comparison is recursion on the TAILS (a strict subterm, which
    // terminates) and the same guard fired on it.
    //
    // Lowering compiles the body ONCE, into the dictionary slot's binding; the
    // recursive reference names that binding rather than re-inlining, exactly as
    // GHC compiles `$fSInt`. MEASURED: this returns `Ok` and terminates.
    let src = r#"
        class S a where { sh :: a -> a; }
        instance S Double where { sh f = sh f; }
        probe = sh (1.0 :: Double);
    "#;
    let ir = compile_eval::<f32, 256>(src, "probe", Mode::Strict)
        .expect("the body must compile to ONE slot binding, not a rejection");
    assert!(
        ir.dict_gaps.is_empty(),
        "the slot must be expressible: {:?}",
        ir.dict_gaps
    );
}

#[test]
fn mutually_recursive_methods_compile_without_pasting_their_bodies() {
    // `a` reaches `b` and `b` reaches `a`. Same judgement as the self-recursive
    // case one level out: the two bodies are two bindings that name each other,
    // so nothing is pasted and the compiler terminates. GHC 9.10.3 measures
    // rc=0 for this program.
    let src = r#"
        class C a where { a :: a -> a; b :: a -> a; }
        instance C Double where { a f = b f; b f = a f; }
        probe = a (1.0 :: Double);
    "#;
    let ir = compile_eval::<f32, 256>(src, "probe", Mode::Strict)
        .expect("two mutually recursive slots must compile as two bindings");
    assert!(
        ir.dict_gaps.is_empty(),
        "both slots must be expressible: {:?}",
        ir.dict_gaps
    );
}

#[test]
fn recursive_constructor_class_method_is_compile_error() {
    // Constructor-class branch: an INSTANCE body that calls its own method
    // (`f k = f k`) must be a compile error — never a stack overflow in the
    // compiler.
    //
    // The diagnostic is NOT a dedicated "recursive class method" message any
    // more. A body that re-enters itself at the SAME instance is now legal
    // recursion (that is what makes `instance Eq a => Eq [a]` work, §6.1.3), so
    // the recursion guard DEFERS instead of erroring. What still refuses this
    // program is the TYPE: `f k = f k` applies `K m a b` where `K m a b c` is
    // wanted, and unification says so at the argument. That is the honest
    // diagnosis, and it is also what GHC gives.
    //
    // The assertion below therefore states the PROPERTY (the program is
    // rejected, with a message naming the mismatch), not one message's wording.
    let src = r"
        class A a where { f :: a b c -> a b c; }
        data K m a b = K { unK :: a -> m b };
        instance (Monad m) => A (K m) where { f k = f k; }
        apply k x = let u = k.unK in u x;
        probe = case (apply (f (K { unK = \x -> Just x })) 3.0) of { Just v -> v; Nothing -> 0.0; };
    ";
    let res = compile_eval::<f32, 256>(src, "probe", Mode::Strict);
    assert!(res.is_err(), "expected a compile error, got success");
    match res.expect_err("compile failed") {
        crate::CompileError::Type { msg, .. } => {
            assert!(
                msg.contains("does not match") || msg.contains("cannot unify"),
                "expected a type-mismatch diagnostic, got: {msg}",
            );
        }
        other => panic!("expected a Type error, got {other:?}"),
    }
}

#[test]
fn buffer_value_does_not_select_scalar_instance() {
    // A Buffer computation is an ordinary value, but it cannot select a
    // `Probe Double` instance: the operand's type is `Buffer`, never `Double`.
    //
    // The class is `Probe`, not `Show`: a module that imports the Prelude
    // cannot also declare `Show` — GHC 9.10.3 reports `Ambiguous occurrence` —
    // and this test is about the Buffer argument, not about the collision.
    //
    // The rejection is reported at the ARGUMENT, because `sin` takes a `Buffer`
    // and its operand is a bare literal, and a type checker that reported the
    // outer method first would hide the real cause. What must never happen is
    // the other reading: a silent selection of `Probe Double` for a Buffer, or a
    // successful compile.
    //
    // The argument carries an annotation so the question stays about the
    // BUFFER. Without it the literal is ambiguous for a USER class (Haskell 2010
    // §4.3.4 defaults only the Prelude's class set — GHC 9.10.3 answers
    // `Ambiguous type variable`), which is a different defect and not what this
    // test is about.
    let src = r#"
        class Probe a where { probe :: a; }
        instance Probe Double where { probe f = f; }
        probe = probe (sin (1.0 :: Double));
    "#;
    let res = compile_eval::<f32, 256>(src, "probe", Mode::Strict);
    assert!(res.is_err(), "expected a compile error, got success");
    match res.expect_err("compile failed") {
        crate::CompileError::Type { msg, .. } => {
            assert!(
                msg.contains("`sin`") || msg.contains("cannot resolve method `probe`"),
                "expected a diagnostic naming the ill-typed argument or the \
                 unresolved method, got: {msg}",
            );
            assert!(
                !msg.contains("no instance of `Probe`"),
                "a Buffer must not select `Show Double`: {msg}"
            );
        }
        other => panic!("expected a Type error, got {other:?}"),
    }
    // The same program with a CONCRETELY TYPED operand DOES select the instance,
    // so the rejection above is about the Buffer, not about `probe` being
    // unusable.
    //
    // The annotation is required by Haskell 2010: `probe 1.0` with `Probe` a
    // USER class leaves `a` ambiguous, because §4.3.4
    // defaulting applies only to the Prelude's class set — GHC 9.10.3 answers
    // `Ambiguous type variable` even with `default (Double)` in force (measured).
    let ok = r#"
        class Probe a where { probe :: a; }
        instance Probe Double where { probe f = f; }
        probe = probe (1.0 :: Double);
    "#;
    let ir = compile_eval::<f32, 256>(ok, "probe", Mode::Strict)
        .expect("`probe (1.0 :: Double)` must compile");
    assert!(
        ir.dicts
            .iter()
            .any(|d| d.class == "Probe" && d.ty_key == "Double"),
        "`probe (1.0 :: Double)` selects `Probe Double`; table = {:?}",
        ir.dicts
            .iter()
            .map(|d| (d.class.clone(), d.ty_key.clone()))
            .collect::<Vec<_>>()
    );
}

#[test]
fn instance_body_accepts_value_expression() {
    // A Buffer computation (`sin 1.0 : Buffer`) is an ordinary value: a
    // class method body may now be a buffer-value expression (the block
    // track is gone; buffers are values). The body is validated as a value
    // channel at compile time even when the instance is never called.
    let src = r#"
        class Show a where { show :: a; }
        instance Show Double where { show f = sin 1.0; }
        probe = 1.0;
    "#;
    let res = compile_eval::<f32, 256>(src, "probe", Mode::Strict);
    assert!(res.is_ok(), "expected success");
}

#[test]
fn user_instance_for_a_prelude_class_is_a_duplicate() {
    // A user-declared instance whose `(class, type)` matches a PRELUDE one
    // (`Monad IO`) is a DUPLICATE, not an override, and Haskell 2010 §4.3.2
    // makes it an error because instance selection is global.
    //
    // MEASURED on GHC 9.10.3 with `-XHaskell2010` as the only flag
    // (`instance Monad IO where …` under the implicit Prelude import):
    //
    //   Duplicate instance declarations:
    //     instance Monad IO -- Defined at dupmon.hs:2:10
    //     instance Monad IO -- Defined in ‘GHC.Internal.Base’
    //
    // so the standard's answer is a DUPLICATE diagnostic and never a verdict
    // about the body. This test used to require `recursive class method`,
    // which was the message the compiler produced while duplicates went
    // undetected — it validated the wrong program shape (the body was reached
    // because the conflicting declaration was silently accepted first).
    //
    // The check that produces the standard answer compares the CLASS's owning
    // module with the visible instance's owner: for `Monad IO` both are the
    // Prelude's module, so it is the same class; for a user's own
    // `class Arrow` plus `instance Arrow (Kleisli m)` the owners differ and
    // the declaration is legal.
    let src = r#"
        instance Monad IO where { return x = return x; (>>=) a k = (>>=) a k; }
        probe = 1.0;
    "#;
    let res = compile_eval::<f32, 256>(src, "probe", Mode::Strict);
    assert!(
        res.is_err(),
        "a user instance for a Prelude (class, type) is a duplicate, got success"
    );
    match res.expect_err("compile failed") {
        crate::CompileError::Type { msg, .. } => {
            assert!(
                msg.contains("Duplicate instance declarations"),
                "GHC: `Duplicate instance declarations: instance Monad IO`; got: {msg}",
            );
        }
        other => panic!("expected a Type error, got {other:?}"),
    }
}

#[test]
fn user_def_shadows_builtin_eq_ord_method_names() {
    // The builtin `Eq`/`Ord` typeclasses declare `eq`/`lt` methods, but a user
    // definition with the same name is a plain function and must compile.
    let src = r"
        lt = \a -> \b -> a * b;
        probe = lt 2.0 3.0;
    ";
    let prog = run(src);
    let v = prog.result().unwrap();
    assert_double(&prog, &prog.arena().get(v).unwrap(), 6.0);
}

/// Infer the program and return the value type of the binding `x`, with the
/// environment its `Symbol`s were minted in. Panics when the program is
/// rejected — use [`infer_err`] for a program that must fail.
fn infer_x_typed(src: &str) -> (crate::types::ty::TypeEnv, ValueTy) {
    let typed = infer_typed(src);
    (
        typed.type_env.clone(),
        typed.decl_schemes["x"].ty.vty.clone(),
    )
}

/// [`infer_x_typed`]'s type alone, for a binding whose spelling the test does
/// not need to read.
fn infer_x(src: &str) -> ValueTy {
    infer_x_typed(src).1
}

/// Infer `src` at `Mode::Complete`, panicking with the diagnostic if rejected.
fn infer_typed(src: &str) -> crate::types::infer::TypedModule {
    let toks = crate::lexer::tokenize(src).expect("lex");
    let mut prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
    crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
        .expect("desugar");
    crate::types::infer::infer_module(&prog, Mode::Complete)
        .unwrap_or_else(|e| panic!("`{src}` must typecheck: {e}"))
}

/// The diagnostic for a program inference REJECTS, or `None` when it accepts it.
fn infer_err(src: &str) -> Option<crate::CompileError> {
    let toks = crate::lexer::tokenize(src).expect("lex");
    let mut prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
    crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
        .expect("desugar");
    crate::types::infer::infer_module(&prog, Mode::Complete).err()
}

#[test]
fn an_applied_primitive_method_has_its_result_type() {
    // A FULLY APPLIED primitive method's type is the signature's RESULT, not the
    // whole unapplied arrow. `fromInteger : Int -> a` applied to one argument is
    // an `a` solved by the instance — `Integer` at `Num Integer`. Before the fix
    // `x`'s scheme was `Thunk([Int], [Integer])` (the whole arrow), so the
    // annotation could not unify: "cannot unify value type Thunk([Int],
    // [Integer]) with Integer".
    //
    // This is asserted at the INFERENCE layer because it is an inference defect:
    // the assertion is about the inferred SCHEME, and running the program would
    // measure the kernel instead.
    // Two targets of the SAME polymorphic method, so the answer comes from the
    // instance and not from a defaulted variable.
    let (env, got) =
        infer_x_typed("module Test where\nx :: Integer = fromInteger 1;\nprobe = 0.0;");
    assert_eq!(
        got,
        integer_ty(&env),
        "`(fromInteger 1) :: Integer` is the applied RESULT, not the method arrow"
    );
    let (env, got) = infer_x_typed("module Test where\nx :: Double = fromInteger 1;\nprobe = 0.0;");
    assert_eq!(
        got,
        ValueTy::double_ty(&env),
        "`(fromInteger 1) :: Double` is the applied RESULT, not the method arrow"
    );
    // CONTROL, not evidence: `(+)` is a fully applied primitive method whose
    // result type was already right (it takes the operator path), so it must
    // keep RUNNING. This guards the fix from having traded a result type for a
    // value; it passes before the fix too, and is labelled as a control rather
    // than counted as a demonstration of it.
    assert_eq!(
        run_out(
            "x :: Double = (+) 1.0 2.0;\nmain = do { write (Just (show (x :: Double))) stdout; return () };"
        ),
        "3.0"
    );
}

#[test]
fn a_result_directed_primitive_method_checks_its_arity() {
    // GHC 9.10.3: `fromInteger 1 2` is "No instance for `Num (t0 -> t1)`" —
    // a method applied to MORE arguments than its signature takes is an error.
    // The result-directed primitive branch had no arity check, so returning the
    // applied result (the previous fix) made these typecheck as `Integer`.
    assert!(
        infer_err("module Test where\nx :: Integer = fromInteger 1 2;\nprobe = 0.0;").is_some(),
        "`fromInteger 1 2` must be an arity error, not an `Integer`"
    );
    assert!(
        infer_err("module Test where\nx :: Integer = fromInteger 1 2 3;\nprobe = 0.0;").is_some(),
        "`fromInteger 1 2 3` must be an arity error"
    );
    // Controls: correct arity still works.
    let (env, got) =
        infer_x_typed("module Test where\nx :: Integer = fromInteger 1;\nprobe = 0.0;");
    assert_eq!(got, integer_ty(&env));
    let (env, got) = infer_x_typed("module Test where\nx :: Double = fromInteger 1;\nprobe = 0.0;");
    assert_eq!(got, ValueTy::double_ty(&env));
}

#[test]
fn every_call_site_applies_the_same_curried_rule() {
    use crate::lexer::tokenize;
    use crate::parser::parse;
    let ok = |src: &str| {
        let toks = tokenize(src).expect("lex");
        let prog = parse(&toks, src.as_bytes()).expect("parse");
        crate::types::infer::infer_module(&prog, Mode::Complete).is_ok()
    };
    // Under-application yields a function value; over-application is an error.
    // GHC 9.10.3: `fromInteger 1 2` is "No instance for `Num (t0 -> t1)`".
    assert!(ok(
        "module Test where\nx :: Integer = fromInteger 1;\nprobe = 0.0;"
    ));
    assert!(!ok(
        "module Test where\nx :: Integer = fromInteger 1 2;\nprobe = 0.0;"
    ));
    assert!(!ok(
        "module Test where\nx :: Integer = fromInteger 1 2 3;\nprobe = 0.0;"
    ));
    // A partial application of a TWO-parameter method is a function value, and
    // applying it once more completes it — the property the copies disagreed on.
    assert!(ok(
        "module Test where\nh :: Double -> Double;\nh = (+) 1.0;\nprobe = 0.0;"
    ));
    assert!(ok(
        "module Test where\nx :: Double = (+) 1.0 2.0;\nprobe = 0.0;"
    ));
    assert!(!ok(
        "module Test where\nx :: Double = (+) 1.0 2.0 3.0;\nprobe = 0.0;"
    ));
}

#[test]
fn a_routed_site_keeps_its_arity_wording() {
    // Routing a site through the one application rule must not change what a
    // user reads. Each message below is the wording the site had before the
    // refactor: the shared function supplies only the subject (`what`).
    let msg = |src: &str| match infer_err(src).expect("the program must be rejected") {
        crate::CompileError::Type { msg, .. } => msg,
        other => panic!("expected a type error, got {other:?}"),
    };
    // ARITY IS NOT A SEPARATE VERDICT. `f a b c` is `(f a b) c` (Haskell 2010
    // §4.3.3), so over-application is a value that is not a function — measured
    // against GHC 9.10.3, which reports "The function 'Just' is applied to two
    // visible arguments, but its type 'a -> Maybe a' has only one" and, for
    // `fromInteger 1 2`, "No instance for 'Num (t0 -> Integer)'". There is no
    // "expects N argument(s)" message in GHC, so there is none here either.
    assert_eq!(
        msg("module Test where\nx :: Integer = fromInteger 1 2;\nprobe = 0.0;"),
        // The spelling, not `Debug`: a `Symbol` prints as a bare id, and a
        // user reading a diagnostic must see the type they wrote. GHC names it
        // the same way ("its type 'a -> Maybe a' has only one").
        "`fromInteger` is applied to more arguments than its type takes: \
         its result `Integer` is not a function"
    );
    // The runtime-application path (`(\y -> y) 1.0 2.0`): the inner application
    // types `1.0` at the lambda parameter, so the surplus shows as the literal
    // failing at a FUNCTION type — GHC's "No instance for Fractional (t0 -> Double)".
    assert_eq!(
        msg("module Test where\nx :: Double = (\\y -> y) 1.0 2.0;\nprobe = 0.0;"),
        "no instance of `Fractional` for type `a -> Double`"
    );
    // A source-instance method: the surplus applies to its Bool result.
    assert_eq!(
        msg("module Test where\nx :: Double = (<) 1.0 2.0 3.0;\nprobe = 0.0;"),
        // The SPELLING, not `Debug`: `Bool` is what the user wrote, and what
        // GHC names ("Couldn't match expected type 'Bool'").
        "cannot unify value type Bool with Double"
    );
    // A source-instance method under its own name, over-applied.
    assert_eq!(
        msg(
            "module Test where\nclass Add a where { add :: a -> a -> a; }\n\
             instance Add Double where { add x y = x + y; }\n\
             x :: Double = add 1.0 2.0 3.0;\nprobe = 0.0;"
        ),
        "`add` is applied to more arguments than its type takes: \
         its result `Double` is not a function"
    );
    // And a two-parameter source method is curried: a partial application is a
    // function value, not an error (the property the drifted copies lost).
    let hs = "\
        class Add a where { add :: a -> a -> a; }\n\
        instance Add Double where { add x y = x + y; }\n";
    assert!(
        infer_err(&format!(
            "module Test where\n{hs}h :: Double -> Double;\nh = add 1.0;\nprobe = 0.0;"
        ))
        .is_none(),
        "a partial application of a source method must be a function value"
    );
    assert!(
        infer_err(&format!(
            "module Test where\n{hs}x :: Double = add 1.0 2.0;\nprobe = 0.0;"
        ))
        .is_none(),
        "a full application of a source method must yield its result"
    );
}

#[test]
fn a_forall_signature_reports_its_real_arity() {
    // `sig_arg_count` looks through `forall`, so the parameter list the
    // application rule compares against must too. Before the rule was shared,
    // `signature_param_and_result_tys_conv` did not strip the quantifier, and
    // the two disagreed: the arity message said 1 for a 2-argument method.
    let src = "module Test where\n\
        class C a where { f :: forall b. a -> b -> a; }\n\
        instance C Int where { f x y = x; }\n\
        x :: Int = f 1 2 3;\n\
        probe = 0.0;";
    match infer_err(src).expect("over-applying a 2-argument method must be rejected") {
        crate::CompileError::Type { msg, .. } => assert_eq!(
            msg,
            "`f` is applied to more arguments than its type takes: \
             its result `Int` is not a function",
            "the surplus applies to the result, through the quantifier — GHC 9.10.3 \
             reports `No instance for 'C (t0 -> Int)'` for the same program"
        ),
        other => panic!("expected a type error, got {other:?}"),
    }
    // A partial application of the same quantified method is a function value.
    let partial = "module Test where\n\
        class C a where { f :: forall b. a -> b -> a; }\n\
        instance C Int where { f x y = x; }\n\
        h :: Int -> Int;\n\
        h = f 1;\n\
        probe = 0.0;";
    assert!(
        infer_err(partial).is_none(),
        "`f 1` at `Int -> Int` must type as the curried remainder"
    );
}

#[test]
fn a_let_binding_is_not_defaulted_while_the_position_can_solve_it() {
    // Haskell 2010 §4.4.1.2: a `let` is generalised only when nothing in the
    // context constrains it. `f :: Int; f = let a = 1 in a + 1` must therefore
    // keep `a` open, so the POSITION's `Int` solves it; GHC accepts this and
    // reports `Integer` only when nothing constrains it.
    let infer = |src: &str| {
        let toks = crate::lexer::tokenize(src).expect("lex");
        let mut prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
        crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
            .expect("desugar");
        crate::types::infer::infer_module(&prog, Mode::Strict)
    };
    let run = |src: &str| {
        let (decls, expr) = src
            .rsplit_once("probe = ")
            .expect("the source binds `probe`");
        let world = eval_with(
            decls,
            expr.trim().trim_end_matches(';'),
            ForeignRegistry::<f32>::new(),
        )
        .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
        world.arena().get(world.result().unwrap()).unwrap().clone()
    };
    // The position solves the binding's variable.
    for (why, src) in [
        (
            "`Int` position",
            "module Test where\nf :: Int;\nf = let a = 1 in a + 1;\nprobe = 0.0;",
        ),
        (
            "`Double` position",
            "module Test where\nf :: Double;\nf = let a = 1 in a + 1.0;\nprobe = 0.0;",
        ),
    ] {
        assert!(infer(src).is_ok(), "`{src}` must typecheck ({why})");
    }
    // With NO position the binding is still defaulted to `Integer`, so the value
    // is exact — decoded from the sum, which is the representation now.
    let world = eval_with("", "let a = 1 in a + 2", ForeignRegistry::<f32>::new())
        .expect("the defaulted binding must compile");
    assert_eq!(
        common::integer_value(&world, world.arena().get(world.result().unwrap()).unwrap()),
        3.into(),
        "an unconstrained `let` literal defaults to `Integer` (Report §4.3.4)"
    );
    // A genuinely polymorphic binding is untouched by the channel.
    //
    // The `probe` must be an `IO` action: `probe = f 1.0 + 0.0` is REJECTED by
    // GHC 9.10.3 with `No instance for 'Fractional (IO t0)'`, because `probe`'s
    // type is fixed to `IO t` by the entry contract and the `+` would have to
    // run on it. The binding is what is under test, so it is placed in an `IO`
    // statement whose value is discarded — the same polymorphism, a legal shape.
    assert!(
        infer(
            "f :: a -> a;\nf x = let y = x in y;\n\
             main = do { write (Just (show (f 1.0))) stdout; return () };"
        )
        .is_ok(),
        "a polymorphic `let` binding must keep working"
    );
    // The `Ratio` case that motivated the channel: `signum` spells its field
    // through `fromInteger`, so it needs the field's type at `Ratio Int`.
    // `run` here returns the VALUE (this test builds its own helper), and a
    // LIFTED `Int` is `Sum(I#, [Int#])`, so the word is one projection down.
    let value = run("r :: Ratio Int;\nr = Ratio { __ratioNum = 3, __ratioDen = 4 };\nq = signum r;\nprobe = q.__ratioNum;");
    match value {
        crate::arena::Value::Sum(_, fields) => match fields.first() {
            Some(_) => {}
            None => panic!("an `Int` sum must carry its payload"),
        },
        other => panic!("expected a lifted Int, got {other:?}"),
    }
}

#[test]
fn from_integral_is_from_integer_of_to_integer() {
    // Report §9 defines `fromIntegral = fromInteger . toInteger`, so it needs no
    // machinery of its own. Measured GHC: `fromIntegral (3::Int) :: Double` is
    // `3.0`, `:: Integer` is `3`, and a `Double` SOURCE has no `Integral`
    // instance.
    let infer = |src: &str| {
        let toks = crate::lexer::tokenize(src).expect("lex");
        let mut prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
        crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
            .expect("desugar");
        crate::types::infer::infer_module(&prog, Mode::Strict)
    };
    let run = |src: &str| {
        let (decls, expr) = src
            .rsplit_once("probe = ")
            .expect("the source binds `probe`");
        let world = eval_with(
            decls,
            expr.trim().trim_end_matches(';'),
            ForeignRegistry::<f32>::new(),
        )
        .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
        let value = world.arena().get(world.result().unwrap()).unwrap().clone();
        (world, value)
    };
    let (w, value) = run("x :: Double;\nx = fromIntegral (3 :: Int);\nprobe = x;");
    assert_double(&w, &value, 3.0);
    let world = eval_with(
        "x :: Integer;\nx = fromIntegral (3 :: Int);",
        "x",
        ForeignRegistry::<f32>::new(),
    )
    .expect("the `Integer` target must compile");
    assert_eq!(
        common::integer_value(&world, world.arena().get(world.result().unwrap()).unwrap()),
        3.into()
    );
    // The source must be `Integral`: `Double` is not. GHC rejects this with
    // `No instance for Integral Double`, and so does rill — the source type is
    // fixed by the signature before defaulting, so the registry is asked and
    // answers no.
    let err = match infer(
        "module Test where\nx :: Integer;\nx = fromIntegral (2.7 :: Double);\nprobe = 0.0;",
    ) {
        Ok(_) => panic!("`fromIntegral` from a `Double` must be rejected (GHC rejects it)"),
        Err(e) => e.to_string(),
    };
    assert!(
        err.contains("no instance of `Integral`"),
        "expected a missing-instance error, got: {err}"
    );
}

#[test]
fn integral_division_satisfies_the_report_sign_laws() {
    // Report §6.4.2: `quot` truncates toward ZERO and `div` toward NEGATIVE
    // INFINITY, so `rem` takes the dividend's sign and `mod` the divisor's.
    // Every value below is GHC 9.10.3's, measured:
    //   (3, 1, 3, 1, -3, -1, -4, 1)
    let run_num = |src: &str| {
        let (decls, expr) = src
            .rsplit_once("probe = ")
            .expect("the source binds `probe`");
        let world = eval_with(
            decls,
            expr.trim().trim_end_matches(';'),
            ForeignRegistry::<f32>::new(),
        )
        .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
        // A LIFTED `Int` is `Sum(I#, [Int#])`, so the word is one projection
        // down — matching `IntHash` read the UNLIFTED payload.
        let v = world.arena().get(world.result().unwrap()).unwrap();
        un_int(&world, v).unwrap_or_else(|| panic!("expected an Int, got {v:?}"))
    };
    for (expr, want) in [
        ("quot (7 :: Int) 2", 3),
        ("rem (7 :: Int) 2", 1),
        ("div (7 :: Int) 2", 3),
        ("mod (7 :: Int) 2", 1),
        ("quot (-7 :: Int) 2", -3),
        ("rem (-7 :: Int) 2", -1),
        ("div (-7 :: Int) 2", -4),
        ("mod (-7 :: Int) 2", 1),
    ] {
        assert_eq!(run_num(&format!("probe = {expr};")), want, "`{expr}`");
    }
    // The Report law holds on both pairs.
    for (a, b) in [(7i64, 2i64), (-7, 2), (7, -2), (-7, -2)] {
        let q = run_num(&format!("probe = quot ({a} :: Int) {b};"));
        let r = run_num(&format!("probe = rem ({a} :: Int) {b};"));
        assert_eq!(
            q * b + r,
            a,
            "`({a} quot {b}) * {b} + ({a} rem {b}) == {a}`"
        );
        let d = run_num(&format!("probe = div ({a} :: Int) {b};"));
        let m = run_num(&format!("probe = mod ({a} :: Int) {b};"));
        assert_eq!(d * b + m, a, "`({a} div {b}) * {b} + ({a} mod {b}) == {a}`");
    }
    // `Integral` is a real class, and `Double` is NOT in it (Report Table 6.1).
    let infer = |src: &str| {
        let toks = crate::lexer::tokenize(src).expect("lex");
        let mut prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
        crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
            .expect("desugar");
        crate::types::infer::infer_module(&prog, Mode::Strict)
    };
    assert!(
        infer(
            "module Test where\nf :: Integral a => a -> a -> a;\nf x y = quot x y;\nprobe = 0.0;"
        )
        .is_ok(),
        "`Integral a =>` must supply `quot`"
    );
    // A `Double` position is REJECTED, as GHC does (`No instance for Integral
    // Double arising from a use of quot`). The declared type fixes the call's
    // class variable before any stage sees a residual, so the instance registry
    // — not defaulting — is what answers, and it has no `Integral Double`.
    for (why, src) in [
        (
            "a nullary signature fixes the result",
            "module Test where\nx :: Double\nx = quot 7 2\nprobe = 0.0;",
        ),
        (
            "a parameterised signature fixes an operand",
            "module Test where\ng :: Double -> Double -> Double\ng x y = quot x y\nprobe = 0.0;",
        ),
    ] {
        let err = match infer(src) {
            Ok(_) => panic!("`{src}` must be rejected ({why})"),
            Err(e) => e.to_string(),
        };
        assert!(
            err.contains("no instance of `Integral`"),
            "expected a missing-instance error ({why}), got: {err}"
        );
    }
    // The same methods at a type that IS `Integral` still type.
    for (why, src) in [
        (
            "`Int` is Integral",
            "module Test where\nx :: Int\nx = quot 7 2\nprobe = 0.0;",
        ),
        (
            "`Integer` is Integral",
            "module Test where\nx :: Integer\nx = quot 7 2\nprobe = 0.0;",
        ),
    ] {
        assert!(infer(src).is_ok(), "`{src}` must compile ({why})");
    }
    // `toInteger` widens exactly.
    let to_int = |src: &str| {
        let (decls, expr) = src
            .rsplit_once("probe = ")
            .expect("the source binds `probe`");
        let world = eval_with(
            decls,
            expr.trim().trim_end_matches(';'),
            ForeignRegistry::<f32>::new(),
        )
        .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
        match world.arena().get(world.result().unwrap()).unwrap() {
            v @ crate::arena::Value::Sum(..) => common::integer_value(&world, v),
            other => panic!("expected an Integer, got {other:?}"),
        }
    };
    assert_eq!(to_int("probe = toInteger (5 :: Int);"), 5.into());
}

#[test]
fn a_signature_context_restricts_its_body() {
    // Haskell 2010 §4.1.3: a type signature's context RESTRICTS the body. Every
    // expectation below is GHC 9.10.3's measured behaviour.
    let infer = |src: &str| {
        let toks = crate::lexer::tokenize(src).expect("lex");
        let mut prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
        crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
            .expect("desugar");
        crate::types::infer::infer_module(&prog, Mode::Strict)
    };
    // REJECTED: `(<)` needs `Ord`, which no context supplies.
    for (why, src) in [
        (
            "no context at all",
            "module Test where\nf :: a -> a -> Bool;\nf x y = x < y;\nprobe = 0.0;",
        ),
        (
            "`Num` does not entail `Ord`",
            "module Test where\nf :: Num a => a -> Bool;\nf x = x < x;\nprobe = 0.0;",
        ),
        (
            "`Eq` does not entail `Ord`",
            "module Test where\nf :: Eq a => a -> Bool;\nf x = x < x;\nprobe = 0.0;",
        ),
    ] {
        let err = match infer(src) {
            Ok(_) => panic!("`{src}` must be rejected ({why})"),
            Err(e) => e.to_string(),
        };
        assert!(
            err.contains("no witness for `Ord`"),
            "expected a context-witness error ({why}), got: {err}"
        );
    }
    // ACCEPTED: the context supplies it, directly or through a superclass.
    for (why, src) in [
        (
            "`Ord a` is exactly what `(<)` needs",
            "module Test where\nf :: Ord a => a -> a -> Bool;\nf x y = x < y;\nprobe = 0.0;",
        ),
        (
            "`Ord` entails `Eq`",
            "module Test where\nf :: Ord a => a -> Bool;\nf x = x == x;\nprobe = 0.0;",
        ),
        (
            "`Num a` is what `(+)` needs",
            "module Test where\nf :: Num a => a -> a -> a;\nf x y = x + y;\nprobe = 0.0;",
        ),
        (
            "a CONCRETE type needs no witness",
            "module Test where\nf :: Double -> Double -> Bool;\nf x y = x < y;\nprobe = 0.0;",
        ),
        (
            "an UNSIGNED binding's context is inferred, not violated",
            "module Test where\nf (Just x) | x > 2.0 = 10.0 | otherwise = 0.0;\nf Nothing = 99.0;\nprobe = 0.0;",
        ),
    ] {
        assert!(
            infer(src).is_ok(),
            "`{src}` must be accepted ({why}): {:?}",
            infer(src).err().map(|e| e.to_string())
        );
    }
}

#[test]
fn an_open_expectation_defers_instead_of_failing() {
    // A result-directed method whose expected RESULT is still a type VARIABLE is
    // the ordinary mid-inference state, not an error (Haskell 2010 §4.3.4). GHC
    // measures `fromInteger 2 + 0.5` as Core
    //   `(+ @Double $fNumDouble (fromInteger @Double $fNumDouble (IS 2#)) (D# 0.5##))`
    // — ONE `a` shared by `(+)`, `Num a` and `Fractional a`, decided by
    // DEFAULTING at the group's close. The apply path used to demand a CONCRETE
    // expectation and reject the program; the bare-reference path already
    // deferred, which is why `2 + 0.5` worked while `fromInteger 2 + 0.5` did not.
    let run_num = |src: &str| {
        let (decls, expr) = src
            .rsplit_once("probe = ")
            .expect("the source must bind `probe`");
        let world = eval_with(
            decls,
            expr.trim().trim_end_matches(';'),
            ForeignRegistry::<f32>::new(),
        )
        .unwrap_or_else(|e| panic!("`{src}` must typecheck: {e}"));
        // A LIFTED scalar is a CONSTRUCTOR (`D#`/`I#`/`IS`), so the payload
        // decides which number this is — `Sum(0, [Double#])` is a `Double`, not
        // an `Integer`. Asking `integer_value` first made `2.5` read as an
        // `Integer` and the assertion fail with "expected an Integer".
        let value = world.arena().get(world.result().unwrap()).unwrap();
        if let Some(d) = un_double(&world, value) {
            return format!("Double({d})");
        }
        // `Int` and `Integer` share the tag AND the payload (measured on GHC
        // 9.10.3: `I# :: Int# -> Int`, `IS :: Int# -> Integer`), so the VALUE
        // cannot tell them apart — the DECLARED entry type does.
        let entry_ty = declared_ty_name(decls, expr.trim().trim_end_matches(';'));
        if let Some(i) = un_int(&world, value) {
            if entry_ty.as_deref() == Some("Integer") {
                format!("Integer({i})")
            } else {
                format!("Int({i})")
            }
        } else {
            format!("Integer({})", common::integer_value(&world, value))
        }
    };
    // One `a` for both operands: `0.5` forces `Fractional`, so `a := Double`.
    assert_eq!(run_num("probe = fromInteger 2 + 0.5;"), "Double(2.5)");
    assert_eq!(run_num("probe = 0.5 + fromInteger 2;"), "Double(2.5)");
    // The argument may be any `Integer`, not only a literal.
    assert_eq!(
        run_num("k :: Integer\nk = 2\nprobe = fromInteger k + 0.5;"),
        "Double(2.5)"
    );
    // With NO fractional operand the same judgement defaults to `Integer`.
    assert_eq!(
        run_num("probe = fromInteger (2 :: Integer) + fromInteger (1 :: Integer);"),
        "Integer(3)"
    );
    // A USER class is still not defaultable (§4.3.4's standard-class rule):
    // GHC rejects `z + 0.5` for `z :: Z a => a`, and so must rill.
    let user =
        "class Z a where { z :: a; }\ninstance Z Double where { z = 1.5; }\nprobe = z + 0.5;";
    let (decls, expr) = user.rsplit_once("probe = ").unwrap();
    let err = match eval_with(
        decls,
        expr.trim().trim_end_matches(';'),
        ForeignRegistry::<f32>::new(),
    ) {
        Ok(_) => panic!("a non-standard class variable must not be defaulted"),
        Err(e) => e,
    };
    assert!(
        err.to_string().contains("Ambiguous")
            || err.to_string().contains("expected type unknown")
            || err.to_string().contains("expected type is not concrete"),
        "expected an ambiguity diagnostic, got: {err}"
    );
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
#[test]
fn a_nullary_method_inside_a_buffer_operand_still_resolves() {
    // The shared application rule ran a bare inference with `?` first, so a
    // nullary argument that only types under the parameter's EXPECTED type
    // (`zero` — a result-directed method with nothing of its own to solve the
    // class variable) aborted the application before the fallback could run.
    // The defect was a COMPILE ERROR, so compilation succeeding is the
    // requirement here; the operator's own result type is checked too.
    let mut ffi = ForeignRegistry::<f32>::new();
    crate::register::register_foreign_generators(&mut ffi);
    let src = "module Test where\nclass Zero a where { zero :: a; }\n\
               instance Zero (FixedBuffer a) where { zero = sine 440.0 0.5 0.0; }\n\
               x :: FixedBuffer Double = sine 440.0 0.5 0.0 + zero;\n\
               probe = 0.0;";
    let ir = crate::compile_eval::<f32, 256>(src, "x", Mode::Complete)
        .expect("a nullary method in a Buffer operand must resolve by the expected type");
    assert!(
        ir.dicts
            .iter()
            .any(|d| d.class == "Zero" && d.ty_key == "FixedBuffer"),
        "`zero` must select `Zero (FixedBuffer Double)`; table = {:?}",
        ir.dicts
            .iter()
            .map(|d| (d.class.clone(), d.ty_key.clone()))
            .collect::<Vec<_>>()
    );
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
#[test]
fn a_literal_does_not_widen_into_a_buffer_parameter() {
    // GHC 9.10.3: `((\b -> b) 1.0) :: Buffer` is a type error (`No instance for
    // Fractional (FixedBuffer Double)`). The shared rule used the operator path's
    // literal carve-out — a literal in a `Buffer` parameter position is that
    // buffer's constant — for EVERY application, so this compiled.
    match infer_err("probe = ((\\b -> b) 1.0) :: FixedBuffer Double;")
        .expect("a literal must not widen into a Buffer parameter")
    {
        crate::CompileError::Type { msg, .. } => assert!(
            msg.contains("cannot unify"),
            "the rejection must be a unification failure, got: {msg}"
        ),
        other => panic!("expected a type error, got {other:?}"),
    }
    // The operator path's carve-out stays: a literal operand of a Buffer
    // operator IS that buffer's constant.
    //
    // Measured through `compile_eval` with the generators registered, which is
    // the path a real program takes: `infer_err` above runs BARE inference with
    // no FFI table, so `sine` is not in scope there and the call fails as
    // "FixedBuffer Double vs IO a" for a reason that has nothing to do with the
    // carve-out. Asserting the carve-out through that helper would pin the
    // helper's blind spot, not the rule.
    let mut ffi = ForeignRegistry::<f32>::new();
    crate::register::register_foreign_generators(&mut ffi);
    assert!(
        crate::compile_eval::<f32, 256>("probe = sine 440.0 0.5 0.0 * 0.5;", "probe", Mode::Strict)
            .is_ok(),
        "a literal operand of a Buffer operator must still be accepted"
    );
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
#[test]
fn a_literal_at_a_builtin_buffer_parameter_is_that_buffers_constant() {
    // Haskell 2010 §6.4.1 `fromInteger`-polymorphism: the literal takes the
    // type its position demands, and a foreign builtin's `Buffer` slot demands
    // a buffer — so `arrayFromBuffer 1` is the block's constant. GHC 9.10.3
    // accepts `arrayFromBuffer 1` at the FFI boundary the same way.
    let mut ffi = ForeignRegistry::<f32>::new();
    crate::register::register_foreign_generators(&mut ffi);
    let ir = crate::compile_eval::<f32, 256>(
        "probe = length (elems (arrayFromBuffer 1));",
        "probe",
        Mode::Strict,
    )
    .expect("a literal at a buffer parameter is that buffer's constant");
    let mut world = WorldState::<f32, 256>::new(crate::program::WorldConfig {
        ffi: Some(ffi),
        params: rill_core::Params::new(RATE),
        ..Default::default()
    });
    crate::test_eval(&ir, &mut world).expect("the primitive must run");
    let r = world.result().expect("the program produced no result");
    assert_eq!(
        world.arena().get(r).expect("live"),
        &crate::arena::Value::IntHash(256),
        "the buffer's constant fills the whole block"
    );
    // A NON-literal still does not widen into a `Buffer` parameter.
    assert!(
        infer_err("probe = ((\\b -> b) 1.0) :: FixedBuffer Double;").is_some(),
        "a non-literal must not widen into a Buffer parameter"
    );
}

#[test]
fn a_constructor_class_method_section_is_a_curried_value() {
    // GHC: `g = fmap (+ 1)` is `Functor f => f Integer -> f Integer`, and
    // `g (Just 1)` is `Just 2`. The constructor-class dispatch demanded its
    // exact arity, so a partial application was rejected even though the
    // missing argument is exactly the one that selects the instance.
    let src = r#"
        g = fmap (+ 1.0);
        probe = case g (Just 1.0) of { Nothing -> 0.0; Just x -> x };
    "#;
    let prog = run(src);
    let v = prog.result().unwrap();
    assert_double(&prog, &prog.arena().get(v).unwrap(), 2.0);
    // The SAME binding is usable at another container: the instance is selected
    // at each use site, not at the binding.
    //
    // SCOPE OF THIS FIX — a known limitation, not a general solution: the
    // β-substitution in `lower_applied_method_binding_site` covers a
    // single-expression use and the FIRST statement of a `do` block ONLY. A
    // `do` block lowers as nested fragments, so a binding whose name is a
    // fragment capture is skipped — a `g = fmap (+ 1.0)` reached from the
    // second `do` statement or passed as a higher-order argument is still
    // rejected ("the argument type is not a constructor application") where
    // GHC 9.10.3 accepts it. That is the same gap as bare `g = fmap`: the
    // instance is chosen at the use site, so both need a runtime dictionary.
    // Recorded as an open defect; `a_method_binding_works_after_the_first_do_
    // statement` below pins the current failure.
    let src = r#"
        g = fmap (+ 1.0);
        probe = length (g [1.0, 2.0]);
    "#;
    let prog = run(src);
    let v = prog.result().unwrap();
    assert_int(&prog, &prog.arena().get(v).unwrap(), 2);
}

#[test]
#[ignore = "open defect: `g = fmap (+ 1.0)` leaves the CONTAINER variable unresolved \
            (extended defaulting of a constructor variable), not a dispatch gap — \
            measured: it compiles in a one-statement `do` but not in a two-statement one, \
            and `g xs = fmap (+ 1.0) xs` fails too. The runtime dictionary this row used \
            to blame is now built and used; see OD-85."]
fn a_method_binding_works_after_the_first_do_statement() {
    // GHC 9.10.3 accepts all of these. rill reaches the rewrite only when the
    // binding is not a fragment capture, i.e. a single-expression use or the
    // first `do` statement.
    assert_eq!(
        run_out("g = fmap (+ 1.0);\nmain = do { write (Just (show (0 :: Int))) stdout; write (Just (show ((length (g [1.0, 2.0])) :: Int))) stdout; return () };"),
        "02"
    );
}

#[test]
fn a_point_free_definition_is_its_remaining_function() {
    // Haskell 2010 §4.4.3.1: `n = negate` at `n :: Num a => a -> a` is the same
    // judgement as `n = \p -> negate p`. A definition whose λ-nest is SHORTER
    // than its signature's argument list is therefore legal, and its body's
    // value is the remaining function — the body is not required to consume the
    // signature's arrows itself.
    //
    // Every expectation below is GHC 9.10.3's, measured.
    let infer = |src: &str| {
        let toks = crate::lexer::tokenize(src).expect("lex");
        let mut prog = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
        crate::desugar::desugar_program(&mut prog, crate::types::ty::ModuleId::default())
            .expect("desugar");
        crate::types::infer::infer_module(&prog, Mode::Strict)
    };
    let run_out = |src: &str| {
        let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
            src,
            crate::WorldConfig {
                ffi: Some(ForeignRegistry::new()),
                ..Default::default()
            },
        )
        .unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
        prog.run()
            .unwrap_or_else(|e| panic!("`{src}` must run: {e:?}"));
        prog.stdout().concat()
    };
    // ACCEPTED, and they answer GHC's values.
    for (why, src, want) in [
        (
            "`n = negate` runs the method",
            "n :: Num a => a -> a;\nn = negate;\nmain = do { write (Just (show ((n 1.5) :: Double))) stdout; return () };",
            "-1.5",
        ),
        (
            "`n = abs` runs the method",
            "n :: Num a => a -> a;\nn = abs;\nmain = do { write (Just (show ((n (-3.5)) :: Double))) stdout; return () };",
            "3.5",
        ),
        (
            "`g = quot` at two arguments",
            "g :: Integral a => a -> a -> a;\ng = quot;\nmain = do { write (Just (show (g (-7 :: Int) 2))) stdout; return () };",
            "-3",
        ),
        (
            "`g = rem` at two arguments",
            "g :: Integral a => a -> a -> a;\ng = rem;\nmain = do { write (Just (show (g (-7 :: Int) 2))) stdout; return () };",
            "-1",
        ),
    ] {
        assert_eq!(run_out(src), want, "{why}");
    }
    for (why, src) in [
        (
            "one arrow",
            "module Test where\nn :: Num a => a -> a;\nn = negate;\nprobe = 0.0;",
        ),
        (
            "two arrows",
            "module Test where\ng :: Integral a => a -> a -> a;\ng = quot;\nprobe = 0.0;",
        ),
        (
            "a partial method application",
            "module Test where\nh :: Integral a => a -> a;\nh = quot 1;\nprobe = 0.0;",
        ),
    ] {
        assert!(infer(src).is_ok(), "`{src}` must compile ({why})");
    }
    // REJECTED: the body is not a function at all, so the remaining arrows have
    // nothing to consume. GHC reports `Could not deduce Num (a -> a)` /
    // `No instance for Num (Int -> Int)`.
    for (why, src, needle) in [
        (
            "a literal at a one-arrow constrained signature",
            "module Test where\nn :: Num a => a -> a;\nn = 1;\nprobe = 0.0;",
            "no instance of `Num` for type `a -> a`",
        ),
        (
            "a literal at a one-arrow plain signature",
            "module Test where\nh :: Int -> Int;\nh = 1;\nprobe = 0.0;",
            "no instance of `Num` for type `Int -> Int`",
        ),
    ] {
        let err = match infer(src) {
            Ok(_) => panic!("`{src}` must be rejected ({why})"),
            Err(e) => e.to_string(),
        };
        assert!(
            err.contains(needle),
            "expected `{needle}` ({why}), got: {err}"
        );
    }
    // A CONSTRAINED signature's variables are rigid in its body too. `a`, `b`
    // and `c` are three declared types, so a body returning `x : a` cannot
    // inhabit `c`: GHC reports "Couldn't match expected type ‘c’ with actual
    // type ‘a’ — ‘a’ is a rigid type variable bound by the type signature".
    // Without the provenance the constrained path unified `c := a` and accepted
    // it, which is a signature the definition contradicts.
    for (why, src, needle) in [(
        "a constrained result variable is rigid",
        "module Test where\nf :: Num a => a -> b -> c;\nf x y = x;\nprobe = 0.0;",
        "cannot unify signature type variable",
    )] {
        let err = match infer(src) {
            Ok(_) => panic!("`{src}` must be rejected ({why})"),
            Err(e) => e.to_string(),
        };
        assert!(
            err.contains(needle),
            "expected `{needle}` ({why}), got: {err}"
        );
    }
    // The same shape IS well typed when the result is the declared variable.
    assert!(
        infer("module Test where\nf :: Num a => a -> b -> a;\nf x y = x;\nprobe = 0.0;").is_ok(),
        "`a -> b -> a` with body `x` is well typed (GHC accepts)"
    );
    // The same obligation at an UNDER-APPLIED body: the definition binds one of
    // the two arrows it declares, so the right-hand side owes `Int -> Int` and
    // `x : Int` does not inhabit it. GHC: `Couldn't match expected type
    // ‘Int -> Int’ with actual type ‘Int’`.
    for (why, src) in [
        (
            "one λ for two arrows",
            "module Test where\nf :: Int -> Int -> Int;\nf x = x;\nprobe = 0.0;",
        ),
        (
            "two λs for one arrow",
            "module Test where\nf :: Int -> Int;\nf x y = x;\nprobe = 0.0;",
        ),
    ] {
        assert!(infer(src).is_err(), "`{src}` must be rejected ({why})");
    }
    // The shapes that ARE well typed at those signatures.
    for (why, src) in [
        (
            "a λ for both arrows",
            "module Test where\nf :: Int -> Int -> Int;\nf x y = x;\nprobe = 0.0;",
        ),
        (
            "one λ, then a λ literal",
            "module Test where\nf :: Int -> Int -> Int;\nf x = \\y -> x;\nprobe = 0.0;",
        ),
    ] {
        assert!(infer(src).is_ok(), "`{src}` must compile ({why})");
    }
}
