# Inside a model

[In short](#in-short) · [What it computes](#what-it-computes) ·
[One layer](#one-layer) · [The 23 layers](#the-23-layers) ·
[Taking layers away](#taking-layers-away) · [While you play](#while-you-play) ·
[How this was measured](#how-this-was-measured)

What happens between the guitar and the amp when nam-tui plays a WaveNet A2
model, a recent kind of Neural Amp Modeler capture. We took a real one apart,
played guitar through it, and looked at what comes out of each layer.

**[Look and listen inside an amp model](https://spinrad.github.io/nam-tui/listen/)**:
the same tour as an interactive page, with sound, three other amps, the older A1
network, and every layer on its own track.

## In short

- The model is a chain of 23 layers. Each one mixes the signal with its own
  recent past, bends it a little, and passes it on.
- Every layer also sends a copy of its result to the output. The sound of the
  amp is the sum of those 23 copies.
- In the model we opened, the last seven layers make 78% of the levels that go
  into that sum. The first seven make about 1%, and without them the sound falls
  apart.

## What it computes

1. **Input.** Each sample of the guitar is multiplied by eight weights, which
   gives eight versions of the signal: the channels.
2. **Layers.** The channels go through 23 layers, one after the other.
3. **Output.** A last filter, 16 points long, turns the sum of what the layers
   sent into one signal.

That is the full size, with 8 channels and 12,146 weights. Many A2 files also
carry a lite size, with 3 channels, 1,871 weights and the same 23 layers; the
[model quality](options.md) setting chooses between them.

Nothing is learned while you play. The weights were found during training, by
comparing the model's output with a recording of the real amp, and they no
longer change. Playing is multiplications and additions, and one bend per layer.

## One layer

![One layer: the received signal goes through a convolution, the guitar is added, LeakyReLU bends the result, a copy goes to the output sum, and the rest is remixed and added to the received signal for the next layer](charts/a2-one-layer.svg)

- **Convolution.** Reads a few points of the past, 6 in most layers and 15 in
  two of them, and mixes the eight channels. The points are 1 to 239 samples
  apart, so some layers see the last 0.1 ms and others go back 25 ms.
- **Add the guitar.** Each layer gets the original signal again, so the deepest
  ones still know what you are playing.
- **LeakyReLU.** Keeps what is above zero and divides what is below by 100. It
  is the only step that is not plain arithmetic, so all the distortion comes from
  it.
- **Remix, then add.** The result is added to what the layer received. A layer
  corrects the signal; it does not replace it.

## The 23 layers

![For each of the 23 layers: how far back it reads, the signal it sends to the output, its share of the levels, and how many of its eight channels saturate](charts/a2-layers.svg)

- **Layers 1 to 7** go from 0.1 to 25 ms into the past and combine what they
  find. In this model, hardly any of their channels saturates; in a high-gain amp,
  most of them do. You would not hear what they send to the output.
- **Layers 8 to 14** read the same distances again, on a signal that is already
  prepared. Most of their channels saturate.
- **Layers 15 and 16** take 15 points at once instead of 6. From here on, what
  the layers send to the output counts.
- **Layers 17 to 23** cover the same distances a third time and make the sound.
  The last two make 42% of the levels between them.

A channel is counted as saturating when it keeps crossing zero, where LeakyReLU
bends. A channel that stays on one side is only scaled.

Each layer reads what the previous one made, which already holds some past. The
distances add up: the whole model hears the last 132 ms, and nothing older.

![The sum of the layers against the output of the model: almost flat after 7 layers, 22 dB too quiet after 14, 7 dB after 20, complete at 23](charts/a2-build-up.svg)

## Taking layers away

The share of a layer says how loud it is, not how much it matters. So we
froze whole groups of layers, each channel held at its average, and let the rest
of the model play:

| Frozen layers | Their share of the levels | Level of the sound without them |
|---|---|---|
| 1 to 7 | 1% | −13 dB |
| 8 to 14 | 9% | −10 dB |
| 15 and 16 | 13% | −7 dB |
| 17 to 23 | 78% | −14 dB |

The quiet layers at the start cost almost as much as the loud ones at the end:
everything after them depends on their work.

## While you play

With a period of 32 frames, this happens 1,500 times a second. The 32 samples
go through layer 1 together, then through layer 2, down to layer 23: about
390,000 multiplications per block, for a full-size A2. Each layer keeps its own
recent past in memory from one block to the next.

The model only reads the past: it never waits for the next samples, so all it
adds is computing time. How much is in the [measured
results](results.md#where-the-time-goes), and what surrounds the model in the
[architecture](architecture.md).

The input gain changes the tone because it moves the signal along the bend of
each layer. The output gain comes after all of them: it only changes the volume.

## How this was measured

- The model is `A2.nam`, from the
  [example models](https://github.com/sdatkinson/NeuralAmpModelerCore/tree/main/example_models)
  of NeuralAmpModelerCore, at full size, without an IR. It is not part of this
  repository.
- The guitar is our dry test recording, `tests/fixtures/audio/guitar_di.wav`.
  The figures cover its three loudest seconds, and the curves 30 ms of them.
- The layers were computed one by one, outside nam-tui, from the weights in the
  file. Their sum matches what `--render-wav --raw-model-gains` gives for the
  same model, with a difference 120 dB below the signal.
- The share of a layer is its RMS level divided by the total of the 23. Layers can
  reinforce or cancel each other, so it is not their exact part of the sound. The
  shares are rounded, so they add up to 101%.

**What this does not say.** Nobody gave the layers these jobs: training found
them, and we described what we measured. This is one model and one recording.
Another amp can share the work differently: in the 29 A2 captures of a free
[library](https://github.com/ElectricGuitarInnovationLab/Puke-Amp), the last seven
layers make 39 to 86% of the levels.
