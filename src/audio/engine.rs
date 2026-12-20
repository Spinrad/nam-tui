//! Real-time audio engine: capture, in-process NAM inference, bypass and
//! playback.
//!
//! The audio thread never loads, parses, allocates, or drops a model.  A
//! separate loader thread owns those operations; `ModelManager` moves ready
//! models in and retires old ones out with bounded queues.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use neural_amp_modeler_rs::common::spsc::{
    RtStatusFlags, RT_STATUS_CABSIM_CONTRACT_VIOLATION, RT_STATUS_HOST_CONTRACT_VIOLATION,
    RT_STATUS_NON_FINITE_INPUT_DETECTED,
};
use neural_amp_modeler_rs::dsp::utils::DelayLine;
use neural_amp_modeler_rs::models::NamModel;

use crate::alloc_audit;
use crate::alsa::devices;
use crate::alsa::pcm::StreamConfig;
use crate::audio::buffers::Buffers;
use crate::audio::cab::{CabCommand, CabSlot};
use crate::audio::convert;
use crate::audio::dsp::{block_peak, db_to_linear, BypassCrossfade, SmoothedValue};
use crate::audio::duplex::{handle_stream_error, Duplex};
use crate::audio::gate::{Gate, GateSettings};
use crate::audio::trace::{Stage, Tracer};
use crate::audio::{LoopError, MAX_MODEL_BLOCK};
use crate::error::AppError;
use crate::ipc::{AudioCommand, Consumer};
use crate::nam::{spawn_loader, stop_loader, LoadedNam, ModelManager};
use crate::rt;
use crate::shared::{lock, AudioQueues, EngineConfig, EngineShared, LoaderQueues};
use crate::system::parse::format_cpu_list;
use crate::telemetry::EngineState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionEnd {
    Stop,
    Restart,
}

struct SessionFailure {
    error: AppError,
    setup: bool,
}

impl SessionFailure {
    fn setup(error: impl Into<AppError>) -> Self {
        Self {
            error: error.into(),
            setup: true,
        }
    }

    fn runtime(error: AppError) -> Self {
        Self {
            error,
            setup: false,
        }
    }
}

fn publish_rt_text(engine: &EngineShared, report: &rt::RtReport) {
    engine
        .telemetry
        .rt_reason
        .write(report.selection_reason.as_bytes());
    engine
        .telemetry
        .rt_housekeeping
        .write(format_cpu_list(&report.housekeeping_cpus).as_bytes());
}

pub fn run_engine<T: Tracer>(
    engine: Arc<EngineShared>,
    mut config: EngineConfig,
    mut queues: AudioQueues,
    loader_queues: LoaderQueues,
    mut trace: T,
) -> T {
    let loader = match spawn_loader(
        Arc::clone(&engine),
        config.rate,
        MAX_MODEL_BLOCK,
        loader_queues,
    ) {
        Ok(loader) => loader,
        Err(error) => {
            engine.telemetry.set_engine_state(EngineState::Error);
            engine.set_fatal(format!("creating the loader thread: {error}"));
            return trace;
        }
    };
    engine.telemetry.loader_alive.store(true, Ordering::Release);
    let rt_status = RtStatusFlags::new();
    let mut models = ModelManager::new(
        &engine,
        &mut queues.model_requests,
        &mut queues.model_outcomes,
        &mut queues.model_retired,
        config.initial_model.as_deref(),
        engine.controls.quality(),
        &rt_status,
    );
    let mut cab = CabSlot::new(&mut queues.cab_retired);
    let mut fallback: Option<EngineConfig> = None;
    let mut fallback_attempted = false;
    loop {
        let previous = config.clone();
        match run_inner(
            Arc::clone(&engine),
            &config,
            &mut queues.commands,
            &mut queues.cab_requests,
            &mut models,
            &mut cab,
            &rt_status,
            &mut trace,
        ) {
            Ok(SessionEnd::Restart) => {
                let next = lock(&engine.pending_config).take();
                let Some(mut next) = next else {
                    break;
                };
                next.initial_model = lock(&engine.desired_model).clone();
                fallback = Some(previous);
                fallback_attempted = false;
                config = next;
            }
            Ok(SessionEnd::Stop) => break,
            Err(failure)
                if should_rollback(failure.setup, fallback.is_some(), fallback_attempted) =>
            {
                fallback_attempted = true;
                log_duplex_devices(&engine);
                let restore = fallback.take().expect("fallback was checked");
                config = restore_after_refusal(&engine, restore, &failure.error);
            }
            Err(failure) => {
                if failure.setup {
                    log_duplex_devices(&engine);
                }
                engine.telemetry.set_engine_state(EngineState::Error);
                engine.set_fatal(failure.error.to_string());
                break;
            }
        }
    }
    drop(models);
    drop(cab);
    stop_loader(&engine, loader);
    engine
        .telemetry
        .loader_alive
        .store(false, Ordering::Release);
    engine
        .telemetry
        .notice
        .write("audio engine stopped".as_bytes());
    trace
}

