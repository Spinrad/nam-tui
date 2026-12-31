//! ALSA full-duplex stream management and error recovery.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::alsa::pcm::{Pcm, PcmError, Request, Stream, StreamConfig, Transfer};
use crate::audio::buffers::Buffers;
use crate::audio::{LoopError, MAX_BLOCK};
use crate::error::{AppError, Result};
use crate::shared::EngineShared;
use crate::telemetry::EngineState;
use neural_amp_modeler_rs::common::spsc::RtStatusFlags;

pub struct Duplex {
    capture: Pcm,
    playback: Pcm,
    block: u32,
    linked: bool,
    link_supported: bool,
}

impl Duplex {
    pub fn open(
        device: &str,
        rate: u32,
        period: u32,
        buffer: u32,
        input_channel: u32,
    ) -> Result<Self> {
        Self::open_with_capture_channels(
            device,
            rate,
            period,
            buffer,
            input_channel,
            input_channel.saturating_add(1),
            Transfer::Rw,
        )
    }

    pub fn open_with_capture_channels(
        device: &str,
        rate: u32,
        period: u32,
        buffer: u32,
        input_channel: u32,
        min_capture_channels: u32,
        transfer: Transfer,
    ) -> Result<Self> {
        let request = Request {
            rate,
            period,
            buffer,
            input_channel,
            min_capture_channels,
            max_period: MAX_BLOCK,
            transfer,
        };
        let capture = Pcm::open_hw(device, Stream::Capture, &request).map_err(AppError::from)?;
        let playback = Pcm::open_hw(device, Stream::Playback, &request).map_err(AppError::from)?;

        let capture_config = capture.config();
        let playback_config = playback.config();
        if capture_config.channels <= input_channel {
            return Err(AppError::Audio(format!(
                "input channel {input_channel} does not exist (capture negotiated with {} channels)",
                capture_config.channels
            )));
        }
        let block = capture_config.period.min(playback_config.period);
        if !(8..=MAX_BLOCK).contains(&block) {
            return Err(AppError::Audio(format!(
                "invalid negotiated block size: {block}"
            )));
        }

        Ok(Self {
            capture,
            playback,
            block,
            linked: false,
            link_supported: true,
        })
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn block(&self) -> u32 {
        self.block
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn capture_config(&self) -> StreamConfig {
        self.capture.config()
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn playback_config(&self) -> StreamConfig {
        self.playback.config()
    }

    pub fn capture_name(&self) -> &str {
        self.capture.name()
    }

    pub fn playback_name(&self) -> &str {
        self.playback.name()
    }

    pub fn is_linked(&self) -> bool {
        self.linked
    }

    pub fn update_telemetry(&self, engine: &EngineShared) {
        let telemetry = &engine.telemetry;
        let capture = self.capture.config();
        let playback = self.playback.config();
        telemetry.sample_rate.store(capture.rate, Ordering::Relaxed);
        telemetry.period_frames.store(self.block, Ordering::Relaxed);
        telemetry
            .buffer_frames
            .store(playback.buffer, Ordering::Relaxed);
        telemetry.periods.store(playback.periods, Ordering::Relaxed);
        telemetry
            .capture_period_frames
            .store(capture.period, Ordering::Relaxed);
        telemetry
            .capture_buffer_frames
            .store(capture.buffer, Ordering::Relaxed);
        telemetry
            .playback_period_frames
            .store(playback.period, Ordering::Relaxed);
        telemetry
            .playback_buffer_frames
            .store(playback.buffer, Ordering::Relaxed);
        telemetry
            .capture_channels
            .store(capture.channels, Ordering::Relaxed);
        telemetry
            .playback_channels
            .store(playback.channels, Ordering::Relaxed);
        telemetry
            .capture_format
            .store(capture.format.code() as u8, Ordering::Relaxed);
        telemetry
            .playback_format
            .store(playback.format.code() as u8, Ordering::Relaxed);
        telemetry
            .capture_mmap
            .store(capture.transfer == Transfer::Mmap, Ordering::Relaxed);
        telemetry
            .playback_mmap
            .store(playback.transfer == Transfer::Mmap, Ordering::Relaxed);
        telemetry.linked.store(self.linked, Ordering::Relaxed);
    }

    /// Prepares both streams and links them when the driver supports it.
    /// Starting is a separate step so the caller can publish the link state
    /// before the streams consume their priming.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn prepare_and_link(&mut self) -> std::result::Result<(), PcmError> {
        self.capture
            .update_sw_params(self.block, self.capture.config().buffer.saturating_add(1))?;
        self.playback
            .update_sw_params(self.block, self.playback.config().buffer.saturating_add(1))?;
        self.capture.prepare()?;
        self.playback.prepare()?;

        self.linked = false;
        if self.link_supported {
            match Pcm::link_master(&mut self.playback, &mut self.capture) {
                Ok(()) => self.linked = true,
                Err(_) => {
                    self.link_supported = false;
                    self.linked = false;
                }
            }
        }
        Ok(())
    }

    /// Primes both streams with two blocks of silence and starts them.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn start(&mut self, silence: &[u8]) -> std::result::Result<(), PcmError> {
        let frame_bytes = self.playback.frame_bytes();
        let silence = &silence[..self.block as usize * frame_bytes];
        // Two periods of silence give the first capture block and the first
        // inference pass enough headroom.  The start threshold is above the
        // ring size, so priming never auto-starts the stream.
        for _ in 0..2 {
            write_exact_wait(
                &mut self.playback,
                silence,
                self.block,
                Duration::from_millis(500),
            )?;
        }

        if self.linked {
            self.playback.start()?;
        } else {
            self.playback.start()?;
            self.capture.start()?;
        }
        Ok(())
    }

    /// Prepares, links and starts both streams.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn arm(&mut self, silence: &[u8]) -> std::result::Result<(), PcmError> {
        self.prepare_and_link()?;
        self.start(silence)
    }

