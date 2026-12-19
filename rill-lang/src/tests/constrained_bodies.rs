//! The type-system groundwork for runtime dictionaries (design §3.0/§3.1):
//! a `ValueTy::Dict` (the type of a dictionary parameter) and
//! `Scheme.constraints` (the class context a scheme requires).
//!
//! Dictionaries are the RUNTIME representation of a constraint the type system
//! has already proved satisfiable, so these tests pin the static layer only:
//! a constrained scheme records `(class, type variable)`, a dictionary unifies
//! by class identity, and a dictionary has no data interpretation (it is not a
//! nominal type, not a registry key, and has its own stable rank).

#[path = "../tests/common/mod.rs"]
mod common;

use crate::error::Span;
use crate::lexer::tokenize;
use crate::mode::Mode;
use crate::parser::parse;
use crate::types::infer::infer_module;
use crate::types::ty::{kind_rank, value_type_key, TypeEnv, TypeVarId, ValueTy};
use crate::types::unify::unify_value;
use crate::types::Subst;

/// `Integer` is `Con("Integer", [])` (a declared sum), not a scalar leaf.
///
/// Minted through `env`: a `Symbol` is only meaningful to the table that issued
/// it, so a test reads one through the environment it asserts against.
fn integer_con(env: &TypeEnv) -> ValueTy {
    ValueTy::builtin_ty(env, "Integer", vec![])
}

/// Whether `t` mentions the type-variable id `id` anywhere (a free `Var`, a
/// `TyConVar`, a `TyConApp` head, or inside a compound type's arguments).
fn mentions_var(t: &ValueTy, id: TypeVarId) -> bool {
    match t {
        ValueTy::Var(v) | ValueTy::TyConVar(v) => *v == id,
        ValueTy::TyConApp(f, args) => *f == id || args.iter().any(|a| mentions_var(a, id)),
        ValueTy::Thunk(a, r) => mentions_var(a, id) || mentions_var(r, id),
        ValueTy::Con(_, _, args) => args.iter().any(|a| mentions_var(a, id)),
        // An unboxed primitive is a leaf and mentions no type variable, and
        // neither does BOTTOM: a never-returning expression may stand at any
        // type, which is exactly why it mentions none.
        ValueTy::Prim(_) | ValueTy::Dict(_) | ValueTy::Bottom => false,
        // A polytype's bound variables are not free; a free variable in the
        // body is mentioned.
        ValueTy::Forall(p) => !p.vars.iter().any(|(b, _)| *b == id) && mentions_var(&p.body, id),
        ValueTy::UnboxedTuple1(a) => mentions_var(a, id),
        ValueTy::UnboxedTuple2(a, b) => mentions_var(a, id) || mentions_var(b, id),
        ValueTy::UnboxedTuple3(a, b, c) => {
            mentions_var(a, id) || mentions_var(b, id) || mentions_var(c, id)
        } // `String` is `[Char]`, an ordinary `Con` application: the `Con` arm above
          // already folds its argument.
          // The element is part of the buffer type, so a variable inside it is
          // mentioned by the type.
    }
}

