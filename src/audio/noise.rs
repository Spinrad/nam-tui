//! Measures the noise of a quiet guitar, to set the thresholds of the gates.
//!
//! The interface asks, the audio thread listens for a second and a half and
//! answers with one reading.  Each gate hears a level its own way, so the
//! reading holds what each of them would hear.

use neural_amp_modeler_rs::dsp::noise_gate::ECO_HYSTERESIS_DB;

use crate::audio::gate::{level_step, GateSettings, LowCut};

/// Ignored first: the hand goes from the keyboard back to the strings.
const SETTLE_MS: u32 = 500;
/// Noise is steady from one window to the next; a note or a knock is not.
const WINDOW_MS: u32 = 100;
const WINDOWS: u32 = 10;
/// 3 dB, in power: a ringing note loses more than that.
const STEADY_RATIO: f32 = 2.0;
/// -120 dBFS: below that, nothing is unsteady.
const SILENCE: f32 = 1.0e-12;

/// The closing level of NAM-TUI, above the loudest noise it heard.
const MARGIN_DB: f32 = 2.0;
/// NAM-RS takes 45 dB away from what is this far below its threshold: twice
/// 0.1 dB per squared dB, because it reads its reduction in dB as a power.  The
/// expander is given the same: a soft note opens both.
const NAM_MARGIN_DB: f32 = 15.0;
/// The closing level of ECO and CLASSIC, which compare whole blocks: the
/// shortest ones go higher than what the detector of NAM-TUI hears.
const BLOCK_MARGIN_DB: f32 = 4.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NoiseReading {
    /// The mean square of the guitar.
    pub mean: f32,
    /// The highest level the detector of NAM-TUI reached, as a mean square.
    pub loudest: f32,
    /// The same without the low cut, which only NAM-TUI has.
    pub loudest_raw: f32,
    pub steady: bool,
}

/// The threshold of each gate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Thresholds {
    pub nam_rs: f32,
    pub nam_tui: f32,
    pub expander: f32,
    pub eco: f32,
    pub classic: f32,
}

impl NoiseReading {
    /// The thresholds that keep this noise shut, with the hysteresis of each of
    /// the two gates that let you set it.
    pub fn thresholds_db(&self, hysteresis_db: f32, classic_hysteresis_db: f32) -> Thresholds {
        let blocks = power_db(self.loudest_raw) + BLOCK_MARGIN_DB;
        let soft = half_db_up(power_db(self.mean) + NAM_MARGIN_DB);
        Thresholds {
            nam_rs: soft,
            nam_tui: half_db_up(power_db(self.loudest) + MARGIN_DB + hysteresis_db),
            expander: soft,
            eco: half_db_up(blocks + ECO_HYSTERESIS_DB),
            classic: half_db_up(blocks + classic_hysteresis_db),
        }
    }
}

fn power_db(power: f32) -> f32 {
    10.0 * power.max(SILENCE).log10()
}

fn half_db_up(db: f32) -> f32 {
    (db * 2.0).ceil() / 2.0
}

/// Runs on the audio thread; idle, it costs one comparison.
#[derive(Default)]
pub struct NoiseMeter {
    /// The last request seen, and the low cut it is measured with.
    request: u32,
    low_cut_hz: u32,
    settling: u32,
    windows: u32,
    in_window: u32,
    low_cut: LowCut,
    power: f32,
    power_raw: f32,
    loudest: f32,
    loudest_raw: f32,
    window_sum: f32,
    quietest_window: f32,
    loudest_window: f32,
    sum: f32,
}

impl NoiseMeter {
    /// Listens to one block of the raw guitar.  Returns the reading of the
    /// current request, once.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn process(
        &mut self,
        input: &[f32],
        rate: u32,
        request: u32,
        settings: &GateSettings,
    ) -> Option<NoiseReading> {
        let hz = rate as f32;
        let cut_changed = self.windows > 0 && self.low_cut_hz != settings.low_cut_hz;
        if self.request != request || cut_changed {
            *self = Self {
                request,
                low_cut_hz: settings.low_cut_hz,
                settling: SETTLE_MS * rate / 1_000,
                windows: WINDOWS,
                quietest_window: f32::INFINITY,
                ..Self::default()
            };
            self.low_cut.tune(settings.low_cut_hz as f32, hz);
        }
        if self.windows == 0 {
            return None;
        }
        let step = level_step(hz);
        let window = WINDOW_MS * rate / 1_000;
        for sample in input {
            // The bound keeps a broken sample from spoiling the sums.
            let raw = if sample.is_nan() {
                0.0
            } else {
                sample.clamp(-1_000.0, 1_000.0)
            };
            let heard = if self.low_cut_hz == 0 {
                raw
            } else {
                self.low_cut.next(raw)
            };
            self.power += step * (heard * heard - self.power);
            self.power_raw += step * (raw * raw - self.power_raw);
            if self.settling > 0 {
                self.settling -= 1;
                continue;
            }
            self.loudest = self.loudest.max(self.power);
            self.loudest_raw = self.loudest_raw.max(self.power_raw);
            self.window_sum += raw * raw;
            self.in_window += 1;
            if self.in_window < window {
                continue;
            }
            let mean = self.window_sum / window as f32;
            self.quietest_window = self.quietest_window.min(mean);
            self.loudest_window = self.loudest_window.max(mean);
            self.sum += mean;
            self.window_sum = 0.0;
            self.in_window = 0;
            self.windows -= 1;
            if self.windows == 0 {
                return Some(NoiseReading {
                    mean: self.sum / WINDOWS as f32,
                    loudest: self.loudest,
                    loudest_raw: self.loudest_raw,
                    steady: self.loudest_window <= STEADY_RATIO * self.quietest_window.max(SILENCE),
                });
            }
        }
        None
    }
}

#[cfg(test)]
#[path = "noise_tests.rs"]
#[allow(clippy::disallowed_methods, clippy::disallowed_macros)]
mod tests;
