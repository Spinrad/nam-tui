//! Small, deterministic gain smoothing and bypass crossfade primitives.

/// Converts decibels to a linear gain.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub(crate) fn db_to_linear(db: f32) -> f32 {
    10.0f32.powf(db / 20.0)
}

/// Returns the absolute peak and the number of samples whose magnitude exceeds
/// full scale.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn block_peak(samples: &[f32]) -> (f32, u32) {
    let mut peak = 0.0f32;
    let mut clipped = 0u32;
    for sample in samples {
        let magnitude = sample.abs();
        if magnitude.is_finite() {
            peak = peak.max(magnitude);
            if magnitude > 1.0 {
                clipped += 1;
            }
        }
    }
    (peak, clipped)
}

#[derive(Debug, Clone)]
pub struct SmoothedValue {
    current: f32,
    coefficient: f32,
}

impl SmoothedValue {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn new(initial: f32, tau_seconds: f32, rate: u32) -> Self {
        let coefficient = if tau_seconds <= 0.0 || rate == 0 {
            0.0
        } else {
            (-1.0 / (tau_seconds * rate as f32)).exp()
        };
        Self {
            current: initial,
            coefficient,
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_settled(&mut self, target: f32) -> bool {
        if !target.is_finite() {
            return true;
        }
        if (self.current - target).abs() < 1.0e-3 {
            self.current = target;
            true
        } else {
            false
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn next(&mut self, target: f32) -> f32 {
        if !target.is_finite() {
            return self.current;
        }
        if self.coefficient == 0.0 {
            self.current = target;
            return target;
        }
        self.current = target + (self.current - target) * self.coefficient;
        self.current
    }

    #[cfg(test)]
    pub fn process_block(&mut self, target: f32, frames: u32) -> f32 {
        if !target.is_finite() {
            return self.current;
        }
        if self.coefficient == 0.0 {
            self.current = target;
            return target;
        }
        let remaining = self.coefficient.powi(frames as i32);
        self.current = target + (self.current - target) * remaining;
        self.current
    }
}

#[derive(Debug, Clone)]
pub struct BypassCrossfade {
    wet: f32,
    step: f32,
}

impl BypassCrossfade {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn new(bypassed: bool, rate: u32, fade_seconds: f32) -> Self {
        let samples = (fade_seconds * rate as f32).max(1.0);
        Self {
            wet: if bypassed { 0.0 } else { 1.0 },
            step: 1.0 / samples,
        }
    }

    /// True when the dry signal had no weight in the previous mix: the
    /// crossfade was fully wet at the start of the block.  Retargeting the dry
    /// delay then cannot step an audible signal: the dry enters the next block
    /// one crossfade step (1/480) at a time.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn dry_weight_is_zero(&self) -> bool {
        self.wet == 1.0
    }

    /// True when the processed signal had no weight in the previous mix.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn processed_weight_is_zero(&self) -> bool {
        self.wet == 0.0
    }

    /// Mixes dry input and processed output in place on `processed`.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn mix(&mut self, bypassed: bool, dry: &[f32], processed: &mut [f32], frames: u32) {
        let target = if bypassed { 0.0 } else { 1.0 };
        let count = (frames as usize).min(dry.len()).min(processed.len());
        for frame in 0..count {
            // When `wet == target`, both clamps return `target` unchanged
            // (`(target + step).min(target)` and `(target - step).max(target)`),
            // so `<`/`<=` and `>`/`>=` are equivalent here.
            if self.wet < target {
                self.wet = (self.wet + self.step).min(target);
            } else if self.wet > target {
                self.wet = (self.wet - self.step).max(target);
            }
            let dry_value = dry[frame];
            processed[frame] = dry_value * (1.0 - self.wet) + processed[frame] * self.wet;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_peak_counts_clipped_samples() {
        let (peak, clipped) = block_peak(&[0.0, -0.5, 1.5, 0.25, -1.0]);
        assert!((peak - 1.5).abs() < 1.0e-6);
        assert_eq!(clipped, 1);
        let (silent, clipped) = block_peak(&[0.0, 0.0]);
        assert_eq!(silent, 0.0);
        assert_eq!(clipped, 0);
    }

    #[test]
    fn block_peak_does_not_count_full_scale_as_clipped() {
        let (peak, clipped) = block_peak(&[1.0, -1.0]);
        assert_eq!(peak, 1.0);
        assert_eq!(clipped, 0);
    }

    #[test]
    fn smoothed_value_converges_without_overshoot() {
        let mut smoothed = SmoothedValue::new(0.0, 0.010, 48_000);
        let mut previous = 0.0;
        let mut last = 0.0;
        for _ in 0..100 {
            let value = smoothed.process_block(6.0, 128);
            assert!(value >= previous);
            assert!(value <= 6.0);
            previous = value;
            last = value;
        }
        assert!((last - 6.0).abs() < 1.0e-6);
    }

    #[test]
    fn bypass_crossfade_lasts_about_ten_ms() {
        let mut fade = BypassCrossfade::new(false, 48_000, 0.010);
        let dry = [1.0f32];
        let mut processed = [0.0f32];
        for step in 0..480 {
            // The model output is zero during the fade; do not feed the
            // previous mixed value back into the crossfade.
            processed[0] = 0.0;
            fade.mix(true, &dry, &mut processed, 1);
            let expected = (step + 1) as f32 / 480.0;
            assert!((processed[0] - expected).abs() < 1.0e-5);
        }
        assert_eq!(processed[0], 1.0);

        for _ in 0..480 {
            processed[0] = 0.0;
            fade.mix(false, &dry, &mut processed, 1);
        }
        assert_eq!(processed[0], 0.0);
    }

    #[test]
    fn bypass_constructor_state_is_applied_on_the_next_mix() {
        let dry = [1.0f32];
        let mut processed = [0.0f32];
        let mut bypassed = BypassCrossfade::new(true, 48_000, 0.010);
        bypassed.mix(true, &dry, &mut processed, 1);
        assert_eq!(processed[0], 1.0);

        processed[0] = 0.0;
        let mut active = BypassCrossfade::new(false, 48_000, 0.010);
        active.mix(false, &dry, &mut processed, 1);
        assert_eq!(processed[0], 0.0);
    }

    #[test]
    fn settled_value_is_bit_exact() {
        let mut smoother = SmoothedValue::new(-6.0, 0.010, 48_000);
        assert!(smoother.is_settled(-6.0));
        assert_eq!(smoother.next(-6.0), -6.0);
        assert_eq!(smoother.process_block(-6.0, 1024), -6.0);
    }

    #[test]
    fn smoothed_value_is_not_settled_at_exactly_one_thousandth() {
        let mut smoother = SmoothedValue::new(0.0, 0.010, 48_000);
        assert!(!smoother.is_settled(0.001));
        assert!(!smoother.is_settled(-0.001));
        assert!(smoother.is_settled(0.000_9));
    }

    #[test]
    fn twelve_db_step_has_no_staircase_and_settles() {
        let mut smoother = SmoothedValue::new(0.0, 0.001, 48_000);
        let mut previous = 0.0f32;
        let mut max_step = 0.0f32;
        for _ in 0..1024 {
            let value = smoother.next(12.0);
            max_step = max_step.max((value - previous).abs());
            previous = value;
        }
        assert!(
            max_step < 0.3,
            "per-sample step {max_step} looks like a staircase"
        );
        assert!(smoother.is_settled(12.0));
        assert_eq!(smoother.next(12.0), 12.0);
    }
}