#[test]
fn a_constrained_scheme_carries_its_constraint() {
    // `mk :: Ix i => Tuple2 i i -> Int` is a class-constrained definition: its
    // scheme must carry the class context as `(class, type variable)`.
    // `Ix` and `rangeSize` live in `Data.Ix` (Haskell 2010 chapter 14) and
    // are NOT re-exported by the Prelude, so the module that names them
    // imports that module — measured on GHC 9.10.3.
    let src = "import Data.Ix\nmk p :: Ix i => Tuple2 i i -> Int = rangeSize p;\nunused = 0.0;";
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes()).unwrap();
    let typed =
        infer_module(&prog, Mode::Realtime).expect("a constrained signature must typecheck");

    let scheme = &typed.decl_schemes["mk"];
    assert_eq!(
        scheme.constraints.len(),
        1,
        "one `Ix i =>` constraint is recorded, got {:?}",
        scheme.constraints
    );
    let (class, var) = &scheme.constraints[0];
    assert_eq!(class, "Ix", "the constraint names its class");
    // The recorded id must be a variable of the SCHEME's own type (not a
    // dangling id from a throwaway conversion): the class variable `i` appears
    // in `Tuple2 i i` and is quantified by the scheme.
    assert!(
        scheme.vars.contains(var),
        "the constraint's variable {:?} must be quantified by the scheme (vars {:?})",
        var,
        scheme.vars
    );
    assert!(
        mentions_var(&scheme.ty.vty, *var),
        "the constraint's variable {:?} must occur in the scheme type {:?}",
        var,
        scheme.ty.vty
    );

    // An unconstrained scheme carries no constraints.
    assert!(
        typed.decl_schemes["unused"].constraints.is_empty(),
        "an unconstrained scheme has an empty context, got {:?}",
        typed.decl_schemes["unused"].constraints
    );

    // A multi-constraint context records one entry per class, in declaration
    // order, each paired with its OWN variable (two constraints must not
    // collapse onto one variable id).
    let multi =
        "module Test where\nimport Data.Ix\ntwo p q :: (Ix i, Ix j) => Tuple2 i i -> Tuple2 j j -> Int = rangeSize p;\nmain = 0.0;";
    let toks = tokenize(multi).unwrap();
    let prog = parse(&toks, multi.as_bytes()).unwrap();
    let typed =
        infer_module(&prog, Mode::Realtime).expect("a two-constraint signature must typecheck");
    let scheme = &typed.decl_schemes["two"];
    assert_eq!(
        scheme
            .constraints
            .iter()
            .map(|(c, _)| c.as_str())
            .collect::<Vec<_>>(),
        vec!["Ix", "Ix"],
        "both constraints are recorded, in declaration order: {:?}",
        scheme.constraints
    );
    let first = scheme.constraints[0].1;
    let second = scheme.constraints[1].1;
    assert_ne!(
        first, second,
        "each constraint keeps its own type variable ({first} vs {second})"
    );
    // `b : Tuple2 i i` pins the first; `j` appears only in the SECOND argument,
    // so it is a distinct variable the type still mentions.
    assert!(mentions_var(&scheme.ty.vty, first));
    assert!(mentions_var(&scheme.ty.vty, second));

    // The `forall`-wrapped spelling (`forall i. Ix i => …`, Haskell 2010)
    // carries the same constraint — the context sits under the binder.
    let foralled =
        "module Test where\nimport Data.Ix\nmk2 p :: forall i. Ix i => Tuple2 i i -> Int = rangeSize p;\nmain = 0.0;";
    let toks = tokenize(foralled).unwrap();
    let prog = parse(&toks, foralled.as_bytes()).unwrap();
    let typed =
        infer_module(&prog, Mode::Realtime).expect("a forall-wrapped context must typecheck");
    let scheme = &typed.decl_schemes["mk2"];
    assert_eq!(
        scheme
            .constraints
            .iter()
            .map(|(c, _)| c.as_str())
            .collect::<Vec<_>>(),
        vec!["Ix"],
        "the context under a forall binder is recorded: {:?}",
        scheme.constraints
    );
    assert!(
        mentions_var(&scheme.ty.vty, scheme.constraints[0].1),
        "the forall-wrapped constraint's variable occurs in the scheme type"
    );
}

