//! The noise gate: ours, or the musical gate of NeuralAmpModeler-rs.
//!
//! Both listen to the guitar as it leaves the interface, before every gain, and
//! work out one gain per sample.  The gain is then applied before the amp or
//! after it.  Nothing depends on the size of the blocks.

use neural_amp_modeler_rs::dsp::musical_gate::MusicalNoiseGate;

use crate::audio::buffers::{MonoBuffer, MAX_BLOCK_FRAMES};
use crate::audio::dsp::db_to_linear;

pub const MIN_THRESHOLD_DB: f32 = -100.0;
pub const MAX_THRESHOLD_DB: f32 = 0.0;
pub const MAX_HYSTERESIS_DB: f32 = 40.0;
pub const MIN_ATTACK_MS: f32 = 0.1;
pub const MAX_ATTACK_MS: f32 = 500.0;
pub const MAX_HOLD_MS: u32 = 500;
pub const MIN_RELEASE_MS: u32 = 1;
pub const MAX_RELEASE_MS: u32 = 1_000;
pub const MIN_AUTO_MAX_MS: u32 = 50;
pub const MIN_DEPTH_DB: f32 = -80.0;
pub const MAX_DEPTH_DB: f32 = -6.0;
pub const MIN_LOW_CUT_HZ: u32 = 40;
pub const MAX_LOW_CUT_HZ: u32 = 200;

/// Fade between two gates, or between a gate and none.
const SWITCH_SECONDS: f32 = 0.010;
/// Time constant of the level the gate compares with its thresholds.
const LEVEL_SECONDS: f32 = 0.001;
/// A release lasts for this fall, at a constant rate in dB; below it, silence.
const RELEASE_DB: f32 = 120.0;
/// The last dB above the closing level, whose fall sets an automatic release.
/// With a smaller hysteresis, that of the hysteresis: every note that opens the
/// gate must cross it.
const FALL_DB: f32 = 6.0;
const MIN_FALL_DB: f32 = 1.0;
/// The release lasts this many times the fall of 6 dB.
const FALL_FACTOR: f32 = 4.0;
const MIN_AUTO_MS: f32 = 15.0;
/// A gate that takes more than 0.5 dB away counts as closed on the display.
const OPEN_GAIN: f32 = 0.944;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateKind {
    /// The gate of NeuralAmpModeler-rs, applied after the amp.
    NamRs,
    NamTui,
}

impl GateKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::NamRs => "NAM-RS",
            Self::NamTui => "NAM-TUI",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatePosition {
    BeforeAmp,
    AfterAmp,
}

impl GatePosition {
    pub fn label(self) -> &'static str {
        match self {
            Self::BeforeAmp => "BEFORE AMP",
            Self::AfterAmp => "AFTER AMP",
        }
    }
}

/// What the display shows of the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateState {
    Off,
    Open,
    Closed,
}

/// Gate settings, copied from the atomics once per block.  The defaults are
/// those of a new installation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GateSettings {
    pub enabled: bool,
    pub kind: GateKind,
    /// The threshold of the NeuralAmpModeler-rs gate.  Each gate has its own:
    /// the same value does not do the same thing in both.
    pub nam_threshold_db: f32,
    pub threshold_db: f32,
    pub position: GatePosition,
    pub hysteresis_db: f32,
    pub attack_ms: f32,
    pub hold_ms: u32,
    pub release_ms: u32,
    pub release_auto: bool,
    /// The slowest release the automatic one may choose.
    pub auto_max_ms: u32,
    /// The gain of a closed gate; `None` is silence.
    pub depth_db: Option<f32>,
    /// High-pass filter in front of the detector only; 0 is off.
    pub low_cut_hz: u32,
}

impl Default for GateSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            kind: GateKind::NamRs,
            nam_threshold_db: -60.0,
            threshold_db: -60.0,
            position: GatePosition::BeforeAmp,
            hysteresis_db: 6.0,
            attack_ms: 1.0,
            hold_ms: 30,
            release_ms: 200,
            release_auto: true,
            auto_max_ms: 400,
            depth_db: None,
            low_cut_hz: 0,
        }
    }
}

/// The three places a gate can be: ours before the amp, ours after it, and the
/// engine's.
const BEFORE: usize = 0;
const AFTER: usize = 1;
const NAM_AFTER: usize = 2;

/// How much of the gate at each place is applied.  Every weight moves over
/// 10 ms, so a switch does not click, and a gate only leaves once the next one
/// is in: a closed gate lets nothing through while it moves.
#[derive(Default)]
struct Blend {
    weights: [f32; 3],
}

