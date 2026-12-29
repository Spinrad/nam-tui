//! The two optional steps of the output: a filter against DC behind the
//! cabinet, and a limiter in front of the interface.  Both come from the
//! engine; this module turns them on and off without a click.

use neural_amp_modeler_rs::dsp::dc_blocker::DcBlocker;
use neural_amp_modeler_rs::dsp::limiter::{OutputLimitPolicy, OutputLimiter};

use crate::audio::buffers::MonoBuffer;
use crate::audio::dsp::BypassCrossfade;
use crate::cli::DEFAULT_RATE;

const FADE_FRAMES: usize = DEFAULT_RATE as usize / 100;

/// What happens to a sound louder than the interface can play.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum LimiterKind {
    /// Cut flat at 0 dBFS, by the conversion to the format of the interface.
    #[default]
    Off,
    /// The same distortion with less aliasing, and no latency.
    Soft,
    /// The level goes down before the peak comes: 1.5 ms of latency.
    TruePeak,
}

impl LimiterKind {
    pub const ALL: [Self; 3] = [Self::Off, Self::Soft, Self::TruePeak];

    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Soft,
            2 => Self::TruePeak,
            _ => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Soft => "SOFT",
            Self::TruePeak => "TRUE PEAK",
        }
    }

    fn policy(self) -> OutputLimitPolicy {
        match self {
            Self::Off => OutputLimitPolicy::Off,
            Self::Soft => OutputLimitPolicy::SoftClip,
            Self::TruePeak => OutputLimitPolicy::TruePeak,
        }
    }
}

/// The 5 Hz high-pass of the engine, faded in and out.
pub struct DcFilter {
    filter: DcBlocker,
    /// `None` until the first block, which takes the setting at once.
    mix: Option<BypassCrossfade>,
    before: MonoBuffer,
}

impl DcFilter {
    pub fn new() -> Self {
        Self {
            filter: DcBlocker::new(),
            mix: None,
            before: MonoBuffer::new(),
        }
    }

    pub fn process(&mut self, enabled: bool, signal: &mut [f32]) {
        let mix = self
            .mix
            .get_or_insert_with(|| BypassCrossfade::new(!enabled, DEFAULT_RATE, 0.010));
        if !enabled && mix.processed_weight_is_zero() {
            // What it heard before it was turned off is not to be heard later.
            self.filter.reset();
            return;
        }
        let before = &mut self.before[..signal.len()];
        before.copy_from_slice(signal);
        self.filter.process_mono(signal);
        mix.mix(!enabled, before, signal, signal.len() as u32);
    }
}

/// The limiter of the engine.  A change fades from the limiter in use to
/// another one, which first runs unheard for the time of its latency.
pub struct Limiter {
    limiters: [OutputLimiter; 2],
    active: usize,
    kind: LimiterKind,
    started: bool,
    change: Option<Change>,
    incoming: MonoBuffer,
}

struct Change {
    to: LimiterKind,
    frames: usize,
}

impl Limiter {
    pub fn new() -> Self {
        Self {
            limiters: [
                OutputLimiter::new(DEFAULT_RATE),
                OutputLimiter::new(DEFAULT_RATE),
            ],
            active: 0,
            kind: LimiterKind::Off,
            started: false,
            change: None,
            incoming: MonoBuffer::new(),
        }
    }

    /// Of the limiter in use; the next one counts once its fade is over.
    pub fn latency_frames(&self) -> u32 {
        self.limiters[self.active].latency_samples()
    }

    pub fn process(&mut self, wanted: LimiterKind, signal: &mut [f32]) {
        if !self.started {
            self.started = true;
            self.kind = wanted;
            self.limiters[self.active].set_policy(wanted.policy());
        }
        if self.change.is_none() && wanted != self.kind {
            let next = &mut self.limiters[1 - self.active];
            next.set_policy(wanted.policy());
            next.reset();
            self.change = Some(Change {
                to: wanted,
                frames: 0,
            });
        }
        let Some(change) = self.change.as_mut() else {
            self.limiters[self.active].process_block_mono(signal);
            return;
        };
        let incoming = &mut self.incoming[..signal.len()];
        incoming.copy_from_slice(signal);
        self.limiters[self.active].process_block_mono(signal);
        let next = &mut self.limiters[1 - self.active];
        next.process_block_mono(incoming);
        let unheard = next.latency_samples() as usize;
        for (index, (sample, new)) in signal.iter_mut().zip(incoming).enumerate() {
            let faded = (change.frames + index).saturating_sub(unheard);
            let mix = (faded as f32 / FADE_FRAMES as f32).min(1.0);
            *sample = *sample * (1.0 - mix) + *new * mix;
        }
        change.frames += signal.len();
        if change.frames >= unheard + FADE_FRAMES {
            self.kind = change.to;
            self.active = 1 - self.active;
            self.change = None;
        }
    }
}