#[test]
fn dict_unifies_only_with_the_same_class() {
    let sp = Span::new(0, 1);
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let num = ValueTy::Dict(env.intern("Num"));
    let eq = ValueTy::Dict(env.intern("Eq"));

    // Same class: the dictionaries are the same type.
    let mut s = Subst::default();
    unify_value(&env, &num, &num, &mut s, sp).expect("Dict(Num) ~ Dict(Num) must succeed");
    unify_value(&env, &num, &ValueTy::Dict(env.intern("Num")), &mut s, sp)
        .expect("Dict(Num) ~ Dict(Num) must succeed across separate allocations");

    // Different classes: a `Num` dictionary is not an `Eq` dictionary.
    let mut s = Subst::default();
    let err = unify_value(&env, &num, &eq, &mut s, sp).expect_err("Dict(Num) ~ Dict(Eq) must fail");
    let msg = err.to_string();
    assert!(
        msg.contains("Num") && msg.contains("Eq"),
        "the mismatch must name both classes, got: {msg}"
    );

    // A dictionary never unifies with a data type, even one whose name matches
    // the class name.
    for data in [
        ValueTy::int_ty(&env),
        ValueTy::builtin_ty(&env, "Num", vec![]),
        ValueTy::builtin_ty(&env, "Num", vec![ValueTy::int_ty(&env)]),
        ValueTy::builtin_ty(&env, "Num", vec![]),
    ] {
        let mut s = Subst::default();
        assert!(
            unify_value(&env, &num, &data, &mut s, sp).is_err(),
            "Dict(Num) must not unify with {data:?}"
        );
        let mut s = Subst::default();
        assert!(
            unify_value(&env, &data, &num, &mut s, sp).is_err(),
            "{data:?} must not unify with Dict(Num)"
        );
    }

    // A type variable binds to a dictionary (this is how a dictionary
    // parameter's type is solved later), and the binding is recorded.
    let mut s = Subst::default();
    unify_value(&env, &ValueTy::Var(3), &num, &mut s, sp).expect("a var must bind to a dictionary");
    assert_eq!(s.resolve_value(&ValueTy::Var(3)), num);
}

#[test]
fn dict_has_no_data_interpretation() {
    let env = TypeEnv::with_builtins_mode(crate::mode::Mode::default());
    let dict = ValueTy::Dict(env.intern("Num"));

    // A dictionary is not a nominal data type: no instance can be selected by
    // its "name", even though the class name is carried as the id.
    assert_eq!(
        env.type_name_of_vty(&dict),
        None,
        "a dictionary must not name a data type"
    );
    // ... while a real data type of that spelling does.
    assert_eq!(
        env.type_name_of_vty(&ValueTy::builtin_ty(&env, "Num", vec![])),
        Some("Num".to_string()),
        "control: a nominal data type still names itself"
    );

    // A dictionary is never a registry key, so it can never select an instance.
    assert_eq!(
        value_type_key(&env, &dict),
        None,
        "a dictionary must not spell an instance-registry key"
    );
    assert_eq!(
        value_type_key(&env, &ValueTy::int_ty(&env)),
        Some("Int".to_string()),
        "control: a concrete type still spells its key"
    );

    // `kind_rank` is total and stable: every value type has a rank, a
    // dictionary sorts after every data form, and no data type shares its rank.
    let dict_rank = kind_rank(&dict);
    for data in [
        ValueTy::int_ty(&env),
        ValueTy::double_ty(&env),
        integer_con(&env),
        ValueTy::bool_ty(&env),
        ValueTy::string_ty(&env),
        ValueTy::buffer_ty(&env, ValueTy::double_ty(&env)),
        ValueTy::unit_ty(&env),
        ValueTy::builtin_ty(&env, "Tuple2", vec![]),
        ValueTy::Con(env.intern("Wrap"), 0, vec![]),
        ValueTy::Con(
            env.intern(crate::types::ty::LIST_TY),
            crate::types::ty::ModuleId::default(),
            vec![],
        ),
        ValueTy::thunk(ValueTy::double_ty(&env), ValueTy::int_ty(&env)),
        ValueTy::Var(0),
        ValueTy::TyConVar(0),
        ValueTy::TyConApp(0, vec![]),
    ] {
        assert!(
            kind_rank(&data) < dict_rank,
            "a dictionary must sort after every data form; {data:?} ranked {}",
            kind_rank(&data)
        );
    }
    assert_eq!(
        kind_rank(&dict),
        dict_rank,
        "the dictionary's rank is stable across calls"
    );
    // The rank orders type FORMS, not the dictionary's class: two different
    // class witnesses share a rank (a rank comparison can order, never equate).
    assert_eq!(
        kind_rank(&ValueTy::Dict(
            TypeEnv::with_builtins_mode(crate::mode::Mode::default()).intern("Eq")
        )),
        dict_rank,
        "the rank is per type form, not per class"
    );
}