#[expect(
    clippy::too_many_lines,
    reason = "one audio session in order, from opening the card to stopping it; splitting engine.rs is listed in docs/ROADMAP.md"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the session borrows the engine, queues, models, cabinet and tracer separately; grouping them needs the engine.rs refactor tracked in the roadmap"
)]
fn run_inner<T: Tracer>(
    engine: Arc<EngineShared>,
    config: &EngineConfig,
    commands: &mut Consumer<AudioCommand, 32>,
    cab_requests: &mut Consumer<CabCommand, 2>,
    models: &mut ModelManager<'_>,
    cab: &mut CabSlot<'_>,
    rt_status: &RtStatusFlags,
    trace: &mut T,
) -> std::result::Result<SessionEnd, SessionFailure> {
    // A reconfigure re-enters this function while the thread may still be in
    // SCHED_FIFO from the previous session.
    crate::rt::set_normal_scheduling();
    engine.telemetry.set_engine_state(EngineState::Starting);
    engine.telemetry.notice.clear();
    engine
        .telemetry
        .input_peak
        .store(0.0f32.to_bits(), Ordering::Relaxed);
    engine
        .telemetry
        .output_peak
        .store(0.0f32.to_bits(), Ordering::Relaxed);
    engine.telemetry.input_clips.store(0, Ordering::Relaxed);
    engine.telemetry.output_clips.store(0, Ordering::Relaxed);
    engine.telemetry.set_cab(false, 0);
    engine.telemetry.reset_session();
    trace.reset();

    let mut duplex = Duplex::open(
        &config.device,
        config.rate,
        config.period,
        config.buffer,
        config.input_channel,
    )
    .map_err(SessionFailure::setup)?;
    // Declared after the duplex streams so it is destroyed before them: ALSA
    // is closed under SCHED_OTHER, including on an early return.
    let _normal_scheduling = rt::NormalSchedulingGuard::new();
    *lock(&engine.active_device) = config.device.clone();
    let capture_config = duplex.capture_config();
    let playback_config = duplex.playback_config();
    duplex.update_telemetry(&engine);
    engine
        .telemetry
        .input_channel
        .store(config.input_channel, Ordering::Relaxed);

    engine.log(format!(
        "Capture {}: {} Hz, {} channels, {}, period {}, buffer {} ({} periods)",
        duplex.capture_name(),
        capture_config.rate,
        capture_config.channels,
        capture_config.format.label(),
        capture_config.period,
        capture_config.buffer,
        capture_config.periods,
    ));
    engine.log(format!(
        "Playback {}: {} Hz, {} channels, {}, period {}, buffer {} ({} periods)",
        duplex.playback_name(),
        playback_config.rate,
        playback_config.channels,
        playback_config.format.label(),
        playback_config.period,
        playback_config.buffer,
        playback_config.periods,
    ));
    engine.log(format!(
        "Effective processing block: {} frames",
        duplex.block()
    ));
    if capture_config.period != config.period || playback_config.period != config.period {
        engine.log(format!(
            "Requested period {}: the hardware adjusted the configuration.",
            config.period
        ));
    }
    if capture_config.channels > 1 {
        engine.log(format!(
            "Multichannel capture: channel {} selected.",
            config.input_channel
        ));
    }

    let mut buffers = Buffers::new();
    let mut dry_delay = DelayLine::with_capacity(4096, 0);

    let mut report = rt::prepare(config.no_rt, config.rt_hardening, config.rt_cpu, rt_status);
    let _pm_qos = report.pm_qos.take();
    publish_rt_text(&engine, &report);
    *lock(&engine.housekeeping_cpus) = report.housekeeping_cpus.clone();
    engine
        .telemetry
        .mlock
        .store(report.mlock, Ordering::Relaxed);
    engine
        .telemetry
        .rt_isolated
        .store(report.is_isolated, Ordering::Relaxed);
    engine
        .telemetry
        .rt_hardening
        .store(report.hardening, Ordering::Relaxed);
    engine
        .telemetry
        .rt_hardening_succeeded
        .store(report.hardening_succeeded, Ordering::Relaxed);
    engine
        .telemetry
        .rt_hardening_failed
        .store(report.hardening_failed, Ordering::Relaxed);
    engine
        .telemetry
        .rt_nohz_full
        .store(report.nohz_full, Ordering::Relaxed);
    engine.telemetry.rt_core_reason.store(
        report.core_reason.map_or(0, |reason| reason.as_u8()),
        Ordering::Relaxed,
    );
    for message in &report.messages {
        engine.log(message.clone());
    }

    duplex.prepare_and_link().map_err(SessionFailure::setup)?;
    duplex.update_telemetry(&engine);
    if !duplex.is_linked() {
        engine.log("Capture/playback link unavailable: streams start separately.".to_string());
    }
    // The Audio page and --metrics-json show this as the TID; read it on the
    // thread it names, before the streams start.
    rt::publish_kernel_thread_id(&engine.telemetry);
    duplex
        .start(buffers.silence.as_slice())
        .map_err(SessionFailure::setup)?;

    let promotion = rt::promote(&mut report, config.no_rt, config.rt_priority, rt_status);
    if let Err(error) = promotion {
        // The promotion was refused, so the thread is still in SCHED_OTHER and
        // may log here.
        engine.log(format!(
            "SCHED_FIFO unavailable (error {error}); using normal scheduling."
        ));
    }
    engine
        .telemetry
        .rt_policy
        .store(report.policy.clamp(0, 255) as u8, Ordering::Relaxed);
    engine
        .telemetry
        .rt_priority
        .store(report.priority, Ordering::Relaxed);
    engine
        .telemetry
        .rt_cpu
        .store(rt_status.rt_cpu.load(Ordering::Relaxed), Ordering::Relaxed);
    engine.telemetry.rt_sched_err.store(
        rt_status.rt_sched_err.load(Ordering::Relaxed),
        Ordering::Relaxed,
    );
    engine.telemetry.rt_getsched_err.store(
        rt_status.rt_getsched_err.load(Ordering::Relaxed),
        Ordering::Relaxed,
    );
    engine.telemetry.rt_affinity_err.store(
        rt_status.rt_affinity_err.load(Ordering::Relaxed),
        Ordering::Relaxed,
    );
    if !config.no_rt && !report.rt_enabled {
        engine
            .telemetry
            .notice
            .write(rt::SCHED_FIFO_NOTICE.as_bytes());
    }

    let loop_result = run_loop(
        &engine,
        config,
        &mut duplex,
        &mut buffers,
        models,
        cab,
        &mut dry_delay,
        commands,
        cab_requests,
        rt_status,
        trace,
    );
    // Leave SCHED_FIFO before the error is converted, logged, or ALSA is closed.
    crate::rt::set_normal_scheduling();
    loop_result.map_err(|error| SessionFailure::runtime(AppError::from(error)))
}

/// Logs the PCMs that look usable, for a session that could not open its
/// device.  The caller runs after the failed session returned, with no stream
/// running and the thread back in SCHED_OTHER, so this may read the card list
/// and allocate the message.
fn log_duplex_devices(engine: &EngineShared) {
    engine.log(devices::duplex_device_message(&devices::enumerate_cards()));
}

fn restore_after_refusal(
    engine: &EngineShared,
    mut restore: EngineConfig,
    error: &AppError,
) -> EngineConfig {
    restore.initial_model = lock(&engine.desired_model).clone();
    engine.rollback.store(true, Ordering::Release);
    engine
        .telemetry
        .notice
        .write("Configuration refused: back to the previous audio configuration.".as_bytes());
    engine.log(format!(
        "Configuration refused ({error}): back to the previous session."
    ));
    restore
}

fn should_rollback(setup: bool, has_fallback: bool, attempted: bool) -> bool {
    setup && has_fallback && !attempted
}

