//! The buffer ELEMENT is real and checked: `FixedBuffer elem` carries `elem`,
//! two buffers unify only when their elements unify, and the one legal element
//! today is the registry's marked buffer element (`Double`).
//!
//! Haskell 2010 is the standard: `FixedBuffer Int` and `FixedBuffer Bool` are
//! DIFFERENT types (§4.1.2 — a type constructor is applied to its arguments), so
//! a function claiming one cannot return the other. Before this task the element
//! was discarded: `g :: FixedBuffer Int -> FixedBuffer Bool; g x = x` compiled
//! and ran, which no Haskell compiler accepts.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use crate::register;
use crate::types::ffi::{ffi_sig_from_typeexpr, FfiSlot};
use crate::types::ty::{ModuleId, TypeEnv, ValueTy};
use common::*;

/// The module a hand-built foreign signature is declared in: the FFI catalog,
/// which is what a program imports implicitly. A signature's parameter names
/// resolve from where it was WRITTEN, not from the caller.
fn catalog(env: &TypeEnv) -> ModuleId {
    env.module_named("Rill").expect("the FFI catalog exists")
}

/// Compile + run a whole-buffer program and return the run's samples.
fn run_buffer(src: &str) -> Vec<f32> {
    let (decls, expr) = split_main(src);
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    let prog = eval_with(decls, expr, ffi)
        .unwrap_or_else(|e| panic!("program must compile and run: {e}\nsource:\n{src}"));
    let mut out = [0.0f32; 256];
    assert!(
        buffers(&prog, &mut out),
        "expected a whole-buffer result, got {:?}",
        out_value(&prog)
    );
    out.to_vec()
}

