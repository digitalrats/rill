//! A type name is not a value (Haskell 2010 §1.4). GHC 9.10.3:
//!   data R = MkR { x } ; z = R   →  Illegal term-level use of the type
//!                                   constructor 'R'
//! while the CONSTRUCTOR name is an ordinary function: `:t R` → `Double -> R`.

fn err(src: &str) -> String {
    match rill_lang::compile(src, rill_lang::mode::Mode::Complete) {
        Ok(_) => String::new(),
        Err(e) => e.to_string(),
    }
}

#[test]
fn a_type_name_whose_constructor_differs_is_not_a_value() {
    assert!(!err("data R = MkR { x: Double };\nz = R;\nmain = 1.0;").is_empty());
}

#[test]
fn a_sum_type_name_is_not_a_value() {
    assert!(!err("data R = A Int | B Int;\nz = R;\nmain = 1.0;").is_empty());
}

#[test]
fn an_opaque_type_name_is_not_a_value() {
    assert!(!err("data World;\nz = World;\nmain = 1.0;").is_empty());
}

#[test]
fn a_constructor_sharing_the_type_name_is_a_function_of_its_payload() {
    // MEASURED, not asserted by absence: `R` must have the constructor's TYPE.
    // Returning the bare `Con("R")` instead made the value's type indistinguishable
    // from the type itself, so a projection on it recursed (see
    // `a_bare_constructor_is_a_function_not_the_type_itself`). Asserting only
    // "no `is a data type` message" could not tell that apart from an unrelated
    // error, or from `""`, so it now states the type the reference must have.
    let e = err("data R = R { x: Double };\nz :: Double -> R;\nz = R;\nmain = 1.0;");
    assert!(
        e.is_empty(),
        "`R` is `Double -> R` (GHC: `:t R`), so the signature must be accepted, got: {e}"
    );
    // and the NEGATIVE half: the type itself is not that function type
    let e2 = err("data R = R { x: Double };\nz :: R;\nz = R;\nmain = 1.0;");
    assert!(
        !e2.is_empty(),
        "`R` is a function, not an `R`, so this must be rejected (GHC: \
         `Couldn't match expected type 'R' with actual type 'Double -> R'`)"
    );
}

