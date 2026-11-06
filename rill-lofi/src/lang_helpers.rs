#![cfg(feature = "lang")]
use rill_core::traits::algorithm::Algorithm;
use rill_core::traits::{ParamValue, ParameterWrite, ProcessResult};

fn pv_f32(v: &ParamValue) -> f32 {
    match v {
        ParamValue::Float(f) => *f,
        ParamValue::Int(i) => *i as f32,
        _ => 0.0,
    }
}

fn pv_bool(v: &ParamValue) -> bool {
    match v {
        ParamValue::Bool(b) => *b,
        ParamValue::Float(f) => *f > 0.5,
        ParamValue::Int(i) => *i != 0,
        _ => false,
    }
}

struct LofiProcessor {
    config: crate::LofiConfig,
    last_sample: f32,
    sample_hold_counter: usize,
    reduction_factor: usize,
    delay_buffer: Vec<f32>,
    delay_write_pos: usize,
}

impl LofiProcessor {
    fn new(config: crate::LofiConfig) -> Self {
        let buf_sz = match config.system {
            crate::ClassicSystem::Nes => 256,
            crate::ClassicSystem::Commodore64 => 512,
            crate::ClassicSystem::AkaiS900 => 4096,
            crate::ClassicSystem::FairlightCMI => 2048,
            _ => 1024,
        };
        Self {
            config,
            last_sample: 0.0,
            sample_hold_counter: 0,
            reduction_factor: 1,
            delay_buffer: vec![0.0; buf_sz],
            delay_write_pos: 0,
        }
    }

    fn process_sample(&mut self, input: f32) -> f32 {
        let mut sample = input;

        if self.config.enable_sr_reduction {
            let target_sr = self.config.system.get_sample_rate();
            if target_sr > 0.0 {
                self.reduction_factor =
                    crate::dsp::quantization::calculate_reduction_factor(44100.0, target_sr);
            }
        }

        if self.config.enable_bitcrush {
            sample = crate::dsp::quantization::bitcrush(
                sample,
                self.config.system.get_bit_depth(),
                true,
            );
        }

        if self.config.enable_sr_reduction && self.reduction_factor > 1 {
            sample = crate::dsp::quantization::sample_rate_reduce(
                sample,
                self.reduction_factor,
                &mut self.last_sample,
                &mut self.sample_hold_counter,
            );
        }

        if self.config.enable_noise {
            sample = crate::dsp::noise::system_noise(self.config.system, sample);
        }

        sample = crate::dsp::dac_emulation::for_system(self.config.system, sample);

        if !self.delay_buffer.is_empty() {
            self.delay_buffer[self.delay_write_pos] = sample;
            let read_pos = if self.delay_write_pos >= 256 {
                self.delay_write_pos - 256
            } else {
                self.delay_buffer.len() + self.delay_write_pos - 256
            };
            let delayed = self.delay_buffer[read_pos];
            sample = sample * 0.7 + delayed * 0.3;
            self.delay_write_pos = (self.delay_write_pos + 1) % self.delay_buffer.len();
        }

        let wet = sample * self.config.dry_wet;
        let dry = input * (1.0 - self.config.dry_wet);
        let mut out = wet + dry;
        out -= self.config.dc_offset;
        out *= self.config.output_gain;
        out = out.clamp(-self.config.output_ceiling, self.config.output_ceiling);
        out
    }
}

impl Algorithm<f32> for LofiProcessor {
    fn process(&mut self, input: Option<&[f32]>, output: &mut [f32]) -> ProcessResult<()> {
        match input {
            Some(inp) => {
                for (i, out) in output.iter_mut().enumerate() {
                    *out = self.process_sample(inp[i.min(inp.len() - 1)]);
                }
            }
            None => output.fill(0.0),
        }
        Ok(())
    }

    fn reset(&mut self) {
        self.delay_buffer.fill(0.0);
        self.delay_write_pos = 0;
    }
}

