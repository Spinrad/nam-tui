#!/usr/bin/env python3
"""Rebuild the sounds and figures of the page from models and a recording.

Usage: tools/build.py AMPS.json guitar_di.wav OUTPUT_DIR

Needs Python 3 with numpy, and ffmpeg. AMPS.json lists the amps:
[{"id": "fender", "a2": "deluxe-a2.nam", "a1": "deluxe.nam"}, ...]; "a1" is
optional. Every "a2" must be a WaveNet A2 file with both sizes, every "a1" a
standard WaveNet A1 model, and the recording must be mono, 48 kHz, 24-bit.

The guitar parts are the loudest three seconds of the recording, its last chord,
and a pure note that swells and dies. For each amp, part and volume, writes one MP3 with the 23 layers
of the A2, the guitar, the whole A2 and its lite size, one with the 20 layers of
the A1, the guitar and the whole A1, and one JSON with what moves on the page. data.json holds the figures that do not depend on time.
"""
import base64
import json
import subprocess
import sys
from pathlib import Path

import numpy as np

RATE = 48_000
A2_KERNELS = [6] * 14 + [15, 15] + [6] * 7
A2_DILATIONS = [1, 3, 7, 17, 41, 101, 239] * 2 + [1, 13] + [1, 3, 7, 17, 41, 101, 239]
A2_SIZES = {12_146: 8, 1_871: 3}  # weights: channels
A1_BLOCKS = ((1, 16, 8, False), (16, 8, 1, True))  # inputs, channels, outputs, bias
A1_WEIGHTS = 13_802
HALF_SLOPE = 0.8814  # beyond this input, tanh has less than half of its slope
WARM_UP = 15_000  # longer than the memory of the models, 6,347 samples at most
CLIP = 3 * RATE
FRAME = RATE // 50  # the lights change 50 times a second
LEVELS = [0, -12, -24]  # guitar volume, in dB
RINGING = 122 * RATE // 10  # where the last chord of the recording rings out
NOTE = 200  # samples in one period of the pure note: 240 Hz
LOUDNESS = range(10, -47, -2)  # the pure note is drawn at these levels, in dB
WINDOW, STEP = 80, 6  # the inside of a layer: 80 points, 10 ms, in each frame
BANDS = np.geomspace(60, 18_000, 97)


def read_wav(path):
    data = Path(path).read_bytes()
    fmt = data.index(b"fmt ") + 8
    channels = int.from_bytes(data[fmt + 2 : fmt + 4], "little")
    rate = int.from_bytes(data[fmt + 4 : fmt + 8], "little")
    bits = int.from_bytes(data[fmt + 14 : fmt + 16], "little")
    if (channels, rate, bits) != (1, RATE, 24):
        sys.exit(f"{path}: expected mono, 48 kHz, 24-bit")
    start = data.index(b"data")
    size = int.from_bytes(data[start + 4 : start + 8], "little")
    raw = np.frombuffer(data[start + 8 : start + 8 + size], "u1").reshape(-1, 3)
    raw = raw.astype(np.int32)
    return ((raw[:, 0] | raw[:, 1] << 8 | raw[:, 2] << 16) << 8 >> 8) / 2**23


def read_a2(path, lite=False):
    model = json.loads(Path(path).read_text())
    model = model["config"]["submodels"][0 if lite else -1]["model"]
    weights = np.array(model["weights"])
    if A2_SIZES.get(len(weights)) != (3 if lite else 8):
        sys.exit(f"{path}: not an A2 model with both sizes")
    return weights


def read_a1(path):
    weights = np.array(json.loads(Path(path).read_text())["weights"])
    if len(weights) != A1_WEIGHTS:
        sys.exit(f"{path}: not a standard A1 model")
    return weights


def reader(weights):
    at = 0

    def take(*shape):
        nonlocal at
        at += int(np.prod(shape))
        return weights[at - int(np.prod(shape)) : at].reshape(shape)

    return take


def convolve(x, kernel, bias, dilation):
    """Dilated causal convolution; the last tap is the current sample."""
    taps = kernel.shape[2]
    y = np.repeat(bias[:, None], x.shape[1], 1)
    for tap in range(taps):
        lag = (taps - 1 - tap) * dilation
        past = np.zeros_like(x)
        past[:, lag:] = x[:, : x.shape[1] - lag]
        y += kernel[:, :, tap] @ past
    return y


