//! Module-scoped names (OD-107). A name declared twice in ONE module is an
//! error; a name declared in two different modules is ambiguous at its USE.
//!
//! Every rule and every expected message was measured on GHC 9.10.3. GHC's
//! own wording is `Multiple declarations of 'P'` and `Ambiguous occurrence
//! 'Maybe'`; rill spells the same two facts in its own backticks, which is a
//! diagnostic style difference, not a behavioural one.

use rill_lang::types::ty::{NameSpace, TypeEnv};

/// The rejection message, or an empty string when the program compiled.
fn err(src: &str) -> String {
    // A LIBRARY module — see `env_of`: `main` here is a probe binding.
    let src = format!("module Test where\n{src}");
    match rill_lang::compile(&src, rill_lang::mode::Mode::Complete) {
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
    let toks = rill_lang::lexer::tokenize(&src).unwrap();
    let prog = rill_lang::parser::parse(&toks, src.as_bytes()).unwrap();
    rill_lang::types::infer::infer_module(&prog, rill_lang::mode::Mode::Complete)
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
    // are constructors, so they are VALUE-space names (Haskell 2010 §1.4) —
    // asking about them in the type space would answer 0 for a correct program.
    for (name, space) in [
        ("R", NameSpace::Type),
        ("S", NameSpace::Type),
        ("O", NameSpace::Type),
        ("N", NameSpace::Type),
        ("Al", NameSpace::Type),
        ("C", NameSpace::Type),
        ("A", NameSpace::Value),
        ("B", NameSpace::Value),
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
    assert!(
        err("data P = P { x :: Double };\nP = 1.0;\nmain = 1.0;").is_empty(),
        "Haskell 2010 §1.4 keeps types and values in separate spaces"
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
        env.binding_count("Ratio", NameSpace::Type),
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
    let decl = "newtype ST s a = ST (STState -> Tuple2 STState a);\n";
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
    use rill_lang::mode::Mode;

    let ir = rill_lang::compile_eval::<f32, 256>("", "1 + 2 :: Int", Mode::Strict)
        .expect("`1 + 2 :: Int` must compile");
    let typed = {
        let src = "module M where\nmain = 1.0;";
        let toks = rill_lang::lexer::tokenize(src).expect("tokenize");
        let p = rill_lang::parser::parse(&toks, src.as_bytes()).expect("parse");
        rill_lang::types::infer::infer_module(&p, Mode::Strict).expect("infer")
    };
    assert_eq!(
        ir.module, typed.module,
        "the IR's module must be the module that was compiled"
    );
}
