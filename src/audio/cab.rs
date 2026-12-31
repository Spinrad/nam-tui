//! Cabinet IR slot owned by the audio thread.

use std::path::Path;
use std::sync::atomic::Ordering;

use neural_amp_modeler_rs::dsp::cabsim::adapter::{CabSimAdapter, CabSimPairError};
use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;
use neural_amp_modeler_rs::dsp::cabsim::level_policy::IrLevelPolicy;
use neural_amp_modeler_rs::dsp::cabsim::loader::CabSimLoadedIr;
use neural_amp_modeler_rs::loader::nam_json::LinearImplementation;
use neural_amp_modeler_rs::models::linear::{LinearMode, LinearModel};
use neural_amp_modeler_rs::models::linear_fft::LinearFftState;
use neural_amp_modeler_rs::models::{NamModel, StaticModel};
use neural_amp_modeler_rs::prelude::SystemSnapshot;

use crate::audio::align::{ir_align_or_log, measure_ir_delay};
use crate::audio::{MAX_BLOCK, MAX_MODEL_BLOCK};
use crate::ipc::{Consumer, ModelPath, Producer};
use crate::irs::{IrEngine, IrNormalize, IrShape};
use crate::models::is_nam_file;
use crate::nam::loader::load_model_blocking;
use crate::nam::{
    LoadChoices, LoadKind, LoadOutcome, LoadRequest, OutputMode, DEFAULT_INTERFACE_DBU,
};
use crate::shared::EngineShared;

/// 10 ms at 48 kHz, applied per sample.
const CAB_FADE_FRAMES: usize = 480;
/// Part of an IR convolved directly, and FFT partition of the rest, in samples.
///
/// Measured on a Ryzen 5 3500U with IRs of 1024 to 24,000 samples and blocks of
/// 32 to 128: the best compromise between the mean cost and the FFT peaks.
const CAB_PARTITION: usize = 128;

/// Longest zero-weight warm-up, in samples: about 170 ms at 48 kHz.
///
/// A new IR must run silently for as much of its length as the cap allows, so
/// the convolution has the input history its first output depends on.  The cap
/// keeps an unusually long IR from delaying every cabinet change by more than
/// about 170 ms; past it the fade starts with only part of the tail fed in,
/// which is the smallest error this latency bound allows.
const CAB_WARMUP_MAX: usize = 8192;

/// Loads, aligns and builds one cabinet off the real-time thread, from a `.wav`
/// IR or a `.nam` model, with the latency that the dry signal has to follow:
/// the start of the IR, and what its engine adds.  The interface and the offline renderer share this
/// exact path; the messages are the ones the interface reports in its status
/// line.
pub(crate) fn build_cab_convolver(
    path: &Path,
    shape: impl Into<IrShape>,
    rate: u32,
    engine: &EngineShared,
) -> Result<(Box<CabConvolver>, u32), String> {
    let shape = shape.into();
    let failed = |error: String| {
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy())
            .unwrap_or_else(|| path.to_string_lossy());
        format!("IR loading: {name}: {error}")
    };
    if is_nam_file(path) {
        return build_nam_cab(path, rate, engine).map_err(failed);
    }
    let mut samples = load_ir(path, shape.normalize, rate).map_err(failed)?;
    let ir_align_samples = ir_align_or_log(engine, measure_ir_delay(&samples, rate));
    // After the level is set: a cut takes away, and brings nothing else up.
    shape.cuts.apply(&mut samples, rate);
    let cab = CabConvolver::with_engine(&samples, shape.engine)?;
    let latency = ir_align_samples + cab.added_latency();
    Ok((Box::new(cab), latency))
}

/// Reads a mono `.wav` IR, at `rate` and at the level `normalize` asks for.
pub(crate) fn load_ir(path: &Path, normalize: IrNormalize, rate: u32) -> Result<Vec<f32>, String> {
    let policy = match normalize {
        IrNormalize::Off | IrNormalize::Loudness => IrLevelPolicy::Preserved,
        IrNormalize::Peak => IrLevelPolicy::PeakNormalized,
        IrNormalize::LoudnessNamRs => IrLevelPolicy::LoudnessNormalized,
        IrNormalize::Rms => IrLevelPolicy::RmsNormalized,
        IrNormalize::Legacy => IrLevelPolicy::LegacyNamPlugin,
    };
    let ir = CabSimLoadedIr::load_from_path(path, rate, policy).map_err(|error| match error {
        CabSimPairError::Ir(error) => error.to_string(),
        error => error.to_string(),
    })?;
    // Playing the left channel alone would be a silent loss.
    if ir.samples_r.is_some() {
        return Err("stereo IRs are not supported: nam-tui processes a mono signal".to_string());
    }
    let mut samples = ir.samples_l;
    if normalize == IrNormalize::Loudness {
        let level = guitar_band_level(&samples, rate);
        // A silent IR stays silent.
        let gain = if level > 0.0 { 1.0 / level } else { 1.0 };
        for sample in &mut samples {
            *sample = (f64::from(*sample) * gain) as f32;
        }
    }
    Ok(samples)
}

/// Gain of an IR for pink noise between 80 Hz and 5 kHz: the RMS of its
/// response over frequencies spread evenly on a log scale.  Loud guitar tones
/// weigh the lows and mids like that; white noise, or the energy of the IR,
/// would let the presence of a cabinet decide its level.
fn guitar_band_level(samples: &[f32], rate: u32) -> f64 {
    const POINTS: u32 = 144;
    let mut power = 0.0;
    for point in 0..POINTS {
        let position = f64::from(point) / f64::from(POINTS - 1);
        let frequency = 80.0 * (5_000.0f64 / 80.0).powf(position);
        // Goertzel: one frequency, without a sine per sample.
        let angle = 2.0 * std::f64::consts::PI * frequency / f64::from(rate);
        let coefficient = 2.0 * angle.cos();
        let (mut previous, mut before) = (0.0f64, 0.0f64);
        for sample in samples {
            let current = f64::from(*sample) + coefficient * previous - before;
            before = previous;
            previous = current;
        }
        power += previous * previous + before * before - coefficient * previous * before;
    }
    (power.max(0.0) / f64::from(POINTS)).sqrt()
}

/// Builds a cabinet from a `.nam` file, at the level of the file.  A `Linear`
/// model is an IR and runs like one; any other runs as a second model.
fn build_nam_cab(
    path: &Path,
    rate: u32,
    engine: &EngineShared,
) -> Result<(Box<CabConvolver>, u32), String> {
    let request = LoadRequest {
        path: ModelPath::from_path(path).ok_or("path too long")?,
        quality: 1.0,
        kind: LoadKind::User,
        calibrate_input: false,
        output_mode: OutputMode::Raw,
        oversample: 0,
        layers: 0,
        choices: LoadChoices::default(),
        interface_dbu: DEFAULT_INTERFACE_DBU,
    };
    // The loader reports its progress in the shared state: give it its own, so
    // that the header keeps showing the amp model.
    let progress = EngineShared::new();
    progress.loader_running.store(true, Ordering::Release);
    let system = SystemSnapshot::capture();
    let loaded = match load_model_blocking(&system, &progress, request, rate, MAX_MODEL_BLOCK) {
        LoadOutcome::Loaded(loaded) => loaded,
        LoadOutcome::Failed { message, .. } => return Err(message.display()),
    };
    if loaded.sample_rate != rate {
        return Err(format!(
            "a .nam cabinet must run at {rate} Hz, this one runs at {} Hz",
            loaded.sample_rate
        ));
    }
    let StaticModel::Linear(linear) = loaded.model.as_ref() else {
        return Ok((Box::new(CabConvolver::from_model(loaded.model)), 0));
    };
    // NeuralAmpModeler-rs keeps the weights reversed.
    let samples: Vec<f32> = linear.weights.iter().rev().copied().collect();
    let ir_align_samples = ir_align_or_log(engine, measure_ir_delay(&samples, rate));
    let cab = CabConvolver::with_bias(&samples, linear.bias)?;
    Ok((Box::new(cab), ir_align_samples))
}

/// The direct part of a convolution reads the end of the reversed IR, and
/// NeuralAmpModeler-rs wants it aligned: silence at the end makes up a whole number of cache
/// lines.
fn padded(samples: &[f32]) -> Vec<f32> {
    let mut ir = samples.to_vec();
    ir.resize(samples.len().next_multiple_of(16), 0.0);
    ir
}

enum CabEngine {
    Ir(LinearModel),
    Blocks(CabSimAdapter),
    Model(Box<StaticModel>),
}

/// One cabinet, ready to run: an IR, or a model.  It adds no delay, except an
/// IR on [`ConvEngine`].
///
/// With [`IrEngine::NamTui`], the first [`CAB_PARTITION`] samples of the IR are convolved directly, the
/// rest by FFT, one partition ahead; an IR of fewer than two partitions runs
/// entirely in the direct part.  NeuralAmpModeler-rs by itself takes the
/// largest power of two up to half the IR, which makes the direct part and the
/// FFT peaks of a long IR expensive; this partition is chosen through the
/// model's public fields.
pub struct CabConvolver {
    engine: CabEngine,
    /// Samples needed to fill the memory of the cabinet: the length of an IR
    /// as loaded.
    memory: usize,
    /// Copy of the input: the engine does not work in place.
    input: Vec<f32>,
}

impl CabConvolver {
    /// Builds the convolution off the real-time thread.
    pub fn new(samples: &[f32]) -> Result<Self, String> {
        Self::with_engine(samples, IrEngine::NamTui)
    }

    fn with_engine(samples: &[f32], engine: IrEngine) -> Result<Self, String> {
        match engine {
            IrEngine::NamTui => Self::with_bias(samples, 0.0),
            IrEngine::Auto => Self::linear(samples, LinearImplementation::Auto),
            IrEngine::Direct => Self::linear(samples, LinearImplementation::Direct),
            IrEngine::Blocks32 => Self::in_blocks(samples, 32),
            IrEngine::Blocks64 => Self::in_blocks(samples, 64),
            IrEngine::Blocks128 => Self::in_blocks(samples, 128),
            IrEngine::Blocks256 => Self::in_blocks(samples, 256),
        }
    }

