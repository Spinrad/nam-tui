//! The noise gate: ours, or one of the four of NeuralAmpModeler-rs.
//!
//! All of them listen to the guitar before the amp and work out one gain per
//! sample.  The gain is then applied before the amp or after it.  Only `ECO`
//! and `CLASSIC` depend on the size of the blocks: they compare their level,
//! whole.

use neural_amp_modeler_rs::dsp::gate::{DynamicHysteresis, GateParams, GateState as ClassicState};
use neural_amp_modeler_rs::dsp::musical_gate::MusicalNoiseGate;
use neural_amp_modeler_rs::dsp::noise_gate::{NoiseGateMode, UnifiedNoiseGate};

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
pub const MIN_RATIO: f32 = 1.5;
pub const MAX_RATIO: f32 = 20.0;
/// The shortest fade that does not click.
pub const MIN_FADE_MS: u32 = 1;
pub const MAX_FADE_MS: u32 = 500;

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
#[repr(u8)]
pub enum GateKind {
    /// The gate of NeuralAmpModeler-rs, applied after the amp.
    NamRs,
    NamTui,
    /// Its expander: the further below the threshold, the lower.
    Expander,
    /// Its gate that lets the amp model stop during silence.
    Eco,
    /// The one it had before, which stops the model too, with its times to set.
    Classic,
}

impl GateKind {
    pub const ALL: [Self; 5] = [
        Self::NamRs,
        Self::NamTui,
        Self::Expander,
        Self::Eco,
        Self::Classic,
    ];

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::NamTui,
            2 => Self::Expander,
            3 => Self::Eco,
            4 => Self::Classic,
            _ => Self::NamRs,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NamRs => "NAM-RS (DEFAULT)",
            Self::NamTui => "NAM-TUI",
            Self::Expander => "EXPANDER (NAM-RS)",
            Self::Eco => "ECO (NAM-RS)",
            Self::Classic => "CLASSIC (NAM-RS)",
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
    /// Closed, and the amp model does not run.
    AmpStopped,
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
    pub expander_threshold_db: f32,
    /// At 2, what is 10 dB below the threshold comes out 5 dB lower still.
    pub expander_ratio: f32,
    pub eco_threshold_db: f32,
    pub classic_threshold_db: f32,
    pub classic_hysteresis_db: f32,
    pub classic_hold_ms: u32,
    /// The time to open, and to close.
    pub classic_fade_ms: u32,
    /// The gates of the engine hear the guitar after the Input gain, instead
    /// of as it leaves the interface.
    pub after_input: bool,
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
            expander_threshold_db: -60.0,
            expander_ratio: 2.0,
            eco_threshold_db: -60.0,
            classic_threshold_db: -60.0,
            // Those of the engine: 2048 and 256 samples at 48 kHz.
            classic_hysteresis_db: 10.0,
            classic_hold_ms: 43,
            classic_fade_ms: 5,
            after_input: false,
        }
    }
}

/// The places a gate can be: ours before the amp, ours after it, and the four
/// of the engine, always after.
const BEFORE: usize = 0;
const AFTER: usize = 1;
const NAM_AFTER: usize = 2;
const EXPANDER_AFTER: usize = 3;
const ECO_AFTER: usize = 4;
const CLASSIC_AFTER: usize = 5;

