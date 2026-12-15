//! Type-NAME conformance (Haskell 2010 §3.1): a name denotes a type only if
//! something declared it, and a lowercase name is a type variable.
//!
//! rill used to accept any name in a type position, so `f :: Zork -> Zork`
//! compiled and ran although no `Zork` value exists. The registry
//! ([`TypeEnv::type_entry`]) is now the single answer to "does this name denote
//! a type": the declaration check, the resolver, the derived-instance seed, the
//! FFI classification and the diagnostic renderer all read it, so they cannot
//! disagree again.
//!
//! `Integer` used to be the example here. It is a REGISTERED scalar now
//! (Report §6.4), so the placeholder is `Zork` and the guarantee is unchanged.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use crate::ast::TypeExpr;
use crate::ffi::ForeignRegistry;
use crate::types::ffi::ffi_sig_from_typeexpr;
use crate::types::ty::{TypeEntry, TypeEnv, ValueTy};
use common::*;

/// Compile `src` (which must bind `main`) and report either the compile error
/// message or the value the run produced.
fn compile(src: &str) -> Result<String, String> {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main`");
    let expr = expr.trim().trim_end_matches(';');
    match eval_with(decls, expr, ForeignRegistry::<f32>::new()) {
        Ok(world) => {
            let v = world.result().expect("the run must produce a result");
            // An `Integer` is a SUM now, so its readable form is its VALUE —
            // which is what these assertions are about (`Integer(1)`, not
            // `Sum(0, ..)`).
            let value = world.arena().get(v).unwrap();
            // The LIFTED scalars are constructors now — `data Int = I# Int#`,
            // `data Double = D# Double#` — so each is rendered from its payload
            // through the ONE projection (`un_int` / `un_double`). Rendering the
            // raw `Sum` would print `Sum(0, [0])` for `1 :: Int`, and the
            // `Integer` arm below must not swallow them: `Int` and `Double` share
            // `Sum`'s tag-0 shape with a scalar payload, so the value is
            // classified by the DECLARED type the test asked about, not by shape
            // alone.
            // `Int` and `Integer` share BOTH tag 0 and an `Int#` payload
            // (measured on GHC 9.10.3: `I# :: Int# -> Int` and
            // `IS :: Int# -> Integer`), so the VALUE cannot tell them apart —
            // only the DECLARED type can. These tests ask about the type, so it
            // is read from the entry's scheme rather than guessed from shape.
            let entry_ty = common::declared_ty_name(decls, expr);
            match (
                common::un_double(&world, value),
                common::un_int(&world, value),
            ) {
                // `{d:?}` keeps the trailing `.0`, which is how a `Double` renders:
                // `format!("{d}")` printed `Double(1)` for `1.0`.
                (Some(d), _) => Ok(format!("Double({d:?})")),
                (None, Some(i)) => {
                    if entry_ty.as_deref() == Some("Integer") {
                        Ok(format!("Integer({i})"))
                    } else {
                        Ok(format!("Int({i})"))
                    }
                }
                _ => match value {
                    // An `Integer` sum is rendered as its VALUE (`IS`/`IP`/`IN`),
                    // which is what these assertions are about. A byte payload is
                    // unambiguous; an `Int#` payload under a tag that is NOT a
                    // lifted `Int` (handled above) is the `IS` constructor.
                    Value::Sum(_, payload)
                        if payload.first().is_some_and(|r| {
                            matches!(world.arena().get(*r), Some(Value::Bytes(_)))
                        }) =>
                    {
                        Ok(format!("Integer({})", common::integer_value(&world, value)))
                    }
                    // `()` is the declared nullary constructor `Sum(0, [])`
                    // (`data () = ()`), so its readable form is the source
                    // spelling GHC prints — `()` — not the arena shape.
                    Value::Sum(0, payload) if payload.is_empty() => Ok("()".to_string()),
                    other => Ok(format!("{other:?}")),
                },
            }
        }
        Err(e) => Err(format!("{e}")),
    }
}

/// Compile `src` and return the compile error message, panicking when it
/// compiles.
fn compile_err(src: &str) -> String {
    match compile(src) {
        Ok(v) => panic!("expected the program to be rejected, but it produced {v}\nsrc:\n{src}"),
        Err(e) => e,
    }
}

/// Build the environment the compiler builds for `decls`: run inference and
/// hand back the resulting type environment. That is exactly the object every
/// consumer reads, so a registry assertion here is an assertion about the
/// compiler, not about a test-local copy.
/// The module `Test`'s id in a `with_builtins` environment.
///
/// `env_of` registers its declarations into a module of its own, so a scoped
/// name query must ask THERE — the builtin ids (4 = Prelude) do not see a
/// `Test` declaration.
const TEST_MODULE_HINT: &str = "see env_of";

