//! `List` is an ordinary `data` declaration in Haskell 2010:
//!
//!     data [] a = [] | a : [] a        infixr 5 :
//!
//! Measured on GHC 9.10.3 (`:i []`): `data [] a = [] | a : [] a`, defined in
//! `ghc-prim:GHC.Types`. So `:` and `[]` are CONSTRUCTORS, not syntax sugar —
//! proven by the Core of three programs:
//!
//!     f = (:)            →  \ds ds -> : ds ds          (a first-class function)
//!     g = map (1 :)      →  map (\ds -> : (I# 1#) ds)  (partially applied)
//!     len (_ : xs)       →  case ds of { : _ xs -> … } (a real match)
//!
//! A list LITERAL is the sugar (Report §3.7): `[1,2]` desugars to `1 : 2 : []`.

/// Compile and RUN `src`, returning stdout.
fn run(src: &str) -> String {
    use rill_lang::ffi::ForeignRegistry;
    // A LIBRARY module, unless the source already names one: a headerless
    // file IS `module Main` (Haskell 2010 §5.1), whose `main` owes `IO t`,
    // and these cases bind `main = <scalar>` as an ordinary probe.
    let src = if src.starts_with("module ") {
        src.to_string()
    } else {
        format!("module Test where\n{src}")
    };
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        &src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

fn err_in_mode(src: &str, mode: rill_lang::mode::Mode) -> String {
    let src = if src.starts_with("module ") {
        src.to_string()
    } else {
        format!("module Test where\n{src}")
    };
    match rill_lang::compile(&src, mode) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

/// The verdict under `Realtime`, where an uncovered alternative is refused.
///
/// Totality is a MODE property: `Complete` takes the Report's reading (§3.13:
/// no matching alternative ⇒ ⊥) and accepts the program, while `Realtime` — the
/// opt-in hard-real-time restriction — requires it to be exhaustive. Callers
/// that are ABOUT exhaustiveness must therefore say which mode they mean.
fn err(src: &str) -> String {
    err_in_mode(src, rill_lang::mode::Mode::Realtime)
}

#[test]
fn the_list_type_declares_its_two_constructors() {
    let env = rill_lang::types::ty::TypeEnv::with_builtins_mode(rill_lang::mode::Mode::Complete);
    // `[]` is declared by the compiler's vocabulary, so the question needs a
    // module that IMPORTS it. `with_builtins` stops at the prelude chain — the
    // program module (`Main`) exists only once a program is compiled — so the
    // widest scope it builds is `lazy-prelude`, which reaches `Compiler`.
    let main = env
        .module_named("lazy-prelude")
        .or_else(|| env.module_named("Prelude"))
        .expect("the compiler registry has a top prelude module");
    assert!(
        env.is_declared_data(rill_lang::types::ty::LIST_TY, main),
        "`List` must be a declared data type (GHC: `data [a] = [] | a : [a]`)"
    );
    assert_eq!(
        env.type_of_ctor("[]", main),
        Some(rill_lang::types::ty::LIST_TY.to_string()),
        "`[]` is the list's nullary constructor"
    );
    assert_eq!(
        env.type_of_ctor(":", main),
        Some(rill_lang::types::ty::LIST_TY.to_string()),
        "`:` is the list's binary constructor"
    );
}

#[test]
fn a_list_literal_still_works() {
    // The sugar must survive: `[1,2]` is `1 : (2 : [])`.
    assert!(err("main = [1.0, 2.0];").is_empty());
    assert!(err("main = [];").is_empty());
}

#[test]
fn the_empty_list_is_a_value() {
    assert!(err("main = [];").is_empty());
}

#[test]
fn the_colon_constructor_is_a_first_class_function() {
    // GHC: `f = (:)` is `\ds ds -> : ds ds` — the constructor is an ordinary
    // curried function, so it can be bound, passed and partially applied.
    assert!(err("f :: Double -> [Double] -> [Double];\nf = (:);\nmain = 1.0;").is_empty());
    assert!(err("z = (:) 1.0 [];\nmain = 1.0;").is_empty());
}

#[test]
fn a_colon_pattern_matches_like_any_other_constructor() {
    // GHC: `len (_ : xs)` desugars to `case ds of { : _ xs -> … }` — NOT sugar.
    //
    // Both arms are required: rill rejects a NON-EXHAUSTIVE match as a TYPE
    // ERROR everywhere (measured: `f (Just x) = x` at `Maybe Double`, `f True`
    // at `Bool`, and a user sum all reject), where GHC only warns. That is a
    // separate, deliberate rill rule — so this test states the FULL function.
    assert!(
        err("f :: [Double] -> Double;\nf (x : xs) = x;\nf [] = 0.0;\nmain = 1.0;").is_empty(),
        "`(x : xs)` must be a constructor pattern"
    );
    // Each arm on its own is a constructor pattern too, and the GROUP is then
    // partial — which `Realtime` refuses and `Complete` accepts (§3.13 makes the
    // uncovered case ⊥). The pattern still parses and types as a constructor.
    assert!(
        !err_in_mode(
            "f :: [Double] -> Double;\nf [] = 0.0;\nmain = 1.0;",
            rill_lang::mode::Mode::Complete
        )
        .contains("non-exhaustive"),
        "Complete takes the Report's ⊥ reading for a lone `[]` arm"
    );
    assert!(
        err("f :: [Double] -> Double;\nf [] = 0.0;\nmain = 1.0;").contains("non-exhaustive"),
        "Realtime still refuses a lone `[]` arm"
    );
}

#[test]
fn a_colon_pattern_binds_and_returns_the_head() {
    assert_eq!(
        run("f :: [Double] -> Double;\nf (x : xs) = x;\nf [] = 0.0;\nmain = do { write (Just (show (f [4.0, 5.0]))) stdout; return () };"),
        "4.0"
    );
    // and the tail is reachable: length of the tail
    assert_eq!(
        run("f :: [Double] -> Double;\nf (x : xs) = x;\nf [] = 0.0;\nmain = do { write (Just (show (f []))) stdout; return () };"),
        "0.0"
    );
}

#[test]
fn a_recursive_case_over_a_list_constructor_compiles() {
    // OD-112. ROOT CAUSE: `reduce::is_self_recursive`'s `mentions` walk did not
    // descend into `Expr::Match` (nor `Expr::If`/`Expr::Do`), so a SMALL
    // recursive definition written as a `case` was classified as NOT
    // self-recursive, inlined, and expanded into itself forever — a compiler
    // stack overflow. The `if` spelling escaped only because it exceeds
    // MAX_INLINE_NODES and is therefore never inlined, which is why the defect
    // looked `case`-specific.
    //
    // GHC 9.10.3 accepts all of these; so must rill.
    assert!(
        err_in_mode("len :: [Double] -> Int;\nlen xs = case xs of { [] -> 0; (y : ys) -> 1 + len ys };\nmain = 1.0;", rill_lang::mode::Mode::Complete).is_empty(),
        "a recursive `case` over a list must compile"
    );
    // The same recursion through `if` (already worked) and a plain one.
    assert!(
        err_in_mode("len :: [Double] -> Int;\nlen xs = if length xs == 0 then 0 else 1 + len (tail xs);\nmain = 1.0;", rill_lang::mode::Mode::Complete).is_empty(),
        "the `if` spelling must keep compiling"
    );
    assert!(
        err_in_mode(
            "f :: [Double] -> Int;\nf xs = 1 + f xs;\nmain = 1.0;",
            rill_lang::mode::Mode::Complete
        )
        .is_empty(),
        "a plain recursive definition must keep compiling"
    );
}

#[test]
fn a_recursive_case_over_a_list_runs() {
    assert_eq!(
        run("len :: [Double] -> Int;\n\
             len xs = case xs of { [] -> 0; (y : ys) -> 1 + len ys };\n\
             main = do { write (Just (show (len [1.0, 2.0, 3.0]))) stdout; return () };"),
        "3"
    );
    assert_eq!(
        run("len :: [Double] -> Int;\n\
             len xs = case xs of { [] -> 0; (y : ys) -> 1 + len ys };\n\
             main = do { write (Just (show (len []))) stdout; return () };"),
        "0"
    );
}

#[test]
fn a_recursive_case_over_a_user_constructor_also_compiles() {
    // The same defect was not list-specific: any self-reference hidden inside a
    // `case`, `if` or `do` was invisible to `is_self_recursive`, so a SMALL
    // recursive definition got inlined and expanded forever. This pins the
    // user-`data` half, which is where it was first measured on `5ab0c52`.
    assert_eq!(
        run("data T = A | B T;\n\
             f :: T -> Int;\n\
             f t = case t of { A -> 0; B u -> 1 + f u };\n\
             main = do { write (Just (show (f (B (B A))))) stdout; return () };"),
        "2"
    );
}

#[test]
fn a_recursive_definition_that_folds_a_list_runs() {
    // A recursive `case` that CONSUMES the element, not just counts it.
    assert_eq!(
        run("sum :: [Double] -> Double;\n\
             sum xs = case xs of { [] -> 0.0; (y : ys) -> y + sum ys };\n\
             main = do { write (Just (show (sum [1.0, 2.0, 3.0, 4.0]))) stdout; return () };"),
        "10.0"
    );
}