def play(weights, x, frozen=None, probe=None):
    """Return what each layer sends to the output, the output, and for each
    layer which samples of its channels are past the bend. A frozen layer is
    held at its average. A probe is a layer, a channel and a dict: it receives
    this channel as it enters the layer, before the bend, and as it leaves."""
    return (play_a1 if len(weights) == A1_WEIGHTS else play_a2)(weights, x, frozen, probe)


def note_inside(probe, layer, **signals):
    if probe and probe[0] == layer:
        probe[2].update({name: signal[probe[1]] for name, signal in signals.items()})


def play_a2(weights, x, frozen, probe):
    channels, take = A2_SIZES[len(weights)], reader(weights)
    signal, sent, past_bend = take(channels, 1) * x, [], []
    for layer, (taps, dilation) in enumerate(zip(A2_KERNELS, A2_DILATIONS)):
        kernel, bias, guitar = take(channels, channels, taps), take(channels), take(channels, 1)
        remix, remix_bias = take(channels, channels), take(channels, 1)
        before = convolve(signal, kernel, bias, dilation) + guitar * x
        after = np.where(before > 0, before, 0.01 * before)
        if layer == frozen:
            after = np.repeat(after.mean(1)[:, None], after.shape[1], 1)
        past_bend.append(before < 0)
        sent.append(after)
        entered, signal = signal, signal + remix @ after + remix_bias
        note_inside(probe, layer, h=entered, a=before, next=signal)
    head, head_bias, scale = take(1, channels, 16), take(1), take(1)[0]
    parts = np.array([convolve(s, head, np.zeros(1), 1)[0] * scale for s in sent])
    return parts, parts.sum(0) + head_bias[0] * scale, past_bend


def play_a1(weights, x, frozen, probe):
    take, signal, sent, past_bend = reader(weights), x[None], [], []
    for inputs, channels, outputs, biased in A1_BLOCKS:
        signal = take(channels, inputs) @ signal
        block = []
        for step in range(10):
            kernel, bias, guitar = take(channels, channels, 3), take(channels), take(channels, 1)
            remix, remix_bias = take(channels, channels), take(channels, 1)
            before = convolve(signal, kernel, bias, 2**step) + guitar * x
            after = np.tanh(before)
            if len(past_bend) == frozen:
                after = np.repeat(after.mean(1)[:, None], after.shape[1], 1)
            past_bend.append(np.abs(before) > HALF_SLOPE)
            block.append(after)
            entered, signal = signal, signal + remix @ after + remix_bias
            note_inside(probe, len(past_bend) - 1, h=entered, a=before, next=signal)
        head = take(outputs, channels)
        sent = [head @ s for s in sent + block]
        offset = take(outputs, 1) if biased else 0.0
    scale = take(1)[0]
    parts = np.array([s[0] * scale for s in sent])
    return parts, parts.sum(0) + float(np.squeeze(offset)) * scale, past_bend


def bending(past_bend, smooth):
    """How much each channel bends the sound in each frame, from 0 to 9. For
    LeakyReLU, 9 is half of the time on each side; for tanh, always beyond half
    of the slope. Then the channels that bend at least 2% of the time."""
    lights, counts = [], []
    for layer in past_bend:
        share = layer[:, WARM_UP:].reshape(len(layer), -1, FRAME).mean(2)
        whole = layer[:, WARM_UP:].mean(1)
        lights.append(share * 9 if smooth else np.minimum(share, 1 - share) * 18)
        counts.append(int(((whole > 0.02) & (smooth | (whole < 0.98))).sum()))
    frames = np.round(np.concatenate(lights)).astype(int).T
    return ["".join(map(str, frame)) for frame in frames], counts


def spectrum(signal):
    power = np.zeros(4097)
    for start in range(0, len(signal) - 8192, 4096):
        power += np.abs(np.fft.rfft(signal[start : start + 8192] * np.blackman(8192))) ** 2
    at = np.clip((BANDS / RATE * 8192).round().astype(int), 1, 4096)
    bands = np.array([power[a : max(b, a + 1)].max() for a, b in zip(at, at[1:])])
    return [int(v) for v in np.maximum(-90, 10 * np.log10(bands / bands.max() + 1e-12)).round()]


