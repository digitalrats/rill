//! Runtime error surfaces of the world: an unresolvable built-in name is a
//! **seat-time** [`CompileError`], and `copy_buffer` reports a non-buffer result
//! as `false`.
//!
//! Lowering never resolves built-in names — it records a `BuiltinInstance` per
//! call site — so a program declaring a `foreign` function the world's registry
//! does not carry compiles cleanly and fails only when `seat` binds the
//! instance. These pins lock that boundary and the buffer-copy inspectability
//! contract (`WorldState::copy_buffer`).

use rill_lang::arena::Value32 as Value;
use rill_lang::compile_eval;
use rill_lang::ffi::ForeignRegistry;
use rill_lang::mode::Mode;
use rill_lang::program::{WorldConfig, WorldState};
use rill_lang::{register, CompileError};

/// A world with the DSP generators registered (so only the deliberately
/// unregistered name is unresolvable).
fn world_with_generators() -> WorldState<f32, 256> {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    WorldState::<f32, 256>::new(WorldConfig {
        ffi: Some(ffi),
        ..Default::default()
    })
}

#[test]
fn an_unknown_builtin_compiles_but_fails_at_seat() {
    // `mystery` is declared `foreign` but never registered. `square` IS
    // registered by `register_foreign_generators`, so the failure can only be
    // the unknown name — not a missing generator.
    let decls = "foreign mystery : Double -> FixedBuffer Double -> FixedBuffer Double;";
    let ir = compile_eval::<f32, 256>(decls, "mystery 0.5 (square 0.0 1.0 0.0)", Mode::Complete)
        .expect("lowering does not resolve built-in names, so this must compile");
    assert!(
        ir.builtins.iter().any(|b| b.name == "mystery"),
        "the foreign declaration must lower to a built-in instance"
    );

    let mut world = world_with_generators();
    let err = rill_lang::test_eval(&ir, &mut world)
        .expect_err("seating a world must reject the unresolvable built-in");

    let message = err.to_string();
    assert!(
        matches!(err, CompileError::Unsupported(_)),
        "the unknown built-in is a seat-time `Unsupported`, got: {err:?}"
    );
    assert!(
        message.contains("foreign built-in 'mystery' is not registered"),
        "expected the unresolvable-built-in message for `mystery`, got: {message}"
    );
}

#[test]
fn a_faulted_payload_reports_the_latch_instead_of_aborting_the_run() {
    // An unregistered built-in faults when its instance is created. If that
    // value is reached only through a SUSPENDED call (the IO action's payload,
    // or a forcing lazy call on the value surface), the faulting construction
    // leaves an unbound env register behind: `ValueConstructRecord` writes
    // `None`, so the closure's env record has zero fields while the fragment
    // still declares one capture. That short env is the DEFINED consequence of
    // the already-latched fault, not a broken contract, so the run must report
    // the latch — never abort the build on the env-split invariant.
    //
    // The source is the one measured against GHC 9.10.3: `main :: IO t` for an
    // arbitrary `t`, the payload discarded (§5.1). A payload whose computation
    // faults must therefore surface as a run error, in BOTH evaluation modes.
    let decls = "";
    let expr = "sine 440.0 0.5 0.0";
    for mode in [Mode::Strict, Mode::Complete] {
        let ir =
            compile_eval::<f32, 256>(decls, expr, mode).expect("lowering does not resolve names");
        // An EMPTY registry (not a missing one) is what exercises the runtime
        // latch: with no registry at all `seat` rejects the program before the
        // run, which is a different, already-covered surface.
        let mut world = WorldState::<f32, 256>::new(WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        });
        let err = rill_lang::test_eval(&ir, &mut world)
            .expect_err("an unregistered built-in must be a run error, not a panic");
        let message = err.to_string();
        assert!(
            message.contains("foreign built-in 'sine' is not registered"),
            "({mode:?}) expected the unregistered-built-in message, got: {message}"
        );
    }
}

#[test]
fn a_faulted_io_payload_reports_the_latch_instead_of_aborting_the_run() {
    // The same fault reached as `main`'s payload, i.e. through the production
    // `compile`/`run` entry. `run_main_io` forces the payload; before the fix
    // that force hit the env-split assertion and panicked in debug builds.
    let src = "main = do { write (Just \"a\") stdout; return (sine 440.0 0.5 0.0) };";
    let mut runner = rill_lang::ProgramRunner::<f32, 256>::from_source(
        src,
        rill_lang::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");
    let err = runner
        .run()
        .expect_err("an unregistered built-in must be a run error, not a panic");
    let message = err.to_string();
    assert!(
        message.contains("foreign built-in 'sine' is not registered"),
        "expected the unregistered-built-in message, got: {message}"
    );
}

#[test]
fn copy_buffer_is_false_and_writes_nothing_for_a_scalar_result() {
    // A `Double` run result is not a whole-buffer value: `copy_buffer` reports
    // `false` and leaves the destination untouched (the caller distinguishes
    // "scalar result" from "zero-filled block").
    let ir = compile_eval::<f32, 256>("", "1.0 + 2.0", Mode::Strict).expect("compile");
    let mut world = WorldState::<f32, 256>::new(WorldConfig::default());
    rill_lang::test_eval(&ir, &mut world).expect("eval");

    let r = world.result().expect("the run must produce a result");
    // `data Double = D# Double#`: the payload is one projection down.
    let got = world.arena().get(r).expect("live result");
    let payload = match got {
        Value::Sum(_, fields) => fields.first().and_then(|p| world.arena().get(*p)),
        _ => None,
    };
    assert_eq!(
        payload,
        Some(&Value::DoubleHash(3.0)),
        "the pinned result is a scalar, not a buffer"
    );

    let mut dst = [7.0f32; 4];
    assert!(
        !world.copy_buffer(r, &mut dst),
        "`copy_buffer` must report `false` for a non-buffer result"
    );
    assert_eq!(
        dst, [7.0f32; 4],
        "a rejected copy must not touch the destination"
    );
}
