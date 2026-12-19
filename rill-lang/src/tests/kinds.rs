//! K1–K2: kinds are REAL, and checked wherever a type is required.
//!
//! Haskell 2010 §4.1: a type expression in a type position must have kind `*`.
//! A `* -> *` constructor used there (`f :: List -> Int`, `f :: Tuple2 Int ->
//! Int`) is an error, exactly as GHC 9.10.3 reports:
//!
//! ```text
//! Expecting one more argument to '[]'; Expected a type, but '[]' has kind '* -> *'
//! ```
//!
//! The kind of a name is a PROJECTION of the arity the registry already
//! records ([`TypeEnv::kind_of`]): there is no second table of type names.
//! Instance heads are kind-checked against their class's variable kind for
//! EVERY instance, prelude ones included — the prelude's `from_prelude` trust
//! flag covers BODIES only (field-name shadowing), never a head.
//!
//! Each rejection test asserts a value that CHANGES when the rule is wrong: the
//! message names the kind (`* -> *`) and the missing-argument count, so a
//! check that merely rejected the program for another reason would not pass.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::ast::TypeExpr;
use crate::mode::Mode;
use crate::types::ty::{Kind, ModuleId, TypeEnv};
use common::*;

/// The widest reading scope `with_builtins` builds.
fn top_scope(env: &TypeEnv) -> ModuleId {
    env.module_named("lazy-prelude")
        .or_else(|| env.module_named("Prelude"))
        .expect("the registry has a top prelude module")
}

/// Compile a program whose entry is `main`; report the error text or `Ok`.
fn try_compile(src: &str) -> Result<(), String> {
    match crate::compile_eval::<f32, 256>(src, "main", Mode::Realtime) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("{e}")),
    }
}

