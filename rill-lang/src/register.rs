//! Self-registration for the FFI factories of the DSP crates
//! (rill-digital-effects, rill-core-dsp).

#[cfg(any(feature = "dsp", feature = "model"))]
use rill_core::math::Transcendental;
#[cfg(any(feature = "dsp", feature = "model"))]
use rill_core::traits::{Algorithm, ParameterWrite, ProcessResult};

#[cfg(feature = "dsp")]
/// Read a numeric parameter as `f32`, treating a non-numeric write as zero.
fn pv(value: &rill_core::traits::ParamValue) -> f32 {
    match value {
        rill_core::traits::ParamValue::Float(f) => *f,
        rill_core::traits::ParamValue::Int(i) => *i as f32,
        _ => 0.0,
    }
}

#[cfg(feature = "dsp")]
/// A refusal that names both the built-in and the parameter, so a misnamed
/// write is loud at the boundary instead of silently doing nothing.
fn unknown(builtin: &str, name: &str) -> rill_core::traits::ProcessError {
    rill_core::traits::ProcessError::parameter(format!(
        "`{name}` is not a parameter of `{builtin}`"
    ))
}

// ============================================================================
// rill-digital-effects FFI factories (feature `dsp`)
// ============================================================================

/// Register the rill-digital-effects builtins (delay/distortion/limiter) as FFI
/// factories. The algorithms live in `rill-digital-effects` (a pure library,
/// no rill-lang dependency); rill-lang supplies the wrapper structs
/// implementing the built-in contract. Call this on the `ForeignRegistry` you hand to the
/// world (`WorldConfig::ffi`) before seating (or at any other FFI assembly point).
#[cfg(feature = "dsp")]
pub fn register_foreign_digital_effects<T: Transcendental + 'static>(
    ffi: &mut crate::ffi::ForeignRegistry<T>,
) {
    use rill_digital_effects::{Delay, Distortion, DistortionType, Limiter};

    struct DelayBuiltin<T: Transcendental>(Delay<T, 64>);
    impl<T: Transcendental> Algorithm<T> for DelayBuiltin<T> {
        fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
            Algorithm::process(&mut self.0, input, output)
        }
        fn reset(&mut self) {
            Algorithm::reset(&mut self.0);
        }
        fn init(&mut self, sample_rate: f32) {
            Algorithm::init(&mut self.0, sample_rate);
        }
    }
    impl<T: Transcendental> ParameterWrite for DelayBuiltin<T> {
        fn write_parameter(
            &mut self,
            name: &str,
            value: rill_core::traits::ParamValue,
        ) -> ProcessResult<()> {
            match name {
                "time" => self.0.set_delay_time(pv(&value)),
                "feedback" => self.0.set_feedback(pv(&value)),
                "mix" => self.0.set_mix(pv(&value)),
                _ => return Err(unknown("delay", name)),
            }
            Ok(())
        }
    }

    struct DistortionBuiltin<T: Transcendental>(Distortion<T, 64>);
    impl<T: Transcendental> Algorithm<T> for DistortionBuiltin<T> {
        fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
            Algorithm::process(&mut self.0, input, output)
        }
        fn reset(&mut self) {
            Algorithm::reset(&mut self.0);
        }
        fn init(&mut self, sample_rate: f32) {
            Algorithm::init(&mut self.0, sample_rate);
        }
    }
    impl<T: Transcendental> ParameterWrite for DistortionBuiltin<T> {
        fn write_parameter(
            &mut self,
            name: &str,
            value: rill_core::traits::ParamValue,
        ) -> ProcessResult<()> {
            match name {
                "drive" => self.0.set_drive(pv(&value)),
                "gain" => self.0.set_output_gain(pv(&value)),
                _ => return Err(unknown("distortion", name)),
            }
            Ok(())
        }
    }

    struct LimiterBuiltin<T: Transcendental>(Limiter<T, 64>);
    impl<T: Transcendental> Algorithm<T> for LimiterBuiltin<T> {
        fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
            match input {
                Some(inp) => self.0.process_block(inp, output),
                None => output.fill(T::ZERO),
            }
            Ok(())
        }
        fn reset(&mut self) {
            Algorithm::reset(&mut self.0);
        }
        fn init(&mut self, sample_rate: f32) {
            Algorithm::init(&mut self.0, sample_rate);
        }
    }
    impl<T: Transcendental> ParameterWrite for LimiterBuiltin<T> {
        fn write_parameter(
            &mut self,
            name: &str,
            value: rill_core::traits::ParamValue,
        ) -> ProcessResult<()> {
            match name {
                "threshold" => self.0.set_threshold(pv(&value)),
                "release" => self.0.set_release(pv(&value)),
                _ => return Err(unknown("limiter", name)),
            }
            Ok(())
        }
    }

    // Built in DEFAULT state; `set_param` applies time/feedback/mix,
    // drive/gain and threshold/release. Every setter recomputes only what the
    // parameter implies and leaves the effect's history alone.
    ffi.register_block("delay", move |_p: &[f64], sr: f32, _alloc| {
        let mut d = Delay::<T, 64>::new(sr);
        Algorithm::init(&mut d, sr);
        Box::new(DelayBuiltin(d))
    });
    ffi.register_block("distortion", move |_p: &[f64], sr: f32, _alloc| {
        let mut d = Distortion::<T, 64>::new();
        Algorithm::init(&mut d, sr);
        Box::new(DistortionBuiltin(d))
    });
    ffi.register_block("limiter", move |_p: &[f64], sr: f32, _alloc| {
        let mut l = Limiter::<T, 64>::new(sr, 0.9, 1.0, 0.05, 0.0);
        Algorithm::init(&mut l, sr);
        Box::new(LimiterBuiltin(l))
    });
}

