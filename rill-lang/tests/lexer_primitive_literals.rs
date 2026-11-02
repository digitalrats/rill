//! `2#` / `2.5##` — primitive literal payloads (design §2.3).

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
fn an_integer_hash_literal_lexes_as_an_int_hash_payload() {
    assert_eq!(first_tok("2#"), Tok::IntHash(2.into()));
    assert_eq!(
        first_tok("9223372036854775807#"),
        Tok::IntHash(9223372036854775807_i64.into())
    );
}

#[test]
fn an_int_hash_payload_outside_i64_is_a_loud_lex_error() {
    // `Int#` is 64-bit: `9223372036854775808#` has no value of the type, so the
    // error must name the primitive rather than truncate the payload.
    let err = tokenize("9223372036854775808#").unwrap_err();
    let msg = format!("{err}");
    assert!(msg.contains("Int#"), "diagnostic must name Int#: {msg}");
    assert!(
        msg.contains("9223372036854775808"),
        "must quote the literal: {msg}"
    );
}

#[test]
fn a_double_hash_literal_lexes_as_an_exact_double_hash_payload() {
    assert_eq!(
        first_tok("2.5##"),
        Tok::DoubleHash(
            num_rational::BigRational::new(5.into(), 2.into()),
            "2.5".into()
        )
    );
}

#[test]
fn a_bare_hash_without_digits_is_still_a_lex_error() {
    assert!(tokenize("#").is_err());
}

#[test]
fn an_identifier_may_end_in_one_hash_so_primitive_type_names_lex() {
    // Measured today: `#` is a lex error EVERYWHERE, so `data Int#;` cannot even
    // be written. A trailing `#` is the one new identifier shape.
    assert_eq!(first_tok("Int#"), Tok::Ident("Int#".into()));
    assert_eq!(first_tok("ByteArray#"), Tok::Ident("ByteArray#".into()));
    assert_eq!(first_tok("Double#"), Tok::Ident("Double#".into()));
    // Interior `#` stays illegal: `In#t` is the primitive name `In#` followed by
    // `t`, never the single name `In#t`. (The trailing `Eof` token is the
    // lexer's end marker, so three tokens are expected.)
    let in_hash_t = tokenize("In#t").expect("lexes as two names plus Eof");
    assert_eq!(in_hash_t.len(), 3);
    assert_eq!(in_hash_t[0].tok, Tok::Ident("In#".into()));
    assert_eq!(in_hash_t[1].tok, Tok::Ident("t".into()));
    // And an ordinary identifier is untouched.
    assert_eq!(first_tok("Int"), Tok::Ident("Int".into()));
}

#[test]
fn an_ordinary_literal_is_unaffected_by_the_new_suffixes() {
    assert_eq!(first_tok("2"), Tok::Int(2.into()));
    assert!(matches!(
        first_tok("2.5"),
        Tok::FractionalLit(v, t) if t == "2.5" && v == num_rational::BigRational::new(5.into(), 2.into())
    ));
}
