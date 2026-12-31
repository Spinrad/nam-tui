//! Discovery of cabinet files: `.wav` impulse responses and `.nam` models.

use std::path::{Path, PathBuf};

use crate::models::{self, is_nam_file, MAX_SCAN_DEPTH, MAX_SCAN_ENTRIES};

/// What sets the level of a `.wav` IR when it loads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IrNormalize {
    /// The level of the file.
    Off,
    /// The highest sample of the IR at 1.
    Peak,
    /// Pink noise in the guitar band comes out as loud as it went in.
    #[default]
    Loudness,
    /// The one of the engine: an IR of the same energy, as the ear weighs it.
    LoudnessNamRs,
    /// The same energy, unweighted.
    Rms,
    /// The level of the file, 18 dB lower.
    Legacy,
}

impl IrNormalize {
    const CYCLE: [Self; 6] = [
        Self::Off,
        Self::Peak,
        Self::Loudness,
        Self::LoudnessNamRs,
        Self::Rms,
        Self::Legacy,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::Peak => "PEAK",
            Self::Loudness => "LOUDNESS (NAM-TUI)",
            Self::LoudnessNamRs => "LOUDNESS (NAM-RS)",
            Self::Rms => "RMS",
            Self::Legacy => "LEGACY (-18 dB)",
        }
    }

    pub fn step(self, forward: bool) -> Self {
        let len = Self::CYCLE.len();
        Self::CYCLE[(self as usize + if forward { 1 } else { len - 1 }) % len]
    }
}

pub const MIN_IR_LOW_CUT_HZ: u32 = 20;
pub const MAX_IR_LOW_CUT_HZ: u32 = 500;
pub const MIN_IR_HIGH_CUT_HZ: u32 = 1_000;
pub const MAX_IR_HIGH_CUT_HZ: u32 = 20_000;

/// What a `.wav` IR loses when it loads, 12 dB per octave; 0 is off.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IrCuts {
    pub low_hz: u32,
    pub high_hz: u32,
}

impl IrCuts {
    /// Brings values from a file within the bounds.
    pub fn new(low_hz: u32, high_hz: u32) -> Self {
        let bounded = |hz: u32, lowest, highest| match hz {
            0 => 0,
            hz => hz.clamp(lowest, highest),
        };
        Self {
            low_hz: bounded(low_hz, MIN_IR_LOW_CUT_HZ, MAX_IR_LOW_CUT_HZ),
            high_hz: bounded(high_hz, MIN_IR_HIGH_CUT_HZ, MAX_IR_HIGH_CUT_HZ),
        }
    }

    /// One step along the low cut, off being below the lowest.
    pub fn step_low(self, up: bool, fine: bool) -> Self {
        let step = if fine { 1 } else { 10 };
        let low_hz = match (self.low_hz, up) {
            (0, false) => 0,
            (0, true) => MIN_IR_LOW_CUT_HZ,
            (hz, true) => (hz + step).min(MAX_IR_LOW_CUT_HZ),
            (hz, false) if hz - step < MIN_IR_LOW_CUT_HZ => 0,
            (hz, false) => hz - step,
        };
        Self { low_hz, ..self }
    }

    /// One step along the high cut, off being above the highest.
    pub fn step_high(self, up: bool, fine: bool) -> Self {
        let step = if fine { 100 } else { 500 };
        let high_hz = match (self.high_hz, up) {
            (0, true) => 0,
            (0, false) => MAX_IR_HIGH_CUT_HZ,
            (hz, true) if hz + step > MAX_IR_HIGH_CUT_HZ => 0,
            (hz, true) => hz + step,
            (hz, false) => (hz - step).max(MIN_IR_HIGH_CUT_HZ),
        };
        Self { high_hz, ..self }
    }