/// How much of the gate at each place is applied.  Every weight moves over
/// 10 ms, so a switch does not click, and a gate only leaves once the next one
/// is in: a closed gate lets nothing through while it moves.
#[derive(Default)]
struct Blend {
    weights: [f32; 6],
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

/// What the gates of one block need to know besides their settings.
#[derive(Clone, Copy)]
pub struct Around {
    pub input_gain: f32,
    /// How late the amp model is, in samples.
    pub amp_latency: usize,
}

/// Every gate, and the gains of the current block.  Built with the audio
/// buffers, before the streams start: the gates of NeuralAmpModeler-rs allocate
/// their memory when they are created.
pub struct Gate {
    ours: NamTuiGate,
    nam: MusicalNoiseGate,
    expander: UnifiedNoiseGate,
    expander_ran: bool,
    eco: UnifiedNoiseGate,
    eco_ran: bool,
    eco_last: f32,
    classic: DynamicHysteresis,
    classic_ran: bool,
    blend: Blend,
    started: bool,
    gains_before: MonoBuffer,
    gains_after: MonoBuffer,
    ours_gains: MonoBuffer,
    /// Those of the four gates of the engine.
    nam_gains: [MonoBuffer; 4],
    before_applies: bool,
    after_applies: bool,
    amp_stops: bool,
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
            expander: UnifiedNoiseGate::new(NoiseGateMode::ModernMusical, 48_000),
            expander_ran: false,
            eco: UnifiedNoiseGate::new(NoiseGateMode::EcoSilence, 48_000),
            eco_ran: false,
            eco_last: 1.0,
            classic: DynamicHysteresis::new(),
            classic_ran: false,
            blend: Blend::default(),
            started: false,
            gains_before: MonoBuffer::new(),
            gains_after: MonoBuffer::new(),
            ours_gains: MonoBuffer::new(),
            nam_gains: std::array::from_fn(|_| MonoBuffer::new()),
            before_applies: false,
            after_applies: false,
            amp_stops: false,
        }
    }

    /// Works out the gains of one block from the raw guitar.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn process(
        &mut self,
        input: &[f32],
        rate: u32,
        settings: &GateSettings,
        around: Around,
    ) -> GateState {
        let len = input.len().min(MAX_BLOCK_FRAMES);
        let input = &input[..len];
        let wanted = match (settings.enabled, settings.kind, settings.position) {
            (false, _, _) => None,
            (true, GateKind::NamRs, _) => Some(NAM_AFTER),
            (true, GateKind::NamTui, GatePosition::BeforeAmp) => Some(BEFORE),
            (true, GateKind::NamTui, GatePosition::AfterAmp) => Some(AFTER),
            (true, GateKind::Expander, _) => Some(EXPANDER_AFTER),
            (true, GateKind::Eco, _) => Some(ECO_AFTER),
            (true, GateKind::Classic, _) => Some(CLASSIC_AFTER),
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
        let expander_runs = self.blend.runs(EXPANDER_AFTER, wanted);
        let eco_runs = self.blend.runs(ECO_AFTER, wanted);
        let classic_runs = self.blend.runs(CLASSIC_AFTER, wanted);
        self.after_applies =
            nam_runs || expander_runs || eco_runs || classic_runs || self.blend.runs(AFTER, wanted);
        let gains_before = &mut self.gains_before[..len];
        let gains_after = &mut self.gains_after[..len];
        let ours_gains = &mut self.ours_gains[..len];
        let [nam_gains, expander_gains, eco_gains, classic_gains] = &mut self.nam_gains;
        let nam_gains = &mut nam_gains[..len];
        let expander_gains = &mut expander_gains[..len];
        let eco_gains = &mut eco_gains[..len];
        let classic_gains = &mut classic_gains[..len];
        let scale = if settings.after_input {
            around.input_gain
        } else {
            1.0
        };

        // Ours always listens: between its two thresholds, only what came before
        // says whether it is open.
        self.ours.process(input, ours_gains, settings, rate);

        self.nam.ensure_sample_rate(rate);
        self.nam
            .set_threshold(f64::from(settings.nam_threshold_db), nam_runs);
        nam_gains.fill(1.0);
        if nam_runs {
            self.nam
                .process_trigger_scaled(input, &[], len, true, f64::from(scale));
            self.nam.apply_gain(nam_gains, &mut [], len, true);
        }
        if self.expander.latency_align_samples() != around.amp_latency {
            self.expander.set_latency_align_samples(around.amp_latency);
        }
        if expander_runs {
            self.expander.set_ratio(settings.expander_ratio);
        }
        run_unified(
            (&mut self.expander, &mut self.expander_ran),
            (settings.expander_threshold_db, expander_runs),
            (input, scale),
            expander_gains,
        );
        run_unified(
            (&mut self.eco, &mut self.eco_ran),
            (settings.eco_threshold_db, eco_runs),
            (input, scale),
            eco_gains,
        );
        limit_steps(&mut self.eco_last, eco_gains);
        classic_gains.fill(1.0);
        if classic_runs {
            if !self.classic_ran {
                // Like ECO, it starts open: a note that rings is not cut.
                self.classic.reset();
            }
            run_classic(
                &mut self.classic,
                settings,
                rate,
                (input, scale),
                classic_gains,
            );
        }
        self.classic_ran = classic_runs;

        let step = 1.0 / (SWITCH_SECONDS * rate as f32);
        for index in 0..len {
            self.blend.advance(wanted, step);
            let ours = ours_gains[index];
            gains_before[index] = self.blend.gain(BEFORE, ours);
            gains_after[index] = self.blend.gain(AFTER, ours)
                * self.blend.gain(NAM_AFTER, nam_gains[index])
                * self.blend.gain(EXPANDER_AFTER, expander_gains[index])
                * self.blend.gain(ECO_AFTER, eco_gains[index])
                * self.blend.gain(CLASSIC_AFTER, classic_gains[index]);
        }
        // The gate can close in the middle of a block, whose start still sounds.
        let silent = (eco_runs && self.eco.should_skip_inference())
            || (classic_runs && self.classic.state() == ClassicState::Closed);
        self.amp_stops = silent && gains_after.iter().all(|gain| *gain == 0.0);

        let last = |gains: &[f32]| gains.last().copied().unwrap_or(1.0);
        if !settings.enabled {
            GateState::Off
        } else if self.amp_stops {
            GateState::AmpStopped
        } else if last(gains_before) * last(gains_after) < OPEN_GAIN {
            GateState::Closed
        } else {
            GateState::Open
        }
    }

    #[cfg(test)]
    pub fn expander_latency(&self) -> usize {
        self.expander.latency_align_samples()
    }

    /// True when nothing of the amp is heard in this block, so that its model
    /// need not run.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn amp_stops(&self) -> bool {
        self.amp_stops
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
fn run_unified(
    (gate, ran): (&mut UnifiedNoiseGate, &mut bool),
    (threshold_db, runs): (f32, bool),
    (input, scale): (&[f32], f32),
    gains: &mut [f32],
) {
    gains.fill(1.0);
    if runs || *ran {
        // Turning it on or off also makes it forget the past.
        gate.set_threshold(threshold_db, runs);
        *ran = runs;
    }
    if runs {
        gate.process_trigger(input, &[], input.len(), true, scale);
        gate.apply_gain(gains, &mut [], input.len(), true);
    }
}

/// What the engine does with its first gate, whose times are in samples.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn run_classic(
    gate: &mut DynamicHysteresis,
    settings: &GateSettings,
    rate: u32,
    (input, scale): (&[f32], f32),
    gains: &mut [f32],
) {
    let len = input.len();
    if len == 0 {
        return;
    }
    let count = |ms: u32| samples(ms as f32, rate as f32).round() as usize;
    let open_db = settings.classic_threshold_db;
    let close_db = open_db - settings.classic_hysteresis_db;
    // The last value only serves a stereo input.
    let params = GateParams::new(
        open_db,
        close_db,
        count(settings.classic_hold_ms),
        count(settings.classic_fade_ms.max(MIN_FADE_MS)),
        0.0,
    );
    let sum: f32 = input.iter().map(|x| (x * scale) * (x * scale)).sum();
    let power = if sum.is_finite() {
        sum / len as f32
    } else {
        0.0
    };
    let [open, close] = [open_db, close_db].map(|db| db_to_linear(db).powi(2));
    gate.update(power, open, close, &params, len);
    gate.apply_gain_rt(gains, len);
}

/// The gate of the engine jumps when a note comes during its fade-out.  Its own
/// fades, 1 ms at the shortest, are slower than this.
const ECO_STEP: f32 = 0.04;

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn limit_steps(last: &mut f32, gains: &mut [f32]) {
    for gain in gains {
        *gain = gain.clamp(*last - ECO_STEP, *last + ECO_STEP);
        *last = *gain;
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
