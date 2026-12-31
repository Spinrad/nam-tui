//! How loud a model is, measured instead of read in its file.
//!
//! The figure of the file comes from whoever trained the model, and the way it
//! is computed changed in October 2026.  This is the current calculation of the
//! NAM trainer (`nam/models/base.py`, MIT), done here on every model: seven
//! bursts of noise shaped like a guitar, from soft to hard playing, and the
//! mean, in dB, of the K-weighted level of each.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use neural_amp_modeler_rs::dsp::calibration::TARGET_LOUDNESS_DB;
use neural_amp_modeler_rs::dsp::resampler::NamResampler;
use neural_amp_modeler_rs::models::{NamModel, StaticModel};

use crate::audio::align::{through_resampler, BandLagError};
use crate::shared::lock;
use crate::wav;

/// The noise of the trainer, as it ships it: 48 kHz, 24-bit, mono.
const STIMULUS: &[u8] = include_bytes!("loudness_input.wav");
const BURSTS: usize = 7;
/// Left out at both ends of a burst: 30 ms.
const EDGE: usize = 1_440;
/// Keeps the median of a large catalog where the former calculation had it.
const OFFSET_DB: f64 = 3.0;
/// A burst that a gate in the capture silences counts as this, not as −∞.
const FLOOR_DB: f64 = -120.0;
/// A model that never goes higher, −60 dBFS, has nothing to turn up.
const SILENT_PEAK: f32 = 1.0e-3;
/// How high the gain may take the peak of the noise: +3 dBFS, just above where
/// it goes through a model that leaves the sound as it is.  An amp stays below.
/// A capture with a gate, very quiet on soft notes, would get far too loud.
const MAX_PEAK: f32 = 1.413;
const BLOCK: usize = 128;

/// ITU-R BS.1770-4 at 48 kHz: high shelf, then high-pass.  `b0 b1 b2 a1 a2`.
const K_WEIGHTING: [[f64; 5]; 2] = [
    [
        1.535_124_859_586_97,
        -2.691_696_189_406_38,
        1.198_392_810_852_85,
        -1.690_659_293_182_41,
        0.732_480_774_215_85,
    ],
    [1.0, -2.0, 1.0, -1.990_047_454_833_98, 0.990_072_250_366_21],
];

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Loudness {
    /// In dB, on the scale of `metadata.loudness`.
    pub db: f32,
    /// What brings the model to the loudness of `NORMALIZED`.
    pub gain: f32,
}

/// What was measured since the program started.  A file written again since is
/// another file, and so is a model played with another input gain or with fewer
/// layers.
#[derive(Default)]
pub struct Measured(Mutex<HashMap<Key, Option<Loudness>>>);

type Key = (PathBuf, u64, Option<SystemTime>, u32, u8);

impl Measured {
    /// The loudness of the model in `path`, measured by `measure` the first
    /// time.
    pub(super) fn get_or(
        &self,
        path: &Path,
        input_gain: f32,
        layers: u8,
        measure: impl FnOnce() -> Option<Loudness>,
    ) -> Option<Loudness> {
        let Ok(file) = std::fs::metadata(path) else {
            return measure();
        };
        let modified = file.modified().ok();
        let input_gain = input_gain.to_bits();
        let key = (path.into(), file.len(), modified, input_gain, layers);
        if let Some(known) = lock(&self.0).get(&key) {
            return *known;
        }
        let loudness = measure();
        lock(&self.0).insert(key, loudness);
        loudness
    }
}

/// How loud a model is at its full quality, behind the gain that the guitar
/// gets too; `None` when there is nothing to hear.  Runs on the loader thread
/// and allocates.  Leaves its noise in the model and the resampler: reset them
/// afterwards.
pub(super) fn measure(
    model: &mut StaticModel,
    resampler: Option<&mut NamResampler>,
    input_gain: f32,
) -> Option<Loudness> {
    let mut noise = wav::parse_wav(Path::new("loudness_input.wav"), STIMULUS, 0)
        .expect("the noise in the program is a WAV file")
        .samples;
    noise.iter_mut().for_each(|sample| *sample *= input_gain);
    loudness_of(&play(model, resampler, &noise).ok()?)
}

fn loudness_of(response: &[f32]) -> Option<Loudness> {
    let db = burst_level_db(response) as f32;
    let peak = response.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
    if !db.is_finite() || !peak.is_finite() || peak < SILENT_PEAK {
        return None;
    }
    let gain = 10.0f32.powf((TARGET_LOUDNESS_DB - db) / 20.0);
    Some(Loudness {
        db,
        gain: gain.min(MAX_PEAK / peak),
    })
}