    /// Recovers the streams, then publishes the scheduling that the thread got
    /// back: it left real time for the recovery, and may not return to it.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn recover_session(
        &mut self,
        engine: &EngineShared,
        buffers: &Buffers,
        no_rt: bool,
        rt_priority: i32,
        rt_status: &RtStatusFlags,
    ) -> std::result::Result<(), LoopError> {
        engine.telemetry.set_engine_state(EngineState::Recovering);
        self.recover_rt(buffers.silence.as_slice(), no_rt, rt_priority, rt_status)
            .map_err(LoopError::Pcm)?;
        crate::rt::publish_recovery_scheduling(engine, no_rt, rt_status);
        engine.telemetry.set_engine_state(EngineState::Running);
        Ok(())
    }

    /// Reopens both PCMs with real-time scheduling temporarily suspended.
    /// Every recovery path must go through this method.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn recover_rt(
        &mut self,
        silence: &[u8],
        no_rt: bool,
        rt_priority: i32,
        rt_status: &RtStatusFlags,
    ) -> std::result::Result<(), PcmError> {
        let _scope = crate::rt::RealtimeSuspend::new(no_rt, rt_priority, rt_status);
        self.recover(silence)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn recover(&mut self, silence: &[u8]) -> std::result::Result<(), PcmError> {
        if self.linked {
            let _ = self.playback.unlink();
            self.linked = false;
        }
        let _ = self.capture.drop_stream();
        let _ = self.playback.drop_stream();
        self.arm(silence)
    }

    /// Waits until a full block is available and returns its frame count.
    /// `Ok(None)` means the deadline expired; the caller re-checks commands.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn wait_capture(
        &mut self,
        deadline: Instant,
    ) -> std::result::Result<Option<u32>, PcmError> {
        loop {
            match self.capture.avail_update() {
                Ok(available) if available >= self.block => return Ok(Some(available)),
                Ok(_) => {}
                Err(error) => return Err(error),
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            let remaining = (deadline - now).as_millis().clamp(1, 25) as i32;
            if self.capture.wait(remaining)? {
                continue;
            }
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn wait_playback(&mut self, deadline: Instant) -> std::result::Result<bool, PcmError> {
        loop {
            match self.playback.avail_update() {
                Ok(available) if available >= self.block => return Ok(true),
                Ok(_) => {}
                Err(error) => return Err(error),
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            let remaining = (deadline - now).as_millis().clamp(1, 25) as i32;
            if self.playback.wait(remaining)? {
                continue;
            }
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn read_capture(
        &mut self,
        buffer: &mut [u8],
        frames: u32,
        timeout: Duration,
    ) -> std::result::Result<(), PcmError> {
        read_exact_wait(&mut self.capture, buffer, frames, timeout)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn write_playback(
        &mut self,
        buffer: &[u8],
        frames: u32,
        timeout: Duration,
    ) -> std::result::Result<(), PcmError> {
        write_exact_wait(&mut self.playback, buffer, frames, timeout)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn discard_capture(
        &mut self,
        scratch: &mut [u8],
        frames: u32,
    ) -> std::result::Result<u32, PcmError> {
        let config = self.capture.config();
        let frame_bytes = config.channels as usize * config.format.bytes_per_sample();
        let mut remaining = frames;
        while remaining > 0 {
            let chunk = remaining.min(MAX_BLOCK);
            let needed = chunk as usize * frame_bytes;
            match self.capture.read(&mut scratch[..needed], chunk) {
                Ok(0) => break,
                Ok(read) => remaining = remaining.saturating_sub(read),
                Err(error) if error.is_again() => break,
                Err(error) => return Err(error),
            }
        }
        Ok(frames - remaining)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn delays(&self) -> (Option<i32>, Option<i32>) {
        let capture = self.capture.avail_delay().map(|(_, delay)| delay).ok();
        let playback = self.playback.avail_delay().map(|(_, delay)| delay).ok();
        (capture, playback)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "error recovery borrows duplex and buffers independently; grouping them would conflict with the caller's live borrows"
)]
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn handle_stream_error(
    engine: &EngineShared,
    duplex: &mut Duplex,
    buffers: &Buffers,
    error: &PcmError,
    capture: bool,
    no_rt: bool,
    rt_priority: i32,
    rt_status: &RtStatusFlags,
) -> std::result::Result<bool, LoopError> {
    if error.is_disconnected() {
        return Err(LoopError::Disconnected);
    }
    if error.is_xrun() {
        if capture {
            engine
                .telemetry
                .capture_xruns
                .fetch_add(1, Ordering::Relaxed);
        } else {
            engine
                .telemetry
                .playback_xruns
                .fetch_add(1, Ordering::Relaxed);
        }
        duplex.recover_session(engine, buffers, no_rt, rt_priority, rt_status)?;
        return Ok(true);
    }
    if error.is_suspended() {
        // Recover directly: resume_playback followed by recover would tear the
        // streams down immediately and make the resume pointless.
        duplex.recover_session(engine, buffers, no_rt, rt_priority, rt_status)?;
        return Ok(true);
    }
    if error.is_again() {
        return Ok(true);
    }
    Ok(false)
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn read_exact_wait(
    stream: &mut Pcm,
    buffer: &mut [u8],
    frames: u32,
    timeout: Duration,
) -> std::result::Result<(), PcmError> {
    let frame_bytes = stream.frame_bytes();
    let deadline = Instant::now() + timeout;
    let mut done = 0u32;
    while done < frames {
        let offset = done as usize * frame_bytes;
        match stream.read(&mut buffer[offset..], frames - done) {
            Ok(0) => return Err(PcmError::new("empty PCM read", -libc::EIO)),
            Ok(read) => done += read.min(frames - done),
            Err(error) if error.is_again() => {
                if Instant::now() >= deadline {
                    return Err(error);
                }
                let _ = stream.wait(5)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn write_exact_wait(
    stream: &mut Pcm,
    buffer: &[u8],
    frames: u32,
    timeout: Duration,
) -> std::result::Result<(), PcmError> {
    let frame_bytes = stream.frame_bytes();
    let deadline = Instant::now() + timeout;
    let mut done = 0u32;
    while done < frames {
        let offset = done as usize * frame_bytes;
        match stream.write(&buffer[offset..], frames - done) {
            Ok(0) => return Err(PcmError::new("empty PCM write", -libc::EIO)),
            Ok(written) => done += written.min(frames - done),
            Err(error) if error.is_again() => {
                if Instant::now() >= deadline {
                    return Err(error);
                }
                let _ = stream.wait(5)?;
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both streams on ALSA's `null` device: no sound card is involved.
    fn null_duplex(transfer: Transfer) -> Duplex {
        Duplex::open_with_capture_channels("null", 48_000, 128, 256, 0, 2, transfer)
            .expect("open the null device")
    }

    #[test]
    fn the_telemetry_says_which_transfer_each_stream_got() {
        for transfer in [Transfer::Rw, Transfer::Mmap] {
            let engine = EngineShared::new();
            null_duplex(transfer).update_telemetry(&engine);
            assert_eq!(engine.telemetry.transfer_text(), transfer.label());
        }
    }

    /// The thread may not get real time back: the page must not go on saying so.
    #[test]
    fn a_recovery_publishes_the_scheduling_it_got() {
        let engine = EngineShared::new();
        let telemetry = &engine.telemetry;
        let fifo = libc::SCHED_FIFO as u8;
        telemetry.rt_policy.store(fifo, Ordering::Relaxed);
        telemetry.set_engine_state(EngineState::Waiting);
        let buffers = Buffers::new();
        null_duplex(Transfer::Rw)
            .recover_session(&engine, &buffers, true, 70, &RtStatusFlags::new())
            .unwrap_or_else(|_| panic!("recovery"));
        let policy = telemetry.rt_policy.load(Ordering::Relaxed);
        assert_eq!(policy, libc::SCHED_OTHER as u8);
        assert_eq!(telemetry.engine_state(), EngineState::Running);
    }

    #[test]
    fn discarding_reads_the_frames_asked_for() {
        for transfer in [Transfer::Rw, Transfer::Mmap] {
            let mut duplex = null_duplex(transfer);
            duplex.arm(&vec![0; 32 * 1024]).expect("start");
            let mut scratch = vec![0; 32 * 1024];
            let discarded = duplex.discard_capture(&mut scratch, 300);
            assert_eq!(discarded.expect("discard"), 300);
        }
    }
}
