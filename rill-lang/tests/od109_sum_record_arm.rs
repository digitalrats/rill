//! OD-109: returning the BOUND FIELD of a record arm when that record is a SUM
//! constructor.
//!
//! Measured: `data R = A Int | B { y: Int }; f r = case r of { B b -> b }`
//! compiles and faults at run time, while GHC 9.10.3 prints `2`. A CONSTANT in
//! the same arm works, so the arm binds — the bound slot is just not populated
//! on the path that matches a RECORD constructor of a multi-constructor type.

fn run(src: &str) -> String {
    let mut prog = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(rill_lang::ffi::ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| panic!("compile failed for:\n{src}\n{e}"));
    prog.run()
        .unwrap_or_else(|e| panic!("run failed for:\n{src}\n{e}"));
    prog.stdout().concat()
}

#[test]
fn a_sum_record_arm_returns_its_bound_field() {
    assert_eq!(
        run("data R = A Int | B { y :: Int };\n\
             f r = case r of { A n -> 1; B b -> b };\n\
             main = do { write (Just (show (f (B { y = 2 })))) stdout; return () };"),
        "2",
        "GHC prints 2"
    );
}

#[test]
fn a_sum_positional_arm_returns_its_bound_field() {
    assert_eq!(
        run("data R = A Int | B { y :: Int };\n\
             f r = case r of { A n -> n; B b -> 2 };\n\
             main = do { write (Just (show (f (A 3)))) stdout; return () };"),
        "3",
        "the positional sibling works; this is the control"
    );
}

#[test]
fn a_sum_record_arm_projects_through_its_bound_field() {
    assert_eq!(
        run("data R = A Int | B { y :: Int };\n\
             f r = case r of { A n -> 0; B b -> b * 10 };\n\
             main = do { write (Just (show (f (B { y = 4 })))) stdout; return () };"),
        "40",
        "the bound field must be usable in arithmetic, not only returned"
    );
}
