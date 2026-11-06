//! Builtin wrapper structs for the rill-core-dsp generators and integrators.
//!
//! Moved from `rill-core-dsp/src/lang` (SP-3b Task 6): rill-core-dsp is a pure
//! algorithms library, so these adapt its `BasicOscillator`, `NoiseGenerator`,
//! and running-sum integrators to the DSL's built-in contract here in the
//! language crate.

use rill_core::math::Transcendental;
use rill_core::traits::algorithm::Algorithm;
use rill_core::traits::{ParameterWrite, ProcessResult};
use rill_core_dsp::generators::{BasicOscillator, Generator, NoiseGenerator};

use super::pv_f32;

/// A built-in wrapping a [`BasicOscillator`]: a 0-input signal generator
/// for the `sine`/`saw`/`square`/`triangle` builtins.
pub struct OscBuiltin<T: Transcendental> {
    /// The wrapped oscillator algorithm.
    pub osc: BasicOscillator<T>,
}

impl<T: Transcendental> Algorithm<T> for OscBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        self.osc.process(input, output)
    }
    fn init(&mut self, sr: f32) {
        Algorithm::init(&mut self.osc, sr);
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.osc);
    }
}

impl<T: Transcendental> ParameterWrite for OscBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        match name {
            "freq" => self.osc.set_frequency(pv_f32(&value)),
            "amp" => self.osc.set_amplitude(T::from_f32(pv_f32(&value))),
            "phase" => self.osc.set_phase(T::from_f32(pv_f32(&value))),
            _ => return Err(unknown_param("sine", name)),
        }
        Ok(())
    }
}

/// A built-in wrapping a [`NoiseGenerator`]: the 0-input `noise` builtin.
pub struct NoiseGenBuiltin<T: Transcendental> {
    /// The wrapped noise generator algorithm.
    pub gen: NoiseGenerator<T>,
}

impl<T: Transcendental> Algorithm<T> for NoiseGenBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        self.gen.process(input, output)
    }
    fn init(&mut self, sr: f32) {
        Algorithm::init(&mut self.gen, sr);
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.gen);
    }
}

impl<T: Transcendental> ParameterWrite for NoiseGenBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        // The COLOUR is the built-in's identity (`noise`/`noise_pink`/
        // `noise_brown`), so `amp` is the only parameter.
        match name {
            "amp" => {
                self.gen.set_amplitude(T::from_f32(pv_f32(&value)));
                Ok(())
            }
            _ => Err(unknown_param("noise", name)),
        }
    }
}

/// Running-sum integrator: `out[n] = x[n] + out[n-1]`.
pub struct IntegratorBuiltin<T: Transcendental> {
    state: T,
}

impl<T: Transcendental> IntegratorBuiltin<T> {
    /// A fresh integrator with a zero running sum.
    pub fn new() -> Self {
        Self { state: T::ZERO }
    }
}

impl<T: Transcendental> Default for IntegratorBuiltin<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Transcendental> Algorithm<T> for IntegratorBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        match input {
            Some(inp) => {
                let n = inp.len().min(output.len());
                for (o, &x) in output[..n].iter_mut().zip(inp[..n].iter()) {
                    self.state += x;
                    *o = self.state;
                }
                output[n..].fill(T::ZERO);
            }
            None => output.fill(T::ZERO),
        }
        Ok(())
    }
    fn reset(&mut self) {
        self.state = T::ZERO;
    }
}

impl<T: Transcendental> ParameterWrite for IntegratorBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        _value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        // A running sum has no controls; the catalog declares none.
        Err(unknown_param("integrator", name))
    }
}

/// Leaky integrator: `out[n] = x[n] + coeff * out[n-1]`.
pub struct LeakyIntegratorBuiltin<T: Transcendental> {
    state: T,
    coeff: T,
}

impl<T: Transcendental> LeakyIntegratorBuiltin<T> {
    /// A leaky integrator with the given leak coefficient and a zero state.
    pub fn new(coeff: T) -> Self {
        Self {
            state: T::ZERO,
            coeff,
        }
    }
}

impl<T: Transcendental> Algorithm<T> for LeakyIntegratorBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        match input {
            Some(inp) => {
                let n = inp.len().min(output.len());
                for (o, &x) in output[..n].iter_mut().zip(inp[..n].iter()) {
                    self.state = x + self.coeff * self.state;
                    *o = self.state;
                }
                output[n..].fill(T::ZERO);
            }
            None => output.fill(T::ZERO),
        }
        Ok(())
    }
    fn reset(&mut self) {
        self.state = T::ZERO;
    }
}

impl<T: Transcendental> ParameterWrite for LeakyIntegratorBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        match name {
            "coeff" => {
                self.coeff = T::from_f32(pv_f32(&value));
                Ok(())
            }
            _ => Err(unknown_param("leaky_integrator", name)),
        }
    }
}

/// A refusal that names both the built-in and the parameter, so a misnamed
/// write is loud at the boundary instead of silently doing nothing.
fn unknown_param(builtin: &str, name: &str) -> rill_core::traits::ProcessError {
    rill_core::traits::ProcessError::parameter(format!(
        "`{name}` is not a parameter of `{builtin}`"
    ))
}