    /// Filters an IR.  The filters ring: a short IR gets longer, by as much as
    /// can be heard.
    pub(crate) fn apply(self, samples: &mut Vec<f32>, rate: u32) {
        if self == Self::default() {
            return;
        }
        let rate = f64::from(rate);
        let length = samples.len();
        if self.low_hz != 0 {
            // 100 dB down: 2.6 periods of the cut.
            let ring = 2.6 * rate / f64::from(self.low_hz);
            samples.resize(length + ring as usize, 0.0);
            Biquad::high_pass(f64::from(self.low_hz), rate).run(samples);
        }
        // Above half the rate there is nothing to cut.
        if self.high_hz != 0 && f64::from(self.high_hz) < rate / 2.0 {
            Biquad::low_pass(f64::from(self.high_hz), rate).run(samples);
        }
        let peak = samples.iter().fold(0.0f32, |peak, x| peak.max(x.abs()));
        let heard = samples.iter().rposition(|x| x.abs() > peak * 1.0e-5);
        samples.truncate(length.max(heard.map_or(0, |last| last + 1)));
    }
}

/// A second-order Butterworth filter.
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
}

impl Biquad {
    fn high_pass(hz: f64, rate: f64) -> Self {
        let (k, a) = Self::poles(hz, rate);
        let gain = 1.0 / (1.0 + std::f64::consts::SQRT_2 * k + k * k);
        Self {
            b: [gain, -2.0 * gain, gain],
            a,
        }
    }

    fn low_pass(hz: f64, rate: f64) -> Self {
        let (k, a) = Self::poles(hz, rate);
        let gain = k * k / (1.0 + std::f64::consts::SQRT_2 * k + k * k);
        Self {
            b: [gain, 2.0 * gain, gain],
            a,
        }
    }

    fn poles(hz: f64, rate: f64) -> (f64, [f64; 2]) {
        let k = (std::f64::consts::PI * hz / rate).tan();
        let scale = 1.0 / (1.0 + std::f64::consts::SQRT_2 * k + k * k);
        let a = [
            2.0 * (k * k - 1.0) * scale,
            (1.0 - std::f64::consts::SQRT_2 * k + k * k) * scale,
        ];
        (k, a)
    }

    fn run(&self, samples: &mut [f32]) {
        let (mut z1, mut z2) = (0.0, 0.0);
        for sample in samples {
            let x = f64::from(*sample);
            let y = self.b[0] * x + z1;
            z1 = self.b[1] * x - self.a[0] * y + z2;
            z2 = self.b[2] * x - self.a[1] * y;
            *sample = y as f32;
        }
    }
}

/// What runs a `.wav` IR.  All give the same sound; they differ in latency and
/// in how the work spreads over the blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IrEngine {
    /// Ours: `LinearModel`, with parts of 128 samples.  No latency.
    #[default]
    NamTui,
    /// `LinearModel` with the parts it chooses, a quarter to half of the IR.
    /// No latency.  `LinearImplementation::Fft` is the same thing.
    Auto,
    /// `LinearModel` without any FFT.  No latency.
    Direct,
    /// `ConvEngine`, in parts of that many samples, which it adds as latency.
    Blocks32,
    Blocks64,
    Blocks128,
    Blocks256,
}

impl IrEngine {
    const CYCLE: [Self; 7] = [
        Self::NamTui,
        Self::Auto,
        Self::Direct,
        Self::Blocks32,
        Self::Blocks64,
        Self::Blocks128,
        Self::Blocks256,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::NamTui => "NAM-TUI",
            Self::Auto => "AUTO (NAM-RS)",
            Self::Direct => "DIRECT (NAM-RS)",
            Self::Blocks32 => "BLOCKS OF 32 (NAM-RS)",
            Self::Blocks64 => "BLOCKS OF 64 (NAM-RS)",
            Self::Blocks128 => "BLOCKS OF 128 (NAM-RS)",
            Self::Blocks256 => "BLOCKS OF 256 (NAM-RS)",
        }
    }

    pub fn step(self, forward: bool) -> Self {
        let len = Self::CYCLE.len();
        Self::CYCLE[(self as usize + if forward { 1 } else { len - 1 }) % len]
    }
}

/// Everything that changes a `.wav` IR when it loads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IrShape {
    pub normalize: IrNormalize,
    pub cuts: IrCuts,
    pub engine: IrEngine,
}

