//! OD-110: a brace literal is a SUFFIX, not an expression (Haskell 2010 §3.15).
//! GHC 9.10.3: `z = { x = 1.0 }` is `parse error on input '{'`, with or without
//! a signature; `z = { }` likewise.

fn err(src: &str) -> String {
    // A LIBRARY module, unless the source already names one: a headerless
    // file IS `module Main` (Haskell 2010 §5.1), whose `main` owes `IO t`,
    // and these cases bind `main = <scalar>` as an ordinary probe.
    let src = if src.starts_with("module ") {
        src.to_string()
    } else {
        format!("module Test where\n{src}")
    };
    match rill_lang::compile(&src, rill_lang::mode::Mode::Complete) {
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

#[test]
fn a_brace_literal_inside_an_operator_case_or_let_is_rejected() {
    // The licence to omit a constructor is granted to ONE atom in a position
    // that already supplies a type. A construct that descends into a further
    // expression starts with no licence, so these are parse errors — which is
    // what GHC 9.10.3 answers for all three.
    for (name, src) in [
        (
            "operator operand",
            "data R = R { x: Double };\nz = R { x: 1.0 + { y: 2.0 } };\nmain = 1.0;",
        ),
        (
            "case arm body",
            "data R = R { x: Double };\nz = R { x: case 1.0 of { q -> { y: 2.0 } } };\nmain = 1.0;",
        ),
        (
            "let body",
            "data R = R { x: Double };\nz = R { x: let q = { y: 2.0 } in 1.0 };\nmain = 1.0;",
        ),
    ] {
        assert!(!err(src).is_empty(), "{name} must be a parse error");
    }
}

#[test]
fn the_forward_use_licence_is_limited_to_field_values_and_list_elements() {
    // MEASURED DIVERGENCE, recorded rather than silently accepted. rill licenses
    // a constructorless `{ … }` in exactly two more positions: a record FIELD's
    // value and a LIST element. GHC rejects both (`parse error on input '{'`).
    //
    // They are load-bearing for rill's own FFI surface, whose config records are
    // declared in the FFI catalog and written in this shorthand:
    //   `eq_parametric { bands: [ { freq: 1000.0, q: 1.0 } ] }`
    // Four tests depend on it (`band_list_flattens_band_fields`,
    // `eq_parametric_ffi_end_to_end`, `eq_parametric_ffi_two_bands`,
    // `record_default_ffi_applies`) and there is no constructor spelling that
    // they could use instead today. Removing the licence costs those four.
    // This test pins the CURRENT limit so narrowing it later is visible.
    for (name, src) in [
        (
            "field value",
            "data S = S { y: Double };\ndata R = R { x: S };\nz = R { x: { y: 1.0 } };\nmain = 1.0;",
        ),
        (
            "list element",
            "data S = S { y: Double };\nz = [ { y: 8.0 } ];\nmain = 1.0;",
        ),
    ] {
        assert!(
            err(src).is_empty(),
            "{name}: rill currently ACCEPTS this and GHC rejects it; if this \
             started failing, the shorthand was narrowed — update the OD row"
        );
    }
}
