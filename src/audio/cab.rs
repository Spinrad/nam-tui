//! Cabinet IR slot owned by the audio thread.

use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;

use crate::audio::MAX_BLOCK;
use crate::ipc::{Consumer, Producer};

/// 10 ms at 48 kHz, applied per sample.
const CAB_FADE_FRAMES: usize = 480;

/// Longest zero-weight warm-up, in samples: about 170 ms at 48 kHz.
///
/// A new IR must run silently for as much of its length as the cap allows, so
/// the convolution has the input history its first output depends on.  The cap
/// keeps an unusually long IR from delaying every cabinet change by more than
/// about 170 ms; past it the fade starts with only part of the tail fed in,
/// which is the smallest error this latency bound allows.
const CAB_WARMUP_MAX: usize = 8192;

/// Samples a new IR runs at zero weight before its fade-in.
///
/// Covers the IR up to the 8192-sample cap, and never less than the partition
/// latency, which is how long the convolution needs before it produces any
/// output at all.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn warmup_frames(ir_len: usize, latency: usize) -> usize {
    latency.max(ir_len.min(CAB_WARMUP_MAX))
}

/// Command sent from the UI to the audio thread.  `Clear` removes the active
/// IR without allocating on the audio thread.
pub enum CabCommand {
    /// Installs `adapter` and carries `ir_len`, the length of its impulse
    /// response in samples.  The convolution engine keeps only whole
    /// partitions, so the exact length the warm-up needs must travel with the
    /// adapter.
    Set(Box<CabSimAdapter>, usize),
    Clear,
}

pub struct CabSlot<'a> {
    current: Option<Box<CabSimAdapter>>,
    fading: Option<Box<CabSimAdapter>>,
    fade_remaining: usize,
    warmup_remaining: usize,
    current_ir_len: usize,
    warmed: bool,
    level: f32,
    scratch: Vec<f32>,
    parking: [Option<Box<CabSimAdapter>>; 2],
    leaks: u64,
    retired: &'a mut Producer<Box<CabSimAdapter>, 4>,
}

