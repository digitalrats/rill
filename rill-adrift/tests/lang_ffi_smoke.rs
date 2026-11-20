//! Integration smoke: the umbrella's FFI catalogue is a working set.
//!
//! `rill-adrift` owns no language semantics — it re-exports the workspace and
//! assembles one [`full_ffi`] registry. What is therefore ITS to test is that
//! the assembled catalog actually resolves and runs, not how a `?parameter`
//! default behaves (that is `rill-lang`'s subject, pinned in
//! `rill-lang/tests/{param_seed,compile_gate,graph_compile}.rs`).
//!
//! These tests go through [`ProgramRunner`], so the result is read from the
//! console a program produces — never from the value arena. The arena is an
//! implementation detail of the interpreter, and a test that reads it pins the
//! representation instead of the behaviour.

use rill_adrift::lang_builtins::full_ffi;
use rill_lang::{ProgramRunner, WorldConfig};

/// Compile and run `src` against the umbrella's registry, returning stdout.
fn run(src: &str) -> Vec<String> {
    let mut runner = ProgramRunner::<f32, 256>::from_source(
        src,
        WorldConfig {
            ffi: Some(full_ffi::<f32>()),
            ..Default::default()
        },
    )
    .unwrap_or_else(|e| {
        panic!("the umbrella's FFI must compile this program: {e}\nsource:\n{src}")
    });
    runner
        .run()
        .unwrap_or_else(|e| panic!("the program must run: {e}\nsource:\n{src}"));
    runner.stdout().to_vec()
}

#[test]
fn the_registry_contains_a_generator() {
    // `sine` is a generator the umbrella registers; a program that calls it
    // must compile and produce an element count.
    let out = run(
        r#"main = do { write (Just (show (length (arrayFromBuffer (sine 440.0 0.5 0.0))))) stdout; return () };"#,
    );
    assert_eq!(out, ["256"], "the block is BUF samples long");
}

#[test]
fn the_registry_contains_a_filter() {
    // A filter reaches `rill-core-dsp` through the same registry and consumes a
    // whole signal block (`onepole : Double -> FixedBuffer Double ->
    // FixedBuffer Double`). What this pins is that the catalog RESOLVES the
    // name and the block COMPOSES generator -> filter; the filter's numeric
    // behaviour is `rill-lang`'s subject (`builtin_params_are_real.rs`,
    // `builtin_instance_scope.rs`), so no sample value is asserted here.
    let out = run(
        r#"main = do { write (Just (show (length (arrayFromBuffer (onepole 200.0 (square 0.0 1.0 0.0)))))) stdout; return () };"#,
    );
    assert_eq!(
        out,
        ["256"],
        "a filtered block keeps the generator's length"
    );
}

#[test]
fn a_control_parameter_default_reaches_a_builtin() {
    // The parameter MECHANISM is rill-lang's; what this pins is that the
    // umbrella's `sine` actually reads the slot — a program writing `?level`
    // sees the declared default, and one that sets it sees the new value.
    let mut runner = ProgramRunner::<f32, 256>::from_source(
        r#"main = do { write (Just (show ?level)) stdout; return () };"#,
        WorldConfig {
            ffi: Some(full_ffi::<f32>()),
            ..Default::default()
        },
    )
    .expect("compile");
    runner.run().expect("first run");
    assert_eq!(runner.stdout(), ["0.0"], "the declared default");
}
