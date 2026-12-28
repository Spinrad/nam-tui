//! The Audio page's pending settings (period, periods, buffer, channel) and
//! the `a` key, which sends them to the audio thread.

use std::sync::atomic::Ordering;

use crate::ipc::AudioCommand;
use crate::shared::{lock, EngineConfig};
use crate::telemetry::EngineState;
use crate::text::plural;
use crate::ui::App;

/// Period sizes reachable with the arrow keys, in frames.
pub(super) const PERIOD_LADDER: [u32; 14] = [
    8, 16, 24, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024,
];

fn invalid_channel_status(input_channel: u32, capture_channels: u32) -> String {
    format!(
        "Channel {input_channel} invalid: negotiated capture has {capture_channels} {}.",
        plural(capture_channels, "channel", "channels")
    )
}

impl App {
    pub(super) fn sync_after_rollback(&mut self) {
        if !self.engine.rollback.load(Ordering::Acquire)
            || self.engine.telemetry.engine_state() != EngineState::Running
        {
            return;
        }
        if !self.engine.rollback.swap(false, Ordering::AcqRel) {
            return;
        }
        let telemetry = &self.engine.telemetry;
        let period = telemetry.period_frames.load(Ordering::Relaxed);
        let buffer = telemetry.buffer_frames.load(Ordering::Relaxed);
        if period > 0 {
            self.period = period;
        }
        if buffer > 0 {
            self.buffer = buffer;
            self.periods = (buffer / self.period.max(1)).clamp(2, 8);
        }
        self.input_channel = telemetry.input_channel.load(Ordering::Relaxed);
        let device = lock(&self.engine.active_device);
        if !device.is_empty() {
            self.device = device.clone();
        }
        let rt_priority = telemetry.rt_priority.load(Ordering::Relaxed);
        if rt_priority > 0 {
            self.rt_priority = rt_priority;
        }
        if let Some(running) = &*lock(&self.engine.active_config) {
            self.no_rt = running.no_rt;
            self.rt_hardening = running.rt_hardening;
            self.cpu_sleep = running.cpu_sleep;
            self.transfer = running.transfer;
        }
        self.audio_dirty = false;
        self.status =
            "Configuration refused: restored the previous audio configuration.".to_string();
    }

    pub(super) fn change_period(&mut self, direction: f32, shift: bool) {
        let next = if shift && direction < 0.0 {
            PERIOD_LADDER[0]
        } else if shift && direction > 0.0 {
            PERIOD_LADDER[PERIOD_LADDER.len() - 1]
        } else if direction < 0.0 {
            PERIOD_LADDER
                .iter()
                .rev()
                .copied()
                .find(|&rung| rung < self.period)
                .unwrap_or(PERIOD_LADDER[0])
        } else if direction > 0.0 {
            PERIOD_LADDER
                .iter()
                .copied()
                .find(|&rung| rung > self.period)
                .unwrap_or(PERIOD_LADDER[PERIOD_LADDER.len() - 1])
        } else {
            self.period
        };
        self.period = next;
        self.buffer = self.period.saturating_mul(self.periods);
        self.audio_dirty = true;
        self.status = format!("Target period: {} frames (press a to apply)", self.period);
    }

    pub(super) fn change_periods(&mut self, direction: f32) {
        let next = self.periods as i32 + direction as i32;
        self.periods = next.clamp(2, 8) as u32;
        self.buffer = self.period.saturating_mul(self.periods);
        self.audio_dirty = true;
        self.status = format!("Target periods: {} (press a to apply)", self.periods);
    }

    pub(super) fn change_buffer(&mut self, direction: f32) {
        let next = self.buffer as i32 + (self.period as i32 * direction as i32);
        self.buffer = next.clamp(
            self.period.saturating_mul(2) as i32,
            self.period.saturating_mul(8) as i32,
        ) as u32;
        self.periods = (self.buffer / self.period.max(1)).clamp(2, 8);
        self.buffer = self.period.saturating_mul(self.periods);
        self.audio_dirty = true;
        self.status = format!(
            "Target buffer: {} frames ({} periods) (press a to apply)",
            self.buffer, self.periods
        );
    }

    pub(super) fn change_channel(&mut self, direction: f32) {
        let next = self.input_channel as i32 + direction as i32;
        self.input_channel = next.clamp(0, 31) as u32;
        self.audio_dirty = true;
        self.status = format!("Pending channel: {} (press a to apply)", self.input_channel);
    }

    pub(super) fn apply_audio_settings(&mut self) {
        if !self.audio_dirty {
            self.status = "No pending audio change.".to_string();
            return;
        }
        if matches!(
            self.engine.telemetry.engine_state(),
            EngineState::Error | EngineState::Stopped
        ) {
            self.status = "Audio engine stopped: restart nam-tui.".to_string();
            return;
        }
        let capture_channels = self
            .engine
            .telemetry
            .capture_channels
            .load(Ordering::Relaxed);
        if capture_channels > 0 && self.input_channel >= capture_channels {
            self.status = invalid_channel_status(self.input_channel, capture_channels);
            return;
        }
        let pending = EngineConfig {
            device: self.device.clone(),
            period: self.period,
            buffer: self.buffer,
            rate: self.config.rate,
            input_channel: self.input_channel,
            rt_priority: self.rt_priority,
            no_rt: self.no_rt,
            rt_hardening: self.rt_hardening,
            cpu_sleep: self.cpu_sleep,
            transfer: self.transfer,
            rt_cpu: self.config.rt_cpu,
            initial_model: None,
        };
        *lock(&self.engine.pending_config) = Some(pending);
        if self.commands.push(AudioCommand::Reconfigure).is_ok() {
            self.audio_dirty = false;
            self.note_applied_audio_settings();
            self.status = "Audio restart: negotiating the new configuration…".to_string();
        } else {
            *lock(&self.engine.pending_config) = None;
            self.status = "Command queue full: try again.".to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_channel_message_uses_a_plural() {
        assert_eq!(
            invalid_channel_status(1, 1),
            "Channel 1 invalid: negotiated capture has 1 channel."
        );
        assert_eq!(
            invalid_channel_status(2, 2),
            "Channel 2 invalid: negotiated capture has 2 channels."
        );
    }
}