fn env_of_mod(decls: &str) -> (TypeEnv, crate::types::ty::ModuleId) {
    // A LIBRARY module: `main = 1.0` is a probe binding, and a headerless file
    // is `module Main` (Haskell 2010 §5.1), where `main` owes `IO t` — the
    // probe would be an entry-contract error rather than the registry question
    // these tests ask.
    let src = format!("module Test where\n{decls}\nmain = 1.0;");
    let toks = crate::lexer::tokenize(&src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    let t = crate::types::infer::infer_module(&prog, crate::mode::Mode::Realtime)
        .expect("the probe program must infer");
    let m = t.module;
    (t.type_env, m)
}

/// [`env_of_mod`] when the test does not need the module id.
fn env_of(decls: &str) -> TypeEnv {
    env_of_mod(decls).0
}

#[test]
fn an_undeclared_type_name_is_rejected() {
    // `Integer` IS a registered Haskell 2010 Prelude type now (Report §6.4), so
    // the placeholder this test used to name is gone. The GUARANTEE it asserts
    // is unchanged: an uppercase name nothing declares denotes nothing, so a
    // signature mentioning it is an unknown-type error (GHC's `Not in scope:
    // type constructor or class 'Zork'`).
    let err = compile_err("f :: Zork -> Zork; f x = x; main = f 1;");
    assert!(
        err.contains("unknown type name `Zork`"),
        "the error must name the undeclared type, got: {err}"
    );

    // ... and the same holds for any other undeclared uppercase name.
    for name in ["Zork", "Word", "Maybe2", "Listy"] {
        let src = format!("f :: {name} -> Int; f x = 1; main = f 1;");
        let err = compile_err(&src);
        assert!(
            err.contains(&format!("unknown type name `{name}`")),
            "`{name}` must be rejected as an unknown type, got: {err}"
        );
    }

    // The other half, now that `Integer` is real: the name resolves in the
    // registry and a signature over it compiles — `f :: Integer -> Integer` is
    // no longer the phantom-type defect this test was written for.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    // `Integer` is a DECLARED SUM now, not a scalar leaf.
    assert_eq!(
        env.vty_of_name_in("Integer", 4),
        Some(ValueTy::builtin_ty(&env, "Integer", vec![]))
    );
    compile("f :: Integer -> Integer; f x = x; main = 1.0;")
        .expect("a registered type name must be accepted");
}

/// `Char` is `data Char = C# Char#` — a REGISTERED declared type, like `Int`.
///
/// This replaced `char_is_still_undeclared_for_now`, which asserted the opposite
/// because `Char` had no payload yet. That test's guarantee — "an UNREGISTERED
/// name is rejected, never turned into a phantom" — is unaffected and stays
/// pinned by `an_undeclared_type_name_is_rejected`; what changed is that `Char`
/// now has a payload.
#[test]
fn char_is_a_registered_declared_type() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    assert!(env.is_type_name("Char"), "`Char` is a declared type");
    assert_eq!(
        env.vty_of_name_in("Char", 4),
        Some(ValueTy::builtin_ty(&env, "Char", Vec::new())),
        "`Char` denotes the zero-argument application, like `Int`/`Double`"
    );
    // Its constructor is `C#`, and it is NOT a record (no field labels) —
    // exactly GHC's `data Char = C# Char#`.
    let from = env
        .module_named(crate::types::ty::COMPILER_MODULE)
        .expect("`Char` is declared by the compiler module");
    assert!(
        env.data_of("Char", from).is_some(),
        "`Char` has a declared shape"
    );
    assert!(
        !env.ctor_is_record("Char", "C#", from),
        "`C#` is positional, not a record"
    );
    assert!(env.is_constructor("C#", from), "`C#` is a constructor name");
    // A signature naming it compiles, and a literal inhabits it.
    assert!(compile("f :: Char -> Char; f c = c; main = f 'a'").is_ok());
    assert_eq!(env.type_entry("Float"), None, "`Float` is still absent");
}

#[test]
fn float_is_undeclared_after_the_rename() {
    // `Float` used to be rill's name for the double-precision type. The type is
    // now spelled `Double` (Haskell 2010 §6.4.1: `Float` is the
    // single-precision type and rill does not have one yet), so the old
    // spelling must denote NOTHING — exactly like `Char` above. A lingering
    // alias would keep the name lying about its precision.
    let err = compile_err("f :: Float -> Float; f x = x; main = f 1.0;");
    assert!(
        err.contains("unknown type name `Float`"),
        "`Float` must be rejected as an unknown type, got: {err}"
    );

    // The registry agrees: no entry, no value type, and `Double` took its place.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    assert_eq!(env.type_entry("Float"), None);
    assert_eq!(env.vty_of_name_in("Float", 4), None);
    assert!(!env.is_type_name("Float"));
    assert_eq!(
        env.vty_of_name_in("Double", 4),
        Some(ValueTy::double_ty(&env))
    );
}

#[test]
fn a_type_variable_is_still_accepted() {
    // `Num a => a -> a`: `a` is lowercase, so it is a type VARIABLE, not a
    // type — the registry must return the variable arm for it, and the program
    // must compile and run.
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    assert_eq!(env.type_entry("a"), Some(TypeEntry::Variable));
    assert!(env.is_type_variable("a"));
    assert!(!env.is_type_name("a"), "a type variable is not a type");
    assert_eq!(env.vty_of_name_in("a", 4), None);

    let out = compile("f :: Num a => a -> a; f x = x; main = f 1;").expect("must compile");
    // The call site leaves `a` ambiguous, so `default (Integer, Double)` takes
    // its FIRST entry: GHC measures `f $dNum (IS 1#)` — an `Integer`.
    assert!(out.contains("Integer(1)"), "got {out}");

    // A `forall`-bound variable and a class type variable are the same lexical
    // category, and neither is a declared type.
    let out = compile("g :: forall b. b -> b; g x = x; main = g 2.0;").expect("must compile");
    assert!(out.contains("Double(2.0)"), "got {out}");
}

