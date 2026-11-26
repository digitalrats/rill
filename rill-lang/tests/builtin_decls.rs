//! A language PRIMITIVE is a DECLARATION in the `Compiler` module.
//!
//! Measured background: `Compiler` is a module assembled in Rust, and §5.5.2
//! gives its declarations STRUCTURAL protection — with a program redeclaring
//! `integerToBytes`, `resolve` FROM the prelude still answers `Compiler`
//! (measured). So a primitive does not need a private AST node to be
//! un-interceptable; being a declaration in a module the user cannot reach is
//! enough.
//!
//! `Decl::Builtin` is that declaration: a name, its SIGNATURE (which replaces
//! every hand-written type table: `infer_collection_call`, `infer_kernel`) and
//! the Rust operation that implements it.

pub mod common;
use common::*;

/// A builtin answers its DECLARED signature, with no type table anywhere.
///
/// Before this, `length`'s type lived in `infer_collection_call` (460 lines of
/// `match name`) and `__show_int`'s in `infer_kernel` — two hand-written tables
/// beside `ValueBuiltinOp::arity()`, and all three had to agree. A declared
/// signature is the one place the type is written.
#[test]
fn a_builtin_answers_its_declared_signature() {
    use rill_lang::mode::Mode;
    use rill_lang::types::ty::NameSpace;

    let src = "module M where\nmain = 1.0;";
    let toks = rill_lang::lexer::tokenize(src).unwrap();
    let p = rill_lang::parser::parse(&toks, src.as_bytes()).unwrap();
    let typed = rill_lang::types::infer::infer_module(&p, Mode::Complete)
        .expect("the probe program must infer");
    let compiler = typed
        .type_env
        .module_named("Compiler")
        .expect("the Compiler module");

    // A builtin is a VALUE declaration the Compiler module OWNS.
    // `__show_int` is one of the primitives `Compiler` declares in Rust.
    let (owner, decl) = typed
        .type_env
        .value_decl("__show_int", compiler)
        .expect("`__show_int` is a declaration of `Compiler`");
    assert_eq!(
        typed.type_env.modules[&owner].name, "Compiler",
        "a builtin must be owned by `Compiler`, not by the prelude"
    );
    assert!(
        matches!(decl, rill_lang::ast::Decl::Builtin { .. }),
        "`__show_int` must be a `Decl::Builtin`, got {decl:?}"
    );
    // Its TYPE is its declared signature — no hand-written table.
    assert!(
        decl.sig().is_some(),
        "a declaration's type is always present: written (as here) or inferred"
    );

    // And the name is a VALUE name for resolution purposes.
    assert_eq!(
        typed.type_env.binding_count("__show_int", NameSpace::Value),
        1,
        "`__show_int` is declared exactly once, in `Compiler`"
    );
}

/// The declared signature is what TYPES a call — `length : List a -> Int`, so a
/// non-list operand is a type error rather than a bespoke message.
///
/// Measured before this: `length 5.0` COMPILED (the table's `Var(_) => {}` arm
/// deferred every operand type, so a `Double` slipped through).
#[test]
fn a_builtin_call_is_checked_against_its_signature() {
    assert!(
        rill_lang::compile_eval::<f32, 256>(
            "",
            "length [1.0, 2.0]",
            rill_lang::mode::Mode::Complete
        )
        .is_ok(),
        "a list has a length"
    );
    assert!(
        rill_lang::compile_eval::<f32, 256>("", "length 5.0", rill_lang::mode::Mode::Complete)
            .is_err(),
        "a Double has no length — the signature must reject it"
    );
}

/// A method declared by SEVERAL equations keeps all of them.
///
/// Haskell 2010 §4.4.3 gives an `idecl` the same `(funlhs | var) rhs` shape a
/// top-level binding has, so `instance Show Bool where { show True = "True";
/// show False = "False" }` is TWO equations of ONE method — exactly like
/// `f True = …; f False = …` at the top level.
///
/// Measured before this: the parser collected both (`parser.rs` pushes each into
/// `method_bodies`) and REGISTRATION destroyed one — `ty.rs` folded them into a
/// `HashMap<String, (Vec<String>, Expr)>`, so the second equation overwrote the
/// first and `show True` answered `"False"`.
///
/// This is what a language-written instance needs: without multiple equations it
/// cannot express a table, so `Show Bool`, the `Char` escape table and the list
/// renderer all had to stay primitives.
#[test]
fn a_method_keeps_every_equation() {
    use rill_lang::ffi::ForeignRegistry;

    // A method with TWO equations, used from INSIDE the same program so the
    // class and the instance are both in scope.
    let src = "{-# MODE complete #-}\nmodule M where\n\
               data B = T | F;\n\
               class R a where { r :: a -> String };\n\
               instance R B where { r T = \"t\"; r F = \"f\"; };\n\
               main = do { write (Just (r T)) stdout; write (Just (r F)) stdout; return () };";
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("must compile: {e}"));
    prog.run().unwrap_or_else(|e| panic!("must run: {e:?}"));
    let out = prog.stdout().concat();
    assert_eq!(
        out, "tf",
        "`r T` then `r F`: every equation of the method is part of the instance"
    );
}
