# nam-tui

**Minimal TUI for nam-rs, straight to ALSA. Chasing latency.**

[![CI](https://github.com/Spinrad/nam-tui/actions/workflows/ci.yml/badge.svg)](https://github.com/Spinrad/nam-tui/actions/workflows/ci.yml)
[![License: BSD-3-Clause](https://img.shields.io/badge/license-BSD--3--Clause-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/Spinrad/nam-tui)](https://github.com/Spinrad/nam-tui/releases)

nam-tui plays [Neural Amp Modeler](https://github.com/sdatkinson/neural-amp-modeler)
models in a Linux terminal. It runs the
[NeuralAmpModeler-rs](https://github.com/fabiohl/NeuralAmpModeler-rs) engine on a
real-time thread and talks to the sound card directly through ALSA (`hw:`), with
no JACK, PipeWire or PulseAudio in between. The goal is a small, measurable
guitar processor that exposes the engine's options and the Linux real-time
settings around it.

nam-tui is a learning project: a way to understand real-time audio, Linux
scheduling, Neural Amp Modeler and Rust by building a guitar processor
that aims to be robust, clean and professional. A hobby taken
*beaucoup trop au sérieux*: curiosity, a guitar, and far more process than
any hobby needs. It is vibe-coded, but done properly: the agents do the
typing; the human does the shibari and bondage.

> **Status: experimental personal project.** It runs on real hardware (a
> Behringer UMC202HD). It works on our machines and may not work on
> yours. No warranty (see `LICENSE`). Independent project, not affiliated with
> Neural Amp Modeler or TONE3000.

## Screenshots

![nam-tui 0.3.0-dev, main screen](docs/screenshots/nam-tui_0.3.0-dev_01.png)

<details>
<summary>More screenshots</summary>

![Screenshot 2](docs/screenshots/nam-tui_0.3.0-dev_02.png)
![Screenshot 3](docs/screenshots/nam-tui_0.3.0-dev_03.png)
![Screenshot 4](docs/screenshots/nam-tui_0.3.0-dev_04.png)
![Screenshot 5](docs/screenshots/nam-tui_0.3.0-dev_05.png)
![Screenshot 6](docs/screenshots/nam-tui_0.3.0-dev_06.png)
![Screenshot 7](docs/screenshots/nam-tui_0.3.0-dev_07.png)

</details>

## Features

- Loads `.nam` and `.namb` models (WaveNet, LSTM, slimmable containers…).
  Models at other sample rates (8 kHz to 176.4 kHz) are resampled to the 48 kHz
  host rate.
- Optional 2× or 4× oversampling, and Standard or Fast activations.
- Cabinet IRs (`.wav`), with optional normalization and click-free replacement.
- Noise gate, smoothed input and output gains, 10 ms bypass crossfade.
- Adaptive quality for slimmable models, under a user ceiling, with a quality
  lock.
- Presets, and settings that persist between sessions.
- Real-time setup: SCHED_FIFO, locked memory, and optional hardening through
  nam-rs (audio core selection and pinning, PM QoS, transparent huge pages
  off).
- No allocation, lock or I/O on the audio path, checked by tests.
- Diagnostics and measurement: `--check`, `--list-devices`, per-stage timers
  with a JSON snapshot, and an offline benchmark that needs no sound card.

## Limitations

- Linux on x86_64 only, with an x86-64-v3 CPU (AVX2 and FMA).
- Linux kernel 6.3 or later.
- The host runs at 48 kHz, with a mono input.
- No automatic reconnection after unplugging a USB interface: restart nam-tui.
- No input/output calibration, musical noise gate or silence detection yet
  (see the [roadmap](docs/ROADMAP.md)).
- Tested on one interface so far (Behringer UMC202HD).

## Requirements

To run the release binary:

- Linux x86_64, kernel ≥ 6.3;
- an x86-64-v3 CPU (AVX2 and FMA);
- glibc 2.39 (tested; Ubuntu 24.04+, Debian 13+ and Fedora 40+ are expected to
  work);
- libasound (`libasound2t64` on Ubuntu 24.04 and Debian 13, `alsa-lib` on
  Fedora);
- a hardware ALSA device, and a user allowed to use real-time scheduling and to
  lock memory (see below).

Quick check:

```sh
uname -r                          # 6.3 or later
grep -o -m1 -w avx2 /proc/cpuinfo # prints avx2
ldd --version | head -1           # glibc version
ldconfig -p | grep libasound.so.2
```

### Real-time permissions

Add your user to the `audio` group, then allow real-time priority and memory
locking for that group, for example in `/etc/security/limits.d/audio.conf`:

```text
@audio - rtprio 95
@audio - memlock unlimited
```

Log out and back in, then check with `ulimit -r` and `ulimit -l`. Without these
permissions nam-tui still runs with `--no-rt`, with a higher risk of xruns.

## Install from a release

Download the archive and its `.sha256` file from the
[releases page](https://github.com/Spinrad/nam-tui/releases), then:

```sh
sha256sum -c nam-tui-X.Y.Z-linux-x86_64.tar.gz.sha256
tar -xzf nam-tui-X.Y.Z-linux-x86_64.tar.gz
cd nam-tui-X.Y.Z-linux-x86_64
./nam-tui --list-devices
./nam-tui --check --device hw:CARD=U192k,DEV=0
./run.sh --device hw:CARD=U192k,DEV=0
```

`run.sh` checks that the CPU supports AVX2 and FMA, runs `--check`, then starts
nam-tui with `--rt-hardening`. The archive also contains `SHA256SUMS` for every
file and a CycloneDX SBOM (`sbom.cdx.json`).

## Build from source

You also need Rust 1.99.1 (pinned in `rust-toolchain.toml`) and the ALSA
headers: `libasound2-dev` and `pkg-config` on Debian and Ubuntu, `alsa-lib-devel`
on Fedora.

```sh
scripts/env-check.sh     # checks the build environment
cargo build --release
./target/release/nam-tui --check
```

The x86-64-v3 target is set in `.cargo/config.toml`, as NeuralAmpModeler-rs
requires.

## Usage

1. Find your interface. Card names are stable across reboots and replugging,
   unlike card numbers:

   ```sh
   nam-tui --list-devices
   ```

   For a Behringer UMC202HD, use `hw:CARD=U192k,DEV=0`. The default device,
   `hw:0,0`, is often the built-in sound card.

2. Put your models in `~/.local/share/nam/models` and your IRs in
   `~/.local/share/nam/irs`, or add directories with `--models-dir` and
   `--ir-dir`.

3. Start nam-tui:

   ```sh
   nam-tui --device hw:CARD=U192k,DEV=0 --rt-hardening
   ```

Settings are saved in `~/.config/nam-tui/settings.json` and presets in
`~/.config/nam-tui/presets/` (or under `$XDG_CONFIG_HOME`).

## Interface

Rendered by a test with example values.

```text
┌───────────────────── nam-tui 0.2.1 "El Finlandés"  •  NAM guitar processor ──────────────────────┐
│ Amp  wavenet_small  [active]   NAM WaveNet / A1 small   Quality fixed                            │
│ ALSA   hw:CARD=U192k,DEV=0  48000 Hz  2ch S32_LE -> 2ch S32_LE  P128 B256 (2 p.)  ch0  linked    │
│ DSP 9.1%  p99 10.1%  max 270 µs  •  OS 4x  •  CAB on  •  lat 12.0 ms  •  xr 0/0                  │
│ Loader active  •  models 4/0  •  alloc 0/0  •  RT SCHED_FIFO 70  •  mlock ON                     │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
 Amp | DSP | Cabinet | Audio | Model | Presets                                                      
┌────────────── Signal ──────────────┐┌────────────────────── Settings — Amp ──────────────────────┐
│ █████████Input    -7.5 dB ████     ││ > Input        -6.0 dB                                     │
│ ████████Output    -8.6 dB ███      ││   Output       +3.0 dB                                     │
│ Clip 0/0  •  OS 4x  •  CAB on      ││   Quality      fixed                                       │
│ Lat 12.0 ms  •  P128 B256 (2 p.)   ││   Bypass       OFF                                         │
│ ┌ DSP load — 9.1% avg ───────────┐ ││                                                            │
│ │                                │ ││                                                            │
│ │                                │ ││                                                            │
│ │                                │ ││                                                            │
│ │                                │ ││                                                            │
│ │                                │ ││                                                            │
│ │                                │ ││                                                            │
│ │                                │ ││                                                            │
│ │                                │ ││ Model cost: 120 ns/sample (~61 µs/block at 4x)             │
│ │                                │ ││ Quality: not adjustable                                    │
│ │================================│ ││ Bypass: 10 ms dry/wet crossfade.                           │
│ └────────────────────────────────┘ ││                                                            │
└────────────────────────────────────┘└────────────────────────────────────────────────────────────┘
┌ Status ──────────────────────────────────────────────────────────────────────────────────────────┐
│ > 4 models found.                                                                                │
│ Model: wavenet_small loaded                                                                      │
│ Tab page  ↑↓/←→  a apply  b bypass  m models  ? help  q quit                                     │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

Pages: **Amp**, **DSP**, **Cabinet**, **Audio**, **Model**, **Presets**.

| Key | Action |
|---|---|
| `Tab` / `Shift-Tab` | Next / previous page |
| `↑` `↓` | Select a control |
| `←` `→` | Adjust (with `Shift`: jump to the end of the range) |
| `Enter` | Open, load or apply in the current page or selector |
| `a` | Apply audio settings (ALSA restarts; model and IR stay loaded) |
| `b` or `Space` | Toggle bypass |
| `m` | Choose a model |
| `r` or `F5` | Rescan the directories |
| `?` | Help |
| `Esc` | Close a selector or the help |
| `q` or `Ctrl-C` | Quit |

The minimum terminal size is 60 × 18. Every state is also shown as text, so the
interface works on a plain TTY.

## Command-line options

The main options:

```text
--device <PCM>       ALSA hardware PCM (see --list-devices)
--period N           Period in frames (default: 128, max 1024)
--buffer N           Buffer in frames (default: 256, 2-8 periods)
--model PATH         Initial model
--no-rt              Run without real-time scheduling
--rt-hardening       Real-time hardening through nam-rs
--rt-cpu N           Pin the audio thread to this CPU instead of letting nam-rs choose one (requires --rt-hardening)
--check              Startup check, without starting the UI
--check --json       Startup check as JSON
--list-devices       List ALSA cards and hardware PCMs
--metrics-json PATH  Write per-stage timings as JSON
--bench              Offline benchmark, no audio device needed
```

`nam-tui --help` lists every option.

## Benchmark and metrics

The benchmark runs without ALSA, so it works on any machine:

```sh
nam-tui --bench --model model.nam
nam-tui --bench --bench-json result.json
scripts/bench.sh model.nam [other.nam ...]
```

It measures blocks of 16 to 512 frames over several passes and reports the
median, minimum and p95 cost per sample and the share of the block budget.
`scripts/bench.sh` builds a release binary, runs `perf stat` when it is allowed
and writes timestamped JSON files.

During a live session, per-stage timers are optional:

```sh
nam-tui --device hw:CARD=U192k,DEV=0 --metrics-json metrics.json
```

The snapshot includes input, inference, cabinet and output times, ALSA and
scheduling state, CPU affinity, memory locking, CPU governor, and the counters
of the audio thread. It is written after the engine stops; nothing is written
from the audio loop.

## Troubleshooting

**`Device or resource busy`**: PipeWire or PulseAudio may hold the card. Stop
the sound server or use a dedicated interface; nam-tui only opens hardware
PCMs.

**Real-time priority or memory locking refused**: set up the permissions above,
then check with `nam-tui --check`. `--no-rt` works in the meantime.

**Kernel older than 6.3**: NeuralAmpModeler-rs needs `memfd_create` with
`MFD_NOEXEC_SEAL`. Update the kernel.

**CPU without AVX2 or FMA**: `run.sh` stops with a message. Started directly,
the binary may fail with `Illegal instruction`. There is no generic build.

**`GLIBC_2.xx not found`**: the system's glibc is too old for the release
binary. Only glibc 2.39 is tested; build from source on older systems.

**`libasound.so.2: cannot open shared object file`**: install `libasound2t64`
(Ubuntu, Debian) or `alsa-lib` (Fedora).

**Xruns**: increase `--buffer` or `--periods`, and check the system load, the
IRQs and CPU isolation. The xrun counters are shown in the interface and in
the `--metrics-json` snapshot.

## Documentation

- [Architecture](docs/architecture.md)
- [Hardware test protocol](docs/hardware-testing.md)
- [Technical references](docs/references.md)
- [Licensing](docs/licensing.md)
- [Roadmap](docs/ROADMAP.md)

## Contributing

nam-tui is a personal tool, vibe-coded for an audience of one. It is public
because hiding it seemed rude, not because it is looking for contributors.

Most of the code was written by AI agents: very fast, very confident interns
who never sleep, and who once stripped the accents from a French string to
prove it had been translated. The human in charge reads their reports, skims
their diffs and says no a lot. What keeps it honest is not trust:

- every bug fix has a test that fails when the bug is put back, and we put the bug back;
- audio output is checked against golden files at 1e-6, and nobody may regenerate them because the numbers looked inconvenient;
- releases are built twice and must match to the last byte. Faith is not a build system.

If it breaks for you, an issue with the output of `nam-tui --check` is welcome;
it will happily tell on your kernel. Pull requests will be read, eventually,
with suspicion and gratitude, in that order.

Rules for the agents are in [AGENTS.md](AGENTS.md), the longer version is in
[CONTRIBUTING.md](CONTRIBUTING.md), and security issues go through
[SECURITY.md](SECURITY.md).

Built with love, suspicion and an unreasonable number of tests.

## License and credits

nam-tui is distributed under the **BSD 3-Clause** license (see `LICENSE`).

- [NeuralAmpModeler-rs](https://github.com/fabiohl/NeuralAmpModeler-rs), by
  Fábio Henrique de Lima Silva, is the engine (Apache-2.0).
- [Neural Amp Modeler](https://github.com/sdatkinson/neural-amp-modeler) is by
  Steven Atkinson; the test fixtures come from NeuralAmpModelerCore (MIT).
- libasound is linked dynamically (LGPL-2.1-or-later).

Every dependency is listed in `THIRD_PARTY_NOTICES.md` and in the SBOM of the
release archive.