// ---------------------------------------------------------------------------
// Task 3: a constrained definition's body IS typed, once, under a GIVEN
// constraint (design §3.0).
//
// `mk p :: Ix i => Tuple2 i i -> Int = rangeSize p` is the judgement
// `Ix i => Tuple2 i i -> Int`: `i` is ASSUMED, not solved. The body is therefore
// type-checked at LOAD for every `i`, and each method call inside it resolves
// against the GIVEN (abstract) dictionary. A concrete type with no instance is
// still a COMPILE error — but at the call site that supplies it.
// ---------------------------------------------------------------------------

use common::*;

/// Infer `src`, expecting success.
fn typed(src: &str) -> crate::types::infer::TypedModule {
    // A LIBRARY module: `main = <scalar>` below is a probe binding, not the
    // `Main` entry (`main :: IO t`, Haskell 2010 §5.1).
    let src = if src.starts_with("module ") {
        src.to_string()
    } else {
        format!("module Test where\n{src}")
    };
    let toks = tokenize(&src).unwrap();
    let prog = parse(&toks, src.as_bytes()).unwrap();
    infer_module(&prog, Mode::Realtime).unwrap_or_else(|e| panic!("`{src}` must typecheck: {e}"))
}

/// Infer `src`, expecting a rejection; return the rendered message.
fn type_err(src: &str) -> String {
    let toks = tokenize(src).unwrap();
    let prog = parse(&toks, src.as_bytes()).unwrap();
    match infer_module(&prog, Mode::Realtime) {
        Ok(_) => panic!("`{src}` must be rejected at load"),
        Err(e) => e.to_string(),
    }
}

/// The evidence recorded for the selection whose class is `class`, if any.
///
/// Selections are keyed by `(span, class)`, because one operator span can carry
/// more than one selection (`0 == (x + 0)`); the class is what this helper picks
/// by.
fn selection_for(t: &crate::types::infer::TypedModule, class: &str) -> Option<ValueTy> {
    t.dict_selections
        .iter()
        .find(|s| s.class == class)
        .map(|s| s.evidence.clone())
}

#[test]
fn a_constrained_body_is_type_checked() {
    // An ill-typed body is rejected at LOAD, with no call site in the program.
    // Before Task 3 the body was skipped entirely (`infer_def_body` returned the
    // signature's result), so this program compiled.
    let msg = type_err(
        "module Test where\nimport Data.Ix\nmk p :: Ix i => Tuple2 i i -> Int = \"not an Int\";\nmain = 0.0;",
    );
    // `String` IS `[Char]` now, so the diagnostic names the list it denotes.
    assert!(
        (msg.contains("[Char]") || msg.contains("String")) && msg.contains("Int"),
        "an ill-typed constrained body must be rejected naming both types, got: {msg}"
    );

    // A body naming an unknown function is rejected too — the body is really
    // walked, not merely result-checked.
    let msg = type_err(
        "module Test where\nimport Data.Ix\nmk p :: Ix i => Tuple2 i i -> Int = missing_helper p;\nmain = 0.0;",
    );
    assert!(
        msg.contains("missing_helper"),
        "an unknown name in a constrained body must be rejected, got: {msg}"
    );

    // The NEGATIVE control: the same shape, well typed, is accepted — so the
    // rejections above come from the body's content, not from constrained
    // bodies being untypeable in general.
    typed("module Test where\nimport Data.Ix\nmk p :: Ix i => Tuple2 i i -> Int = rangeSize p;\nmain = 0.0;");
}

