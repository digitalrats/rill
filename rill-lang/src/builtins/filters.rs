//! Builtin wrapper structs for the rill-core-dsp filters.
//!
//! Moved from `rill-core-dsp/src/lang` (SP-3b Task 6, ahead of Task 8): these
//! adapt `Biquad`, `OnePole`, and `MoogLadder` to the DSL's built-in
//! contract: `Algorithm<T>` + named `ParameterWrite`. `lowpass`/`highpass` are `biquad` with a preset filter type.

use rill_core::math::Transcendental;
use rill_core::traits::algorithm::Algorithm;
use rill_core::traits::{ParameterWrite, ProcessResult};
use rill_core_dsp::filters::{Biquad, Filter, MoogLadder, OnePole};

use super::pv_f32;

/// A built-in wrapping a [`Biquad`] preset to one filter type.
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

impl<T: Transcendental> ParameterWrite for BiquadBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        match name {
            "cutoff" => Filter::set_cutoff(&mut self.inner, pv_f32(&value)),
            "q" => Filter::set_q(&mut self.inner, pv_f32(&value)),
            _ => return Err(unknown_param("lowpass", name)),
        }
        Ok(())
    }
}

/// A built-in wrapping a [`Biquad`] whose filter TYPE is its identity.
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

impl<T: Transcendental> ParameterWrite for GeneralBiquadBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        // The filter TYPE is the built-in's identity, fixed by the factory, so
        // it is not a parameter and no name selects it. The three names are the
        // three controls the machine has.
        match name {
            "cutoff" => Filter::set_cutoff(&mut self.inner, pv_f32(&value)),
            "q" => Filter::set_q(&mut self.inner, pv_f32(&value)),
            "gain_db" => Filter::set_gain_db(&mut self.inner, pv_f32(&value)),
            _ => return Err(unknown_param("biquad", name)),
        }
        Ok(())
    }
}

/// A built-in wrapping a [`OnePole`]: the `onepole` lowpass filter.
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

impl<T: Transcendental> ParameterWrite for OnePoleBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        // A one-pole filter has ONE control: its cutoff. It used to declare a
        // `q`, but `OnePole` never consults `params.q` — a first-order filter
        // has no quality factor — so that slot was a PHANTOM: declared,
        // addressable, and unable to change the output (measured: `q = 0.1` and
        // `q = 20` gave bit-identical buffers).
        match name {
            "cutoff" => {
                Filter::set_cutoff(&mut self.inner, pv_f32(&value));
                Ok(())
            }
            _ => Err(unknown_param("onepole", name)),
        }
    }
}

/// A built-in wrapping a [`MoogLadder`]: the `moog` filter.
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

impl<T: Transcendental> ParameterWrite for MoogBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        match name {
            "cutoff" => self.inner.set_cutoff(pv_f32(&value)),
            "resonance" => self.inner.set_resonance(pv_f32(&value)),
            _ => return Err(unknown_param("moog", name)),
        }
        Ok(())
    }
}

/// A refusal that names both the built-in and the parameter, so a misnamed
/// write is loud at the boundary instead of silently doing nothing.
fn unknown_param(builtin: &str, name: &str) -> rill_core::traits::ProcessError {
    rill_core::traits::ProcessError::parameter(format!(
        "`{name}` is not a parameter of `{builtin}`"
    ))
}