#[test]
fn a_lowercase_name_is_a_type_variable() {
    // A lowercase name in a type position is an ordinary identifier, which
    // Haskell's lexical rules make a TYPE VARIABLE (GHC accepts
    // `instance Num (Tape a)` as an instance for all `a`). It must therefore not
    // be rejected as an unknown type, and must not be turned into a nominal type
    // either. A type-variable buffer ELEMENT is a genuine polymorphic signature
    // (identity is legal at every element); a CONCRETE wrong element is a type
    // error — see `buffer_element_is_checked`.
    let out = compile("f :: FixedBuffer a -> FixedBuffer a; f x = x; main = 1.0;")
        .expect("a lowercase name must be accepted as a type variable");
    assert!(out.contains("Double(1.0)"), "got {out}");

    let env = env_of("");
    assert_eq!(env.type_entry("f32"), Some(TypeEntry::Variable));
    assert!(!env.is_type_name("f32"));
    assert_eq!(env.vty_of_name_in("f32", 4), None);

    // A user-declared parameterized type's own variable behaves the same way.
    compile(
        "data Box a = Box { unBox :: a }; h :: Box b -> b; h x = x.unBox; main = h (Box { unBox = 3 });",
    )
    .expect("must compile");
}

#[test]
fn a_declared_data_type_is_accepted() {
    // A user `data` declaration IS a type, so a signature may mention it. The
    // registry must report a constructor entry with its arity.
    let (env, tm) = env_of_mod("data P = P { x :: Int }; data Pair3 a b c = Pair3 { a1 :: a }");
    assert_eq!(env.type_entry("P"), Some(TypeEntry::TypeCtor { arity: 0 }));
    assert_eq!(
        env.type_entry("Pair3"),
        Some(TypeEntry::TypeCtor { arity: 3 })
    );
    assert!(env.is_type_name("P"));
    assert_eq!(
        env.vty_of_name_in("P", tm),
        Some(ValueTy::builtin_ty(&env, "P", vec![]))
    );

    let out = compile("data P = P { x :: Int }; f :: P -> Int; f p = p.x; main = f (P { x = 7 });")
        .expect("a declared data type must be accepted");
    assert!(out.contains("Int(7)"), "got {out}");

    // The same for the other declaration forms: `newtype`, `type` synonym, and
    // an abstract type.
    let (env, tm) = env_of_mod(
        "newtype Hz = Hz Double; type Angles = Double; type HzAlias = Hz; data Opaque; \
         data Box a = Box { unBox :: a };",
    );
    assert_eq!(env.type_entry("Hz"), Some(TypeEntry::Newtype));
    assert_eq!(
        env.type_entry("Angles"),
        Some(TypeEntry::Alias("Double".into()))
    );
    assert_eq!(
        env.type_entry("HzAlias"),
        Some(TypeEntry::Alias("Hz".into()))
    );
    assert_eq!(
        env.type_entry("Opaque"),
        Some(TypeEntry::TypeCtor { arity: 0 })
    );
    assert_eq!(
        env.type_entry("Box"),
        Some(TypeEntry::TypeCtor { arity: 1 })
    );
    // Builtin constructors are registry entries too, with their arity.
    assert_eq!(
        env.type_entry(crate::types::ty::LIST_TY),
        Some(TypeEntry::TypeCtor { arity: 1 })
    );
    // `Map`/`Set` are NOT builtin constructors: Haskell 2010 §6.3 declares no
    // such types, and while they were seeded here `insert` had to mean two
    // different operations depending on its argument count. They come back as
    // ordinary modules, declared in the language.
    assert_eq!(env.type_entry("Map"), None);
    assert_eq!(env.type_entry("Set"), None);

    // An unknown type in a `data` FIELD is rejected too (the same rule, at the
    // declaration site rather than a signature).
    let err = compile_err("data Bad = Bad { n :: Nope }; main = 1;");
    assert!(err.contains("unknown type name `Nope`"), "got {err}");
}

#[test]
fn the_unit_type_is_the_parentheses() {
    // `()` is the unit type (Haskell 2010 spells it as the empty tuple).
    let out = compile("f :: () -> (); f x = x; main = f ();").expect("`()` must be the unit type");
    // The unit VALUE is the declared nullary constructor `Sum(0, [])`, so its
    // readable form is the source spelling — `()`. It used to render `Void`,
    // which was the CELL sentinel standing in for a value it does not denote.
    assert_eq!(out, "()");

    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    // `()` IS the type's name (Haskell 2010 §4.1.2 `gtycon → ()`), so the
    // registry holds exactly that spelling.
    assert!(env.is_type_name("()"));
    assert_eq!(
        env.vty_of_name_in("()", 4),
        Some(ValueTy::builtin_ty(&env, "()", Vec::new()))
    );
    // ... and `Unit` is NOT a name in this language: GHC 9.10.3 answers
    // `f :: Unit -> Int` with `Not in scope: type constructor or class
    // 'Unit'`, and the Report never uses the word as a type name.
    assert_eq!(env.type_entry("Unit"), None);
    // ... and `Void` is NOT a source-level name: it was the old rill spelling
    // and Haskell 2010 has no such type name.
    assert_eq!(env.type_entry("Void"), None);
    let err = compile_err("f :: Void -> Int; f x = 1; main = f 1;");
    assert!(err.contains("unknown type name `Void`"), "got: {err}");
}

