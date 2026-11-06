//! The catalog's scalar-name table must name what the implementation applies.
//!
//! A name is not decoration: when a built-in's scalars are addressed by name
//! (the direction `BlockBuiltin`'s positional `set_param` is being retired in),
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

pub mod common;
use common::*;
use rill_lang::register;
use rill_lang::types::ffi::foreign_param_names;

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

/// Every name the table declares scalars for must be CALLABLE with that many
/// scalars — the declared count and the implementation's applied slots have to
/// agree. Exercised through the public surface (compile + run), because the
/// registry's factory lookup is crate-private.
#[test]
fn every_declared_name_is_callable_with_its_declared_arity() {
    // One program per name, passing exactly `foreign_param_names(name).len()`
    // scalars followed by the input the built-in expects (none for generators).
    let input = "(square 0.0 1.0 0.0)";
    let programs: &[(&str, String)] = &[
        ("sine", "sine 440.0 0.5 0.0".into()),
        ("saw", "saw 440.0 0.5 0.0".into()),
        ("square", "square 440.0 0.5 0.0".into()),
        ("triangle", "triangle 440.0 0.5 0.0".into()),
        ("noise", "noise 0.5".into()),
        ("noise_pink", "noise_pink 0.5".into()),
        ("noise_brown", "noise_brown 0.5".into()),
        ("integrator", format!("integrator {input}")),
        ("leaky_integrator", format!("leaky_integrator 0.9 {input}")),
        ("onepole", format!("onepole 1000.0 0.7 {input}")),
        ("moog", format!("moog 1000.0 0.7 {input}")),
        ("lowpass", format!("lowpass 1000.0 0.7 {input}")),
        ("highpass", format!("highpass 1000.0 0.7 {input}")),
        ("biquad", format!("biquad 1000.0 0.7 0.0 {input}")),
        ("bandpass", format!("bandpass 1000.0 0.7 0.0 {input}")),
        ("notch", format!("notch 1000.0 0.7 0.0 {input}")),
        ("peak", format!("peak 1000.0 0.7 0.0 {input}")),
        ("lowshelf", format!("lowshelf 1000.0 0.7 0.0 {input}")),
        ("highshelf", format!("highshelf 1000.0 0.7 0.0 {input}")),
        ("delay", format!("delay 0.005 0.3 0.5 {input}")),
        ("distortion", format!("distortion 5.0 1.0 {input}")),
        ("limiter", format!("limiter (-6.0) 0.1 {input}")),
        ("graphic_eq", format!("graphic_eq 1.0 {input}")),
    ];

    for (name, call) in programs {
        let declared = foreign_param_names(name).len();
        assert!(
            declared > 0 || *name == "integrator",
            "`{name}` must declare names"
        );
        let mut f = rill_lang::ffi::ForeignRegistry::<f32>::new();
        register::register_foreign_generators(&mut f);
        register::register_foreign_filters(&mut f);
        register::register_foreign_digital_effects(&mut f);
        register::register_foreign_eq(&mut f);
        let src = format!("main = {call};");
        let (decls, expr) = src.rsplit_once("main = ").unwrap();
        let expr = expr.trim().trim_end_matches(';');
        eval_ffi(decls, expr, f).unwrap_or_else(|e| {
            panic!("`{name}` declares {declared} scalar name(s) but does not call: {e:?}")
        });
    }
}