impl<'a> CabSlot<'a> {
    pub fn new(retired: &'a mut Producer<Box<CabSimAdapter>, 4>) -> Self {
        Self {
            current: None,
            fading: None,
            fade_remaining: 0,
            warmup_remaining: 0,
            current_ir_len: 0,
            warmed: false,
            level: 0.0,
            scratch: vec![0.0; MAX_BLOCK as usize],
            parking: std::array::from_fn(|_| None),
            leaks: 0,
            retired,
        }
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
                CabCommand::Set(new, ir_len) => {
                    if self.level == 0.0 && self.fading.is_none() {
                        if let Some(old) = self.current.take() {
                            self.retire(old);
                        }
                        self.current = Some(new);
                        self.current_ir_len = ir_len;
                        self.warmup_remaining = 0;
                        self.warmed = false;
                    } else {
                        let had_current = self.current.is_some();
                        self.start_fade();
                        self.warmup_remaining = if had_current {
                            warmup_frames(ir_len, new.latency_samples())
                        } else {
                            0
                        };
                        self.current = Some(new);
                        self.current_ir_len = ir_len;
                        if !had_current {
                            self.level = 0.0;
                            self.warmed = false;
                        }
                    }
                }
                CabCommand::Clear => {
                    if self.level == 0.0 && self.fading.is_none() {
                        if let Some(old) = self.current.take() {
                            self.retire(old);
                        }
                        self.current_ir_len = 0;
                        self.warmup_remaining = 0;
                        self.warmed = false;
                    } else {
                        self.start_fade();
                        self.current = None;
                        self.current_ir_len = 0;
                        self.warmup_remaining = 0;
                    }
                }
            }
        }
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
        if let Some(old) = self.current.take() {
            self.fading = Some(old);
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
    fn retire(&mut self, cab: Box<CabSimAdapter>) {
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
    pub fn process(
        &mut self,
        samples: &mut [f32],
        enabled: bool,
        rt_status: Option<&RtStatusFlags>,
    ) {
        let len = samples.len();
        if self.fading.is_none() {
            if len > self.scratch.len() {
                if let Some(cab) = self.current.as_deref_mut() {
                    cab.process_block(samples, rt_status);
                }
                return;
            }
            let target = if enabled { 1.0 } else { 0.0 };
            if target > self.level && self.level == 0.0 && !self.warmed {
                self.warmup_remaining = self.current.as_ref().map_or(0, |cab| {
                    warmup_frames(self.current_ir_len, cab.latency_samples())
                });
                self.warmed = true;
            }
            if (self.level - target).abs() <= f32::EPSILON && self.warmup_remaining == 0 {
                if self.level >= 1.0 {
                    if let Some(cab) = self.current.as_deref_mut() {
                        cab.process_block(samples, rt_status);
                    }
                }
                return;
            }

            self.scratch[..len].copy_from_slice(samples);
            if let Some(cab) = self.current.as_deref_mut() {
                cab.process_block(&mut self.scratch[..len], rt_status);
            }
            let step = 1.0 / CAB_FADE_FRAMES as f32;
            // Reached only when |level - target| > f32::EPSILON (early return
            // above), so target != level and `>` is equivalent to `>=` here.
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
                cab.process_block(samples, rt_status);
            }
            self.retire_fading();
            return;
        }

        self.scratch[..len].copy_from_slice(samples);
        let (current, fading) = (self.current.as_deref_mut(), self.fading.as_deref_mut());
        if let Some(cab) = current {
            cab.process_block(samples, rt_status);
        }
        if let Some(cab) = fading {
            cab.process_block(&mut self.scratch[..len], rt_status);
        }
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
        if self.warmup_remaining == 0 && self.fade_remaining == 0 {
            self.finish_fade();
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn finish_fade(&mut self) {
        if let Some(old) = self.fading.take() {
            self.retire(old);
        }
        self.warmup_remaining = 0;
        if self.current.is_none() {
            self.level = 0.0;
            self.current_ir_len = 0;
            self.warmed = false;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn retire_fading(&mut self) {
        if let Some(old) = self.fading.take() {
            self.retire(old);
        }
        self.warmup_remaining = 0;
        if self.current.is_none() {
            self.level = 0.0;
            self.current_ir_len = 0;
            self.warmed = false;
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn latency(&self, enabled: bool) -> u32 {
        if !enabled {
            return 0;
        }
        self.current
            .as_ref()
            .or(self.fading.as_ref())
            .map_or(0, |cab| cab.latency_samples() as u32)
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
    use crate::ipc::SpscQueue;
    use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;
    use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;

    fn adapter(gain: f32) -> Box<CabSimAdapter> {
        let mut ir = vec![0.0f32; 128];
        ir[0] = gain;
        let conv = ConvEngine::new(&ir, 64).expect("conv");
        Box::new(CabSimAdapter::new(Box::new(conv)).expect("adapter"))
    }

    #[test]
    fn slot_applies_ir_only_when_enabled() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(requests_tx.push(CabCommand::Set(adapter(0.5), 128)).is_ok());
        slot.poll(&mut requests_rx);

        let mut input = vec![0.0f32; 128];
        input[0] = 1.0;
        let mut disabled = input.clone();
        slot.process(&mut disabled, false, None);
        assert_eq!(disabled, input);

        slot.process(&mut input, true, None);
        assert!(input.iter().any(|sample| sample.abs() > 1.0e-6));

        for _ in 0..16 {
            slot.process(&mut input, false, None);
        }
        assert!(slot.current.is_some(), "disable must retain the IR");
        assert_eq!(slot.level, 0.0);
        slot.process(&mut input, true, None);
        assert!(input.iter().any(|sample| sample.abs() > 1.0e-6));
    }

    #[test]
    fn replacing_an_ir_crossfades_and_retires_the_old_one() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(requests_tx.push(CabCommand::Set(adapter(0.5), 128)).is_ok());
        slot.poll(&mut requests_rx);
        // A crossfade now only applies while the cabinet is on (level 1.0);
        // replacing the IR at level 0 is a direct swap (see poll's dry branch).
        let mut warmup = vec![0.0f32; 64];
        for _ in 0..10 {
            slot.process(&mut warmup, true, None);
        }
        assert_eq!(slot.level, 1.0);
        assert!(requests_tx
            .push(CabCommand::Set(adapter(0.25), 128))
            .is_ok());
        slot.poll(&mut requests_rx);
        assert!(slot.fading.is_some());
        let mut block = vec![0.0f32; 64];
        block[0] = 1.0;
        slot.process(&mut block, true, None);
        assert!(slot.fading.is_some());
        assert!(retired_rx.is_empty());
        for _ in 0..128 {
            slot.process(&mut block, true, None);
            if slot.fading.is_none() {
                break;
            }
        }
        assert!(slot.fading.is_none());
        drop(retired_rx.pop().expect("old IR retired"));
    }
}

#[cfg(test)]
mod transitions_tests {
    use super::*;
    use crate::ipc::SpscQueue;
    use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;

    fn ir_adapter(ir: &[f32]) -> Box<CabSimAdapter> {
        let conv = ConvEngine::new(ir, 64).expect("conv");
        Box::new(CabSimAdapter::new(Box::new(conv)).expect("adapter"))
    }

    /// With the cabinet disabled and settled at level 0, replacing the
    /// IR must leave the signal dry.
    #[test]
    fn ir_change_while_disabled_stays_dry() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut a = vec![0.0f32; 128];
        a[0] = 0.5;
        assert!(requests_tx
            .push(CabCommand::Set(ir_adapter(&a), a.len()))
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut block = vec![1.0f32; 128];
        for _ in 0..8 {
            block.fill(1.0);
            slot.process(&mut block, false, None);
        }
        assert_eq!(slot.level, 0.0);
        let mut b = vec![0.0f32; 128];
        b[0] = 0.25;
        assert!(requests_tx
            .push(CabCommand::Set(ir_adapter(&b), b.len()))
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut worst = 0.0f32;
        for _ in 0..8 {
            block.fill(1.0);
            slot.process(&mut block, false, None);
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
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut ir = vec![0.0f32; 2048];
        ir[1000] = 1.0;
        assert!(requests_tx
            .push(CabCommand::Set(ir_adapter(&ir), ir.len()))
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut block = vec![0.0f32; 128];
        // The 2048-tap IR warms up for 2048 samples, then ramps for 480.
        for _ in 0..24 {
            block.fill(0.0);
            slot.process(&mut block, true, None); // level ramps to 1.0
        }
        block.fill(0.0);
        block[0] = 1.0;
        slot.process(&mut block, true, None); // impulse enters the IR
        assert!(requests_tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut requests_rx);
        let mut peak = 0.0f32;
        let mut peak_at = 0usize;
        for index in 0..32 {
            block.fill(0.0);
            slot.process(&mut block, true, None);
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
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut a = vec![0.0f32; 2048];
        a[1000] = 1.0;
        assert!(requests_tx
            .push(CabCommand::Set(ir_adapter(&a), a.len()))
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut block = vec![0.0f32; 128];
        // The 2048-tap IR warms up for 2048 samples, then ramps for 480.
        for _ in 0..24 {
            block.fill(0.0);
            slot.process(&mut block, true, None);
        }
        block.fill(0.0);
        block[0] = 1.0;
        slot.process(&mut block, true, None); // impulse enters A
        let mut b = vec![0.0f32; 128];
        b[0] = 1.0;
        assert!(requests_tx
            .push(CabCommand::Set(ir_adapter(&b), b.len()))
            .is_ok());
        slot.poll(&mut requests_rx);
        let mut peak = 0.0f32;
        let mut peak_at = 0usize;
        for index in 0..32 {
            block.fill(0.0);
            slot.process(&mut block, true, None);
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

    fn delta(gain: f32) -> Box<CabSimAdapter> {
        let mut ir = vec![0.0f32; 64];
        ir[0] = gain;
        ir_adapter(&ir)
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
    fn s1_second_set_waits_for_the_crossfade() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(1.0), 64)).is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![1.0f32; 64];
        for _ in 0..10 {
            buffer.fill(1.0);
            slot.process(&mut buffer, true, None);
        }
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut out = Vec::new();
        for index in 0..(1301 / 64 + 1) {
            if index == 1 {
                assert!(tx.push(CabCommand::Set(delta(0.25), 64)).is_ok());
            }
            slot.poll(&mut rx);
            buffer.fill(1.0);
            slot.process(&mut buffer, true, None);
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
    fn r1_reenabling_does_not_replay_stale_audio() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        let mut ir = vec![0.0f32; 256];
        ir[200] = 1.0;
        assert!(tx.push(CabCommand::Set(ir_adapter(&ir), ir.len())).is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![0.0f32; 64];
        for _ in 0..12 {
            buffer.fill(1.0);
            slot.process(&mut buffer, true, None);
        }
        for _ in 0..12 {
            buffer.fill(1.0);
            slot.process(&mut buffer, false, None);
        }
        for _ in 0..10 {
            buffer.fill(0.0);
            slot.process(&mut buffer, false, None);
        }
        let mut peak = 0.0f32;
        for _ in 0..20 {
            buffer.fill(0.0);
            slot.process(&mut buffer, true, None);
            for sample in &buffer {
                peak = peak.max(sample.abs());
            }
        }
        assert!(peak <= 1.0e-7, "stale audio peak {peak}");
    }

    /// A Set issued during the activation ramp waits for the ramp to end.
    #[test]
    fn s2_set_during_activation_waits_for_the_ramp() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![1.0f32; 64];
        let mut out = Vec::new();
        for index in 0..(1301 / 64 + 1) {
            if index == 3 {
                assert!(tx.push(CabCommand::Set(delta(0.25), 64)).is_ok());
            }
            slot.poll(&mut rx);
            buffer.fill(1.0);
            slot.process(&mut buffer, true, None);
            out.extend_from_slice(&buffer);
        }

        assert!(close(out[543], 481.0 / 960.0), "out[543]={}", out[543]);
        assert!(close(out[575], 0.5), "out[575]={}", out[575]);
        assert!(close(out[640], 0.5), "out[640]={}", out[640]);
        assert!(close(out[1120], 0.25), "out[1120]={}", out[1120]);
        let step = max_step(&out[1..=1300]);
        assert!(step <= 1.0 / 960.0 + 1.0e-6, "max step {step}");
    }
    /// T4': the final deactivation snap is not part of an activation.
    #[test]
    fn activation_residual_is_not_reset() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        slot.process(&mut block, true, None); // warm-up only: level stays 0
        assert_eq!(slot.level, 0.0);
        let mut one = [1.0f32; 1];
        slot.process(&mut one, true, None);
        assert!(close(slot.level, 1.0 / 480.0), "level={}", slot.level);
        slot.process(&mut one, true, None);
        assert!(close(slot.level, 2.0 / 480.0), "level={}", slot.level);
    }

    /// T5: the end of a deactivation snaps the residual level to zero.
    #[test]
    fn deactivation_snaps_residual_to_zero() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true, None);
        }
        let mut long = vec![1.0f32; 479];
        slot.process(&mut long, false, None);
        assert_eq!(slot.level, 0.0);
        block.fill(1.0);
        slot.process(&mut block, false, None);
        assert!(block.iter().all(|sample| close(*sample, 1.0)));
    }

    /// T6: Clear on an active cabinet starts a crossfade to the dry signal.
    #[test]
    fn clear_while_active_crossfades() {
        let (mut retired_tx, retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(1.0), 64)).is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true, None);
        }
        assert!(tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut rx);
        assert!(slot.fading.is_some());
        assert!(slot.current.is_none());
        assert!(retired_rx.is_empty());
    }

    /// T7: Clear at level 0 retires the IR immediately, without a fade.
    #[test]
    fn clear_while_idle_retires_immediately() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(1.0), 64)).is_ok());
        slot.poll(&mut rx);
        assert!(tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut rx);
        assert!(slot.current.is_none());
        assert!(retired_rx.pop().is_some());
    }

    /// T8': a Set issued during a Clear fade waits, then is applied at level 0.
    #[test]
    fn set_after_clear_waits_then_restarts_level() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(1.0), 64)).is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true, None);
        }
        assert!(tx.push(CabCommand::Clear).is_ok());
        slot.poll(&mut rx);
        assert!(slot.fading.is_some());
        block.fill(1.0);
        slot.process(&mut block, true, None);
        assert!(slot.fading.is_some());
        assert!(tx.push(CabCommand::Set(delta(0.25), 64)).is_ok());
        slot.poll(&mut rx);
        assert!(slot.fading.is_some(), "the Set must wait");
        assert!(slot.current.is_none());
        for _ in 0..100 {
            slot.poll(&mut rx);
            if slot.fading.is_none() {
                break;
            }
            block.fill(1.0);
            slot.process(&mut block, true, None);
        }
        assert!(slot.fading.is_none(), "the Clear fade did not finish");
        slot.poll(&mut rx);
        assert_eq!(slot.level, 0.0);
        assert!(slot.fading.is_none());
        assert!(slot.current.is_some());
    }

    /// T9: a full retire queue parks two IRs and then counts a leak per extra IR.
    #[test]
    fn full_retire_queue_parks_and_counts_leaks() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        for _ in 0..8 {
            assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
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

    /// T10: drain_parking moves the parked IRs once the retire queue has room.
    #[test]
    fn parking_drains_when_room_returns() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        for _ in 0..8 {
            assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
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

    /// T11: Drop hands the current and fading IRs to the retire queue.
    #[test]
    fn drop_retires_current_and_fading() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        {
            let mut slot = CabSlot::new(&mut retired_tx);
            assert!(tx.push(CabCommand::Set(delta(1.0), 64)).is_ok());
            slot.poll(&mut rx);
            let mut block = vec![1.0f32; 64];
            for _ in 0..10 {
                block.fill(1.0);
                slot.process(&mut block, true, None);
            }
            assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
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

    /// T12: an oversize block without a fade is admitted without a panic and
    /// without moving the level (contract guard).
    #[test]
    fn oversize_block_without_fade_is_admitted() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut big = vec![1.0f32; 1025];
        slot.process(&mut big, true, None);
        assert_eq!(slot.level, 0.0);
        assert!(big.iter().all(|sample| sample.is_finite()));
    }

    /// T13: exactly MAX_BLOCK is not an oversize block; an idle cabinet stays dry.
    #[test]
    fn scratch_sized_block_stays_dry_when_idle() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 1024];
        slot.process(&mut block, false, None);
        assert!(block.iter().all(|sample| close(*sample, 1.0)));
    }

    /// T14: an oversize block during a fade retires the old IR and returns.
    #[test]
    fn oversize_block_during_fade_retires_the_old_ir() {
        let (mut retired_tx, mut retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(1.0), 64)).is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true, None);
        }
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        assert!(slot.fading.is_some());
        let mut big = vec![1.0f32; 1025];
        slot.process(&mut big, true, None);
        assert!(slot.fading.is_none());
        assert!(slot.current.is_some());
        assert!(retired_rx.pop().is_some());
    }

    /// T15: exactly MAX_BLOCK during a fade keeps the crossfade path.
    #[test]
    fn scratch_sized_block_during_fade_still_crossfades() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(1.0), 64)).is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            slot.process(&mut block, true, None);
        }
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut big = vec![1.0f32; 1024];
        slot.process(&mut big, true, None);
        assert!(close(big[0], 1.0), "out[0]={}", big[0]);
        assert!(slot.fading.is_none());
    }

    /// T16: is_active and latency truth table (s1 to s5 of the study).
    #[test]
    fn is_active_truth_table() {
        // s1: enabled, level 0, current present.
        let (mut r1, _rr1) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut t1, mut q1) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s1 = CabSlot::new(&mut r1);
        assert!(t1.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        s1.poll(&mut q1);
        assert!(s1.is_active(true));
        assert!(!s1.is_active(false));
        assert_eq!(s1.latency(true), 64);
        assert_eq!(s1.latency(false), 0);

        // s2: disabled, level > 0, current present.
        let (mut r2, _rr2) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut t2, mut q2) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s2 = CabSlot::new(&mut r2);
        assert!(t2.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        s2.poll(&mut q2);
        let mut block = vec![1.0f32; 64];
        for _ in 0..10 {
            block.fill(1.0);
            s2.process(&mut block, true, None);
        }
        block.fill(1.0);
        s2.process(&mut block, false, None);
        assert!(s2.is_active(false));
        assert!(s2.is_active(true));
        assert_eq!(s2.latency(false), 0);
        assert_eq!(s2.latency(true), 64);

        // s3: disabled, level 0, current present.
        let (mut r3, _rr3) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut t3, mut q3) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s3 = CabSlot::new(&mut r3);
        assert!(t3.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        s3.poll(&mut q3);
        assert!(!s3.is_active(false));
        assert_eq!(s3.latency(false), 0);

        // s4: enabled, no current and no fading (the Clear fade finished).
        let (mut r4, _rr4) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut t4, mut q4) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s4 = CabSlot::new(&mut r4);
        assert!(t4.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        s4.poll(&mut q4);
        for _ in 0..10 {
            block.fill(1.0);
            s4.process(&mut block, true, None);
        }
        assert!(t4.push(CabCommand::Clear).is_ok());
        s4.poll(&mut q4);
        for _ in 0..8 {
            block.fill(1.0);
            s4.process(&mut block, true, None);
        }
        assert!(s4.fading.is_none());
        assert!(s4.current.is_none());
        assert!(!s4.is_active(true));
        assert!(!s4.is_active(false));
        assert_eq!(s4.latency(true), 0);

        // s5: enabled, level 1, current and fading present.
        let (mut r5, _rr5) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut t5, mut q5) = SpscQueue::<CabCommand, 2>::new().split();
        let mut s5 = CabSlot::new(&mut r5);
        assert!(t5.push(CabCommand::Set(delta(1.0), 64)).is_ok());
        s5.poll(&mut q5);
        for _ in 0..10 {
            block.fill(1.0);
            s5.process(&mut block, true, None);
        }
        assert!(t5.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        s5.poll(&mut q5);
        assert!(s5.is_active(true));
        assert!(s5.is_active(false));
        assert_eq!(s5.latency(true), 64);
    }

    /// A Set during the warm-up of an activation is a direct swap and
    /// restarts the warm-up for the new IR.  A = 0.5@0, B = 0.25@0, 32-sample
    /// blocks, B pushed at n = 32.
    #[test]
    fn x1_set_during_activation_warmup_restarts_it() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![1.0f32; 32];
        let mut out = Vec::new();
        for index in 0..20 {
            if index == 1 {
                assert!(tx.push(CabCommand::Set(delta(0.25), 64)).is_ok());
            }
            slot.poll(&mut rx);
            buffer.fill(1.0);
            slot.process(&mut buffer, true, None);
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
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut block = vec![1.0f32; 32];
        for block_index in 0..4 {
            block.fill(1.0);
            slot.process(&mut block, false, None);
            assert_eq!(slot.warmup_remaining, 0, "block {block_index}");
            assert!(!slot.warmed, "block {block_index}");
            assert!(
                block.iter().all(|sample| close(*sample, 1.0)),
                "block {block_index}: the disabled IR altered the signal"
            );
        }
    }
}

