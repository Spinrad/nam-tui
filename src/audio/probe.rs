//! Offline-testable latency probe for `--measure-latency`.
//!
//! `LatencyProbe` records both capture inputs and writes a known pulse on
//! output 2 while leaving output 1 alone.  Its audio thread hooks allocate
//! nothing; the buffers are reserved when it is built.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

use crate::alsa::pcm::StreamConfig;
use crate::audio::convert::{capture_to_mono, write_probe_playback};
use crate::audio::MAX_BLOCK;

/// Pulse length in frames when a `LatencyProbeSettings` uses its defaults.
pub const DEFAULT_PULSE_FRAMES: u32 = 8;
/// Pulse level, −6 dBFS, when a `LatencyProbeSettings` uses its defaults.
pub const DEFAULT_PULSE_LEVEL: f32 = 0.5;

/// Settings for one latency measurement.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LatencyProbeSettings {
    /// Capture channel carrying the pulse that went through the chain.
    pub sent_channel: u32,
    /// Capture channel carrying the returned output 1.
    pub returned_channel: u32,
    /// Frames recorded before the first pulse.
    pub settle_frames: u32,
    /// Frames between two pulses.
    pub interval_frames: u32,
    /// Number of pulses.
    pub pulses: u32,
    /// Length of one pulse, in frames.
    pub pulse_frames: u32,
    /// Level of one pulse.
    pub pulse_level: f32,
}

impl Default for LatencyProbeSettings {
    fn default() -> Self {
        Self {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: 0,
            interval_frames: 0,
            pulses: 0,
            pulse_frames: DEFAULT_PULSE_FRAMES,
            pulse_level: DEFAULT_PULSE_LEVEL,
        }
    }
}

/// A hook the audio loop carries, like a tracer.
pub trait Probe {
    /// Capture channels the session must ask for, input channel included.
    fn min_capture_channels(&self, input_channel: u32) -> u32 {
        input_channel.saturating_add(1)
    }

    /// Checks the configurations negotiated with the card.
    fn check(&self, capture: StreamConfig, playback: StreamConfig) -> Result<(), String>;

    /// Called just after the capture channel was converted to mono.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn capture(&mut self, raw: &[u8], frames: u32, capture_config: StreamConfig);

    /// Called just after the block was processed and converted to playback.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn after_process(
        &mut self,
        playback_raw: &mut [u8],
        frames: u32,
        playback_config: StreamConfig,
    );

    /// Starts a new audio session.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn reset(&mut self);
}

/// A probe that does nothing, and costs nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoProbe;

impl Probe for NoProbe {
    #[inline(always)]
    fn min_capture_channels(&self, input_channel: u32) -> u32 {
        input_channel.saturating_add(1)
    }

    #[inline(always)]
    fn check(&self, _capture: StreamConfig, _playback: StreamConfig) -> Result<(), String> {
        Ok(())
    }

    #[inline(always)]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn capture(&mut self, _raw: &[u8], _frames: u32, _capture_config: StreamConfig) {}

    #[inline(always)]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn after_process(
        &mut self,
        _playback_raw: &mut [u8],
        _frames: u32,
        _playback_config: StreamConfig,
    ) {
    }

    #[inline(always)]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn reset(&mut self) {}
}

/// Records two inputs and plays a pulse on output 2.
pub struct LatencyProbe {
    settings: LatencyProbeSettings,
    sent: Vec<f32>,
    returned: Vec<f32>,
    pulse_starts: Vec<usize>,
    pulse_block: Vec<f32>,
    recorded: usize,
    playback_position: usize,
    recording: bool,
    complete: bool,
    interrupted: bool,
    done: Arc<AtomicBool>,
    progress: Arc<AtomicUsize>,
}

impl LatencyProbe {
    /// Reserves every buffer on the calling thread, before the audio thread
    /// starts.
    pub fn new(settings: LatencyProbeSettings) -> Self {
        let capacity = (settings.settle_frames as usize).saturating_add(
            (settings.pulses as usize).saturating_mul(settings.interval_frames as usize),
        );
        let pulse_starts = (0..settings.pulses)
            .map(|index| {
                (settings.settle_frames as usize).saturating_add(
                    (index as usize).saturating_mul(settings.interval_frames as usize),
                )
            })
            .collect();
        Self {
            settings,
            sent: vec![0.0; capacity],
            returned: vec![0.0; capacity],
            pulse_starts,
            pulse_block: vec![0.0; MAX_BLOCK as usize],
            recorded: 0,
            playback_position: 0,
            recording: true,
            complete: false,
            interrupted: false,
            done: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(AtomicUsize::new(0)),
        }
    }

