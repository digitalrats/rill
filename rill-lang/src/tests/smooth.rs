//! `smooth` through the FFI path. The smoother takes its rate as an ARGUMENT
//! (`smooth x ms sr`), so the program below passes 48 kHz explicitly instead of
//! the interpreter reading a world rate.

#[path = "../tests/common/mod.rs"]
mod common;

use crate::ffi::ForeignRegistry;
use crate::program::WorldConfig;
use crate::register;
use crate::{compile_eval, mode::Mode, test_eval};
use common::*;

// Task 2 (single-run value surface): `smooth_ramps_toward_target_across_ticks`
// is permanently removed. Its core assertion was CROSS-TICK convergence — the
// output ramping toward the target from a zero initial state across two
// `run_value()` ticks. The single-run model evaluates the program exactly once,
// so no re-run surface exists to observe the ramp; the multi-tick behavior
// cannot be re-expressed on the new surface.
//
// What survives is a run check: `smooth (square ...) 5.0 48000.0` must still lower and
// resolve its foreign factory at the reference 48 kHz rate. Cross-tick `smooth`
// convergence behavior itself is covered by the algorithm's own unit tests
// (rill-digital-effects).
#[test]
fn smooth_compiles_with_square_input() {
    let mut ffi = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    let ir = compile_eval::<f32, 256>(
        "",
        "smooth (square 0.0 1.0 0.0) 5.0 48000.0",
        Mode::Realtime,
    )
    .expect("smooth over a square generator must compile");
    let mut world = WorldState::<f32, 256>::new(WorldConfig {
        ffi: Some(ffi),
        params: rill_core::Params::new(48_000.0),
        ..Default::default()
    });
    test_eval(&ir, &mut world).expect("smooth over a square generator must run");
    assert!(
        world.result().is_some(),
        "the run must capture the smoothed block"
    );
}
