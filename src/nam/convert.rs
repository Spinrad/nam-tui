//! The `.namb` format: the same models as `.nam`, in binary.
//!
//! nam-tui reads both, and writes a `.nam` file as `.namb` on request.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
use neural_amp_modeler_rs::loader::nam_json::parse_nam_json;
use neural_amp_modeler_rs::loader::nam_json::NamMetadata;
pub use neural_amp_modeler_rs::loader::nam_json::WeightsLayout;
use neural_amp_modeler_rs::loader::namb::{parse_namb, NambHeader};
use neural_amp_modeler_rs::loader::namb_encoder::encode_namb;
use neural_amp_modeler_rs::loader::{ChannelMode, ModelLoader, PrewarmPolicy};
use neural_amp_modeler_rs::models::NamModel;

/// The version of the format with a checksum.
const VERSION: u16 = 2;

#[derive(Debug, PartialEq, Eq)]
pub struct Converted {
    pub path: PathBuf,
    pub bytes_before: usize,
    pub bytes_after: usize,
}

pub(crate) fn is_namb(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("namb"))
}

/// What a `.namb` file says without its creator having said it.  Its header
/// always holds two levels and a rate, and the engine fills them in when the
/// model declares none; the JSON that follows still tells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fillers {
    input_level: bool,
    output_level: bool,
    pub(crate) rate: bool,
    metadata: bool,
}

impl Fillers {
    pub(crate) fn read(path: &Path) -> Self {
        if !is_namb(path) {
            return Self::default();
        }
        std::fs::read(path)
            .ok()
            .and_then(|bytes| Self::find(&bytes))
            .unwrap_or_default()
    }

    fn find(bytes: &[u8]) -> Option<Self> {
        let header = NambHeader::from_slice(bytes).ok()?;
        let json = bytes.get(std::mem::size_of::<NambHeader>()..header.weights_offset as usize)?;
        let json_says: serde_json::Value = serde_json::from_slice(json).ok()?;
        let silent = |pointer: &str| {
            let value = json_says.pointer(pointer);
            value.is_none_or(serde_json::Value::is_null)
        };
        let (input, output, rate) = (
            header.input_level_dbu,
            header.output_level_dbu,
            header.sample_rate,
        );
        let input_level = input == 12.0 && silent("/metadata/input_level_dbu");
        let output_level = output == -6.0 && silent("/metadata/output_level_dbu");
        Some(Self {
            input_level,
            output_level,
            rate: rate == 48_000.0 && super::loader::rate_is_assumed(json),
            metadata: input_level && output_level && silent("/metadata"),
        })
    }

    pub(crate) fn remove_from(self, metadata: &mut Option<NamMetadata>) {
        if self.metadata {
            *metadata = None;
        }
        if let Some(metadata) = metadata {
            if self.input_level {
                metadata.input_level_dbu = None;
            }
            if self.output_level {
                metadata.output_level_dbu = None;
            }
        }
    }
}

/// The order of the weights, by the name the command line gives it.
pub fn layout_from_name(name: &str) -> Option<WeightsLayout> {
    match name {
        "original" => Some(WeightsLayout::Original),
        "lstm" => Some(WeightsLayout::GateMajorLstm),
        "wavenet" => Some(WeightsLayout::Interleaved4WaveNet),
        _ => None,
    }
}

/// What the model gives for a tenth of a second of a rising tone, bit for bit.
fn sound(bytes: &[u8], name: &str) -> Result<Vec<u32>, String> {
    let mut pair = ModelLoader::from_bytes_named(bytes, name)
        .channel_mode(ChannelMode::Mono)
        .load(&SystemSnapshot::capture())
        .map_err(|error| error.to_string())?;
    let model = pair.model_l.as_mut().ok_or("the engine built no model")?;
    let input: Vec<f32> = (0..4_800)
        .map(|n| n as f32 / 4_800.0 * (n as f32 * 0.07).sin())
        .collect();
    let mut output = vec![0.0f32; input.len()];
    for (input, output) in input.chunks(64).zip(output.chunks_mut(64)) {
        model.process(input, output);
    }
    Ok(output.iter().map(|sample| sample.to_bits()).collect())
}