/// Assert the program is rejected AND the message is the KIND wording, naming
/// the kind and the missing argument count.
fn assert_kind_error(src: &str, kind: &str, missing: &str) {
    match try_compile(src) {
        Ok(()) => panic!("expected a kind error, but the program compiled:\n{src}"),
        Err(msg) => {
            assert!(
                msg.contains(&format!("has kind `{kind}`")),
                "expected the diagnostic to name kind `{kind}`, got: {msg}\n{src}"
            );
            assert!(
                msg.contains(missing),
                "expected the diagnostic to name `{missing}` missing, got: {msg}\n{src}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// K1: the four measured rows, plus field / payload / method / annotation.
// ---------------------------------------------------------------------------

#[test]
fn partially_applied_pair_in_a_signature_is_a_kind_error() {
    // GHC: `Expecting one more argument to '(,) Int'; Expected a type, but
    // '(,) Int' has kind '* -> *'`.
    assert_kind_error(
        "f :: Tuple2 Int -> Int; f x = 1; main = 1.0;",
        "* -> *",
        "1 more argument",
    );
}

#[test]
fn bare_list_in_a_signature_is_a_kind_error() {
    // GHC: `Expecting one more argument to '[]'; … has kind '* -> *'`.
    assert_kind_error(
        "f :: [] -> Int; f x = 1; main = 1.0;",
        "* -> *",
        "1 more argument",
    );
}

#[test]
fn bare_maybe_in_a_signature_is_a_kind_error() {
    assert_kind_error(
        "f :: Maybe -> Int; f x = 1; main = 1.0;",
        "* -> *",
        "1 more argument",
    );
}

#[test]
fn bare_fixedbuffer_in_a_signature_is_a_kind_error() {
    // rill-specific constructor, same rule: `FixedBuffer` is `* -> *`.
    assert_kind_error(
        "f :: FixedBuffer -> Int; f x = 1; main = 1.0;",
        "* -> *",
        "1 more argument",
    );
}

#[test]
fn a_bare_binary_constructor_reports_two_missing_arguments() {
    // The count comes from the KIND, not from a fixed message: `Tuple2` alone is
    // `* -> * -> *`, so GHC says "Expecting two more arguments".
    assert_kind_error(
        "f :: Tuple2 -> Int; f x = 1; main = 1.0;",
        "* -> * -> *",
        "2 more arguments",
    );
}

#[test]
fn a_data_field_type_is_kind_checked() {
    // A field type is a type position, not only a signature.
    assert_kind_error(
        "data H = H { h :: [] }; main = 1.0;",
        "* -> *",
        "1 more argument",
    );
}

#[test]
fn a_constructor_payload_type_is_kind_checked() {
    // A sum constructor's payload is a type position too.
    assert_kind_error("data S = Mk []; main = 1.0;", "* -> *", "1 more argument");
}

#[test]
fn a_class_method_argument_is_kind_checked() {
    // A class method's signature is a type position.
    assert_kind_error(
        "class C a where { c :: [] -> a; } main = 1.0;",
        "* -> *",
        "1 more argument",
    );
}

#[test]
fn an_expression_annotation_is_kind_checked() {
    // `(e :: T)` is a type position (Haskell 2010 §3.12).
    assert_kind_error("x = (1.0 :: []); main = 1.0;", "* -> *", "1 more argument");
}

#[test]
fn an_over_applied_constructor_has_no_kind() {
    // `Tuple2 Int Double Int`: `Tuple2` accepts exactly two arguments. GHC rejects
    // the head's over-application rather than the whole application's kind.
    match try_compile("f :: Tuple2 Int Double Int -> Int; f x = 1; main = 1.0;") {
        Ok(()) => panic!("an over-applied constructor must be rejected"),
        Err(msg) => assert!(
            msg.contains("too many arguments") && msg.contains("* -> * -> *"),
            "expected an over-application diagnostic, got: {msg}"
        ),
    }
}

#[test]
fn well_kinded_types_still_compile() {
    // No behaviour change for well-kinded programs: the saturated forms are
    // exactly what the registry's arities accept.
    for src in [
        "f :: Tuple2 Int Double -> Int; f x = 1; main = 1.0;",
        "f :: [] Double -> Int; f x = 1; main = 1.0;",
        "f :: Maybe Double -> Int; f x = 1; main = 1.0;",
        "f :: FixedBuffer Double -> Int; f x = 1; main = 1.0;",
        // A type VARIABLE is never a kind error: its binder supplies the kind.
        "f :: FixedBuffer a -> FixedBuffer a; f x = x; main = 1.0;",
        // A higher-kinded VARIABLE head (`m a`) inside a class method.
        "class F f where { fmap :: (a -> b) -> f a -> f b; } main = 1.0;",
    ] {
        assert!(
            try_compile(src).is_ok(),
            "well-kinded program must compile: {src}"
        );
    }
}

// ---------------------------------------------------------------------------
// The kind is a PROJECTION of arity data — one answer, no second table.
// ---------------------------------------------------------------------------

#[test]
fn kind_of_is_a_projection_of_the_registry_arity() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    // Scalar and newtype/alias leaves are `*`.
    assert_eq!(env.kind_of("Int"), Some(Kind::TYPE));
    assert_eq!(env.kind_of("Double"), Some(Kind::TYPE));
    // The unit type is NAMED `()` — Haskell 2010 §4.1.2 puts it in the
    // `gtycon` production, and the Report never spells it any other way.
    assert_eq!(env.kind_of("()"), Some(Kind::TYPE));
    // Builtin containers, derived from `ctor_kinds`.
    assert_eq!(
        env.kind_of(crate::types::ty::LIST_TY),
        Some(Kind::of_arity(1))
    );
    assert_eq!(env.kind_of("Maybe"), Some(Kind::of_arity(1)));
    assert_eq!(env.kind_of("FixedBuffer"), Some(Kind::of_arity(1)));
    assert_eq!(env.kind_of("Tuple2"), Some(Kind::of_arity(2)));
    assert_eq!(env.kind_of("Array"), Some(Kind::of_arity(2)));
    assert_eq!(env.kind_of("STArray"), Some(Kind::of_arity(3)));
    // A prelude `data` declaration with parameters, from `data_arities`.
    assert_eq!(env.kind_of("Kleisli"), Some(Kind::of_arity(3)));
    assert_eq!(env.kind_of("ST"), Some(Kind::of_arity(2)));
    // A type VARIABLE has no registry kind: its binder supplies it.
    assert_eq!(env.kind_of("a"), None);
    // An undeclared uppercase name has no kind either (it is not a type).
    assert_eq!(env.kind_of("Nope"), None);
}

#[test]
fn kind_and_arity_never_disagree() {
    // The projection cannot drift from the tables it reads: for every name the
    // registry records an arity for, `kind_of` reports exactly that arity.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let mut checked = 0;
    // EVERY name the registry carries an arity for is checked against ONE
    // source. `NameKind` now answers for every DECLARED type (measured: the
    // `data_arities` table it used to shadow was a pure copy of what the
    // prelude's text already says), so the two tables that could drift apart
    // are one.
    let mut declared: Vec<(String, usize)> = Vec::new();
    for (_, syms) in env.symbols.iter() {
        for ((n, _space), b) in &syms.declared {
            if let Some(a) = b.kind.arity() {
                declared.push((n.clone(), a));
            }
        }
    }
    declared.sort();
    declared.dedup();
    for (name, arity) in declared.iter().map(|(n, a)| (n, a)) {
        // A hidden unlifted constructor (`Array#`, `MutableArray#`) reports
        // the same arity with an unlifted result; every other declared type is
        // lifted.
        let want = if crate::types::compiler::is_unlifted_ctor(name).is_some() {
            Kind::of_unlifted_arity(*arity)
        } else {
            Kind::of_arity(*arity)
        };
        assert_eq!(
            env.kind_of(name),
            Some(want),
            "`{name}` records arity {arity} but kind_of disagrees"
        );
        checked += 1;
    }
    assert!(
        checked >= 10,
        "the registry must carry the builtin constructors"
    );
}

#[test]
fn kind_spelling_is_the_haskell_shape() {
    assert_eq!(Kind::TYPE.to_string(), "*");
    assert_eq!(Kind::of_arity(1).to_string(), "* -> *");
    assert_eq!(Kind::of_arity(2).to_string(), "* -> * -> *");
    assert_eq!(Kind::of_arity(2).applied_to(1), Some(Kind::of_arity(1)));
    assert_eq!(Kind::of_arity(1).applied_to(2), None);
}

// ---------------------------------------------------------------------------
// K2: instance heads, for EVERY instance (prelude included), in kind terms.
// ---------------------------------------------------------------------------

#[test]
fn a_binary_constructor_for_a_unary_class_is_a_kind_error() {
    // `BumpF f` binds a `* -> *` constructor; `Tuple2` is `* -> * -> *`.
    //
    // The class is `BumpF`, not `Functor`: a module that imports the Prelude
    // cannot also declare `Functor` — GHC 9.10.3 reports `Ambiguous occurrence`
    // — and this test is about the KIND rule, not about the collision.
    match try_compile(
        "class BumpF f where { bump :: (a -> b) -> f a -> f b; }\n\
         instance BumpF Tuple2 where { bump g p = p; }\n\
         main = 1.0;",
    ) {
        Ok(()) => panic!("`instance BumpF Tuple2` must be a kind error"),
        Err(msg) => assert!(
            msg.contains("`BumpF` expects a type constructor of kind `* -> *`")
                && msg.contains("`Tuple2` has kind `* -> * -> *`"),
            "expected a kind mismatch, got: {msg}"
        ),
    }
}

#[test]
fn a_type_for_a_constructor_class_is_a_kind_error() {
    // `Int` has kind `*`, so it cannot bind `BumpF`'s `* -> *` variable.
    match try_compile(
        "class BumpF f where { bump :: (a -> b) -> f a -> f b; }\n\
         instance BumpF Int where { bump g p = p; }\n\
         main = 1.0;",
    ) {
        Ok(()) => panic!("`instance BumpF Int` must be a kind error"),
        Err(msg) => assert!(
            msg.contains("`BumpF` expects a type constructor of kind `* -> *`")
                && msg.contains("`Int` has kind `*`"),
            "expected a kind mismatch, got: {msg}"
        ),
    }
}

#[test]
fn a_partially_applied_head_has_the_remaining_kind() {
    // `instance Functor (Tuple2 Int)` = GHC's `instance Functor ((,) Int)`: one
    // argument is bound, so the head is `* -> *` — exactly `Functor`'s kind —
    // and must pass the KIND check.
    //
    // Proved at the checker level: DISPATCH to a head whose bound argument is a
    // concrete type (`Tuple2 Int`) is a separate, still-open concern (the
    // instance registry keys it by its full spelling while method dispatch
    // resolves `Tuple2`), so a source-level assertion here would test the
    // dispatcher, not the kind rule this task owns.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let mut env = env;
    // The class is declared HERE, and its heads are checked in this module.
    let from = env.begin_named_module("KindsTest");
    // `KindsF`, not `Functor`: a module that imports the Prelude cannot also
    // declare `Functor` (GHC 9.10.3: `Ambiguous occurrence`). This test is
    // about the KIND rule, not about the collision.
    let src = "class KindsF f where { kfmap :: (a -> b) -> f a -> f b; }";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    env.register_decls_into(from, &prog.decls)
        .expect("the test class registers");
    // A CONCRETE argument is illegal in Haskell 2010 even when the KIND is right:
    // §4.3.2 requires the head's arguments to be DISTINCT TYPE VARIABLES, and
    // GHC 9.10.3 with -XHaskell2010 answers `All instance types must be of the
    // form (T a1 ... an) where a1 ... an are distinct type variables`
    // (`FlexibleInstances`). The kind of `Tuple2 Int` IS `* -> *`, but kind
    // agreement is only the third of the three judgements.
    let err = env
        .check_instance_head(
            "KindsF",
            &TypeExpr::TApp("Tuple2".into(), vec![TypeExpr::TName("Int".into())]),
            from,
            crate::error::Span::new(0, 0),
        )
        .expect_err(
            "`instance KindsF (Tuple2 Int)` is illegal: a head argument must be a variable",
        );
    assert!(
        err.to_string().contains("type variable"),
        "the rejection must name the rule, got: {err}"
    );

    // With a VARIABLE argument the same head is legal and keeps kind `* -> *`.
    env.check_instance_head(
        "KindsF",
        &TypeExpr::TApp("Tuple2".into(), vec![TypeExpr::TName("a".into())]),
        from,
        crate::error::Span::new(0, 0),
    )
    .expect("`Tuple2 a` is `* -> *` with a variable argument");

    // And the over-applied form is still rejected.
    assert!(
        env.check_instance_head(
            "KindsF",
            &TypeExpr::TApp(
                "Tuple2".into(),
                vec![TypeExpr::TName("Int".into()), TypeExpr::TName("Int".into())],
            ),
            from,
            crate::error::Span::new(0, 0),
        )
        .is_err(),
        "`Tuple2 Int Int` is `*`, not `* -> *`"
    );
}

#[test]
fn a_constraint_head_leaves_its_remaining_kind() {
    // `instance (Monad m) => Arrow (Kleisli m)`: `Kleisli` is arity 3, one
    // argument is bound, so the head is `* -> * -> *` — `Arrow`'s kind.
    let src = r"
        class Arrow a where { arr :: (b -> c) -> a b c; }
        instance (Monad m) => Arrow (Kleisli m) where { arr f = Kleisli (\ x -> return (f x)); }
        main = 1.0;
    ";
    assert!(
        try_compile(src).is_ok(),
        "a constraint instance head must kind-check at its remaining kind"
    );
}

#[test]
fn the_prelude_loads_with_every_head_kind_checked() {
    // The prelude's head check is ON: `TypeEnv::with_builtins` validates each
    // prelude instance head through `check_instance_head`. If any prelude head
    // were ill-kinded this test would fail while building the environment.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let from = top_scope(&env);

    // EVERY head the prelude declares must kind-check — that is the property
    // this test exists for, and it needs no hand-written list: `instances_of`
    // reports what was actually registered, so the check cannot drift from the
    // prelude. A hand-written list of `(class, ty_key)` pairs DID drift:
    // `61220a9` replaced `instance Ix (Tuple2 Int Int)` with the polymorphic
    // `instance (Ix a, Ix b) => Ix (Tuple2 a b)`, and the stale pair then asked
    // for a head the prelude no longer declares (and never should — `Ix` for a
    // pair is universally quantified over both components).
    let mut checked = 0usize;
    for class in env.instance_classes(from) {
        let declared = env.instances_of(&class, from);
        assert!(
            !declared.is_empty(),
            "`instance_classes` named `{class}` but no instance is visible"
        );
        for (ty, info) in declared {
            env.check_instance_head(&class, &info.head, from, crate::error::Span::new(0, 0))
                .unwrap_or_else(|e| {
                    panic!("prelude head `instance {class} {ty}` must kind-check: {e}")
                });
            checked += 1;
        }
    }
    assert!(
        checked > 0,
        "the prelude declares no instances at all — the scan is not looking at it"
    );

    // The classes the COMPILER's own modules are REQUIRED to instantiate,
    // named explicitly so a module that silently lost one cannot pass by
    // scanning nothing.
    //
    // `Ix` is NOT among them: it belongs to `Data.Ix` (Haskell 2010 chapter 14),
    // which the Prelude does not re-export — measured on GHC 9.10.3, where
    // `rangeSize` with no import is `Variable not in scope`. The scan above
    // covers every compiler module, so `Data.Ix`'s instances are still counted;
    // asserting them under `prelude` would demand they live somewhere they
    // must not.
    // `Arrow` is NOT in the Prelude either (Haskell 2010 §9 declares neither
    // `Arrow` nor `Kleisli`; they are `Control.Arrow`). rill keeps them in
    // `Control.Arrow`, which a program imports explicitly, so the Prelude does not
    // declare an `Arrow` instance and must not be asked for one.
    for class in ["Functor", "Monad", "Monoid", "Num"] {
        assert!(
            env.instance_classes(from).contains(&class.to_string()),
            "the prelude must declare at least one `{class}` instance"
        );
    }
    // `Buffer` is the rill EXTENSION's class, not part of Haskell 2010's
    // Prelude: it lives with its instances in `Rill.Classes` (re-exported by
    // `Rill`, exactly as an extension library re-exports its own class layer).
    let rill_classes = env
        .module_named("Rill.Classes")
        .expect("the Rill buffer class layer exists");
    assert!(
        env.instance_classes(rill_classes)
            .contains(&"Buffer".to_string()),
        "the Rill buffer layer must declare a `Buffer` instance"
    );
    assert!(
        !env.instance_classes(from).contains(&"Buffer".to_string()),
        "the Haskell 2010 Prelude must not declare the rill `Buffer` class"
    );
}

// ---------------------------------------------------------------------------
// K2: a VARIABLE-headed instance must kind-check (checker level).
//
// `instance Monoid [a]` (Haskell 2010) is not expressible through rill's
// surface yet — `[a]` type syntax is task 5.5c's job. The property is therefore
// proved against the type REPRESENTATION, not against source spelling: a head
// whose argument is a VARIABLE has the class variable's kind and must pass.
// ---------------------------------------------------------------------------

#[test]
fn a_variable_headed_instance_kind_checks() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    // The classes this test checks heads against are declared in the prelude
    // chain, so the reading scope is its top.
    let from = env
        .module_named("lazy-prelude")
        .or_else(|| env.module_named("Prelude"))
        .expect("the registry has a top prelude module");
    // `instance Monoid [a]`: the class variable `m` is a TYPE (Monoid's arity
    // is 0), and the head is `List a`, a type applied to a variable.
    let head = TypeExpr::TApp(
        crate::types::ty::LIST_TY.into(),
        vec![TypeExpr::TName("a".into())],
    );
    env.check_instance_head("Monoid", &head, from, crate::error::Span::new(0, 0))
        .expect("`instance Monoid [a]` must kind-check: the head is `*`");

    // A BARE constructor is NOT the saturated head: `instance Monoid []` is
    // `Expecting one more argument to '[]'` on GHC 9.10.3 with -XHaskell2010,
    // because `[]` has kind `* -> *` and Monoid's variable has kind `*`. The
    // test used to assert that this PASSES; measuring GHC showed it is an error,
    // so the assertion is inverted (§4.3.2, and AGENTS.md: a test that encodes a
    // divergent behaviour is corrected to the standard's value).
    let err = env
        .check_instance_head(
            "Monoid",
            &TypeExpr::TName(crate::types::ty::LIST_TY.into()),
            from,
            crate::error::Span::new(0, 0),
        )
        .expect_err("`instance Monoid []` is ill-kinded: `[]` is `* -> *`, Monoid wants `*`");
    assert!(
        err.to_string().contains("kind") || err.to_string().contains("expecting a type"),
        "the rejection must be a KIND judgement, got: {err}"
    );

    // A head whose argument is a variable is NOT an over-application: `Tuple2 a
    // b` is `*`, so a type-variable class accepts it (`instance C (Tuple2 a b)`).
    let pair_head = TypeExpr::TApp(
        "Tuple2".into(),
        vec![TypeExpr::TName("a".into()), TypeExpr::TName("b".into())],
    );
    env.check_instance_head("Monoid", &pair_head, from, crate::error::Span::new(0, 0))
        .expect("`instance Monoid (Tuple2 a b)` must kind-check");
}

#[test]
fn a_variable_head_bound_by_the_class_kind_passes() {
    // A toy class whose variable is a CONSTRUCTOR (`C f` with `f a` in a
    // method) has arity 1; a variable head binds at `* -> *`, so `instance C f`
    // is well kinded (`instance Functor f` in GHC terms is the same shape).
    let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    // The class is declared HERE, so its heads are checked from this module.
    let from = env.begin_named_module("KindsTest");
    let src = "class Probe f where { probe :: f Int -> Double; }";
    let toks = crate::lexer::tokenize(src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    env.register_decls_into(from, &prog.decls)
        .expect("the test class registers");
    // A HEAD HEADED BY A VARIABLE is illegal in Haskell 2010, whatever the
    // class variable's kind: §4.3.2 requires the head to have the form
    // `(T a1 … an)` with `T` a CONSTRUCTOR. Measured on GHC 9.10.3 with
    // -XHaskell2010: `instance C (f a)` is `Illegal instance declaration …
    // All instance types must be of the form (T a1 ... an)`. This test used to
    // assert the opposite.
    let err = env
        .check_instance_head(
            "Probe",
            &TypeExpr::TName("f".into()),
            from,
            crate::error::Span::new(0, 0),
        )
        .expect_err("a head's type constructor may not be a type variable");
    assert!(
        err.to_string().contains("type variable"),
        "the rejection must name the rule, got: {err}"
    );
}
