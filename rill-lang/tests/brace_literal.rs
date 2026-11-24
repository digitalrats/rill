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
    assert!(!err("data R = R { x :: Double };\nz = { x: 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn a_signature_does_not_make_a_brace_literal_legal() {
    assert!(!err("data R = R { x :: Double };\nz :: R;\nz = { x: 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn an_empty_brace_literal_is_rejected() {
    assert!(!err("data R = R { };\nz = { };\nmain = 1.0;").is_empty());
}

#[test]
fn a_constructed_brace_literal_still_works() {
    assert!(err("data R = R { x :: Double };\nz = R { x = 1.0 };\nmain = 1.0;").is_empty());
}

#[test]
fn a_string_key_is_not_a_record_field() {
    // There is no map literal. Haskell 2010 §6.3 declares no `Map`, so a
    // `{ "k": v }` literal had no type to denote — it used to be typed
    // `Con("Map", …)`, a name the registry answers `None` for, which made it
    // the one place a type came from a string literal instead of a declaration.
    //
    // GHC 9.10.3 answers the same way at the parser: a record field is a NAME
    // (`field :: label`), never a string.
    assert!(!err("m = { \"a\": 1.0 };\nmain = 1.0;").is_empty());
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
            "data R = R { x :: Double };\nz = R { x = 1.0 + { y = 2.0 } };\nmain = 1.0;",
        ),
        (
            "case arm body",
            "data R = R { x :: Double };\nz = R { x = case 1.0 of { q -> { y = 2.0 } } };\nmain = 1.0;",
        ),
        (
            "let body",
            "data R = R { x :: Double };\nz = R { x = let q = { y = 2.0 } in 1.0 };\nmain = 1.0;",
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
    //
    // MEASURED 2026-11-15: the licence survives in the two positions that need
    // it (a FIELD value and a LIST ELEMENT inside an FFI call) but the SAME
    // program written as a top-level `z = …` is now rejected — «unsupported
    // expression in value position». That is not the parser narrowing: it still
    // licenses both atoms. It is LOWERING, and it is the CORRECT direction: the
    // shorthand only ever worked because such a declaration had NO standalone
    // track, so the constructorless record was folded into its caller and never
    // lowered on its own. Reading the module's surface from its header
    // (Haskell 2010 §5.2) gives every declaration a track, and a bare
    // `{ y: 1.0 }` has no constructor to lower.
    //
    // So the pin is now split. The FFI positions must keep working (they are
    // load-bearing), and a top-level declaration that uses the shorthand is
    // rejected. The CONFORMANT spelling — naming the constructor — works in
    // both, which is why the OD-110 fix is a call-site rewrite, not a parser
    // change.
    // The FFI positions keep the licence: `eq_parametric { bands: [ { … } ] }`
    // is the shape four tests call, and it still lowers, because the record is
    // folded into the FFI call's argument and that argument supplies the type.
    // Those four (`band_list_flattens_band_fields`,
    // `eq_parametric_ffi_end_to_end`, `eq_parametric_ffi_two_bands`,
    // `record_default_ffi_applies`) are the pin for that half.
    //
    // The constructor-naming spelling is accepted EVERYWHERE.
    assert!(
        err("data S = S { y :: Double };\ndata R = R { x :: S };\nz = R { x = S { y = 1.0 } };\nmain = 1.0;")
            .is_empty(),
        "the constructor-naming spelling must be accepted"
    );
    assert!(
        err("data S = S { y :: Double };\nz = [ S { y = 8.0 } ];\nmain = 1.0;").is_empty(),
        "a NAMED constructor as a list element must be accepted"
    );
    // A top-level declaration using the constructorless shorthand now HAS a
    // track of its own, and a bare `{ … }` has no constructor to lower.
    assert!(
        !err("data S = S { y :: Double };\ndata R = R { x :: S };\nz = R { x = { y = 1.0 } };\nmain = 1.0;")
            .is_empty(),
        "a declaration with its own track must reject the constructorless shorthand"
    );
    assert!(
        !err("data S = S { y :: Double };\nz = [ { y: 8.0 } ];\nmain = 1.0;").is_empty(),
        "a declaration with its own track must reject a constructorless list element"
    );
}
