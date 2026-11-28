//! A built-in's declared scalar names must be the names its implementation
//! actually applies, and every declared scalar must move the output.
//!
//! Measured on the tree before this file existed:
//!
//! | program | result |
//! |---|---|
//! | `lowpass 1000.0 0.7 (square …)` | `0.0046, 0.0221, …` |
//! | `biquad  1000.0 0.7 6.0 (square …)` | `0.0, 0.0, 0.0, 0.0` |
//! | `peak/notch/bandpass/lowshelf/highshelf` | `0.0, 0.0, 0.0, 0.0` |
//!
//! `biquad` had lost a scalar slot when its filter TYPE became a name (the six
//! variants `biquad`/`bandpass`/`notch`/`peak`/`lowshelf`/`highshelf` each own a
//! type), but `GeneralBiquadBuiltin::set_param` still read slot 0 as the type.
//! Every one of the six therefore fed its CUTOFF to the type selector and never
//! applied a cutoff at all — silence, or NaN for a cutoff outside `0..=6`.
//!
//! The end-to-end test that existed (`biquad_ffi_end_to_end`) called `lowpass`,
//! not `biquad`, so it never exercised the shifted path.

#[path = "../tests/common/mod.rs"]
mod common;
use crate::{ffi::ForeignRegistry, register};
use common::*;

fn ffi() -> ForeignRegistry<f32> {
    let mut f = ForeignRegistry::<f32>::new();
    register::register_foreign_generators(&mut f);
    register::register_foreign_filters(&mut f);
    register::register_foreign_digital_effects(&mut f);
    register::register_foreign_eq(&mut f);
    f
}

fn buffer(src: &str) -> Vec<f32> {
    let (decls, expr) = src
        .rsplit_once("main = ")
        .expect("the source must bind `main`");
    let expr = expr.trim().trim_end_matches(';');
    let prog = eval_with(decls, expr, ffi()).expect("the program must compile");
    let r = prog.result().expect("whole-buffer result expected");
    let mut out = [0.0f32; 256];
    assert!(prog.copy_buffer(r, &mut out), "the result must be a buffer");
    out.to_vec()
}

/// Every filter variant whose type is fixed by its NAME must produce the same
/// output as the general `biquad` with that type — and that output must be a
/// filtered step, not silence.
#[test]
fn a_named_filter_variant_applies_its_cutoff() {
    // `biquad` IS the lowpass variant by identity, so the preset `lowpass` is
    // the reference: same type, same cutoff/q, so bit-identical output.
    let reference = buffer("main = lowpass 1000.0 0.7 (square 0.0 1.0 0.0);");
    assert!(
        reference.iter().any(|s| *s != 0.0),
        "the reference lowpass must not be silent"
    );

    let general = buffer("main = biquad 1000.0 0.7 0.0 (square 0.0 1.0 0.0);");
    assert_eq!(
        general, reference,
        "`biquad` is the lowpass variant by identity, so `biquad cutoff q 0.0` \
         must match `lowpass cutoff q` bit for bit"
    );

    // The other five variants each own a different type, so each must differ
    // from the lowpass result — that is what proves the type still comes from
    // the NAME rather than from a parameter slot.
    for name in ["bandpass", "notch", "peak", "lowshelf", "highshelf"] {
        let out = buffer(&format!(
            "main = {name} 1000.0 0.7 6.0 (square 0.0 1.0 0.0);"
        ));
        assert!(
            out.iter().any(|s| *s != 0.0),
            "`{name}` must produce signal, got silence"
        );
        assert!(
            out.iter().all(|s| s.is_finite()),
            "`{name}` must be finite, got {out:?}"
        );
        assert_ne!(
            out, reference,
            "`{name}` owns a different filter type than lowpass, so its output \
             must differ — identical output means the type came from a \
             parameter slot instead of the name"
        );
    }
}

