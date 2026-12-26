# Troubleshooting

Start with `nam-tui --check`: several of the cases below show up there first.

**`Device or resource busy`**: another program holds the card, often PipeWire or
PulseAudio. `--check` names it. Stop it or use a dedicated interface; nam-tui
only opens hardware PCMs. PipeWire restarts on demand, so stop its sockets too:

```sh
systemctl --user stop pipewire.socket pipewire-pulse.socket \
  pipewire.service pipewire-pulse.service wireplumber.service
# afterwards: systemctl --user start pipewire.socket pipewire-pulse.socket
```

**`ALSA error during "sample rate": Invalid argument`**, right after another
audio device appeared (a Bluetooth adapter, an HDMI screen…): the card numbers
moved and nam-tui opened another card. Start it with the card name, for example
`--device U192k` (see `--list-devices`), or pick the interface on the Audio
page: it is then saved by name. The same error appears when the card cannot run
at 48 kHz. When a card cannot be opened, the log (`l`) lists the cards that can
play and record.

**The card stops opening although no other program holds it**: look at the
kernel's log with `journalctl -k`. Lines such as `cannot set freq 48000` with
`err -71` mean that the card no longer answers over USB. Unplug it, wait a few
seconds and plug it back in.

**Real-time priority or memory locking refused**: set up the
[permissions](install.md#real-time-permissions), then check with `nam-tui
--check`. `--no-rt` works in the meantime, for one session at a time.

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

**Anything else**: open an [issue](https://github.com/Spinrad/nam-tui/issues)
with the output of `nam-tui --check` and `nam-tui --version`.
