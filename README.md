# nam-tui

**Guitar amp modeler in a Linux terminal.**
*Chasing latency with an army of bots and zero illusions.*

[![CI](https://github.com/Spinrad/nam-tui/actions/workflows/ci.yml/badge.svg)](https://github.com/Spinrad/nam-tui/actions/workflows/ci.yml)
[![License: BSD-3-Clause](https://img.shields.io/badge/license-BSD--3--Clause-blue.svg)](LICENSE)
[![Stable: 0.3.0](https://img.shields.io/badge/stable-0.3.0-brightgreen.svg)](https://github.com/Spinrad/nam-tui/releases/tag/v0.3.0)
[![Pre-release: 0.4.0-dev.5](https://img.shields.io/badge/pre--release-0.4.0--dev.5-orange.svg)](https://github.com/Spinrad/nam-tui/releases/tag/v0.4.0-dev.5)

nam-tui plays [NAM](https://github.com/sdatkinson/neural-amp-modeler) captures of
real amps straight to ALSA, with deep control over the NAM engine and the
real-time audio side of Linux, plus a few homemade tools.

The engine is [NeuralAmpModeler-rs](https://github.com/fabiohl/NeuralAmpModeler-rs),
and nearly everything it lets you choose [is a setting here](docs/options.md).
nam-tui opens the sound card itself (`hw:`), with no JACK, PipeWire or PulseAudio
in between, and lets you pick the period, the priority and the CPU of its audio
thread. It also tells you what your kernel gets wrong, whether you asked or not.

The homemade part: our own noise gate, a threshold that sets itself just above
your noise, amps measured so that they play at the same level, a latency test
with real cables, a benchmark, and a trace of where the time goes.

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
| [**0.4.0-dev.5**](https://github.com/Spinrad/nam-tui/releases/tag/v0.4.0-dev.5) "Der Finne" | Pre-release (beta) | An explanation and a default for every sound and audio setting; a fifth noise gate, a choice of engines for the IR and quality changes without a reload; settings that survive a closed window; the last preset you ask for always wins. On NeuralAmpModeler-rs 5.0, with what dev.1 to dev.4 brought: amps at the same level, oversampling that keeps the tone, cuts on the IR, a limiter. | [archive](https://github.com/Spinrad/nam-tui/releases/download/v0.4.0-dev.5/nam-tui-0.4.0-dev.5-linux-x86_64.tar.gz) · [sha256](https://github.com/Spinrad/nam-tui/releases/download/v0.4.0-dev.5/nam-tui-0.4.0-dev.5-linux-x86_64.tar.gz.sha256) |
| [**0.3.0**](https://github.com/Spinrad/nam-tui/releases/tag/v0.3.0) "Finländaren" | Stable | No more clicks when you change the cabinet IR, sessions that survive an unplugged card, a file browser, a System page that reads your kernel, and latency measured instead of guessed. | [archive](https://github.com/Spinrad/nam-tui/releases/download/v0.3.0/nam-tui-0.3.0-linux-x86_64.tar.gz) · [sha256](https://github.com/Spinrad/nam-tui/releases/download/v0.3.0/nam-tui-0.3.0-linux-x86_64.tar.gz.sha256) |

**0.3.0** is the one to take, and the quickest way to find out what your kernel
really thinks of you: the quick start below installs it. **0.4.0-dev.5** is for
those who want the new sound settings now. The pages in `docs/` follow it; for
0.3.0, read [its own](https://github.com/Spinrad/nam-tui/blob/v0.3.0/README.md).
What changed is in the [changelog](CHANGELOG.md). What we know to be wrong, in
0.3.0 too, is in the [known issues](docs/troubleshooting.md#known-issues). Older
versions are on the [releases
page](https://github.com/Spinrad/nam-tui/releases).

## Screenshots

Taken with 0.3.0. The 0.4 betas have more settings, and an explanation for each;
[every page as text](docs/screenshot.txt) shows the current ones.

![The Amp page: the model, ALSA settings and counters in the header, levels and DSP load on the left, gains, quality, model calibration and interface level on the right](docs/screenshots/amp.png)

<details>
<summary>More screenshots</summary>

**DSP**: the noise gate, activation, oversampling and adaptive quality.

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

![The System page, top](docs/screenshots/system.png)

![The System page, scrolled down](docs/screenshots/system-2.png)

**Finding the period** (`--find-settings`): the smallest one the card keeps.

![Output of --find-settings: 32 frames with two periods is kept, 16 frames fail](docs/screenshots/find-settings.png)

**File browser** (`Ctrl-O`): open a model or an IR from any folder.

![The file browser](docs/screenshots/browser.png)

</details>

## What it does

- Plays `.nam` and `.namb` models (WaveNet, LSTM, slimmable containers…), with a
  cabinet IR, a choice of five noise gates, and optional 2× or 4× oversampling
  that keeps the tone.
- Changes model, IR, oversampling and bypass while you play, with crossfades
  tested for jumps and replayed audio.
- Shows what a model declares, what it costs, and the gains applied to it, and
  says so when the file declares nothing.
- Keeps your settings and presets, remembers the card, and resumes the session
  when an unplugged card comes back.
- Runs its audio thread in real time, with no allocation, lock or disk access in
  its loop; a counter in the header shows any Rust allocation.
- Reads your kernel and hardware (`--check`, System page) and says what stands
  between you and low latency. Spoiler: usually the kernel.
- [Measures](docs/measure.md) instead of guessing: `--find-settings` finds the
  smallest period your card keeps, `--measure-latency` times the whole path with
  two cables, `--bench` times a model without a card, `--trace` shows where
  each block's time goes.
- [Renders a WAV file](docs/render.md) through the same chain, without a sound
  card.
- Works in a desktop terminal and on the Linux console, from 60 × 18, and
  respects `NO_COLOR`.

How fast is it? On the one interface we own, a UMC202HD, about 12 ms from the
guitar input to the output with a period of 64 frames, converters included, and
7.5 to 7.7 ms with 32. Bypassed or through the model, without an IR or
oversampling, the result is the same within 0.1 ms. The rest, charts included:
[measured results](docs/results.md).

## Before you install

- Release binaries are for Linux on x86_64 only: kernel 6.3 or later, glibc 2.39
  or later and an x86-64-v3 CPU (AVX2, FMA…). There is no aarch64 build yet.
- A sound card nam-tui can have to itself: it opens the hardware directly.
- 48 kHz, one input. Models at other sample rates (8 kHz to 176.4 kHz) are
  resampled.
- No models are included. Captures are shared on
  [TONE3000](https://www.tone3000.com), among others; check each one's license.
- Tested on one interface so far (Behringer UMC202HD). Statistically, a sample
  of one. Scientifically, a vibe.

## Quick start

On Ubuntu 24.04 or Debian 13 (for Fedora, a Debian without `sudo` and the
details, see [Installing](docs/install.md)), with your interface plugged in:

```sh
sudo apt install libasound2t64 curl
curl -LO https://github.com/Spinrad/nam-tui/releases/download/v0.3.0/nam-tui-0.3.0-linux-x86_64.tar.gz
curl -LO https://github.com/Spinrad/nam-tui/releases/download/v0.3.0/nam-tui-0.3.0-linux-x86_64.tar.gz.sha256
sha256sum -c nam-tui-0.3.0-linux-x86_64.tar.gz.sha256
tar -xzf nam-tui-0.3.0-linux-x86_64.tar.gz
cd nam-tui-0.3.0-linux-x86_64
./nam-tui --list-devices
```

Allow real-time audio for your user, once, then log out and back in
([why, and how to check](docs/install.md#real-time-permissions)):

```sh
sudo usermod -aG audio "$USER"
printf '@audio - rtprio 95\n@audio - memlock unlimited\n' |
  sudo tee /etc/security/limits.d/audio.conf
```

Then go back to the folder you extracted and start. Replace `<CARD>` with your
card's name, the one in brackets in the output of `--list-devices`, such as
`U192k`:

```sh
cd nam-tui-0.3.0-linux-x86_64
./run.sh --device <CARD>
```

Press `m`, then `Ctrl-O`, and open a `.nam` file from any folder (unzip it first
if it came as a `.zip` file). nam-tui remembers it for the next start.

`Tab` changes page, the arrows select and adjust, `?` shows the help and `q`
quits. The guitar goes in the first input; [the second
one](docs/usage.md#first-start) works too. The sound comes out of the interface,
not of the computer's speakers. A model of an amp alone also needs a cabinet IR
(a short `.wav` file; [here are free ones](docs/usage.md#first-start)), or it
sounds harsh; a "full rig" model does not. To open an IR, press `Enter` on the
IR line of the Cabinet page, then `Ctrl-O`. If the card is busy or you hear
nothing, see [Troubleshooting](docs/troubleshooting.md).

To build it yourself, see [Build from source](docs/install.md#build-from-source).

## Documentation

**Using it**

- [Installing](docs/install.md): requirements, real-time permissions, release
  archive, build from source
- [Using nam-tui](docs/usage.md): first start, pages and keys, model gains,
  command-line options
- [Every option](docs/options.md): the complete list, for reference
- [Measuring](docs/measure.md): system check, smallest period, real latency,
  benchmark, trace
- [Measured results](docs/results.md): latency, CPU load and where the time goes,
  on one machine
- [Rendering a WAV file](docs/render.md): reamping without a sound card
- [Troubleshooting](docs/troubleshooting.md)
- [Inside a model](docs/inside-a-model.md): what the 23 layers of an A2 capture
  do to your guitar, [with the
  sound](https://spinrad.github.io/nam-tui/listen/)
- [Glossary](docs/glossary.md)

**How it is made**

- [How we know it works](docs/engineering.md)
- [Architecture](docs/architecture.md)
- [Hardware test protocol](docs/hardware-testing.md) and results
- [Every page as text](docs/screenshot.txt)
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
  reads it blind, and another one audits the documentation. The blind review of
  0.3.0-dev.7 led to the fixes listed under 0.3.0-rc.1 in the changelog;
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
  Steven Atkinson. nam-tui measures the loudness of a model with the noise and
  the calculation of its trainer (MIT).
- Of the fifteen test models, one comes from Steven Atkinson's
  [NeuralAmpModelerCore](https://github.com/sdatkinson/NeuralAmpModelerCore)
  and three from [Mike Oliphant](https://github.com/mikeoliphant)'s
  [fork](https://github.com/mikeoliphant/NeuralAmpModelerCore) of it (MIT), and
  a fifth adds metadata to one of those; the others were generated or written
  for the tests.
- One test IR comes from the Puke Amp Asset Library, copyright © 2026
  [the RATLab](http://theratlab.org), https://puke.studio, licensed under
  [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). These models and
  this IR are test inputs only and are not shipped with nam-tui.
- libasound is linked dynamically (LGPL-2.1-or-later).

Direct dependencies are listed in `THIRD_PARTY_NOTICES.md`. The license texts of
the Rust dependencies, transitive ones included and build-only or test-only ones
excluded, are in `THIRD_PARTY_LICENSES.md`, with the NOTICE files they ship.
`Cargo.lock` lists every Rust dependency; the SBOM of the published archive
lists the ones used to build it.