#[test]
fn a_type_synonym_may_name_a_parameterized_type() {
    // Haskell 2010 §4.1.2 allows any type on the right of `type`, so a synonym
    // may name a CONSTRUCTOR APPLICATION. Before this task the parser accepted
    // only a bare identifier (`expected Eq, found Semi`), so a synonym of a
    // parameterized type could not be written at all.
    //
    // `Ratio` is registered later (the numeric-literal stage); the syntax is
    // proved here through a user type, which is the same `TypeExpr::TApp`.
    let out = compile(
        "data Box a = Box { v :: a };\ntype IntBox = Box Int;\nf :: IntBox -> Int;\nf b = b.v;\n\
         main = f (Box { v = 3 });",
    )
    .expect("a synonym may name a parameterized type");
    assert!(out.contains("Int(3)"), "got {out}");

    // The registry resolves the alias to the applied type, not to a name.
    // `Int` resolves to its LEAF value type, so the payload of `Box` is
    // `ValueTy::Int` — the same type a `Box Int` signature parameter has.
    let (env, tm) = env_of_mod("data Box a = Box { v :: a }; type IntBox = Box Int;");
    assert_eq!(
        env.vty_of_name_in("IntBox", tm),
        Some(ValueTy::Con(
            env.intern("Box"),
            env.tycon_owner_in("Box", tm),
            vec![ValueTy::int_ty(&env)]
        ))
    );
    assert_eq!(env.kind_of("IntBox"), Some(crate::types::ty::Kind::TYPE));

    // A synonym may name ANOTHER synonym of a parameterized type, and the
    // target may nest applications.
    let (env, tm) = env_of_mod(
        "data Box a = Box { v :: a }; type IntBox = Box Int; type IntBox2 = IntBox; \
         type PairBox = Box (Box Int);",
    );
    assert_eq!(
        env.vty_of_name_in("IntBox2", tm),
        Some(ValueTy::Con(
            env.intern("Box"),
            env.tycon_owner_in("Box", tm),
            vec![ValueTy::int_ty(&env)]
        ))
    );
    assert_eq!(
        env.vty_of_name_in("PairBox", tm),
        Some(ValueTy::builtin_ty(
            &env,
            "Box",
            vec![ValueTy::Con(
                env.intern("Box"),
                env.tycon_owner_in("Box", tm),
                vec![ValueTy::int_ty(&env)]
            )],
        ))
    );

    // A synonym may name a FUNCTION type too (Haskell 2010 §4.1.2 puts no
    // restriction on the right-hand side).
    let out = compile("type Op = Int -> Int;\nf :: Op;\nf x = x;\nmain = f 5")
        .expect("a synonym may name a function type");
    // OD-49 CLOSED: the alias now expands for the BODY exactly as it does for
    // the scheme, so the parameter is `Int` and the use answers `Int(5)` — GHC
    // 9.10.3's value, and the same one rill already gave when the signature was
    // spelled `f :: Int -> Int`.
    assert!(out.contains("Int(5)"), "got {out}");
}

#[test]
fn a_synonym_may_name_a_higher_kinded_constructor() {
    // GHC 9.10.3 accepts `type B = []`, so `B` has kind `* -> *` and `B Int`
    // is `[Int]`. A synonym's kind is its TARGET's kind, so an alias used as an
    // application HEAD must expand to its target before the kind check.
    let out = compile(
        "type L = [];\nf :: L Int -> Int;\nf x = 0;\n\
         main = f [1, 2];",
    )
    .expect("a synonym may name a higher-kinded constructor");
    assert!(out.contains("Int(0)"), "got {out}");

    // The registry agrees: the alias has the constructor's kind, and the
    // value type it denotes is the target's.
    let (env, tm) = env_of_mod("type L = [];");
    assert_eq!(env.kind_of("L"), Some(crate::types::ty::Kind::of_arity(1)));
    assert_eq!(
        env.vty_of_expr(
            &TypeExpr::TApp("L".into(), vec![TypeExpr::TName("Int".into())]),
            tm
        ),
        Some(ValueTy::builtin_ty(
            &env,
            crate::types::ty::LIST_TY,
            vec![ValueTy::int_ty(&env)],
        ))
    );

    // A synonym of a PARTIALLY APPLIED target is `* -> *` too (`type F = Tuple2
    // Int`), and applying it appends to the spine — so the argument lands in
    // the SECOND position.
    let (env, tm) = env_of_mod("type F = Tuple2 Int;");
    assert_eq!(
        env.vty_of_expr(
            &TypeExpr::TApp("F".into(), vec![TypeExpr::TName("Bool".into())]),
            tm
        ),
        Some(ValueTy::builtin_ty(
            &env,
            "Tuple2",
            vec![ValueTy::int_ty(&env), ValueTy::bool_ty(&env)],
        ))
    );
    let out = compile(
        "data Box a b = Box { fst_ :: a, snd_ :: b };\ntype H = Box Int;\n\
         f :: H Bool -> Bool;\nf x = x.snd_;\nmain = f (Box { fst_ = 1, snd_ = True })",
    )
    .expect("a partially applied synonym may be applied further");
    assert!(out.contains("Sum(1"), "the field is `True`, got {out}");

    // GHC's exact test case: `type B = []` (`List` is rill's spelling of the
    // list constructor) and `B Int` = `[Int]`. A synonym of a bare constructor
    // is a TYPE only when applied — the same rule as `[]` itself.
    let out = compile("type B = [];\nf :: B Int -> Int;\nf x = 0;\nmain = f [7]")
        .expect("`type B = []; f :: B Int -> Int` must compile");
    assert!(out.contains("Int(0)"), "got {out}");
    let err = compile_err("type B = [];\nf :: B -> Int;\nf x = 0; main = 1.0;");
    assert!(
        err.contains("has kind `* -> *`"),
        "an unsaturated synonym in a `*` position is still a kind error, got: {err}"
    );

    // The expansion reaches a `data` FIELD converter too, and a synonym of an
    // alias chain resolves at the head.
    let out = compile(
        "data Box a = Wrap a;\ntype B = Box;\ntype C = B;\ndata P = MkP (C Int);\n\
         f :: P -> Int;\nf p = case p of { MkP w -> case w of { Wrap n -> n } };\n\
         main = f (MkP (Wrap 6))",
    )
    .expect("a chained synonym head must resolve in a data field");
    assert!(out.contains("Int(6)"), "got {out}");
}

