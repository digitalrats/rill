//! The catalog's scalar-name table must name what the implementation applies.
//!
//! A name is not decoration: when a built-in's scalars are addressed by name
//! (the direction the retired positional `set_param` was replaced by),
//! the table IS the addressing scheme. Measured on the tree before this file:
//!
//! - `delay` declared its third scalar as `dry_wet`, while the algorithm stores
//!   `mix` and exposes `set_mix`.
//! - `limiter` declared its second scalar as `ratio`, a control the limiter
//!   does not have at all — it has attack/release, and the implementation calls
//!   `set_release`. `ratio` belongs to `spectralgate`, a different algorithm.
//!
//! Both names were wrong in the same direction: the table had been copied from
//! a legacy registration and never checked against the setters.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::register;
use crate::types::ffi::foreign_param_names;
use common::*;

#[test]
fn delay_names_its_third_scalar_mix() {
    // `Delay` stores `mix` and its setter is `set_mix` (see
    // `rill-digital-effects/src/delay.rs`); `register.rs` calls `set_mix` for
    // slot 2. The declared name must be the stored one.
    assert_eq!(
        foreign_param_names("delay"),
        vec!["time", "feedback", "mix"],
        "`delay` addresses its third scalar through the `mix` setter"
    );
}

#[test]
fn limiter_names_its_second_scalar_release() {
    // `Limiter` has threshold/attack/release/lookahead — there is no `ratio`
    // method on it. `register.rs` calls `set_release` for slot 1.
    assert_eq!(
        foreign_param_names("limiter"),
        vec!["threshold", "release"],
        "`limiter` addresses its second scalar through the `set_release` setter"
    );
}

/// The names must not describe a control the algorithm does not have. A
/// `ratio` on the limiter would be a phantom slot — the class of defect this
/// whole file exists to catch.
#[test]
fn limiter_has_no_ratio() {
    assert!(
        !foreign_param_names("limiter").iter().any(|n| n == "ratio"),
        "a limiter compresses by threshold/release, not by a `ratio` (that is \
         a gate's control, `spectralgate`)"
    );
}

/// Every declared name of a built-in whose scalars all reach a setter must be
/// distinct — a duplicated name would make one slot unaddressable by name.
#[test]
fn declared_names_are_distinct() {
    for name in [
        "sine",
        "saw",
        "square",
        "triangle",
        "noise",
        "noise_pink",
        "noise_brown",
        "onepole",
        "moog",
        "lowpass",
        "highpass",
        "biquad",
        "bandpass",
        "notch",
        "peak",
        "lowshelf",
        "highshelf",
        "delay",
        "distortion",
        "limiter",
        "graphic_eq",
        "spectralgate",
        "spectraldelay",
        "convolver",
        "analog_moog",
    ] {
        let names = foreign_param_names(name);
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            names.len(),
            "`{name}` declares a duplicate scalar name: {names:?}"
        );
    }
}

/// A declared name must be ACCEPTED by the implementation. This is the defect
/// class the retired positional `set_param` produced: a slot could drift out of
/// step with what the algorithm does, and nothing noticed. A name the algorithm
/// does not answer to is refused, so the check is a single write per name.
#[test]
fn every_declared_scalar_name_is_accepted_by_its_implementation() {
    // A fresh value per write: `ParamValue` is not `Copy`.
    let sample = || rill_core::traits::ParamValue::Float(1.0);

    // Each entry is a program whose builtin is reachable at a known name; the
    // underlying registry is asked directly, which is exactly the path a
    // `?param` driver takes.
    let mut ffi = crate::ffi::ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut ffi);
    register::register_foreign_filters(&mut ffi);
    register::register_foreign_digital_effects(&mut ffi);
    register::register_foreign_eq(&mut ffi);

    for name in [
        "sine",
        "saw",
        "square",
        "triangle",
        "noise",
        "noise_pink",
        "noise_brown",
        "leaky_integrator",
        "onepole",
        "moog",
        "lowpass",
        "highpass",
        "biquad",
        "bandpass",
        "notch",
        "peak",
        "lowshelf",
        "highshelf",
        "delay",
        "distortion",
        "limiter",
        "graphic_eq",
    ] {
        let mut built = ffi
            .instantiate(name, 44_100.0)
            .unwrap_or_else(|| panic!("`{name}` has no factory"));
        for param in foreign_param_names(name) {
            built.write_parameter(&param, sample()).unwrap_or_else(|e| {
                panic!("`{name}` declares `{param}` but its implementation refused it: {e}")
            });
        }
        assert!(
            built
                .write_parameter("definitely_not_a_parameter", sample())
                .is_err(),
            "`{name}` must refuse an undeclared name, so a typo is loud"
        );
    }
}
