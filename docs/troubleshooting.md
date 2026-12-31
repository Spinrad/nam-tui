# Troubleshooting

Start with `nam-tui --check --device <CARD>`: several of the cases below show up
there first. From the extracted archive, type `./nam-tui` instead of `nam-tui`,
in that folder. Replace `<CARD>` with your card's name, the one in brackets in
the output of `nam-tui --list-devices`. Something sounds wrong rather than
broken? Look at the [known issues](#known-issues) first.

**No sound, and no error**: the sound comes out of the interface, so plug your
headphones or speakers into it, not into the computer. Then check its gain and
output knobs, and the input channel: `ch0` (or `channel 0`) in the header is the
first input, `ch1` the second (`Channel`, on the Audio page). Without a model
loaded, the input meter stays at zero even when the guitar is heard.

**`Device or resource busy`**: another program holds the card, often PipeWire or
PulseAudio. `--check --device <CARD>` names it. Stop it, then start nam-tui
again, or use a dedicated interface; nam-tui only opens hardware PCMs. PipeWire
restarts on demand, so stop its sockets too:

```sh
systemctl --user stop pipewire.socket pipewire-pulse.socket \
  pipewire.service pipewire-pulse.service wireplumber.service
# afterwards: systemctl --user start pipewire.socket pipewire-pulse.socket
```

**`ALSA error during "sample rate": Invalid argument`**, right after another
audio device appeared (a Bluetooth adapter, an HDMI screen…): the card numbers
moved and nam-tui opened another card. Quit, then start nam-tui with the card
name, for example `--device U192k` (see `--list-devices`): once the card has
run, it is saved by name. After a failed start, the Audio page cannot switch
cards. The same error appears when the card cannot run at 48 kHz. When a card
cannot be opened, the log (`l`) lists the cards that can play and record.

**The card stops opening although no other program holds it**: look at the
kernel's log with `journalctl -k`. Lines such as `cannot set freq 48000` with
`err -71` mean that the card no longer answers over USB. Unplug it, wait a few
seconds and plug it back in.

**Real-time priority or memory locking refused**: set up the
[permissions](install.md#real-time-permissions), then check with `nam-tui
--check`. In the meantime nam-tui runs with normal scheduling, with a higher
risk of xruns.

**`failed: PM QoS`** on the Audio page: `run.sh` asks the CPU not to sleep
deeply, which needs one more [permission](install.md#real-time-permissions), the
udev rule. nam-tui runs without it.

**`Memory not locked: the memlock limit is …`** in the log (`l`): set `memlock`
to `unlimited` (see the [permissions](install.md#real-time-permissions)).
nam-tui runs fine without it, with a higher risk of page faults on the audio
thread.

**Kernel older than 6.3**: NeuralAmpModeler-rs needs `memfd_create` with
`MFD_NOEXEC_SEAL`. Update the kernel.

**CPU without AVX2 or FMA**: `run.sh` stops with a message. Started directly,
the binary may fail with `Illegal instruction`. There is no generic build.

**`GLIBC_2.xx not found`**: the system's glibc is too old for the release
binary. Only glibc 2.39 is tested; build from source on older systems.

**`libasound.so.2: cannot open shared object file`**: install `libasound2t64`
(Ubuntu, Debian) or `alsa-lib` (Fedora).

**Xruns**: they happen, *c'est la vie*. Let
[`--find-settings`](measure.md#find-the-period) choose the period, or increase
`--buffer` or `--periods`, then look at the System page or `--check`: preemption
model, CPU governor, interrupts and CPU isolation are the usual suspects.
Blaming the bots is also popular, and occasionally correct. The xrun counters
are shown in the interface and in the `--metrics-json` snapshot.

**`DSP` several times higher than usual**, with the same model and settings: the
CPU may be running far below its normal speed. While nam-tui plays, look at the
speed of each CPU:

```sh
grep MHz /proc/cpuinfo
```

An idle CPU slows down, and that is normal; the one that runs the audio (`CPU`,
on the Audio page) should not stay at a few hundred MHz. Laptops do this to
protect themselves from heat or from a weak power supply, and neither nam-tui
nor the governor can overrule it: check the charger and the cooling, and do not
trust a measurement made in that state. [An
example](results.md#when-the-cpu-gives-up).

**Anything else**: open an [issue](https://github.com/Spinrad/nam-tui/issues)
with the output of `nam-tui --check` and `nam-tui --version`.

## Known issues

They are in 0.3.0 and in the 0.4.0 pre-releases, until the one named. Version
0.4 will fix them; there is no 0.3.1 planned.

**The cabinet clips the output**, until 0.4.0-dev.3, and after it with settings
or presets saved before. Normalize, on the Cabinet page, is on `PEAK` (`ON` in
0.3.0): it brings the highest sample of the IR to 1. The sound can come out more
than 10 dB louder than without a cabinet, and a loud amp then clips: `Clip`
counts up. Set Normalize to `LOUDNESS (NAM-TUI)`, the default of a new installation since
0.4.0-dev.4. A preset brings its own back: load it, choose `LOUDNESS (NAM-TUI)`,
then save it again. 0.3.0 only has `PEAK`: turn Output down until the clipping
stops.

**An old preset changes the Interface level**, until 0.4.0-dev.3. Presets keep
it, so one saved before you set yours brings the old value back, often 12 dBu,
and the amp gets more or less gain than you expect. After loading a preset, look
at Interface level on the Amp page. If it is wrong, set it and save the preset
again.

**2× and 4× oversampling change the tone**, until 0.4.0-dev.3. They remove some
aliasing, but the model runs faster than it was trained to, and its whole
response moves up by one octave at 2×, two at 4×. If you want the tone of the
capture, leave Oversampling off.

**`Lat` counts one block too many**, until 0.4.0-dev.3: 0.7 ms at 32 frames, 2.7
ms at 128. No version counts the converters and the USB transfer, so `Lat` reads
lower than the real latency. [`--measure-latency`](measure.md#measure-the-latency)
gives that one.

**Settings can be lost**, until 0.4.0-dev.4. nam-tui only saves them when you
quit with `q`: closing its window or shutting the machine down loses what you
changed. And a `settings.json` that it cannot read, after a mistake in it, is
replaced by the defaults when you quit: keep a copy before you edit it.

**A preset can be forgotten**, until 0.4.0-dev.4. If you load one while a model
is still loading, its settings apply but its model does not come, and nam-tui
does not say so. Load the preset again.