#[cfg(test)]
mod warmup_tests {
    use super::*;
    use crate::ipc::SpscQueue;
    use neural_amp_modeler_rs::dsp::cabsim::conv::ConvEngine;

    fn ir_adapter(ir: &[f32]) -> Box<CabSimAdapter> {
        let conv = ConvEngine::new(ir, 64).expect("conv");
        Box::new(CabSimAdapter::new(Box::new(conv)).expect("adapter"))
    }

    fn delta(gain: f32) -> Box<CabSimAdapter> {
        let mut ir = vec![0.0f32; 64];
        ir[0] = gain;
        ir_adapter(&ir)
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

    /// A new IR is processed at zero weight for its own length (at least its
    /// partition latency), then its weight ramps over 480 samples.  A = 1.0@0,
    /// B = 0.5@0, constant 1.0; both IRs are 64 taps, so the warm-up is the
    /// partition latency, 64 samples.
    #[test]
    fn w1_new_ir_warms_up_before_the_crossfade() {
        for block in [64usize, 128] {
            let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
            let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
            let mut slot = CabSlot::new(&mut retired_tx);
            assert!(tx.push(CabCommand::Set(delta(1.0), 64)).is_ok());
            slot.poll(&mut rx);
            let mut buffer = vec![1.0f32; block];
            for _ in 0..10 {
                buffer.fill(1.0);
                slot.process(&mut buffer, true, None);
            }
            assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
            slot.poll(&mut rx);
            let mut out = Vec::new();
            for _ in 0..(640 / block + 1) {
                buffer.fill(1.0);
                slot.process(&mut buffer, true, None);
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
    /// 64 taps, so the warm-up is the 64-sample partition latency.
    #[test]
    fn w2_activation_warms_up_before_the_ramp() {
        let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
        let (mut tx, mut rx) = SpscQueue::<CabCommand, 2>::new().split();
        let mut slot = CabSlot::new(&mut retired_tx);
        assert!(tx.push(CabCommand::Set(delta(0.5), 64)).is_ok());
        slot.poll(&mut rx);
        let mut buffer = vec![1.0f32; 64];
        let mut out = Vec::new();
        for _ in 0..11 {
            buffer.fill(1.0);
            slot.process(&mut buffer, true, None);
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
    /// c3: the warm-up lasts max(partition latency, min(IR length, 8192))
    /// samples.  The length is the number of samples of the IR array, not the
    /// partition-rounded tail of the convolution engine.
    #[test]
    fn c3_warmup_duration_follows_the_ir_length() {
        for &(ir_len, partition, expected) in &[
            (100usize, 64usize, 100usize),
            (8192, 64, 8192),
            (20000, 64, 8192),
            (100, 2048, 2048),
            (40, 64, 64),
        ] {
            let (mut retired_tx, _retired_rx) = SpscQueue::<Box<CabSimAdapter>, 4>::new().split();
            let (mut requests_tx, mut requests_rx) = SpscQueue::<CabCommand, 2>::new().split();
            let mut slot = CabSlot::new(&mut retired_tx);
            let mut ir = vec![0.0f32; ir_len];
            ir[0] = 1.0;
            let conv = ConvEngine::new(&ir, partition).expect("conv");
            let adapter = Box::new(CabSimAdapter::new(Box::new(conv)).expect("adapter"));
            assert!(requests_tx.push(CabCommand::Set(adapter, ir_len)).is_ok());
            slot.poll(&mut requests_rx);
            // The activation warm-up starts on the first processed sample and
            // is consumed one sample at a time.
            let mut one = [0.0f32; 1];
            slot.process(&mut one, true, None);
            assert_eq!(
                slot.warmup_remaining,
                expected - 1,
                "ir_len {ir_len}, partition {partition}"
            );
        }
    }
}
