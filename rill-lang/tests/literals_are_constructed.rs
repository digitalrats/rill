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
fn a_constructor_sharing_the_type_name_is_not_reported_as_a_type_name() {
    let e = err("data R = R { x: Double };\nz = R;\nmain = 1.0;");
    assert!(!e.contains("is a data type"), "got: {e}");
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
    // GHC: `data R = R { x :: Double }`; `:t R` → `Double -> R`. The name is
    // the CONSTRUCTOR's, so it is a value — never "a data type, not a value".
    let e = err("data R = R { x: Double };\nz = R;\nmain = 1.0;");
    assert!(
        e.is_empty() || !e.contains("is a data type"),
        "the constructor name must not be reported as a bare type, got: {e}"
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
