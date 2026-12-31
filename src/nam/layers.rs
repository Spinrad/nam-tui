//! Playing a model with its first layers only.
//!
//! The engine does it for the WaveNet models from before A2.  It leaves the
//! others alone, so an A2 is cut here, in its file as read, before the engine
//! builds it: its layers are independent blocks of the configuration and of the
//! weights, between what feeds the first one and what sums them up.

use std::path::Path;

use neural_amp_modeler_rs::common::diagnostics::SystemSnapshot;
use neural_amp_modeler_rs::loader::namb::parse_namb;
use neural_amp_modeler_rs::loader::{ChannelMode, LoadedModelPair, ModelLoader, PrewarmPolicy};
use neural_amp_modeler_rs::models::StaticModel;
use serde_json::Value;

use crate::nam::convert::Fillers;

/// A model as the engine builds it, cut if it had to be.
pub struct Layered {
    pub pair: LoadedModelPair,
    /// How many layers the whole model has, 0 when it cannot play fewer.
    pub total: u8,
}

/// Loads a model for its first `layers` layers, 0 being all of them.  Call
/// [`limit`] on the model once its quality is set.
pub fn load(
    path: &Path,
    system: &SystemSnapshot,
    layers: u8,
    prewarm: PrewarmPolicy,
) -> Result<Layered, String> {
    let build = |loader: ModelLoader<'_>| {
        loader
            .channel_mode(ChannelMode::Mono)
            .prewarm(prewarm)
            .load(system)
            .map_err(|error| format!("{error:#}"))
    };
    let mut pair = build(ModelLoader::from_path(path))?;
    let kind = pair.model_l.as_deref().map_or(Kind::Whole, kind);
    let mut total = match kind {
        Kind::Whole => 0,
        Kind::Known(count) | Kind::Cut(Some(count)) => count,
        Kind::Cut(None) => cut_file(path, 1).map_or(0, |(_, total)| total),
    };
    if matches!(kind, Kind::Cut(_)) && layers != 0 && layers < total {
        match cut_file(path, layers) {
            Some((bytes, _)) => pair = build(ModelLoader::from_bytes_named(&bytes, "cut.nam"))?,
            None => total = 0,
        }
    }
    Fillers::read(path).remove_from(&mut pair.metadata);
    Ok(Layered { pair, total })
}

/// Tells the engine how many layers to run, for the models it can do it for.
/// Setting the quality of a model builds it again with all its layers, so this
/// comes after.
pub fn limit(model: &mut StaticModel, layers: u8) {
    if layers != 0 && engine_skips(model) {
        model.set_effective_layers(layers.into());
    }
}

fn engine_skips(model: &StaticModel) -> bool {
    matches!(
        model,
        StaticModel::WavenetStandard(_)
            | StaticModel::WavenetLite(_)
            | StaticModel::WavenetFeather(_)
            | StaticModel::WavenetNano(_)
            | StaticModel::WavenetDyn(_)
    )
}

/// How a model can play fewer layers.
enum Kind {
    Whole,
    /// The engine does it, for a model with this many layers.
    Known(u8),
    /// It takes a cut.  The engine only knows the depth of the usual sizes.
    Cut(Option<u8>),
}

fn kind(model: &StaticModel) -> Kind {
    let of_a2 = |model: &StaticModel| match model {
        StaticModel::WavenetA2Full(_) | StaticModel::WavenetA2Lite(_) => {
            Kind::Cut(Some(depth(model.layer_count())))
        }
        StaticModel::WavenetA2Dyn(_) => Kind::Cut(None),
        _ => Kind::Whole,
    };
    match model {
        model if engine_skips(model) => Kind::Known(depth(model.layer_count())),
        StaticModel::Container(container) => of_a2(container.active()),
        model => of_a2(model),
    }
}

fn depth(layers: usize) -> u8 {
    layers.min(usize::from(u8::MAX)) as u8
}

/// The model file as JSON, whichever of the two formats it is in.
fn read_model(path: &Path) -> Option<Value> {
    let bytes = std::fs::read(path).ok()?;
    if crate::nam::convert::is_namb(path) {
        serde_json::to_value(parse_namb(&bytes).ok()?).ok()
    } else {
        serde_json::from_slice(&bytes).ok()
    }
}

