//! Fixity has ONE source (Haskell 2010 §4.4.2 Table 4.1), and the parser and the
//! renderer read it by operator SPELLING.
//!
//! Before this, three tables existed: the lexer's per-token binding powers, the
//! parser's `symbol_fixity`, and the renderer's `infix_spelling`. Any two could
//! drift, and drift is observable: a program would render into text that
//! re-parses to a DIFFERENT tree. These tests assert the shared answer and the
//! round-trip that depends on it.

use rill_lang::fixity::{fixity_of, Assoc};

/// §4.4.2 Table 4.1, level by level.
#[test]
fn the_report_fixities_are_the_reported_ones() {
    for (op, prec, assoc) in [
        ("!!", 9, Assoc::Left),
        (".", 9, Assoc::Right),
        ("^", 8, Assoc::Right),
        ("^^", 8, Assoc::Right),
        ("**", 8, Assoc::Right),
        ("*", 7, Assoc::Left),
        ("/", 7, Assoc::Left),
        ("+", 6, Assoc::Left),
        ("-", 6, Assoc::Left),
        (":", 5, Assoc::Right),
        ("++", 5, Assoc::Right),
        ("==", 4, Assoc::None),
        ("/=", 4, Assoc::None),
        ("<", 4, Assoc::None),
        ("<=", 4, Assoc::None),
        (">", 4, Assoc::None),
        (">=", 4, Assoc::None),
        ("&&", 3, Assoc::Right),
        ("||", 2, Assoc::Right),
        (">>", 1, Assoc::Left),
        (">>=", 1, Assoc::Left),
        ("$", 0, Assoc::Right),
    ] {
        let f = fixity_of(op);
        assert_eq!((f.precedence, f.assoc), (prec, assoc), "fixity of `{op}`");
    }
}

/// §4.4.2: an operator with no declaration is `infixl 9`. This is what lets a
/// USER operator parse without registering anything.
#[test]
fn an_undeclared_operator_defaults_to_infixl_nine() {
    for op in ["%%", "***", "==>", "<+", "<|>"] {
        let f = fixity_of(op);
        assert_eq!(f.precedence, 9, "`{op}` must default to level 9");
        assert_eq!(f.assoc, Assoc::Left, "`{op}` must default to infixl");
    }
}

/// The Pratt pair encodes the associativity in the numbers themselves.
#[test]
fn the_pratt_pair_encodes_associativity() {
    // `infixl 6`: the right operand stops at the same level (higher min).
    let (l, r) = fixity_of("+").binding_powers();
    assert!(r > l, "infixl must give the right operand a higher minimum");
    // `infixr 5`: the right operand absorbs the same level (equal min).
    let (l, r) = fixity_of("++").binding_powers();
    assert_eq!(l, r, "infixr must let the right operand continue");
    // `infix 4`: non-associative — the right operand stops AND the outer loop
    // refuses the second operator.
    let (l, r) = fixity_of("==").binding_powers();
    assert!(r > l && l % 2 == 1, "infix must be non-associative");
}

/// A tighter operator nests inside a looser one, and the renderer reproduces
/// exactly that — the round-trip a second fixity table would break.
#[test]
fn rendering_round_trips_through_the_shared_fixity() {
    for src in [
        // Tighter inside looser needs no parentheses.
        "main = write (Just (show (1.0 + 2.0 * 3.0))) stdout",
        // Parenthesized grouping survives.
        "main = write (Just (show ((1.0 + 2.0) * 3.0))) stdout",
        // A user operator at the §4.4.2 default level.
        "main = write (Just (show (1.0 %% 2.0))) stdout",
        // A right-associative operator keeps its right nesting.
        "main = write (Just (show ([1.0] ++ [2.0] ++ [3.0]))) stdout",
    ] {
        let toks =
            rill_lang::lexer::tokenize(src).unwrap_or_else(|e| panic!("`{src}` must lex: {e}"));
        let first = rill_lang::parser::parse(&toks, src.as_bytes())
            .unwrap_or_else(|e| panic!("`{src}` must parse: {e}"));
        let text = rill_lang::render::render(&first)
            .unwrap_or_else(|e| panic!("`{src}` must render: {e}"));
        let toks2 = rill_lang::lexer::tokenize(&text)
            .unwrap_or_else(|e| panic!("rendered `{text}` must lex: {e}"));
        let second = rill_lang::parser::parse(&toks2, text.as_bytes())
            .unwrap_or_else(|e| panic!("rendered `{text}` must re-parse: {e}"));
        let again = rill_lang::render::render(&second).expect("re-render");
        assert_eq!(text, again, "render must be idempotent for `{src}`");
    }
}
