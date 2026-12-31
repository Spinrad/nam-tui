# Rendering a WAV file

`--render-wav` runs a WAV file through the chain of a session, block by block,
and writes what comes out. It opens no sound card, so it works without one, on
any machine that meets the [requirements](install.md#requirements). Use it to
try a model or a setting on a recording, or to reamp a DI track:

```sh
nam-tui --render-wav di.wav out.wav
nam-tui --render-wav di.wav out.wav --model amp.nam --ir cab.wav
nam-tui --render-wav di.wav out.wav --preset clean --period 64
```

Replace `di.wav`, `amp.nam` and `cab.wav` with your own files, and `clean` with
the name of a preset you saved on the Presets page.

No recording at hand? The tests use a short one,
[`guitar_di.wav`](https://github.com/Spinrad/nam-tui/blob/main/tests/fixtures/audio/guitar_di.wav):
15 seconds of dry electric guitar, under the same license as nam-tui. nam-tui
does not record: to get a DI track, record your guitar dry through your
interface in any recording program, at 48 kHz, or convert one you have, with
`sox di-44k.wav -r 48000 di.wav` or `ffmpeg -i di-44k.wav -ar 48000 di.wav`.

## What goes in

The input is a 48 kHz WAV file, in 16, 24 or 32-bit integer PCM or in 32-bit
float. nam-tui reads one channel: channels count from 0, up to 31, and the one
used is `--input-channel`, else the one of the preset or of the settings, 0 by
default. For a mono DI, give `--input-channel 0` if another channel is saved.
Other sample rates are refused rather than resampled: convert the file first,
with sox or ffmpeg for example. The output is a mono 32-bit float WAV with as
many frames as the input.

## Which settings apply

The settings come from `settings.json`, or from the preset given with
`--preset`, which replaces them; then `--model`, `--models-dir`, `--ir`,
`--period`, `--input-channel` and `--interface-dbu` override them. The model is
the one given with `--model`, else the preset's, else the saved one, else the
first one found in the model folders, in name order. Without `--ir`, the IR is
the preset's, or none if the preset has none; without a preset, the saved one.
It is used if the cabinet is on. Gains, gate, oversampling, resampler, warm-up,
quality and its lock, activations, bypass, and the normalization, the cuts and the engine
of the IR are those of the settings or of the preset. So are the [layers](usage.md#layers), unless `--layers` is given. The
interface level, the DC filter and the limiter are those of the settings, never
those of the preset. `--rate 48000` is accepted, as it changes nothing, and so is
`--engine-log`; any other option is refused, since it would have no effect, and
`settings.json` is never written.

## What comes out

The output is what a session with these settings would play, with two
differences: adaptive compute is off, because it depends on timing, and the
model and the cabinet are in place before the first block, so nothing fades in.
With the same input, settings and binary, on the same machine, two runs write
the same file, bit for bit.

The model's input calibration and output normalization are on or off as in the
settings or the preset; `--raw-model-gains` leaves both out. Samples beyond ±1.0
are counted in a warning, and clipped, as the sound card would clip them, unless
the limiter is on. The output is not shifted back: the latency of the chain
(resampler or oversampling, cabinet and limiter) delays it by the number of
frames the summary shows, and as many are lost at the end; add some silence at the end of the input to keep them. The
model's own delay is not counted.

## The summary

nam-tui ends with a summary, for example:

```text
render: 480000 frames (10.00 s), period 128, input channel 0
model: amp.nam
cabinet: cab.wav
model gains: input +1.5 dB, output -3.2 dB
latency: 64 frames, not compensated (the model's own delay is not counted)
output: out.wav, peak -6.3 dBFS, 0 clipped samples
```

That is: the length of the input and the settings used; the model and the IR
(`off` without one); the two model gains, each `off` when turned off, with
`(measured)` when nam-tui measured the loudness of the model; how late
the output is; and the peak of the output after clipping, with the number of
clipped samples. A peak of 0.0 dBFS with clipped samples means the output was
too loud: lower the Output setting of the Amp page. With the
[limiter](usage.md#dc-filter-and-limiter) of the settings on, that number is the
samples that were above 0 dBFS in front of it.
