//! OD-94: a record pattern whose arm returns the BOUND variable faults at run
//! time. Prevented from regressing by pinning the GHC answer.

#[test]
fn a_record_pattern_arm_may_return_its_bound_field() {
    let src = "data Box = Box { v :: Double };\n\
               f b = case b of { Box r -> r };\n\
               main = do { write (Just (show (f (Box { v = 3.0 })))) stdout; return () };";
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(rill_lang::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    prog.run()
        .expect("OD-94: the arm-bound value must be readable at run time");
    assert_eq!(prog.stdout(), ["3.0"], "GHC prints 3.0");
}
