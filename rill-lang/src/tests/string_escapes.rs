//! String literals expand their ESCAPES (Haskell 2010 §2.6).
//!
//! §2.6: "Escape codes may be used in characters and strings to represent
//! special characters." The report's table is `charesc` — `\a \b \f \n \r \t
//! \v \\ \" \' \&` — plus numeric escapes.
//!
//! MEASURED before this: the lexer copied the raw text between the quotes and
//! expanded NOTHING, so `"\n"` was the two characters `\` and `n` (length 2, not
//! 1), and `"\""` could not be written at all (the first `\"` closed the string).
//! Character literals already expanded their escapes, so `'\n'` was a newline
//! while `"\n"` was not — one rule, two answers.

#[path = "../tests/common/mod.rs"]
mod common;
use common::*;

/// Each escape names ONE character (§2.6).
#[test]
fn a_string_escape_is_one_character() {
    for (src, want) in [
        (r#""a\nb""#, "a\nb"),
        (r#""a\tb""#, "a\tb"),
        (r#""a\\b""#, "a\\b"),
        (r#""a\"b""#, "a\"b"),
        (r#""abc""#, "abc"),
    ] {
        let mut world = eval("", src).unwrap_or_else(|e| panic!("`{src}` must compile: {e}"));
        assert_eq!(
            out_text(&mut world),
            want,
            "`{src}` must render {:?} ({} char(s)), got {:?}",
            want,
            want.chars().count(),
            out_text(&mut world)
        );
    }
}

/// A string escape and the same character written as a CHAR literal denote the
/// same value — §2.6 gives one table for both.
///
/// `show` renders them differently BY DESIGN (a `Char` is quoted with `'`, a
/// `[Char]` with `"`), so the comparison is on the ESCAPE ITSELF: concatenating
/// two escaped characters behaves like concatenating two ordinary ones.
#[test]
fn a_string_escape_matches_its_char_literal() {
    // `"\n"` is ONE character, so two of them concatenate to TWO.
    let mut world = eval("", r#""\n" ++ "\t""#).unwrap();
    let escaped = out_text(&mut world);
    assert_eq!(
        escaped.chars().count(),
        2,
        "two one-character escapes concatenate to two characters, got {escaped:?}"
    );
    // And a Char-typed escape builds the same one-character string.
    let mut world = eval("", r#"('\n' : []) ++ ('\t' : [])"#).unwrap();
    assert_eq!(
        out_text(&mut world),
        escaped,
        "`'\\n' : []` and `\"\\n\"` are the same one-character string"
    );
}
