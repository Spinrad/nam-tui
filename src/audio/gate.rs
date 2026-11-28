//! Host-side noise gate built on the NAM engine's gate primitive.

use neural_amp_modeler_rs::dsp::gate::{DynamicHysteresis, GateParams};

/// Gate settings copied from the atomics once per block.
#[derive(Clone, Copy, Debug)]
pub struct GateSettings {
    pub enabled: bool,
    pub threshold_db: f32,
    pub hysteresis_db: f32,
    pub hold_ms: u32,
    pub release_ms: u32,
}

pub struct Gate {
    hysteresis: DynamicHysteresis,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    pub fn new() -> Self {
        Self {
            hysteresis: DynamicHysteresis::new(),
        }
    }

    /// Applies the gate in place.  The threshold is measured on the dry input,
    /// before user gain, with 10 dB of hysteresis.
    pub fn process(&mut self, samples: &mut [f32], frames: u32, rate: u32, settings: GateSettings) {
        let count = (frames as usize).min(samples.len());
        if count == 0 {
            return;
        }
        if !settings.enabled {
            self.hysteresis.reset();
            return;
        }

        let open_db = settings.threshold_db;
        let close_db = open_db - settings.hysteresis_db.max(0.0);
        let hold_frames = (u64::from(settings.hold_ms) * u64::from(rate) / 1_000) as usize;
        let fade_frames =
            ((u64::from(settings.release_ms) * u64::from(rate) / 1_000) as usize).max(1);
        let params = GateParams::new(open_db, close_db, hold_frames, fade_frames, 1.0e-4);
        let open_sq = db_to_amplitude(open_db).powi(2);
        let close_sq = db_to_amplitude(close_db).powi(2);
        let energy = block_energy(&samples[..count]);
        self.hysteresis
            .update(energy, open_sq, close_sq, &params, count);
        self.hysteresis.apply_gain_rt(samples, count);
    }
}

fn db_to_amplitude(db: f32) -> f32 {
    10.0f32.powf(db / 20.0)
}

/// Mean square energy of a block, with not-finite samples treated as silence.
fn block_energy(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sum = 0.0f64;
    for sample in samples {
        if sample.is_finite() {
            let value = f64::from(*sample);
            sum += value * value;
        }
    }
    (sum / samples.len() as f64).min(f64::from(f32::MAX)) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn energy_of_square_wave_is_its_amplitude_squared() {
        let samples = [0.5f32, -0.5, 0.5, -0.5];
        assert!((block_energy(&samples) - 0.25).abs() < 1.0e-6);
        assert_eq!(block_energy(&[]), 0.0);
        assert_eq!(block_energy(&[f32::NAN, f32::INFINITY]), 0.0);
    }

    #[test]
    fn loud_signal_passes_through_the_open_gate() {
        let mut gate = Gate::new();
        let mut samples = [0.5f32; 256];
        gate.process(
            &mut samples,
            256,
            48_000,
            GateSettings {
                enabled: true,
                threshold_db: -40.0,
                hysteresis_db: 10.0,
                hold_ms: 0,
                release_ms: 1,
            },
        );
        assert!(samples.iter().all(|sample| *sample == 0.5));
    }

    #[test]
    fn silence_closes_the_gate() {
        let mut gate = Gate::new();
        let mut samples = [0.0f32; 256];
        for _ in 0..20 {
            gate.process(
                &mut samples,
                256,
                48_000,
                GateSettings {
                    enabled: true,
                    threshold_db: -40.0,
                    hysteresis_db: 10.0,
                    hold_ms: 0,
                    release_ms: 1,
                },
            );
        }
        assert!(samples.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn disabled_gate_is_a_passthrough() {
        let mut gate = Gate::new();
        let mut samples = [0.1f32; 32];
        gate.process(
            &mut samples,
            32,
            48_000,
            GateSettings {
                enabled: false,
                threshold_db: -20.0,
                hysteresis_db: 10.0,
                hold_ms: 0,
                release_ms: 1,
            },
        );
        assert_eq!(samples, [0.1f32; 32]);
    }
}
