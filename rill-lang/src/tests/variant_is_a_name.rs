//! A VARIANT is the identity of a built-in, not a parameter.
//!
//! Measured, the tree expressed the same concept three ways: oscillators use
//! NAMES (`sine`/`saw`/`square`/`triangle`), filter presets use NAMES
//! (`lowpass`/`highpass`), but `biquad` and `noise` took the variant as a NUMBER
//! (`biquad 0.0 …` = lowpass, `noise 1.0 …` = pink). One concept, three
//! spellings — and the numeric form is what forces the variant into the
//! construction-time parameter list.
//!
//! These tests pin the name form. They also pin that the numeric spelling is
//! GONE, so the old shape cannot silently survive as an alias.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::{ffi::ForeignRegistry, register};
use common::*;

fn ffi() -> ForeignRegistry<f32> {
    let mut f = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut f);
    register::register_foreign_filters(&mut f);
    register::register_foreign_digital_effects(&mut f);
    f
}

#[test]
fn a_filter_variant_is_a_name() {
    // Each filter type is its own built-in, exactly like `lowpass`/`highpass`
    // already were.
    // `lowpass`/`highpass` take (cutoff, q); the other variants are the general
    // biquad shape (cutoff, q, gain_db).
    for (name, args) in [
        ("lowpass", "1000.0 0.7"),
        ("highpass", "1000.0 0.7"),
        ("bandpass", "1000.0 0.7 0.0"),
        ("notch", "1000.0 0.7 0.0"),
        ("peak", "1000.0 0.7 0.0"),
        ("lowshelf", "1000.0 0.7 0.0"),
        ("highshelf", "1000.0 0.7 0.0"),
    ] {
        let src = format!("main = {name} {args} (square 0.0 1.0 0.0);");
        let (decls, expr) = src.rsplit_once("main = ").unwrap();
        let expr = expr.trim().trim_end_matches(';');
        assert!(
            eval_with(decls, expr, ffi()).is_ok(),
            "`{name}` must be a built-in name"
        );
    }
}

#[test]
fn a_noise_colour_is_a_name() {
    for name in ["noise", "noise_pink", "noise_brown"] {
        let src = format!("main = {name} 0.5;");
        let (decls, expr) = src.rsplit_once("main = ").unwrap();
        let expr = expr.trim().trim_end_matches(';');
        assert!(
            eval_with(decls, expr, ffi()).is_ok(),
            "`{name}` must be a built-in name"
        );
    }
}

#[test]
fn the_old_numeric_variant_meaning_is_gone() {
    // `biquad 0.0 1000.0 0.7 0.0 x` used to mean "lowpass @ 1000 Hz, q 0.7".
    // `biquad` now takes (cutoff, q, gain_db, input), so that STRING is no
    // longer a call at all — passing four scalars is an arity error, which is
    // the point: the old spelling cannot silently keep its meaning.
    //
    // The four-argument form is rejected, while the three-argument one is an
    // ordinary call (with `cutoff = 0.0`, a legal if curious value) — so the
    // test asserts the SHAPE change, not that a number is refused.
    let src = "main = biquad 0.0 1000.0 0.7 0.0 (square 0.0 1.0 0.0);";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';');
    assert!(
        eval_with(decls, expr, ffi()).is_err(),
        "the old four-scalar shape must not type"
    );
}

#[test]
fn the_oscillator_naming_is_unchanged() {
    // The control: names were already the form for waveforms.
    for name in ["sine", "saw", "square", "triangle"] {
        let src = format!("main = {name} 440.0 0.5 0.0;");
        let (decls, expr) = src.rsplit_once("main = ").unwrap();
        let expr = expr.trim().trim_end_matches(';');
        assert!(
            eval_with(decls, expr, ffi()).is_ok(),
            "`{name}` must still work"
        );
    }
}
