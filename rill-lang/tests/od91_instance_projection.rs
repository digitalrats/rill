//! OD-91: a field projection inside an `instance` body against an APPLIED head.
//!
//! Measured: the same projection outside the class works; inside it reports
//! "`S Double` is not a record type". GHC accepts the instance.

use rill_lang::ffi::ForeignRegistry;

#[test]
fn a_field_projection_works_in_an_instance_body_with_an_applied_head() {
    // `instance R (S Double)` is ILLEGAL under §4.3.2 (a head argument must be a
    // type VARIABLE; measured on GHC 9.10.3 with -XHaskell2010). The projection
    // this test is about is expressed over a NOMINAL wrapper, which is legal and
    // keeps the guarantee: a field projection inside an instance body resolves.
    let src = "data S a b = S { unS :: a };\n\
               newtype SD = SD (S Double Int);\n\
               class R m where { r :: m -> Double; }\n\
               instance R SD where { r x = case x of { SD s -> s.unS; }; }\n\
               main = do { write (Just (show (r (SD (S { unS = 7.0 }))))) stdout; return () };";
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("OD-91: must compile (GHC accepts it), got: {e}"));
    prog.run().expect("run");
    assert_eq!(prog.stdout(), ["7.0"]);
}