// ============================================================================
// rill-core-dsp FFI factories (feature `dsp`)
// ============================================================================

/// Register the rill-core-dsp generators (sine/saw/square/triangle/noise) and
/// integrators (integrator/leaky_integrator) as FFI factories. The algorithms
/// live in `rill-core-dsp` (a pure library, no rill-lang dependency); the
/// wrapper structs implementing the built-in contract live in
/// [`crate::builtins::generators`]. Call this on the `ForeignRegistry` you hand to
/// the world (`WorldConfig::ffi`) before seating (or at any other FFI assembly
/// point).
#[cfg(feature = "dsp")]
pub fn register_foreign_generators<T: Transcendental + 'static>(
    ffi: &mut crate::ffi::ForeignRegistry<T>,
) {
    use crate::builtins::generators::{
        IntegratorBuiltin, LeakyIntegratorBuiltin, NoiseGenBuiltin, OscBuiltin,
    };
    use rill_core_dsp::generators::{
        BasicOscillator, Generator, NoiseGenerator, NoiseType, Waveform,
    };

    // A factory builds the algorithm in its DEFAULT state; every parameter is
    // applied later through `set_param`, which is the same path a `?name`
    // driver takes. Building with the values here would be a second path for
    // one concept — and it already diverged once (`set_amplitude` clamped, the
    // constructor did not).
    for (name, wave) in [
        ("sine", Waveform::Sine),
        ("saw", Waveform::Saw),
        ("square", Waveform::Square),
        ("triangle", Waveform::Triangle),
    ] {
        ffi.register_block(name, move |_p: &[f64], sr: f32, _alloc| {
            let mut osc = BasicOscillator::<T>::new(wave, 440.0, T::ZERO);
            Algorithm::init(&mut osc, sr);
            Box::new(OscBuiltin { osc })
        });
    }
    // A noise COLOUR is the identity of the generator, so each is its own name.
    // `NoiseGenerator::new` still takes the colour (and the amplitude), so the
    // colour is a construction argument — but the AMPLITUDE is a parameter, and
    // a named write applies it exactly as it does for every other builtin.
    for (name, colour) in [
        ("noise", NoiseType::White),
        ("noise_pink", NoiseType::Pink),
        ("noise_brown", NoiseType::Brown),
    ] {
        ffi.register_block(name, move |_p: &[f64], _sr: f32, _alloc| {
            Box::new(NoiseGenBuiltin {
                gen: NoiseGenerator::<T>::new(colour, T::ZERO),
            })
        });
    }
    ffi.register_block("integrator", |_p: &[f64], _sr: f32, _alloc| {
        Box::new(IntegratorBuiltin::<T>::new())
    });
    ffi.register_block("leaky_integrator", |_p: &[f64], _sr: f32, _alloc| {
        Box::new(LeakyIntegratorBuiltin::<T>::new(T::ZERO))
    });
}