#[expect(
    clippy::too_many_lines,
    reason = "the per-block loop and its error handling in one place; splitting engine.rs is listed in docs/ROADMAP.md"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "session loop borrows duplex, buffers, models and cab separately; grouping them needs the engine.rs refactor tracked in the roadmap"
)]
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn run_loop<T: Tracer>(
    engine: &Arc<EngineShared>,
    config: &EngineConfig,
    duplex: &mut Duplex,
    buffers: &mut Buffers,
    models: &mut ModelManager<'_>,
    cab: &mut CabSlot<'_>,
    dry_delay: &mut DelayLine<f32>,
    commands: &mut crate::ipc::Consumer<AudioCommand, 32>,
    cab_requests: &mut Consumer<CabCommand, 2>,
    rt_status: &RtStatusFlags,
    trace: &mut T,
) -> std::result::Result<SessionEnd, LoopError> {
    // SAFETY: the audio thread owns its MXCSR; only DAZ/FTZ bits are changed.
    unsafe {
        neural_amp_modeler_rs::math::common::set_daz_ftz();
    }

    let rate = config.rate;
    let block = duplex.block();
    let capture_config = duplex.capture_config();
    let playback_config = duplex.playback_config();
    let capture_needed = block as usize
        * capture_config.channels as usize
        * capture_config.format.bytes_per_sample();
    let playback_needed = block as usize
        * playback_config.channels as usize
        * playback_config.format.bytes_per_sample();
    if capture_needed > buffers.capture_raw.len() || playback_needed > buffers.playback_raw.len() {
        return Err(LoopError::BufferTooSmall);
    }

    let mut processor = BlockProcessor::new(engine, rate);
    let mut blocks: u64 = 0;
    let _audio_guard = AudioGuard::enter();
    engine.telemetry.set_engine_state(EngineState::Running);

    let end = 'engine: loop {
        if engine.shutdown.load(Ordering::Acquire) {
            break 'engine SessionEnd::Stop;
        }
        while let Some(command) = commands.pop() {
            match command {
                AudioCommand::Quit => break 'engine SessionEnd::Stop,
                AudioCommand::Reconfigure => break 'engine SessionEnd::Restart,
                AudioCommand::LoadModel(path) => models.request_user_load(engine, path),
                AudioCommand::ReloadModel => models.reload_playing_model(engine),
            }
        }

        models.poll(engine, block as usize);
        cab.poll(cab_requests);
        let cab_enabled = engine.controls.cab_enabled();
        let cab_latency = cab.latency(cab_enabled);
        engine
            .telemetry
            .set_cab(cab.is_active(cab_enabled), cab_latency);

        let capture_deadline = Instant::now() + Duration::from_millis(200);
        let available = match duplex.wait_capture(capture_deadline) {
            Ok(Some(available)) => available,
            Ok(None) => {
                engine.telemetry.late_cycles.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            Err(error) => {
                if handle_stream_error(
                    engine,
                    duplex,
                    buffers,
                    &error,
                    true,
                    config.no_rt,
                    config.rt_priority,
                    rt_status,
                )? {
                    continue;
                }
                return Err(LoopError::Pcm(error));
            }
        };
        trace.mark_wait(available);
        if available > block {
            let backlog = available - block;
            if backlog >= block / 2 {
                match duplex.discard_capture(&mut buffers.capture_raw[..], backlog) {
                    Ok(discarded) => {
                        engine
                            .telemetry
                            .discarded_frames
                            .fetch_add(discarded as u64, Ordering::Relaxed);
                    }
                    Err(error) => {
                        if handle_stream_error(
                            engine,
                            duplex,
                            buffers,
                            &error,
                            true,
                            config.no_rt,
                            config.rt_priority,
                            rt_status,
                        )? {
                            continue;
                        }
                        return Err(LoopError::Pcm(error));
                    }
                }
            }
        }

        if let Err(error) = duplex.read_capture(
            &mut buffers.capture_raw[..capture_needed],
            block,
            Duration::from_millis(200),
        ) {
            if handle_stream_error(
                engine,
                duplex,
                buffers,
                &error,
                true,
                config.no_rt,
                config.rt_priority,
                rt_status,
            )? {
                continue;
            }
            return Err(LoopError::Pcm(error));
        }
        trace.mark(Stage::Read);

        let process_start = Instant::now();

        let replaced = convert::capture_to_mono(
            &buffers.capture_raw[..capture_needed],
            block,
            capture_config.channels,
            capture_config.format,
            config.input_channel,
            &mut buffers.input[..block as usize],
        )
        .unwrap_or_else(|_| {
            buffers.input[..block as usize].fill(0.0);
            0
        });
        if replaced > 0 {
            rt_status.set_flag(RT_STATUS_NON_FINITE_INPUT_DETECTED);
        }

        processor.process(
            engine,
            block,
            playback_config,
            cab_enabled,
            cab_latency,
            buffers,
            models,
            cab,
            dry_delay,
            rt_status,
            trace,
        );

        let process_ns = process_start.elapsed().as_nanos() as u64;

        let playback_deadline = Instant::now() + Duration::from_millis(200);
        match duplex.wait_playback(playback_deadline) {
            Ok(true) => {}
            Ok(false) => {
                engine.telemetry.late_cycles.fetch_add(1, Ordering::Relaxed);
                engine
                    .telemetry
                    .playback_timeouts
                    .fetch_add(1, Ordering::Relaxed);
                duplex
                    .recover_rt(
                        buffers.silence.as_slice(),
                        config.no_rt,
                        config.rt_priority,
                        rt_status,
                    )
                    .map_err(LoopError::Pcm)?;
                continue;
            }
            Err(error) => {
                if handle_stream_error(
                    engine,
                    duplex,
                    buffers,
                    &error,
                    false,
                    config.no_rt,
                    config.rt_priority,
                    rt_status,
                )? {
                    continue;
                }
                return Err(LoopError::Pcm(error));
            }
        }
        trace.mark(Stage::WaitOut);

        if let Err(error) = duplex.write_playback(
            &buffers.playback_raw[..playback_needed],
            block,
            Duration::from_millis(200),
        ) {
            if handle_stream_error(
                engine,
                duplex,
                buffers,
                &error,
                false,
                config.no_rt,
                config.rt_priority,
                rt_status,
            )? {
                continue;
            }
            return Err(LoopError::Pcm(error));
        }
        trace.mark(Stage::Write);

        engine.telemetry.record_cycle(process_ns);
        blocks += 1;

        if blocks.is_multiple_of(16) {
            let (capture_delay, playback_delay) = duplex.delays();
            update_delays(engine, capture_delay, playback_delay, block, rate);
            engine
                .telemetry
                .audio_allocations
                .store(alloc_audit::allocations(), Ordering::Relaxed);
            engine
                .telemetry
                .audio_deallocations
                .store(alloc_audit::deallocations(), Ordering::Relaxed);
        }
        trace.mark(Stage::End);
    };

    engine
        .telemetry
        .audio_allocations
        .store(alloc_audit::allocations(), Ordering::Relaxed);
    engine
        .telemetry
        .audio_deallocations
        .store(alloc_audit::deallocations(), Ordering::Relaxed);
    engine.telemetry.set_engine_state(EngineState::Stopped);
    Ok(end)
}

/// Duration of each phase of the oversampling switch, in seconds.
const OVERSAMPLE_FADE_SECONDS: f32 = 0.010;

#[derive(Clone, Copy, PartialEq, Eq)]
enum OversamplePhase {
    Idle,
    FadeOut,
    Hold,
    FadeIn,
}

/// Persistent DSP state and the per-block processing path extracted from
/// `run_loop`.
///
/// The processor starts once `buffers.input` has been filled with the current
/// block, and writes the converted playback bytes.  Keeping it independent of
/// ALSA lets the full chain be tested offline.
pub(crate) struct BlockProcessor {
    gate: Gate,
    oversample_factor: u8,
    oversample_phase: OversamplePhase,
    oversample_frames: usize,
    oversample_position: usize,
    input_smoother: SmoothedValue,
    output_smoother: SmoothedValue,
    bypass: BypassCrossfade,
    dry_delay_initialized: bool,
    rate: u32,
}

