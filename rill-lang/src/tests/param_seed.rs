//! Task 3: the world's parameter store is addressed **by name**.
//!
//! `world.params` is a [`rill_core::Params`] and every declared `?name` lives in
//! `Params::parameters`. Seating a world seeds the declared parameter
//! **defaults** only where the caller has not already supplied a value, so a
//! pre-seeded world survives the seat (initial-state injection).
//!
//! `smooth` takes its time constant AND its rate as ARGUMENTS
//! (`smooth x ms sr`), so the coefficient is neither baked into the IR nor read
//! from ambient world state: the parity test pins the emitted sequence against
//! the formula (`a = 1 - exp(-1/max((ms/1000)·sr, 0))`), and a non-positive rate
//! must degenerate to identity (no NaN, no infinities). The rate is a plain
//! number at the call site — these tests never read it from world state.
//!
//! The IR is built through the public pipeline stages (`lexer` → `parser` →
//! `types::infer` → `reduce` → `lower`) because the crate-private
//! `compile_to_ir_entry` helper is not reachable from an integration test; this
//! is the same sequence used by `tests/world_seat.rs`.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::arena::Value32 as Value;
use crate::ffi::ForeignRegistry;
use crate::mode::Mode;
use crate::program::WorldConfig;
use crate::register;
use crate::{compile_eval, test_eval, Ir};
use common::*;
use rill_core::traits::ParamValue;

/// Block size used by every test (matches the crate default).
const BUF: usize = 256;

/// Compile `src` to an `Ir` with entry `"main"` (the `world_seat` pipeline).
fn compile_ir(src: &str) -> Ir {
    // A LIBRARY module, so `main = <scalar>` is an ordinary binding: a
    // headerless file IS `module Main` (Haskell 2010 §5.1), whose `main` owes
    // `IO t` and would stop at the entry contract before the behaviour these
    // tests measure.
    let src = format!("module Test where\n{src}");
    let tokens = crate::lexer::tokenize(&src).expect("lex");
    let mut program = crate::parser::parse(&tokens, src.as_bytes()).expect("parse");
    // A catalog name in a fixture states its dependency here (§5.3); `Rill` is
    // an ordinary module, not an implicit one.
    crate::add_import(&mut program, crate::tests::CATALOG_MODULE);
    program.mode = Mode::Realtime;
    let mut typed = crate::types::infer::infer_module(&program, Mode::Realtime).expect("infer");
    typed.ast = crate::reduce::reduce_with_cafs_mode(
        &typed.ast,
        &typed.type_env,
        typed.module,
        &|n: &str| typed.type_env.is_caf(n, typed.module),
        typed.mode,
    );
    crate::lower::lower_with_cafs(&typed).expect("lower")
}

/// A world seated for `src` at `sample_rate`, with no built-ins registered.
fn seated_world(src: &str, sample_rate: f32) -> WorldState<f32, BUF> {
    let ir = compile_ir(src);
    let mut world = WorldState::<f32, BUF>::new(WorldConfig {
        ffi: Some(ForeignRegistry::<f32>::new()),
        params: rill_core::Params::new(sample_rate),
        ..Default::default()
    });
    world.seat(&ir).expect("seat");
    world
}

/// Evaluate `expr` once at `sample_rate` with the DSP generators registered.
fn eval_block(expr: &str, sample_rate: f32) -> WorldState<f32, BUF> {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    let ir = compile_eval::<f32, BUF>("", expr, Mode::Realtime)
        .unwrap_or_else(|e| panic!("`{expr}` must compile: {e}"));
    let mut world = WorldState::<f32, BUF>::new(WorldConfig {
        ffi: Some(ffi),
        params: rill_core::Params::new(sample_rate),
        ..Default::default()
    });
    test_eval(&ir, &mut world).unwrap_or_else(|e| panic!("`{expr}` must run: {e}"));
    world
}

/// Copy the run's whole-buffer result (a `Value::Buffer`) out of the world.
fn block_of(prog: &WorldState<f32, BUF>) -> Vec<f32> {
    let r = prog.result().expect("the run must produce a result");
    let mut out = vec![0.0f32; BUF];
    assert!(
        prog.copy_buffer(r, &mut out),
        "the result must be a whole-buffer value"
    );
    out
}

/// The `smooth` coefficient, computed with the same operation order the
/// runtime coefficient path uses (`a = 1 - exp(-1 / ((ms/1000) * sr))`).
fn runtime_coefficient(ms: f32, sample_rate: f32) -> f32 {
    let tau_ms = ms / 1000.0;
    let denominator = tau_ms * sample_rate;
    let inverse = -1.0f32 / denominator;
    1.0f32 - inverse.exp()
}

// ---------------------------------------------------------------------------
// Pre-seeding and absent-only seating (FU-3)
// ---------------------------------------------------------------------------

#[test]
fn a_param_preseeded_before_seat_survives_the_seat() {
    let ir = compile_ir("main = ?level * 1.0");
    let mut world = WorldState::<f32, BUF>::new(WorldConfig::default());

    world.set_param("level", ParamValue::Float(0.5));
    world.seat(&ir).expect("seat");

    assert_eq!(
        world.param("level"),
        Some(ParamValue::Float(0.5)),
        "the seat seeds declared defaults only where no value exists — a \
         pre-seeded parameter must survive (initial-state injection)"
    );
    assert_eq!(
        world.params_meta()[0].default,
        0.0,
        "the metadata still declares the IR default"
    );
}

