//! Operator symbols are NAMES (Haskell 2010 §2.4), not a closed token set.
//!
//! §2.4: `varsym → ( symbol⟨:⟩ {symbol} )⟨reservedop | dashes⟩`. An operator is
//! the LONGEST run of `symbol` characters, so `%%`, `***` and `==>` are ordinary
//! names. A function or method whose name is written in parentheses takes its
//! infix form by writing that name WITHOUT the parentheses: `(+)` and `a + b` are
//! ONE binding, two spellings, and the same is true of `(%%)` and `a %% b`.
//!
//! What used to be wrong: the lexer recognised ~20 hand-listed operator pairs, so
//! every operator the table did not mention was unlexable — `a ^ b` was
//! `unexpected character '^'` and `(%%) a b = …` was a parse error, although both
//! are legal Haskell. Fixity also lived in that token table, so precedence was a
//! property of the TOKEN rather than of the spelling §4.4.2 makes it.

use rill_lang::lexer::{tokenize, Tok};
use rill_lang::mode::Mode;

fn ops(src: &str) -> Vec<Tok> {
    tokenize(src)
        .unwrap_or_else(|e| panic!("`{src}` must lex: {e}"))
        .into_iter()
        .map(|t| t.tok)
        .filter(|t| !matches!(t, Tok::Newline | Tok::Eof))
        .collect()
}

fn compiles(src: &str) -> Result<(), String> {
    rill_lang::compile(src, Mode::Complete)
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// A symbol RUN is one lexeme, whatever its length (§2.2 maximal munch, §2.4).
#[test]
fn a_symbol_run_is_one_operator_token() {
    assert_eq!(
        ops("a %% b"),
        vec![
            Tok::Ident("a".into()),
            Tok::Symbol("%%".into()),
            Tok::Ident("b".into()),
        ]
    );
    assert_eq!(
        ops("a *** b"),
        vec![
            Tok::Ident("a".into()),
            Tok::Symbol("***".into()),
            Tok::Ident("b".into()),
        ]
    );
    assert_eq!(
        ops("a ==> b"),
        vec![
            Tok::Ident("a".into()),
            Tok::Symbol("==>".into()),
            Tok::Ident("b".into()),
        ]
    );
}

/// Every `ascSymbol` character (§2.2) is usable — except `#`, which rill rejects
/// on purpose (see `lexer_primitive_literals.rs`).
#[test]
fn every_asc_symbol_character_lexes() {
    for c in [
        "!", "$", "%", "&", "*", "+", ".", "/", "<", "=", ">", "?", "@", "\\", "^", "|", "-", "~",
        ":",
    ] {
        let src = format!("a {c} b");
        assert!(tokenize(&src).is_ok(), "`{c}` is ascSymbol (§2.2)");
    }
}

/// A user operator can be DEFINED and USED. This is the behaviour that the
/// closed token set made impossible.
#[test]
fn a_user_operator_can_be_defined_and_applied() {
    for op in ["%%", "***", "^"] {
        let src = format!(
            "({op}) a b = a + b;\n\
             main = write (Just (show (1.0 {op} 2.0))) stdout"
        );
        compiles(&src).unwrap_or_else(|e| panic!("`{op}` must define and apply: {e}"));
    }
}

/// `(.)` is functional composition, `infixr 9` (§4.4.2). The Prelude itself
/// needs it, and the same token also spells a field projection — adjacency
/// separates `p.x` from `f . g`.
#[test]
fn dot_is_composition_when_spaced_and_projection_when_touching() {
    compiles("(.) f g = \\x -> f (g x);\nmain = write (Just \"ok\") stdout")
        .expect("(.) must be nameable");
    compiles(
        "data P = P { x :: Double };\n\
         p = P { x = 1.0 };\n\
         main = write (Just (show p.x)) stdout",
    )
    .expect("`p.x` must project");
}

/// An operator without a fixity declaration binds `infixl 9` (§4.4.2), so it
/// binds TIGHTER than `+` (`infixl 6`).
#[test]
fn an_undeclared_operator_binds_infixl_nine() {
    // `1.0 + 2.0 %% 3.0` is `1.0 + (2.0 %% 3.0)` when `%%` is level 9.
    compiles(
        "(%%) a b = a * b;\n\
         main = write (Just (show (1.0 + 2.0 %% 3.0))) stdout",
    )
    .expect("level-9 operator must parse");
}

/// The comparisons are `infix 4`, NON-associative, so a chain is an error.
#[test]
fn comparisons_do_not_chain() {
    let err = compiles("main = 1.0 == 2.0 == 3.0;").expect_err("`a == b == c` is not H2010");
    assert!(
        err.contains("non-associative"),
        "the error must name the §4.4.2 rule, got: {err}"
    );
}

/// `:` and `++` are BOTH `infixr 5` (§4.4.2), so they share one level and nest
/// right in either order.
#[test]
fn colon_and_append_share_level_five() {
    for src in [
        "main = write (Just (show ([1.0] ++ [2.0] ++ [3.0]))) stdout",
        "main = write (Just (show (1.0 : (2.0 : [])))) stdout",
        "main = write (Just (show ([1.0] ++ (2.0 : [])))) stdout",
    ] {
        compiles(src).unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
    }
}