/// Writes `amp.namb` next to `amp.nam`.  The new file is read again and built
/// before anything is written, and never replaces another one.
///
/// The other orders of the weights only fit some architectures, and the engine
/// refuses the others.
pub fn to_namb(source: &Path, layout: WeightsLayout) -> Result<Converted, String> {
    if is_namb(source) {
        return Err("it is a .namb file already".to_string());
    }
    let json = std::fs::read_to_string(source).map_err(|error| error.to_string())?;
    let model = parse_nam_json(&json).map_err(|error| error.to_string())?;
    let bytes = encode_namb(&model, VERSION, layout).map_err(|error| error.to_string())?;
    let again = parse_namb(&bytes).map_err(|error| error.to_string())?;
    let bits = |weights: &[f32]| weights.iter().map(|weight| weight.to_bits()).collect();
    let (before, after): (Vec<u32>, Vec<u32>) = (bits(&model.weights), bits(&again.weights));
    // In another order, only the sound tells.
    let same = if layout == WeightsLayout::Original {
        before == after
    } else {
        sound(json.as_bytes(), "original.nam")? == sound(&bytes, "converted.namb")?
    };
    if !same || model.architecture != again.architecture {
        return Err("the .namb file does not hold the same model".to_string());
    }
    ModelLoader::from_bytes_named(&bytes, "converted.namb")
        .channel_mode(ChannelMode::Mono)
        .prewarm(PrewarmPolicy::SkipInitial)
        .load(&SystemSnapshot::capture())
        .map_err(|error| error.to_string())?;

    let path = source.with_extension("namb");
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if let Err(error) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
        // Half a file is worse than none.
        let _ = std::fs::remove_file(&path);
        return Err(format!("{}: {error}", path.display()));
    }
    Ok(Converted {
        path,
        bytes_before: json.len(),
        bytes_after: bytes.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::Ordering;

    use neural_amp_modeler_rs::models::StaticModel;

    use crate::ipc::ModelPath;
    use crate::nam::loader::load_model_blocking;
    use crate::nam::{LoadKind, LoadOutcome, LoadRequest, OutputMode};
    use crate::shared::EngineShared;

    fn folder(tag: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("nam-tui-namb-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("folder");
        path
    }

    fn copy(name: &str, folder: &Path) -> PathBuf {
        let models = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/models");
        let path = folder.join(name);
        std::fs::copy(models.join(name), &path).expect("copy");
        path
    }

    fn play(path: &Path) -> (Vec<u32>, u32, [u32; 2]) {
        let pair = ModelLoader::from_path(path)
            .channel_mode(ChannelMode::Mono)
            .load(&SystemSnapshot::capture())
            .expect("model");
        let mut model: Box<StaticModel> = pair.model_l.expect("mono");
        let input: Vec<f32> = (0..4_800).map(|n| 0.3 * (n as f32 * 0.07).sin()).collect();
        let mut output = vec![0.0f32; input.len()];
        for (input, output) in input.chunks(64).zip(output.chunks_mut(64)) {
            model.process(input, output);
        }
        let gains = [pair.input_mult_adj, pair.output_mult_adj].map(f32::to_bits);
        let output = output.iter().map(|x| x.to_bits()).collect();
        (output, pair.sample_rate, gains)
    }

    /// The same sound, to the bit, at the same rate and with the same gains.
    #[test]
    fn a_converted_model_is_the_same_model() {
        let folder = folder("same");
        for name in [
            "a2.nam",
            "wavenet_small.nam",
            "lstm_small.nam",
            "slimmable_container.nam",
            "slimmable_wavenet.nam",
            "linear_delay_0_pos_44100.nam",
            "metadata_full.nam",
            "metadata_absent.nam",
        ] {
            let source = copy(name, &folder);
            let converted = to_namb(&source, WeightsLayout::Original).expect(name);
            assert_eq!(converted.path, source.with_extension("namb"));
            let written = std::fs::read(&converted.path).expect("file");
            assert_eq!(converted.bytes_after, written.len());
            assert_eq!(play(&source), play(&converted.path), "{name}");
        }
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    /// The two other orders keep the sound too, and move the weights.
    #[test]
    fn the_other_layouts_are_the_same_model() {
        let folder = folder("layouts");
        for (name, layout) in [("lstm_small.nam", "lstm"), ("wavenet_small.nam", "wavenet")] {
            let source = copy(name, &folder);
            let layout = layout_from_name(layout).expect("a layout");
            let path = to_namb(&source, layout).expect(name).path;
            assert_eq!(play(&source), play(&path), "{name}");
            let bytes = std::fs::read(&path).expect("file");
            let header = NambHeader::from_slice(&bytes).expect("header");
            assert_eq!(header.get_layout(), layout, "{name}");
            let weights = |bytes: &[u8]| parse_namb(bytes).expect("model").weights;
            std::fs::remove_file(&path).expect("first file");
            to_namb(&source, WeightsLayout::Original).expect(name);
            let original = std::fs::read(&path).expect("file");
            assert_ne!(weights(&bytes), weights(&original), "{name}");
        }
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    /// The comparison made before a file is written tells two models apart.
    #[test]
    fn two_models_do_not_have_the_same_sound() {
        let folder = folder("sound");
        let heard = ["lstm_small.nam", "wavenet_small.nam"].map(|name| {
            let bytes = std::fs::read(copy(name, &folder)).expect("file");
            sound(&bytes, name).expect(name)
        });
        assert_eq!(heard.each_ref().map(Vec::len), [4_800; 2]);
        assert_ne!(heard[0], heard[1]);
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    /// Each one is for one kind of model: nothing is written for the others.
    #[test]
    fn a_layout_for_another_model_is_refused() {
        let folder = folder("refused");
        for (name, layout) in [
            ("wavenet_small.nam", WeightsLayout::GateMajorLstm),
            ("a2.nam", WeightsLayout::GateMajorLstm),
            ("lstm_small.nam", WeightsLayout::Interleaved4WaveNet),
            ("a2.nam", WeightsLayout::Interleaved4WaveNet),
        ] {
            let source = copy(name, &folder);
            let error = to_namb(&source, layout).expect_err(name);
            assert!(error.contains("Layout"), "{name}: {error}");
            assert!(!source.with_extension("namb").exists(), "{name}");
        }
        assert_eq!(layout_from_name("LSTM"), None);
        let original = layout_from_name("original");
        assert_eq!(original, Some(WeightsLayout::Original));
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    /// The header of the format cannot leave a level or a rate out: what the
    /// creator did not declare must not come back as declared, or the gains of
    /// the two files differ.
    #[test]
    fn what_the_model_does_not_declare_stays_undeclared() {
        let folder = folder("undeclared");
        for name in ["a2.nam", "metadata_absent.nam", "metadata_full.nam"] {
            let source = copy(name, &folder);
            let namb = to_namb(&source, WeightsLayout::Original).expect(name).path;
            let facts = |path: &Path| {
                [
                    (OutputMode::Normalized, 18.0),
                    (OutputMode::Calibrated, 12.0),
                    (OutputMode::Calibrated, -3.0),
                ]
                .map(|(output_mode, interface_dbu)| {
                    let engine = EngineShared::new();
                    engine.loader_running.store(true, Ordering::Release);
                    let request = LoadRequest {
                        choices: Default::default(),
                        path: ModelPath::from_path(path).expect("path"),
                        quality: 1.0,
                        kind: LoadKind::User,
                        calibrate_input: true,
                        output_mode,
                        interface_dbu,
                        oversample: 0,
                        layers: 0,
                    };
                    let system = SystemSnapshot::capture();
                    match load_model_blocking(&system, &engine, request, 48_000, 4_096) {
                        LoadOutcome::Loaded(loaded) => (
                            loaded.input_mult_adj,
                            loaded.output_mult_adj,
                            loaded.facts.has_metadata,
                            loaded.facts.input_dbu,
                            loaded.facts.output_dbu,
                            loaded.facts.rate_assumed,
                        ),
                        LoadOutcome::Failed { message, .. } => panic!("{}", message.display()),
                    }
                })
            };
            assert_eq!(facts(&source), facts(&namb), "{name}");
        }
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    /// Another program may write a level in the header alone: that one counts.
    #[test]
    fn only_the_values_the_engine_fills_in_are_forgotten() {
        let folder = folder("fillers");
        let namb = to_namb(
            &copy("metadata_absent.nam", &folder),
            WeightsLayout::Original,
        )
        .expect("file")
        .path;
        let bytes = std::fs::read(&namb).expect("file");
        let found = Fillers::find(&bytes).expect("a header and JSON");
        assert!(found.input_level && found.output_level && found.metadata);
        let with = |offset: usize, value: f32| {
            let mut bytes = bytes.clone();
            bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            Fillers::find(&bytes).expect("a header and JSON")
        };
        let input = with(std::mem::offset_of!(NambHeader, input_level_dbu), 18.0);
        assert!(!input.input_level && input.output_level && !input.metadata);
        let output = with(std::mem::offset_of!(NambHeader, output_level_dbu), 4.0);
        assert!(output.input_level && !output.output_level && !output.metadata);
        assert!(!with(std::mem::offset_of!(NambHeader, sample_rate), 44_100.0).rate);
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn nothing_is_replaced_and_a_bad_file_writes_nothing() {
        let folder = folder("replaced");
        let source = copy("linear.nam", &folder);
        let target = source.with_extension("namb");
        std::fs::write(&target, "mine").expect("file");
        let error = to_namb(&source, WeightsLayout::Original).expect_err("the file is there");
        assert!(error.contains("linear.namb"), "{error}");
        assert_eq!(std::fs::read(&target).expect("file"), b"mine");
        let error = to_namb(&target, WeightsLayout::Original).expect_err("converted already");
        assert_eq!(error, "it is a .namb file already");

        let broken = folder.join("broken.nam");
        std::fs::write(&broken, "{").expect("file");
        assert!(to_namb(&broken, WeightsLayout::Original).is_err());
        assert!(!broken.with_extension("namb").exists());
        std::fs::remove_dir_all(folder).expect("cleanup");
    }
}