/// Compile and RUN `src`, returning stdout, with the real FFI registry.
fn run(src: &str) -> String {
    use rill_lang::ffi::ForeignRegistry;
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

#[test]
fn a_constructor_name_is_not_reported_as_a_bare_type() {
    // Distinct from the test above: that one pins the TYPE `R` gets, this one
    // pins that the DIAGNOSTIC for a same-named constructor is absent. A type
    // name whose constructor differs must say so (`MkR`), while the same-name
    // case must never produce that message.
    let same = err("data R = R { x: Double };\nz = R;\nmain = 1.0;");
    assert!(
        !same.contains("illegal term-level use") && !same.contains("is a data type"),
        "the constructor name is a VALUE, got: {same}"
    );
    let differs = err("data R = MkR { x: Double };\nz = R;\nmain = 1.0;");
    assert!(
        differs.contains("illegal term-level use"),
        "a type name whose constructor differs IS the type in term position, got: {differs}"
    );
}

#[test]
fn a_bare_constructor_is_a_function_not_the_type_itself() {
    // `z = R` used to type as `R` and then recurse without bound when forced
    // (measured: stack overflow). `R` is `Double -> R`, so projecting a field
    // from it is a TYPE ERROR in GHC too, and the program must not hang.
    let e = err("data R = R { x: Double };\nz = R;\nmain = do { write (Just (show (z.x))) stdout; return () };");
    assert!(
        e.contains("field projection requires a record value"),
        "`R` must type as the function `Double -> R`, so a projection on it is an \
         error rather than a loop, got: {e}"
    );
}

#[test]
fn a_constructor_applied_to_its_payload_is_a_value() {
    assert_eq!(
        run("data R = R { x: Double };\nz = R 1.0;\nmain = do { write (Just (show (z.x))) stdout; return () };"),
        "1.0"
    );
}

#[test]
fn no_lifted_value_exists_without_its_constructor() {
    // The two forms this plan closed. GHC 9.10.3 rejects both.
    for (name, src) in [
        (
            "brace without ctor",
            "data R = R { x: Double };\nz = { x: 1.0 };\nmain = 1.0;",
        ),
        (
            "bare type name",
            "data R = MkR { x: Double };\nz = R;\nmain = 1.0;",
        ),
    ] {
        assert!(!err(src).is_empty(), "{name} must be rejected");
    }
    // The positive side: the one type already built the GHC way stays that way,
    // and its constructor is the model the `Int`/`Double` work must copy (OD-64).
    let env = rill_lang::types::ty::TypeEnv::with_builtins_mode(rill_lang::mode::Mode::Complete);
    assert_eq!(
        env.vty_of_name("Integer"),
        Some(rill_lang::types::ty::ValueTy::Con("Integer".into(), vec![])),
        "`Integer` is a declared data type"
    );
    assert_eq!(
        env.type_of_ctor("IS"),
        Some("Integer".to_string()),
        "`IS` is `Integer`'s constructor"
    );
}

#[test]
fn a_bare_constructor_reference_does_not_recurse_at_lowering() {
    // Measured defect found in review: inference correctly types `R` as
    // `Double -> R`, but lowering captured `R` as a free variable of the
    // synthetic constructor lambda (because `decls` holds EVERY declaration
    // kind, so `data R = R { … }` looked like a definition named `R`), then
    // re-entered the constructor arm to rebuild that same lambda. 82 levels,
    // then a Rust stack overflow — in the default `Complete` mode, on a program
    // GHC accepts.
    assert_eq!(
        run("data R = R { x: Double };\nh = R;\nmain = do { write (Just (show ((h 1.0).x))) stdout; return () };"),
        "1.0"
    );
    // A nullary non-record constructor keeps working through the same path.
    assert_eq!(
        run("data U = U;\nmain = do { write (Just \"ok\") stdout; return () };"),
        "ok"
    );
}

/// The IR of `src`, one instruction per line.
fn ir_instrs(src: &str) -> Vec<String> {
    let ir = rill_lang::compile(src, rill_lang::mode::Mode::Complete)
        .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    ir.value_blocks
        .iter()
        .flat_map(|b| b.instrs.iter())
        .map(|i| format!("{i:?}"))
        .collect()
}

#[test]
fn a_fixed_int_literal_is_built_by_i_hash_not_through_integer() {
    // GHC 9.10.3 (`-ddump-ds`): `b :: Int; b = 7` desugars to `I# 7#` — the
    // constructor over the payload, with NO `Integer` and NO conversion.
    // rill instead builds `IS 1#` and then converts with `ValueFromInteger`,
    // which is the "a lifted value exists with no constructor" path OD-64 names.
    let got = ir_instrs("main = (7 :: Int);");
    let joined = got.join("\n");
    assert!(
        got.iter().any(|i| i.contains("ValueConstructData")),
        "a fixed `Int` literal must be built by its constructor `I#`; got:\n{joined}"
    );
    assert!(
        !got.iter().any(|i| i.contains("ValueFromInteger")),
        "GHC's `I# 7#` has no conversion — the payload IS the representation; \
         got:\n{joined}"
    );
    assert!(
        !got.iter().any(|i| i.contains("ValueConstructSum")),
        "an `Int` literal must not be built as an `Integer` sum first; got:\n{joined}"
    );
}

#[test]
fn a_fixed_double_literal_is_built_by_d_hash() {
    // GHC: `a :: Double; a = 1.5` → `D# 1.5##`.
    let got = ir_instrs("main = (1.5 :: Double);");
    let joined = got.join("\n");
    assert!(
        got.iter().any(|i| i.contains("ValueConstructData")),
        "a fixed `Double` literal must be built by `D#`; got:\n{joined}"
    );
}

#[test]
fn a_negative_fixed_int_literal_is_also_built_by_i_hash() {
    // GHC 9.10.3: `-7 :: Int` is `I# -7#` — the sign is folded into the payload,
    // not an `Integer` converted afterwards. This path was the last one where a
    // lifted `Int` value existed with no constructor.
    let got = ir_instrs("main = (-7 :: Int);");
    let joined = got.join("\n");
    assert!(
        got.iter().any(|i| i.contains("ValueConstructData")),
        "a negated `Int` literal must be built by `I#`; got:\n{joined}"
    );
    assert!(
        !got.iter().any(|i| i.contains("ValueFromInteger")),
        "the sign folds into the payload, so there is no conversion; got:\n{joined}"
    );
}