#[test]
fn world_config_params_survive_the_seat() {
    let ir = compile_ir("main = ?level * 1.0");
    let config = WorldConfig::<f32> {
        params: rill_core::Params::new(48_000.0).with("level", ParamValue::Float(0.25)),
        ..Default::default()
    };
    let mut world = WorldState::<f32, BUF>::new(config);

    world.seat(&ir).expect("seat");

    assert_eq!(
        world.param("level"),
        Some(ParamValue::Float(0.25)),
        "WorldConfig::params is an initial-state seed and must survive seating"
    );
    assert_eq!(
        world.params.sample_rate, 48_000.0,
        "the sample rate is part of the world's initial state, supplied by config"
    );
}

#[test]
fn a_declared_param_without_a_preseed_takes_its_default() {
    let world = seated_world("main = ?level * 1.0", 44_100.0);

    assert_eq!(
        world.param("level"),
        Some(ParamValue::Float(0.0)),
        "an absent parameter is seeded from the IR default"
    );
    assert_eq!(
        world.param("never_declared"),
        None,
        "an undeclared name is simply absent from the store"
    );
}

// ---------------------------------------------------------------------------
// A declared parameter is seeded from its default, absent-only
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// `smooth` takes its rate as an ARGUMENT and computes the coefficient at run time
// ---------------------------------------------------------------------------

#[test]
fn smooth_matches_the_old_baked_coefficient_at_48k() {
    // A square at 0 Hz holds a constant +1.0 across the block, so the seeded
    // input is a known fixed waveform.
    let input = block_of(&eval_block("square 0.0 1.0 0.0", 48_000.0));
    assert_eq!(input[0], 1.0, "the seeded square is a constant +1.0 block");
    let got = block_of(&eval_block(
        "smooth (square 0.0 1.0 0.0) 5.0 48000.0",
        48_000.0,
    ));

    // `smooth` is a ONE-POLE filter along the block: the accumulator starts at
    // zero and carries from sample to sample, so
    //
    //     y[0] = a·x[0]
    //     y[i] = y[i-1] + a·(x[i] - y[i-1])
    //
    // The accumulator lives in the instruction's loop — NOT in the world — so the
    // run is idempotent. Replay the recurrence with the runtime coefficient (same
    // operation order) and require exact sample equality.
    let a = runtime_coefficient(5.0, 48_000.0);
    let mut prev = 0.0f32;
    for (i, &x) in input.iter().enumerate() {
        prev = prev + a * (x - prev);
        assert_eq!(
            got[i], prev,
            "sample {i}: `smooth` must apply `y = prev + a·(x - prev)` carrying \
             `prev` ACROSS the block (x = {x})"
        );
    }

    // The first sample therefore sees a zero accumulator: it is the coefficient
    // applied once, and every later sample continues from it. The constant input
    // makes that growth visible: sample 1 is very nearly twice sample 0.
    let baked = (1.0 - (-1.0f64 / ((5.0f64 / 1000.0) * 48_000.0)).exp()) as f32;
    let measured = got[0] / input[0];
    assert!(
        (measured - baked).abs() < 1e-6,
        "runtime coefficient {measured:e} must match {baked:e}"
    );
    assert!(
        got[1] > got[0],
        "a CONSTANT input must climb from a zero accumulator: {got:?}"
    );
    assert!(got.iter().all(|v| v.is_finite()));
}

#[test]
fn smooth_with_a_zero_sample_rate_is_identity() {
    // `sample_rate = 0.0` (the default world rate) must degenerate to
    // `a = 1.0` — identity — instead of dividing by zero into NaN/inf.
    // (A zero-rate square oscillator still yields a finite block, so the
    // comparison pins the OPERATOR's behavior, not the generator's.)
    let input = block_of(&eval_block("square 0.0 1.0 0.0", 0.0));
    let got = block_of(&eval_block("smooth (square 0.0 1.0 0.0) 5.0 0.0", 0.0));

    assert!(got.iter().all(|v| v.is_finite()), "no NaN/inf may escape");
    assert_eq!(
        got, input,
        "a zero-rate world makes the smoother the identity (`a = 1.0`)"
    );
}

#[test]
fn smooth_with_a_negative_sample_rate_is_identity() {
    // `sr < 0` must hit the same `sr <= 0` identity guard as `sr == 0`. Without
    // it the denominator goes negative, `-1/den` becomes positive,
    // `exp(+240)` overflows to `+inf` and `a = 1 - inf = -inf`, so the smoother
    // would emit non-finite output. The guard is clamped in the emitted
    // sequence: `max((ms/1000)·sr, 0)`, which degenerates both cases to `a = 1`.
    let input = block_of(&eval_block("square 0.0 1.0 0.0", -48_000.0));
    let got = block_of(&eval_block(
        "smooth (square 0.0 1.0 0.0) 5.0 (-48000.0)",
        -48_000.0,
    ));

    assert!(got.iter().all(|v| v.is_finite()), "no NaN/inf may escape");
    assert_eq!(
        got, input,
        "a negative-rate world makes the smoother the identity (`a = 1.0`)"
    );
}

// ---------------------------------------------------------------------------
// One world, several runs: params persist and re-reads observe the new value
// ---------------------------------------------------------------------------

#[test]
fn a_seated_world_observes_param_changes_between_runs() {
    let mut runner = crate::ProgramRunner::<f32, BUF>::from_source(
        r#"main = do { write (Just (show ?level)) stdout; return () };"#,
        crate::WorldConfig {
            ffi: Some(ForeignRegistry::new()),
            ..Default::default()
        },
    )
    .expect("compile");

    runner.run().expect("first run");
    runner
        .world_mut()
        .set_param("level", ParamValue::Float(0.5));
    runner.run().expect("second run");

    assert_eq!(
        runner.stdout(),
        ["0.0", "0.5"],
        "the second run of the SAME world must observe the value set between runs"
    );
}
