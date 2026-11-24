//! A `data` declaration names its constructor (Haskell 2010 §4.1.2), and the
//! constructor may be spelled DIFFERENTLY from the type: `data R = Mk { x }`
//! declares type `R`, constructor `Mk`, and field `x`.
//!
//! Measured before this file: rill accepted only the constructor-less record
//! spelling `data R = { x }`, which GHC 9.10.3 rejects
//! (`Cannot parse data constructor in a data/newtype declaration`), and it
//! rejected `data R = Mk { x }`, which GHC accepts. A record literal was also
//! typed and lowered by the CONSTRUCTOR's own name used as a TYPE name, so
//! `Mk { x: 1 }` did not have type `R`.

use rill_lang::ffi::ForeignRegistry;
use rill_lang::WorldConfig;

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

/// `data R = Mk { x }` — the constructor names the record, and it is not `R`.
#[test]
fn a_record_constructor_may_differ_from_its_type() {
    assert_eq!(
        run("data R = Mk { x :: Int };\n\
             main = do { write (Just (show ((Mk { x = 7 }).x))) stdout; return () };"),
        "7",
        "`Mk {{ x = 7 }}` must be an `R` and project its field"
    );
}

/// The constructor-less spelling GHC rejects is a parse error.
#[test]
fn a_record_without_a_constructor_is_rejected() {
    let e = rill_lang::compile(
        "data R = { x: Int };\nmain = 1.0;",
        rill_lang::mode::Mode::Complete,
    )
    .err()
    .expect("GHC rejects a constructor-less record; rill must too");
    assert!(
        !e.to_string().is_empty(),
        "expected a parse error, got: {e:?}"
    );
}

/// A parameterised record constructor resolves through an applied synonym.
#[test]
fn a_parameterised_constructor_resolves_through_a_synonym() {
    assert_eq!(
        run("data R a = Mk { x :: a };\ntype A = R Int;\n\
             v :: A;\nv = Mk { x = 5 };\n\
             main = do { write (Just (show (v.x))) stdout; return () };"),
        "5",
        "`v :: A` must accept the constructor and project its field"
    );
}

/// Two declarations sharing a constructor name collide (GHC: Multiple declarations).
#[test]
fn one_constructor_name_in_two_types_is_rejected() {
    let e = rill_lang::compile(
        "data A = Mk Int;\ndata B = Mk Double;\nmain = 1.0;",
        rill_lang::mode::Mode::Complete,
    )
    .err()
    .expect("GHC reports `Multiple declarations of 'Mk'`");
    assert!(
        e.to_string().contains("Multiple declarations"),
        "expected a duplicate-constructor error, got: {e:?}"
    );
}