impl LofiProcessor {
    fn update_param(&mut self, id: &rill_core::ParameterId, value: ParamValue) -> Result<(), ()> {
        match id.as_str() {
            "bit_depth" => {
                if let ParamValue::Int(v) = value {
                    self.config.hardware.bit_depth = v.clamp(1, 32) as u8;
                }
            }
            "sample_rate" => {
                if let ParamValue::Float(v) = value {
                    self.config.hardware.sample_rate = v;
                }
            }
            "dry_wet" => {
                if let ParamValue::Float(v) = value {
                    self.config.dry_wet = v.clamp(0.0, 1.0);
                }
            }
            "output_gain" => {
                if let ParamValue::Float(v) = value {
                    self.config.output_gain = v.max(0.0);
                }
            }
            "enable_bitcrush" => {
                if let ParamValue::Bool(v) = value {
                    self.config.enable_bitcrush = v;
                }
            }
            "enable_sr_reduction" => {
                if let ParamValue::Bool(v) = value {
                    self.config.enable_sr_reduction = v;
                }
            }
            "enable_noise" => {
                if let ParamValue::Bool(v) = value {
                    self.config.enable_noise = v;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// The parameter a positional slot addressed, in the catalog's order.
///
/// The DSL used to write these by INDEX and convert here; now the NAME arrives
/// directly, so the only thing left to translate is the value's TYPE: the four
/// boolean-ish controls are `Bool` in the catalog but reach this module as
/// numbers, because a rill-lang scalar is a number.
fn lofi_value(name: &str, value: &ParamValue) -> Option<ParamValue> {
    let number = pv_f32(value);
    Some(match name {
        "bit_depth" => ParamValue::Int(number.round() as i32),
        "sample_rate" => ParamValue::Float(number.clamp(8000.0, 192000.0)),
        "dry_wet" => ParamValue::Float(number.clamp(0.0, 1.0)),
        "output_gain" => ParamValue::Float(number.max(0.0)),
        "enable_bitcrush" | "enable_sr_reduction" | "enable_noise" => {
            ParamValue::Bool(pv_bool(value))
        }
        _ => return None,
    })
}

impl ParameterWrite for LofiProcessor {
    fn write_parameter(&mut self, name: &str, value: ParamValue) -> ProcessResult<()> {
        use rill_core::ParameterId;
        let Some(pv) = lofi_value(name, &value) else {
            return Err(rill_core::traits::ProcessError::parameter(format!(
                "`{name}` is not a parameter of `lofi`"
            )));
        };
        let id = ParameterId::new(name).map_err(|_| {
            rill_core::traits::ProcessError::parameter(format!("invalid parameter name `{name}`"))
        })?;
        self.update_param(&id, pv).map_err(|_| {
            rill_core::traits::ProcessError::parameter(format!(
                "`{name}` was refused by `lofi` (value out of range?)"
            ))
        })
    }
}

struct Ay38910Builtin {
    chip: crate::Ay38910Chip,
}

impl Algorithm<f32> for Ay38910Builtin {
    fn process(&mut self, _input: Option<&[f32]>, output: &mut [f32]) -> ProcessResult<()> {
        self.chip.process(None, output)
    }
    fn init(&mut self, sr: f32) {
        Algorithm::init(&mut self.chip, sr);
    }
    fn reset(&mut self) {
        Algorithm::reset(&mut self.chip);
    }
}

impl ParameterWrite for Ay38910Builtin {
    fn write_parameter(&mut self, name: &str, value: ParamValue) -> ProcessResult<()> {
        match name {
            "regs" => {
                if let ParamValue::Bytes(regs) = value {
                    use crate::ChipEmulator;
                    self.chip.write_registers(&regs);
                }
                Ok(())
            }
            // `clock` names the chip's register clock, which is a construction
            // argument today: the declaration carries it but nothing applies it.
            "clock" => Ok(()),
            _ => Err(rill_core::traits::ProcessError::parameter(format!(
                "`{name}` is not a parameter of `ay38910`"
            ))),
        }
    }
}

/// Register the lofi + chip builtins (lofi/ay38910) as FFI factories (for
/// `compile`).
pub fn register_foreign_lofi_builtins(ffi: &mut rill_lang::ffi::ForeignRegistry<f32>) {
    use crate::ClassicSystem;
    use rill_core::traits::Algorithm;

    ffi.register_block("lofi", |p: &[f64], sr: f32, _alloc| {
        let config = crate::LofiConfig {
            system: ClassicSystem::Custom {
                bit_depth: p[0].round() as u8,
                sample_rate: p[1].clamp(8000.0, 192000.0) as f32,
                nonlinear: false,
                noise_floor: -48.0,
            },
            hardware: crate::HardwareEmulation {
                bit_depth: p[0].round() as u8,
                sample_rate: p[1].clamp(8000.0, 192000.0) as f32,
                ..crate::HardwareEmulation::default()
            },
            enable_bitcrush: p[4] > 0.5,
            enable_sr_reduction: p[5] > 0.5,
            enable_noise: p[6] > 0.5,
            output_gain: p[3].max(0.0) as f32,
            dc_offset: 0.0,
            output_ceiling: 1.0,
            dry_wet: p[2].clamp(0.0, 1.0) as f32,
        };
        let mut inner = LofiProcessor::new(config);
        Algorithm::init(&mut inner, sr);
        Box::new(LofiProcessor { ..inner })
    });

    ffi.register_block("ay38910", |p: &[f64], sr: f32, _alloc| {
        let clock = p[0] as f32;
        let mut chip = crate::Ay38910Chip::new(clock);
        Algorithm::init(&mut chip, sr);
        Box::new(Ay38910Builtin { chip })
    });
}