#[test]
fn a_superclass_method_resolves_in_a_body() {
    // `f :: Ord a => a -> a -> Bool` may call `==`, which `Eq` declares:
    // `Ord`'s constraint ENTAILS `Eq`'s, so the `Ord` dictionary is the witness
    // (System FC: the superclass dictionary is a field of the subclass one).
    // Typing this needs `a` to stay ABSTRACT — the old model had no concrete
    // receiver to dispatch `==` on.
    //
    // Both spellings: `x == y` and `(==) x y` are the SAME AST (Haskell 2010
    // §3.4 — `desugar_infix_op` produces the `Ref("==")` application), so the
    // infix form must resolve against the given `Ord` witness exactly like the
    // prefix one. That was OD-13: before dictionary stage 3a the infix spelling
    // never reached method dispatch and recorded nothing.
    let t = typed("module Test where\nf x y :: Ord a => a -> a -> Bool = (==) x y;\nmain = 0.0;");
    assert_eq!(
        selection_for(&t, "Eq"),
        Some(ValueTy::Dict(t.type_env.intern("Ord"))),
        "`(==)` inside `Ord a =>` records the GIVEN `Ord` witness (the dictionary \
         that arrives), not a concrete Eq instance; selections: {:?}",
        t.dict_selections
    );

    // The body must NOT have fallen back to a scalar `Double` instance: an
    // abstract witness is recorded, which no concrete dispatch can produce.
    assert!(
        !t.dict_selections
            .iter()
            .any(|s| t.type_env.is_double_ty(&s.evidence) || t.type_env.is_int_ty(&s.evidence)),
        "a superclass call in a body must not dispatch to a scalar default; \
         selections: {:?}",
        t.dict_selections
    );

    // The `Eq`/`Ord` superclass relation is exercised on a second method too,
    // and the recorded evidence names the class that actually arrives.
    let t = typed("module Test where\ng x y :: Ord a => a -> a -> Bool = (<) x y;\nmain = 0.0;");
    assert_eq!(
        selection_for(&t, "Ord"),
        Some(ValueTy::Dict(t.type_env.intern("Ord"))),
        "a DIRECT method of the given class records that class; selections: {:?}",
        t.dict_selections
    );

    // An INFIX comparison records the same given witness as the prefix one —
    // the property OD-13 denied.
    for (infix_src, prefix_src, class) in [
        (
            "module Test where\nf x y :: Ord a => a -> a -> Bool = x == y;\nmain = 0.0;",
            "module Test where\nf x y :: Ord a => a -> a -> Bool = (==) x y;\nmain = 0.0;",
            "Eq",
        ),
        (
            "module Test where\nf x y :: Ord a => a -> a -> Bool = x < y;\nmain = 0.0;",
            "module Test where\nf x y :: Ord a => a -> a -> Bool = (<) x y;\nmain = 0.0;",
            "Ord",
        ),
    ] {
        let infix = typed(infix_src);
        let prefix = typed(prefix_src);
        assert_eq!(
            selection_for(&infix, class),
            Some(ValueTy::Dict(t.type_env.intern("Ord"))),
            "`{infix_src}` must record the GIVEN `Ord` witness for `{class}`;              selections: {:?}",
            infix.dict_selections
        );
        assert_eq!(
            selection_for(&infix, class),
            selection_for(&prefix, class),
            "the infix and prefix spellings are one binding: {infix_src} vs {prefix_src}"
        );
    }

    // A constrained body that calls a method of a class the context neither
    // names nor entails is still rejected, so the given context is a genuine
    // restriction and not a blanket "anything goes". BOTH spellings are checked:
    // numeric defaulting must not rescue `Num` under an `Ord`-only context.
    //
    // The diagnostic is the shared one every signed body gets (§4.1.3's context
    // check), not a dispatch-internal message: `entails` decides that `Ord` does
    // not supply `Num`, and the same error is reported here as at top level
    // (`f :: Ord a => a -> a; f x = x + x`).
    for src in [
        "module Test where\nf x :: Ord a => a -> a = (+) x x;\nmain = 0.0;",
        "module Test where\nf x :: Ord a => a -> a = x + x;\nmain = 0.0;",
    ] {
        let msg = type_err(src);
        assert!(
            msg.contains("no witness for `Num`"),
            "`+` (Num) under only `Ord a` must be rejected as an unwitnessed \
             constraint, got: {msg} ({src})"
        );
    }
}