impl Blend {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn runs(&self, place: usize, wanted: Option<usize>) -> bool {
        wanted == Some(place) || self.weights[place] > 0.0
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn advance(&mut self, wanted: Option<usize>, step: f32) {
        if let Some(place) = wanted {
            self.weights[place] = (self.weights[place] + step).min(1.0);
            if self.weights[place] < 1.0 {
                return;
            }
        }
        for (place, weight) in self.weights.iter_mut().enumerate() {
            if wanted != Some(place) {
                *weight = (*weight - step).max(0.0);
            }
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn gain(&self, place: usize, gain: f32) -> f32 {
        let weight = self.weights[place];
        if weight == 1.0 {
            gain
        } else {
            1.0 - weight * (1.0 - gain)
        }
    }
}

/// Second-order Butterworth high-pass filter.
#[derive(Default)]
pub(crate) struct LowCut {
    b0: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl LowCut {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub(crate) fn tune(&mut self, hz: f32, rate: f32) {
        let k = (std::f32::consts::PI * hz / rate).tan();
        let norm = 1.0 / (1.0 + std::f32::consts::SQRT_2 * k + k * k);
        self.b0 = norm;
        self.a1 = 2.0 * (k * k - 1.0) * norm;
        self.a2 = (1.0 - std::f32::consts::SQRT_2 * k + k * k) * norm;
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub(crate) fn next(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = -2.0 * self.b0 * x - self.a1 * y + self.z2;
        self.z2 = self.b0 * x - self.a2 * y;
        y
    }
}

/// The gate of nam-tui: a gate with hysteresis and hold, that fades at a
/// constant rate in dB.
///
/// An automatic release measures how long the guitar takes to lose the last
/// 6 dB above the closing level.  A muted string loses them in a few
/// milliseconds, and the gate closes at once; a ringing note takes its time,
/// and so does the gate.  When the guitar comes back above the closing level
/// during the fade, as beating strings do, the fade waits: the volume never
/// comes back up without a new note.
struct NamTuiGate {
    settings: Option<(GateSettings, u32)>,
    level_step: f32,
    fall_db: f32,
    floor_step: f32,
    open_power: f32,
    fall_power: f32,
    close_power: f32,
    attack_step: f32,
    hold: u32,
    floor: f32,
    low_cut: LowCut,

    power: f32,
    open: bool,
    /// Samples since the level was above the closing level, then above the
    /// start of the measured fall.
    since_close: u32,
    since_fall: u32,
    gain: f32,
    /// Gain of the release per sample.
    fade: f32,
}

impl NamTuiGate {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn new() -> Self {
        Self {
            settings: None,
            level_step: 0.0,
            fall_db: FALL_DB,
            floor_step: 0.0,
            open_power: 0.0,
            fall_power: 0.0,
            close_power: 0.0,
            attack_step: 0.0,
            hold: 0,
            floor: 0.0,
            low_cut: LowCut::default(),
            power: 0.0,
            open: false,
            since_close: 0,
            since_fall: 0,
            gain: 0.0,
            fade: 0.0,
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn configure(&mut self, settings: &GateSettings, rate: u32) {
        if self.settings == Some((*settings, rate)) {
            return;
        }
        self.settings = Some((*settings, rate));
        let hz = rate as f32;
        let close_db = settings.threshold_db - settings.hysteresis_db;
        self.level_step = level_step(hz);
        self.open_power = db_to_linear(settings.threshold_db).powi(2);
        self.close_power = db_to_linear(close_db).powi(2);
        self.fall_db = settings.hysteresis_db.clamp(MIN_FALL_DB, FALL_DB);
        self.fall_power = db_to_linear(close_db + self.fall_db).powi(2);
        self.floor_step = 1.0 / (SWITCH_SECONDS * hz);
        self.attack_step = 1_000.0 / (settings.attack_ms * hz);
        self.hold = samples(settings.hold_ms as f32, hz) as u32;
        self.floor = settings.depth_db.map_or(0.0, db_to_linear);
        self.low_cut.tune(settings.low_cut_hz as f32, hz);
        if !settings.release_auto {
            self.fade = fade_step(samples(settings.release_ms as f32, hz));
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn process(&mut self, input: &[f32], gains: &mut [f32], settings: &GateSettings, rate: u32) {
        self.configure(settings, rate);
        for (gain, sample) in gains.iter_mut().zip(input) {
            // The bound keeps the filter and the squares finite.
            let mut heard = if sample.is_nan() {
                0.0
            } else {
                sample.clamp(-1_000.0, 1_000.0)
            };
            if settings.low_cut_hz != 0 {
                heard = self.low_cut.next(heard);
            }
            self.power += self.level_step * (heard * heard - self.power);

            self.since_fall = next_count(self.since_fall, self.power >= self.fall_power);
            self.since_close = next_count(self.since_close, self.power >= self.close_power);
            let quiet = self.since_close > self.hold;
            if self.power >= self.open_power {
                self.open = true;
            } else if self.open && quiet {
                self.open = false;
                if settings.release_auto {
                    self.fade = self.automatic_fade(settings.auto_max_ms, rate);
                }
            }

            if self.open {
                self.gain = (self.gain + self.attack_step).min(1.0);
            } else if self.gain < self.floor {
                // Less depth on a closed gate: a change of setting, not a note.
                self.gain = (self.gain + self.floor_step).min(self.floor);
            } else if quiet {
                self.gain = (self.gain * self.fade).max(self.floor);
                if self.gain < 1.0e-6 {
                    self.gain = 0.0;
                }
            }
            *gain = self.gain;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn automatic_fade(&self, auto_max_ms: u32, rate: u32) -> f32 {
        let hz = rate as f32;
        let fall = self.since_fall.saturating_sub(self.since_close) as f32;
        let longest = samples(auto_max_ms as f32, hz);
        let release = FALL_FACTOR * fall * FALL_DB / self.fall_db;
        fade_step(release.clamp(samples(MIN_AUTO_MS, hz), longest))
    }
}

/// Smoothing of the detector's level, per sample.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub(crate) fn level_step(hz: f32) -> f32 {
    1.0 - (-1.0 / (LEVEL_SECONDS * hz)).exp()
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn next_count(count: u32, above: bool) -> u32 {
    if above {
        0
    } else {
        count.saturating_add(1)
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn samples(ms: f32, hz: f32) -> f32 {
    ms * hz / 1_000.0
}

/// The gain per sample that falls by [`RELEASE_DB`] over `length` samples.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn fade_step(length: f32) -> f32 {
    db_to_linear(-RELEASE_DB / length.max(1.0))
}

/// Both gates, and the gains of the current block.  Built with the audio
/// buffers, before the streams start: the gate of NeuralAmpModeler-rs allocates
/// its memory when it is created.
pub struct Gate {
    ours: NamTuiGate,
    nam: MusicalNoiseGate,
    blend: Blend,
    started: bool,
    gains_before: MonoBuffer,
    gains_after: MonoBuffer,
    ours_gains: MonoBuffer,
    nam_gains: MonoBuffer,
    before_applies: bool,
    after_applies: bool,
}

impl Default for Gate {
    fn default() -> Self {
        Self::new()
    }
}

impl Gate {
    pub fn new() -> Self {
        Self {
            ours: NamTuiGate::new(),
            nam: MusicalNoiseGate::new(48_000),
            blend: Blend::default(),
            started: false,
            gains_before: MonoBuffer::new(),
            gains_after: MonoBuffer::new(),
            ours_gains: MonoBuffer::new(),
            nam_gains: MonoBuffer::new(),
            before_applies: false,
            after_applies: false,
        }
    }

    /// Works out the gains of one block from the raw guitar.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn process(&mut self, input: &[f32], rate: u32, settings: &GateSettings) -> GateState {
        let len = input.len().min(MAX_BLOCK_FRAMES);
        let input = &input[..len];
        let wanted = match (settings.enabled, settings.kind, settings.position) {
            (false, _, _) => None,
            (true, GateKind::NamRs, _) => Some(NAM_AFTER),
            (true, GateKind::NamTui, GatePosition::BeforeAmp) => Some(BEFORE),
            (true, GateKind::NamTui, GatePosition::AfterAmp) => Some(AFTER),
        };
        if !self.started {
            // Nothing has played yet: no fade, and the gate starts closed.
            self.started = true;
            if let Some(place) = wanted {
                self.blend.weights[place] = 1.0;
            }
        }
        self.before_applies = self.blend.runs(BEFORE, wanted);
        let nam_runs = self.blend.runs(NAM_AFTER, wanted);
        self.after_applies = nam_runs || self.blend.runs(AFTER, wanted);
        let gains_before = &mut self.gains_before[..len];
        let gains_after = &mut self.gains_after[..len];
        let ours_gains = &mut self.ours_gains[..len];
        let nam_gains = &mut self.nam_gains[..len];

        // Ours always listens: between its two thresholds, only what came before
        // says whether it is open.
        self.ours.process(input, ours_gains, settings, rate);

        self.nam.ensure_sample_rate(rate);
        self.nam
            .set_threshold(f64::from(settings.nam_threshold_db), nam_runs);
        nam_gains.fill(1.0);
        if nam_runs {
            self.nam.process_trigger(input, &[], len, true);
            self.nam.apply_gain(nam_gains, &mut [], len, true);
        }

        let step = 1.0 / (SWITCH_SECONDS * rate as f32);
        for index in 0..len {
            self.blend.advance(wanted, step);
            let (ours, nam) = (ours_gains[index], nam_gains[index]);
            gains_before[index] = self.blend.gain(BEFORE, ours);
            gains_after[index] = self.blend.gain(AFTER, ours) * self.blend.gain(NAM_AFTER, nam);
        }

        let last = |gains: &[f32]| gains.last().copied().unwrap_or(1.0);
        if !settings.enabled {
            GateState::Off
        } else if last(gains_before) * last(gains_after) < OPEN_GAIN {
            GateState::Closed
        } else {
            GateState::Open
        }
    }

    /// Applies the block's gains to the guitar, in front of the amp.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn apply_before(&self, samples: &mut [f32]) {
        if self.before_applies {
            multiply(samples, &self.gains_before[..]);
        }
    }

    /// Applies the block's gains to the amp, in front of the cabinet.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn apply_after(&self, samples: &mut [f32]) {
        if self.after_applies {
            multiply(samples, &self.gains_after[..]);
        }
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn multiply(samples: &mut [f32], gains: &[f32]) {
    for (sample, gain) in samples.iter_mut().zip(gains) {
        *sample *= gain;
    }
}

#[cfg(test)]
#[path = "gate_tests.rs"]
#[allow(clippy::disallowed_methods, clippy::disallowed_macros)]
mod tests;
