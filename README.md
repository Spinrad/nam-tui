# nam-tui

**Minimal TUI for nam-rs, straight to ALSA.**
*Chasing latency with an army of bots and zero illusions.*

[![CI](https://github.com/Spinrad/nam-tui/actions/workflows/ci.yml/badge.svg)](https://github.com/Spinrad/nam-tui/actions/workflows/ci.yml)
[![License: BSD-3-Clause](https://img.shields.io/badge/license-BSD--3--Clause-blue.svg)](LICENSE)
[![Stable](https://img.shields.io/github/v/release/Spinrad/nam-tui?label=stable)](https://github.com/Spinrad/nam-tui/releases/latest)
[![Pre-release](https://img.shields.io/github/v/release/Spinrad/nam-tui?include_prereleases&label=pre-release)](https://github.com/Spinrad/nam-tui/releases)

nam-tui plays [Neural Amp Modeler](https://github.com/sdatkinson/neural-amp-modeler)
models in a Linux terminal. It runs the
[NeuralAmpModeler-rs](https://github.com/fabiohl/NeuralAmpModeler-rs) engine on a
real-time thread and talks to the sound card directly through ALSA (`hw:`), with
no JACK, PipeWire or PulseAudio in between. The goal is a small, measurable
guitar processor that exposes the engine's options and the Linux real-time
settings around it.

nam-tui is a learning project: a way to understand real-time audio, Linux
scheduling, Neural Amp Modeler and Rust by building a guitar processor that aims
to be robust, clean and professional. A hobby taken *beaucoup trop au sérieux*:
curiosity, a guitar, and far more process than a pastime has any right to. It
is vibe-coded, but with a serious attempt at doing it properly: the agents do
the typing; the human does the shibari and bondage.

> **Status: experimental personal project.** It runs on real hardware (a
> Behringer UMC202HD). It works on our machine (singular) and may not work on
> yours. No warranty (see `LICENSE`). Independent project, not affiliated with
> Neural Amp Modeler or TONE3000.

## Download

| Version | Channel | What's in it | Files |
|---|---|---|---|
| [**0.3.0-dev.3**](https://github.com/Spinrad/nam-tui/releases/tag/v0.3.0-dev.3) "Finländaren" | Pre-release (beta) | A Model page with everything the file declares, metadata in the model selector, a bypass that holds still, a cleaner real-time start, tidy screens on the Linux console. | [archive](https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-dev.3/nam-tui-0.3.0-dev.3-linux-x86_64.tar.gz) · [sha256](https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-dev.3/nam-tui-0.3.0-dev.3-linux-x86_64.tar.gz.sha256) |
| [**0.2.1**](https://github.com/Spinrad/nam-tui/releases/tag/v0.2.1) "El Finlandés" | Stable | Settled, but it still clicks when you change the cabinet IR. | [archive](https://github.com/Spinrad/nam-tui/releases/download/v0.2.1/nam-tui-0.2.1-linux-x86_64.tar.gz) · [sha256](https://github.com/Spinrad/nam-tui/releases/download/v0.2.1/nam-tui-0.2.1-linux-x86_64.tar.gz.sha256) |

**0.3.0-dev.3** is the version this README describes, and the quickest way to
find out what your kernel really thinks of you. **0.2.1** is the one to take if
you want something settled; its own README is
[here](https://github.com/Spinrad/nam-tui/blob/v0.2.1/README.md). Older
pre-releases are on the [releases page](https://github.com/Spinrad/nam-tui/releases).

## Screenshots

![The DSP page: model, ALSA settings and counters in the header, levels and DSP load on the left, gate, activations and oversampling on the right](docs/screenshots/dsp.png)

<details>
<summary>More screenshots</summary>

**Audio**: device, period, buffer, real-time settings, and what the session
actually got.

![The Audio page](docs/screenshots/audio.png)

**Cabinet**: impulse response and normalization.

![The Cabinet page](docs/screenshots/cabinet.png)

**System**: what the kernel and the hardware have to say about real-time audio.

![The System page](docs/screenshots/system.png)

Every page, the Model page included, is also available as plain text in
[docs/screenshot.txt](docs/screenshot.txt).

</details>

## Features

**Sound**

- Loads `.nam` and `.namb` models (WaveNet, LSTM, slimmable containers…).
  Models at other sample rates (8 kHz to 176.4 kHz) are resampled to the 48 kHz
  host rate.
- Optional 2× or 4× oversampling, and Standard or Fast activations.
- Cabinet IRs (`.wav`), with optional normalization and click-free replacement.
- Noise gate, smoothed input and output gains, and a 10 ms bypass crossfade
  with a dry signal aligned on the processed one.
- Changes of model, IR, cabinet, oversampling and bypass are crossfaded or held,
  and tested for jumps and replayed audio.
- Adaptive quality for slimmable models, under a user ceiling, with a quality
  lock.
- Presets (model, IR, gains, gate, real-time and latency settings), and
  settings that persist between sessions.

**Knowing your model** (new in 0.3.0-dev.3)

- The **Model** page shows what the file declares (name, author, gear, input
  and output levels, loudness, training error), what nam-tui read from it, what
  was measured at load, and the calibration applied, in a Details panel that
  scrolls. Its cost is shown as a share of the audio block. When the file
  declares nothing, the page says so instead of guessing.
- The model selector shows the declared metadata of the highlighted file
  before you load it, and filters the list as you type.
- Text that comes from a model file is cleaned before it is displayed, so a
  creative metadata field cannot scramble your terminal.

**Real time**

- SCHED_FIFO, locked memory, and optional hardening through nam-rs (audio core
  selection and pinning, PM QoS, transparent huge pages off). The Audio page
  shows which hardening steps the session actually got.
- `--rt-cpu N` to choose the audio core yourself.
- Once the audio thread runs in real time, it does not allocate, lock, log or
  touch the disk. The compiler checks it against a list of
  forbidden calls, and the `Audio alloc` counter in the header shows any
  allocation at run time, because nobody here takes a bot's word for it.
- Memory is locked only when the memlock limit is unlimited. Otherwise
  nam-tui says why in its log (`l`), rather than risk a crash later.

**Seeing what your system does**

- A **System** page that reads the kernel and the hardware: preemption model,
  CPU isolation, governor, SMT, C-states, transparent huge pages, the sound
  card's interrupts, the audio core, real-time limits, memory locking, who holds
  the card and which sound servers are running. Each line has a status and,
  where it helps, a recommendation. It only reads: nam-tui never changes your
  system's settings. The bots asked. We said *non*.
- `--check` prints the same report from the command line, minus the lines that
  need a running session, and `--check --json` prints it as JSON.
- Per-stage timers with a JSON snapshot, including p50, p95 and p99.9 block
  times, and an offline benchmark that needs no sound card.

**Terminal**

- A Log view (`l`) to read back the last 64 messages nam-tui wrote during the session,
  including the start-up messages that only flash by in the status bar.
- Choose the card by name or number (`--device U192k`, `--device 4`). The
  card picker on the Audio page saves it by name, so plugging in another audio
  device does not send nam-tui to the wrong card. Only a card that really ran
  is saved.
- Works in a desktop terminal and on the Linux console, from 60 × 18.
- Honors `NO_COLOR`: the selected row is then shown in reverse video.

## Limitations

- Release binaries are for Linux on x86_64 only, with an x86-64-v3 CPU (AVX2,
  FMA and the rest of the x86-64-v3 set). An aarch64 build, for the Raspberry
  Pi, is planned.
- Linux kernel 6.3 or later.
- The host runs at 48 kHz, with a mono input.
- No automatic reconnection after unplugging a USB interface: restart nam-tui.
- Two identical interfaces get names such as `U192k` and `U192k_1` in the
  order they are detected, so a saved name may point to the other unit after
  replugging.
- No input/output calibration or silence detection yet, and the noise gate is
  a plain gate, not the musical gate of NeuralAmpModeler-rs (see the
  [roadmap](docs/ROADMAP.md)).
- Latency is estimated from the ALSA buffers and the processing delays
  (oversampling, resampler, cabinet). The converters are not counted, and
  nothing is measured end to end yet.
- Allocations on the audio thread are checked twice. At build time, clippy
  refuses a list of forbidden calls in nam-tui's audio code; a list cannot name
  everything. At run time, a counter sees every Rust allocation the audio thread
  makes, NeuralAmpModeler-rs included. Neither sees inside libasound or the
  kernel.
- On the Linux console, the kernel's built-in font lacks `—` and `…` and shows
  `?` instead; the usual console fonts (`console-setup`) have them.
- Tested on one interface so far (Behringer UMC202HD). Statistically, a sample
  of one. Scientifically, a vibe.

## Requirements

To run the release binary:

- Linux x86_64, kernel ≥ 6.3;
- an x86-64-v3 CPU (AVX2, FMA…);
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
permissions nam-tui still runs with `--no-rt`, with a higher risk of xruns. With
a memlock limit other than `unlimited`, it runs without locking memory and says
so in its log (`l`).

## Install from a release

For 0.3.0-dev.3 (for 0.2.1, replace the version in the three file names):

```sh
curl -LO https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-dev.3/nam-tui-0.3.0-dev.3-linux-x86_64.tar.gz
curl -LO https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-dev.3/nam-tui-0.3.0-dev.3-linux-x86_64.tar.gz.sha256
sha256sum -c nam-tui-0.3.0-dev.3-linux-x86_64.tar.gz.sha256
tar -xzf nam-tui-0.3.0-dev.3-linux-x86_64.tar.gz
cd nam-tui-0.3.0-dev.3-linux-x86_64
./nam-tui --list-devices
./nam-tui --check --device U192k
./run.sh --device U192k
```

`run.sh` checks that the CPU supports AVX2 and FMA, runs `--check`, then starts
nam-tui with `--rt-hardening`. Published archives also contain `SHA256SUMS` for
every file and a CycloneDX SBOM (`sbom.cdx.json`).

## Build from source

You need Rust and the ALSA headers: `libasound2-dev` and `pkg-config` on
Debian and Ubuntu, `alsa-lib-devel` on Fedora. The exact Rust version is pinned
in `rust-toolchain.toml` (1.99.1, a stable release): with rustup, the right
compiler is picked automatically, for every version of nam-tui.

```sh
scripts/env-check.sh     # checks the build environment
cargo build --release
./target/release/nam-tui --check
```

The x86-64-v3 target is set in `.cargo/config.toml`, as NeuralAmpModeler-rs
requires.

**A specific version.** Check out its tag, then build as above. Each tag
carries its own README and toolchain file.

```sh
git checkout v0.2.1      # or v0.3.0-dev.3
cargo build --release
```

**Building or checking a release.** Each published release can be rebuilt
from its tag. Release binaries are built twice and must match to the last
byte, so your build should give the same binary:

```sh
scripts/build-release.sh --list     # releases you can build
scripts/build-release.sh v0.2.1     # build one; the archive lands in dist/
```

The script takes the tag from the public repository, so you build the
published commit. Use `--from <path>` to build from another clone, for
example your own before you push a tag. Compare the `nam-tui` line of the
archive's `SHA256SUMS` with the one in the published archive. The archive as a
whole only matches if the same SBOM tooling is installed: `jq` and the
`cargo-cyclonedx` version listed under `metadata.tools` in the archive's
`sbom.cdx.json`.

**Which script does what:**

| Script | What it does |
|---|---|
| `scripts/env-check.sh` | Checks the build environment: Rust, ALSA headers, target, real-time limits. |
| `scripts/build-snapshot.sh` | Builds the current tree into a dated archive under `dist/`, with a version such as `0.3.0-dev.3+20261204.6c237a1`. For testing work in progress. |
| `scripts/build-release.sh [--list] [--from <repository>] [vX.Y.Z]` | Lists the published releases, or rebuilds one from its tag, reproducibly. |
| `scripts/check-release.sh vX.Y.Z` | Checks versions, changelog, tag and archive contents before a release (see [RELEASING.md](RELEASING.md)). |
| `scripts/bench.sh` | Offline benchmark, with `perf stat` when allowed. |

Rust nightly is only used by the CI, to run Miri. Building nam-tui never needs
it.

## Usage

1. Find your interface. Card names are stable across reboots and replugging,
   unlike card numbers:

   ```sh
   nam-tui --list-devices
   ```

   `--device` takes a card name (`U192k` for a Behringer UMC202HD), a card
   number (`4`), either one followed by a device number (`U192k,1`), or a full
   ALSA name (`hw:CARD=U192k,DEV=0`). Prefer the name: numbers move when
   another audio device appears. The default, `hw:0,0`, is often the built-in
   sound card. Once a card has run, nam-tui remembers it, so you only need
   `--device` the first time.

2. Check your system. The report tells you what stands between you and low
   latency, and what to do about it. Spoiler: usually the kernel.

   ```sh
   nam-tui --check --device U192k --rt-hardening
   ```

3. Put your models in `~/.local/share/nam/models` and your IRs in
   `~/.local/share/nam/irs`, or add directories with `--models-dir` and
   `--ir-dir`.

4. Start nam-tui:

   ```sh
   nam-tui --device U192k --rt-hardening
   ```

Settings are saved in `~/.config/nam-tui/settings.json` and presets in
`~/.config/nam-tui/presets/` (or under `$XDG_CONFIG_HOME`).

## Interface

Pages: **Amp**, **DSP**, **Cabinet**, **Audio**, **Model**, **Presets**,
**System**. See the [screenshots](#screenshots).

The header shows the model, the ALSA configuration and the counters that matter
while you play: `Lat` (estimated latency), `Xruns`, `Clip`, `Loads` and
`Audio alloc`. The help (`?`) explains each pair of numbers.

| Key | Action |
|---|---|
| `Tab` / `Shift-Tab` | Next / previous page |
| `↑` `↓` | Select a control |
| `←` `→` | Adjust (with `Shift`: finer steps; on Period, jump to the end of the scale) |
| `Enter` | Open, load or select in the current page or selector |
| `a` | Apply audio settings (ALSA restarts; model and IR stay loaded) |
| `b` or `Space` | Toggle bypass |
| `m` | Choose a model |
| `s` | Save a preset (Presets page) |
| `r` or `F5` | Rescan the directories (on the System page: refresh the report) |
| `l` | Read the log |
| `?` | Help |
| `Esc` | Close a selector, the log or the help |
| `q` or `Ctrl-C` | Quit |

In the model selector, type to filter the list; `Backspace` deletes a
character, `Delete` or `Ctrl-U` clears the filter, and `PageUp`, `PageDown`,
`Home` and `End` move through long lists.

The minimum terminal size is 60 × 18. Every state is also written as text, so
the interface works on the Linux console and with `NO_COLOR` set.

## Command-line options

The main options:

```text
--device <CARD>      Sound card: name, number or hw: PCM (see --list-devices)
--period N           Period in frames (default: 128, max 1024)
--buffer N           Buffer in frames (default: 256, 2-8 periods)
--periods N          Shortcut: buffer = period × N (2-8)
--model PATH         Initial model
--no-rt              Run without real-time scheduling
--rt-priority N      SCHED_FIFO priority (1-99, default: 70)
--rt-hardening       Real-time hardening through nam-rs
--rt-cpu N           Pin the audio thread to CPU N (needs --rt-hardening)
--check              System and startup check, without starting the UI
--check --json       The same check, as JSON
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
median, minimum and worst-pass cost per sample and the share of the block budget.
`scripts/bench.sh` builds a release binary, runs `perf stat` when it is allowed
and writes timestamped JSON files.

During a live session, per-stage timers are optional:

```sh
nam-tui --device U192k --metrics-json metrics.json
```

The snapshot includes input, inference, cabinet and output times, p50, p95 and
p99.9 block times, ALSA and scheduling state, CPU affinity, memory locking, CPU
governor, and the counters of the audio thread. It is written after the engine
stops; nothing is written from the audio loop.

## Troubleshooting

Start with `nam-tui --check`: several of the cases below show up there first.

**`Device or resource busy`**: another program holds the card, often PipeWire
or PulseAudio. `--check` names it. Stop it or use a dedicated interface;
nam-tui only opens hardware PCMs.

**`ALSA error during "sample rate": Invalid argument`**, right after another
audio device appeared (a Bluetooth adapter, an HDMI screen…): the card numbers
moved and nam-tui opened another card. Start it with the card name, for
example `--device U192k` (see `--list-devices`), or pick the interface on the
Audio page: it is then saved by name. When a card cannot be opened, the log
(`l`) lists the cards that can play and record.

**Real-time priority or memory locking refused**: set up the permissions above,
then check with `nam-tui --check`. `--no-rt` works in the meantime.

**`Memory not locked: the memlock limit is …`** in the log (`l`): set
`memlock` to `unlimited` (see the permissions above). nam-tui runs fine without
it, with a higher risk of page faults on the audio thread.

**Kernel older than 6.3**: NeuralAmpModeler-rs needs `memfd_create` with
`MFD_NOEXEC_SEAL`. Update the kernel.

**CPU without AVX2 or FMA**: `run.sh` stops with a message. Started directly,
the binary may fail with `Illegal instruction`. There is no generic build.

**`GLIBC_2.xx not found`**: the system's glibc is too old for the release
binary. Only glibc 2.39 is tested; build from source on older systems.

**`libasound.so.2: cannot open shared object file`**: install `libasound2t64`
(Ubuntu, Debian) or `alsa-lib` (Fedora).

**Xruns**: they happen, *c'est la vie*. Increase `--buffer` or `--periods`, then
look at the System page or `--check`: preemption model, CPU governor,
interrupts and CPU isolation are the usual suspects. Blaming the bots is also
popular, and occasionally correct. The xrun counters are shown in the
interface and in the `--metrics-json` snapshot.

## Documentation

- [Architecture](docs/architecture.md)
- [Every screen as text](docs/screenshot.txt)
- [Hardware test protocol](docs/hardware-testing.md)
- [Technical references](docs/references.md)
- [Licensing](docs/licensing.md)
- [Roadmap](docs/ROADMAP.md)
- [Changelog](CHANGELOG.md)

## Contributing

nam-tui is a personal tool, vibe-coded for an audience of one. It is public
because hiding it seemed rude, not because it is looking for contributors.

Most of the code is written by AI agents: very fast, very confident interns
who never sleep, and who once proved a French string had been translated by
stripping its accents. The goal is still a clean, honest piece of software, so
nobody takes their word for anything. The human in charge reads every report,
checks the diffs and says no a lot. What keeps it honest is not trust:

- every bug fix has a test that fails when the bug is put back, and we put the
  bug back;
- audio output is checked against golden files at 1e-6, and nobody may
  regenerate them because the numbers looked inconvenient;
- before a release goes out, a reviewer that has never seen how it was made
  reads it blind. This one came back with three bugs, now fixed;
- releases are built twice and must match to the last byte. Faith is not a
  build system.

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
  Steven Atkinson.
- Most test models come from [Mike Oliphant](https://github.com/mikeoliphant)'s
  [NeuralAmpModelerCore](https://github.com/mikeoliphant/NeuralAmpModelerCore)
  repository (MIT); the others were generated or written for the tests. They are
  test inputs only and are not shipped with nam-tui.
- libasound is linked dynamically (LGPL-2.1-or-later).

Direct dependencies are listed in `THIRD_PARTY_NOTICES.md`; every dependency,
transitive ones included, is in `Cargo.lock` and in the SBOM of the published
archive.
