//! `List` is an ordinary `data` declaration in Haskell 2010:
//!
//!     data List a = [] | a : [a]        infixr 5 :
//!
//! Measured on GHC 9.10.3 (`:i []`): `data List a = [] | a : [a]`, defined in
//! `ghc-prim:GHC.Types`. So `:` and `[]` are CONSTRUCTORS, not syntax sugar —
//! proven by the Core of three programs:
//!
//!     f = (:)            →  \ds ds -> : ds ds          (a first-class function)
//!     g = map (1 :)      →  map (\ds -> : (I# 1#) ds)  (partially applied)
//!     len (_ : xs)       →  case ds of { : _ xs -> … } (a real match)
//!
//! A list LITERAL is the sugar (Report §3.7): `[1,2]` desugars to `1 : 2 : []`.

fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn the_list_type_declares_its_two_constructors() {
    let env = rill_lang::types::ty::TypeEnv::with_builtins_mode(rill_lang::mode::Mode::Complete);
    assert!(
        env.is_declared_data("List"),
        "`List` must be a declared data type (GHC: `data List a = [] | a : [a]`)"
    );
    assert_eq!(
        env.type_of_ctor("[]"),
        Some("List".to_string()),
        "`[]` is `List`'s nullary constructor"
    );
    assert_eq!(
        env.type_of_ctor(":"),
        Some("List".to_string()),
        "`:` is `List`'s binary constructor"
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