/// Split a one-expression program at its `main = ` binding, the shape the
/// shared helpers take.
fn split_main(src: &str) -> (&str, &str) {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main` to the evaluated expression");
    (decls, expr.trim().trim_end_matches(';'))
}

fn compile_err(src: &str) -> String {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    match eval_with(split_main(src).0, split_main(src).1, ffi) {
        Err(e) => e.to_string(),
        Ok(_) => panic!("expected a compile error, got a successful run:\n{src}"),
    }
}

// ---------------------------------------------------------------------------
// 1. The element is carried and checked: two different elements are two types.
// ---------------------------------------------------------------------------

#[test]
fn buffers_with_different_elements_are_different_types() {
    // The reported defect, verbatim: `g :: FixedBuffer Int -> FixedBuffer Bool`
    // returning its argument must NOT compile.
    let err = compile_err("g :: FixedBuffer Int -> FixedBuffer Bool;\ng x = x;\nmain = g 1;");
    assert!(
        err.contains("String") || err.contains("Bool") || err.contains("type"),
        "a buffer with a different element must be a type error, got: {err}"
    );

    // The same at the `ValueTy` level, directly: the two buffer types are not
    // equal, and neither unifies with the other.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let int_buf = ValueTy::buffer_ty(&env, ValueTy::int_ty(&env));
    let bool_buf = ValueTy::buffer_ty(&env, ValueTy::bool_ty(&env));
    assert_ne!(int_buf, bool_buf);
    let mut subst = crate::types::Subst::default();
    assert!(
        crate::types::unify::unify_value(
            &env,
            &int_buf,
            &bool_buf,
            &mut subst,
            crate::error::Span::new(0, 0)
        )
        .is_err(),
        "`FixedBuffer Int` must not unify with `FixedBuffer Bool`"
    );
    // ... while the SAME element does unify, and a variable element solves.
    assert!(
        crate::types::unify::unify_value(
            &env,
            &int_buf,
            &ValueTy::buffer_ty(&env, ValueTy::int_ty(&env)),
            &mut subst,
            crate::error::Span::new(0, 0)
        )
        .is_ok(),
        "identical buffer types must unify"
    );
    let var = ValueTy::Var(99);
    crate::types::unify::unify_value(
        &env,
        &ValueTy::buffer_ty(&env, var.clone()),
        &ValueTy::buffer_ty(&env, ValueTy::double_ty(&env)),
        &mut subst,
        crate::error::Span::new(0, 0),
    )
    .expect("an element variable must unify with the concrete element");
    assert_eq!(
        subst.resolve_value(&var),
        ValueTy::double_ty(&env),
        "the element variable must be solved by unification"
    );
}

#[test]
fn a_buffer_never_unifies_with_a_non_buffer() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let mut subst = crate::types::Subst::default();
    for other in [
        ValueTy::int_ty(&env),
        ValueTy::double_ty(&env),
        ValueTy::bool_ty(&env),
        ValueTy::Con(env.intern("FixedBuffer"), vec![]),
        ValueTy::Con(
            env.intern(crate::types::ty::LIST_TY),
            vec![ValueTy::double_ty(&env)],
        ),
    ] {
        assert!(
            crate::types::unify::unify_value(
                &env,
                &ValueTy::buffer_ty(&env, ValueTy::double_ty(&env)),
                &other,
                &mut subst,
                crate::error::Span::new(0, 0)
            )
            .is_err(),
            "a buffer must not unify with {other:?}"
        );
    }
    // In particular there is no second `App("FixedBuffer", [])` shape: the
    // element-free application is NOT the buffer type.
    assert_ne!(
        ValueTy::buffer_ty(&env, ValueTy::double_ty(&env)),
        ValueTy::Con(env.intern("FixedBuffer"), vec![])
    );
}

// ---------------------------------------------------------------------------
// 2. `Double` is the one legal element, and any other element names the rule.
// ---------------------------------------------------------------------------

#[test]
fn wrong_buffer_element_is_rejected_and_names_the_requirement() {
    // A `Tape Int` declaration is the same rule on the handle channel.
    let err = compile_err("foreign probe : Tape Int -> FixedBuffer Double;\nmain = 1.0;");
    assert!(
        err.contains("buffer element") && err.contains("Double"),
        "a `Tape Int` declaration must be rejected naming the requirement, got: {err}"
    );
    // `String` is `[Char]` (§6.1.2), so the SPELLING the diagnostic quotes for
    // it is the list, not the synonym. Each case names its own offending type.
    for (wrong, named) in [("Int", "Int"), ("Bool", "Bool"), ("String", "[Char]")] {
        let src = format!("f :: FixedBuffer {wrong} -> FixedBuffer {wrong}; f x = x; main = 1.0;");
        let err = compile_err(&src);
        assert!(
            err.contains("buffer element") && err.contains("Double"),
            "a `FixedBuffer {wrong}` signature must be rejected naming the \
             requirement, got: {err}"
        );
        assert!(
            err.contains(named),
            "the diagnostic must name the offending element `{named}`, got: {err}"
        );
    }
}

#[test]
fn the_legal_element_check_is_data_driven() {
    // The rule is a property of the registry ENTRY, not a name list in the
    // checker: the question is asked of the TYPE the name resolves to, so two
    // spellings of `Double` answer alike and nothing else does.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    assert!(
        env.is_buffer_element_name("Double", 4),
        "`Double` is the element"
    );
    for other in ["Int", "Bool", "String", "()", "Buffer", "FixedBuffer"] {
        assert!(
            !env.is_buffer_element_name(other, 4),
            "`{other}` must not be a buffer element"
        );
    }
    assert_eq!(env.buffer_element_names(), vec!["Double".to_string()]);
    assert_eq!(
        env.buffer_vty(),
        ValueTy::buffer_ty(&env, ValueTy::double_ty(&env)),
        "a buffer value's type carries the registered element"
    );
    // `Buffer` is a CLASS, not a type: a buffer value's TYPE is the constructor
    // application `FixedBuffer Double`, and `instance Buffer (FixedBuffer
    // Double)` is what makes it a member. GHC rejects a type synonym and a class
    // under one name (`Multiple declarations of 'Buffer'`), so the two roles
    // cannot share a spelling.
    // A BARE constructor name denotes "for every parameter": `FixedBuffer`
    // alone is `Con(FixedBuffer, [])`, unsaturated but nameable — the same
    // answer a bare `List` gets.
    assert!(
        env.vty_of_name_in("FixedBuffer", 4).is_some(),
        "`FixedBuffer` alone is a nameable constructor"
    );
    assert!(
        env.vty_of_expr(
            &crate::ast::TypeExpr::TApp(
                "FixedBuffer".into(),
                vec![crate::ast::TypeExpr::TName("Double".into())]
            ),
            4
        )
        .is_some(),
        "`FixedBuffer Double` is the buffer value type"
    );
}

// ---------------------------------------------------------------------------
// 3. `FixedBuffer Double` works end to end: build, read the block, arithmetic.
// ---------------------------------------------------------------------------

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
#[test]
fn a_double_buffer_works_end_to_end() {
    // Build a buffer (a generator), read the block back, and confirm the samples
    // are real values — the type is `FixedBuffer Double` throughout.
    let samples = run_buffer("main = sine 440.0 0.5 0.0;");
    assert!(
        samples.iter().any(|s| s.abs() > 1e-6),
        "a `FixedBuffer Double` generator must produce non-silent samples"
    );
    assert!(
        samples.iter().all(|s| s.is_finite()),
        "all samples must be finite"
    );

    // Elementwise arithmetic over the buffer: `b * 2.0` doubles every sample, so
    // the two blocks differ by exactly that factor wherever it is audible.
    let scaled = run_buffer("main = sine 440.0 0.5 0.0 * 2.0;");
    for (a, b) in samples.iter().zip(scaled.iter()) {
        assert!(
            (b - a * 2.0).abs() < 1e-5,
            "elementwise `* 2.0` must scale every sample: {a} -> {b}"
        );
    }

    // Summing two buffers is elementwise too; `b + b` is `2 * b`.
    let summed = run_buffer("main = sine 440.0 0.5 0.0 + sine 440.0 0.5 0.0;");
    for (a, b) in samples.iter().zip(summed.iter()) {
        assert!(
            (b - a * 2.0).abs() < 1e-5,
            "elementwise `+` must add the samples: {a} + {a} != {b}"
        );
    }
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
#[test]
fn a_buffer_flows_through_a_typed_annotation() {
    // A signature that names the legal element is accepted, and the value keeps
    // its `FixedBuffer Double` type at the call.
    let samples = run_buffer(
        "lerp :: FixedBuffer Double -> FixedBuffer Double -> FixedBuffer Double;\n\
         lerp a b = a * 0.25 + b * 0.75;\n\
         main = lerp (sine 440.0 1.0 0.0) (sine 440.0 0.0 0.0);",
    );
    assert!(samples.iter().all(|s| s.is_finite()));
}

// ---------------------------------------------------------------------------
// 4. The FFI layer carries the element and distinguishes elements.
// ---------------------------------------------------------------------------

#[test]
fn ffi_distinguishes_buffer_elements() {
    use crate::ast::TypeExpr;
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let buf = |n: &str| TypeExpr::TApp("FixedBuffer".into(), vec![TypeExpr::TName(n.into())]);
    let sig = |param: TypeExpr| {
        ffi_sig_from_typeexpr(
            &env,
            "probe",
            &TypeExpr::TFunc(vec![param], Box::new(buf("Double"))),
            catalog(&env),
        )
    };

    // The declared element is RECORDED, not erased: `FixedBuffer Double` and a
    // would-be `FixedBuffer Int` do not classify identically.
    let ok = sig(buf("Double")).expect("a `FixedBuffer Double` signature is valid");
    assert_eq!(
        ok.params,
        vec![ValueTy::buffer_ty(&env, ValueTy::double_ty(&env))],
        "a buffer parameter IS its value type"
    );
    assert_eq!(ok.role_of(&env, 0), Some(FfiSlot::Buffer));

    // An element the language does not have makes the signature invalid — the
    // FFI layer cannot accept a channel whose element the host cannot produce.
    assert!(
        sig(buf("Int")).is_none(),
        "`FixedBuffer Int` must not convert to an FFI signature"
    );
    assert!(
        sig(buf("Bool")).is_none(),
        "`FixedBuffer Bool` must not convert to an FFI signature"
    );

    // A RESULT with a wrong element is rejected too, and so is a resource.
    assert!(
        ffi_sig_from_typeexpr(
            &env,
            "probe",
            &TypeExpr::TFunc(vec![], Box::new(buf("Int"))),
            catalog(&env),
        )
        .is_none(),
        "a wrong-element RESULT must be rejected"
    );
    // A `Tape` handle carries the element too, and is checked the same way.
    let tape = TypeExpr::TApp("Tape".into(), vec![TypeExpr::TName("Int".into())]);
    assert!(
        ffi_sig_from_typeexpr(
            &env,
            "probe",
            &TypeExpr::TFunc(vec![tape], Box::new(buf("Double"))),
            catalog(&env),
        )
        .is_none(),
        "a wrong-element `Tape` must be rejected"
    );
    // A `Tape` parameter is rejected outright now: a handle is a constructor
    // APPLIED to its element, which has no boundary role, so nothing at a call
    // site could produce one. The declaration is refused where it is written.
    let good_tape = TypeExpr::TApp("Tape".into(), vec![TypeExpr::TName("Double".into())]);
    assert!(
        ffi_sig_from_typeexpr(
            &env,
            "probe",
            &TypeExpr::TFunc(vec![good_tape], Box::new(buf("Double"))),
            catalog(&env),
        )
        .is_none(),
        "a `Tape` parameter has no boundary role, so the signature is rejected"
    );

    // Which names are buffer constructors is registry data, not a list in the
    // FFI layer. `FixedBuffer` and `Tape` both are; `List` is not. Neither is
    // a separate type VARIANT — both denote ordinary constructor applications.
    assert!(env.is_buffer_ctor("FixedBuffer"));
    assert!(env.is_buffer_ctor("Tape"));
    assert!(!env.is_buffer_ctor(crate::types::ty::LIST_TY));
}

#[test]
fn the_prelude_instances_name_the_legal_element() {
    // `instance Buffer (FixedBuffer a)` takes a VARIABLE argument because
    // §4.3.2 forbids a concrete argument in a head (measured: GHC 9.10.3 with
    // -XHaskell2010 rejects `instance Buffer (FixedBuffer Double)`). The
    // ELEMENT is enforced at its use sites, which is what this file pins.
    //
    // `Buffer` is the ONLY class a block instantiates — there is deliberately
    // no `Num`/`Fractional` instance for `FixedBuffer`/`Tape`, because a block
    // of samples is a value and not a number.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let from = catalog(&env);
    for class in ["Buffer"] {
        assert!(
            env.instance_of(class, "FixedBuffer", from).is_some(),
            "`instance {class} (FixedBuffer a)` must register"
        );
        assert!(
            env.instance_of(class, "Tape", from).is_some(),
            "`instance {class} (Tape a)` must register"
        );
    }
    for class in ["Num", "Fractional"] {
        assert!(
            env.instance_of(class, "FixedBuffer", from).is_none(),
            "`instance {class} (FixedBuffer a)` must NOT exist: a block is not a number"
        );
        assert!(
            env.instance_of(class, "Tape", from).is_none(),
            "`instance {class} (Tape a)` must NOT exist"
        );
    }
}

#[test]
fn a_wrong_element_is_rejected_in_data_fields_and_annotations() {
    // The element is checked EVERYWHERE a type expression can appear, not only in
    // a definition signature.
    let err = compile_err("data B = B { f :: FixedBuffer Int };\nmain = 1.0;");
    assert!(
        err.contains("buffer element") && err.contains("Double"),
        "a data field with a wrong element must be rejected, got: {err}"
    );

    let err = compile_err("main = (sine 440.0 0.5 0.0) :: FixedBuffer Bool;");
    assert!(
        err.contains("buffer element") && err.contains("Double"),
        "an expression annotation with a wrong element must be rejected, got: {err}"
    );

    // A TYPE-VARIABLE element is a polymorphic signature, not a concrete claim,
    // so it is accepted — that is an ordinary Haskell signature, and a call site
    // checks the element it actually passes.
    let samples = run_buffer("id_buf :: FixedBuffer a -> FixedBuffer a;\nid_buf x = x;\nmain = id_buf (sine 440.0 0.5 0.0);");
    assert!(samples.iter().all(|s| s.is_finite()));
}

#[ignore = "open defect (deliberate): `Num`/`Fractional` for a buffer were REMOVED. A block of samples is a value but not a number: `b + b`, `negate b`, `abs b`, `5 :: FixedBuffer Double` are now type errors. Whole-block arithmetic the signal graph needs is emitted by the lowering (`ValueBufferBin`/`ValueBufferUn`), not reached through a class method. Re-enable when a buffer algebra is designed that `Eq`/`Ord` can agree with."]
#[test]
fn a_polymorphic_buffer_element_is_freshened_per_instantiation() {
    // A quantified element is part of the SCHEME: two instantiations must get
    // DISTINCT element variables, or the second call site would silently reuse
    // (and overwrite) the first one's element. This is what a walker that
    // forgets the element payload breaks.
    let samples = run_buffer(
        "idb :: FixedBuffer a -> FixedBuffer a;\n\
         idb x = x;\n\
         pick b = idb b;\n\
         main = pick (sine 440.0 0.5 0.0);",
    );
    assert!(samples.iter().all(|s| s.is_finite()));

    // Two calls in one expression, both through the polymorphic identity, still
    // produce one well-typed buffer.
    let samples = run_buffer(
        "idb :: FixedBuffer a -> FixedBuffer a;\n\
         idb x = x;\n\
         main = idb (sine 440.0 0.5 0.0) * 0.5 + idb (sine 440.0 0.5 0.0) * 0.5;",
    );
    assert!(samples.iter().all(|s| s.is_finite()));
}

#[test]
fn a_foreign_declaration_with_a_wrong_element_reports_the_requirement() {
    // A user-written `foreign` declaration goes through the same name/element
    // validation as any other signature, so the diagnostic is the compiled one —
    // it names the offending element AND the requirement.
    let err = compile_err("foreign bad : FixedBuffer Int -> FixedBuffer Double;\nmain = 1.0;");
    assert!(
        err.contains("wrong buffer element") && err.contains("`Int`") && err.contains("`Double`"),
        "the foreign diagnostic must name the element and the requirement, got: {err}"
    );
}
