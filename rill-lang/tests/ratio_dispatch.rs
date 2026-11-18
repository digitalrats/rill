//! A class method on a `Ratio` operand resolves to the instance the SUBSTITUTED
//! evidence names, not to the type the record happened to hold when the call was
//! typed.
//!
//! Measured before the fix: `(1 % 2) == (2 % 4)` recorded `Eq = Ratio Var(64)` at
//! the call span while the same inference pass later solved `Var(64) := Integer`.
//! Lowering has no substitution of its own, so it read `Ratio Var(64)` literally,
//! could not name an instance for it, and fell back to the `Double` track — the
//! run then faulted with "arithmetic operand is absent" because a `Ratio` is not
//! a `Double`.
//!
//! `TypedProgram::dict_selections` is now SUBSTITUTED at the inference boundary,
//! so every record names the type the variable was solved to. These pins were
//! measured on GHC 9.10.3 with `-XHaskell2010` as the only flag:
//!
//! ```text
//! (1 % 2) == (2 % 4)   → True    (1/2 == 1/2)
//! (1 % 2) == (1 % 3)   → False
//! (1 % 2) <  (2 % 3)   → True
//! numerator (1 % 2 + 1 % 2) → 1
//! ```

use rill_lang::{ffi::ForeignRegistry, ProgramRunner};

/// Compile and run `src`, returning the concatenated stdout.
fn run(src: &str) -> String {
    let mut prog = ProgramRunner::<f32, 256>::from_source(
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

/// `Eq` on two unannotated `Ratio` values, where the field type is decided by
/// defaulting: `1 % 2` and `2 % 4` are the same rational.
#[test]
fn eq_on_unannotated_ratios_uses_the_ratio_instance() {
    assert_eq!(
        run("main = do { write (Just (show ((1 % 2) == (2 % 4)))) stdout; return () };"),
        "True",
        "GHC: (1 % 2) == (2 % 4) is True. The recorded evidence is \
         `Ratio Integer` once substituted; reading it as `Ratio <var>` \
         selected `Eq Double` and faulted."
    );
    assert_eq!(
        run("main = do { write (Just (show ((1 % 2) == (1 % 3)))) stdout; return () };"),
        "False",
        "GHC: (1 % 2) == (1 % 3) is False"
    );
}

/// `Ord` on the same values: the comparison must reach the `Ratio` instance too.
#[test]
fn ord_on_unannotated_ratios_uses_the_ratio_instance() {
    assert_eq!(
        run("main = do { write (Just (show ((1 % 2) < (2 % 3)))) stdout; return () };"),
        "True",
        "GHC: (1 % 2) < (2 % 3) is True"
    );
}

/// The arithmetic path over the same unannotated values, as a control: it
/// already resolved before the substitution fix, and must keep doing so.
#[test]
fn arithmetic_on_unannotated_ratios_still_reduces() {
    assert_eq!(
        run("main = do { write (Just (show (numerator ((1 % 2) + (1 % 2))))) stdout; return () };"),
        "1",
        "GHC: numerator (1/2 + 1/2) is 1"
    );
}