#[test]
fn no_instance_is_still_a_compile_error() {
    // The body is typed once, so the constraint is discharged at each CALL SITE.
    // A concrete index type with no instance cannot supply the dictionary and
    // must fail at compile time — never fall back to a runtime lookup.
    let src = "import Data.Ix\nmk p :: Ix i => Tuple2 i i -> Int = rangeSize p;\nprobe = mk ((true, false));";
    let msg = type_err(src);
    assert!(
        msg.contains("no instance of `Ix` for type `Bool`"),
        "expected a missing-instance error naming the class and type, got: {msg}"
    );

    // The same definition applied at a type that DOES have an instance
    // typechecks, so the error above is the missing instance and nothing else.
    typed("import Data.Ix\nmk p :: Ix i => Tuple2 i i -> Int = rangeSize p;\nmain = mk ((0, 9));");
}

#[test]
fn an_ix_body_still_compiles() {
    // The prelude's array surface is written as constrained definitions; every
    // one of them must still typecheck now that its body is actually inferred.
    // The array surface is `Data.Array`'s, reached by importing it (§14); the
    // `Ix` vocabulary it is written over comes with that module's own
    // re-export of `Data.Ix`.
    let body = "import Data.Array\nx = (listArray ((0, 2)) [1.0, 2.0, 3.0]) ! 1;";
    let toks = tokenize(body).unwrap();
    let prog = parse(&toks, body.as_bytes()).unwrap();
    infer_module(&prog, Mode::Realtime)
        .expect("the prelude's Ix bodies must typecheck under their given constraints");

    // ... and they still RUN. The value exercises `listArray` (whose body calls
    // the GIVEN `rangeSize`) and the accessor `(!)` (whose body calls the GIVEN
    // `inRange` and `index`, the latter being the `Ix` METHOD).
    let (decls, expr) = ("", "(listArray ((0, 2)) [1.0, 2.0, 3.0]) ! 1");
    let world = eval_importing_with(
        &["Data.Array"],
        decls,
        expr,
        crate::ffi::ForeignRegistry::<f32>::new(),
    )
    .expect("the array helpers must keep working end to end");
    let v = world
        .result()
        .expect("the run must produce a single result");
    assert_eq!(
        un_double(&world, world.arena().get(v).expect("live result")),
        Some(2.0),
        "`arr ! 1` must read the second element through the Ix bodies"
    );
}

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = crate::ProgramRunner::<f32, 256>::from_source(
        src,
        crate::WorldConfig {
            ffi: Some(crate::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

#[test]
fn an_inner_operator_sharing_the_selector_span_does_not_erase_the_selection() {
    // The outer `==`/`<` and the inner `+`/`-` sit at the SAME operator span.
    // The selection record was keyed by span alone, so the inner `Num` insert
    // overwrote the outer `Eq`/`Ord` one and lowering fell back to `Int` for
    // the literal selector — silently wrong Bools.
    assert_eq!(
        run("f :: Integer -> Bool;\nf x = 0 == (x + 0);\nmain = do { write (Just (show (f (0 :: Integer)))) stdout; return () };"),
        "True"
    );
    assert_eq!(
        run("f :: Integer -> Bool;\nf x = 0 < x + 1;\nmain = do { write (Just (show (f (-1 :: Integer)))) stdout; return () };"),
        "False"
    );
    assert_eq!(
        run("f :: Integer -> Bool;\nf x = 0 == x - x;\nmain = do { write (Just (show (f (5 :: Integer)))) stdout; return () };"),
        "True"
    );
    // The control that already worked: the outer operator's other operand is a
    // bare parameter, so no span collides.
    assert_eq!(
        run("f :: Integer -> Integer;\nf x = 1 + (x + 1);\nmain = do { write (Just (show (f (0 :: Integer)))) stdout; return () };"),
        "2"
    );
}

#[test]
fn both_selections_at_one_span_are_recorded() {
    let t = typed("module Test where\nf x :: Integer -> Bool = 0 == (x + 0);\nmain = 0.0;");
    // The outer comparison and the inner addition share an operator span; both
    // must be recorded, with the right class each.
    let classes: Vec<String> = t.dict_selections.iter().map(|s| s.class.clone()).collect();
    assert!(
        classes.iter().any(|c| c == "Eq"),
        "Eq selection lost: {classes:?}"
    );
    assert!(
        classes.iter().any(|c| c == "Num"),
        "Num selection lost: {classes:?}"
    );
}