/// Register the rill-core-dsp filters (onepole/moog/lowpass/highpass/biquad)
/// as FFI factories. The algorithms live in `rill-core-dsp` (pure library);
/// the wrapper structs implementing the built-in contract live in
/// [`crate::builtins::filters`]. `lowpass`/`highpass` are `biquad` presets.
#[cfg(feature = "dsp")]
pub fn register_foreign_filters<T: Transcendental + 'static>(
    ffi: &mut crate::ffi::ForeignRegistry<T>,
) {
    use crate::builtins::filters::{
        BiquadBuiltin, GeneralBiquadBuiltin, MoogBuiltin, OnePoleBuiltin,
    };
    use rill_core_dsp::filters::{Biquad, FilterParams, FilterType, MoogLadder, OnePole};

    // Every filter is built in its DEFAULT state; `set_param` applies cutoff,
    // q and gain. The preset names (`lowpass`/`highpass`) differ only in the
    // constructor's filter TYPE, which is the built-in's identity.
    let defaults = FilterParams {
        filter_type: FilterType::LowPass,
        cutoff: 1000.0,
        q: 0.707,
        gain_db: 0.0,
    };
    let (d_cutoff, d_q) = (defaults.cutoff, defaults.q);
    {
        let params = defaults.clone();
        ffi.register_block("onepole", move |_p: &[f64], sr: f32, _alloc| {
            let mut inner = OnePole::<T>::new(params.clone());
            Algorithm::init(&mut inner, sr);
            Box::new(OnePoleBuiltin { inner })
        });
    }
    ffi.register_block("moog", move |_p: &[f64], sr: f32, _alloc| {
        let mut inner = MoogLadder::<T>::new(d_cutoff, d_q);
        Algorithm::init(&mut inner, sr);
        Box::new(MoogBuiltin { inner })
    });
    for (name, ft) in [
        ("lowpass", FilterType::LowPass),
        ("highpass", FilterType::HighPass),
    ] {
        let params = FilterParams {
            filter_type: ft,
            ..defaults.clone()
        };
        ffi.register_block(name, move |_p: &[f64], sr: f32, _alloc| {
            let mut b = Biquad::<T>::new(params.clone());
            Algorithm::init(&mut b, sr);
            Box::new(BiquadBuiltin { inner: b })
        });
    }
    // A filter TYPE is the identity of the filter — `lowpass`/`highpass` already
    // were two names, so the remaining variants are names as well instead of a
    // leading numeric argument.
    for (name, ft) in [
        ("biquad", FilterType::LowPass),
        ("bandpass", FilterType::BandPass),
        ("notch", FilterType::Notch),
        ("peak", FilterType::Peak),
        ("lowshelf", FilterType::LowShelf),
        ("highshelf", FilterType::HighShelf),
    ] {
        ffi.register_block(name, move |_p: &[f64], sr: f32, _alloc| {
            let mut b = Biquad::<T>::new(FilterParams {
                filter_type: ft,
                cutoff: 1000.0,
                q: 0.707,
                gain_db: 0.0,
            });
            Algorithm::init(&mut b, sr);
            Box::new(GeneralBiquadBuiltin { inner: b })
        });
    }
}

// ============================================================================
// rill-core-model FFI factories (feature `model`)
// ============================================================================

/// Register the rill-core-model analog filter builtin (`analog_moog`) as an
/// FFI factory. The algorithm lives in `rill-core-model` (a pure library, no
/// rill-lang dependency); the wrapper struct implementing the built-in contract lives
/// in [`crate::builtins::model`]. Call this on the `ForeignRegistry` you hand to
/// the world (`WorldConfig::ffi`) before seating (or at any other FFI assembly
/// point). Mirrors the deleted
/// `rill-core-model::register::register_lang_builtins` factory exactly.
#[cfg(feature = "model")]
pub fn register_foreign_model<T: Transcendental + 'static>(
    ffi: &mut crate::ffi::ForeignRegistry<T>,
) {
    use crate::builtins::model::AnalogMoogBuiltin;
    use rill_core_model::wdf::RcPole;

    ffi.register_block("analog_moog", move |_p: &[f64], sr: f32, _alloc| {
        let pole = RcPole::new(T::ZERO);
        let mut inner = rill_core_model::wdf::MoogLadder::<T>::new(
            pole,
            T::from_f32(1000.0),
            T::from_f32(0.707),
            T::from_f32(sr),
        );
        Algorithm::init(&mut inner, sr);
        Box::new(AnalogMoogBuiltin { inner })
    });
}

// ============================================================================
// EQ FFI factories (graphic_eq / eq_parametric)
// ============================================================================

#[cfg(feature = "dsp")]
/// Default factory creating `Biquad<f32>` filters for the graphic EQ.
#[derive(Debug, Clone, Default)]
struct BiquadFactory;

#[cfg(feature = "dsp")]
impl rill_core_dsp::eq::FilterFactory<rill_core_dsp::filters::Biquad<f32>> for BiquadFactory {
    fn create_filter(
        &self,
        filter_type: rill_core_dsp::filters::FilterType,
        frequency: f32,
        q: f32,
        gain_db: f32,
    ) -> rill_core_dsp::filters::Biquad<f32> {
        let params = rill_core_dsp::filters::FilterParams {
            filter_type,
            cutoff: frequency,
            q,
            gain_db,
        };
        rill_core_dsp::filters::Biquad::new(params)
    }
}

