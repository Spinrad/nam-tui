//! Host-side noise gate built on the NAM engine's gate primitive.

use neural_amp_modeler_rs::dsp::gate::{DynamicHysteresis, GateParams};

use crate::audio::dsp::db_to_linear;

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
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn new() -> Self {
        Self {
            hysteresis: DynamicHysteresis::new(),
        }
    }

    /// Applies the gate in place.  The threshold is measured on the dry input,
    /// before user gain, with `settings.hysteresis_db` of hysteresis.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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
        let open_sq = db_to_linear(open_db).powi(2);
        let close_sq = db_to_linear(close_db).powi(2);
        let energy = block_energy(&samples[..count]);
        self.hysteresis
            .update(energy, open_sq, close_sq, &params, count);
        self.hysteresis.apply_gain_rt(samples, count);
    }
}

/// Mean square energy of a block, with not-finite samples treated as silence.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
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
    use crate::audio::dsp::db_to_linear as db_to_amplitude;
    use neural_amp_modeler_rs::dsp::gate::GateState;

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

    const BLOCK: usize = 256;
    const RATE: u32 = 48_000;

    fn settings(hold_ms: u32, release_ms: u32) -> GateSettings {
        GateSettings {
            enabled: true,
            threshold_db: -40.0,
            hysteresis_db: 10.0,
            hold_ms,
            release_ms,
        }
    }

    /// Brings a fresh gate to the closed state and proves it with the FSM state.
    fn closed(settings: GateSettings) -> Gate {
        let mut gate = Gate::new();
        let mut loud = [0.1f32; BLOCK];
        gate.process(&mut loud, BLOCK as u32, RATE, settings);
        let mut silence = [0.0f32; BLOCK];
        gate.process(&mut silence, BLOCK as u32, RATE, settings);
        gate.process(&mut silence, BLOCK as u32, RATE, settings);
        assert_eq!(gate.hysteresis.state(), GateState::Closed);
        gate
    }

    #[test]
    fn gate_stays_closed_just_below_the_open_threshold() {
        let mut gate = closed(settings(0, 1));
        let mut samples = [0.0099f32; BLOCK];
        gate.process(&mut samples, BLOCK as u32, RATE, settings(0, 1));
        assert!(samples.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn gate_opens_just_above_the_open_threshold() {
        let mut gate = closed(settings(0, 1));
        let mut samples = [0.0101f32; BLOCK];
        gate.process(&mut samples, BLOCK as u32, RATE, settings(0, 1));
        assert!(samples[64..].iter().all(|sample| *sample == 0.0101));
    }

    #[test]
    fn gate_hysteresis_holds_the_state_between_thresholds() {
        // (a) An open gate stays open for an energy between close and open.
        let mut gate = Gate::new();
        let mut loud = [0.1f32; BLOCK];
        gate.process(&mut loud, BLOCK as u32, RATE, settings(0, 1));
        let mut in_band = [0.005f32; BLOCK];
        gate.process(&mut in_band, BLOCK as u32, RATE, settings(0, 1));
        assert!(in_band.iter().all(|sample| *sample == 0.005));
        let mut in_band = [0.005f32; BLOCK];
        gate.process(&mut in_band, BLOCK as u32, RATE, settings(0, 1));
        assert!(in_band.iter().all(|sample| *sample == 0.005));

        // (b) A closed gate stays closed for the same energy.
        let mut gate = closed(settings(0, 1));
        let mut in_band = [0.005f32; BLOCK];
        gate.process(&mut in_band, BLOCK as u32, RATE, settings(0, 1));
        assert!(in_band.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn gate_hold_keeps_the_gate_open_across_short_silence() {
        let config = settings(1_000, 1);
        let mut gate = Gate::new();
        let mut loud = [0.1f32; BLOCK];
        gate.process(&mut loud, BLOCK as u32, RATE, config);
        let mut silence = [0.0f32; BLOCK];
        gate.process(&mut silence, BLOCK as u32, RATE, config);
        let mut samples = [0.005f32; BLOCK];
        gate.process(&mut samples, BLOCK as u32, RATE, config);
        assert!(samples.iter().all(|sample| *sample == 0.005));
    }

    #[test]
    fn gate_release_fade_is_not_finished_after_one_block() {
        let config = settings(0, 1_000);
        let mut gate = Gate::new();
        let mut loud = [0.1f32; BLOCK];
        gate.process(&mut loud, BLOCK as u32, RATE, config);
        let mut silence = [0.0f32; BLOCK];
        gate.process(&mut silence, BLOCK as u32, RATE, config);
        let mut samples = [0.005f32; BLOCK];
        gate.process(&mut samples, BLOCK as u32, RATE, config);
        let last = samples[BLOCK - 1];
        assert!(last > 0.0, "gate closed before the release ended: {last}");
        assert!(last < 0.005, "gate did not attenuate the block: {last}");
    }

    #[test]
    fn hold_expires_at_the_configured_duration() {
        let config = settings(10, 1);
        let mut gate = Gate::new();
        let mut loud = [0.1f32; BLOCK];
        gate.process(&mut loud, BLOCK as u32, RATE, config);

        let mut b1 = [0.001f32; BLOCK];
        gate.process(&mut b1, BLOCK as u32, RATE, config);
        let mut b2 = [0.001f32; BLOCK];
        gate.process(&mut b2, BLOCK as u32, RATE, config);
        let mut b3 = [0.001f32; BLOCK];
        gate.process(&mut b3, BLOCK as u32, RATE, config);
        let mut b4 = [0.001f32; BLOCK];
        gate.process(&mut b4, BLOCK as u32, RATE, config);

        // 480-frame hold: 256 frames after b1, 512 after b2. The FSM enters
        // FadingOut during b2 but keeps unity gain, so b2 is still 0.001.
        // The 48-frame release ramp runs in b3, and b4 is fully closed.
        assert!(b1.iter().all(|sample| *sample == 0.001));
        assert!(b2.iter().all(|sample| *sample == 0.001));
        assert_eq!(b3[BLOCK - 1], 0.0);
        assert!(b4.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn release_fade_lasts_the_configured_duration() {
        let config = settings(0, 10);
        let mut gate = Gate::new();
        let mut loud = [0.1f32; BLOCK];
        gate.process(&mut loud, BLOCK as u32, RATE, config);

        let mut b1 = [0.001f32; BLOCK];
        gate.process(&mut b1, BLOCK as u32, RATE, config);
        let mut b2 = [0.001f32; BLOCK];
        gate.process(&mut b2, BLOCK as u32, RATE, config);
        let mut b3 = [0.001f32; BLOCK];
        gate.process(&mut b3, BLOCK as u32, RATE, config);
        let mut b4 = [0.001f32; BLOCK];
        gate.process(&mut b4, BLOCK as u32, RATE, config);

        // 480-frame fade: b2 is entirely inside the ramp, so every sample is
        // still non-zero. The remaining 224 frames run in b3 and zero the last
        // 32 samples; b4 is fully closed.
        assert!(b1.iter().all(|sample| *sample == 0.001));
        assert!(b2.iter().all(|sample| *sample != 0.0));
        assert_eq!(b3[BLOCK - 1], 0.0);
        assert!(b4.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn db_to_amplitude_zero_db_is_unity() {
        assert_eq!(db_to_amplitude(0.0), 1.0);
    }

    #[test]
    fn db_to_amplitude_minus_forty_db_is_one_hundredth() {
        let value = db_to_amplitude(-40.0);
        assert!(
            (value - 0.01).abs() <= 1.0e-6 * 0.01,
            "db_to_amplitude(-40) = {value}"
        );
    }

    #[test]
    fn db_to_amplitude_plus_twenty_db_is_ten() {
        let value = db_to_amplitude(20.0);
        assert!(
            (value - 10.0).abs() <= 1.0e-6 * 10.0,
            "db_to_amplitude(20) = {value}"
        );
    }
}