def curve(signal, step):
    points = signal[: len(signal) // step * step].reshape(-1, step).mean(1)
    return [int(v) for v in np.round(points / np.abs(points).max() * 99)]


def pure_note(weights, peak):
    """The amp on a sine: one period, and its first ten harmonics in dB, the
    strongest one at 0."""
    sine = np.sin(2 * np.pi * np.arange(WARM_UP + RATE // 4) / NOTE)
    out = play(weights, peak * sine)[1][WARM_UP:]
    out -= out.mean()
    every = len(out) // NOTE
    level = np.abs(np.fft.rfft(out))[every::every][:10]
    return {"out": curve(out[:NOTE], 2),
            "harmonics": [round(float(v)) for v in np.maximum(-90, 20 * np.log10(level / level.max() + 1e-6))]}


def swell(peak):
    """A pure note that rises from -40 dB to its peak in 1.6 s, then dies."""
    shape = np.interp(np.arange(CLIP), [0, 1.6 * RATE, 2 * RATE, CLIP], [-40, 0, 0, -40])
    level = np.concatenate([np.full(WARM_UP, -40.0), shape])
    return peak * 10 ** (level / 20) * np.sin(2 * np.pi * np.arange(len(level)) / NOTE)


def choose_probe(loud, quiet, smooth):
    """The channel that shows best what the volume does: it bends the loud
    guitar and not the quiet one. Taken in the middle of the network."""
    best = (-1.0, 0, 0)
    for layer in range(len(loud) // 4, 3 * len(loud) // 4):
        for channel in range(len(loud[layer])):
            before, after = (b[layer][channel, WARM_UP:].mean() for b in (loud, quiet))
            if not smooth:
                before, after = min(before, 1 - before), min(after, 1 - after)
            best = max(best, (min(before, 0.5) - 2 * after, layer, channel))
    return best[1:]


def frames(signal, starts):
    """One window per frame, one byte per point, with the range they cover."""
    points = np.array([signal[s : s + WINDOW * STEP : STEP] for s in starts])
    low, high = float(points.min()), float(max(points.max(), points.min() + 1e-6))
    data = np.round((points - low) / (high - low) * 255).astype("u1").tobytes()
    return {"low": round(low, 5), "high": round(high, 5), "data": base64.b64encode(data).decode()}


def triggers(x):
    """Where each frame starts: at the first rising zero of the guitar, so that
    the curves stand still."""
    starts = []
    for frame in range(CLIP // FRAME):
        at = min(WARM_UP + frame * FRAME, len(x) - WINDOW * STEP - 600)
        rising = np.flatnonzero((x[at : at + 590] < 0) & (x[at + 1 : at + 591] >= 0))
        starts.append(at + int(rising[0]) + 1 if len(rising) else at)
    return starts


def loudness(x, reference):
    """RMS level around each frame, in dB against the riff at full volume."""
    power = [np.mean(x[WARM_UP + n * FRAME - FRAME // 2 : WARM_UP + n * FRAME + FRAME * 3 // 2] ** 2)
             for n in range(CLIP // FRAME)]
    return [round(float(v), 1) for v in np.maximum(-60, 10 * np.log10(np.array(power) / reference**2 + 1e-9))]


def main():
    if len(sys.argv) != 4:
        sys.exit(__doc__)
    setup = json.loads(Path(sys.argv[1]).read_text())
    folder, guitar, out = Path(sys.argv[1]).parent, read_wav(sys.argv[2]), Path(sys.argv[3])
    out.mkdir(parents=True, exist_ok=True)
    energy = np.convolve(guitar**2, np.ones(CLIP), "valid")
    parts_at = {"riff": max(int(energy.argmax()), WARM_UP), "chord": RINGING}
    fade = np.ones(CLIP)
    fade[:480], fade[-2400:] = np.linspace(0, 1, 480), np.linspace(1, 0, 2400)

    def clip(signal):
        signal = signal[..., WARM_UP:]
        return signal - signal.mean(-1, keepdims=True)

    usual = clip(guitar[parts_at["riff"] - WARM_UP : parts_at["riff"] + CLIP]).std()
    dry = {part: guitar[start - WARM_UP : start + CLIP] for part, start in parts_at.items()}
    dry["note"] = swell(usual * 2**0.5)

    data = {}
    for amp in setup:
        nets = {"a2": read_a2(folder / amp["a2"]), "lite": read_a2(folder / amp["a2"], lite=True)}
        if "a1" in amp:
            nets["a1"] = read_a1(folder / amp["a1"])
        facts, reference = {"nets": {n: {} for n in nets}, "settings": {}}, None
        probes = {}
        for net, weights in nets.items():
            loud, quiet = (play(weights, dry["riff"] * 10 ** (v / 20))[2] for v in (LEVELS[0], LEVELS[-1]))
            probes[net] = choose_probe(loud, quiet, net == "a1")
        facts["probe"] = {}
        for part, guitar_part in dry.items():
            for n, volume in enumerate(LEVELS):
                x = guitar_part * 10 ** (volume / 20)
                name, clips = f"{part}{n}", {}
                moving = {"lights": {}, "scope": {}, "spectrum": {}, "inside": {}}
                starts = triggers(x)
                moving["inside"]["x"] = frames(x, starts)
                moving["loud"] = loudness(x, usual)
                setting = {"nets": {}}
                for net, weights in nets.items():
                    inside = {}
                    parts, sound, past_bend = play(weights, x, probe=(*probes[net], inside))
                    parts, sound = clip(parts), clip(sound)
                    moving["inside"][net] = {k: frames(v, starts) for k, v in inside.items()}
                    if name == "riff0":  # the scale of the drawing, for every volume
                        facts["probe"][net] = {
                            "layer": probes[net][0] + 1, "channel": probes[net][1] + 1,
                            "x": [moving["inside"]["x"][e] for e in ("low", "high")],
                            **{k: [v["low"], v["high"]] for k, v in moving["inside"][net].items()}}
                    if reference is None:
                        reference = sound.std()
                    lights, counts = bending(past_bend, net == "a1")
                    moving["lights"][net] = lights
                    moving["spectrum"][net] = spectrum(sound)
                    moving["scope"][net] = curve(sound[RATE : RATE + 960], 4)
                    setting["nets"][net] = {
                        "db": round(20 * float(np.log10(sound.std() / reference)), 2),
                        "share": [round(100 * float(v), 1) for v in parts.std(1) / parts.std(1).sum()],
                        "bend": counts,
                    }
                    if net == "lite":
                        clips["a2"].append(sound)
                        continue
                    clips[net] = [*parts, clip(x), sound]
                    together = np.cov(parts, bias=True) / reference**2
                    setting["nets"][net]["together"] = [[float(f"{v:.3g}") for v in row[: i + 1]]
                                                        for i, row in enumerate(together)]
                moving["spectrum"]["guitar"] = spectrum(clip(x))
                moving["scope"]["guitar"] = curve(clip(x)[RATE : RATE + 960], 4)
                moving["overview"] = [int(v) for v in np.round(
                    np.abs(clip(x)).reshape(300, -1).max(1) / np.abs(clip(x)).max() * 99)]
                moving["past"] = curve(x[WARM_UP + RATE - 6720 : WARM_UP + RATE], 12)
                for net, signals in clips.items():
                    sound, stored = [], []
                    for signal in signals:
                        louder = signal * 0.09 / signal.std()
                        trim = min(1.0, 0.97 / np.abs(louder).max())
                        sound.append(louder * trim * fade)
                        stored.append([round(20 * float(np.log10(signal.std() / reference)), 2),
                                       round(float(trim), 3)])
                    setting["nets"][net]["stored"] = stored
                    target = out / f"{amp['id']}-{name}{'-a1' if net == 'a1' else ''}.mp3"
                    subprocess.run(
                        ["ffmpeg", "-v", "error", "-y", "-f", "f32le", "-ar", str(RATE), "-ac", "1",
                         "-i", "-", "-b:a", "56k", str(target)],
                        input=np.concatenate(sound).astype("<f4").tobytes(), check=True)
                (out / f"{amp['id']}-{name}.json").write_text(
                    json.dumps(moving, separators=(",", ":")) + "\n")
                facts["settings"][name] = setting

        x = dry["riff"]
        frequency = np.fft.rfftfreq(CLIP, 1 / RATE)
        facts["frozen"], facts["centre"] = {}, {}
        for net in clips:  # the networks whose layers can be heard one by one
            parts, sound, _ = play(nets[net], x)
            sound = clip(sound)
            change = [(clip(play(nets[net], x, n)[1]) - sound).std() / sound.std() for n in range(len(parts))]
            facts["frozen"][net] = [round(100 * float(v)) for v in change]
            power = np.abs(np.fft.rfft(clip(parts))) ** 2
            facts["centre"][net] = [int(round(float(v), -1))
                                    for v in (power * frequency).sum(1) / power.sum(1)]
        for net, weights in nets.items():
            facts["nets"][net] = [pure_note(weights, usual * 2**0.5 * 10 ** (v / 20)) for v in LOUDNESS]
        data[amp["id"]] = facts
        print(amp["id"], {s: {n: round(float(np.mean(v["bend"])), 1) for n, v in f["nets"].items()}
                          for s, f in facts["settings"].items()}, "frozen", facts["frozen"],
              "centre", facts["centre"], flush=True)
    (out / "data.json").write_text(json.dumps(data, separators=(",", ":")) + "\n")


if __name__ == "__main__":
    main()
