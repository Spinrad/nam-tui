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

What is checked, and how to check it again: [How we know it works](docs/engineering.md).

## Download

| Version | Channel | What's in it | Files |
|---|---|---|---|
| [**0.3.0-dev.6**](https://github.com/Spinrad/nam-tui/releases/tag/v0.3.0-dev.6) "Finländaren" | Pre-release (beta) | `--find-settings`, which finds the smallest period your card keeps; the session resumes when the card is unplugged and back; the card's real rate measured; `--headless`; a file browser for models and IRs; Interface level for the input calibration. | [archive](https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-dev.6/nam-tui-0.3.0-dev.6-linux-x86_64.tar.gz) · [sha256](https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-dev.6/nam-tui-0.3.0-dev.6-linux-x86_64.tar.gz.sha256) |
| [**0.2.1**](https://github.com/Spinrad/nam-tui/releases/tag/v0.2.1) "El Finlandés" | Stable | Settled, but it still clicks when you change the cabinet IR. | [archive](https://github.com/Spinrad/nam-tui/releases/download/v0.2.1/nam-tui-0.2.1-linux-x86_64.tar.gz) · [sha256](https://github.com/Spinrad/nam-tui/releases/download/v0.2.1/nam-tui-0.2.1-linux-x86_64.tar.gz.sha256) |

**0.3.0-dev.6** is the version this README describes, and the quickest way to
find out what your kernel really thinks of you. **0.2.1** is the one to take if
you want something settled; its own README is
[here](https://github.com/Spinrad/nam-tui/blob/v0.2.1/README.md). Older
pre-releases are on the [releases page](https://github.com/Spinrad/nam-tui/releases).

## Screenshots

![The Amp page: the model, ALSA settings and counters in the header, levels and DSP load on the left, gains, quality, model calibration and interface level on the right](docs/screenshots/amp.png)

<details>
<summary>More screenshots</summary>

**DSP**: noise gate, activation, oversampling and adaptive quality.

![The DSP page](docs/screenshots/dsp.png)

**Model**: what the model's creator declared, what nam-tui read from the file,
and what it measured at load.

![The Model page](docs/screenshots/model.png)

**Audio**: device, period, buffer, real-time settings, and what the session
actually got.

![The Audio page](docs/screenshots/audio.png)

**Cabinet**: impulse response and normalization.

![The Cabinet page](docs/screenshots/cabinet.png)

**System**: what the kernel and the hardware have to say about real-time audio,
here on a machine set up for it.

![The System page](docs/screenshots/system.png)

**File browser** (`Ctrl-O`): open a model or an IR from any folder.

![The file browser](docs/screenshots/browser.png)

Every page is also available as plain text in
[docs/screenshot.txt](docs/screenshot.txt).

</details>

## Features

**Sound**

- Loads `.nam` and `.namb` models (WaveNet, LSTM, slimmable containers…).
  Models at other sample rates (8 kHz to 176.4 kHz) are resampled to the 48 kHz
  host rate.
- Optional 2× or 4× oversampling, and Standard or Fast activations (Standard
  matches the reference C++ engine, NeuralAmpModelerCore; Fast uses cheaper
  approximations of the activation functions).
- Cabinet IRs (`.wav`), with optional normalization and crossfaded replacement.
- Noise gate, smoothed input and output gains, and a 10 ms bypass crossfade
  with a dry signal aligned on the processed one.
- Changes of model, IR, cabinet, oversampling and bypass are crossfaded or held,
  and tested for jumps and replayed audio.
- Adaptive quality for slimmable models, under a user ceiling, with a quality
  lock.
- Presets (model, IR, gains, gate, real-time and latency settings), and
  settings that persist between sessions.
- `--render-wav` runs a WAV file through the same chain as a session, with no
  sound card: to try a model or a setting on a recording, or to reamp a DI
  track.

**Knowing your model** (new in 0.3.0-dev.3)

- The **Model** page shows what the file declares (name, author, gear, input
  and output levels, loudness, validation ESR, training delay), what nam-tui
  read from it, what was measured at load, and the calibration applied, in a
  Details panel that scrolls. Its cost is shown as a share of the audio block.
  When the file declares nothing, the page says so instead of guessing.
- The model selector shows the declared metadata of the highlighted file
  before you load it, when the terminal has room for it (from 39 rows), and
  filters the list as you type.
- Text that comes from a model file is cleaned before it is displayed, so a
  creative metadata field cannot scramble your terminal.

**Real time**

- SCHED_FIFO, locked memory, and optional hardening through nam-rs (audio core
  selection and pinning, PM QoS, transparent huge pages off). The Audio page
  shows which hardening steps the session actually got.
- `--rt-cpu N` to choose the audio core yourself.
- Once the audio thread runs in real time, it does not allocate, lock, log or
  touch the disk; the one exception is a refused `SCHED_FIFO`, logged after the
  thread has fallen back to normal scheduling. Clippy, run by the CI and before
  each release, checks the audio code against a list of forbidden calls, and
  the `Audio alloc` counter in the header shows any Rust allocation at run
  time, because nobody here takes a bot's word for it.
- Memory is locked only when the memlock limit is unlimited. Otherwise
  nam-tui says why in its log (`l`), rather than risk a crash later.

**Seeing what your system does**

- A **System** page that reads the kernel and the hardware: preemption model,
  kernel clock source, CPU isolation, governor, SMT, C-states, transparent huge
  pages, the sound card's interrupts, the audio core, real-time limits, memory
  locking, who holds the card and which sound servers are running. Each line has
  a status and, where it helps, a recommendation. It only reads: nam-tui never
  writes your system's configuration. With `--rt-hardening`, it does ask for a
  low CPU wake-up latency (PM QoS) and turns transparent huge pages off for
  itself, only while it runs. The bots asked for more. We said *non*.
- `--check` prints the same report from the command line, minus the lines that
  need a running session, and `--check --json` prints it as JSON.
- Per-stage timers with a JSON snapshot, including p50, p95 and p99.9 block
  times, and an offline benchmark that needs no sound card.

**Terminal**

- A Log view (`l`) to read back the last 64 messages nam-tui wrote during the
  session, those of the start-up and of the audio engine included.
- Choose the card by name or number (`--device U192k`, `--device 4`, with your
  card's name or number from `--list-devices`). The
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
- If the card is unplugged during a session, nam-tui waits and resumes the same
  session when it comes back, with the same model and IR. A card that comes
  back held by another program (a sound server, for example) is waited for too.
- Some USB interfaces accept a period they cannot keep. A UMC202HD at 16
  frames runs at three quarters of 48 kHz, with no xrun reported. nam-tui
  measures the rate it really gets and says so; use a larger period.
- Two identical interfaces get names such as `U192k` and `U192k_1` in the
  order they are detected, so a saved name may point to the other unit after
  replugging.
- The model's calibration is only partly adjustable. nam-tui applies two gains
  read from each model's metadata: an input gain computed for the level your
  interface reaches at 0 dBFS (12 dBu unless you set Interface level on the Amp
  page, or `--interface-dbu`), and an output normalisation to a loudness of
  −18 dB. Both are on by default; Calibrate input and Normalise output, on the
  same page, turn them off. The Model page shows what is applied; the Input and
  Output settings of the Amp page come on top. On one collection of 136 recent
  `.nam` files, measured in December 2026 (the files are not ours to share), the
  input gain at 12 dBu was not zero for 83 of them and ranged from −7.0 to
  +4.5 dB; the output gain ranged from −9.8 to +18.3 dB. The input gain sits
  before the model, so it changes how hard the model is driven: the sound, not
  only the volume. Other NAM hosts may apply different gains, or none, so the
  same model can sound different there.
- No silence detection, and the noise gate is a plain gate, not the musical
  gate of NeuralAmpModeler-rs.
- Without a model loaded, the sound passes through, but the input meter and
  the input clip counter stay at zero.
- Latency is estimated from the ALSA buffers and the processing delays
  (oversampling, resampler, cabinet). The converters are not counted, and
  nothing is measured end to end yet.
- Allocations on the audio thread are checked twice. Clippy, run by the CI and
  before each release, refuses a list of forbidden calls in nam-tui's audio
  code; a list cannot name everything. At run time, a counter sees every Rust
  allocation the audio thread makes in its processing loop, NeuralAmpModeler-rs
  included. Neither sees inside libasound or the kernel.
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
- libasound: `sudo apt install libasound2t64` on Ubuntu 24.04 and Debian 13,
  `sudo dnf install alsa-lib` on Fedora;
- `curl` to download a release: `sudo apt install curl` on Ubuntu and Debian;
- a hardware ALSA device, and a user allowed to use real-time scheduling and to
  lock memory (see below).

Quick check:

```sh
uname -r                          # 6.3 or later
grep -o -m1 -w avx2 /proc/cpuinfo # prints avx2; run.sh checks the rest
ldd --version | head -1           # glibc version
/sbin/ldconfig -p | grep libasound.so.2  # /sbin: not in PATH on Debian
```

### Real-time permissions

Add your user to the `audio` group, then allow real-time priority and memory
locking for that group:

```sh
sudo usermod -aG audio "$USER"
printf '@audio - rtprio 95\n@audio - memlock unlimited\n' |
  sudo tee /etc/security/limits.d/audio.conf
```

With `--rt-hardening`, nam-tui also asks the CPU not to sleep deeply while it
plays (PM QoS), which needs write access to `/dev/cpu_dma_latency`. On one
laptop this took the worst wake-up of the audio core from 1.7 ms to 16 µs. To
allow the `audio` group:

```sh
echo 'KERNEL=="cpu_dma_latency", GROUP="audio", MODE="0660"' |
  sudo tee /etc/udev/rules.d/99-cpu-dma-latency.rules
sudo udevadm control --reload &&
  sudo udevadm trigger --name-match=cpu_dma_latency
```

The CPU uses a little more power while nam-tui runs, and none once it stops.

On a Debian installed with a root password, your user may not be allowed to
use `sudo`: run the two commands as root instead (`su -`), without `sudo`,
and with your user name in place of `"$USER"`.

Log out and back in (if `ulimit -r` still shows 0, reboot), then check:
`ulimit -r` should print `95`, and `ulimit -l` `unlimited`. Without these
permissions, start nam-tui with
`--no-rt`: it runs, with a higher risk of xruns. Like every command-line option
except `--device`, `--no-rt` applies to that session only. With
a memlock limit other than `unlimited`, it runs without locking memory and says
so in its log (`l`).

## Install from a release

For 0.3.0-dev.6. Replace `<CARD>` with your card's name, the one in brackets
in the output of `--list-devices`, for example `U192k` for a Behringer
UMC202HD. For 0.2.1, replace every `0.3.0-dev.6` below with `0.2.1`, and give
`--device` the full name, such as `hw:CARD=U192k,DEV=0`: 0.2.1 does not take
short names.

```sh
curl -LO https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-dev.6/nam-tui-0.3.0-dev.6-linux-x86_64.tar.gz
curl -LO https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-dev.6/nam-tui-0.3.0-dev.6-linux-x86_64.tar.gz.sha256
sha256sum -c nam-tui-0.3.0-dev.6-linux-x86_64.tar.gz.sha256
tar -xzf nam-tui-0.3.0-dev.6-linux-x86_64.tar.gz
cd nam-tui-0.3.0-dev.6-linux-x86_64
./nam-tui --list-devices
./nam-tui --check --device <CARD>
mkdir -p ~/.local/share/nam/models
cp /path/to/your/models/*.nam* ~/.local/share/nam/models/
./run.sh --device <CARD>
```

nam-tui comes without models: the `cp` line puts yours in place (unzip them
first if they came as `.zip` files). See [Usage](#usage), step 3, for IRs and
other folders.

`run.sh` checks the CPU flags that x86-64-v3 adds (AVX2, FMA and the others),
runs `--check`, then starts nam-tui with `--rt-hardening`, even if the check
reported a problem. The PM QoS request of `--rt-hardening` needs write access
to `/dev/cpu_dma_latency`, usually reserved to root (see the real-time
permissions above): without it, the Audio page shows `failed: PM QoS` and
nam-tui runs on. Published archives also contain
`SHA256SUMS` for every file and a CycloneDX SBOM (`sbom.cdx.json`); from
0.3.0-dev.4, the license texts of the Rust dependencies
(`THIRD_PARTY_LICENSES.md`) too.

## Build from source

You need git, a C compiler (for a small ALSA shim), the ALSA headers and Rust.
The exact Rust version is pinned in `rust-toolchain.toml` (1.99.1, a stable
release). The Rust packaged by most distributions is older: install it with
[rustup](https://rustup.rs), which then picks the pinned version
automatically, for every version of nam-tui.

```sh
sudo apt install git build-essential pkg-config libasound2-dev curl   # Debian, Ubuntu
# Fedora: sudo dnf install git gcc pkgconf-pkg-config alsa-lib-devel curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Then open a new terminal, so that `cargo` is found, and go on:

```sh
git clone https://github.com/Spinrad/nam-tui.git
cd nam-tui
scripts/env-check.sh     # checks the build environment
cargo build --release
./target/release/nam-tui --check --device <CARD>
```

The x86-64-v3 target is set in `.cargo/config.toml`, as NeuralAmpModeler-rs
requires.

**A specific version.** Check out its tag, then build as above. Each tag
carries its own README and toolchain file.

```sh
git checkout v0.2.1      # or v0.3.0-dev.6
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
| `scripts/check-zero-cost.sh [BINARY]` | Checks, in the release binary, that the block processing without tracing reads no clock, and that the traced variants do. |
| `scripts/check-release.sh vX.Y.Z` | Checks versions, changelog, tag and archive contents before a release (see [RELEASING.md](RELEASING.md)). |
| `scripts/bench.sh` | Offline benchmark from a source checkout, with `perf stat` when allowed. |
| `scripts/update-licenses.sh [--check]` | Regenerates `THIRD_PARTY_LICENSES.md`, the license texts of the Rust dependencies, with cargo-about; `--check` only compares. |
| `scripts/check-links.sh <directory>` | Checks that the relative links of the Markdown files under the directory, `.git` and `target` excluded, lead to existing files or directories. |

Rust nightly is only used by the CI, to run Miri. Building nam-tui never needs
it.

## Usage

The examples call `nam-tui`. From the extracted archive, use `./nam-tui`;
after a build from source, `./target/release/nam-tui`. You can also put it in
your `PATH`, for example with `install -Dm755 nam-tui ~/.local/bin/nam-tui`.
Replace `<CARD>` with your card's name. Words such as period, xrun or IR are
explained in the [glossary](docs/glossary.md).

1. Find your interface. Card names are stable across reboots and replugging,
   unlike card numbers:

   ```sh
   nam-tui --list-devices
   ```

   `--device` takes a card name (`U192k` for a Behringer UMC202HD), a card
   number (`4`), either one followed by a device number (`U192k,1`), or a full
   ALSA name (`hw:CARD=U192k,DEV=0`). Prefer the name: numbers move when
   another audio device appears. The default, `hw:0,0`, is often the built-in
   sound card. Once a card has run, nam-tui remembers it as a full `hw:`
   string, so give the name and you only need `--device` the first time.

2. Check your system. The report tells you what stands between you and low
   latency, and what to do about it. Spoiler: usually the kernel.

   ```sh
   nam-tui --check --device <CARD> --rt-hardening
   ```

3. Put your models in `~/.local/share/nam/models` and your IRs in
   `$XDG_DATA_HOME/nam/irs` (by default `~/.local/share/nam/irs`). To use
   other folders, give `--models-dir` and `--ir-dir`: they replace these ones,
   and can be repeated. Create them first:

   ```sh
   mkdir -p ~/.local/share/nam/models \
     "${XDG_DATA_HOME:-$HOME/.local/share}/nam/irs"
   ```

   nam-tui ships no models. Captures are shared on
   [TONE3000](https://www.tone3000.com), among others; check each one's license.
   They often come as `.zip` files: unzip them, as nam-tui reads only `.nam`
   and `.namb` files.

4. Start nam-tui:

   ```sh
   nam-tui --device <CARD> --rt-hardening
   ```

   nam-tui listens to channel 0, the first input of the interface. Channels
   count from 0: if your guitar is in the second input, choose 1 on the Audio
   page (`Channel`), or start with `--input-channel 1`. The header shows the
   channel in use (`ch0`, `ch1`…).

Settings are saved in `~/.config/nam-tui/settings.json` and presets in
`~/.config/nam-tui/presets/` (or under `$XDG_CONFIG_HOME`). What you change in
the interface is saved; options given on the command line apply to that session
only, except the device. To start again from the defaults, delete
`settings.json`.

`--find-settings` looks for the smallest period your card keeps, with your model
and, if one is active, your IR. It plays silence: no need to play or to turn the
volume down. From 256 frames down to 16, it tries each period for 30 seconds
with a buffer of 2 periods, then of 3 if 2 fails, and stops going down when both
fail. It confirms the best setting for three minutes; if that fails, it tries
the same period with 3 periods, then the next larger period. Then it offers to
save the period and the buffer, nothing else. A setting fails on any xrun, late
cycle, playback timeout or dropped frame, on a block that takes 70% of its time
budget or more, when the card strays more than 1% from 48 kHz (some USB
interfaces accept a small period they cannot keep, with no xrun reported), or
when the session stops or the card refuses the setting. Run it on an idle
machine; it usually takes 5 to 15 minutes, twice as long with an IR, and at
worst about half an hour without an IR or about an hour with one. If nothing
holds with your IR, it offers nothing.

Interface level, on the Amp page (or `--interface-dbu`), is the level in dBu
that your interface reaches at 0 dBFS, from −60 to 60. It sets how hard the
model is driven, so it changes the sound, not only the volume. An interface's
manual may give it as the maximum input level, for one position of the gain
knob: it changes when you turn that knob. At 12 dBu, the value assumed until
now, nothing changes.

## Interface

Pages: **Amp**, **DSP**, **Cabinet**, **Audio**, **Model**, **Presets**,
**System**. See the [screenshots](#screenshots).

The header shows the model, the ALSA configuration and the counters that matter
while you play: `Lat` (estimated latency), `Xruns`, `Loads` and `Audio alloc`.
`Clip` is in the Signal panel on a wide terminal (100 × 28 or more) and in the
header below that size; under 78 columns, `Clip` and `Audio alloc` are left
out. The help (`?`) explains each pair of numbers.

| Key | Action |
|---|---|
| `Tab` / `Shift-Tab` | Next / previous page |
| `↑` `↓` | Select a control |
| `←` `→` | Adjust a value (with `Shift`: finer steps; on Period, jump to the smallest or largest period) |
| `Enter` | Run the selected action: open, load, remove or select |
| `a` | Apply audio settings (ALSA restarts; model and IR stay loaded) |
| `b` or `Space` | Toggle bypass |
| `m` | Choose a model |
| `Ctrl-O` | In the model or IR list: open a file from any folder |
| `s` | Save a preset (Presets page) |
| `r` or `F5` | Rescan the model directories; on the System page, `r` refreshes the report |
| `l` | Read the log |
| `?` | Help |
| `Esc` | Close a selector, the log or the help |
| `q` | Quit; in the help and the log, close them; in the model filter and the preset name, type a `q` |
| `Ctrl-C` | Quit |

In the model selector, type to filter the list; `Backspace` deletes a
character, `Delete` or `Ctrl-U` clears the filter, and `PageUp`, `PageDown`,
`Home` and `End` move through long lists.

`Ctrl-O` in the model list or the IR list opens a file browser: open a model or
an IR from any folder, without adding it to your folders. The IR list opens from
the Cabinet page: select the IR line and press `Enter`. In the browser, `Enter`
opens a folder or the file, `Backspace` goes up a folder, `.` shows or hides
hidden files and `Esc` goes back to the list. nam-tui remembers that file for
the next start, like one from the list.

The minimum terminal size is 60 × 18. Every state is also written as text, so
the interface works on the Linux console and with `NO_COLOR` set, with one
exception: below 78 columns the clip counters are left out, and a clip shows
only as the colour of the level.

## Command-line options

The main options:

```text
--device <CARD>      Sound card: name, number or hw: PCM (see --list-devices)
--period N           Period in frames (8-1024, default: 128)
--buffer N           Buffer in frames (default: 256, 2-8 periods)
--periods N          Instead of --buffer: buffer = period × N (2-8)
--model PATH         Initial model
--models-dir DIR     Model folder, instead of the default (repeatable)
--ir-dir DIR         IR folder, instead of the default (repeatable)
--input-channel N    Input channel of the card, from 0 (0-31, default: 0)
--interface-dbu DB   Interface level at 0 dBFS, in dBu (-60 to 60, default: 12)
--no-rt              Run without real-time scheduling
--rt-priority N      SCHED_FIFO priority (1-99, default: 70)
--rt-hardening       Real-time hardening through nam-rs
--rt-cpu N           Pin the audio thread to CPU N (needs --rt-hardening)
--headless           Run the session without the interface; stop with Ctrl-C
--duration N         With --headless, stop after N seconds (1-86400)
--find-settings      Find the smallest period your card keeps (5 to 15 min)
--check              System and startup check, without starting the UI
--check --json       The same check, as JSON
--list-devices       List ALSA cards and hardware PCMs
--metrics-json PATH  Write per-stage timings as JSON
--trace PATH         Record when each stage of each block ends, as TSV
--trace-seconds N    How long --trace records (1-300, default: 10); at most
                     64 MiB of trace: longer is refused at small periods
--trace-report PATH  Print the summary of a --trace file
--trace-export PATH  Write a --trace file as Perfetto JSON to stdout
--bench              Offline benchmark, no audio device needed
--render-wav IN OUT  Run a WAV file through the chain, no audio device needed
--preset NAME        With --render-wav, start from a saved preset
--ir PATH            With --render-wav, the cabinet IR
--raw-model-gains    With --render-wav, leave out the model's gains
```

`--check`, `--list-devices`, `--bench`, `--trace-report`, `--trace-export`,
`--render-wav`, `--headless` and `--find-settings` exclude each other.
`--headless` runs the same session as the interface, with the same options, and
prints a summary when it stops; it does not save settings.
`--trace` cannot be combined with `--metrics`, `--metrics-json` or any of
these modes but `--headless`. `--rt-cpu` needs
`--rt-hardening` and is refused with `--no-rt`. It also takes a CPU isolated
with `isolcpus=`: the kernel leaves isolated CPUs out of the set every program
inherits, so nam-tui adds that one to its own. Options apply to the session
only; only the device is saved. nam-tui exits with 0 on success and 1 on an
error or a failed check. `nam-tui --help` lists every option.

## Benchmark and metrics

The benchmark runs without ALSA, so it needs no sound card:

```sh
nam-tui --bench --model model.nam
nam-tui --bench --bench-json result.json
scripts/bench.sh model.nam [other.nam ...]
```

Without `--model`, it uses the saved model, else the first model found, else a
synthetic one. It measures blocks of 16 to 512 frames over several passes and
reports the median, minimum and worst-pass cost per sample and the share of the
block budget. `scripts/bench.sh`, from a source checkout, builds a release
binary, runs `perf stat` when it is allowed and writes timestamped JSON files.
In a release archive from 0.3.0-dev.4, `./run-bench.sh` runs the archive's
binary with the options you give it, such as `--model model.nam`, and writes
`bench-<UTC time>.json` in the current directory.

During a live session, per-stage timers are optional:

```sh
nam-tui --device <CARD> --metrics-json metrics.json
```

The snapshot includes input, inference, cabinet and output times, p50, p95 and
p99.9 block times, ALSA and scheduling state, CPU affinity, memory locking, CPU
governor, and the counters of the audio thread. It is written after the engine
stops; nothing is written from the audio loop.

To see where the time of each block goes, `--trace` records, for the first
seconds of the session, the moment each stage of each block ends:

```sh
nam-tui --device <CARD> --trace trace.tsv --trace-seconds 10
```

The audio thread writes into memory reserved before it starts, and nothing is
written to disk until nam-tui exits. The file is tab-separated text with a
commented header (`# key=value`); times are `CLOCK_MONOTONIC` nanoseconds,
the clock of `nsecs` in bpftrace. When nam-tui exits, it prints the median,
p99 and maximum of each stage, and the slowest block. Recording stops when
the time is up or when the audio restarts. Without `--trace`, the audio loop
runs none of this code.

A trace file can be read again later, or on another machine:

```sh
nam-tui --trace-report trace.tsv
nam-tui --trace-export trace.tsv > trace.json
```

`--trace-report` prints the same summary as at the end of the session.
`--trace-export` writes the trace in the JSON format of the Chrome trace
viewer, which [Perfetto](https://ui.perfetto.dev) opens: one track for the
audio thread, one slice per stage, and a counter for the frames available at
each wake-up. Neither opens the sound card.

While a session records a trace, the title of the screen shows `TRACE`, then
`TRACE full` when the buffer is full, or `TRACE stopped` after an audio
restart. The Log view (`l`) says where the file will be written; nam-tui
writes it when it quits.

## Rendering a WAV file

`--render-wav` runs a WAV file through the chain of a session, block by
block, and writes what comes out. It opens no sound card, so it works without
one, on any machine that meets the requirements above:

```sh
nam-tui --render-wav di.wav out.wav
nam-tui --render-wav di.wav out.wav --model amp.nam --ir cab.wav
nam-tui --render-wav di.wav out.wav --preset clean --period 64
```

Replace `di.wav`, `amp.nam` and `cab.wav` with your own files, and `clean`
with the name of a preset you saved on the Presets page. nam-tui does not
record: to get a DI track, record your guitar dry through your interface in
any recording program, at 48 kHz, or convert one you have, with
`sox di-44k.wav -r 48000 di.wav` or `ffmpeg -i di-44k.wav -ar 48000 di.wav`.

The input is a 48 kHz WAV file, in 16, 24 or 32-bit integer PCM or in 32-bit
float. nam-tui reads one channel: channels count from 0, up to 31, and the
one used is `--input-channel`, else the one of the preset or of the
settings, 0 by default. For a mono DI, give `--input-channel 0` if another
channel is saved. Other sample rates are refused rather than resampled:
convert the file first, with sox or ffmpeg for example. The output is a mono
32-bit float WAV with as many frames as the input.

The settings come from `settings.json`, or from the preset given with
`--preset`, which replaces them; then `--model`, `--models-dir`, `--ir`,
`--period`, `--input-channel` and `--interface-dbu` override them. The model is
the one given with `--model`, else the preset's, else the saved one, else the
first one found in the model folders, in name order. Without `--ir`, the IR is
the preset's, or none if the preset has none; without a preset, the saved one.
It is used if the cabinet is on. Gains, gate, oversampling, quality and its
lock, activations, IR normalization and bypass are those of the settings or
of the preset. `--rate 48000` is accepted, as it changes nothing; any other
option is refused, since it would have no effect, and `settings.json` is
never written.

The output is what a session with these settings would play, with two
differences: adaptive compute is off, because it depends on timing, and the
model and the cabinet are in place before the first block, so nothing fades
in. With the same input, settings and binary, on the same machine, two runs
write the same file, bit for bit. Only the noise gate depends on `--period`:
it measures the input once per block, so the period changes when it opens
and closes.

The model's input calibration and output normalisation are on or off as in
the settings or the preset; `--raw-model-gains` leaves both out. Samples
beyond ±1.0 are clipped, as the sound card would clip them, and counted in a
warning. The output is not shifted back: the latency of the chain (resampler
or oversampling, and cabinet) delays it by the number of frames the summary
shows, and as many are lost at the end; add some silence at the end of the
input to keep them. The model's own delay is not counted.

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
(`off` without one); the two model gains, each `off` when turned off; how
late the output is; and the peak of the output after clipping, with the
number of clipped samples. A peak of 0.0 dBFS with clipped samples means the
output was too loud: lower the Output setting of the Amp page.

## Troubleshooting

Start with `nam-tui --check`: several of the cases below show up there first.

**`Device or resource busy`**: another program holds the card, often PipeWire
or PulseAudio. `--check` names it. Stop it or use a dedicated interface;
nam-tui only opens hardware PCMs. PipeWire restarts on demand, so stop its
sockets too:

```sh
systemctl --user stop pipewire.socket pipewire-pulse.socket \
  pipewire.service pipewire-pulse.service wireplumber.service
# afterwards: systemctl --user start pipewire.socket pipewire-pulse.socket
```

**`ALSA error during "sample rate": Invalid argument`**, right after another
audio device appeared (a Bluetooth adapter, an HDMI screen…): the card numbers
moved and nam-tui opened another card. Start it with the card name, for
example `--device U192k` (see `--list-devices`), or pick the interface on the
Audio page: it is then saved by name. The same error appears when the card
cannot run at 48 kHz. When a card cannot be opened, the log (`l`) lists the
cards that can play and record.

**Real-time priority or memory locking refused**: set up the permissions above,
then check with `nam-tui --check`. `--no-rt` works in the meantime, for one
session at a time.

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

- [Glossary](docs/glossary.md)
- [How we know it works](docs/engineering.md)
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
  reads it blind, and another one audits the documentation. For 0.3.0-dev.3,
  the blind reviews found five bugs over three rounds, all fixed before
  release;
- releases are built twice and must match to the last byte. Faith is not a
  build system.

How each of these is checked, and what is not: [How we know it works](docs/engineering.md).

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
- Three of the fourteen test models come from
  [Mike Oliphant](https://github.com/mikeoliphant)'s fork of
  [NeuralAmpModelerCore](https://github.com/mikeoliphant/NeuralAmpModelerCore)
  (MIT), and a fourth adds metadata to one of them; the others were generated
  or written for the tests. They are test inputs only and are not shipped with
  nam-tui.
- libasound is linked dynamically (LGPL-2.1-or-later).

Direct dependencies are listed in `THIRD_PARTY_NOTICES.md`. The license texts
of the Rust dependencies, transitive ones included and build-only or test-only
ones excluded, are in `THIRD_PARTY_LICENSES.md`, with the NOTICE files they
ship. Every Rust dependency is in `Cargo.lock` and in the SBOM of the
published archive.