/// The `cutoff` scalar must be slot 0 for every biquad variant, so two cutoffs
/// give two different outputs. This is what the shifted version got wrong: it
/// read slot 0 as a TYPE, so all cutoffs landed on `_ => LowPass`.
#[test]
fn the_cutoff_scalar_is_applied() {
    let low = buffer("main = biquad 200.0 0.7 0.0 (square 0.0 1.0 0.0);");
    let high = buffer("main = biquad 8000.0 0.7 0.0 (square 0.0 1.0 0.0);");
    assert_ne!(
        low, high,
        "cutoff must change the output; identical output means it never reached \
         the filter"
    );
    assert!(
        low.iter().all(|s| s.is_finite()) && high.iter().all(|s| s.is_finite()),
        "a cutoff outside the filter-type range must not produce NaN"
    );
}

/// `gain_db` is slot 2 of the general biquad shape.
#[test]
fn the_gain_scalar_is_applied() {
    let flat = buffer("main = peak 1000.0 0.7 0.0 (square 0.0 1.0 0.0);");
    let boosted = buffer("main = peak 1000.0 0.7 12.0 (square 0.0 1.0 0.0);");
    assert_ne!(flat, boosted, "gain_db must change a peak filter's output");
}

/// Every declared scalar of an EFFECT must move the output. `delay` declares
/// (time, feedback, mix) and all three are applied through `set_param`.
#[test]
fn a_declared_effect_scalar_is_not_a_phantom() {
    let dry = buffer("main = delay 0.005 0.0 0.0 (square 0.0 1.0 0.0);");
    let wet = buffer("main = delay 0.005 0.0 1.0 (square 0.0 1.0 0.0);");
    assert_ne!(dry, wet, "`mix` must change a delay's output");

    let quiet = buffer("main = distortion 1.0 0.0 (square 0.0 1.0 0.0);");
    let loud = buffer("main = distortion 1.0 2.0 (square 0.0 1.0 0.0);");
    assert_ne!(quiet, loud, "`gain` must change a distortion's output");
}

/// A first-order filter has ONE control. `onepole` used to declare a second
/// scalar, `q`, which reached `Filter::set_q` — but `OnePole` reads only
/// `params.cutoff` and `params.filter_type`, so the slot was a PHANTOM:
/// declared, addressable, and unable to change the output. Measured then:
/// `onepole 1000.0 0.1` and `onepole 1000.0 20.0` produced BIT-IDENTICAL
/// buffers, while `lowpass`/`moog` over the same pair both differed.
///
/// The slot was removed rather than given a meaning. The established rule is
/// that a VARIANT is the built-in's NAME, not a parameter (`lowpass`/`highpass`
/// are already two names), so a filter type cannot legitimately occupy a
/// scalar slot either.
#[test]
fn onepole_takes_only_a_cutoff() {
    // One scalar is the whole signature: this must compile and run.
    let out = buffer("main = onepole 1000.0 (square 0.0 1.0 0.0);");
    assert!(
        out.iter().any(|s| *s != 0.0),
        "`onepole cutoff` must produce signal"
    );

    // A second scalar must be an ARITY error, not a silently ignored value.
    let src = "main = onepole 1000.0 0.7 (square 0.0 1.0 0.0);";
    let (decls, expr) = src.rsplit_once("main = ").unwrap();
    let expr = expr.trim().trim_end_matches(';');
    assert!(
        eval_with(decls, expr, ffi()).is_err(),
        "`onepole` has one control (cutoff); a second scalar must be rejected, \
         not accepted and discarded"
    );
}

/// The cutoff is the only control, so it must be the thing that moves.
#[test]
fn the_onepole_cutoff_is_applied() {
    let low = buffer("main = onepole 200.0 (square 0.0 1.0 0.0);");
    let high = buffer("main = onepole 8000.0 (square 0.0 1.0 0.0);");
    assert_ne!(low, high, "cutoff must change a one-pole filter's output");
}