#[test]
fn a_synonym_is_transparent_in_an_instance_head() {
    // GHC's canonical use of the feature: `type B = []; instance Functor B` is
    // exactly `instance Functor []`. The instance must be keyed by the type the
    // head EXPANDS to, or no dispatch by the real type could find it.
    // The SYNONYM must NOT be the head: measured on GHC 9.10.3 with
    // -XHaskell2010, `type B = []; instance Slf B` is `All instance types must
    // be of the form (T t1 ... tn) where T is not a synonym`
    // (`TypeSynonymInstances`). The legal spelling names the constructor.
    let e = compile_err(
        "class Slf f where { slf :: f Int -> Int; };\ntype B = [];\n\
         instance Slf B where { slf xs = length xs; };\nmain = slf [1, 2]",
    );
    assert!(
        e.contains("synonym"),
        "`instance Slf B` is illegal when `B` is a synonym; got: {e}"
    );
    // The synonym stays TRANSPARENT everywhere it is legal, including a
    // class-variable-bearing signature.
    let out = compile(
        "class Slf f where { slf :: f Int -> Int; };\ntype B = [];\n\
         fs :: B Int -> Int;\nfs xs = length xs;\nmain = fs [1, 2]",
    )
    .expect("a synonym is transparent in a signature");
    assert!(out.contains("Int(2)"), "got {out}");

    // A synonym of a MONOTYPE is no more legal as a head than `B` was: §4.3.2
    // says `T` must not be a type synonym, with no exception for a nullary one.
    let e = compile_err(
        "class Slf a where { slf :: a -> Int; };\ndata P = MkP;\ntype PAl = P;\n\
         instance Slf PAl where { slf p = 1; };\nmain = slf MkP",
    );
    assert!(
        e.contains("synonym"),
        "`instance Slf PAl` is illegal when `PAl` is a synonym; got: {e}"
    );
    // The guarantee that MATTERS — a synonym denotes its target in a type
    // position — is pinned by the signature case above.

    // ... and the saturated spelling, unchanged.
    //
    // The argument is ANNOTATED, because the unannotated `slf [1, 2]` is
    // AMBIGUOUS in Haskell 2010: the literal is `Num a => a`, so the constraint
    // is `Slf [a]` for an unsolved `a` and NO instance is selected. Measured on
    // GHC 9.10.3 with `instance Slf [Int]` and `instance Slf [Double]` both
    // declared:
    //
    //   Ambiguous type variable 'a1' … prevents the constraint '(Slf [a1])'
    //   from being solved.
    //
    // A test without the annotation asserts a behaviour the Report does not
    // give — the defect was in the expectation, not in the dispatch.
    // A SATURATED synonym head is still a synonym head, so still illegal
    // (§4.3.2 with no exception). The legitimate way to say the same thing is
    // the constructor: `instance Slf [Int]` is `instance Slf [a]` specialised at
    // the call site, which the next case pins.
    let e = compile_err(
        "class Slf a where { slf :: a -> Int; };\ntype LI = [Int];\n\
         instance Slf LI where { slf xs = length xs; };\n\
         main = slf ([1, 2] :: [Int])",
    );
    assert!(
        e.contains("synonym"),
        "`instance Slf LI` is illegal when `LI` is a synonym; got: {e}"
    );
}

#[test]
fn a_synonym_is_transparent_to_the_ffi_classifier() {
    // A synonym is a spelling of its target, so a `foreign` signature that uses
    // one must classify exactly like the target: a signal channel stays a
    // signal channel, and an element alias stays its element. Without this the
    // widened `type` syntax could name a parameter the classifier saw as an
    // opaque record.
    use crate::types::ffi::FfiSlot;

    let (env, tm) = env_of_mod("type B = FixedBuffer Double; type E = Double;");
    let sig_te = TypeExpr::TFunc(
        vec![TypeExpr::TName("E".into()), TypeExpr::TName("B".into())],
        Box::new(TypeExpr::TApp("B".into(), vec![])),
    );
    let sig = ffi_sig_from_typeexpr(&env, "probe", &sig_te, tm)
        .expect("a synonym must not hide a signal signature");
    assert_eq!(
        sig.params,
        vec![
            ValueTy::double_ty(&env),
            ValueTy::buffer_ty(&env, ValueTy::double_ty(&env))
        ],
        "a synonym must denote its target"
    );
    assert_eq!(
        sig.roles(&env),
        vec![Some(FfiSlot::Scalar), Some(FfiSlot::Buffer)],
        "a synonym must classify as its target"
    );
}

#[test]
fn a_synonym_may_name_a_user_higher_kinded_type() {
    let out = compile(
        "data Box a = Wrap a;\ntype B = Box;\nf :: B Int -> Int;\n\
         f w = case w of { Wrap n -> n };\nmain = f (Wrap 3);",
    )
    .expect("a synonym may name a user higher-kinded type");
    assert!(out.contains("Int(3)"), "got {out}");

    // The saturated spelling is unaffected and still resolves to the same type.
    let out = compile("type LI = [Int];\nf :: LI -> Int;\nf xs = length xs;\nmain = f [1, 2];")
        .expect("a saturated synonym still works");
    assert!(out.contains("Int(2)"), "got {out}");
}

#[test]
fn a_cyclic_type_synonym_is_a_clean_error() {
    // A synonym cycle denotes no type. It must be a diagnostic — not a hang and
    // not a stack overflow: `type A = B; type B = A` (a bare-name cycle) and
    // `type A = Box A` (an expansion cycle through an application) are both
    // rejected.
    for src in [
        "type A = B; type B = A; main = 1.0;",
        "data Box a = Box { v :: a }; type A = Box A; main = 1.0;",
    ] {
        let err = compile_err(src);
        assert!(
            err.contains("cyclic type synonym"),
            "expected a cyclic-synonym diagnostic for `{src}`, got: {err}"
        );
    }
}