impl From<IrNormalize> for IrShape {
    fn from(normalize: IrNormalize) -> Self {
        Self {
            normalize,
            ..Self::default()
        }
    }
}

/// Finds an IR again after its file has moved: first under its name, then under
/// any.  Without a hash, the name must be the only one: every pack has its
/// `01.wav`.
pub fn find_moved(dirs: &[PathBuf], saved: &Path, hash: Option<&str>) -> Option<PathBuf> {
    let name = saved.file_name()?;
    // Reading every amp of the folders to find a `.wav` would take a while.
    let format = is_nam_file(saved);
    let (named, others): (Vec<_>, Vec<_>) = scan_irs(dirs)
        .into_iter()
        .filter(|path| is_nam_file(path) == format)
        .partition(|path| path.file_name() == Some(name));
    let Some(hash) = hash else {
        return <[PathBuf; 1]>::try_from(named).ok().map(|[path]| path);
    };
    named
        .into_iter()
        .chain(others)
        .find(|path| crate::settings::file_hash(path).as_deref() == Some(hash))
}

/// Default IR directory: `$XDG_DATA_HOME/nam/irs` or `~/.local/share/nam/irs`.
pub fn default_irs_dir() -> Option<PathBuf> {
    let root = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
        })?;
    Some(root.join("nam/irs"))
}

/// Recursively finds cabinet files, sorted by path, without following directory
/// symlinks.  The scan is bounded to keep the UI responsive on pathological
/// trees: it stops below `MAX_SCAN_DEPTH` and after `MAX_SCAN_ENTRIES` entries,
/// the same limits as the model scan.
pub fn scan_irs(dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = dirs.iter().rev().map(|dir| (dir.clone(), 0)).collect();
    'scan: while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_SCAN_DEPTH {
            continue;
        }
        if visited >= MAX_SCAN_ENTRIES {
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited >= MAX_SCAN_ENTRIES {
                break 'scan;
            }
            let path = entry.path();
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_dir() {
                stack.push((path, depth + 1));
            } else if file_type.is_file() && is_cabinet_file(&path) {
                found.push(path);
            }
        }
    }
    found.sort();
    found.dedup();
    found
}