    /// Our own way to cut an IR, on the convolution of the engine.
    fn with_bias(samples: &[f32], bias: f32) -> Result<Self, String> {
        let ir = padded(samples);
        let mut model = LinearModel::new(ir.clone(), bias, LinearImplementation::Direct)
            .map_err(|error| format!("IR: {error}"))?;
        if ir.len() >= 2 * CAB_PARTITION {
            let state =
                LinearFftState::new(CAB_PARTITION, &ir).map_err(|error| format!("IR: {error}"))?;
            model.implementation = LinearImplementation::Fft;
            model.mode = LinearMode::Fft(Box::new(state));
        }
        Self::from_linear(model, samples.len())
    }

    /// The convolution of the engine, cut as it chooses.
    fn linear(samples: &[f32], implementation: LinearImplementation) -> Result<Self, String> {
        let model = LinearModel::new(padded(samples), 0.0, implementation)
            .map_err(|error| format!("IR: {error}"))?;
        Self::from_linear(model, samples.len())
    }

    fn from_linear(model: LinearModel, length: usize) -> Result<Self, String> {
        // An invalid state would play silence without a word.
        if !model.validate_state() {
            return Err("IR: the convolution refused this length".to_string());
        }
        Ok(Self::ready(CabEngine::Ir(model), length))
    }

    fn in_blocks(samples: &[f32], block: usize) -> Result<Self, String> {
        let adapter = ConvEngine::new(samples, block)
            .and_then(|engine| CabSimAdapter::new(Box::new(engine)))
            .map_err(|error| format!("IR: {error}"))?;
        // What it still holds comes out one block late.
        Ok(Self::ready(
            CabEngine::Blocks(adapter),
            samples.len() + block,
        ))
    }

    fn ready(engine: CabEngine, memory: usize) -> Self {
        let mut convolver = Self {
            engine,
            memory,
            input: vec![0.0; MAX_BLOCK as usize],
        };
        // The first block makes NeuralAmpModeler-rs detect the CPU: do it here, not on the
        // audio thread.
        convolver.process_block(&mut [0.0]);
        convolver.reset();
        convolver
    }

    /// How much later the engine of the cabinet lets the sound out, in samples.
    fn added_latency(&self) -> u32 {
        match &self.engine {
            CabEngine::Blocks(adapter) => adapter.latency_samples() as u32,
            CabEngine::Ir(_) | CabEngine::Model(_) => 0,
        }
    }

    /// Wraps a model that the loader has already run and settled.
    fn from_model(model: Box<StaticModel>) -> Self {
        Self {
            memory: model.prewarm_samples(),
            engine: CabEngine::Model(model),
            input: vec![0.0; MAX_BLOCK as usize],
        }
    }

    /// Runs one block in place.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn process_block(&mut self, samples: &mut [f32]) {
        if let CabEngine::Blocks(adapter) = &mut self.engine {
            adapter.process_block(samples, None);
            return;
        }
        for chunk in samples.chunks_mut(self.input.len()) {
            let input = &mut self.input[..chunk.len()];
            input.copy_from_slice(chunk);
            match &mut self.engine {
                CabEngine::Ir(model) => NamModel::process(model, input, chunk),
                CabEngine::Model(model) => model.process(input, chunk),
                CabEngine::Blocks(_) => {}
            }
        }
    }

    /// Samples a new cabinet runs at zero weight before its fade-in: its
    /// memory, up to the 8192-sample cap.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn warmup_frames(&self) -> usize {
        self.memory.min(CAB_WARMUP_MAX)
    }

    /// Forgets the past input.  A model keeps it: clearing one costs too much
    /// for the audio thread, and the warm-up replaces it before it is heard.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn reset(&mut self) {
        match &mut self.engine {
            CabEngine::Ir(model) => model.reset(0, 0),
            CabEngine::Blocks(adapter) => adapter.reset(),
            CabEngine::Model(_) => {}
        }
    }
}

/// Command sent from the UI to the audio thread.  `Clear` removes the active
/// IR without allocating on the audio thread.
pub enum CabCommand {
    /// Installs `convolver`.  `ir_align_samples` is the delay of the IR's own
    /// start, and that of its engine, which the dry signal follows.
    Set {
        convolver: Box<CabConvolver>,
        ir_align_samples: u32,
    },
    Clear,
}

pub struct CabSlot<'a> {
    current: Option<Box<CabConvolver>>,
    fading: Option<Box<CabConvolver>>,
    fade_remaining: usize,
    warmup_remaining: usize,
    current_ir_align: u32,
    fading_ir_align: u32,
    warmed: bool,
    level: f32,
    scratch: Vec<f32>,
    /// The dry input of the current block.  A cutoff during a crossfade mixes
    /// the cabinet output down to it; `scratch` is processed in place by the
    /// fading IR, so the dry signal needs its own preallocated buffer.
    dry_scratch: Vec<f32>,
    /// See [`CabSlot::hold_removal`].
    removal_held: bool,
    /// A `Clear` was read and its fade has not started.
    removal_pending: bool,
    parking: [Option<Box<CabConvolver>>; 2],
    leaks: u64,
    retired: &'a mut Producer<Box<CabConvolver>, 4>,
}

impl<'a> CabSlot<'a> {
    pub fn new(retired: &'a mut Producer<Box<CabConvolver>, 4>) -> Self {
        Self {
            current: None,
            fading: None,
            fade_remaining: 0,
            warmup_remaining: 0,
            current_ir_align: 0,
            fading_ir_align: 0,
            warmed: false,
            level: 0.0,
            scratch: vec![0.0; MAX_BLOCK as usize],
            dry_scratch: vec![0.0; MAX_BLOCK as usize],
            removal_held: false,
            removal_pending: false,
            parking: std::array::from_fn(|_| None),
            leaks: 0,
            retired,
        }
    }