fn play(
    model: &mut StaticModel,
    resampler: Option<&mut NamResampler>,
    input: &[f32],
) -> Result<Vec<f32>, BandLagError> {
    if let Some(resampler) = resampler {
        return through_resampler(resampler, input, |input, output| {
            model.process(input, output);
        });
    }
    let mut output = vec![0.0; input.len()];
    for (input, output) in input.chunks(BLOCK).zip(output.chunks_mut(BLOCK)) {
        model.process(input, output);
    }
    Ok(output)
}

/// The mean, in dB, of the K-weighted level of each burst.
fn burst_level_db(response: &[f32]) -> f64 {
    let mut weighted: Vec<f64> = response.iter().map(|s| f64::from(*s)).collect();
    for [b0, b1, b2, a1, a2] in K_WEIGHTING {
        let (mut s1, mut s2) = (0.0, 0.0);
        for sample in &mut weighted {
            let input = *sample;
            *sample = b0 * input + s1;
            s1 = b1 * input - a1 * *sample + s2;
            s2 = b2 * input - a2 * *sample;
        }
    }
    let levels = weighted.chunks_exact(response.len() / BURSTS).map(|burst| {
        let burst = &burst[EDGE..burst.len() - EDGE];
        let power = burst.iter().map(|s| s * s).sum::<f64>() / burst.len() as f64;
        let level = -0.691 + 10.0 * power.log10();
        // Not `max`, which would hide a response that is not a number.
        if level < FLOOR_DB {
            FLOOR_DB
        } else {
            level
        }
    });
    levels.sum::<f64>() / BURSTS as f64 + OFFSET_DB
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use neural_amp_modeler_rs::prelude::SystemSnapshot;

    use super::*;
    use crate::ipc::ModelPath;
    use crate::nam::loader::load_model_blocking;
    use crate::nam::{LoadKind, LoadOutcome, LoadRequest, LoadedNam, OutputMode};
    use crate::shared::EngineShared;

    fn fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name)
    }

    /// What the loader delivers, with the input calibrated for an interface at
    /// `interface_dbu`, or not calibrated.
    fn load_with(
        engine: &EngineShared,
        name: &str,
        quality: f32,
        output_mode: OutputMode,
        interface_dbu: Option<f32>,
    ) -> LoadedNam {
        engine.loader_running.store(true, Ordering::Release);
        let request = LoadRequest {
            choices: Default::default(),
            path: ModelPath::from_path(&fixture(name)).expect("path"),
            quality,
            kind: LoadKind::User,
            calibrate_input: interface_dbu.is_some(),
            oversample: 0,
            layers: 0,
            output_mode,
            interface_dbu: interface_dbu.unwrap_or(12.0),
        };
        let block = crate::audio::MAX_MODEL_BLOCK;
        match load_model_blocking(&SystemSnapshot::capture(), engine, request, 48_000, block) {
            LoadOutcome::Loaded(loaded) => *loaded,
            LoadOutcome::Failed { message, .. } => panic!("{name}: {}", message.display()),
        }
    }

    fn load(name: &str, quality: f32, output_mode: OutputMode) -> LoadedNam {
        load_with(&EngineShared::new(), name, quality, output_mode, None)
    }

    /// The figures come from the trainer's own Python function, given the
    /// response of each model to the same noise.  `linear_delay_0_pos` leaves
    /// the sound as it is; the 44.1 kHz one goes through the resampler.
    /// `wavenet_small` declares 18.3 dBu: with an interface at 12 dBu, the
    /// guitar gets 6.3 dB less, and so does the noise.
    #[test]
    fn the_loudness_is_the_one_of_the_trainer() {
        let engine = EngineShared::new();
        for (name, interface_dbu, expected) in [
            ("linear_delay_0_pos.nam", None, -24.669),
            ("linear_delay_0_pos_44100.nam", None, -24.668),
            ("lstm_small.nam", None, -47.263),
            ("slimmable_container.nam", None, -21.976),
            ("wavenet_small.nam", None, -32.191),
            ("wavenet_small.nam", Some(12.0), -38.083),
            ("wavenet_small.nam", Some(-3.0), -52.927),
        ] {
            let model = load_with(&engine, name, 1.0, OutputMode::Measured, interface_dbu);
            let loudness = model.facts.measured_loudness.expect("a loudness");
            assert!((loudness - expected).abs() < 0.005, "{name}: {loudness} dB");
            let gain = 20.0 * model.output_mult_adj.log10();
            assert!((gain - (-18.0 - loudness)).abs() < 1.0e-3, "{name}: {gain}");
            assert_eq!(model.facts.output_mult_adj, model.output_mult_adj);
        }
    }

    /// Bursts of a 1 kHz tone, each at its own peak.
    fn bursts(peaks: [f32; BURSTS]) -> Vec<f32> {
        let tone = |n: usize| (n as f32 * std::f32::consts::TAU / 48.0).sin();
        (0..BURSTS * 12_000)
            .map(|n| peaks[n / 12_000] * tone(n))
            .collect()
    }

    #[test]
    fn a_model_that_a_gate_silences_does_not_get_too_loud() {
        // As loud as a tone at half of full scale can be: no limit in sight.
        let steady = loudness_of(&bursts([0.5; BURSTS])).expect("a loudness");
        let expected = 10.0f32.powf((-18.0 - steady.db) / 20.0);
        assert_eq!(steady.gain, expected);
        assert!((-8.0..-4.0).contains(&steady.db), "{steady:?}");
        // The soft notes are lost: the mean is very low, not the peak.
        let gated = loudness_of(&bursts([0.0, 0.0, 0.0, 0.0, 0.3, 0.5, 0.5])).expect("a loudness");
        assert!((-80.0..-60.0).contains(&gated.db), "{gated:?}");
        assert!((gated.gain - MAX_PEAK / 0.5).abs() < 1.0e-3, "{gated:?}");
    }

    #[test]
    fn a_response_with_nothing_to_hear_is_not_measured() {
        assert_eq!(loudness_of(&bursts([0.0; BURSTS])), None);
        assert_eq!(loudness_of(&bursts([0.9e-3; BURSTS])), None);
        assert!(loudness_of(&bursts([1.1e-3; BURSTS])).is_some());
        for broken in [f32::NAN, f32::INFINITY] {
            let mut response = bursts([0.5; BURSTS]);
            response[6_000] = broken;
            assert_eq!(loudness_of(&response), None, "{broken}");
        }
    }

    #[test]
    fn the_gain_is_the_same_at_every_quality() {
        for name in ["slimmable_container.nam", "slimmable_wavenet.nam"] {
            let [low, high] =
                [0.0, 1.0].map(|quality| load(name, quality, OutputMode::Measured).output_mult_adj);
            assert_eq!(low, high, "{name}");
        }
    }

    #[test]
    fn a_silent_model_gets_no_gain() {
        let model = load("linear_silent.nam", 1.0, OutputMode::Measured);
        assert_eq!(model.facts.measured_loudness, None);
        assert_eq!(model.output_mult_adj, 1.0);
    }

    /// The noise of the measurement must not be heard when the model starts.
    #[test]
    fn a_measured_model_starts_like_any_other() {
        for name in [
            "lstm_small.nam",
            "wavenet_small.nam",
            "slimmable_container.nam",
            "linear_delay_17_pos.nam",
        ] {
            let [raw, measured] = [OutputMode::Raw, OutputMode::Measured].map(|mode| {
                let mut output = vec![0.0; BLOCK];
                let mut model = load(name, 1.0, mode).model;
                model.process(&[0.0; BLOCK], &mut output);
                output
            });
            assert_eq!(raw, measured, "{name}");
        }
        let [raw, measured] = [OutputMode::Raw, OutputMode::Measured].map(|mode| {
            let mut model = load("linear_delay_0_pos_44100.nam", 1.0, mode);
            let resampler = model.resampler.as_mut().expect("a resampler");
            through_resampler(resampler, &[0.0; BLOCK], |input, output| {
                output.copy_from_slice(input);
            })
            .expect("a response")
        });
        assert_eq!(raw, measured);
    }

    #[test]
    fn a_model_is_measured_once_until_its_file_changes() {
        let path =
            std::env::temp_dir().join(format!("nam-tui-loudness-{}.nam", std::process::id()));
        std::fs::write(&path, "one").expect("write");
        let some = |db: f32| Some(Loudness { db, gain: 1.0 });
        let never = || panic!("measured twice");
        let measured = Measured::default();
        assert_eq!(measured.get_or(&path, 1.0, 0, || some(-20.0)), some(-20.0));
        assert_eq!(measured.get_or(&path, 1.0, 0, never), some(-20.0));
        assert_eq!(measured.get_or(&path, 0.5, 0, || some(-26.0)), some(-26.0));
        assert_eq!(measured.get_or(&path, 1.0, 5, || some(-30.0)), some(-30.0));
        std::fs::write(&path, "another").expect("write");
        assert_eq!(measured.get_or(&path, 1.0, 0, || None), None);
        assert_eq!(measured.get_or(&path, 1.0, 0, never), None);
        std::fs::remove_file(&path).expect("clean up");
        assert_eq!(measured.get_or(&path, 1.0, 0, || some(-3.0)), some(-3.0));
    }

    #[test]
    fn the_loader_remembers_what_it_measured() {
        let engine = EngineShared::new();
        let known = Loudness {
            db: -6.0,
            gain: 0.25,
        };
        let path = fixture("linear.nam");
        engine
            .measured_loudness
            .get_or(&path, 1.0, 0, || Some(known));
        let model = load_with(&engine, "linear.nam", 1.0, OutputMode::Measured, None);
        assert_eq!(model.output_mult_adj, 0.25);
        assert_eq!(model.facts.measured_loudness, Some(-6.0));
    }
}
