//! FFT language builtins — spectral gate, spectral delay, and convolver.
#![cfg(feature = "lang")]
use rill_core::math::Transcendental;
use rill_core::traits::algorithm::Algorithm;
use rill_core::traits::{ParamValue, ParameterWrite, ProcessResult};

fn pv_f32(v: &ParamValue) -> f32 {
    match v {
        ParamValue::Float(f) => *f,
        ParamValue::Int(i) => *i as f32,
        _ => 0.0,
    }
}

struct SpectralGateBuiltin<T: Transcendental> {
    inner: crate::effects::spectral_gate::SpectralGate<T, 64>,
}

impl<T: Transcendental> Algorithm<T> for SpectralGateBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        Algorithm::process(&mut self.inner, input, output)
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.inner);
    }
}

impl<T: Transcendental> ParameterWrite for SpectralGateBuiltin<T> {
    fn write_parameter(&mut self, name: &str, value: ParamValue) -> ProcessResult<()> {
        match name {
            "threshold" => self.inner.set_threshold(T::from_f32(pv_f32(&value))),
            "ratio" => self.inner.set_ratio(pv_f32(&value)),
            _ => return Err(unknown("spectralgate", name)),
        }
        Ok(())
    }
}

struct SpectralDelayBuiltin<T: Transcendental> {
    inner: crate::effects::spectral_delay::SpectralDelay<T, 64, 16>,
}

impl<T: Transcendental> Algorithm<T> for SpectralDelayBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        Algorithm::process(&mut self.inner, input, output)
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.inner);
    }
}

impl<T: Transcendental> ParameterWrite for SpectralDelayBuiltin<T> {
    fn write_parameter(&mut self, name: &str, value: ParamValue) -> ProcessResult<()> {
        match name {
            "mix" => self.inner.set_mix(pv_f32(&value)),
            "feedback" => self.inner.set_feedback(pv_f32(&value)),
            _ => return Err(unknown("spectraldelay", name)),
        }
        Ok(())
    }
}

struct ConvolverBuiltin<T: Transcendental> {
    inner: crate::partitioned_conv::PartitionedConvolver<T, 64>,
    ir_gain: f32,
    mix: f32,
}

impl<T: Transcendental> Algorithm<T> for ConvolverBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        match input {
            Some(inp) => {
                self.inner.process(inp, output);
                let gain = T::from_f32(self.ir_gain);
                let mix_gain = T::from_f32(self.mix);
                let dry_gain = T::ONE - mix_gain;
                for i in 0..output.len() {
                    output[i] = inp[i] * dry_gain + output[i] * gain * mix_gain;
                }
                Ok(())
            }
            None => {
                output.fill(T::ZERO);
                Ok(())
            }
        }
    }
    fn reset(&mut self) {}
}

impl<T: Transcendental> ParameterWrite for ConvolverBuiltin<T> {
    fn write_parameter(&mut self, name: &str, value: ParamValue) -> ProcessResult<()> {
        let v = value.as_f32().unwrap_or(0.0);
        match name {
            "ir_gain" => self.ir_gain = v.clamp(0.0, 4.0),
            "mix" => self.mix = v.clamp(0.0, 1.0),
            _ => return Err(unknown("convolver", name)),
        }
        Ok(())
    }
}

/// Register the FFT builtins (spectralgate/spectraldelay/convolver) as FFI
/// factories. Call this on the `ForeignRegistry` you pass to `compile`.
pub fn register_foreign_fft<T: Transcendental + 'static>(
    ffi: &mut rill_lang::ffi::ForeignRegistry<T>,
) {
    ffi.register_block("spectralgate", |p: &[f64], _sr: f32, _alloc| {
        let mut gate = crate::effects::spectral_gate::SpectralGate::<T, 64>::new();
        gate.set_threshold(T::from_f64(p[0]));
        gate.set_ratio(p[1] as f32);
        Box::new(SpectralGateBuiltin { inner: gate })
    });
    ffi.register_block("spectraldelay", |p: &[f64], _sr: f32, _alloc| {
        let mut delay = crate::effects::spectral_delay::SpectralDelay::<T, 64, 16>::new();
        delay.set_mix(p[0] as f32);
        delay.set_feedback(p[1] as f32);
        Box::new(SpectralDelayBuiltin { inner: delay })
    });
    ffi.register_block("convolver", |p: &[f64], _sr: f32, _alloc| {
        let ir_gain = p[0] as f32;
        let mix = p[1] as f32;
        let conv = crate::partitioned_conv::PartitionedConvolver::<T, 64>::new(4096);
        Box::new(ConvolverBuiltin {
            inner: conv,
            ir_gain,
            mix,
        })
    });
}

/// A refusal that names both the built-in and the parameter, so a misnamed
/// write is loud at the boundary instead of silently doing nothing.
fn unknown(builtin: &str, name: &str) -> rill_core::traits::ProcessError {
    rill_core::traits::ProcessError::parameter(format!(
        "`{name}` is not a parameter of `{builtin}`"
    ))
}