    /// Installs an IR already at full weight for the offline render.
    ///
    /// A render starts with zero input history, so the convolution is exact
    /// from the first sample: it needs neither the session warm-up nor a fade.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn install_active_for_render(
        &mut self,
        convolver: Box<CabConvolver>,
        ir_align_samples: u32,
    ) {
        if let Some(old) = self.current.take() {
            self.retire(old);
        }
        if let Some(old) = self.fading.take() {
            self.retire(old);
        }
        self.current = Some(convolver);
        self.current_ir_align = ir_align_samples;
        self.fading_ir_align = 0;
        self.fade_remaining = 0;
        self.warmup_remaining = 0;
        self.level = 1.0;
        self.warmed = true;
    }

    /// Applies pending UI commands without allocating in the audio path.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn poll(&mut self, requests: &mut Consumer<CabCommand, 2>) {
        self.drain_parking();
        while !self.transition_active() {
            let Some(command) = requests.pop() else {
                break;
            };
            match command {
                CabCommand::Set {
                    convolver: new,
                    ir_align_samples,
                } => {
                    self.removal_pending = false;
                    if self.level == 0.0 && self.fading.is_none() {
                        if let Some(old) = self.current.take() {
                            self.retire(old);
                        }
                        self.current = Some(new);
                        self.current_ir_align = ir_align_samples;
                        self.warmup_remaining = 0;
                        self.warmed = false;
                    } else {
                        let had_current = self.current.is_some();
                        self.start_fade();
                        self.warmup_remaining = if had_current { new.warmup_frames() } else { 0 };
                        self.current = Some(new);
                        self.current_ir_align = ir_align_samples;
                        if !had_current {
                            self.level = 0.0;
                            self.warmed = false;
                        }
                    }
                }
                CabCommand::Clear => self.removal_pending = true,
            }
        }
        if self.removal_pending && !self.removal_held && !self.transition_active() {
            self.removal_pending = false;
            self.remove();
        }
    }

    /// Fades the current IR out, or retires it at once when it is not heard.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn remove(&mut self) {
        if self.level == 0.0 && self.fading.is_none() {
            if let Some(old) = self.current.take() {
                self.retire(old);
            }
            self.current_ir_align = 0;
            self.warmup_remaining = 0;
            self.warmed = false;
        } else {
            self.start_fade();
            self.current = None;
            self.current_ir_align = 0;
            self.warmup_remaining = 0;
        }
    }

    /// While `held`, a `Clear` waits; a `Set` read meanwhile replaces it.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn hold_removal(&mut self, held: bool) {
        self.removal_held = held;
    }

    /// True when the cabinet has some weight in the output.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_heard(&self) -> bool {
        self.level > 0.0
    }

    /// True while a cabinet is on its way from the dry signal to full weight.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_arriving(&self, enabled: bool) -> bool {
        enabled && self.current.is_some() && self.level < 1.0
    }

    /// True while a fade or a level ramp is running: new IR commands wait.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn transition_active(&self) -> bool {
        self.fading.is_some() || (self.level > 0.0 && self.level < 1.0)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn start_fade(&mut self) {
        if let Some(previous_fade) = self.fading.take() {
            self.retire(previous_fade);
        }
        self.fading_ir_align = 0;
        if let Some(old) = self.current.take() {
            self.fading = Some(old);
            self.fading_ir_align = self.current_ir_align;
            self.current_ir_align = 0;
            self.fade_remaining = CAB_FADE_FRAMES;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn drain_parking(&mut self) {
        for slot in &mut self.parking {
            let Some(cab) = slot.take() else { continue };
            if let Err(cab) = self.retired.push(cab) {
                *slot = Some(cab);
                break;
            }
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn retire(&mut self, cab: Box<CabConvolver>) {
        if let Err(cab) = self.retired.push(cab) {
            if let Some(slot) = self.parking.iter_mut().find(|slot| slot.is_none()) {
                *slot = Some(cab);
            } else {
                // Last resort: never free an IR on the audio thread.
                self.leaks = self.leaks.saturating_add(1);
                std::mem::forget(cab);
            }
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn parking_leaks(&self) -> u64 {
        self.leaks
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn process(&mut self, samples: &mut [f32], enabled: bool) {
        let len = samples.len();
        if self.fading.is_none() {
            if len > self.scratch.len() {
                if let Some(cab) = self.current.as_deref_mut() {
                    cab.process_block(samples);
                }
                return;
            }
            let target = if enabled { 1.0 } else { 0.0 };
            if target > self.level && self.level == 0.0 && !self.warmed {
                self.warmup_remaining = self.current.as_ref().map_or(0, |cab| cab.warmup_frames());
                self.warmed = true;
            }
            if (self.level - target).abs() <= f32::EPSILON && self.warmup_remaining == 0 {
                if self.level >= 1.0 {
                    if let Some(cab) = self.current.as_deref_mut() {
                        cab.process_block(samples);
                    }
                }
                return;
            }

            self.scratch[..len].copy_from_slice(samples);
            if let Some(cab) = self.current.as_deref_mut() {
                cab.process_block(&mut self.scratch[..len]);
            }
            let step = 1.0 / CAB_FADE_FRAMES as f32;
            // A disabled cabinet can still be in its initial warm-up with
            // target == level == 0; `>` and `>=` then pick opposite ramps,
            // covered by `disabling_during_the_initial_warmup_stays_dry`.
            let direction = if target > self.level { 1.0 } else { -1.0 };
            let start_level = self.level;
            let mut warmup_here = 0usize;
            for (index, sample) in samples.iter_mut().enumerate() {
                let dry = *sample;
                if self.warmup_remaining > 0 {
                    *sample = dry;
                    self.warmup_remaining -= 1;
                    warmup_here += 1;
                } else {
                    let ramp_index = index - warmup_here;
                    let mix = (start_level + direction * step * ramp_index as f32).clamp(0.0, 1.0);
                    *sample = dry * (1.0 - mix) + self.scratch[index] * mix;
                }
            }
            let ramp_samples = len - warmup_here;
            self.level = (start_level + direction * step * ramp_samples as f32).clamp(0.0, 1.0);
            if target == 0.0 {
                if self.level <= step {
                    self.level = 0.0;
                }
                if self.level == 0.0 {
                    if let Some(cab) = self.current.as_mut() {
                        cab.reset();
                    }
                    self.warmed = false;
                }
            }
            return;
        }

        if len > self.scratch.len() {
            // Contract guard: never allocate or panic on the audio thread.
            if let Some(cab) = self.current.as_deref_mut() {
                cab.process_block(samples);
            }
            self.retire_fading();
            return;
        }

        // Keep the dry input: the fading IR is processed in place in
        // `scratch`, and a cutoff during the crossfade must mix the cabinet
        // output back down to the dry signal.  Both buffers are filled before
        // either IR overwrites the block.
        self.scratch[..len].copy_from_slice(samples);
        self.dry_scratch[..len].copy_from_slice(samples);
        let (current, fading) = (self.current.as_deref_mut(), self.fading.as_deref_mut());
        if let Some(cab) = current {
            cab.process_block(samples);
        }
        if let Some(cab) = fading {
            cab.process_block(&mut self.scratch[..len]);
        }
        if enabled && self.level == 1.0 {
            // Fully on: the crossfade keeps the whole cabinet at weight one,
            // exactly as it did before this cutoff path existed.
            for (index, sample) in samples.iter_mut().enumerate() {
                let new = *sample;
                let old = self.scratch[index];
                if self.warmup_remaining > 0 {
                    *sample = old;
                    self.warmup_remaining -= 1;
                } else {
                    let mix =
                        (1.0 - self.fade_remaining as f32 / CAB_FADE_FRAMES as f32).clamp(0.0, 1.0);
                    *sample = new * mix + old * (1.0 - mix);
                    if self.fade_remaining > 0 {
                        self.fade_remaining -= 1;
                    }
                }
            }
        } else {
            // A cutoff starts its 480-sample ramp on the first sample of this
            // block, even with a warm-up or a crossfade still running: the
            // weight leaves the current output and reaches the dry signal.
            // A re-enable before that ramp settled follows the same path up.
            let target = if enabled { 1.0 } else { 0.0 };
            let step = 1.0 / CAB_FADE_FRAMES as f32;
            // >= is equivalent to > here: (1, 1) is handled by the full-on
            // branch, and a fade starts at level 1, so level 0 never gets here.
            let direction = if target > self.level { 1.0 } else { -1.0 };
            let mut level = self.level;
            for (index, sample) in samples.iter_mut().enumerate() {
                let new = *sample;
                let old = self.scratch[index];
                let dry = self.dry_scratch[index];
                let cabinet = if self.warmup_remaining > 0 {
                    self.warmup_remaining -= 1;
                    old
                } else {
                    let mix =
                        (1.0 - self.fade_remaining as f32 / CAB_FADE_FRAMES as f32).clamp(0.0, 1.0);
                    if self.fade_remaining > 0 {
                        self.fade_remaining -= 1;
                    }
                    new * mix + old * (1.0 - mix)
                };
                *sample = dry + level * (cabinet - dry);
                level = (level + direction * step).clamp(0.0, 1.0);
            }
            self.level = level;
            if target == 0.0 && self.level <= step {
                self.level = 0.0;
            }
            if target == 0.0 && self.level == 0.0 {
                self.finish_deactivation();
                return;
            }
        }
        if self.warmup_remaining == 0 && self.fade_remaining == 0 {
            self.finish_fade();
        }
    }

    /// Ends a cutoff that started during an IR change: the fading IR is
    /// retired, and the last IR chosen stays current, reset, so the next
    /// activation warms it up from silence.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn finish_deactivation(&mut self) {
        if let Some(old) = self.fading.take() {
            self.retire(old);
        }
        self.fade_remaining = 0;
        self.warmup_remaining = 0;
        if let Some(cab) = self.current.as_mut() {
            cab.reset();
        } else {
            self.current_ir_align = 0;
        }
        self.level = 0.0;
        self.warmed = false;
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn finish_fade(&mut self) {
        if let Some(old) = self.fading.take() {
            self.retire(old);
        }
        self.fading_ir_align = 0;
        self.warmup_remaining = 0;
        if self.current.is_none() {
            self.level = 0.0;
            self.current_ir_align = 0;
            self.warmed = false;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn retire_fading(&mut self) {
        if let Some(old) = self.fading.take() {
            self.retire(old);
        }
        self.fading_ir_align = 0;
        self.warmup_remaining = 0;
        if self.current.is_none() {
            self.level = 0.0;
            self.current_ir_align = 0;
            self.warmed = false;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn latency(&self, enabled: bool) -> u32 {
        if !enabled {
            return 0;
        }
        if self.current.is_some() {
            self.current_ir_align
        } else if self.fading.is_some() {
            self.fading_ir_align
        } else {
            0
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_active(&self, enabled: bool) -> bool {
        (enabled || self.level > 0.0) && (self.current.is_some() || self.fading.is_some())
    }
}

impl Drop for CabSlot<'_> {
    fn drop(&mut self) {
        self.drain_parking();
        for cab in [self.current.take(), self.fading.take()]
            .into_iter()
            .flatten()
        {
            if let Err(cab) = self.retired.push(cab) {
                std::mem::forget(cab);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alloc_audit;
    use crate::ipc::SpscQueue;

    fn convolver(gain: f32) -> Box<CabConvolver> {
        let mut ir = vec![0.0f32; 128];
        ir[0] = gain;
        Box::new(CabConvolver::new(&ir).expect("convolver"))
    }

    #[test]
    fn ir_loading_error_names_the_file() {
        let directory =
            std::env::temp_dir().join(format!("nam-tui-cab-missing-{}", std::process::id()));
        let path = directory.join("missing.wav");
        let _ = std::fs::remove_file(&path);
        let engine = EngineShared::new();
        let error = match build_cab_convolver(&path, IrNormalize::Off, 48_000, &engine) {
            Ok(_) => panic!("a missing IR must fail"),
            Err(error) => error,
        };
        assert_eq!(
            error,
            "IR loading: missing.wav: No such file or directory (os error 2)"
        );
    }

    const ENGINES: [(IrEngine, usize); 7] = [
        (IrEngine::NamTui, 0),
        (IrEngine::Auto, 0),
        (IrEngine::Direct, 0),
        (IrEngine::Blocks32, 32),
        (IrEngine::Blocks64, 64),
        (IrEngine::Blocks128, 128),
        (IrEngine::Blocks256, 256),
    ];

    /// Against the sum of products, for a short IR and for one that takes
    /// several parts in every engine, in blocks of any size.
    #[test]
    fn every_ir_engine_gives_the_convolution_at_its_latency() {
        let input = noise(4_000, 7);
        for length in [60, 1_500] {
            let decay = |(n, x): (usize, f32)| x * (-(n as f32) * 5.0 / length as f32).exp();
            let ir: Vec<f32> = noise(length, 3)
                .into_iter()
                .enumerate()
                .map(decay)
                .collect();
            let expected: Vec<f64> = (0..input.len())
                .map(|n| {
                    let taps = ir.iter().take(n + 1).enumerate();
                    taps.map(|(k, tap)| f64::from(*tap) * f64::from(input[n - k]))
                        .sum()
                })
                .collect();
            for (engine, latency) in ENGINES {
                let mut cab = CabConvolver::with_engine(&ir, engine).expect("convolver");
                assert_eq!(cab.added_latency() as usize, latency, "{engine:?}");
                assert_eq!(cab.warmup_frames(), length + latency, "{engine:?}");
                let mut output = input.clone();
                let mut rest = output.as_mut_slice();
                let before = (alloc_audit::allocations(), alloc_audit::deallocations());
                alloc_audit::enter_audio();
                // The reset must leave nothing of what was played before.
                cab.process_block(&mut [0.5; 700]);
                cab.reset();
                for size in [1, 32, 100, 128, 1_024].into_iter().cycle() {
                    let (block, after) = rest.split_at_mut(size.min(rest.len()));
                    cab.process_block(block);
                    if after.is_empty() {
                        break;
                    }
                    rest = after;
                }
                alloc_audit::leave_audio();
                let after = (alloc_audit::allocations(), alloc_audit::deallocations());
                assert_eq!(before, after, "{engine:?}");
                assert!(output[..latency].iter().all(|x| *x == 0.0), "{engine:?}");
                for (n, expected) in expected[..input.len() - latency].iter().enumerate() {
                    let error = (f64::from(output[n + latency]) - expected).abs();
                    assert!(error < 1.0e-4, "{engine:?}, {length}, {n}: {error}");
                }
            }
        }
    }

    #[test]
    fn the_latency_of_a_cabinet_counts_its_engine() {
        let path = std::env::temp_dir().join(format!("nam-tui-ir-{}.wav", std::process::id()));
        let mut ir = vec![0.0f32; 512];
        ir[9] = 0.5;
        crate::wav::write_float32_mono(&path, &ir, 48_000).expect("write IR");
        for (engine, latency) in ENGINES {
            let shape = IrShape {
                engine,
                ..IrShape::default()
            };
            let engine_shared = EngineShared::new();
            let (_, total) =
                build_cab_convolver(&path, shape, 48_000, &engine_shared).expect("cabinet");
            assert_eq!(total as usize, 9 + latency, "{engine:?}");
        }
        let _ = std::fs::remove_file(&path);
    }

    /// The engine reads stereo IRs since 5.0; playing the left channel alone
    /// would be a silent loss.
    #[test]
    fn a_stereo_ir_is_refused() {
        let path = std::env::temp_dir().join(format!("nam-tui-stereo-{}.wav", std::process::id()));
        crate::wav::write_float32_mono(&path, &[0.5; 64], 48_000).expect("write IR");
        let mut bytes = std::fs::read(&path).expect("read IR");
        // The same samples, declared as 32 frames of two channels.
        bytes[22..24].copy_from_slice(&2u16.to_le_bytes());
        bytes[28..32].copy_from_slice(&(48_000u32 * 8).to_le_bytes());
        bytes[32..34].copy_from_slice(&8u16.to_le_bytes());
        std::fs::write(&path, bytes).expect("write stereo IR");
        let error = load_ir(&path, IrNormalize::Off, 48_000).expect_err("stereo");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            error,
            "stereo IRs are not supported: nam-tui processes a mono signal"
        );
    }

    #[test]
    fn ir_loading_error_keeps_the_whole_path_without_a_file_name() {
        let engine = EngineShared::new();
        let error = match build_cab_convolver(Path::new("/"), IrNormalize::Off, 48_000, &engine) {
            Ok(_) => panic!("the root path cannot be an IR"),
            Err(error) => error,
        };
        assert!(
            error.starts_with("IR loading: /: "),
            "the error does not name the whole path: {error}"
        );
    }

    #[test]
    fn slot_applies_ir_only_when_enabled() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: convolver(0.5),
            })
            .is_ok());
        slot.poll(&mut requests_rx);

        // A constant input makes the dry and the wet signals distinguishable:
        // the 0.5-gain IR must halve it, and a disabled cabinet must pass it.
        let mut block = vec![1.0f32; 128];
        slot.process(&mut block, false);
        assert!(
            block.iter().all(|sample| (sample - 1.0).abs() < 1.0e-6),
            "disabled cabinet altered the dry signal: {block:?}"
        );

        // Warm-up and the 480-sample ramp take a few blocks; afterwards the
        // IR is fully applied.
        for _ in 0..24 {
            block.fill(1.0);
            slot.process(&mut block, true);
        }
        assert_eq!(slot.level, 1.0);
        assert!(
            block.iter().all(|sample| (sample - 0.5).abs() < 1.0e-6),
            "enabled cabinet did not apply the IR: {block:?}"
        );

        for _ in 0..24 {
            block.fill(1.0);
            slot.process(&mut block, false);
        }
        assert!(slot.current.is_some(), "disable must retain the IR");
        assert_eq!(slot.level, 0.0);
        assert!(
            block.iter().all(|sample| (sample - 1.0).abs() < 1.0e-6),
            "disabled cabinet did not return to the dry signal: {block:?}"
        );
    }

    #[test]
    fn active_render_install_plays_without_warmup_or_fade() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        slot.install_active_for_render(convolver(0.5), 7);
        assert_eq!(slot.level, 1.0);
        assert!(slot.warmed);
        assert_eq!(slot.warmup_remaining, 0);
        assert_eq!(slot.fade_remaining, 0);
        assert_eq!(slot.latency(true), 7);
        assert_eq!(slot.latency(false), 0);

        let mut block = vec![1.0f32; 128];
        slot.process(&mut block, true);
        assert!(
            block.iter().all(|sample| (sample - 0.5).abs() < 1.0e-6),
            "the cabinet must play at full weight from the first sample: {block:?}"
        );

        slot.install_active_for_render(convolver(0.25), 3);
        assert!(retired_rx.pop().is_some(), "the old convolver is retired");
        assert_eq!(slot.level, 1.0);
        assert!(slot.fading.is_none());
        assert_eq!(slot.latency(true), 3);
    }

    #[test]
    fn latency_includes_the_ir_alignment() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 4,
                convolver: convolver(0.5),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        assert_eq!(slot.latency(true), 4);
        assert_eq!(slot.latency(false), 0);

        let mut block = vec![0.0f32; 64];
        for _ in 0..10 {
            slot.process(&mut block, true);
        }
        assert_eq!(slot.level, 1.0);

        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 10,
                convolver: convolver(0.25),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        assert!(slot.fading.is_some());
        assert_eq!(slot.latency(true), 10);
        for _ in 0..128 {
            slot.process(&mut block, true);
            if slot.fading.is_none() {
                break;
            }
        }
        assert!(slot.fading.is_none());
        assert_eq!(slot.latency(true), 10);

        assert!(requests_tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut requests_rx);
        assert!(slot.current.is_none());
        assert_eq!(slot.latency(true), 10);
        for _ in 0..128 {
            slot.process(&mut block, true);
        }
        assert_eq!(slot.latency(true), 0);
    }

    #[test]
    fn replacing_an_ir_crossfades_and_retires_the_old_one() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: convolver(0.5),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        // A crossfade now only applies while the cabinet is on (level 1.0);
        // replacing the IR at level 0 is a direct swap (see poll's dry branch).
        let mut warmup = vec![0.0f32; 64];
        for _ in 0..10 {
            slot.process(&mut warmup, true);
        }
        assert_eq!(slot.level, 1.0);
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: convolver(0.25),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        assert!(slot.fading.is_some());
        let mut block = vec![0.0f32; 64];
        block[0] = 1.0;
        slot.process(&mut block, true);
        assert!(slot.fading.is_some());
        assert!(retired_rx.is_empty());
        for _ in 0..128 {
            slot.process(&mut block, true);
            if slot.fading.is_none() {
                break;
            }
        }
        assert!(slot.fading.is_none());
        drop(retired_rx.pop().expect("old IR retired"));
    }

    fn ir_convolver(ir: &[f32]) -> Box<CabConvolver> {
        Box::new(CabConvolver::new(ir).expect("convolver"))
    }

    /// With the cabinet disabled and settled at level 0, replacing the
    /// IR must leave the signal dry.
    #[test]
    fn ir_change_while_disabled_stays_dry() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut a = vec![0.0f32; 128];
        a[0] = 0.5;
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: ir_convolver(&a),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut block = vec![1.0f32; 128];
        for _ in 0..8 {
            block.fill(1.0);
            slot.process(&mut block, false);
        }
        assert_eq!(slot.level, 0.0);
        let mut b = vec![0.0f32; 128];
        b[0] = 0.25;
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: ir_convolver(&b),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut worst = 0.0f32;
        for _ in 0..8 {
            block.fill(1.0);
            slot.process(&mut block, false);
            for sample in &block {
                worst = worst.max((sample - 1.0).abs());
            }
        }
        assert!(
            worst < 1.0e-6,
            "cabinet disabled, yet the IR change altered the signal by {worst:.3}"
        );
    }

    /// After `Clear`, the output must become the dry signal.  An IR
    /// whose only tap is a 1000-sample echo is used; the impulse is sent just
    /// before the clear, then only silence is fed.
    #[test]
    fn clear_does_not_replay_the_old_ir_tail() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut ir = vec![0.0f32; 2048];
        ir[1000] = 1.0;
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: ir_convolver(&ir),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut block = vec![0.0f32; 128];
        // The 2048-tap IR warms up for 2048 samples, then ramps for 480.
        for _ in 0..24 {
            block.fill(0.0);
            slot.process(&mut block, true); // level ramps to 1.0
        }
        block.fill(0.0);
        block[0] = 1.0;
        slot.process(&mut block, true); // impulse enters the IR
        assert!(requests_tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut requests_rx);
        let mut peak = 0.0f32;
        let mut peak_at = 0usize;
        for index in 0..32 {
            block.fill(0.0);
            slot.process(&mut block, true);
            for (offset, sample) in block.iter().enumerate() {
                if sample.abs() > peak {
                    peak = sample.abs();
                    peak_at = index * 128 + offset;
                }
            }
        }
        assert!(
            peak < 1.0e-3,
            "dry output after Clear contains the old IR: peak {peak:.3} at sample {peak_at}"
        );
    }

    /// Replacing the IR while the cabinet is on must not replay the old IR's
    /// tail: the impulse enters A's 1000-sample tap, then B (identity) takes
    /// over and only silence is fed.
    #[test]
    fn set_does_not_replay_the_old_ir_tail() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut a = vec![0.0f32; 2048];
        a[1000] = 1.0;
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: ir_convolver(&a),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut block = vec![0.0f32; 128];
        // The 2048-tap IR warms up for 2048 samples, then ramps for 480.
        for _ in 0..24 {
            block.fill(0.0);
            slot.process(&mut block, true);
        }
        block.fill(0.0);
        block[0] = 1.0;
        slot.process(&mut block, true); // impulse enters A
        let mut b = vec![0.0f32; 128];
        b[0] = 1.0;
        assert!(requests_tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: ir_convolver(&b),
            })
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut peak = 0.0f32;
        let mut peak_at = 0usize;
        for index in 0..32 {
            block.fill(0.0);
            slot.process(&mut block, true);
            for (offset, sample) in block.iter().enumerate() {
                if sample.abs() > peak {
                    peak = sample.abs();
                    peak_at = index * 128 + offset;
                }
            }
        }
        assert!(
            peak < 1.0e-3,
            "old IR tail replayed after Set: peak {peak:.3} at sample {peak_at}"
        );
    }

    fn delta(gain: f32) -> Box<CabConvolver> {
        let mut ir = vec![0.0f32; 64];
        ir[0] = gain;
        ir_convolver(&ir)
    }

    fn close(actual: f32, expected: f32) -> bool {
        (actual - expected).abs() < 1.0e-6
    }

    fn max_step(samples: &[f32]) -> f32 {
        samples
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0f32, f32::max)
    }

    /// A second Set waits for the running A->B crossfade (warm-up and
    /// 480-sample ramp) before it is applied.
    #[test]
    fn second_set_waits_for_the_crossfade() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(1.0),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![1.0f32; 64];
        for _ in 0..10 {
            buffer.fill(1.0);
            slot.process(&mut buffer, true);
        }
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut out = Vec::new();
        for index in 0..(1301 / 64 + 1) {
            if index == 1 {
                assert!(tx
                    .push(CabCommand::Set {
                        ir_align_samples: 0,
                        convolver: delta(0.25),
                    })
                    .is_ok());
            }
            slot.poll(&mut rx);
            buffer.fill(1.0);
            slot.process(&mut buffer, true);
            out.extend_from_slice(&buffer);
        }

        assert!(close(out[543], 481.0 / 960.0), "out[543]={}", out[543]);
        assert!(close(out[575], 0.5), "out[575]={}", out[575]);
        assert!(close(out[639], 0.5), "out[639]={}", out[639]);
        assert!(close(out[640], 0.5), "out[640]={}", out[640]);
        assert!(close(out[641], 0.5 - 1.0 / 1920.0), "out[641]={}", out[641]);
        assert!(
            close(out[1119], 0.25 + 1.0 / 1920.0),
            "out[1119]={}",
            out[1119]
        );
        assert!(close(out[1120], 0.25), "out[1120]={}", out[1120]);
        let step = max_step(&out[1..=1300]);
        assert!(step <= 1.0 / 960.0 + 1.0e-6, "max step {step}");
    }

    /// An IR switched off is reset, so re-enabling it cannot replay the
    /// history it had before it was switched off.
    #[test]
    fn reenabling_does_not_replay_stale_audio() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut ir = vec![0.0f32; 256];
        ir[200] = 1.0;
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: ir_convolver(&ir),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![0.0f32; 64];
        for _ in 0..12 {
            buffer.fill(1.0);
            slot.process(&mut buffer, true);
        }
        for _ in 0..12 {
            buffer.fill(1.0);
            slot.process(&mut buffer, false);
        }
        for _ in 0..10 {
            buffer.fill(0.0);
            slot.process(&mut buffer, false);
        }
        let mut peak = 0.0f32;
        for _ in 0..20 {
            buffer.fill(0.0);
            slot.process(&mut buffer, true);
            for sample in &buffer {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak <= 1.0e-7, "stale audio peak {peak}");
    }

    /// A Set issued during the activation ramp waits for the ramp to end.
    #[test]
    fn set_during_activation_waits_for_the_ramp() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![1.0f32; 64];
        let mut out = Vec::new();
        for index in 0..(1301 / 64 + 1) {
            if index == 3 {
                assert!(tx
                    .push(CabCommand::Set {
                        ir_align_samples: 0,
                        convolver: delta(0.25),
                    })
                    .is_ok());
            }
            slot.poll(&mut rx);
            buffer.fill(1.0);
            slot.process(&mut buffer, true);
            out.extend_from_slice(&buffer);
        }

        assert!(close(out[543], 481.0 / 960.0), "out[543]={}", out[543]);
        assert!(close(out[575], 0.5), "out[575]={}", out[575]);
        assert!(close(out[640], 0.5), "out[640]={}", out[640]);
        assert!(close(out[1120], 0.25), "out[1120]={}", out[1120]);
        let step = max_step(&out[1..=1300]);
        assert!(step <= 1.0 / 960.0 + 1.0e-6, "max step {step}");
    }
    /// The final deactivation snap is not part of an activation.
    #[test]
    fn activation_residual_is_not_reset() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        slot.process(&mut block, true); // warm-up only: level stays 0
        assert_eq!(slot.level, 0.0);
        let mut one = [1.0f32; 1];
        slot.process(&mut one, true);
        assert!(close(slot.level, 1.0 / 480.0), "level={}", slot.level);
        slot.process(&mut one, true);
        assert!(close(slot.level, 2.0 / 480.0), "level={}", slot.level);
    }

    #[test]
    fn disabling_during_the_initial_warmup_stays_dry() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut ir = vec![0.0f32; 128];
        ir[0] = 0.5;
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: ir_convolver(&ir),
            })
            .is_ok());
        slot.poll(&mut rx);

        let mut block = vec![1.0f32; 100];
        slot.process(&mut block, true);
        assert_eq!(slot.level, 0.0);
        assert_eq!(slot.warmup_remaining, 28);

        block.fill(1.0);
        slot.process(&mut block, false);
        assert!(
            block.iter().all(|sample| (sample - 1.0).abs() < 1.0e-6),
            "disabled warm-up leaked the cabinet: {block:?}"
        );
        assert_eq!(slot.level, 0.0);
    }

    /// The end of a deactivation snaps the residual level to zero.
    #[test]
    fn deactivation_snaps_residual_to_zero() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true);
        }
        let mut long = vec![1.0f32; 479];
        slot.process(&mut long, false);
        assert_eq!(slot.level, 0.0);
        block.fill(1.0);
        slot.process(&mut block, false);
        assert!(block.iter().all(|sample| close(*sample, 1.0)));
    }

    /// Clear on an active cabinet starts a crossfade to the dry signal.
    #[test]
    fn clear_while_active_crossfades() {
        let (mut retired_tx, retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(1.0),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true);
        }
        assert!(tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut rx);
        assert!(slot.fading.is_some());
        assert!(slot.current.is_none());
        assert!(retired_rx.is_empty());
    }

    /// Clear at level 0 retires the IR immediately, without a fade.
    #[test]
    fn clear_while_idle_retires_immediately() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(1.0),
            })
            .is_ok());
        slot.poll(&mut rx);
        assert!(tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut rx);
        assert!(slot.current.is_none());
        assert!(retired_rx.pop().is_some());
    }

    /// A Set issued during a Clear fade waits, then is applied at level 0.
    #[test]
    fn set_after_clear_waits_then_restarts_level() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(1.0),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true);
        }
        assert!(tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut rx);
        assert!(slot.fading.is_some());
        block.fill(1.0);
        slot.process(&mut block, true);
        assert!(slot.fading.is_some());
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.25),
            })
            .is_ok());
        slot.poll(&mut rx);
        assert!(slot.fading.is_some(), "the Set must wait");
        assert!(slot.current.is_none());
        for _ in 0..100 {
            slot.poll(&mut rx);
            if slot.fading.is_none() {
                break;
            }
            block.fill(1.0);
            slot.process(&mut block, true);
        }
        assert!(slot.fading.is_none(), "the Clear fade did not finish");
        slot.poll(&mut rx);
        assert_eq!(slot.level, 0.0);
        assert!(slot.fading.is_none());
        assert!(slot.current.is_some());
    }

    /// A full retire queue parks two IRs and then counts a leak per extra IR.
    #[test]
    fn full_retire_queue_parks_and_counts_leaks() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        for _ in 0..8 {
            assert!(tx
                .push(CabCommand::Set {
                    ir_align_samples: 0,
                    convolver: delta(0.5),
                })
                .is_ok());
            slot.poll(&mut rx);
        }
        assert_eq!(slot.parking_leaks(), 2);
        assert!(slot.parking.iter().all(|slot| slot.is_some()));
        let mut queued = 0;
        for _ in 0..100 {
            if retired_rx.pop().is_none() {
                break;
            }
            queued += 1;
        }
        assert!(retired_rx.is_empty(), "the retire queue did not drain");
        assert_eq!(queued, 3);
    }

    /// drain_parking moves the parked IRs once the retire queue has room.
    #[test]
    fn parking_drains_when_room_returns() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        for _ in 0..8 {
            assert!(tx
                .push(CabCommand::Set {
                    ir_align_samples: 0,
                    convolver: delta(0.5),
                })
                .is_ok());
            slot.poll(&mut rx);
        }
        let mut queued = 0;
        for _ in 0..100 {
            if retired_rx.pop().is_none() {
                break;
            }
            queued += 1;
        }
        assert!(retired_rx.is_empty(), "the retire queue did not drain");
        assert_eq!(queued, 3);
        slot.poll(&mut rx);
        let mut after = 0;
        for _ in 0..100 {
            if retired_rx.pop().is_none() {
                break;
            }
            after += 1;
        }
        assert!(retired_rx.is_empty(), "the retire queue did not drain");
        assert_eq!(after, 2);
        assert!(slot.parking.iter().all(|slot| slot.is_none()));
    }

    /// Drop hands the current and fading IRs to the retire queue.
    #[test]
    fn drop_retires_current_and_fading() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        {
            let mut slot = CabSlot::new(&mut retired_tx);
            assert!(tx
                .push(CabCommand::Set {
                    ir_align_samples: 0,
                    convolver: delta(1.0),
                })
                .is_ok());
            slot.poll(&mut rx);
            let mut block = vec![1.0f32; 64];
            for _ in 0..10 {
                block.fill(1.0);
                slot.process(&mut block, true);
            }
            assert!(tx
                .push(CabCommand::Set {
                    ir_align_samples: 0,
                    convolver: delta(0.5),
                })
                .is_ok());
            slot.poll(&mut rx);
            assert!(slot.fading.is_some());
        }
        let mut dropped = 0;
        for _ in 0..100 {
            if retired_rx.pop().is_none() {
                break;
            }
            dropped += 1;
        }
        assert!(retired_rx.is_empty(), "the retire queue did not drain");
        assert_eq!(dropped, 2);
    }

    /// An oversize block without a fade is admitted without a panic and
    /// without moving the level (contract guard).
    #[test]
    fn oversize_block_without_fade_is_admitted() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut big = vec![1.0f32; 1025];
        slot.process(&mut big, true);
        assert_eq!(slot.level, 0.0);
        assert!(big.iter().all(|sample| sample.is_finite()));
    }

    /// Exactly MAX_BLOCK is not an oversize block; an idle cabinet stays dry.
    #[test]
    fn scratch_sized_block_stays_dry_when_idle() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 1024];
        slot.process(&mut block, false);
        assert!(block.iter().all(|sample| close(*sample, 1.0)));
    }

    /// An oversize block during a fade retires the old IR and returns.
    #[test]
    fn oversize_block_during_fade_retires_the_old_ir() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(1.0),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true);
        }
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        assert!(slot.fading.is_some());
        let mut big = vec![1.0f32; 1025];
        slot.process(&mut big, true);
        assert!(slot.fading.is_none());
        assert!(slot.current.is_some());
        assert!(retired_rx.pop().is_some());
    }

    /// Exactly MAX_BLOCK during a fade keeps the crossfade path.
    #[test]
    fn scratch_sized_block_during_fade_still_crossfades() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(1.0),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true);
        }
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut big = vec![1.0f32; 1024];
        slot.process(&mut big, true);
        assert!(close(big[0], 1.0), "out[0]={}", big[0]);
        assert!(slot.fading.is_none());
    }

    /// Truth table of `is_active` and latency over the five cases below.
    #[test]
    fn is_active_truth_table() {
        // Enabled, level 0, current present.
        let (mut r1, _rr1) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut t1, mut q1) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s1 = CabSlot::new(&mut r1);
        assert!(t1
            .push(CabCommand::Set {
                ir_align_samples: 5,
                convolver: delta(0.5),
            })
            .is_ok());
        s1.poll(&mut q1);
        assert!(s1.is_active(true));
        assert!(!s1.is_active(false));
        assert_eq!(s1.latency(true), 5);
        assert_eq!(s1.latency(false), 0);

        // Disabled, level > 0, current present.
        let (mut r2, _rr2) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut t2, mut q2) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s2 = CabSlot::new(&mut r2);
        assert!(t2
            .push(CabCommand::Set {
                ir_align_samples: 5,
                convolver: delta(0.5),
            })
            .is_ok());
        s2.poll(&mut q2);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            s2.process(&mut block, true);
        }
        block.fill(1.0);
        s2.process(&mut block, false);
        assert!(s2.is_active(false));
        assert!(s2.is_active(true));
        assert_eq!(s2.latency(false), 0);
        assert_eq!(s2.latency(true), 5);

        // Disabled, level 0, current present.
        let (mut r3, _rr3) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut t3, mut q3) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s3 = CabSlot::new(&mut r3);
        assert!(t3
            .push(CabCommand::Set {
                ir_align_samples: 5,
                convolver: delta(0.5),
            })
            .is_ok());
        s3.poll(&mut q3);
        assert!(!s3.is_active(false));
        assert_eq!(s3.latency(false), 0);

        // Enabled, no current and no fading (the Clear fade finished).
        let (mut r4, _rr4) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut t4, mut q4) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s4 = CabSlot::new(&mut r4);
        assert!(t4
            .push(CabCommand::Set {
                ir_align_samples: 5,
                convolver: delta(0.5),
            })
            .is_ok());
        s4.poll(&mut q4);
        for _ in 0..10 {
            block.fill(1.0);
            s4.process(&mut block, true);
        }
        assert!(t4.push(CabCommand::Clear).is_ok());
        s4.poll(&mut q4);
        for _ in 0..8 {
            block.fill(1.0);
            s4.process(&mut block, true);
        }
        assert!(s4.fading.is_none());
        assert!(s4.current.is_none());
        assert!(!s4.is_active(true));
        assert!(!s4.is_active(false));
        assert_eq!(s4.latency(true), 0);

        // Enabled, level 1, current and fading present.
        let (mut r5, _rr5) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut t5, mut q5) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s5 = CabSlot::new(&mut r5);
        assert!(t5
            .push(CabCommand::Set {
                ir_align_samples: 5,
                convolver: delta(1.0),
            })
            .is_ok());
        s5.poll(&mut q5);
        for _ in 0..10 {
            block.fill(1.0);
            s5.process(&mut block, true);
        }
        assert!(t5
            .push(CabCommand::Set {
                ir_align_samples: 5,
                convolver: delta(0.5),
            })
            .is_ok());
        s5.poll(&mut q5);
        assert!(s5.is_active(true));
        assert!(s5.is_active(false));
        assert_eq!(s5.latency(true), 5);
    }

    /// A Set during the warm-up of an activation is a direct swap and
    /// restarts the warm-up for the new IR.  A = 0.5@0, B = 0.25@0, 32-sample
    /// blocks, B pushed at n = 32.
    #[test]
    fn set_during_activation_warmup_restarts_it() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![1.0f32; 32];
        let mut out = Vec::new();
        for index in 0..20 {
            if index == 1 {
                assert!(tx
                    .push(CabCommand::Set {
                        ir_align_samples: 0,
                        convolver: delta(0.25),
                    })
                    .is_ok());
            }
            slot.poll(&mut rx);
            buffer.fill(1.0);
            slot.process(&mut buffer, true);
            out.extend_from_slice(&buffer);
        }
        for (index, sample) in out.iter().enumerate().take(97) {
            assert!(close(*sample, 1.0), "out[{index}]={sample}");
        }
        assert!(close(out[97], 1.0 - 0.75 / 480.0), "out[97]={}", out[97]);
        assert!(
            close(out[575], 0.25 + 0.75 / 480.0),
            "out[575]={}",
            out[575]
        );
        assert!(close(out[576], 0.25), "out[576]={}", out[576]);
        let step = max_step(&out[1..=600]);
        assert!(step <= 1.0 / 640.0 + 1.0e-6, "max step {step}");
    }

    /// An idle, disabled cabinet must not arm the warm-up: the arming
    /// condition requires `target > level` (0 > 0 is false), so the IR is not
    /// run while it is switched off.
    #[test]
    fn disabled_cab_at_rest_does_not_run_its_ir() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 32];
        for block_index in 0..4 {
            block.fill(1.0);
            slot.process(&mut block, false);
            assert_eq!(slot.warmup_remaining, 0, "block {block_index}");
            assert!(!slot.warmed, "block {block_index}");
            assert!(
                block.iter().all(|sample| close(*sample, 1.0)),
                "block {block_index}: the disabled IR altered the signal"
            );
        }
    }

    /// The cut-off ramp reaches exactly zero after 480 samples, not at the
    /// next block boundary, and the internal level is exactly zero.  The first
    /// cut-off block holds 479 samples, so the ramp's last step falls on the
    /// block boundary and the 480th sample opens the next block.
    #[test]
    fn cutoff_reaches_exactly_zero_after_480_samples() {
        // Same signal as the engine tests: 200 Hz at 0.5.
        let sine_at = |index: usize| {
            0.5 * (2.0 * std::f32::consts::PI * 200.0 * index as f32 / 48_000.0).sin()
        };
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(1.0),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut block = vec![0.0f32; 64];
        // 64 samples of warm-up plus the 480-sample activation ramp.
        for index in 0..10 {
            for (offset, sample) in block.iter_mut().enumerate() {
                *sample = sine_at(index * 64 + offset);
            }
            slot.process(&mut block, true);
        }
        assert_eq!(slot.level, 1.0);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.25),
            })
            .is_ok());
        slot.poll(&mut rx);
        // Consume the replacement's 64-sample warm-up.
        for (offset, sample) in block.iter_mut().enumerate() {
            *sample = sine_at(640 + offset);
        }
        slot.process(&mut block, true);
        assert_eq!(slot.warmup_remaining, 0);
        // The cut-off starts on this 479-sample block.  After its 479 steps
        // the level is one step, which the ramp must snap to zero.
        let mut first = vec![0.0f32; 479];
        for (offset, sample) in first.iter_mut().enumerate() {
            *sample = sine_at(704 + offset);
        }
        slot.process(&mut first, false);
        assert_eq!(
            slot.level, 0.0,
            "the level must be exactly zero after 479 steps"
        );
        assert!(slot.fading.is_none(), "the old IR must be retired");
        assert!(slot.current.is_some(), "the new IR must stay current");
        // The next sample is the 480th after the cut-off and must be dry.
        let mut next = vec![0.0f32; 64];
        for (offset, sample) in next.iter_mut().enumerate() {
            *sample = sine_at(704 + 479 + offset);
        }
        let dry = next.clone();
        slot.process(&mut next, false);
        assert_eq!(next, dry, "the 480th sample after the cut-off is not dry");
    }

    /// A new IR is processed at zero weight for its own length, then its
    /// weight ramps over 480 samples.  A = 1.0@0, B = 0.5@0, constant 1.0; both
    /// IRs are 64 taps, so the warm-up lasts 64 samples.
    #[test]
    fn new_ir_warms_up_before_the_crossfade() {
        for block in [64usize, 128] {
            let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
            let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
            let mut slot = CabSlot::new(&mut retired_tx);
            assert!(tx
                .push(CabCommand::Set {
                    ir_align_samples: 0,
                    convolver: delta(1.0),
                })
                .is_ok());
            slot.poll(&mut rx);
            let mut buffer = vec![1.0f32; block];
            for _ in 0..10 {
                buffer.fill(1.0);
                slot.process(&mut buffer, true);
            }
            assert!(tx
                .push(CabCommand::Set {
                    ir_align_samples: 0,
                    convolver: delta(0.5),
                })
                .is_ok());
            slot.poll(&mut rx);
            let mut out = Vec::new();
            for _ in 0..(640 / block + 1) {
                buffer.fill(1.0);
                slot.process(&mut buffer, true);
                out.extend_from_slice(&buffer);
            }

            assert!(close(out[0], 1.0), "block {block}: out[0]={}", out[0]);
            assert!(close(out[63], 1.0), "block {block}: out[63]={}", out[63]);
            assert!(close(out[64], 1.0), "block {block}: out[64]={}", out[64]);
            assert!(
                close(out[65], 1.0 - 1.0 / 960.0),
                "block {block}: out[65]={}",
                out[65]
            );
            assert!(
                close(out[127], 1.0 - 63.0 / 960.0),
                "block {block}: out[127]={}",
                out[127]
            );
            assert!(
                close(out[128], 1.0 - 64.0 / 960.0),
                "block {block}: out[128]={}",
                out[128]
            );
            assert!(
                close(out[543], 481.0 / 960.0),
                "block {block}: out[543]={}",
                out[543]
            );
            assert!(close(out[544], 0.5), "block {block}: out[544]={}", out[544]);
            assert!(close(out[600], 0.5), "block {block}: out[600]={}", out[600]);
            let step = max_step(&out[..=640]);
            assert!(
                step <= 1.0 / 960.0 + 1.0e-6,
                "block {block}: max step {step}"
            );
        }
    }

    /// The current IR is also warmed up at zero weight for its own length when
    /// the cabinet is switched on from level 0.  A = 0.5@0, constant 1.0; it is
    /// 64 taps, so the warm-up lasts 64 samples.
    #[test]
    fn activation_warms_up_before_the_ramp() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx
            .push(CabCommand::Set {
                ir_align_samples: 0,
                convolver: delta(0.5),
            })
            .is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![1.0f32; 64];
        let mut out = Vec::new();
        for _ in 0..11 {
            buffer.fill(1.0);
            slot.process(&mut buffer, true);
            out.extend_from_slice(&buffer);
        }

        assert!(close(out[0], 1.0), "out[0]={}", out[0]);
        assert!(close(out[63], 1.0), "out[63]={}", out[63]);
        assert!(close(out[64], 1.0), "out[64]={}", out[64]);
        assert!(close(out[65], 1.0 - 1.0 / 960.0), "out[65]={}", out[65]);
        assert!(close(out[543], 481.0 / 960.0), "out[543]={}", out[543]);
        assert!(close(out[544], 0.5), "out[544]={}", out[544]);
        let step = max_step(&out[1..=640]);
        assert!(step <= 1.0 / 960.0 + 1.0e-6, "max step {step}");
    }
    /// The warm-up lasts as long as the IR, up to 8192 samples.
    #[test]
    fn warmup_duration_follows_the_ir_length() {
        for &(ir_len, expected) in &[(40usize, 40usize), (100, 100), (8192, 8192), (20000, 8192)] {
            let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
            let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
            let mut slot = CabSlot::new(&mut retired_tx);
            let mut ir = vec![0.0f32; ir_len];
            ir[0] = 1.0;
            let convolver = Box::new(CabConvolver::new(&ir).expect("convolver"));
            assert!(requests_tx
                .push(CabCommand::Set {
                    ir_align_samples: 0,
                    convolver,
                })
                .is_ok());
            slot.poll(&mut requests_rx);
            // The activation warm-up starts on the first processed sample and
            // is consumed one sample at a time.
            let mut one = [0.0f32; 1];
            slot.process(&mut one, true);
            assert_eq!(slot.warmup_remaining, expected - 1, "ir_len {ir_len}");
        }
    }

    /// Deterministic samples between -0.5 and 0.5.
    fn noise(len: usize, mut state: u32) -> Vec<f32> {
        (0..len)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / 16_777_215.0 - 0.5
            })
            .collect()
    }

    /// The output is the exact convolution, without any delay, for IRs below,
    /// at and above the first FFT size, for lengths NeuralAmpModeler-rs does not align by
    /// itself, and for every block size, larger than the input copy included.
    #[test]
    fn convolver_is_exact_and_adds_no_delay() {
        for ir_len in [1usize, 7, 100, 240, 241, 256, 257, 1001, 4096] {
            let ir = noise(ir_len, 7);
            let input = noise(ir_len + 3000, 11);
            let expected: Vec<f64> = (0..input.len())
                .map(|n| {
                    (0..ir_len.min(n + 1))
                        .map(|k| f64::from(ir[k]) * f64::from(input[n - k]))
                        .sum()
                })
                .collect();
            for block in [1usize, 37, 128, 1500] {
                let mut convolver = CabConvolver::new(&ir).expect("convolver");
                let mut output = input.clone();
                for chunk in output.chunks_mut(block) {
                    convolver.process_block(chunk);
                }
                for (n, (actual, expected)) in output.iter().zip(&expected).enumerate() {
                    assert!(
                        (f64::from(*actual) - expected).abs() < 1.0e-5,
                        "ir_len {ir_len}, block {block}, sample {n}: {actual} != {expected}"
                    );
                }
            }
        }
    }

    #[test]
    fn reset_forgets_the_past_input() {
        let ir = noise(1000, 3);
        let mut used = CabConvolver::new(&ir).expect("convolver");
        used.process_block(&mut noise(777, 5));
        used.reset();
        let mut fresh = CabConvolver::new(&ir).expect("convolver");
        let mut after_reset = noise(3000, 9);
        let mut expected = after_reset.clone();
        used.process_block(&mut after_reset);
        fresh.process_block(&mut expected);
        assert_eq!(after_reset, expected);
    }

    /// The audio thread convolves, resets and never touches the allocator, for
    /// an IR in the direct part only and for one with an FFT tail.
    #[test]
    fn convolving_and_resetting_do_not_allocate() {
        for ir_len in [4usize, 4096] {
            let mut convolver = CabConvolver::new(&noise(ir_len, 13)).expect("convolver");
            let mut block = noise(128, 17);
            alloc_audit::enter_audio();
            let before = (alloc_audit::allocations(), alloc_audit::deallocations());
            for _ in 0..80 {
                block.fill(0.1);
                convolver.process_block(&mut block);
            }
            convolver.reset();
            let after = (alloc_audit::allocations(), alloc_audit::deallocations());
            alloc_audit::leave_audio();
            assert_eq!(after, before, "ir_len {ir_len}");
        }
    }

    fn model_fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name)
    }

    fn cabinet(name: &str) -> Box<CabConvolver> {
        build_cab_convolver(
            &model_fixture(name),
            IrNormalize::Peak,
            48_000,
            &EngineShared::new(),
        )
        .expect("a cabinet")
        .0
    }

    /// A `Linear` model plays exactly like the IR it holds, bias included, and
    /// its start is measured like the one of an IR.
    #[test]
    fn a_linear_nam_cabinet_is_its_ir() {
        let path = std::env::temp_dir().join(format!("nam-tui-cab-{}.nam", std::process::id()));
        let mut ir = noise(1000, 21);
        ir[..10].fill(0.0);
        ir[10] = 20.0;
        let mut weights = ir.clone();
        weights.push(0.25);
        std::fs::write(
            &path,
            format!(
                r#"{{"version":"0.7.0","architecture":"Linear","config":{{"receptive_field":1000,"bias":true}},"weights":{weights:?},"sample_rate":48000}}"#
            ),
        )
        .expect("write model");
        let built = build_cab_convolver(&path, IrNormalize::Peak, 48_000, &EngineShared::new());
        let _ = std::fs::remove_file(&path);
        let (mut cab, ir_align_samples) = built.expect("a cabinet");
        assert_eq!(ir_align_samples, 10);
        assert_eq!(cab.warmup_frames(), 1000);
        assert!(matches!(&cab.engine, CabEngine::Ir(_)));
        let mut actual = noise(3000, 23);
        let mut expected = actual.clone();
        cab.process_block(&mut actual);
        CabConvolver::new(&ir)
            .expect("convolver")
            .process_block(&mut expected);
        for (actual, expected) in actual.iter().zip(&expected) {
            assert!((actual - expected - 0.25).abs() < 1.0e-5);
        }
    }

    /// Any other model plays at its own level: neither the calibration nor the
    /// normalization of the file applies.
    #[test]
    fn a_model_cabinet_plays_the_model_as_it_is() {
        use neural_amp_modeler_rs::prelude::{load_and_build_model, LoadOptions};
        for name in ["wavenet_small.nam", "lstm_small.nam"] {
            let mut pair = load_and_build_model(
                &model_fixture(name),
                &SystemSnapshot::capture(),
                false,
                LoadOptions::default(),
            )
            .expect("fixture");
            assert_ne!(pair.output_mult_adj, 1.0, "{name}");
            let mut model = pair.model_l.take().expect("model");
            model.set_max_buffer_size(1024).expect("buffer");
            model.reset(48_000, 1024).expect("reset");
            let input = noise(1024, 29);
            let mut expected = vec![0.0f32; 1024];
            model.process(&input, &mut expected);

            let mut cab = cabinet(name);
            let mut actual = input.clone();
            for chunk in actual.chunks_mut(64) {
                cab.process_block(chunk);
            }
            for (n, (actual, expected)) in actual.iter().zip(&expected).enumerate() {
                assert!(
                    (actual - expected).abs() < 1.0e-5,
                    "{name}, sample {n}: {actual} != {expected}"
                );
            }
        }
    }

    #[test]
    fn a_nam_cabinet_that_cannot_run_says_why() {
        let engine = EngineShared::new();
        let error =
            |path: &Path| match build_cab_convolver(path, IrNormalize::Peak, 48_000, &engine) {
                Ok(_) => panic!("{} must fail", path.display()),
                Err(error) => error,
            };
        assert_eq!(
            error(&model_fixture("linear_delay_0_pos_44100.nam")),
            "IR loading: linear_delay_0_pos_44100.nam: a .nam cabinet must run at 48000 Hz, \
             this one runs at 44100 Hz"
        );
        let path = std::env::temp_dir().join(format!("nam-tui-bad-{}.nam", std::process::id()));
        std::fs::write(&path, b"{}").expect("write");
        let message = error(&path);
        let _ = std::fs::remove_file(&path);
        assert!(
            message.starts_with(&format!(
                "IR loading: nam-tui-bad-{}.nam: loading failed: ",
                std::process::id()
            )),
            "{message}"
        );
    }

    /// The header shows the load of the amp model, not the one of a cabinet.
    #[test]
    fn loading_a_model_cabinet_leaves_the_header_alone() {
        let engine = EngineShared::new();
        engine.telemetry.loader_message.write(b"amp");
        build_cab_convolver(
            &model_fixture("wavenet_small.nam"),
            IrNormalize::Peak,
            48_000,
            &engine,
        )
        .expect("a cabinet");
        assert_eq!(engine.telemetry.loader_message.read(), "amp");
    }

    /// Switched off then on, a model has forgotten what it played before: the
    /// fade starts on the output of a model that heard only the new input.
    #[test]
    fn a_model_cabinet_switched_back_on_replays_nothing() {
        for name in ["wavenet_small.nam", "lstm_small.nam"] {
            let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabConvolver>, 4>::new().split();
            let mut slot = CabSlot::new(&mut retired_tx);
            let memory = cabinet(name).warmup_frames();
            assert!((1..=CAB_WARMUP_MAX).contains(&memory), "{memory}");
            slot.install_active_for_render(cabinet(name), 0);
            slot.process(&mut noise(1000, 31), true);
            for _ in 0..10 {
                slot.process(&mut [0.5; 64], false);
            }
            assert_eq!(slot.level, 0.0);

            let input = noise(memory + 1000, 37);
            let mut actual = input.clone();
            for chunk in actual.chunks_mut(64) {
                slot.process(chunk, true);
            }
            let mut expected = input.clone();
            cabinet(name).process_block(&mut expected);
            assert_eq!(actual[..memory], input[..memory]);
            for n in memory + CAB_FADE_FRAMES..input.len() {
                assert!(
                    (actual[n] - expected[n]).abs() < 1.0e-5,
                    "{name}, sample {n}: {} != {}",
                    actual[n],
                    expected[n]
                );
            }
        }
    }

    #[test]
    fn a_model_cabinet_does_not_allocate_on_the_audio_thread() {
        for name in ["wavenet_small.nam", "lstm_small.nam", "linear.nam"] {
            let mut cab = cabinet(name);
            let mut block = noise(128, 17);
            alloc_audit::enter_audio();
            let before = (alloc_audit::allocations(), alloc_audit::deallocations());
            for _ in 0..80 {
                block.fill(0.1);
                cab.process_block(&mut block);
            }
            cab.reset();
            let after = (alloc_audit::allocations(), alloc_audit::deallocations());
            alloc_audit::leave_audio();
            assert_eq!(after, before, "{name}");
        }
    }

    #[test]
    fn an_empty_ir_is_refused() {
        assert!(CabConvolver::new(&[]).is_err());
    }

    /// Without normalization, an IR plays at the same level whatever the
    /// sample rate of its file.
    #[test]
    fn level_does_not_depend_on_the_ir_rate() {
        let engine = EngineShared::new();
        let mut levels = Vec::new();
        for rate in [44_100u32, 48_000, 88_200, 96_000] {
            let path = std::env::temp_dir().join(format!(
                "nam-tui-cab-rate-{}-{rate}.wav",
                std::process::id()
            ));
            let a = (-2.0 * std::f64::consts::PI * 1000.0 / f64::from(rate)).exp();
            let len = (f64::from(rate) * 0.1).round() as usize;
            let ir: Vec<f32> = (0..len)
                .map(|n| ((1.0 - a) * a.powi(n as i32)) as f32)
                .collect();
            crate::wav::write_float32_mono(&path, &ir, rate).expect("write IR");
            let (mut convolver, _) = build_cab_convolver(&path, IrNormalize::Off, 48_000, &engine)
                .expect("build convolver");
            let mut block = vec![1.0f32; 9600];
            convolver.process_block(&mut block);
            let last = block[block.len() - 1];
            let _ = std::fs::remove_file(&path);
            println!("{rate} Hz: {last:.4}");
            levels.push((rate, last));
        }
        for (rate, last) in levels {
            assert!(
                (last - 1.0).abs() < 0.001,
                "{rate} Hz: the IR plays at {last}, not 1.0"
            );
        }
    }

    /// The band level is the RMS of the frequency response over a log scale: a
    /// gain for a flat IR, and the closed form of a two-tap one.
    #[test]
    fn the_band_level_is_the_rms_of_the_response() {
        assert!((guitar_band_level(&[0.0, 0.0, -0.5], 48_000) - 0.5).abs() < 1.0e-9);
        assert_eq!(guitar_band_level(&[0.0; 64], 48_000), 0.0);
        assert_eq!(guitar_band_level(&[], 48_000), 0.0);
        // |1 + z^-d|² = 2 + 2 cos(ωd), averaged from 80 Hz to 5 kHz.
        let mut ir = [0.0f32; 7];
        ir[0] = 1.0;
        ir[6] = 1.0;
        let expected = (0..144)
            .map(|point| {
                let frequency = 80.0 * 62.5f64.powf(f64::from(point) / 143.0);
                2.0 + 2.0 * (2.0 * std::f64::consts::PI * frequency * 6.0 / 48_000.0).cos()
            })
            .sum::<f64>()
            / 144.0;
        let level = guitar_band_level(&ir, 48_000);
        assert!((level - expected.sqrt()).abs() < 1.0e-9, "{level}");
    }

    /// With `Loudness`, the level of the output does not depend on the level of
    /// the file nor on its rate, and follows the lows and mids, not the peak.
    #[test]
    fn loudness_gives_every_ir_the_same_band_level() {
        let engine = EngineShared::new();
        let path = std::env::temp_dir().join(format!("nam-tui-loud-{}.wav", std::process::id()));
        for (rate, gain, cutoff) in [
            (48_000u32, 1.0, 1000.0),
            (48_000, 0.01, 1000.0),
            (96_000, 1.0, 1000.0),
            (44_100, 0.5, 4000.0),
        ] {
            let a = (-2.0 * std::f64::consts::PI * cutoff / f64::from(rate)).exp();
            let ir: Vec<f32> = (0..2000)
                .map(|n| (gain * (1.0 - a) * a.powi(n)) as f32)
                .collect();
            crate::wav::write_float32_mono(&path, &ir, rate).expect("write IR");
            let (mut cab, _) =
                build_cab_convolver(&path, IrNormalize::Loudness, 48_000, &engine).expect("cab");
            let mut response = vec![0.0f32; 4000];
            response[0] = 1.0;
            cab.process_block(&mut response);
            let level = guitar_band_level(&response, 48_000);
            assert!((level - 1.0).abs() < 1.0e-4, "{rate} Hz × {gain}: {level}");
        }
        // Silence has no level to correct.
        crate::wav::write_float32_mono(&path, &[0.0; 64], 48_000).expect("write IR");
        let (mut cab, _) =
            build_cab_convolver(&path, IrNormalize::Loudness, 48_000, &engine).expect("cab");
        let _ = std::fs::remove_file(&path);
        let mut block = [1.0f32; 128];
        cab.process_block(&mut block);
        assert_eq!(block, [0.0; 128]);
    }

    /// The other levels are those of the engine.
    #[test]
    fn the_levels_of_the_engine_reach_the_cabinet() {
        let path = std::env::temp_dir().join(format!("nam-tui-level-{}.wav", std::process::id()));
        let ir: Vec<f32> = (0..2_000).map(|n| 0.2 * 0.97f32.powi(n)).collect();
        crate::wav::write_float32_mono(&path, &ir, 48_000).expect("write IR");
        let level = |normalize| load_ir(&path, normalize, 48_000).expect("IR");
        let file = level(IrNormalize::Off);
        let gain = |normalize| level(normalize)[0] / file[0];
        let energy: f32 = file.iter().map(|x| x * x).sum();
        assert!((gain(IrNormalize::Rms) * energy.sqrt() - 1.0).abs() < 1.0e-3);
        assert!((gain(IrNormalize::Legacy) - 10.0f32.powf(-0.9)).abs() < 1.0e-4);
        // The ear weighs the same IR otherwise, and so do we.
        let weighted = gain(IrNormalize::LoudnessNamRs);
        for other in [IrNormalize::Rms, IrNormalize::Loudness] {
            assert!((weighted / gain(other) - 1.0).abs() > 0.02, "{other:?}");
        }
        std::fs::remove_file(&path).expect("cleanup");
    }

    /// Normalization still brings the peak to 1 after resampling.
    #[test]
    fn normalized_level_is_left_alone() {
        let engine = EngineShared::new();
        let rate = 96_000u32;
        let path =
            std::env::temp_dir().join(format!("nam-tui-cab-normalized-{}.wav", std::process::id()));
        let a = (-2.0 * std::f64::consts::PI * 1000.0 / f64::from(rate)).exp();
        let len = (f64::from(rate) * 0.1).round() as usize;
        let ir: Vec<f32> = (0..len)
            .map(|n| ((1.0 - a) * a.powi(n as i32)) as f32)
            .collect();
        crate::wav::write_float32_mono(&path, &ir, rate).expect("write IR");
        let (mut convolver, _) = build_cab_convolver(&path, IrNormalize::Peak, 48_000, &engine)
            .expect("build convolver");
        let mut block = vec![1.0f32; 9600];
        convolver.process_block(&mut block);
        let last = block[block.len() - 1];
        let _ = std::fs::remove_file(&path);
        println!("normalized 96000 Hz: {last}");
        assert!(
            (last - 7.26684).abs() < 0.001,
            "normalized 96 kHz IR plays at {last}, not 7.26684"
        );
    }
}
