//! The sound of a new installation: a guitar, a real amp, a real cabinet and no
//! saved setting, through the program itself.  The other tests compare nam-tui
//! with itself; this one says what the sound must be.

use std::f64::consts::TAU;
use std::path::{Path, PathBuf};
use std::process::Command;

use nam_tui::wav;

const RATE: u32 = 48_000;
/// The loudest two seconds of the take: chords and palm mutes.
const LOUDEST: std::ops::Range<usize> = 307_200..403_200;
/// Where a guitar cabinet has something to say, in Hz.
const TONES: [f64; 9] = [
    100.0, 200.0, 400.0, 800.0, 1200.0, 1800.0, 2500.0, 3500.0, 5000.0,
];
/// Long enough to see one frequency without its neighbors.
const WINDOW: usize = 8192;

fn fixture(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(path)
}

/// Runs a new installation on the loudest part of the take: what it plays, and
/// the summary it prints.
fn play(root: &Path, cabinet: Option<&Path>) -> (Vec<f32>, String) {
    let input = root.join("guitar.wav");
    let take = wav::read_wav(&fixture("audio/guitar_di.wav"), 0).expect("read the take");
    wav::write_float32_mono(&input, &take.samples[LOUDEST], RATE).expect("write the excerpt");
    let output = root.join("output.wav");
    let mut command = Command::new(env!("CARGO_BIN_EXE_nam-tui"));
    command
        .arg("--render-wav")
        .args([&input, &output])
        .arg("--model")
        .arg(fixture("models/a2.nam"))
        .env("XDG_CONFIG_HOME", root)
        .env("HOME", root);
    if let Some(cabinet) = cabinet {
        command.arg("--ir").arg(cabinet);
    }
    let run = command.output().expect("run nam-tui");
    let summary = String::from_utf8_lossy(&run.stdout).into_owned();
    assert!(run.status.success(), "{run:?}");
    let played = wav::read_wav(&output, 0).expect("read the output");
    (played.samples, summary)
}

fn level_db(samples: &[f32]) -> f64 {
    let power: f64 = samples.iter().map(|s| f64::from(*s).powi(2)).sum();
    10.0 * (power / samples.len() as f64).log10()
}

/// The power of `samples` at `frequency`.
fn power_at(samples: impl Iterator<Item = f64>, frequency: f64, rate: u32) -> f64 {
    let step = TAU * frequency / f64::from(rate);
    let (mut re, mut im) = (0.0, 0.0);
    for (n, sample) in samples.enumerate() {
        let (sin, cos) = (step * n as f64).sin_cos();
        re += sample * cos;
        im += sample * sin;
    }
    re * re + im * im
}

/// The same, averaged over the whole of `samples`.
fn spectrum_at(samples: &[f32], frequency: f64) -> f64 {
    let window = |n: usize| 0.5 - 0.5 * (TAU * n as f64 / WINDOW as f64).cos();
    (0..=samples.len() - WINDOW)
        .step_by(WINDOW / 2)
        .map(|start| {
            let part = &samples[start..start + WINDOW];
            let part = part.iter().enumerate();
            power_at(
                part.map(|(n, s)| f64::from(*s) * window(n)),
                frequency,
                RATE,
            )
        })
        .sum()
}

#[test]
fn a_new_installation_plays_a_guitar_through_an_amp_and_a_cabinet() {
    let root = std::env::temp_dir().join(format!("nam-tui-default-sound-{}", std::process::id()));
    std::fs::create_dir_all(&root).expect("temporary directory");
    let cabinet = fixture("irs/orange_v30_sm57.wav");
    let (amp, _) = play(&root, None);
    let (played, summary) = play(&root, Some(&cabinet));
    std::fs::remove_dir_all(&root).expect("clean up");

    // The cabinet changes the tone, not the volume.
    let louder = level_db(&played) - level_db(&amp);
    // And the tone is that of the cabinet: what the IR does at each frequency,
    // read in its file, is what it does to the sound of the amp.
    let ir = wav::read_wav(&cabinet, 0).expect("read the IR");
    let ir_samples = || ir.samples.iter().map(|s| f64::from(*s));
    let errors = TONES.map(|frequency| {
        let heard = spectrum_at(&played, frequency) / spectrum_at(&amp, frequency);
        let declared = power_at(ir_samples(), frequency, ir.sample_rate);
        10.0 * (heard / declared).log10()
    });
    let mean = errors.iter().sum::<f64>() / errors.len() as f64;
    let tone = errors.map(|error| error - mean);
    println!("{louder:+.1} dB with the cabinet; tone, in dB: {tone:.2?}");

    assert!(summary.contains(", 0 clipped samples"), "{summary}");
    assert!(louder.abs() < 3.0, "{louder:+.1} dB with the cabinet");
    for (frequency, error) in TONES.iter().zip(tone) {
        assert!(error.abs() < 0.3, "{error:+.2} dB at {frequency} Hz");
    }
}