#[cfg(feature = "dsp")]
/// A `graphic_eq` block builtin: wraps a [`rill_core_dsp::eq::GraphicEq`] over
/// third-octave `Biquad` filters. Scalar `f32` scratch in/out because the EQ
/// is a fixed-`f32` filter bank (the language's `T` may be `f64`).
struct GraphicEqBuiltin<T: Transcendental> {
    eq: rill_core_dsp::eq::GraphicEq<rill_core_dsp::filters::Biquad<f32>>,
    scratch_in: Vec<f32>,
    scratch_out: Vec<f32>,
    _phantom: std::marker::PhantomData<T>,
}

#[cfg(feature = "dsp")]
impl<T: Transcendental> Algorithm<T> for GraphicEqBuiltin<T> {
    fn process(&mut self, input: Option<&[T]>, output: &mut [T]) -> ProcessResult<()> {
        let n = output.len();
        if self.scratch_in.len() < n {
            self.scratch_in.resize(n, 0.0);
            self.scratch_out.resize(n, 0.0);
        }
        let inp_buf = &mut self.scratch_in[..n];
        let out_buf = &mut self.scratch_out[..n];
        if let Some(inp) = input {
            for (b, &s) in inp_buf.iter_mut().zip(inp.iter()) {
                *b = s.to_f32();
            }
        } else {
            inp_buf.fill(0.0);
        }
        self.eq.process_block(inp_buf, out_buf);
        for (o, &s) in output.iter_mut().zip(out_buf.iter()) {
            *o = T::from_f32(s);
        }
        Ok(())
    }
    fn reset(&mut self) {
        self.eq.reset();
    }
}

#[cfg(feature = "dsp")]
impl<T: Transcendental> ParameterWrite for GraphicEqBuiltin<T> {
    fn write_parameter(
        &mut self,
        name: &str,
        value: rill_core::traits::ParamValue,
    ) -> ProcessResult<()> {
        match name {
            "gain" => {
                if let Some(v) = value.as_f32() {
                    self.eq.set_output_gain(v.clamp(0.0, 4.0));
                }
                Ok(())
            }
            _ => Err(unknown("graphic_eq", name)),
        }
    }
}

/// Register the EQ FFI factories (`graphic_eq` / `eq_parametric`). The
/// algorithms live in `rill-core-dsp` (moved from the deleted `rill-router`);
/// the wrappers implementing the built-in contract live in [`crate::builtins::eq`].
/// Call this on the `ForeignRegistry` you hand to the world (`WorldConfig::ffi`).
#[cfg(feature = "dsp")]
pub fn register_foreign_eq<T: Transcendental + 'static>(ffi: &mut crate::ffi::ForeignRegistry<T>) {
    use crate::builtins::eq::{BandType, EqBandConfig, EqBuiltin, EqConfig, EqState};

    ffi.register_block("graphic_eq", |_p: &[f64], sr: f32, _alloc| {
        let factory = BiquadFactory;
        let mut eq = rill_core_dsp::eq::GraphicEq::new_third_octave(factory, sr);
        eq.set_output_gain(1.0);
        eq.init(sr);
        Box::new(GraphicEqBuiltin::<T> {
            eq,
            scratch_in: vec![0.0f32; 64],
            scratch_out: vec![0.0f32; 64],
            _phantom: std::marker::PhantomData,
        })
    });

    // `eq_parametric` is the ONE built-in whose parameter is STRUCTURAL: the
    // band list sizes `EqState`'s coefficient and history vectors
    // (`coeffs`/`x1`/`x2`/`y1`/`y2`), so it cannot be applied by a setter
    // after construction. Every other built-in is built in its default state
    // and configured through `set_param`.
    ffi.register_block("eq_parametric", |p: &[f64], sr: f32, _alloc| {
        let mut bands = Vec::new();
        let mut i = 0usize;
        while i + 3 < p.len() {
            bands.push(EqBandConfig {
                freq: p[i],
                q: p[i + 1],
                gain_db: p[i + 2],
                band_type: match p[i + 3].round() as i32 {
                    1 => BandType::LowShelf,
                    2 => BandType::HighShelf,
                    3 => BandType::LowPass,
                    4 => BandType::HighPass,
                    5 => BandType::BandPass,
                    6 => BandType::Notch,
                    _ => BandType::Peak,
                },
            });
            i += 4;
        }
        let inner = EqState::new(EqConfig { bands }, sr);
        Box::new(EqBuiltin::new(inner))
    });
}
