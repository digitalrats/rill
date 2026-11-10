//! OD-91: a field projection inside an `instance` body against an APPLIED head.
//!
//! Measured: the same projection outside the class works; inside it reports
//! "`S Double` is not a record type". GHC accepts the instance.

use rill_lang::ffi::ForeignRegistry;

#[test]
fn a_field_projection_works_in_an_instance_body_with_an_applied_head() {
    let src = "data S a b = S { unS: a };\n\
               typeclass R m where { r: m Double -> Double; }\n\
               instance R (S Double) where { r x = x.unS; }\n\
               main = do { write (Just (show (r (S { unS: 7.0 })))) stdout; return () };";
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
