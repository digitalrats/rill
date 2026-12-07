//! Module-scoped names (OD-107). A name declared twice in ONE module is an
//! error; a name declared in two different modules is ambiguous at its USE.
//!
//! Every rule and every expected message was measured on GHC 9.10.3. GHC's
//! own wording is `Multiple declarations of 'P'` and `Ambiguous occurrence
//! 'Maybe'`; rill spells the same two facts in its own backticks, which is a
//! diagnostic style difference, not a behavioural one.

use crate::types::ty::{NameSpace, TypeEnv};

/// The rejection message, or an empty string when the program compiled.
fn err(src: &str) -> String {
    // A LIBRARY module — see `env_of`: `main` here is a probe binding.
    let src = format!("module Test where\n{src}");
    match crate::compile(&src, crate::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

/// The `TypeEnv` the compiler builds for `decls` — the object every consumer
/// reads, so an assertion here is about the compiler, not a test-local copy.
/// Same shape as `tests/type_names.rs::env_of`.
fn env_of(decls: &str) -> TypeEnv {
    // A LIBRARY module: `main = 1.0` below is a probe binding, not the entry.
    // A headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t`, and the entry contract would answer about the entry instead of the
    // name table these cases inspect.
    let src = format!("module Test where\n{decls}\nmain = 1.0;");
    let toks = crate::lexer::tokenize(&src).unwrap();
    let prog = crate::parser::parse(&toks, src.as_bytes()).unwrap();
    crate::types::infer::infer_module(&prog, crate::mode::Mode::Complete)
        .expect("the probe program must infer")
        .type_env
}

// ---------------------------------------------------------------------------
// Task 1: every declaration kind reaches ONE table.
// ---------------------------------------------------------------------------

#[test]
fn every_declaration_kind_reaches_the_one_table() {
    // The registry question, not a compile question: after registration each
    // declared name has exactly one binding, whatever kind it is.
    let env = env_of(
        "data R = R { x :: Double };\ndata S = A | B;\ndata O;\nnewtype N = N Double;\n\
         type Al = Double;\nclass C a where { m :: a; };",
    );
    // Each declaration kind has exactly one binding IN ITS OWN SPACE. `A`/`B`
    // are data constructors, which §1.4 gives a space of their own (`conid`) —
    // asking about them in the type space would answer 0 for a correct program.
    for (name, space) in [
        ("R", NameSpace::TyCon),
        ("S", NameSpace::TyCon),
        ("O", NameSpace::TyCon),
        ("N", NameSpace::TyCon),
        ("Al", NameSpace::TyCon),
        ("C", NameSpace::TyCon),
        ("A", NameSpace::Con),
        ("B", NameSpace::Con),
    ] {
        assert_eq!(
            env.binding_count(name, space),
            1,
            "`{name}` must have exactly one binding in {space:?}, got {}",
            env.binding_count(name, space)
        );
    }
}

// ---------------------------------------------------------------------------
// Task 2: a duplicate inside ONE module is an error.
// ---------------------------------------------------------------------------

fn assert_duplicate(src: &str, what: &str) {
    let e = err(src);
    assert!(
        e.contains("Multiple declarations"),
        "{what}: expected a duplicate-declaration error, got: {e:?}"
    );
}

#[test]
fn two_data_declarations_of_one_name_collide() {
    assert_duplicate(
        "data P = P { x :: Double };\ndata P = Q { y :: Double };\nmain = 1.0;",
        "data then data",
    );
}

#[test]
fn a_data_then_a_newtype_of_one_name_collide() {
    assert_duplicate(
        "data P = P Double;\nnewtype P = P Double;\nmain = 1.0;",
        "data then newtype",
    );
}

#[test]
fn two_type_synonyms_of_one_name_collide() {
    assert_duplicate(
        "type P = Double;\ntype P = Int;\nmain = 1.0;",
        "type then type",
    );
}

#[test]
fn a_synonym_and_a_data_declaration_collide_both_ways() {
    assert_duplicate(
        "type P = Double;\ndata P = P Double;\nmain = 1.0;",
        "type then data",
    );
    assert_duplicate(
        "data P = P Double;\ntype P = Double;\nmain = 1.0;",
        "data then type",
    );
}

#[test]
fn one_constructor_name_in_two_types_collides() {
    assert_duplicate(
        "data A = Mk Double;\ndata B = Mk Double;\nmain = 1.0;",
        "constructor in two types",
    );
}

#[test]
fn a_type_and_a_value_may_share_a_name() {
    // The TYPE and the VALUE are separate spaces (§1.4). The CONSTRUCTOR is not:
    // `data P = P { x :: Double }` puts `P` in the value space as a constructor,
    // so a second value name `P` collides with IT — not with the type.
    //
    // MEASURED on GHC 9.10.3 (`-XHaskell2010`): `data P = P Double; P = 1.0` is
    // `The data constructor 'P' should have 1 argument, but has been given none`
    // — GHC reads `P = 1.0` as a PATTERN binding of the constructor, and it is
    // rejected for arity. Either way the name is TAKEN, so the "value" half of
    // this rule cannot be exercised with a constructor's spelling.
    //
    // The rule as §1.4 states it — a TYPE name and a VALUE name may coincide —
    // needs a lower-case value name, because a term binding may not be spelled
    // with an upper-case initial (§4.1.2: `varid` starts lower-case, `conid`
    // upper-case).
    //
    // MEASURED on GHC 9.10.3: `data Q = Mk Double; Q = 1.0` is
    // `Illegal term-level use of the type constructor 'Q'` — so `Q = 1.0` is
    // NOT a legal value binding, and this assertion used to demand that rill
    // accept a program GHC rejects.
    assert!(
        !err("data Q = Mk Double;\nQ = 1.0;\nmain = 1.0;").is_empty(),
        "an upper-case term binding is the type constructor, not a value"
    );
    // The same rule with a legal spelling: `q` and the type `Q` are one name in
    // two spaces, which §1.4 allows.
    assert!(
        err("data Q = Mk Double;\nq = 1.0;\nmain = 1.0;").is_empty(),
        "Haskell 2010 §1.4 keeps types and values in separate spaces"
    );
    // And the constructor's own spelling is NOT free: it is the constructor.
    assert!(
        !err("data P = P { x :: Double };\nP = 1.0;\nmain = 1.0;").is_empty(),
        "`P` is already the CONSTRUCTOR of `P`, so it is not a free value name"
    );
}

#[test]
fn distinct_names_are_unaffected() {
    assert!(
        err("data A = A { x :: Double };\ndata B = B { y :: Double };\nmain = 1.0;").is_empty()
    );
}

// ---------------------------------------------------------------------------
// Task 3: the Prelude is a module, not a special case.
// ---------------------------------------------------------------------------

#[test]
fn a_declaration_colliding_with_the_prelude_is_legal_on_its_own() {
    // GHC accepts the DECLARATION and reports the USE (rule 2).
    let e = err("data Maybe a = Nope | Yep a;");
    assert!(
        e.is_empty(),
        "declaring a colliding name is legal; got: {e:?}"
    );
}

#[test]
fn a_prelude_name_surviving_a_user_declaration_is_still_visible() {
    // merge_prelude_decls used to DROP the Prelude decl when a user name
    // matched it. GHC keeps both; both must be registered.
    //
    // `Ratio` is a real PRELUDE declaration (`data Ratio a = Ratio { num, den }`),
    // unlike `Maybe`, which is a seeded builtin shape and not a module
    // declaration at all.
    let env = env_of("data Ratio a = R a;");
    assert_eq!(
        env.binding_count("Ratio", NameSpace::TyCon),
        2,
        "the Prelude's `Ratio` and the user's must BOTH be registered"
    );
}

// ---------------------------------------------------------------------------
// Task 4: a cross-module collision is ambiguous at its USE.
// ---------------------------------------------------------------------------

#[test]
fn a_user_type_colliding_with_a_prelude_type_is_ambiguous() {
    // GHC 9.10.3 accepts the declaration and reports the USE.
    let e = err("data Ratio a = R a;\nf :: Ratio Double -> Double;\nf x = 1.0;\nmain = 1.0;");
    assert!(
        e.contains("Ambiguous"),
        "expected `Ambiguous occurrence` at the type's use, got: {e:?}"
    );
}

#[test]
fn a_colliding_newtype_does_not_merge_with_the_old_data_shape() {
    // Measured before this work: a `newtype ST` left the Prelude's `data ST`
    // entry behind, so the name answered from a shape its declaration no longer
    // had — the program then failed INSIDE the Prelude's `Monad (ST s)` with an
    // error whose span pointed at prelude text.
    //
    // GHC accepts the DECLARATION (measured) and reports the use, so the USE is
    // what this pins: a signature that mentions `ST` must say ambiguous.
    // `ST`'s own body names `State#`, which no source text may spell (`#` is a
    // symbol character, §2.2), so a colliding declaration is written with its
    // OWN shape — the point is the NAME, not the field.
    let decl = "newtype ST s a = ST (Double -> Tuple2 Double a);\n";
    assert!(
        err(decl).is_empty(),
        "declaring a colliding newtype is legal on its own (GHC accepts it)"
    );
    let e = err(&format!(
        "{decl}f :: ST Double Double -> Double;\nf x = 1.0;\nmain = 1.0;"
    ));
    assert!(
        e.contains("Ambiguous"),
        "using a colliding newtype must be ambiguous, not resolved through the \
         stale `data` shape. Got: {e:?}"
    );
}

#[test]
fn an_unused_colliding_declaration_is_legal() {
    let e = err("data Ratio a = R a;");
    assert!(
        e.is_empty(),
        "declaring a colliding name is legal; got: {e:?}"
    );
}

// ---------------------------------------------------------------------------
// Task 0: a module's IR is an ARTIFACT with an IDENTITY
// ---------------------------------------------------------------------------

/// `Ir` says which module it IS.
///
/// Measured before this: `Decl` carries `module` (10/10 variants) and `span`
/// (10/10), while `DeclIr` carries neither and `FragmentIr` carries no
/// provenance at all. So a fragment could not say whose body it was, and
/// lowering re-lowered every imported body into the importer's IR — measured,
/// `show [1,2]` produced 6 fragments / 57 instructions from the prelude.
///
/// Without an identity on the artifact, `compile(m)` cannot depend on its
/// imports' IR alone, which is what parallel compilation needs.
#[test]
fn an_ir_names_the_module_it_is() {
    use crate::mode::Mode;

    let ir = crate::compile_eval::<f32, 256>("", "1 + 2 :: Int", Mode::Realtime)
        .expect("`1 + 2 :: Int` must compile");
    let typed = {
        let src = "module M where\nmain = 1.0;";
        let toks = crate::lexer::tokenize(src).expect("tokenize");
        let p = crate::parser::parse(&toks, src.as_bytes()).expect("parse");
        crate::types::infer::infer_module(&p, Mode::Realtime).expect("infer")
    };
    assert_eq!(
        ir.module, typed.module,
        "the IR's module must be the module that was compiled"
    );
}

// ---------------------------------------------------------------------------
// Task 0: ONE table per module — declaration + scheme STATE
// ---------------------------------------------------------------------------

/// A name's record answers the DECLARATION and the SCHEME together, and the
/// scheme says which STAGE it is in (§4.5.2).
///
/// Measured before this: `ModuleInfo::bodies` held declarations, `decl_schemes`
/// held schemes in a flat `HashMap<String, Scheme>` **with no module in the
/// key**, and lowering fetched one declaration's two halves with four separate
/// calls (`decl_of_cloned`, `fn_param_tys`, `decl_result_tys`,
/// `shared_cell_ty`) — four tables for one fact, which is how a program's
/// `concat_string` re-pointed the Prelude's `show`.
#[test]
fn a_name_answers_its_declaration_and_its_scheme_state() {
    let typed = {
        let src = "module Test where\nf x = x + 1.0;\nmain = 1.0;";
        let toks = crate::lexer::tokenize(src).unwrap();
        let p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
        crate::types::infer::infer_module(&p, crate::mode::Mode::Complete)
            .expect("the probe program must infer")
    };

    let rec = typed
        .type_env
        .value_of("f", typed.module)
        .expect("`f` is a declaration of this module");
    assert_eq!(
        typed.type_env.own_bodies(typed.module)[rec.decl_index()].name(),
        "f",
        "the record points at the declaration that introduced the name"
    );
    assert!(
        rec.is_final(),
        "after inference the scheme is Final, not Pending/Placeholder"
    );
    assert!(
        !rec.is_explicit(),
        "`f x = x + 1.0` wrote no signature, so its scheme was inferred"
    );
}

/// A class METHOD has no `Decl` of its own — measured, 0 of the Prelude's 56
/// method names appear as declarations in `bodies` — and it answers through the
/// class that introduced it, with the class's KIND-level declaration beside it.
#[test]
fn a_class_method_answers_through_its_class() {
    let typed = {
        let src = "module Test where\nclass C a where { m :: a -> Int };\nmain = 1.0;";
        let toks = crate::lexer::tokenize(src).unwrap();
        let p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
        crate::types::infer::infer_module(&p, crate::mode::Mode::Complete)
            .expect("the probe program must infer")
    };
    let m = typed
        .type_env
        .value_of("m", typed.module)
        .expect("`m` is a value name introduced by `class C`");
    assert_eq!(
        typed.type_env.own_bodies(typed.module)[m.decl_index()].name(),
        "C",
        "a method's declaration is the CLASS declaration"
    );
}

/// A TYPE-space name answers a KIND, not a value type (§4.1.1): `class C a` has
/// no value, its answer is `∗ → ∗`.
#[test]
fn a_type_name_answers_a_kind() {
    let typed = {
        let src = "module Test where\nclass C a where { m :: a -> Int };\nmain = 1.0;";
        let toks = crate::lexer::tokenize(src).unwrap();
        let p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
        crate::types::infer::infer_module(&p, crate::mode::Mode::Complete)
            .expect("the probe program must infer")
    };
    let c = typed
        .type_env
        .value_of("C", typed.module)
        .expect("`C` is a type-space declaration");
    assert!(
        c.is_kind(),
        "a class answers a KIND, not a value scheme: {c:?}"
    );
}

/// One declaration, several names: `class C a where { m :: …; n :: … }` is ONE
/// declaration and TWO value names, so both records point at the SAME
/// declaration and each carries its own scheme.
#[test]
fn one_declaration_serves_several_names() {
    let typed = {
        let src =
            "module Test where\nclass C a where { m :: a -> Int; n :: a -> Int };\nmain = 1.0;";
        let toks = crate::lexer::tokenize(src).unwrap();
        let p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
        crate::types::infer::infer_module(&p, crate::mode::Mode::Complete)
            .expect("the probe program must infer")
    };
    let m = typed.type_env.value_of("m", typed.module).expect("m");
    let n = typed.type_env.value_of("n", typed.module).expect("n");
    assert_eq!(
        m.decl_index(),
        n.decl_index(),
        "both methods belong to ONE declaration"
    );
}

/// A CLOSED module holds no TRANSIENT state: §4.5.2's `Pending`/`Placeholder`
/// are bookkeeping for a group still being inferred, and inference has finished
/// by the time a module's table is read.
///
/// This is the invariant that makes the state machine safe to store: without it
/// a reader could take an intermediate step for the answer — measured, the two
/// pass writes left a `Placeholder`'s variable in a `Final`, producing a scheme
/// quantified over a variable its own type did not contain (`vars=[7]`,
/// `fv(ty)=[]`).
#[test]
fn a_closed_module_holds_no_transient_state() {
    let typed = {
        let src =
            "module Test where\nf x = x + 1.0;\ng = f;\nh :: Int -> Int; h y = y;\nmain = 1.0;";
        let toks = crate::lexer::tokenize(src).unwrap();
        let p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
        crate::types::infer::infer_module(&p, crate::mode::Mode::Complete)
            .expect("the probe program must infer")
    };
    let m = typed
        .type_env
        .module_named("Test")
        .and_then(|id| typed.type_env.modules.get(&id))
        .expect("the probe module");
    for (key, rec) in &m.values {
        assert!(
            rec.is_static(),
            "`{}` in {:?} is still transient after inference: {:?}",
            key.0,
            key.1,
            rec.state()
        );
    }
}

// ---------------------------------------------------------------------------
// Task 0: CAF-ness is a property of the DECLARING module, not a flat name set
// ---------------------------------------------------------------------------

/// A name this module declares is a CAF iff THIS module's scheme for it has no
/// parameters — never because an import happens to declare a CAF of the same
/// name.
///
/// Measured before this: `TypedModule::cafs` was
/// `{n | scheme.lam_count == 0}` over the WHOLE visible environment (it always
/// held the Prelude's `otherwise` and `__prelude_end`), so one `String` key
/// could not tell this module's `otherwise` from the Prelude's. A module that
/// declared its own `otherwise` inherited the Prelude's closed-ness.
#[test]
fn a_local_name_is_not_closed_because_an_import_is() {
    let typed = {
        // A user `otherwise` beside the Prelude's is `Ambiguous occurrence`
        // in GHC 9.10.3 (measured); §5.6.2's `hiding` is the way to redefine it.
        let src = "module Test where\nimport Prelude hiding (otherwise);\notherwise = 5.0;\nspin x = otherwise + x;\nmain = 1.0;";
        let toks = crate::lexer::tokenize(src).unwrap();
        let p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
        crate::types::infer::infer_module(&p, crate::mode::Mode::Complete)
            .expect("the probe program must infer")
    };
    // THIS module's `otherwise` is a bare literal: closed.
    assert!(
        typed.type_env.is_caf("otherwise", typed.module),
        "this module's own `otherwise = 5.0` IS closed"
    );
    // A definition WITH a parameter is open, whatever its name.
    assert!(
        !typed.type_env.is_caf("spin", typed.module),
        "`spin x = …` has a parameter, so it is not closed"
    );
}

/// Redefining a Prelude CAF must not leak into an import's answer: the Prelude's
/// `otherwise` stays closed when asked FROM the Prelude, and a module's own
/// `otherwise` is answered from that module.
#[test]
fn caf_ness_is_answered_by_the_declaring_module() {
    let typed = {
        let src = "module Test where\notherwise = \\x -> x;\nmain = 1.0;";
        let toks = crate::lexer::tokenize(src).unwrap();
        let p = crate::parser::parse(&toks, src.as_bytes()).unwrap();
        crate::types::infer::infer_module(&p, crate::mode::Mode::Complete)
            .expect("the probe program must infer")
    };
    let prelude = typed
        .type_env
        .module_named("Prelude")
        .expect("the prelude is a module");
    // The module's `otherwise` takes a λ, so from THIS module it is open.
    assert!(
        !typed.type_env.is_caf("otherwise", typed.module),
        "this module's `otherwise = \\x -> x` takes a parameter"
    );
    assert!(
        typed.type_env.is_caf("otherwise", prelude),
        "asked FROM the Prelude, `otherwise` is the Prelude's own closed CAF"
    );
}
