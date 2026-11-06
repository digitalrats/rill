//! Builtin wrapper structs for the rill-core-dsp filters.
//!
//! Moved from `rill-core-dsp/src/lang` (SP-3b Task 6, ahead of Task 8): these
//! adapt `Biquad`, `OnePole`, and `MoogLadder` to the DSL's `BlockBuiltin`
//! contract. `lowpass`/`highpass` are `biquad` with a preset filter type.

use rill_core::math::Transcendental;
use rill_core::traits::algorithm::Algorithm;
use rill_core::traits::ProcessResult;
use rill_core_dsp::filters::{Biquad, Filter, MoogLadder, OnePole};

use super::pv_f32;
use crate::builtin::BlockBuiltin;

/// A `BlockBuiltin` wrapping a [`Biquad`] preset to one filter type.
pub struct BiquadBuiltin<T: Transcendental> {
    /// The wrapped biquad filter.
    pub inner: Biquad<T>,
}

impl<T: Transcendental> Algorithm<T> for BiquadBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        self.inner.process(input, output)
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.inner);
    }
    fn init(&mut self, sample_rate: f32) {
        Algorithm::init(&mut self.inner, sample_rate);
    }
    fn apply_command(&mut self, value: T) {
        Algorithm::apply_command(&mut self.inner, value);
    }
}

impl<T: Transcendental> BlockBuiltin<T> for BiquadBuiltin<T> {
    fn set_param(&mut self, index: usize, value: &rill_core::traits::ParamValue) {
        let v = pv_f32(value);
        match index {
            0 => Filter::set_cutoff(&mut self.inner, v),
            1 => Filter::set_q(&mut self.inner, v),
            _ => {}
        }
    }
}

/// A `BlockBuiltin` wrapping a [`Biquad`] whose filter TYPE is its identity.
///
/// `biquad`/`bandpass`/`notch`/`peak`/`lowshelf`/`highshelf` are six names for
/// the same machine; the factory picks the type. The scalars a caller supplies
/// are therefore `cutoff`, `q`, `gain_db` — the type occupies NO parameter slot.
pub struct GeneralBiquadBuiltin<T: Transcendental> {
    /// The wrapped biquad filter.
    pub inner: Biquad<T>,
}

impl<T: Transcendental> Algorithm<T> for GeneralBiquadBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        self.inner.process(input, output)
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.inner);
    }
    fn init(&mut self, sample_rate: f32) {
        Algorithm::init(&mut self.inner, sample_rate);
    }
    fn apply_command(&mut self, value: T) {
        Algorithm::apply_command(&mut self.inner, value);
    }
}

impl<T: Transcendental> BlockBuiltin<T> for GeneralBiquadBuiltin<T> {
    fn set_param(&mut self, index: usize, value: &rill_core::traits::ParamValue) {
        let v = pv_f32(value);
        // The filter TYPE is the built-in's identity (fixed by the factory), so
        // index 0 is `cutoff`. This used to start at 1 with the type in slot 0;
        // when the type became a name the declaration lost that slot and this
        // match was not renumbered, so every one of the six names read the
        // cutoff as its type and produced silence (measured: NaN for any cutoff
        // outside 0..=6, zeros otherwise).
        match index {
            0 => Filter::set_cutoff(&mut self.inner, v),
            1 => Filter::set_q(&mut self.inner, v),
            2 => Filter::set_gain_db(&mut self.inner, v),
            _ => {}
        }
    }
}

/// A `BlockBuiltin` wrapping a [`OnePole`]: the `onepole` lowpass filter.
pub struct OnePoleBuiltin<T: Transcendental> {
    /// The wrapped one-pole filter.
    pub inner: OnePole<T>,
}

impl<T: Transcendental> Algorithm<T> for OnePoleBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        Algorithm::process(&mut self.inner, input, output)
    }
    fn init(&mut self, sr: f32) {
        Algorithm::init(&mut self.inner, sr);
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.inner);
    }
}

impl<T: Transcendental> BlockBuiltin<T> for OnePoleBuiltin<T> {
    fn set_param(&mut self, index: usize, value: &rill_core::traits::ParamValue) {
        // A one-pole filter has ONE control: its cutoff. It used to read a
        // second slot as `q`, but `OnePole` never consults `params.q` — a
        // first-order filter has no quality factor — so that slot was a
        // PHANTOM: declared, addressable, and unable to change the output
        // (measured: `q = 0.1` and `q = 20` gave bit-identical buffers).
        if index == 0 {
            Filter::set_cutoff(&mut self.inner, pv_f32(value));
        }
    }
}

/// A `BlockBuiltin` wrapping a [`MoogLadder`]: the `moog` filter.
pub struct MoogBuiltin<T: Transcendental> {
    /// The wrapped Moog ladder filter.
    pub inner: MoogLadder<T>,
}

impl<T: Transcendental> Algorithm<T> for MoogBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        Algorithm::process(&mut self.inner, input, output)
    }
    fn init(&mut self, sr: f32) {
        Algorithm::init(&mut self.inner, sr);
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.inner);
    }
}

impl<T: Transcendental> BlockBuiltin<T> for MoogBuiltin<T> {
    fn set_param(&mut self, index: usize, value: &rill_core::traits::ParamValue) {
        let v = pv_f32(value);
        match index {
            0 => self.inner.set_cutoff(v),
            1 => self.inner.set_resonance(v),
            _ => {}
        }
    }
}
