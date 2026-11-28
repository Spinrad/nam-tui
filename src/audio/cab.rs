//! Cabinet IR slot owned by the audio thread.

use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::dsp::cabsim::adapter::CabSimAdapter;

use crate::audio::MAX_BLOCK;
use crate::ipc::{Consumer, Producer};

/// 10 ms at 48 kHz, applied per sample.
const CAB_FADE_FRAMES: usize = 480;
/// Tail ring-out is faded in over the same duration to avoid a step when the
/// outgoing adapter stops receiving fresh input.
const CAB_TAIL_FADE_FRAMES: usize = 480;

/// Command sent from the UI to the audio thread.  `Clear` removes the active
/// IR without allocating on the audio thread.
pub enum CabCommand {
    Set(Box<CabSimAdapter>),
    Clear,
}

pub struct CabSlot<'a> {
    current: Option<Box<CabSimAdapter>>,
    fading: Option<Box<CabSimAdapter>>,
    fade_remaining: usize,
    tail: Option<Box<CabSimAdapter>>,
    tail_gain: f32,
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
            tail: None,
            tail_gain: 0.0,
            level: 0.0,
            scratch: vec![0.0; MAX_BLOCK as usize],
            parking: std::array::from_fn(|_| None),
            leaks: 0,
            retired,
        }
    }

    /// Applies pending UI commands without allocating in the audio path.
    pub fn poll(&mut self, requests: &mut Consumer<CabCommand, 2>) {
        self.drain_parking();
        while let Some(command) = requests.pop() {
            match command {
                CabCommand::Set(new) => {
                    let had_current = self.current.is_some();
                    self.start_fade();
                    self.current = Some(new);
                    if !had_current {
                        self.level = 0.0;
                    }
                }
                CabCommand::Clear => {
                    self.start_fade();
                    self.current = None;
                }
            }
        }
    }

    fn start_fade(&mut self) {
        if let Some(previous_tail) = self.tail.take() {
            self.retire(previous_tail);
        }
        if let Some(previous_fade) = self.fading.take() {
            self.retire(previous_fade);
        }
        if let Some(old) = self.current.take() {
            self.fading = Some(old);
            self.fade_remaining = CAB_FADE_FRAMES;
        }
    }

    fn drain_parking(&mut self) {
        for slot in &mut self.parking {
            let Some(cab) = slot.take() else { continue };
            if let Err(cab) = self.retired.push(cab) {
                *slot = Some(cab);
                break;
            }
        }
    }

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

    pub fn parking_leaks(&self) -> u64 {
        self.leaks
    }

    pub fn process(
        &mut self,
        samples: &mut [f32],
        enabled: bool,
        rt_status: Option<&RtStatusFlags>,
    ) {
        if self.fading.is_none() {
            if samples.len() > self.scratch.len() {
                if let Some(cab) = self.current.as_deref_mut() {
                    cab.process_block(samples, rt_status);
                }
                self.drain_tail(samples, rt_status);
                return;
            }
            let target = if enabled { 1.0 } else { 0.0 };
            if (self.level - target).abs() <= f32::EPSILON {
                if self.level >= 1.0 {
                    if let Some(cab) = self.current.as_deref_mut() {
                        cab.process_block(samples, rt_status);
                    }
                }
                self.drain_tail(samples, rt_status);
                return;
            }

            self.scratch[..samples.len()].copy_from_slice(samples);
            if let Some(cab) = self.current.as_deref_mut() {
                cab.process_block(&mut self.scratch[..samples.len()], rt_status);
            }
            let step = 1.0 / CAB_FADE_FRAMES as f32;
            let direction = if target > self.level { 1.0 } else { -1.0 };
            for (index, sample) in samples.iter_mut().enumerate() {
                let mix = (self.level + direction * step * index as f32).clamp(0.0, 1.0);
                *sample = *sample * (1.0 - mix) + self.scratch[index] * mix;
            }
            self.level = (self.level + direction * step * samples.len() as f32).clamp(0.0, 1.0);
            if target == 0.0 && self.level <= step {
                self.level = 0.0;
            }
            self.drain_tail(samples, rt_status);
            return;
        }

        if samples.len() > self.scratch.len() {
            // Contract guard: never allocate or panic on the audio thread.
            if let Some(cab) = self.current.as_deref_mut() {
                cab.process_block(samples, rt_status);
            }
            self.retire_fading();
            return;
        }

        self.scratch[..samples.len()].copy_from_slice(samples);
        let (current, fading) = (self.current.as_deref_mut(), self.fading.as_deref_mut());
        if let Some(cab) = current {
            cab.process_block(samples, rt_status);
        }
        if let Some(cab) = fading {
            cab.process_block(&mut self.scratch[..samples.len()], rt_status);
        }
        let total = CAB_FADE_FRAMES as f32;
        let start = 1.0 - self.fade_remaining as f32 / total;
        let step = 1.0 / total;
        for (index, sample) in samples.iter_mut().enumerate() {
            let mix = (start + step * index as f32).clamp(0.0, 1.0);
            let new = *sample;
            let old = self.scratch[index];
            *sample = new * mix + old * (1.0 - mix);
        }

        if samples.len() >= self.fade_remaining {
            self.fade_remaining = 0;
            self.finish_fade();
        } else {
            self.fade_remaining -= samples.len();
        }
        self.drain_tail(samples, rt_status);
    }

    fn finish_fade(&mut self) {
        if let Some(mut old) = self.fading.take() {
            old.rearm_tail();
            self.tail = Some(old);
            self.tail_gain = 0.0;
        }
    }

    fn retire_fading(&mut self) {
        if let Some(old) = self.fading.take() {
            self.retire(old);
        }
    }

    fn drain_tail(&mut self, samples: &mut [f32], rt_status: Option<&RtStatusFlags>) {
        if samples.len() > self.scratch.len() {
            if let Some(old) = self.tail.take() {
                self.retire(old);
            }
            return;
        }
        let Some(tail) = self.tail.as_mut() else {
            return;
        };
        tail.drain_tail(&mut self.scratch[..samples.len()], rt_status);
        let step = 1.0 / CAB_TAIL_FADE_FRAMES as f32;
        for (index, sample) in samples.iter_mut().enumerate() {
            let gain = (self.tail_gain + step * index as f32).min(1.0);
            *sample += self.scratch[index] * gain;
        }
        self.tail_gain = (self.tail_gain + step * samples.len() as f32).min(1.0);
        let finished = tail.remaining_tail_samples() == 0 && self.tail_gain >= 1.0;
        if finished {
            if let Some(old) = self.tail.take() {
                self.retire(old);
            }
        }
    }

    pub fn latency(&self, enabled: bool) -> u32 {
        if !enabled {
            return 0;
        }
        if !enabled && self.level <= 0.0 && self.fading.is_none() && self.tail.is_none() {
            return 0;
        }
        self.current
            .as_ref()
            .or(self.fading.as_ref())
            .or(self.tail.as_ref())
            .map_or(0, |cab| cab.latency_samples() as u32)
    }

    pub fn is_active(&self, enabled: bool) -> bool {
        (enabled || self.level > 0.0)
            && (self.current.is_some() || self.fading.is_some() || self.tail.is_some())
    }
}

impl Drop for CabSlot<'_> {
    fn drop(&mut self) {
        self.drain_parking();
        for cab in [self.current.take(), self.fading.take(), self.tail.take()]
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
        assert!(requests_tx.push(CabCommand::Set(adapter(0.5))).is_ok());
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
        assert!(requests_tx.push(CabCommand::Set(adapter(0.5))).is_ok());
        slot.poll(&mut requests_rx);
        assert!(requests_tx.push(CabCommand::Set(adapter(0.25))).is_ok());
        slot.poll(&mut requests_rx);
        assert!(slot.fading.is_some());
        let mut block = vec![0.0f32; 64];
        block[0] = 1.0;
        slot.process(&mut block, true, None);
        assert!(slot.fading.is_some());
        assert!(retired_rx.is_empty());
        for _ in 0..128 {
            slot.process(&mut block, true, None);
            if slot.fading.is_none() && slot.tail.is_none() {
                break;
            }
        }
        assert!(slot.fading.is_none());
        assert!(slot.tail.is_none());
        drop(retired_rx.pop().expect("old IR retired"));
    }
}