#[cfg(target_arch = "x86_64")]
#[allow(deprecated)]
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn ensure_ftz_daz(engine: &EngineShared) {
    // SAFETY: MXCSR is per-thread; only DAZ/FTZ control bits are touched and the value is written back.
    unsafe {
        let mut csr = core::arch::x86_64::_mm_getcsr();
        if csr & 0x8040 != 0x8040 {
            csr |= 0x8040;
            core::arch::x86_64::_mm_setcsr(csr);
            engine
                .telemetry
                .ftz_restores
                .fetch_add(1, Ordering::Relaxed);
        }
    }
}

#[cfg(not(target_arch = "x86_64"))]
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn ensure_ftz_daz(_engine: &EngineShared) {}

impl BlockProcessor {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub(crate) fn new(engine: &EngineShared, rate: u32) -> Self {
        Self {
            gate: Gate::new(),
            oversample_factor: engine.controls.oversample(),
            oversample_phase: OversamplePhase::Idle,
            oversample_frames: 0,
            oversample_position: 0,
            input_smoother: SmoothedValue::new(engine.controls.input_db(), 0.010, rate),
            output_smoother: SmoothedValue::new(engine.controls.output_db(), 0.010, rate),
            bypass: BypassCrossfade::new(engine.controls.bypass(), rate, 0.010),
            dry_delay_initialized: false,
            rate,
        }
    }