#[cfg(test)]
#[allow(clippy::disallowed_methods, clippy::disallowed_macros)]
mod tests {
    use super::*;

    fn sine(frequency: f32, level: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|n| level * (n as f32 * frequency * std::f32::consts::TAU / 48_000.0).sin())
            .collect()
    }

    fn limit(kind_at: impl Fn(usize) -> LimiterKind, signal: &[f32], block: usize) -> Vec<f32> {
        let mut limiter = Limiter::new();
        let mut out = signal.to_vec();
        for (index, chunk) in out.chunks_mut(block).enumerate() {
            limiter.process(kind_at(index * block), chunk);
        }
        out
    }

    fn largest_step(signal: &[f32]) -> f32 {
        signal
            .windows(2)
            .map(|pair| (pair[1] - pair[0]).abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn off_changes_nothing() {
        let signal: Vec<f32> = sine(440.0, 1.7, 4_800).iter().map(|x| x + 0.2).collect();
        assert_eq!(limit(|_| LimiterKind::Off, &signal, 128), signal);
        let mut filtered = signal.clone();
        let mut filter = DcFilter::new();
        for chunk in filtered.chunks_mut(128) {
            filter.process(false, chunk);
        }
        assert_eq!(filtered, signal);
    }

    #[test]
    fn both_limiters_hold_the_peaks_and_leave_a_quiet_sound_alone() {
        // `SOFT` delays the sound by half a sample, too little to be published.
        for (kind, latency, delay) in [
            (LimiterKind::Soft, 0, 0.5),
            (LimiterKind::TruePeak, 72, 72.0),
        ] {
            let loud = limit(|_| kind, &sine(440.0, 4.0, 48_000), 64);
            let peak = loud.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
            assert!((0.9..1.0).contains(&peak), "{kind:?}: {peak}");

            let out = limit(|_| kind, &sine(440.0, 0.5, 4_800), 64);
            let error = out
                .iter()
                .enumerate()
                .skip(1_000)
                .map(|(n, x)| {
                    let turns = (n as f64 - delay) * 440.0 / 48_000.0;
                    (f64::from(*x) - 0.5 * (turns * std::f64::consts::TAU).sin()).abs()
                })
                .fold(0.0, f64::max);
            assert!(error < 1.0e-4, "{kind:?}: {error}");

            let mut limiter = Limiter::new();
            limiter.process(kind, &mut [0.0; 64]);
            assert_eq!(limiter.latency_frames(), latency, "{kind:?}");
        }
    }

    /// `TRUE PEAK` turns the level down; `SOFT` bends the wave.
    #[test]
    fn true_peak_keeps_a_loud_sine_clean() {
        let harmonics = |kind| {
            let out = limit(|_| kind, &sine(480.0, 2.0, 48_000), 64);
            let tail = &out[24_000..];
            let bin = |frequency: f32| {
                let (mut re, mut im) = (0.0f64, 0.0f64);
                for (n, x) in tail.iter().enumerate() {
                    let phase = f64::from(frequency) * n as f64 / 48_000.0 * std::f64::consts::TAU;
                    re += f64::from(*x) * phase.cos();
                    im += f64::from(*x) * phase.sin();
                }
                re.hypot(im)
            };
            20.0 * (bin(1_440.0) / bin(480.0)).log10()
        };
        assert!(harmonics(LimiterKind::Soft) > -20.0);
        assert!(harmonics(LimiterKind::TruePeak) < -60.0);
    }

    #[test]
    fn changing_the_limiter_makes_no_click_and_no_hole() {
        let signal = sine(100.0, 0.6, 9_600);
        let usual = largest_step(&signal);
        for from in LimiterKind::ALL {
            for to in LimiterKind::ALL {
                for block in [32, 128, 1_024] {
                    let kind = |at: usize| if at < 4_096 { from } else { to };
                    let out = limit(kind, &signal, block);
                    let label = format!("{from:?} to {to:?}, {block}");
                    let settled = &out[600..];
                    assert!(largest_step(settled) < 1.3 * usual, "{label}: a click");
                    // Every wave still reaches its height.  The two sounds of
                    // a fade are at most 72 frames apart: little at 100 Hz.
                    for wave in settled.as_chunks::<480>().0 {
                        let peak = wave.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
                        assert!(peak > 0.57, "{label}: a hole, {peak}");
                    }
                }
            }
        }
    }

    /// Going back and forth uses the same two limiters again: what one of them
    /// did to a loud sound must not come back with the next, quiet one.
    #[test]
    fn a_limiter_used_again_starts_afresh() {
        let mut limiter = Limiter::new();
        let mut play = |kind, level: f32| {
            let mut out = sine(1_000.0, level, 1_024);
            limiter.process(kind, &mut out);
            out
        };
        play(LimiterKind::Off, 0.5);
        play(LimiterKind::TruePeak, 8.0);
        play(LimiterKind::TruePeak, 8.0);
        play(LimiterKind::Off, 0.0);
        let quiet = play(LimiterKind::TruePeak, 0.5);
        let peak = quiet[600..]
            .iter()
            .fold(0.0f32, |peak, x| peak.max(x.abs()));
        assert!((peak - 0.5).abs() < 0.001, "{peak}");
    }

    /// The setting moves on during a change: the last one wins.
    #[test]
    fn a_change_during_a_change_waits_for_its_turn() {
        let mut limiter = Limiter::new();
        limiter.process(LimiterKind::Off, &mut [0.0; 128]);
        limiter.process(LimiterKind::Soft, &mut [0.0; 128]);
        for _ in 0..10 {
            limiter.process(LimiterKind::TruePeak, &mut [0.0; 128]);
        }
        assert_eq!(limiter.kind, LimiterKind::TruePeak);
        assert_eq!(limiter.latency_frames(), 72);
    }

    #[test]
    fn the_filter_removes_dc_and_keeps_the_low_e() {
        let note = sine(82.4, 0.5, 96_000);
        let mut out: Vec<f32> = note.iter().map(|x| x + 0.1).collect();
        let mut filter = DcFilter::new();
        for chunk in out.chunks_mut(128) {
            filter.process(true, chunk);
        }
        // 0.75 s: 61.8 waves are close enough to a whole number.
        let tail = &out[60_000..];
        let mean = tail.iter().sum::<f32>() / tail.len() as f32;
        assert!(mean.abs() < 2.0e-3, "{mean}");
        let peak = tail.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
        assert!((peak - 0.5).abs() < 0.005, "{peak}");
    }

    #[test]
    fn the_filter_forgets_what_it_heard_before_it_was_off() {
        let mut filter = DcFilter::new();
        let mut play = |enabled, level: f32| {
            let mut out = vec![level; 1_024];
            filter.process(enabled, &mut out);
            out
        };
        play(true, 0.3);
        play(false, 0.3);
        play(false, 0.0);
        assert!(play(true, 0.0).iter().all(|x| x.abs() < 1.0e-6));
    }

    #[test]
    fn switching_the_filter_makes_no_click() {
        let mut out = vec![0.3f32; 48_000];
        let mut filter = DcFilter::new();
        for (index, chunk) in out.chunks_mut(128).enumerate() {
            // On from 0.27 s to 0.53 s, then on again.
            filter.process(matches!(index, 100..200 | 300..), chunk);
        }
        assert_eq!(out[100 * 128 - 1], 0.3);
        assert!(out[200 * 128 - 1].abs() < 0.001, "the DC is gone");
        assert_eq!(out[300 * 128 - 1], 0.3);
        assert!(largest_step(&out) < 0.001, "{}", largest_step(&out));
    }
}