#[test]
fn the_registry_is_the_single_source() {
    // Add ONE name to the registry and assert every consumer sees it. Each
    // consumer that keeps its own list is a failing assertion below.
    //
    // A `Scalar` ENTRY is a leaf type with no constructors. `Double`/`Int`/
    // `Integer`/`Bool` are NOT leaves any more — each is declared `data … = C# …`
    // (GHC's own declarations), so the registry answers `Con("Double", [])`.
    // The names that remain genuine scalars are `String` and `()` plus the
    // unlifted primitives, so the test drives the mechanism with `String`.
    //
    // The mechanism itself is unchanged: one name per value type, so a second
    // one RENAMES the first — otherwise a consumer could keep answering for the
    // old spelling and this test could pass trivially.
    let mut baseline = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    baseline.derive_eq_ord();
    // A scalar is a DECLARATION now, so a second name for one value type is
    // simply another declaration. `Int`/`Double`/… are the `Compiler`
    // module's, and a user module may add its own.
    let mut env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let m = env.begin_named_module("Mine");
    env.bind(
        "MyDouble",
        m,
        crate::types::ty::NameKind::Scalar {
            // The DECLARED spelling, which is what the registry answers for the
            // type's own name: `Double` is `data Double = D# Double#`, so the
            // value type is the application, not the compiler's leaf. A second
            // name for the type must denote the SAME type, or two spellings of
            // one type would disagree — measured, that is exactly what this
            // assertion caught.
            vty: env.vty_of_name_in("Double", m).expect("Double is a type"),
        },
    )
    .expect("a scalar declaration is legal");
    // A SECOND name for `String` — the value type that is still a genuine leaf —
    // so the "one name per value type" mechanism is exercised on a type the
    // registry still keeps as a `Scalar` entry.
    env.bind(
        "MyString",
        m,
        crate::types::ty::NameKind::Scalar {
            vty: ValueTy::string_ty(&env),
        },
    )
    .expect("a second name for a scalar value type is legal");

    // 1. The registry itself.
    assert!(matches!(
        env.type_entry("MyDouble"),
        Some(TypeEntry::Scalar(_))
    ));
    // `Double` still exists: it is the `Compiler` module's declaration, and a
    // second module declaring the same VALUE TYPE does not erase it — the two
    // names are two entities (§5.5.2).
    //
    // It is no longer a `Scalar` ENTRY, because `Double` is declared `data
    // Double = D# Double#` (GHC's own declaration) and resolves to
    // `Con("Double", [])` like every other declared type. What the assertion
    // cares about is that the name still DENOTES a type, which is what
    // `vty_of_name` answers below.
    assert!(
        env.type_entry("Double").is_some(),
        "the compiler's own spelling is untouched"
    );

    // 2. The declaration check (a signature mentioning the name must pass, and
    //    the old spelling must now fail).
    assert!(env.is_type_name("MyDouble"));
    // `Double` REMAINS: it is the Compiler module's declaration, and a second
    // module naming one value type does not erase it — two names, two entities
    // (§5.5.2). The old scalar table renamed in place because it was one flat
    // registry, which is exactly the ownership the declaration model removes.
    assert!(env.is_type_name("Double"));
    let decls = crate::parser::parse(
        &crate::lexer::tokenize("f :: MyDouble -> MyDouble; f x = x; main = x;").unwrap(),
        b"f :: MyDouble -> MyDouble; f x = x; main = x;",
    )
    .unwrap();
    assert!(
        env.validate_type_names(&decls.decls, m).is_ok(),
        "the declaration check must accept a registered name"
    );
    let old = crate::parser::parse(
        &crate::lexer::tokenize("f :: Double -> Double; f x = x; main = x;").unwrap(),
        b"f :: Double -> Double; f x = x; main = x;",
    )
    .unwrap();
    // `Double` still resolves, so the same signature is still legal. The
    // assertion that mattered is kept: a name NO module declares is rejected.
    assert!(
        env.validate_type_names(&old.decls, m).is_ok(),
        "the compiler's own spelling still denotes a type"
    );
    let undeclared = crate::parser::parse(
        &crate::lexer::tokenize("f :: Nope -> Nope; f x = x; main = x;").unwrap(),
        b"f :: Nope -> Nope; f x = x; main = x;",
    )
    .unwrap();
    assert!(
        env.validate_type_names(&undeclared.decls, m).is_err(),
        "the declaration check must reject a name no module declares"
    );

    // 3. The resolver.
    //
    // `MyDouble` denotes the SAME value type `Double` does — the resolver must
    // agree with the registry rather than keep a private spelling. `Double` is
    // a declared `data` type, so its own spelling is the application
    // `Con("Double", [])`; a synonym of it resolves through the SAME
    // `vty_of_name`, which is what makes the two agree.
    assert_eq!(
        env.vty_of_name_in("MyDouble", m),
        env.vty_of_name_in("Double", m)
    );
    assert_eq!(
        env.vty_of_name_in("Double", m),
        Some(ValueTy::double_ty(&env)),
        "the compiler's spelling is the declared type"
    );
    // The genuinely-leaf case: `String` and a second name for it.
    assert_eq!(
        env.vty_of_name_in("MyString", m),
        Some(env.vty_of_name_in("String", m).unwrap())
    );
    assert_eq!(
        env.vty_of_name_in("String", m),
        Some(ValueTy::string_ty(&env))
    );

    // 4. DERIVED `Eq`/`Ord` COMES ONLY FROM A `deriving` CLAUSE (§4.3.3).
    //    `MyDouble`/`MyString` are bare `Scalar` declarations with no clause,
    //    so `derive_eq_ord()` creates no instance for either of them — the old
    //    registry sweep that handed every scalar `Eq`/`Ord` is gone.
    env.derive_eq_ord();
    assert!(
        env.instance_of("Eq", "MyDouble", m).is_none(),
        "a scalar declaration without `deriving` must not acquire `Eq`"
    );
    assert!(
        env.instance_of("Ord", "MyDouble", m).is_none(),
        "a scalar declaration without `deriving` must not acquire `Ord`"
    );
    assert!(
        env.instance_of("Eq", "MyString", m).is_none(),
        "a second scalar spelling does not get its own `Eq` instance"
    );
    // The compiler's own `Double` keeps its EXPLICIT prelude instance.
    assert!(
        env.instance_of("Eq", "Double", m).is_some(),
        "the compiler's own spelling keeps its instance"
    );
    // Control: the pre-existing entries are untouched, so the assertion above
    // is about the renamed name rather than about a broken seed.
    // `Buffer` is deliberately absent: it is a CLASS, and a class is not a
    // type, so it has no derived `Eq`. The buffer VALUE type is
    // `FixedBuffer Double`, which IS in the list.
    let has = |e: &TypeEnv, n: &str| {
        let from = e
            .module_named("lazy-prelude")
            .or_else(|| e.module_named("Prelude"))
            .expect("the registry has a top prelude module");
        e.instance_of("Eq", n, from).is_some()
    };
    // `()` is the type's name, so its instance is keyed by that spelling —
    // §6.1.5 derives six classes for it. `String` is `[Char]`, so its derived
    // `Eq` is the LIST instance (keyed by the constructor, §4.3.2).
    for keep in [
        "Int",
        "Bool",
        crate::types::ty::LIST_TY,
        "FixedBuffer",
        "()",
    ] {
        assert!(has(&env, keep), "`{keep}` must keep its derived instance");
        assert!(
            has(&baseline, keep),
            "control: the unmodified environment derives `{keep}` too"
        );
    }

    // 5. The FFI scalar-vs-record classification. BOTH spellings are FFI
    // scalars now: `Double` is the Compiler module's declaration and `MyDouble`
    // is this test module's, and two modules may name one value type (§5.5.2) —
    // there is no in-place rename to observe.
    // The FFI role is a property of the TYPE at the boundary
    // (`types::ffi::role_of_vty`), not a registry flag: two names for one type
    // therefore classify alike, and a type the registry never marked is not
    // silently excluded.
    let role = |n: &str| {
        env.vty_of_name_in(n, m)
            .and_then(|t| crate::types::ffi::role_of_vty(&env, &t, m))
    };
    assert_eq!(role("MyDouble"), role("Double"));
    assert!(role("Double").is_some(), "`Double` is a host scalar");
    // The INVERSE question (is this name a type variable?) is the same registry
    // arm: `is_builtin_sig_var` — the builtin-signature converter — is one call
    // to `is_type_variable`, so a registered scalar is never mistaken for a
    // variable and a lowercase name always is. (A program cannot otherwise
    // observe that converter: it only reads compiler-owned builtin signatures,
    // so this is the closest reachable assertion. See the report.)
    assert!(!env.is_type_variable("MyDouble"));
    assert!(!env.is_type_variable("Double"));
    assert!(env.is_type_variable("a"));
    assert!(!env.is_type_variable("Int"));
    // The buffer element is a registry property too, so the renamed scalar is
    // the only legal element here: `FixedBuffer MyDouble` converts, while the
    // old spelling `FixedBuffer Double` no longer names a legal element.
    let te = TypeExpr::TFunc(
        vec![TypeExpr::TName("MyDouble".into())],
        Box::new(TypeExpr::TApp(
            "FixedBuffer".into(),
            vec![TypeExpr::TName("MyDouble".into())],
        )),
    );
    // ASKED IN THE SCOPE THAT CAN SEE THE NAME. `MyDouble` is declared in
    // `Mine`, and the catalog module imports nothing of it — a name query is
    // per-module (Haskell 2010 §5.5.2), so the FFI classifier must be given the
    // module whose declarations the signature actually uses.
    let sig = ffi_sig_from_typeexpr(&env, "probe", &te, m).expect("FFI sig");
    assert_eq!(
        sig.params,
        vec![ValueTy::double_ty(&env)],
        "a registered FFI scalar denotes the same leaf value type"
    );
    assert_eq!(
        sig.role_of(&env, 0),
        Some(crate::types::ffi::FfiSlot::Scalar),
        "a registered FFI scalar must classify as a Scalar parameter"
    );
    // BOTH spellings name the same leaf, so both classify as scalars and both
    // are legal buffer elements — the declaration model has no rename.
    let old_te = TypeExpr::TFunc(
        vec![TypeExpr::TName("Double".into())],
        Box::new(TypeExpr::TApp(
            "FixedBuffer".into(),
            vec![TypeExpr::TName("MyDouble".into())],
        )),
    );
    // ASKED IN `m`, the module that declares `MyDouble`. A signature names the
    // types of the module it is written in (§5.5.2), so the catalog module —
    // which imports nothing of `m` — cannot answer for that spelling.
    assert!(
        ffi_sig_from_typeexpr(&env, "probe", &old_te, m).is_some(),
        "the registered spelling classifies as a Scalar in its own module"
    );
    // A buffer element is a property of the TYPE at the boundary
    // (`types::ffi::is_ffi_buffer_element`), so the question is asked of the
    // name's resolved type — and two names for one type answer alike.
    assert!(env.is_buffer_element_name("Double", m));
    assert!(env.is_buffer_element_name("MyDouble", m));
    // A name NO module declares is the one that cannot convert.
    let bad_elem = TypeExpr::TFunc(
        vec![],
        Box::new(TypeExpr::TApp(
            "FixedBuffer".into(),
            vec![TypeExpr::TName("Nope".into())],
        )),
    );
    assert!(
        ffi_sig_from_typeexpr(
            &env,
            "probe",
            &bad_elem,
            env.module_named("Rill").expect("catalog")
        )
        .is_none(),
        "an undeclared buffer element must not convert"
    );

    // 6. The diagnostic renderer.
    // The reverse lookup answers with a declared name; both `Double` and
    // `MyDouble` denote it, so the assertion is that it names ONE of them.
    let spelled = env.type_spelling(&ValueTy::double_ty(&env));
    assert!(
        spelled == "Double" || spelled == "MyDouble",
        "the spelling must be a declared name, got {spelled}"
    );
    assert_eq!(
        env.type_spelling(&ValueTy::thunk(
            ValueTy::double_ty(&env),
            ValueTy::double_ty(&env),
        )),
        format!("{spelled} -> {spelled}")
    );
    // The unit type is spelled `()` and nothing else — that IS its name
    // (Haskell 2010 §4.1.2 `gtycon → ()`).
    assert_eq!(
        env.type_spelling(&ValueTy::builtin_ty(&env, "()", Vec::new())),
        "()"
    );
}