/// The file of an A2 with its first `layers` layers only, and how many it had.
fn cut_file(path: &Path, layers: u8) -> Option<(Vec<u8>, u8)> {
    let mut model = read_model(path)?;
    let sizes = model.pointer_mut("/config/submodels");
    let total = match sizes.and_then(Value::as_array_mut) {
        Some(sizes) => {
            let mut depths = sizes
                .iter_mut()
                .map(|size| cut(size.get_mut("model")?, layers.into()));
            let first = depths.next()??;
            depths.all(|depth| depth == Some(first)).then_some(first)?
        }
        None => cut(&mut model, layers.into())?,
    };
    Some((serde_json::to_vec(&model).ok()?, depth(total)))
}

/// Cuts one A2 network down to its first layers and answers how many it had, or
/// does nothing and answers `None` if it is not exactly the kind of network
/// described here.
fn cut(model: &mut Value, layers: usize) -> Option<usize> {
    if model.get("architecture")? != "WaveNet" || !is_absent(model.pointer("/config/condition_dsp"))
    {
        return None;
    }
    let [stack] = model.pointer("/config/layers")?.as_array()?.as_slice() else {
        return None;
    };
    let number = |name: &str| Some(stack.get(name)?.as_u64()? as usize);
    let channels = number("channels")?;
    let width = number("bottleneck")?;
    let condition = number("condition_size")?;
    let kernels: Vec<usize> = stack
        .get("kernel_sizes")?
        .as_array()?
        .iter()
        .map(|kernel| Some(kernel.as_u64()? as usize))
        .collect::<Option<_>>()?;
    let options = stack.as_object()?;
    let extra = |(name, option): (&String, &Value)| {
        name != "layer1x1" && option.get("active").is_some_and(|active| active != false)
    };
    if options.iter().any(extra) || number("input_size")? != 1 {
        return None;
    }
    let head = stack.get("head")?;
    let head_size = head.get("kernel_size")?.as_u64()? as usize
        * width
        * head.get("out_channels")?.as_u64()? as usize;
    // Its bias, then the scale of the output.
    let tail = head_size + usize::from(head.get("bias")?.as_bool()?) + 1;
    let size = |kernels: &[usize]| {
        let one = |kernel: &usize| {
            width * channels * kernel + width + width * condition + channels * width + channels
        };
        channels + kernels.iter().map(one).sum::<usize>()
    };
    let weights = model.get("weights")?.as_array()?.len();
    // Groups, gating or anything else would make it another number.
    if weights != size(&kernels) + tail || layers == 0 || layers > kernels.len() {
        return None;
    }
    let (kept, all) = (size(&kernels[..layers]), kernels.len());
    model
        .get_mut("weights")?
        .as_array_mut()?
        .drain(kept..weights - tail);
    for option in model
        .pointer_mut("/config/layers/0")?
        .as_object_mut()?
        .values_mut()
    {
        if let Some(list) = option.as_array_mut().filter(|list| list.len() == all) {
            list.truncate(layers);
        }
    }
    Some(all)
}

fn is_absent(value: Option<&Value>) -> bool {
    value.is_none_or(Value::is_null)
}

#[cfg(test)]
mod tests {
    use super::*;

    use neural_amp_modeler_rs::models::NamModel;

    fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/models")
            .join(name)
    }

    fn loaded(path: &Path, layers: u8) -> (Box<StaticModel>, u8) {
        let system = SystemSnapshot::capture();
        let layered = load(path, &system, layers, PrewarmPolicy::Default).expect("model");
        let mut model = layered.pair.model_l.expect("mono");
        limit(&mut model, layers);
        (model, layered.total)
    }

    fn input() -> Vec<f32> {
        (0..12_000)
            .map(|n| 0.2 * (n as f32 * 0.05).sin() + 0.05 * (n as f32 * 0.61).sin())
            .collect()
    }

    fn play(model: &mut StaticModel) -> Vec<f32> {
        let input = input();
        let mut output = vec![0.0; input.len()];
        for (input, output) in input.chunks(64).zip(output.chunks_mut(64)) {
            model.process(input, output);
        }
        output
    }

    /// The arithmetic of an A2, written down without looking at speed: what the
    /// first layers of the largest size of the file give.
    fn by_hand(path: &Path, layers: usize) -> Vec<f64> {
        let file: Value =
            serde_json::from_slice(&std::fs::read(path).expect("file")).expect("JSON");
        let sizes = file["config"]["submodels"].as_array().expect("sizes");
        let model = &sizes.last().expect("a size")["model"];
        let stack = &model["config"]["layers"][0];
        let number = |value: &Value| value.as_u64().expect("a number") as usize;
        let channels = number(&stack["channels"]);
        let input: Vec<f64> = input().iter().map(|x| f64::from(*x)).collect();
        let mut weights = model["weights"].as_array().expect("weights").iter();
        let mut take = |count: usize| -> Vec<f64> {
            let weights = weights.by_ref().take(count);
            weights
                .map(|w| f64::from(w.as_f64().expect("a weight") as f32))
                .collect()
        };
        let convolve = |signal: &[Vec<f64>], weights: &[f64], kernel: usize, dilation: usize| {
            let row = signal.len() * kernel;
            let one = |weights: &[f64], n: usize| -> f64 {
                let mut sum = 0.0;
                for (channel, weights) in signal.iter().zip(weights.chunks(kernel)) {
                    for (tap, weight) in weights.iter().enumerate() {
                        let back = dilation * (kernel - 1 - tap);
                        sum += if n >= back {
                            weight * channel[n - back]
                        } else {
                            0.0
                        };
                    }
                }
                sum
            };
            let frames = signal[0].len();
            weights
                .chunks(row)
                .map(|weights| (0..frames).map(|n| one(weights, n)).collect())
                .collect::<Vec<Vec<f64>>>()
        };
        let mut through = convolve(std::slice::from_ref(&input), &take(channels), 1, 1);
        let mut sum = vec![vec![0.0; input.len()]; channels];
        let kernels = stack["kernel_sizes"].as_array().expect("kernels");
        let dilations = stack["dilations"].as_array().expect("dilations");
        for (index, (kernel, dilation)) in kernels.iter().zip(dilations).enumerate() {
            let kernel = number(kernel);
            let taps = take(channels * channels * kernel);
            let (bias, mixin) = (take(channels), take(channels));
            let (back, back_bias) = (take(channels * channels), take(channels));
            if index >= layers {
                continue;
            }
            let mut out = convolve(&through, &taps, kernel, number(dilation));
            for (channel, out) in out.iter_mut().enumerate() {
                for (n, out) in out.iter_mut().enumerate() {
                    *out += bias[channel] + mixin[channel] * input[n];
                    *out *= if *out > 0.0 { 1.0 } else { 0.01 };
                    sum[channel][n] += *out;
                }
            }
            let added = convolve(&out, &back, 1, 1);
            for (channel, through) in through.iter_mut().enumerate() {
                for (n, through) in through.iter_mut().enumerate() {
                    *through += added[channel][n] + back_bias[channel];
                }
            }
        }
        let kernel = number(&stack["head"]["kernel_size"]);
        let head = convolve(&sum, &take(channels * kernel), kernel, 1);
        let (bias, scale) = (take(1)[0], take(1)[0]);
        head[0].iter().map(|x| scale * (x + bias)).collect()
    }

    fn error_db(played: &[f32], expected: &[f64]) -> f64 {
        let both = || played.iter().zip(expected).skip(8_000);
        let error: f64 = both().map(|(a, b)| (f64::from(*a) - b).powi(2)).sum();
        10.0 * (error / both().map(|(_, b)| b * b).sum::<f64>()).log10()
    }

    #[test]
    fn an_a2_plays_its_first_layers() {
        let path = fixture("a2.nam");
        for layers in [1, 10, 22, 23] {
            let (mut model, total) = loaded(&path, layers);
            assert_eq!(total, 23);
            let error = error_db(&play(&mut model), &by_hand(&path, layers.into()));
            assert!(error < -100.0, "{layers} layers: {error:.0} dB");
        }
    }

    #[test]
    fn a_namb_file_is_cut_like_the_model_it_comes_from() {
        let folder = std::env::temp_dir().join(format!("nam-tui-layers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).expect("folder");
        let copy = folder.join("a2.nam");
        std::fs::copy(fixture("a2.nam"), &copy).expect("copy");
        let namb =
            crate::nam::convert::to_namb(&copy, crate::nam::convert::WeightsLayout::Original)
                .expect("converted")
                .path;
        assert_eq!(play(&mut loaded(&copy, 9).0), play(&mut loaded(&namb, 9).0));
        std::fs::remove_dir_all(folder).expect("cleanup");
    }

    #[test]
    fn only_a_wavenet_plays_fewer_layers() {
        for (name, count) in [
            ("wavenet_small.nam", 2),
            ("slimmable_wavenet.nam", 2),
            ("lstm_small.nam", 0),
            ("linear.nam", 0),
        ] {
            let path = fixture(name);
            let (mut whole, total) = loaded(&path, 0);
            assert_eq!(total, count, "{name}");
            let whole = play(&mut whole);
            assert_eq!(
                play(&mut loaded(&path, 200).0),
                whole,
                "{name}: more than all"
            );
            assert_eq!(play(&mut loaded(&path, 1).0) != whole, count != 0, "{name}");
        }
    }

    /// The engine says 23 for every A2 that is not of a usual size.
    #[test]
    fn an_a2_of_another_depth_counts_its_own_layers() {
        let path = std::env::temp_dir().join(format!("nam-tui-depth-{}.nam", std::process::id()));
        let (ten, _) = cut_file(&fixture("a2.nam"), 10).expect("cut");
        std::fs::write(&path, ten).expect("file");
        for (layers, total) in [(0, 10), (4, 10), (10, 10), (22, 10)] {
            assert_eq!(loaded(&path, layers).1, total, "{layers}");
        }
        assert_eq!(
            play(&mut loaded(&path, 4).0),
            play(&mut loaded(&fixture("a2.nam"), 4).0)
        );

        // Two sizes of different depths: neither is cut.
        let mut file: Value =
            serde_json::from_slice(&std::fs::read(&path).expect("file")).expect("JSON");
        cut(&mut file["config"]["submodels"][0]["model"], 6).expect("cut");
        std::fs::write(&path, serde_json::to_vec(&file).expect("JSON")).expect("file");
        assert!(cut_file(&path, 4).is_none());
        std::fs::remove_file(&path).expect("cleanup");
    }

    /// Any network that is not an A2 as the trainer exports it stays whole.
    #[test]
    fn a_file_that_is_not_what_it_seems_is_not_cut() {
        let file: Value =
            serde_json::from_slice(&std::fs::read(fixture("a2.nam")).expect("file")).expect("JSON");
        let network = file["config"]["submodels"][0]["model"].clone();
        assert_eq!(cut(&mut network.clone(), 5), Some(23));
        assert_eq!(cut(&mut network.clone(), 23), Some(23));
        for layers in [0, 24] {
            assert!(cut(&mut network.clone(), layers).is_none());
        }
        let refused = |change: &dyn Fn(&mut Value)| {
            let mut network = network.clone();
            change(&mut network);
            cut(&mut network, 5).is_none()
        };
        assert!(refused(&|n| n["architecture"] = "LSTM".into()));
        assert!(refused(&|n| n["config"]["condition_dsp"] = 1.into()));
        assert!(refused(
            &|n| n["config"]["layers"][0]["head1x1"]["active"] = true.into()
        ));
        assert!(refused(
            &|n| n["config"]["layers"][0]["conv_pre_film"]["active"] = true.into()
        ));
        assert!(refused(
            &|n| n["config"]["layers"][0]["input_size"] = 2.into()
        ));
        assert!(refused(&|n| {
            n["weights"].as_array_mut().expect("weights").pop();
        }));
    }
}