/// A `.wav` impulse response, or a cabinet in a NAM file.
pub(crate) fn is_cabinet_file(path: &Path) -> bool {
    models::is_nam_file(path)
        || path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("nam-tui-irs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("mkdir");
        root
    }

    #[test]
    fn normalizations_follow_each_other_both_ways() {
        let mut seen = vec![IrNormalize::Off];
        for _ in 0..5 {
            seen.push(seen[seen.len() - 1].step(true));
        }
        assert_eq!(
            seen.iter().map(|n| n.label()).collect::<Vec<_>>(),
            [
                "OFF",
                "PEAK",
                "LOUDNESS (NAM-TUI)",
                "LOUDNESS (NAM-RS)",
                "RMS",
                "LEGACY (-18 dB)"
            ]
        );
        assert_eq!(seen[5].step(true), IrNormalize::Off);
        for pair in seen.windows(2) {
            assert_eq!(pair[1].step(false), pair[0]);
        }
        assert_eq!(IrNormalize::Off.step(false), seen[5]);
    }

    #[test]
    fn ir_engines_follow_each_other_both_ways() {
        let mut seen = vec![IrEngine::default()];
        for _ in 0..6 {
            seen.push(seen[seen.len() - 1].step(true));
        }
        assert_eq!(
            seen.iter().map(|engine| engine.label()).collect::<Vec<_>>(),
            [
                "NAM-TUI",
                "AUTO (NAM-RS)",
                "DIRECT (NAM-RS)",
                "BLOCKS OF 32 (NAM-RS)",
                "BLOCKS OF 64 (NAM-RS)",
                "BLOCKS OF 128 (NAM-RS)",
                "BLOCKS OF 256 (NAM-RS)",
            ]
        );
        assert_eq!(seen[6].step(true), IrEngine::NamTui);
        for pair in seen.windows(2) {
            assert_eq!(pair[1].step(false), pair[0]);
        }
        assert_eq!(IrEngine::NamTui.step(false), seen[6]);
    }

    /// The level of `hz` in an IR, in dB.
    fn response(samples: &[f32], hz: f64) -> f64 {
        let step = std::f64::consts::TAU * hz / 48_000.0;
        let (re, im) = samples
            .iter()
            .enumerate()
            .fold((0.0, 0.0), |(re, im), (n, x)| {
                let (sin, cos) = (step * n as f64).sin_cos();
                (re + f64::from(*x) * cos, im + f64::from(*x) * sin)
            });
        10.0 * (re * re + im * im).log10()
    }

    #[test]
    fn the_cuts_take_12_db_per_octave_off_the_ir() {
        let cut = |low_hz, high_hz| {
            let mut samples = vec![0.0f32; 64];
            samples[3] = 0.5;
            IrCuts { low_hz, high_hz }.apply(&mut samples, 48_000);
            move |hz| response(&samples, hz) - response(&[0.5], hz)
        };
        let low = cut(100, 0);
        for (hz, db) in [(25.0, -24.1), (50.0, -12.3), (100.0, -3.01), (400.0, -0.02)] {
            assert!((low(hz) - db).abs() < 0.1, "{hz} Hz: {}", low(hz));
        }
        assert!(low(5_000.0).abs() < 0.01);
        let high = cut(0, 4_000);
        for (hz, db) in [(1_000.0, -0.02), (4_000.0, -3.01), (8_000.0, -13.1)] {
            assert!((high(hz) - db).abs() < 0.5, "{hz} Hz: {}", high(hz));
        }
        assert!(high(50.0).abs() < 0.01);
        let both = cut(100, 4_000);
        for hz in [50.0, 100.0, 1_000.0, 4_000.0] {
            assert!((both(hz) - low(hz) - high(hz)).abs() < 0.02, "{hz} Hz");
        }
    }

    /// Where the approximations of a low cut far below the rate do not help.
    #[test]
    fn the_filters_are_exact_at_their_three_points() {
        let gain = |filter: Biquad, hz: f64| {
            let mut samples = vec![0.0f32; 400];
            samples[0] = 1.0;
            filter.run(&mut samples);
            response(&samples, hz)
        };
        // At 48 kHz, as `response` counts.
        for cut in [6_000.0, 9_000.0] {
            assert!((gain(Biquad::high_pass(cut, 48_000.0), 24_000.0)).abs() < 1.0e-3);
            assert!((gain(Biquad::high_pass(cut, 48_000.0), cut) + 3.0103).abs() < 1.0e-3);
            assert!(gain(Biquad::high_pass(cut, 48_000.0), 1.0) < -100.0);
            assert!((gain(Biquad::low_pass(cut, 48_000.0), 0.0)).abs() < 1.0e-3);
            assert!((gain(Biquad::low_pass(cut, 48_000.0), cut) + 3.0103).abs() < 1.0e-3);
            assert!(gain(Biquad::low_pass(cut, 48_000.0), 23_990.0) < -100.0);
        }
    }

    /// The low cut rings on; what is left out is 100 dB below the peak.
    #[test]
    fn a_cut_ir_is_as_long_as_it_is_heard() {
        let impulse = |length: usize| {
            let mut samples = vec![0.0f32; length];
            samples[0] = 1.0;
            samples
        };
        for low_hz in [MIN_IR_LOW_CUT_HZ, 100, MAX_IR_LOW_CUT_HZ] {
            let cuts = IrCuts { low_hz, high_hz: 0 };
            let mut full = impulse(480_000);
            cuts.apply(&mut full, 48_000);
            let mut short = impulse(16);
            cuts.apply(&mut short, 48_000);
            assert!(short.len() < 48_000 * 27 / 10 / low_hz as usize);
            // No silence is kept, and nothing that is heard goes.
            let peak = full.iter().fold(0.0f32, |a, x| a.max(x.abs()));
            assert!(short[short.len() - 1].abs() > 1.0e-5 * peak, "{low_hz} Hz");
            assert_eq!(short, full[..short.len()]);
            let rest = full[short.len()..]
                .iter()
                .fold(0.0f32, |a, x| a.max(x.abs()));
            assert!(rest <= 1.0e-5 * peak, "{low_hz} Hz: {rest}");
        }
        // Never shorter than the file, and nothing changes without a cut.
        let mut long = impulse(48_000);
        IrCuts::new(100, 5_000).apply(&mut long, 48_000);
        assert_eq!(long.len(), 48_000);
        let mut untouched = impulse(16);
        IrCuts::default().apply(&mut untouched, 48_000);
        assert_eq!(untouched, impulse(16));
        let mut silence = vec![0.0f32; 16];
        IrCuts::new(100, 5_000).apply(&mut silence, 48_000);
        assert_eq!(silence, [0.0; 16]);
    }

    #[test]
    fn a_high_cut_above_half_the_rate_does_nothing() {
        let mut samples = vec![0.0, 1.0, -0.5];
        IrCuts::new(0, 20_000).apply(&mut samples, 32_000);
        assert_eq!(samples, [0.0, 1.0, -0.5]);
        IrCuts::new(0, 15_000).apply(&mut samples, 32_000);
        assert_ne!(samples, [0.0, 1.0, -0.5]);
    }

    #[test]
    fn the_cuts_step_from_off_and_back() {
        let low = |low_hz, up, fine| IrCuts { low_hz, high_hz: 7 }.step_low(up, fine);
        for (from, up, fine, to) in [
            (0, true, false, 20),
            (0, false, false, 0),
            (20, true, false, 30),
            (20, true, true, 21),
            (21, false, true, 20),
            (20, false, true, 0),
            (25, false, false, 0),
            (30, false, false, 20),
            (495, true, false, 500),
            (500, true, true, 500),
        ] {
            let expected = IrCuts {
                low_hz: to,
                high_hz: 7,
            };
            assert_eq!(low(from, up, fine), expected, "{from} {up} {fine}");
        }
        let high = |high_hz, up, fine| IrCuts { low_hz: 7, high_hz }.step_high(up, fine);
        for (from, up, fine, to) in [
            (0, false, false, 20_000),
            (0, true, false, 0),
            (20_000, false, false, 19_500),
            (20_000, false, true, 19_900),
            (19_900, true, true, 20_000),
            (20_000, true, true, 0),
            (19_600, true, false, 0),
            (19_500, true, false, 20_000),
            (1_200, false, false, 1_000),
            (1_000, false, true, 1_000),
        ] {
            let expected = IrCuts {
                low_hz: 7,
                high_hz: to,
            };
            assert_eq!(high(from, up, fine), expected, "{from} {up} {fine}");
        }
        assert_eq!(IrCuts::new(0, 0), IrCuts::default());
        assert_eq!(
            IrCuts::new(1, 1),
            IrCuts {
                low_hz: 20,
                high_hz: 1_000
            }
        );
        assert_eq!(
            IrCuts::new(900, 99_000),
            IrCuts {
                low_hz: 500,
                high_hz: 20_000
            }
        );
    }

    #[test]
    fn a_moved_ir_is_found_by_its_hash_or_by_a_name_of_its_own() {
        let root = temp_root("moved");
        for folder in ["a", "b", "c"] {
            std::fs::create_dir_all(root.join(folder)).expect("mkdir");
        }
        let write = |name: &str, content: &[u8]| {
            let path = root.join(name);
            std::fs::write(&path, content).expect("write");
            path
        };
        write("a/01.wav", b"one");
        let second = write("b/01.wav", b"two");
        let copy = write("a/00 copy.wav", b"two");
        let alone = write("c/alone.wav", b"three");
        let hash = crate::settings::file_hash(&second).expect("hash");
        let dirs = [root.clone()];
        let find = |name: &str, hash| find_moved(&dirs, &Path::new("/old").join(name), hash);
        // The name first, among those with the hash.
        assert_eq!(find("01.wav", Some(&hash)), Some(second.clone()));
        std::fs::remove_file(&second).expect("remove");
        assert_eq!(find("01.wav", Some(&hash)), Some(copy));
        assert_eq!(find("alone.wav", Some("0123")), None);
        // An amp is not read to find a `.wav`, nor the other way round.
        assert_eq!(find("01.nam", Some(&hash)), None);
        // Settings from before the hash.
        assert_eq!(find("alone.wav", None), Some(alone));
        write("b/01.wav", b"two");
        assert_eq!(find("01.wav", None), None);
        assert_eq!(find("gone.wav", None), None);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn scans_wavs_recursively_and_ignores_other_files() {
        let root = temp_root("recursive");
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).expect("mkdir");
        std::fs::write(root.join("A.wav"), b"x").expect("write");
        std::fs::write(nested.join("b.WAV"), b"x").expect("write");
        std::fs::write(nested.join("notes.txt"), b"x").expect("write");
        let files = scan_irs(std::slice::from_ref(&root));
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|path| path.is_file()));
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    fn scan_finds_a_wav_at_the_maximum_depth_only() {
        let root = temp_root("depth");
        let mut deepest = root.clone();
        for _ in 0..MAX_SCAN_DEPTH {
            deepest.push("d");
        }
        std::fs::create_dir_all(&deepest).expect("max depth dir");
        let found = deepest.join("found.wav");
        std::fs::write(&found, b"x").expect("found wav");

        let mut too_deep = deepest.clone();
        too_deep.push("d");
        std::fs::create_dir_all(&too_deep).expect("too deep dir");
        std::fs::write(too_deep.join("hidden.wav"), b"x").expect("hidden wav");

        assert_eq!(scan_irs(std::slice::from_ref(&root)), vec![found]);
        std::fs::remove_dir_all(&root).expect("cleanup");
    }

    /// The visitor stops at `MAX_SCAN_ENTRIES`, the same bound as the model
    /// scan.  The heavy root is read first and is full of non-wav files; the
    /// wav in the second root is reachable (the control run finds it), so its
    /// absence proves the scan stopped on the entry limit.
    #[test]
    fn scan_stops_after_the_maximum_entries() {
        let heavy = temp_root("entries-heavy");
        for index in 0..MAX_SCAN_ENTRIES + 16 {
            std::fs::write(heavy.join(format!("file-{index:05}.txt")), b"x").expect("write");
        }
        let second = temp_root("entries-second");
        let wav = second.join("reachable.wav");
        std::fs::write(&wav, b"x").expect("write");

        assert!(
            scan_irs(&[heavy.clone(), second.clone()]).is_empty(),
            "the scan did not stop at the entry limit"
        );
        assert_eq!(
            scan_irs(std::slice::from_ref(&second)),
            vec![wav],
            "the wav of the second root must be reachable when the scan is not stopped"
        );

        std::fs::remove_dir_all(&heavy).expect("cleanup");
        std::fs::remove_dir_all(&second).expect("cleanup");
    }

    /// A branch below `MAX_SCAN_DEPTH` is skipped; it must not stop the scan
    /// of the other root still on the stack.  `deep` is read first, and its
    /// wav sits past the depth limit, so only `shallow/a.wav` may be found.
    #[test]
    fn scan_skips_a_branch_too_deep_and_reads_the_others() {
        let deep = temp_root("skip-deep");
        let mut deepest = deep.clone();
        for _ in 0..MAX_SCAN_DEPTH + 2 {
            deepest.push("d");
        }
        std::fs::create_dir_all(&deepest).expect("deep chain");
        let hidden = deepest.join("hidden.wav");
        std::fs::write(&hidden, b"x").expect("hidden wav");

        let shallow = temp_root("skip-shallow");
        let wav = shallow.join("a.wav");
        std::fs::write(&wav, b"x").expect("shallow wav");

        assert_eq!(scan_irs(&[deep.clone(), shallow.clone()]), vec![wav]);
        assert!(!scan_irs(&[deep.clone(), shallow.clone()]).contains(&hidden));

        std::fs::remove_dir_all(&deep).expect("cleanup");
        std::fs::remove_dir_all(&shallow).expect("cleanup");
    }
}