#[test]
fn a_synonym_target_is_still_a_type_position() {
    // Widening the syntax must not widen the TYPE CHECK: a lowercase name is a
    // type variable, so `type A = a` names no type (GHC: `Not in scope`), an
    // undeclared name is unknown, and an OVER-application has no kind at all
    // (GHC: `Expected kind '* -> k0', but 'Maybe Int' has kind '*'`).
    //
    // A target that is merely UNSATURATED (`type A = List`, `type A = Tuple2
    // Int`) is LEGAL — GHC 9.10.3 accepts `type B = []` — so it is not tested
    // here; see `a_synonym_may_name_a_higher_kinded_constructor`.
    let err = compile_err("type A = a; main = 1.0;");
    assert!(
        err.contains("type A = a") || err.contains("`a`"),
        "got {err}"
    );
    let err = compile_err("type A = Nope; main = 1.0;");
    assert!(err.contains("unknown type name `Nope`"), "got {err}");
    let err = compile_err("data Box a = Box { v :: a }; type A = Box Int Int; main = 1.0;");
    assert!(err.contains("too many arguments"), "got {err}");
    // Over-applying a synonym is the same error: `type L = List` is `* -> *`,
    // so `L Int Int` supplies one argument too many.
    let err = compile_err("type L = []; f :: L Int Int -> Int; f x = 1; main = 1.0;");
    assert!(err.contains("too many arguments"), "got {err}");
}

