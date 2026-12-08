//! `#` in a USER program is a LEX ERROR.
//!
//! Haskell 2010 §2.2 lists `#` in `ascSymbol`, but rill's primitive type names
//! are written with it (`Int#`, `Double#`, `ByteArray#`) and the language has no
//! `MagicHash` mode to gate them. If `#` lexed as an ordinary symbol then `Int#`
//! would be `Int` followed by the operator `#`, and a program could name a
//! primitive directly. So this lexer does NOT admit `#` at all: every occurrence
//! in source is a lex error.
//!
//! THIS IS A DELIBERATE DEVIATION FROM §2.2, and it is the only one this file
//! records. The Report's own reading (`42#` is `42` then `#`) is what GHC does
//! WITHOUT `MagicHash` — but GHC also has the flag, and rill has no such mode.
//! Rejecting the character closes the hole in every profile instead of relying on
//! a lexer branch that a future change could widen.
//!
//! Pragmas (`{-# … #-}`) and comments are unaffected: both are consumed before
//! the symbol scan runs, so their `#` never reaches it.

use rill_lang::lexer::tokenize;

/// Every spelling that used to produce a `#` token is now a clean lex error.
#[test]
fn a_hash_is_a_lex_error_in_every_position() {
    for src in ["#", "42#", "x#", "Int#", "2.5##", "a # b", "a ## b", "In#t"] {
        let err = tokenize(src)
            .map(|_| ())
            .expect_err(&format!("`{src}` must not lex"));
        let msg = err.to_string();
        assert!(
            msg.contains("#") || msg.contains("unexpected character"),
            "`{src}` must fail AT the `#`, got: {msg}"
        );
    }
}

/// The pragma and comment forms still consume their own `#` — the rejection
/// above is about SOURCE TEXT, not about the compiler's directives.
#[test]
fn pragmas_and_comments_still_lex() {
    for src in [
        "{-# MODE complete #-}\nmain = 1.0;",
        "x = 1.0 -- a comment with # in it",
        "{- a nested block with # inside -}\nx = 1.0",
        "{- outer {- inner # -} still # -}\nx = 1.0",
    ] {
        tokenize(src).unwrap_or_else(|e| panic!("`{src}` must lex: {e}"));
    }
}

#[test]
fn an_ordinary_literal_is_unaffected() {
    let first = |s: &str| tokenize(s).unwrap()[0].tok.clone();
    assert_eq!(first("2"), rill_lang::lexer::Tok::Int(2.into()));
    assert!(matches!(
        first("2.5"),
        rill_lang::lexer::Tok::FractionalLit(v, t)
            if t == "2.5" && v == num_rational::BigRational::new(5.into(), 2.into())
    ));
}
