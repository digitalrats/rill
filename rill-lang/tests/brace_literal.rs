//! OD-110: a brace literal is a SUFFIX, not an expression (Haskell 2010 §3.15).
//! GHC 9.10.3: `z = { x = 1.0 }` is `parse error on input '{'`, with or without
//! a signature; `z = { }` likewise.

fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_brace_literal_without_a_constructor_is_rejected() {
    assert!(!err("data R = R { x: Double };\nz = { x: 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn a_signature_does_not_make_a_brace_literal_legal() {
    assert!(!err("data R = R { x: Double };\nz :: R;\nz = { x: 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn an_empty_brace_literal_is_rejected() {
    assert!(!err("data R = R { };\nz = { };\nmain = 1.0;").is_empty());
}

#[test]
fn a_constructed_brace_literal_still_works() {
    assert!(err("data R = R { x: Double };\nz = R { x: 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn a_map_literal_still_works() {
    // rill's own `{ "k": v }` spelling — the control that says the map arm is
    // not the record arm.
    assert!(err("m = { \"a\": 1.0 };\nmain = 1.0;").is_empty());
}