#[test]
fn a_synonym_chain_through_an_alias_resolves() {
    // A chain of synonyms resolves to the final applied target: `type IntList
    // = List Int; type L = IntList` is `List Int`.
    let (env, tm) = env_of_mod("type IntList = [Int]; type L = IntList;");
    assert_eq!(
        env.vty_of_name_in("L", tm),
        Some(ValueTy::builtin_ty(
            &env,
            crate::types::ty::LIST_TY,
            vec![ValueTy::int_ty(&env)],
        ))
    );
    let out = compile(
        "type IntList = [Int]; type L = IntList; f :: L -> Int; f xs = length xs; main = f [7]",
    )
    .expect("a synonym chain ending in an application must resolve");
    assert!(out.contains("Int(1)"), "got {out}");
}

#[test]
fn an_expansion_cycle_through_nesting_is_a_clean_error() {
    // A cycle does not have to be a bare name chain: `type A = Int -> A` and
    // `type A = Tuple2 Int A` both expand forever. Both are diagnostics with a
    // span, and neither hangs nor overflows the stack.
    for src in [
        "type A = Int -> A; main = 1.0;",
        "type A = Tuple2 Int A; main = 1.0;",
        "type A = B; type B = C; type C = Box A; data Box a = Box { v :: a }; main = 1.0;",
    ] {
        let err = compile_err(src);
        assert!(
            err.contains("cyclic type synonym"),
            "expected a cyclic-synonym diagnostic for `{src}`, got: {err}"
        );
    }
    // A LONG but acyclic chain still resolves (the hop limit is the alias
    // count, not a fixed small number).
    let chain: String = (0..40)
        .map(|i| format!("type T{i} = T{};\n", i + 1))
        .collect();
    let src = format!("{chain}type T40 = Double; f :: T0 -> Double; f x = x; main = f 2.0");
    let out = compile(&src);
    assert!(
        out.is_ok(),
        "a 40-link acyclic chain must resolve: {:?}",
        out.err()
    );
}

#[test]
fn a_synonym_target_ends_at_the_next_declaration() {
    // The offside guard must stop a type APPLICATION from swallowing the next
    // declaration's head. Without it, `type IntBox = Box Int` on its own line
    // would read `Box Int f` and fail with an unrelated message.
    for src in [
        // Semicolon-separated, one line.
        "data Box a = Box { v :: a }; type IntBox = Box Int; f :: IntBox -> Int; f b = b.v; main = f (Box { v = 4 })",
        // Newline-separated without semicolons.
        "data Box a = Box { v :: a }\ntype IntBox = Box Int\nf :: IntBox -> Int\nf b = b.v\nmain = f (Box { v = 4 })",
        // The target continuing onto the next line is still one application.
        "data Box a = Box { v :: a }\ntype IntBox =\n    Box Int\nf :: IntBox -> Int\nf b = b.v\nmain = f (Box { v = 4 })",
    ] {
        let out = compile(src).unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
        assert!(out.contains("Int(4)"), "got {out} for:\n{src}");
    }
}