    /// Advances the oversampling switch at a block boundary.
    ///
    /// A request that arrives while a transition is running waits for the end
    /// of the fade-in; the factor applied at the switch is the value requested
    /// at that instant.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn advance_oversample(
        &mut self,
        requested: u8,
        block: u32,
        has_model: bool,
        all_resampled: bool,
    ) {
        let block_frames = block as usize;
        match self.oversample_phase {
            OversamplePhase::FadeOut if self.oversample_position >= self.oversample_frames => {
                self.oversample_factor = requested;
                self.oversample_phase = OversamplePhase::Hold;
                self.oversample_position = 0;
            }
            OversamplePhase::Hold if self.oversample_position >= self.oversample_frames => {
                self.oversample_phase = OversamplePhase::FadeIn;
                self.oversample_position = 0;
            }
            OversamplePhase::FadeIn if self.oversample_position >= self.oversample_frames => {
                self.oversample_phase = OversamplePhase::Idle;
                self.oversample_position = 0;
            }
            _ => {}
        }

        if self.oversample_phase == OversamplePhase::Idle && requested != self.oversample_factor {
            if has_model && !all_resampled {
                let fade_frames = (self.rate as f32 * OVERSAMPLE_FADE_SECONDS).ceil() as usize;
                let blocks = fade_frames.div_ceil(block_frames).max(1);
                self.oversample_frames = blocks * block_frames;
                self.oversample_phase = OversamplePhase::FadeOut;
                self.oversample_position = 0;
            } else {
                self.oversample_factor = requested;
            }
        }
    }

    /// Applies the switch envelope to the processed signal before the cabinet.
    ///
    /// The cabinet must receive an already faded signal: the new oversampling
    /// filters start from silence, and the cabinet's impulse response would
    /// otherwise carry that start-up past the end of the fade.  The envelope
    /// belongs to the processed chain only, so a bypassed dry signal stays
    /// audible.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn apply_oversample_gain(&self, samples: &mut [f32]) {
        match self.oversample_phase {
            OversamplePhase::Idle => {}
            OversamplePhase::Hold => samples.fill(0.0),
            OversamplePhase::FadeOut => {
                let total = self.oversample_frames as f32;
                for (index, sample) in samples.iter_mut().enumerate() {
                    let position = (self.oversample_position + index) as f32;
                    *sample *= (total - position) / total;
                }
            }
            OversamplePhase::FadeIn => {
                let total = self.oversample_frames as f32;
                for (index, sample) in samples.iter_mut().enumerate() {
                    let position = (self.oversample_position + index + 1) as f32;
                    *sample *= position / total;
                }
            }
        }
    }

    /// Processes one block whose mono input is already in `buffers.input`.
    ///
    /// Applies the gate, input gain and model inference (including the
    /// crossfade), the oversampling switch envelope, the cabinet IR, bypass
    /// mixing, metering and playback conversion.  The tracer marks the end of
    /// each stage.
    #[expect(
        clippy::too_many_lines,
        reason = "the processing stages in the order the signal goes through them; splitting engine.rs is listed in docs/ROADMAP.md"
    )]
    #[expect(
        clippy::too_many_arguments,
        reason = "hot path: the buffers are borrowed separately; grouping them needs a refactor of engine.rs, tracked in the roadmap"
    )]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    // The release zero-cost check inspects this symbol for clock reads; keep
    // it out of its callers even when the optimizer could inline it.
    #[inline(never)]
    pub(crate) fn process<T: Tracer>(
        &mut self,
        engine: &EngineShared,
        block: u32,
        playback_config: StreamConfig,
        cab_enabled: bool,
        cab_latency: u32,
        buffers: &mut Buffers,
        models: &mut ModelManager<'_>,
        cab: &mut CabSlot<'_>,
        dry_delay: &mut DelayLine<f32>,
        rt_status: &RtStatusFlags,
        trace: &mut T,
    ) {
        ensure_ftz_daz(engine);
        engine.telemetry.retired_leaks.store(
            models.parking_leaks() + cab.parking_leaks(),
            Ordering::Relaxed,
        );
        let playback_needed = block as usize
            * playback_config.channels as usize
            * playback_config.format.bytes_per_sample();
        let precision = if engine.controls.activation_fast() {
            neural_amp_modeler_rs::ActivationPrecision::Fast
        } else {
            neural_amp_modeler_rs::ActivationPrecision::Standard
        };
        neural_amp_modeler_rs::math::activations::set_activation_tls(precision);
        let requested = engine.controls.oversample();
        let fade_state = models.fade_state();
        let has_model = models.current().is_some() || fade_state.is_some();
        self.advance_oversample(requested, block, has_model, models.all_resampled());
        let input_target = engine.controls.input_db();
        let output_target = engine.controls.output_db();
        let input_adjust = models.current().map_or(1.0, |model| model.input_mult_adj);
        let input_user_gain = db_to_linear(input_target);
        let input_settled = self.input_smoother.is_settled(input_target);
        let output_settled = self.output_smoother.is_settled(output_target);
        self.gate.process(
            &mut buffers.input[..block as usize],
            block,
            self.rate,
            GateSettings {
                enabled: engine.controls.gate_enabled(),
                threshold_db: engine.controls.gate_threshold_db(),
                hysteresis_db: engine.controls.gate_hysteresis_db(),
                hold_ms: engine.controls.gate_hold_ms(),
                release_ms: engine.controls.gate_release_ms(),
            },
        );

        let oversample_latency = models.oversample_latency(self.oversample_factor);
        let uses_resampler = models.uses_resampler();
        let (published_factor, published_latency) =
            oversample_telemetry(uses_resampler, self.oversample_factor, oversample_latency);
        engine
            .telemetry
            .set_oversample(published_factor, published_latency);
        let resampler_latency = models.resampler_latency();
        engine
            .telemetry
            .resampler_latency_frames
            .store(resampler_latency, Ordering::Relaxed);
        let dry_delay_frames =
            models.dry_delay_latency(self.oversample_factor) as usize + cab_latency as usize;
        // Retarget the dry delay only when the dry signal had no weight in the
        // previous mix: moving the read point in one sample would otherwise
        // skip or replay up to a cabinet partition of audio.  A new session
        // starts with a zero-primed line, so its first block takes the target
        // directly; there is no audible history to jump.
        let dry_weight_is_zero = self.bypass.dry_weight_is_zero();
        if !self.dry_delay_initialized || dry_weight_is_zero {
            dry_delay.set_delay(dry_delay_frames);
            self.dry_delay_initialized = true;
        }
        dry_delay.process_block(
            &buffers.input[..block as usize],
            &mut buffers.bypass_dry[..block as usize],
        );
        let dry: &[f32] = &buffers.bypass_dry[..block as usize];

        let mut input_peak = 0.0f32;
        let mut input_clips = 0u32;
        if has_model {
            let input_gain = db_to_linear(input_target) * input_adjust;
            let fading_adjust = models.fading_input_mult_adj();
            let fades_from_dry = models.fades_from_dry();
            let len = block as usize;
            let source_samples = &buffers.input[..len];
            let model_input = &mut buffers.model_input[..len];
            let fade_input = &mut buffers.fade_input[..len];
            let dry_source = &mut buffers.fade_output[..len];
            for index in 0..len {
                let source = source_samples[index];
                let (value, fading_value, dry_value) = if input_settled {
                    (
                        source * input_gain,
                        fading_adjust.map(|adjust| source * input_user_gain * adjust),
                        fades_from_dry.then_some(source * input_user_gain),
                    )
                } else {
                    let gain = db_to_linear(self.input_smoother.next(input_target));
                    (
                        source * gain * input_adjust,
                        fading_adjust.map(|adjust| source * gain * adjust),
                        fades_from_dry.then_some(source * gain),
                    )
                };
                model_input[index] = value;
                if let Some(fading_value) = fading_value {
                    fade_input[index] = fading_value;
                }
                if let Some(dry_value) = dry_value {
                    dry_source[index] = dry_value;
                }
                let magnitude = value.abs();
                if magnitude.is_finite() {
                    input_peak = input_peak.max(magnitude);
                    if magnitude > 1.0 {
                        input_clips += 1;
                    }
                }
            }
        }

        trace.mark(Stage::Input);

        let len = block as usize;
        let (current, fading) = models.current_and_fade_mut();
        let has_fading = fading.is_some();
        let has_model_chain = current.is_some() || has_fading;
        if has_model_chain {
            if let Some(model) = current {
                render_model(
                    model,
                    &buffers.model_input[..len],
                    &mut buffers.model_output[..len],
                    self.oversample_factor,
                    &mut buffers.oversample_input[..],
                    &mut buffers.oversample_output[..],
                    &mut buffers.resample_l[..],
                    &mut buffers.resample_r[..],
                    &mut buffers.resample_stage[..],
                    &mut buffers.resample_host_r[..],
                    rt_status,
                );
                for sample in &mut buffers.model_output[..len] {
                    *sample *= model.output_mult_adj;
                }
            } else {
                buffers.model_output[..len].fill(0.0);
            }

            if let Some(old) = fading {
                render_model(
                    old,
                    &buffers.fade_input[..len],
                    &mut buffers.fade_output[..len],
                    self.oversample_factor,
                    &mut buffers.oversample_input[..],
                    &mut buffers.oversample_output[..],
                    &mut buffers.resample_l[..],
                    &mut buffers.resample_r[..],
                    &mut buffers.resample_stage[..],
                    &mut buffers.resample_host_r[..],
                    rt_status,
                );
                for sample in &mut buffers.fade_output[..len] {
                    *sample *= old.output_mult_adj;
                }
            }
        }
        trace.mark(Stage::Model);

        let processed: &mut [f32] = if has_model_chain {
            if let Some((start, step, _)) = fade_state {
                for (index, sample) in buffers.model_output[..len].iter_mut().enumerate() {
                    let mix = (start + step * index as f32).clamp(0.0, 1.0);
                    *sample = *sample * mix + buffers.fade_output[index] * (1.0 - mix);
                }
            }

            let output_gain = db_to_linear(output_target);
            for sample in &mut buffers.model_output[..len] {
                *sample *= if output_settled {
                    output_gain
                } else {
                    db_to_linear(self.output_smoother.next(output_target))
                };
            }
            &mut buffers.model_output[..len]
        } else {
            // `has_model` is false on this branch, so there is no current model
            // and `input_adjust` is exactly 1.0: multiplying and dividing the
            // gain by 1.0 give the same bits, so the `/` mutant is equivalent.
            let input_gain = db_to_linear(input_target) * input_adjust;
            let output_gain = db_to_linear(output_target);
            for (target, source) in buffers.output[..len].iter_mut().zip(&buffers.input[..len]) {
                let in_gain = if input_settled {
                    input_gain
                } else {
                    // Same 1.0 factor as above: `*` and `/` agree for every
                    // finite gain, so this mutant is equivalent.
                    db_to_linear(self.input_smoother.next(input_target)) * input_adjust
                };
                let out_gain = if output_settled {
                    output_gain
                } else {
                    db_to_linear(self.output_smoother.next(output_target))
                };
                *target = *source * in_gain * out_gain;
            }
            &mut buffers.output[..len]
        };
        models.advance_fade(len);
        if !has_model_chain {
            models.note_rendered_without_model();
        }

        // The envelope must reach the cabinet input: the new oversampling
        // filters start from silence, and the cabinet's impulse response would
        // otherwise carry that start-up past the end of the fade.  It applies
        // to the processed chain only, so a bypassed dry signal stays audible.
        self.apply_oversample_gain(processed);
        trace.mark(Stage::Fade);

        cab.process(processed, cab_enabled, Some(rt_status));
        trace.mark(Stage::Cab);
        check_rt_status(engine, rt_status);
        self.bypass
            .mix(engine.controls.bypass(), dry, processed, block);
        if self.oversample_phase != OversamplePhase::Idle {
            self.oversample_position += block as usize;
        }

        let (output_peak, output_clips) = block_peak(processed);
        engine
            .telemetry
            .set_levels(input_peak, input_clips, output_peak, output_clips);
        trace.mark(Stage::Mix);

        convert::mono_to_playback(
            processed,
            &mut buffers.playback_raw[..playback_needed],
            block,
            playback_config.channels,
            playback_config.format,
        )
        .unwrap_or_else(|_| buffers.playback_raw[..playback_needed].fill(0));
        trace.mark(Stage::Out);
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "resampler and oversampling scratch buffers are borrowed separately to avoid aliasing; grouping them needs an engine refactor"
)]
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn render_model(
    model: &mut LoadedNam,
    input: &[f32],
    output: &mut [f32],
    factor: u8,
    os_input: &mut [f32],
    os_output: &mut [f32],
    resample_l: &mut [f32],
    resample_r: &mut [f32],
    resample_stage: &mut [f32],
    resample_host_r: &mut [f32],
    rt_status: &RtStatusFlags,
) {
    let len = input.len();
    if let Some(resampler) = model.resampler.as_mut() {
        let input_progress = resampler.process_input_mono(input, resample_l, resample_r);
        let model_len = input_progress.samples_written;
        let carry_len = model.resample_carry_len.min(model.resample_carry.len());
        let total = carry_len + model_len;
        if total > resample_stage.len() {
            output.fill(0.0);
            return;
        }
        resample_stage[..carry_len].copy_from_slice(&model.resample_carry[..carry_len]);
        model.model.process(
            &resample_l[..model_len],
            &mut resample_stage[carry_len..total],
        );
        let output_progress = resampler.process_output_mono(
            &resample_stage[..total],
            &mut output[..len],
            &mut resample_host_r[..len],
        );
        let consumed = output_progress.samples_read.min(total);
        let leftover = total - consumed;
        model.resample_carry[..leftover].copy_from_slice(&resample_stage[consumed..total]);
        model.resample_carry_len = leftover;
        output[output_progress.samples_written..len].fill(0.0);
        return;
    }
    match factor {
        1 => {
            if model.os_factor != 1 {
                model.os_x2.reset();
                model.os_factor = 1;
            }
            let os_len = model
                .os_x2
                .upsample(input, &mut os_input[..len * 2], Some(rt_status));
            model
                .model
                .process(&os_input[..os_len], &mut os_output[..os_len]);
            model
                .os_x2
                .downsample(&os_output[..os_len], &mut output[..len], Some(rt_status));
        }
        2 => {
            if model.os_factor != 2 {
                model.os_x4.reset();
                model.os_factor = 2;
            }
            let os_len = model
                .os_x4
                .upsample(input, &mut os_input[..len * 4], Some(rt_status));
            model
                .model
                .process(&os_input[..os_len], &mut os_output[..os_len]);
            model
                .os_x4
                .downsample(&os_output[..os_len], &mut output[..len], Some(rt_status));
        }
        _ => {
            model.os_factor = 0;
            model.model.process(input, &mut output[..len]);
        }
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn check_rt_status(engine: &EngineShared, rt_status: &RtStatusFlags) {
    let flags = [
        RT_STATUS_HOST_CONTRACT_VIOLATION,
        RT_STATUS_CABSIM_CONTRACT_VIOLATION,
        RT_STATUS_NON_FINITE_INPUT_DETECTED,
    ];
    let mut violated = false;
    for flag in flags {
        if rt_status.check_flag(flag) {
            rt_status.clear_flag(flag);
            violated = true;
        }
    }
    if violated {
        engine
            .telemetry
            .notice
            .write("DSP contract violation detected and contained.".as_bytes());
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn oversample_telemetry(uses_resampler: bool, factor: u8, latency: u32) -> (u8, u32) {
    if uses_resampler {
        (0, 0)
    } else {
        (factor, latency)
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn update_delays(
    engine: &EngineShared,
    capture_delay: Option<i32>,
    playback_delay: Option<i32>,
    block: u32,
    rate: u32,
) {
    if let Some(delay) = capture_delay {
        engine
            .telemetry
            .capture_delay_frames
            .store(delay, Ordering::Relaxed);
    }
    if let Some(delay) = playback_delay {
        engine
            .telemetry
            .playback_delay_frames
            .store(delay, Ordering::Relaxed);
    }
    if let (Some(capture), Some(playback)) = (capture_delay, playback_delay) {
        let oversample = engine
            .telemetry
            .oversample_latency_frames
            .load(Ordering::Relaxed);
        let resampler = engine
            .telemetry
            .resampler_latency_frames
            .load(Ordering::Relaxed);
        let cab = engine.telemetry.cab_latency_frames.load(Ordering::Relaxed);
        let queued = capture.max(0) as f64
            + playback.max(0) as f64
            + f64::from(block)
            + f64::from(oversample)
            + f64::from(resampler)
            + f64::from(cab);
        let latency_us = queued / f64::from(rate) * 1.0e6;
        engine.telemetry.estimated_latency_us.store(
            latency_us.min(f64::from(u32::MAX)) as u32,
            Ordering::Relaxed,
        );
    }
}

struct AudioGuard;

impl AudioGuard {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn enter() -> Self {
        alloc_audit::enter_audio();
        Self
    }
}

impl Drop for AudioGuard {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn drop(&mut self) {
        alloc_audit::leave_audio();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplex_log_names_the_usable_devices() {
        let engine = EngineShared::new();
        log_duplex_devices(&engine);
        let message = engine.last_log().expect("the log line");
        assert!(
            message == "No duplex device found. See --list-devices."
                || message.starts_with("Duplex devices here: "),
            "{message}"
        );
    }

    #[test]
    fn oversample_telemetry_restores_the_normal_path() {
        assert_eq!(oversample_telemetry(true, 2, 96), (0, 0));
        assert_eq!(oversample_telemetry(false, 2, 96), (2, 96));
    }

    #[test]
    fn rollback_flag_is_set_when_restoring_the_previous_config() {
        let engine = EngineShared::new();
        let path = std::path::PathBuf::from("/tmp/current.nam");
        *lock(&engine.desired_model) = Some(path.clone());
        let restore = EngineConfig {
            device: "hw:1,0".to_string(),
            period: 128,
            buffer: 256,
            rate: 48_000,
            input_channel: 0,
            rt_priority: 70,
            no_rt: false,
            rt_hardening: false,
            rt_cpu: None,
            initial_model: None,
        };
        let returned = restore_after_refusal(
            &engine,
            restore,
            &AppError::Audio("refus of test".to_string()),
        );
        assert!(engine.rollback.load(Ordering::Acquire));
        assert_eq!(returned.initial_model.as_deref(), Some(path.as_path()));
        assert_eq!(returned.period, 128);
    }

    #[test]
    fn rollback_only_for_setup_failures_once() {
        assert!(should_rollback(true, true, false));
        assert!(!should_rollback(true, false, false));
        assert!(!should_rollback(true, true, true));
        assert!(!should_rollback(false, true, false));
    }

    #[test]
    fn rt_telemetry_stores_readable_selection_text() {
        let engine = EngineShared::new();
        let report = rt::RtReport {
            rt_enabled: true,
            policy: 0,
            priority: 75,
            mlock: false,
            hardening: true,
            hardening_succeeded: 0,
            hardening_failed: 0,
            housekeeping_cpus: vec![0, 1, 4, 5, 6, 7],
            is_isolated: true,
            nohz_full: false,
            core_reason: Some(crate::system::rules::CoreReason::ConservativeHeuristic),
            selection_reason: "chosen by heuristic".to_string(),
            messages: Vec::new(),
            pm_qos: None,
        };
        publish_rt_text(&engine, &report);
        assert_eq!(engine.telemetry.rt_reason.read(), "chosen by heuristic");
        assert_eq!(engine.telemetry.rt_housekeeping.read(), "0-1,4-7");
    }
}

#[cfg(test)]
mod resampler_tests {
    use super::*;
    use std::path::Path;

    use neural_amp_modeler_rs::dsp::resampler::NamResampler;
    use neural_amp_modeler_rs::models::NamModel;
    use neural_amp_modeler_rs::prelude::*;

    #[test]
    fn resampler_consumes_a_host_block_at_the_supported_maximum_rate() {
        let mut resampler = NamResampler::new_simple(48_000, 176_400).expect("resampler");
        let host = vec![0.1f32; 1024];
        let mut left = vec![0.0f32; 4096];
        let mut right = vec![0.0f32; 4096];
        let progress = resampler.process_input_mono(&host, &mut left, &mut right);
        assert_eq!(progress.samples_read, host.len());
        assert!(progress.samples_written <= 4096);
        assert!(left[..progress.samples_written]
            .iter()
            .all(|sample| sample.is_finite()));
    }

    fn leftover_test_model() -> LoadedNam {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0],
            "sample_rate":44100}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic 44.1 kHz model");
        let mut model = pair.model_l.take().expect("model");
        model.set_max_buffer_size(4096).expect("max block");
        model.reset(44_100, 4096).expect("reset");
        let resampler = NamResampler::new_simple(48_000, 44_100).expect("resampler");
        LoadedNam::for_test(model, 44_100, Some(4096), Path::new("/tmp/resample.nam"))
            .with_resampler(resampler, 12)
            .with_resample_carry(4096 + 512)
    }

    #[test]
    fn render_model_carries_output_resampler_leftovers() {
        let input = vec![0.1f32; 1024];
        let mut output_a = vec![0.0f32; 1024];
        let mut output_b = vec![0.0f32; 1024];
        let mut resample_l = vec![0.0f32; 4096];
        let mut resample_r = vec![0.0f32; 4096];
        let mut resample_stage = vec![0.0f32; 4608];
        let mut host_r = vec![0.0f32; 1024];
        let rt = RtStatusFlags::new();
        let mut a = leftover_test_model();
        let mut b = leftover_test_model();

        crate::alloc_audit::enter_audio();
        let allocs = crate::alloc_audit::allocations();
        let deallocs = crate::alloc_audit::deallocations();

        // First block: both models start from an empty carry, so they agree.
        render_model(
            &mut a,
            &input,
            &mut output_a,
            0,
            &mut [],
            &mut [],
            &mut resample_l,
            &mut resample_r,
            &mut resample_stage,
            &mut host_r,
            &rt,
        );
        render_model(
            &mut b,
            &input,
            &mut output_b,
            0,
            &mut [],
            &mut [],
            &mut resample_l,
            &mut resample_r,
            &mut resample_stage,
            &mut host_r,
            &rt,
        );
        assert!(output_a.iter().all(|sample| sample.is_finite()));
        assert!(output_a == output_b, "identical models disagree on block 1");

        // The output resampler cannot consume the whole model-rate block: one
        // sample must wait for the next call.
        assert_eq!(a.resample_carry_len, 1);
        assert_eq!(b.resample_carry_len, 1);
        assert!((a.resample_carry[0] - 0.1).abs() < 1.0e-6);

        // `b` loses the leftover: if the next block does not read the carry,
        // both outputs stay identical even though `b` was starved of one
        // sample.
        b.resample_carry[0] = 0.0;
        render_model(
            &mut a,
            &input,
            &mut output_a,
            0,
            &mut [],
            &mut [],
            &mut resample_l,
            &mut resample_r,
            &mut resample_stage,
            &mut host_r,
            &rt,
        );
        render_model(
            &mut b,
            &input,
            &mut output_b,
            0,
            &mut [],
            &mut [],
            &mut resample_l,
            &mut resample_r,
            &mut resample_stage,
            &mut host_r,
            &rt,
        );
        assert!(output_a.iter().all(|sample| sample.is_finite()));
        assert!(
            output_a != output_b,
            "the second block did not use the leftover from the first"
        );

        assert_eq!(crate::alloc_audit::allocations(), allocs);
        assert_eq!(crate::alloc_audit::deallocations(), deallocs);
        crate::alloc_audit::leave_audio();
    }
}

#[cfg(test)]
mod overlap_regression_tests {
    use super::*;
    use neural_amp_modeler_rs::models::NamModel;
    use neural_amp_modeler_rs::prelude::*;

    fn identity_model(path: &str) -> LoadedNam {
        let system = SystemSnapshot::capture();
        let json = br#"{"version":"0.7.0","architecture":"Linear",
            "config":{"receptive_field":1,"bias":false},"weights":[1.0],
            "sample_rate":48000}"#;
        let mut pair =
            load_and_build_model_from_bytes(json, &system, false, LoadOptions::default())
                .expect("synthetic model");
        let mut model = pair.model_l.take().expect("mono model");
        model.set_max_buffer_size(1024).expect("max block");
        model.reset(48_000, 1024).expect("reset");
        LoadedNam::for_test(model, 48_000, Some(1024), std::path::Path::new(path))
            .with_topology("identity")
    }

    fn render(
        model: &mut LoadedNam,
        input: &[f32],
        output: &mut [f32],
        os_in: &mut [f32],
        os_out: &mut [f32],
        rt: &RtStatusFlags,
    ) {
        let mut rl = [];
        let mut rr = [];
        let mut stage = [];
        let mut host_r = [];
        render_model(
            model,
            input,
            output,
            1,
            os_in,
            os_out,
            &mut rl,
            &mut rr,
            &mut stage,
            &mut host_r,
            rt,
        );
    }

    #[test]
    fn model_switch_does_not_reuse_the_wrong_oversampling_history() {
        let mut old = identity_model("/tmp/old.nam");
        let mut new = identity_model("/tmp/new.nam");
        let block = 128;
        let mut os_in = vec![0.0f32; block * 2];
        let mut os_out = vec![0.0f32; block * 2];
        let rt = RtStatusFlags::new();
        let mut input = vec![0.0f32; block];
        let mut old_out = vec![0.0f32; block];
        let mut new_out = vec![0.0f32; block];
        let mut fade_out = vec![0.0f32; block];
        let mut phase = 0.0f32;

        let fill_sine = |input: &mut [f32], phase: &mut f32| {
            for sample in input.iter_mut() {
                *sample = 0.8 * phase.sin();
                *phase += 0.01;
            }
        };
        for _ in 0..8 {
            fill_sine(&mut input, &mut phase);
            render(&mut old, &input, &mut old_out, &mut os_in, &mut os_out, &rt);
        }
        let last_old = old_out[block - 1];
        fill_sine(&mut input, &mut phase);
        render(&mut new, &input, &mut new_out, &mut os_in, &mut os_out, &rt);
        render(
            &mut old,
            &input,
            &mut fade_out,
            &mut os_in,
            &mut os_out,
            &rt,
        );
        let seam = (fade_out[0] - last_old).abs();
        assert!(
            seam < 0.02,
            "oversampling seam at model switch is {seam:.3} (expected ~0.02)"
        );
    }
}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod engine_tests;

#[cfg(all(test, target_arch = "x86_64"))]
#[allow(deprecated)]
mod ftz_daz_tests {
    use super::*;
    use core::arch::x86_64::{_mm_getcsr, _mm_setcsr};

    struct MxcsrGuard(u32);

    impl Drop for MxcsrGuard {
        fn drop(&mut self) {
            // SAFETY: MXCSR is per-thread, and this restores the value captured by `set_mxcsr`.
            unsafe { _mm_setcsr(self.0) };
        }
    }

    fn set_mxcsr(value: u32) -> MxcsrGuard {
        // SAFETY: MXCSR is per-thread; reading it has no side effects.
        let original = unsafe { _mm_getcsr() };
        // SAFETY: MXCSR is per-thread; the guard restores the previous value.
        unsafe { _mm_setcsr(value) };
        MxcsrGuard(original)
    }

    #[test]
    #[cfg_attr(miri, ignore = "MXCSR intrinsics are unsupported by Miri")]
    fn ensure_ftz_daz_sets_both_bits_and_counts_one_restore() {
        let engine = EngineShared::new();
        let _guard = set_mxcsr(0x1F80);
        ensure_ftz_daz(&engine);
        // SAFETY: MXCSR is per-thread; reading it has no side effects.
        let csr = unsafe { _mm_getcsr() };
        assert_eq!(csr & 0x8040, 0x8040);
        assert_eq!(engine.telemetry.ftz_restores.load(Ordering::Relaxed), 1);
    }

    #[test]
    #[cfg_attr(miri, ignore = "MXCSR intrinsics are unsupported by Miri")]
    fn ensure_ftz_daz_is_a_noop_when_both_bits_are_present() {
        let engine = EngineShared::new();
        let _guard = set_mxcsr(0x9FC0);
        ensure_ftz_daz(&engine);
        // SAFETY: MXCSR is per-thread; reading it has no side effects.
        let csr = unsafe { _mm_getcsr() };
        assert_eq!(csr & 0x8040, 0x8040);
        assert_eq!(engine.telemetry.ftz_restores.load(Ordering::Relaxed), 0);
    }

    #[test]
    #[cfg_attr(miri, ignore = "MXCSR intrinsics are unsupported by Miri")]
    fn ensure_ftz_daz_fills_a_partial_mask() {
        let engine = EngineShared::new();
        let _guard = set_mxcsr(0x9F80);
        ensure_ftz_daz(&engine);
        // SAFETY: MXCSR is per-thread; reading it has no side effects.
        let csr = unsafe { _mm_getcsr() };
        assert_eq!(csr & 0x8040, 0x8040);
        assert_eq!(engine.telemetry.ftz_restores.load(Ordering::Relaxed), 1);
    }
}

#[cfg(test)]
mod update_delays_tests {
    use super::*;

    fn run(
        capture: Option<i32>,
        playback: Option<i32>,
        block: u32,
        rate: u32,
        oversample: u32,
        resampler: u32,
        cab: u32,
    ) -> EngineShared {
        let engine = EngineShared::new();
        engine
            .telemetry
            .oversample_latency_frames
            .store(oversample, Ordering::Relaxed);
        engine
            .telemetry
            .resampler_latency_frames
            .store(resampler, Ordering::Relaxed);
        engine
            .telemetry
            .cab_latency_frames
            .store(cab, Ordering::Relaxed);
        update_delays(&engine, capture, playback, block, rate);
        engine
    }

    fn estimate(engine: &EngineShared) -> u32 {
        engine
            .telemetry
            .estimated_latency_us
            .load(Ordering::Relaxed)
    }

    fn capture_delay(engine: &EngineShared) -> i32 {
        engine
            .telemetry
            .capture_delay_frames
            .load(Ordering::Relaxed)
    }

    fn playback_delay(engine: &EngineShared) -> i32 {
        engine
            .telemetry
            .playback_delay_frames
            .load(Ordering::Relaxed)
    }

    #[test]
    fn reference_latency() {
        let engine = run(Some(200), Some(422), 128, 48_000, 0, 0, 0);
        assert_eq!(capture_delay(&engine), 200);
        assert_eq!(playback_delay(&engine), 422);
        assert_eq!(estimate(&engine), 15_625);
    }

    #[test]
    fn negative_capture_is_published_raw_but_clamped_for_the_estimate() {
        let engine = run(Some(-6), Some(622), 128, 48_000, 0, 0, 0);
        assert_eq!(capture_delay(&engine), -6);
        assert_eq!(playback_delay(&engine), 622);
        assert_eq!(estimate(&engine), 15_625);
    }

    #[test]
    fn negative_playback_is_published_raw_but_clamped_for_the_estimate() {
        let engine = run(Some(622), Some(-6), 128, 48_000, 0, 0, 0);
        assert_eq!(capture_delay(&engine), 622);
        assert_eq!(playback_delay(&engine), -6);
        assert_eq!(estimate(&engine), 15_625);
    }

    #[test]
    fn two_times_oversampling_latency() {
        let engine = run(Some(200), Some(410), 128, 48_000, 12, 0, 0);
        assert_eq!(estimate(&engine), 15_625);
    }

    #[test]
    fn four_times_oversampling_latency() {
        let engine = run(Some(200), Some(404), 128, 48_000, 18, 0, 0);
        assert_eq!(estimate(&engine), 15_625);
    }

    #[test]
    fn resampler_and_cab_latency() {
        let engine = run(Some(200), Some(338), 128, 48_000, 0, 20, 64);
        assert_eq!(estimate(&engine), 15_625);
    }

    #[test]
    fn measured_ir_and_resampler_latency_reach_the_estimate() {
        let engine = run(Some(200), Some(410), 128, 48_000, 0, 7, 68);
        assert_eq!(estimate(&engine), 16_937);
    }

    #[test]
    fn missing_playback_delay_keeps_the_previous_estimate() {
        let engine = EngineShared::new();
        engine
            .telemetry
            .estimated_latency_us
            .store(12_345, Ordering::Relaxed);
        engine
            .telemetry
            .playback_delay_frames
            .store(-1, Ordering::Relaxed);
        update_delays(&engine, Some(200), None, 128, 48_000);
        assert_eq!(capture_delay(&engine), 200);
        assert_eq!(playback_delay(&engine), -1);
        assert_eq!(estimate(&engine), 12_345);
    }
}