    /// The recorded sent input.
    pub fn sent(&self) -> &[f32] {
        &self.sent
    }

    /// The recorded returned input.
    pub fn returned(&self) -> &[f32] {
        &self.returned
    }

    /// Frames recorded so far.
    pub fn recorded_frames(&self) -> usize {
        self.recorded
    }

    /// The playback frame where each pulse starts.
    pub fn pulse_starts(&self) -> &[usize] {
        &self.pulse_starts
    }

    /// True once both recording buffers were filled.
    pub fn complete(&self) -> bool {
        self.complete
    }

    /// True when a new session started before recording was complete.
    pub fn interrupted(&self) -> bool {
        self.interrupted
    }

    /// The shared flag set once recording is complete.
    pub fn done_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.done)
    }

    /// The shared count of frames recorded so far.
    pub fn progress_counter(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.progress)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn finish_recording(&mut self) {
        if !self.complete {
            self.complete = true;
            self.recording = false;
            self.done.store(true, Ordering::Release);
        }
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
#[inline]
fn scheduled_pulse(position: usize, starts: &[usize], pulse_frames: u32, pulse_level: f32) -> f32 {
    let pulse_frames = pulse_frames as usize;
    if pulse_frames == 0 {
        return 0.0;
    }
    for &start in starts {
        if position < start {
            break;
        }
        if position - start < pulse_frames {
            return pulse_level;
        }
    }
    0.0
}

impl Probe for LatencyProbe {
    fn min_capture_channels(&self, input_channel: u32) -> u32 {
        input_channel
            .saturating_add(1)
            .max(self.settings.sent_channel.saturating_add(1))
            .max(self.settings.returned_channel.saturating_add(1))
    }

    fn check(&self, capture: StreamConfig, playback: StreamConfig) -> Result<(), String> {
        let needed_capture = self
            .settings
            .sent_channel
            .max(self.settings.returned_channel)
            .saturating_add(1);
        if capture.channels < needed_capture || playback.channels < 2 {
            return Err(format!(
                "--measure-latency needs two inputs and two outputs; the card gave {} and {}",
                capture.channels, playback.channels
            ));
        }
        Ok(())
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn capture(&mut self, raw: &[u8], frames: u32, capture_config: StreamConfig) {
        if !self.recording {
            return;
        }
        let capacity = self.sent.len();
        if self.recorded >= capacity {
            self.finish_recording();
            return;
        }
        let remaining = capacity - self.recorded;
        let count = (frames as usize).min(remaining);
        if count == 0 {
            return;
        }
        let start = self.recorded;
        let end = start + count;
        let count_frames = u32::try_from(count).unwrap_or(frames);
        let sent_channel = self.settings.sent_channel;
        let returned_channel = self.settings.returned_channel;
        if capture_to_mono(
            raw,
            count_frames,
            capture_config.channels,
            capture_config.format,
            sent_channel,
            &mut self.sent[start..end],
        )
        .is_err()
        {
            self.interrupted = true;
            self.recording = false;
            return;
        }
        if capture_to_mono(
            raw,
            count_frames,
            capture_config.channels,
            capture_config.format,
            returned_channel,
            &mut self.returned[start..end],
        )
        .is_err()
        {
            self.interrupted = true;
            self.recording = false;
            return;
        }
        self.recorded = end;
        self.progress.store(end, Ordering::Relaxed);
        if self.recorded == capacity {
            self.finish_recording();
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn after_process(
        &mut self,
        playback_raw: &mut [u8],
        frames: u32,
        playback_config: StreamConfig,
    ) {
        let count = (frames as usize).min(self.pulse_block.len());
        let starts = &self.pulse_starts;
        let pulse_frames = self.settings.pulse_frames;
        let pulse_level = self.settings.pulse_level;
        let complete = self.complete;
        let position_start = self.playback_position;
        for (offset, sample) in self.pulse_block[..count].iter_mut().enumerate() {
            *sample = if complete {
                0.0
            } else {
                scheduled_pulse(
                    position_start.saturating_add(offset),
                    starts,
                    pulse_frames,
                    pulse_level,
                )
            };
        }
        let _ = write_probe_playback(
            &self.pulse_block[..count],
            playback_raw,
            frames,
            playback_config.channels,
            playback_config.format,
        );
        self.playback_position = position_start.saturating_add(frames as usize);
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn reset(&mut self) {
        if self.recorded > 0 && !self.complete {
            self.interrupted = true;
            self.recording = false;
        }
        self.playback_position = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alsa::pcm::{SampleFormat, Transfer};
    use crate::audio::convert::mono_to_playback;

    fn config(channels: u32, format: SampleFormat) -> StreamConfig {
        StreamConfig {
            rate: 48_000,
            channels,
            format,
            period: 32,
            buffer: 64,
            periods: 2,
            transfer: Transfer::Rw,
        }
    }

    fn write_float_frame(raw: &mut [u8], frame: usize, channels: u32, values: &[f32]) {
        let frame_bytes = channels as usize * 4;
        for (channel, value) in values.iter().enumerate() {
            let offset = frame * frame_bytes + channel * 4;
            raw[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
    }

    fn float_sample(raw: &[u8], frame: usize, channel: usize, channels: u32) -> f32 {
        let offset = (frame * channels as usize + channel) * 4;
        f32::from_le_bytes([
            raw[offset],
            raw[offset + 1],
            raw[offset + 2],
            raw[offset + 3],
        ])
    }

    #[test]
    fn default_pulse_shape_is_eight_frames_at_half_level() {
        let settings = LatencyProbeSettings::default();
        assert_eq!(DEFAULT_PULSE_FRAMES, 8);
        assert_eq!(DEFAULT_PULSE_LEVEL, 0.5);
        assert_eq!(settings.sent_channel, 0);
        assert_eq!(settings.returned_channel, 1);
        assert_eq!(settings.pulse_frames, DEFAULT_PULSE_FRAMES);
        assert_eq!(settings.pulse_level, DEFAULT_PULSE_LEVEL);
    }

    #[test]
    fn pulse_schedule_lands_on_its_frames_across_block_boundaries() {
        let settings = LatencyProbeSettings {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: 10,
            interval_frames: 90,
            pulses: 3,
            pulse_frames: 30,
            pulse_level: 0.5,
        };
        for block in [32u32, 64, 100] {
            let mut probe = LatencyProbe::new(settings);
            probe.reset();
            assert_eq!(probe.pulse_starts(), &[10usize, 100, 190]);
            let playback_config = config(2, SampleFormat::FloatLe);
            let block_usize = block as usize;
            let mut playback_raw = vec![0u8; block_usize * 2 * 4];
            let processed = vec![0.125f32; block_usize];
            let total = 280 + block_usize;
            let blocks = total.div_ceil(block_usize);
            let mut position = 0usize;
            for _ in 0..blocks {
                mono_to_playback(
                    &processed,
                    &mut playback_raw,
                    block,
                    2,
                    SampleFormat::FloatLe,
                )
                .expect("playback");
                let before = playback_raw.clone();
                probe.after_process(&mut playback_raw, block, playback_config);
                for frame in 0..block_usize {
                    let global = position + frame;
                    let mut expected = 0.0f32;
                    for pulse in 0..settings.pulses {
                        let start = settings.settle_frames as usize
                            + pulse as usize * settings.interval_frames as usize;
                        if global >= start && global < start + settings.pulse_frames as usize {
                            expected = settings.pulse_level;
                        }
                    }
                    assert_eq!(
                        float_sample(&playback_raw, frame, 1, 2),
                        expected,
                        "block {block}: frame {global} on output 2"
                    );
                    let channel0 = frame * 8;
                    assert_eq!(
                        &playback_raw[channel0..channel0 + 4],
                        &before[channel0..channel0 + 4],
                        "block {block}: frame {global} on output 1 changed"
                    );
                }
                position += block_usize;
            }
        }
    }

    #[test]
    fn recording_keeps_both_capture_channels_exactly() {
        let settings = LatencyProbeSettings {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: 3,
            interval_frames: 5,
            pulses: 2,
            pulse_frames: 8,
            pulse_level: 0.5,
        };
        let mut probe = LatencyProbe::new(settings);
        probe.reset();
        let capture_config = config(2, SampleFormat::FloatLe);
        let block = 4u32;
        let block_usize = block as usize;
        let capacity = 13usize;
        let sent_signal: Vec<f32> = (0..capacity)
            .map(|frame| (frame as f32 - 6.0) / 32.0)
            .collect();
        let returned_signal: Vec<f32> = (0..capacity).map(|frame| -(frame as f32) / 64.0).collect();
        let mut position = 0usize;
        while !probe.complete() {
            let mut raw = vec![0u8; block_usize * 2 * 4];
            for frame in 0..block_usize {
                let global = position + frame;
                let sent = (global as f32 - 6.0) / 32.0;
                let returned = -(global as f32) / 64.0;
                write_float_frame(&mut raw, frame, 2, &[sent, returned]);
            }
            probe.capture(&raw, block, capture_config);
            position += block_usize;
            assert!(position <= 64, "the probe never filled");
        }
        assert_eq!(probe.recorded_frames(), capacity);
        assert!(probe.complete());
        assert!(probe.done_flag().load(Ordering::Acquire));
        assert_eq!(probe.sent(), sent_signal.as_slice());
        assert_eq!(probe.returned(), returned_signal.as_slice());
    }

    #[test]
    fn recording_stops_and_output_goes_silent_once_done() {
        let settings = LatencyProbeSettings {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: 4,
            interval_frames: 8,
            pulses: 1,
            pulse_frames: 8,
            pulse_level: 0.5,
        };
        let mut probe = LatencyProbe::new(settings);
        probe.reset();
        let capture_config = config(2, SampleFormat::FloatLe);
        let playback_config = config(2, SampleFormat::FloatLe);
        let block = 4u32;
        let block_usize = block as usize;
        let mut raw = vec![0u8; block_usize * 2 * 4];
        for frame in 0..block_usize {
            write_float_frame(&mut raw, frame, 2, &[0.25, -0.25]);
        }
        let mut playback_raw = vec![0u8; block_usize * 2 * 4];
        let processed = vec![0.125f32; block_usize];

        probe.capture(&raw, block, capture_config);
        assert!(!probe.complete());
        assert!(!probe.done_flag().load(Ordering::Acquire));
        mono_to_playback(
            &processed,
            &mut playback_raw,
            block,
            2,
            SampleFormat::FloatLe,
        )
        .expect("playback");
        probe.after_process(&mut playback_raw, block, playback_config);
        for frame in 0..block_usize {
            assert_eq!(float_sample(&playback_raw, frame, 1, 2), 0.0);
        }

        probe.capture(&raw, block, capture_config);
        assert!(!probe.complete());
        mono_to_playback(
            &processed,
            &mut playback_raw,
            block,
            2,
            SampleFormat::FloatLe,
        )
        .expect("playback");
        probe.after_process(&mut playback_raw, block, playback_config);
        for frame in 0..block_usize {
            assert_eq!(
                float_sample(&playback_raw, frame, 1, 2),
                settings.pulse_level
            );
        }

        probe.capture(&raw, block, capture_config);
        assert!(probe.complete());
        assert!(probe.done_flag().load(Ordering::Acquire));
        let recorded = probe.recorded_frames();
        let sent = probe.sent().to_vec();
        mono_to_playback(
            &processed,
            &mut playback_raw,
            block,
            2,
            SampleFormat::FloatLe,
        )
        .expect("playback");
        probe.after_process(&mut playback_raw, block, playback_config);
        for frame in 0..block_usize {
            assert_eq!(float_sample(&playback_raw, frame, 1, 2), 0.0);
        }

        for frame in 0..block_usize {
            write_float_frame(&mut raw, frame, 2, &[0.75, -0.75]);
        }
        probe.capture(&raw, block, capture_config);
        assert_eq!(probe.recorded_frames(), recorded);
        assert_eq!(probe.sent(), sent.as_slice());
        mono_to_playback(
            &processed,
            &mut playback_raw,
            block,
            2,
            SampleFormat::FloatLe,
        )
        .expect("playback");
        probe.after_process(&mut playback_raw, block, playback_config);
        for frame in 0..block_usize {
            assert_eq!(float_sample(&playback_raw, frame, 1, 2), 0.0);
        }
        assert!(probe.done_flag().load(Ordering::Acquire));
    }

    #[test]
    fn reset_mid_recording_marks_the_probe_interrupted() {
        let settings = LatencyProbeSettings {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: 0,
            interval_frames: 8,
            pulses: 2,
            pulse_frames: 8,
            pulse_level: 0.5,
        };
        let mut probe = LatencyProbe::new(settings);
        probe.reset();
        assert!(!probe.interrupted());
        let capture_config = config(2, SampleFormat::FloatLe);
        let block = 4u32;
        let mut raw = vec![0u8; block as usize * 2 * 4];
        for frame in 0..block as usize {
            write_float_frame(&mut raw, frame, 2, &[0.25, -0.25]);
        }
        probe.capture(&raw, block, capture_config);
        assert_eq!(probe.recorded_frames(), 4);
        assert!(!probe.interrupted());
        probe.reset();
        assert!(probe.interrupted());
        assert!(!probe.complete());
        let sent = probe.sent().to_vec();
        for frame in 0..block as usize {
            write_float_frame(&mut raw, frame, 2, &[0.75, -0.75]);
        }
        probe.capture(&raw, block, capture_config);
        assert_eq!(probe.recorded_frames(), 4);
        assert_eq!(probe.sent(), sent.as_slice());
        assert!(!probe.done_flag().load(Ordering::Acquire));
    }

    #[test]
    fn progress_counter_follows_recorded_frames_then_stops() {
        let settings = LatencyProbeSettings {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: 3,
            interval_frames: 5,
            pulses: 2,
            pulse_frames: 8,
            pulse_level: 0.5,
        };
        let mut probe = LatencyProbe::new(settings);
        probe.reset();
        let progress = probe.progress_counter();
        assert_eq!(progress.load(Ordering::Relaxed), 0);
        let capture_config = config(2, SampleFormat::FloatLe);
        let block = 4u32;
        let raw = vec![0u8; block as usize * 2 * 4];
        let capacity = 13usize;
        while !probe.complete() {
            probe.capture(&raw, block, capture_config);
            assert_eq!(
                progress.load(Ordering::Relaxed),
                probe.recorded_frames(),
                "the counter did not follow the recorded frames"
            );
        }
        assert_eq!(probe.recorded_frames(), capacity);
        assert_eq!(progress.load(Ordering::Relaxed), capacity);
        for _ in 0..3 {
            probe.capture(&raw, block, capture_config);
            assert_eq!(progress.load(Ordering::Relaxed), capacity);
        }
    }

    #[test]
    fn simulated_cables_carry_the_pulse_and_the_known_output() {
        let settings = LatencyProbeSettings {
            sent_channel: 0,
            returned_channel: 1,
            settle_frames: 64,
            interval_frames: 112,
            pulses: 2,
            pulse_frames: 8,
            pulse_level: 0.5,
        };
        let d1 = 32usize;
        let d2 = 64usize;
        let block = 32u32;
        let block_usize = block as usize;
        let capacity = 64 + 2 * 112;
        let known = |frame: usize| ((frame % 97) as f32 - 48.0) / 128.0;
        let mut probe = LatencyProbe::new(settings);
        probe.reset();
        let capture_config = config(2, SampleFormat::FloatLe);
        let playback_config = config(2, SampleFormat::FloatLe);
        let mut playback_raw = vec![0u8; block_usize * 2 * 4];
        let mut out1: Vec<f32> = Vec::new();
        let mut out2: Vec<f32> = Vec::new();
        let mut position = 0usize;
        while !probe.complete() {
            let mut capture_raw = vec![0u8; block_usize * 2 * 4];
            for frame in 0..block_usize {
                let global = position + frame;
                let sent_input = if global >= d1 {
                    out2.get(global - d1).copied().unwrap_or(0.0)
                } else {
                    0.0
                };
                let returned_input = if global >= d2 {
                    out1.get(global - d2).copied().unwrap_or(0.0)
                } else {
                    0.0
                };
                write_float_frame(&mut capture_raw, frame, 2, &[sent_input, returned_input]);
            }
            probe.capture(&capture_raw, block, capture_config);
            let mut processed = vec![0.0f32; block_usize];
            for (index, sample) in processed.iter_mut().enumerate() {
                *sample = known(position + index);
            }
            mono_to_playback(
                &processed,
                &mut playback_raw,
                block,
                2,
                SampleFormat::FloatLe,
            )
            .expect("playback");
            probe.after_process(&mut playback_raw, block, playback_config);
            for frame in 0..block_usize {
                out1.push(float_sample(&playback_raw, frame, 0, 2));
                out2.push(float_sample(&playback_raw, frame, 1, 2));
            }
            position += block_usize;
            assert!(position <= 1024, "the probe never filled");
        }
        assert_eq!(probe.recorded_frames(), capacity);
        assert!(probe.complete());
        assert!(!probe.interrupted());
        let sent = probe.sent();
        let returned = probe.returned();
        for &start in probe.pulse_starts() {
            let echo = start + d1;
            for frame in 0..settings.pulse_frames as usize {
                assert_eq!(
                    sent[echo + frame],
                    settings.pulse_level,
                    "pulse starting at {start}: frame {frame}"
                );
            }
            assert_eq!(sent[echo - 1], 0.0, "pulse starting at {start}");
            assert_eq!(
                sent[echo + settings.pulse_frames as usize],
                0.0,
                "pulse starting at {start}"
            );
        }
        for (frame, sample) in returned.iter().enumerate() {
            if frame < d2 {
                assert_eq!(*sample, 0.0, "returned frame {frame}");
            } else {
                assert_eq!(*sample, known(frame - d2), "returned frame {frame}");
            }
        }
    }

    #[test]
    fn verification_reports_the_two_streams_it_needs() {
        let probe = LatencyProbe::new(LatencyProbeSettings::default());
        let two_capture = config(2, SampleFormat::FloatLe);
        let two_playback = config(2, SampleFormat::FloatLe);
        let one_capture = config(1, SampleFormat::FloatLe);
        let one_playback = config(1, SampleFormat::FloatLe);
        assert_eq!(
            probe.check(two_capture, one_playback),
            Err(
                "--measure-latency needs two inputs and two outputs; the card gave 2 and 1"
                    .to_string()
            )
        );
        assert_eq!(
            probe.check(one_capture, two_playback),
            Err(
                "--measure-latency needs two inputs and two outputs; the card gave 1 and 2"
                    .to_string()
            )
        );
        assert_eq!(probe.check(two_capture, two_playback), Ok(()));
        assert_eq!(probe.min_capture_channels(0), 2);
        assert_eq!(probe.min_capture_channels(2), 3);
        let wider = LatencyProbe::new(LatencyProbeSettings {
            returned_channel: 3,
            ..LatencyProbeSettings::default()
        });
        assert_eq!(wider.min_capture_channels(0), 4);
        assert_eq!(NoProbe.min_capture_channels(0), 1);
        assert_eq!(NoProbe.min_capture_channels(3), 4);
        assert_eq!(NoProbe.check(two_capture, two_playback), Ok(()));
    }

    #[test]
    fn probe_hooks_do_not_allocate() {
        let mut probe = LatencyProbe::new(LatencyProbeSettings {
            settle_frames: 4,
            interval_frames: 4,
            pulses: 2,
            pulse_frames: 4,
            pulse_level: 0.5,
            ..LatencyProbeSettings::default()
        });
        probe.reset();
        let capture_config = config(2, SampleFormat::FloatLe);
        let playback_config = config(2, SampleFormat::FloatLe);
        let block = 32u32;
        let capture_raw = vec![0u8; block as usize * 2 * 4];
        let mut playback_raw = vec![0u8; block as usize * 2 * 4];
        crate::alloc_audit::enter_audio();
        let before_allocations = crate::alloc_audit::allocations();
        let before_deallocations = crate::alloc_audit::deallocations();
        for _ in 0..8 {
            probe.capture(&capture_raw, block, capture_config);
            probe.after_process(&mut playback_raw, block, playback_config);
        }
        let after_allocations = crate::alloc_audit::allocations();
        let after_deallocations = crate::alloc_audit::deallocations();
        crate::alloc_audit::leave_audio();
        assert_eq!(
            after_allocations, before_allocations,
            "the probe allocated on the audio path"
        );
        assert_eq!(
            after_deallocations, before_deallocations,
            "the probe deallocated on the audio path"
        );
    }

    #[test]
    fn no_probe_is_zero_sized() {
        assert_eq!(std::mem::size_of::<NoProbe>(), 0);
    }

    struct DefaultMinProbe;

    impl Probe for DefaultMinProbe {
        fn check(&self, _capture: StreamConfig, _playback: StreamConfig) -> Result<(), String> {
            Ok(())
        }

        fn capture(&mut self, _raw: &[u8], _frames: u32, _capture_config: StreamConfig) {}

        fn after_process(
            &mut self,
            _playback_raw: &mut [u8],
            _frames: u32,
            _playback_config: StreamConfig,
        ) {
        }

        fn reset(&mut self) {}
    }

    #[test]
    fn probe_defaults_to_the_input_channel_plus_one_capture_channel() {
        let probe = DefaultMinProbe;
        assert_eq!(probe.min_capture_channels(0), 1);
        assert_eq!(probe.min_capture_channels(3), 4);
    }
}
