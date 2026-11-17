//! `#` in a USER program is an ordinary symbol character (report §2.2), not part
//! of any literal and not part of any identifier.
//!
//! Measured on GHC 9.10.3 WITHOUT `MagicHash`:
//!
//! * `x = 42#`      → parse error on input `#`
//! * `x# = 1`       → parse error on input `=`
//! * `f :: Int# -> Int` → parse error on input `->`
//! * `x#2`          → `x # 2`, i.e. `(#)` applied infix
//! * `(#) a b = a + b` → a legal operator definition
//!
//! So the primitive spellings (`Int#`, `Double#`, `ByteArray#`) are NOT part of
//! the language at all: there is no lexer mode that admits them. They are
//! produced by DESUGARING (`ValueTy::Prim` in Rust), and the shapes carrying
//! them are built in `Compiler` rather than parsed. GHC hides the same names
//! behind `MagicHash`, which Haskell 2010 does not have.

use rill_lang::lexer::{tokenize, Tok};

fn first_tok(src: &str) -> Tok {
    tokenize(src)
        .expect("lexes")
        .first()
        .expect("one token")
        .tok
        .clone()
}

#[test]
fn a_hash_after_digits_is_the_operator_not_a_literal_suffix() {
    // `42#` is `42` then `#` — the same two tokens as `42 #`.
    let toks = tokenize("42#").expect("lexes as a number and an operator");
    assert_eq!(toks[0].tok, Tok::Int(42.into()));
    assert_eq!(toks[1].tok, Tok::Hash);
    // `2.5##` is `2.5` and then two `#` operators, never a `Double#` payload.
    let toks = tokenize("2.5##").expect("lexes as a number and two operators");
    assert!(matches!(&toks[0].tok, Tok::FractionalLit(..)));
    assert_eq!(toks[1].tok, Tok::Hash);
    assert_eq!(toks[2].tok, Tok::Hash);
}

#[test]
fn an_identifier_may_not_contain_a_hash_in_a_user_program() {
    // `x#` is `x` then `#`: the lexer stops the identifier at the symbol, which
    // is what makes GHC report a parse error at the `=` of `x# = 1`.
    let toks = tokenize("x#").expect("lexes as a name and an operator");
    assert_eq!(toks[0].tok, Tok::Ident("x".into()));
    assert_eq!(toks[1].tok, Tok::Hash);

    // The primitive type names are therefore NOT identifiers in a program.
    let toks = tokenize("Int#").expect("lexes as a name and an operator");
    assert_eq!(toks[0].tok, Tok::Ident("Int".into()));
    assert_eq!(toks[1].tok, Tok::Hash);
    assert_eq!(first_tok("Int"), Tok::Ident("Int".into()));
}

#[test]
fn a_bare_hash_is_the_operator_token() {
    // `#` is a symbol (`ascSymbol`), so on its own it is the operator — the
    // token a `(#)` definition binds and an infix use applies.
    assert_eq!(first_tok("#"), Tok::Hash);
}

#[test]
fn no_module_can_spell_a_primitive_name() {
    // There is no internal lexer mode. `Int#` is `Int` then `#` in EVERY text,
    // because `#` is an operator symbol (report §2.2) and the primitives are
    // values the compiler builds, not vocabulary it reads.
    for name in ["Int", "ByteArray", "Double"] {
        let src = format!("{name}#");
        let toks = tokenize(&src).expect("lexes");
        assert_eq!(toks[0].tok, Tok::Ident(name.into()), "{src}");
        assert!(
            matches!(toks[1].tok, Tok::Hash),
            "{src} must be name then `#`"
        );
    }
    // A `#` in the MIDDLE splits the same way: `In#t` is name, `#`, name.
    let mid = tokenize("In#t").expect("lexes");
    assert_eq!(mid[0].tok, Tok::Ident("In".into()));
    assert!(matches!(mid[1].tok, Tok::Hash));
    assert_eq!(mid[2].tok, Tok::Ident("t".into()));
}

#[test]
fn an_ordinary_literal_is_unaffected() {
    assert_eq!(first_tok("2"), Tok::Int(2.into()));
    assert!(matches!(
        first_tok("2.5"),
        Tok::FractionalLit(v, t) if t == "2.5" && v == num_rational::BigRational::new(5.into(), 2.into())
    ));
}
