# Changelog

All dates are UTC. Format: Keep a Changelog.

## [Unreleased]

## [0.4.0-dev.5] - 2026-12-31 "Der Finne" (pre-release)

### Added

- Amp, DSP, Cabinet and Audio pages: the selected line now has an explanation, then its default, next to that of NeuralAmpModeler-rs when it has the same setting.

The rest is what nam-tui still left out of NeuralAmpModeler-rs. Stereo comes later; [the list of every option](docs/options.md) says what else is missing, and why. All of it is off, or on what you had: the sound does not change until you do.

- Cabinet page: IR engine chooses [how a `.wav` IR is computed](docs/usage.md#the-engine-of-an-ir): our way, as before, or one of those of the engine, `AUTO`, `DIRECT`, or `BLOCKS` of 32 to 256 samples. The sound is the same; the CPU and the latency are not.
- DSP page: Resampler, [`MINIMUM PHASE` or `LINEAR PHASE`](docs/usage.md#the-resampler), for the models that do not run at 48 kHz.
- DSP page: Quality change, [`RELOAD` or `LIVE`](docs/usage.md#quality-change). With `LIVE`, a model that holds several sizes, like most A2, goes from one to another at once, without loading the file again, for you and for adaptive quality.
- DSP page: [Warm-up](docs/usage.md#warm-up) can be turned off, to load a model a little sooner and hear it start cold.
- DSP page: a fifth gate, [`CLASSIC (NAM-RS)`](docs/usage.md#the-noise-gate), the first one of the engine. Like `ECO`, it cuts and stops the amp model while you do not play, but you set its hysteresis, its hold and its fade.
- `--namb-layout`, with `--convert-namb`, writes [the weights in one of the two other orders](docs/usage.md#the-model-page) of the `.namb` format, for an LSTM model or for a WaveNet one from before A2. The sound is the same to the bit.
- `--engine-log` shows [what the engine reports](docs/usage.md#command-line-options) when it reads a file, builds a model or sets up the machine: in the log of the interface, or on stderr.

### Changed

- Gate type: `NAM-RS` is now called `NAM-RS (DEFAULT)`. Only the name changes.
- The engine is called NeuralAmpModeler-rs everywhere; `NAM-RS` is its short name on the screen.

### Fixed

- DSP page: the explanations disappeared with the gate `NAM-TUI`, whose settings fill the page, unless the terminal was tall. They now stay under the list, which scrolls.
- System page and `--check`: Sound servers says that the servers found are running, and that nam-tui does not use them. It always talks to ALSA directly.
- A `settings.json` that nam-tui cannot read, for a comma too many or because a later version wrote it, was replaced by the defaults when you quit. It is now kept as `settings.json.bad`, and the interface says that it was not read.
- Closing the window of nam-tui, losing its connection or shutting the machine down lost every change of the session. The settings are now saved as with `q`.
- A model or a preset asked for while another model was loading was forgotten, and nam-tui said that it was loaded: you could hear the amp of one preset with the settings of another. It now loads next, and the last one asked for wins.
- A saved model that moved is found again in the folders of `--models-dir`, at the start and for the presets; the log says where. Another file with the same name is no longer taken for it: its content decides, as for an IR.
- After a stall of the card, the header could go on showing `SCHED_FIFO` when the audio thread had lost it.

## [0.4.0-dev.4] - 2026-12-29 "Der Finne" (pre-release)

### Added

- Amp page: Output mode has a fourth choice, `NORMALIZED (NAM-TUI)`, the default of a new installation. nam-tui measures how loud each model is when it loads, instead of trusting the figure in the file, so that all come out at the same level. [With our guitar recording](docs/usage.md#model-gains-and-interface-level), the 29 amps of one library were up to 20 dB apart; now, about 4 dB. The Model page shows the measurement, in Details. The former `NORMALIZED` is now called `NORMALIZED (NAM-RS)`, and your settings and presets keep it. For a preset, load it first, then choose the new one and save it again.
- DSP page: Layers, with `--layers` on the command line, [plays the first layers of a WaveNet model only](docs/usage.md#layers), A2 or older, to hear what it is made of or to save CPU. It also works with `--render-wav` and `--bench`.
- Cabinet page: Normalize has [every way of the engine to set the level of an IR](docs/usage.md#the-level-of-an-ir), next to ours, now called `LOUDNESS (NAM-TUI)`: `LOUDNESS (NAM-RS)`, `RMS` and `LEGACY (-18 dB)` are new.
- Cabinet page: Low cut and High cut, [on the IR itself](docs/usage.md#the-cuts-of-an-ir): 12 dB per octave, no latency, and next to no CPU.
- DSP page: two more [gates](docs/usage.md#the-noise-gate) from the engine. `EXPANDER (NAM-RS)` turns the noise down without ever cutting it. `ECO (NAM-RS)` cuts, and stops the amp model while you do not play: with our A2 test model and an IR, a recording that is four fifths silence took a third of the CPU time, and a quarter at 4×. Gate hears makes the threshold of the three gates of the engine follow the Input gain, if you want it to.
- An IR that has moved, or changed name, is found again in the IR folders, by its content, for the settings and for the presets. Save a preset again to give it that memory; until then, its IR is found by name, if only one file has it.
- Model page: Save as .namb writes the model in the binary format of the engine: the same sound to the bit. A standard model from before A2 gets seven times smaller; most A2 files hardly change, because the format keeps the weights of a model with several sizes as text. `--convert-namb` does it on the command line. The page also shows the memory that the model takes.
- DSP page: DC filter and Limiter, [the last two steps of the sound](docs/usage.md#dc-filter-and-limiter), both off by default. The filter takes away the constant offset that some amps leave when you play without an IR. The limiter has two ways to deal with a sound that is too loud for the interface: `SOFT`, without latency, and `TRUE PEAK`, cleaner but 1.5 ms later. The meter still reads the level in front of it. Presets leave both alone.
- Documentation: [Inside a model](docs/inside-a-model.md) opens an A2 capture and follows your guitar through its 23 layers, and [an interactive page](https://spinrad.github.io/nam-tui/listen/) plays them one by one.

### Changed

- Oversampling keeps the tone of the model. It used to run the model faster than it was trained to: with our guitar recording, the A2 amps we tried changed by 11 to 21 dB in some part of the range at 2×, and by up to 32 dB at 4×. The change is now 0.02 dB at most. There is less aliasing too: on a high note (4186 Hz), it goes down by 9 to 16 dB at 2×, and by 14 to 26 dB at 4×, on those amps. **Presets at 2× or 4× sound different**, like the same model without oversampling: go over their settings. The CPU load is about the same at 128 frames, and 6 to 14% higher at 16 and 32 frames (measured on one A2 amp). Changing the factor is now a crossfade, without the short silence.
- Cabinet: a new installation starts with Normalize on `LOUDNESS (NAM-TUI)`, and the amp is about as loud with a cabinet as without. With `PEAK`, the former default, our guitar recording through an A2 amp and a real cabinet came out 13 dB louder than without the cabinet, and 41% of its samples clipped; none does now. Your settings and presets keep what they had. If `Clip` counts up with a cabinet, choose `LOUDNESS (NAM-TUI)`; for a preset, load it first, then choose `LOUDNESS (NAM-TUI)` and save it again. Without a `settings.json`, as when you only ever used `--headless` or `--render-wav`, the new defaults of Normalize and Output mode apply, and the level changes: with an IR, by about 12 dB down for Normalize alone.
- The engine is now NeuralAmpModeler-rs 5.0.0, and with the same settings it sounds the same. We played our guitar recording through the WaveNet, A2 and LSTM example models of NeuralAmpModelerCore, with the gains of the model file left out: it comes out as with dev.3, to the last bit, except for one A2 model where the rounding differs, 142 dB below the sound. What else differs:
  - Activation: `Fast` now acts on WaveNet models with tanh activations, such as the standard captures from before A2. It did nothing to them before. On a standard one, the difference is 63 dB below the sound.
  - The gains of the model file, Calibrate input and `NORMALIZED`, are more exact. They were off by at most 0.00003 dB, and could not go above 30 dB.
  - An IR that starts with silence, in a file that is not at 48 kHz, plays a few samples earlier: 0.1 ms for a file at 44.1 kHz. The bypass follows.
  - A WaveNet model whose condition comes from an LSTM now plays; it was refused. A `.namb` file whose header does not match its model is now refused, instead of being played wrong.
  - A stereo IR is still refused, with a message that says why.
- Documentation and Amp page: what the pad, the gain knob and the `INST`/`LINE` switch of your interface do to [Interface level](docs/usage.md#model-gains-and-interface-level), with the figures of a UMC202HD.

### Fixed

- Loading a preset no longer changes Interface level, on the Amp page or with `--render-wav --preset`: it describes your interface, not a sound. If one of your presets relied on its own level, it is now driven more or less hard: set its Input again.
- `Lat` no longer counts the block twice: it reads 0.7 ms less at 32 frames, 2.7 ms less at 128. The latency itself has not changed. What `--find-settings`, `--measure-latency` and `--metrics-json` call the estimate follows. It still leaves out the converters and the USB transfer, [3.1 to 3.4 ms on our card](docs/hardware-testing.md#measured-latency), now at every period.

## [0.4.0-dev.3] - 2026-12-28 "Der Finne" (pre-release)

The third step of 0.4: nam-tui looks at the machine and makes the most of it by itself. The sound is that of dev.2, and so are its [known issues](docs/troubleshooting.md#known-issues): the next step puts the levels and the oversampling right.

### Added

- Model page: when a `.nam` file does not declare its sample rate, the rate is shown as assumed. nam-tui plays such a model at 48 kHz, as before; if it was captured at another rate, its tone is off.
- Audio page: Transfer, `RW` or `MMAP`, chooses how blocks go to and from the card; `--transfer` does it for a session. `RW` stays the default. MMAP does not lower the latency, but [a fifth of the work of a block](docs/results.md#rw-or-mmap) is gone on our card, at 32 frames. `--trace` and `--metrics-json` say which one was used.
- Audio page: CPU sleep, with `--cpu-sleep` for a session, is how deep the CPUs may sleep between two blocks when Hardening is on: `LIGHT`, `NONE` or `DEEP`. [What each one costs and brings](docs/results.md#how-deep-the-cpus-sleep), measured.
- Audio page: Hardening has a third choice, `AUTO`, the default of a new installation: on when a CPU is isolated with `isolcpus=`, off otherwise, and the line says why. A setting saved by an earlier version stays `ON` or `OFF`, even if you never touched it: choose `AUTO` once. `--hardening` sets it for a session; `--rt-hardening` is still `ON`.
- With hardening, the audio thread takes a CPU isolated with `isolcpus=` by itself. `--rt-cpu` is only needed to choose another one. Where `taskset` or a service already limits nam-tui to some CPUs, it stays on those.
- The benchmark runs where you play: on the core that the audio thread would take, with the same limit on CPU sleep. Its report says where it ran and how fast the CPU was, at the end and at its lowest, and it warns when the CPU slowed down or when nam-tui is playing at the same time.
- Documentation: a page with [every option](docs/options.md): where it is in the interface, on the command line and in `settings.json`, and what NeuralAmpModeler-rs offers that nam-tui leaves out, with the reasons.

### Fixed

- Hardening no longer keeps idle CPUs spinning at full speed. They may now sleep lightly: on our laptop, 14 °C less, and they wake up as fast. `NONE` brings the former behavior back.
- After the computer had been suspended, the audio could stay silent while its core worked at full speed. nam-tui now restarts it.
- Audio page: when the card refuses a configuration, Real-time and Hardening go back to what is running, like the other lines, and a change you did not apply with `a` is no longer saved.
- Audio and System pages: after an audio restart, the audio core was listed as the one left to the other threads.
- The interface and the loader follow the audio core when it changes, for example when Hardening is turned on during a session: they stay off it.
- `--bench` without `--bench-cpu` reported the speed of CPU 0, wherever it ran.

## [0.4.0-dev.2] - 2026-12-28 "Der Finne" (pre-release)

The second step of 0.4: the noise gate, redone, and the levels around the amp.

### Added

- Amp page: Output mode replaces Normalise output, with a third choice, `CALIBRATED`: the level the captured gear put out, for the interface level you set. `NORMALIZED`, the former `ON`, stays the default, and `RAW` is the former `OFF`. The line says when the model does not declare the level a mode needs.
- Amp page: Guitar peak keeps the loudest your guitar has been, in dBu and dBFS at the interface, and where the model gets it. It says when the interface itself clips, which the input meter cannot see, and when the model gets more than it was trained on.
- DSP page: a choice of two noise gates, with Gate type. `NAM-RS` is the gate of NeuralAmpModeler-rs, applied after the amp: soft, with a threshold and nothing else. `NAM-TUI` is ours, redone: before or after the amp, with an attack, a depth, a detector that can ignore hum, and an automatic release, fast when you stop and slow when a note rings. Each gate keeps its own threshold, and the page says whether the gate is open.
- DSP page: `Enter` on Threshold listens to your guitar while you stay quiet for two seconds, and sets both gates just above your noise.

### Changed

- A new installation starts with `NAM-RS`. Your settings and presets keep the gate they had, now called `NAM-TUI`, with their values, but it does not sound quite the same: see Fixed.
- `NAM-TUI` fades at a constant rate in dB, and waits when the guitar comes back up during the fade, so beating strings no longer chop it. Release goes up to 1 s, and the thresholds from −100 to 0 dB.
- In bypass, a gate applied after the amp is left out, like the amp.

### Fixed

- The noise gate no longer softens your pick attack: after a silence, it used to fade in over the release time, 30 ms by default. Attack sets it now, at 1 ms.
- The noise gate does the same thing at every period; it used to measure the guitar once per block.

## [0.4.0-dev.1] - 2026-12-27 "Der Finne" (pre-release)

The first step of 0.4: the cabinet, redone.

### Added

- `←` and `→` on the IR line of the Cabinet page, and on Choose on the Model page, load the previous or the next file of the same folder.
- Cabinet: a `.nam` file works as a cabinet, next to `.wav` IRs. A `Linear` model costs no more than an IR; any other runs as a second model. It plays at the level of its file and must run at 48 kHz.
- `--ir PATH` works for a session, with or without the interface, and not only with `--render-wav`. It turns the cabinet on, and neither is saved.
- Cabinet: Normalize has a third choice, `LOUDNESS`, which brings the loudness of `.wav` IRs much closer together, to compare them. `PEAK` is the former `ON`, and stays the default.

### Changed

- Cabinet: an IR no longer adds latency. Its convolution used to be 64 samples late (1.3 ms); it now starts at once, at nearly the same CPU cost. The sound is the same.
- Presets: when the IR or the model of a preset is missing, the cabinet you hear stays, instead of leaving an amp without a cabinet. The status says so.

### Fixed

- Cabinet: without normalization, the level of an IR no longer depends on the sample rate of its file. An IR at 96 kHz used to play 6 dB too low, one at 44.1 kHz 0.7 dB too loud. If you set your output level around such an IR, set it again.
- Going from one preset to another no longer lets the bare amp through for a moment, when only one of the two has an IR: the amp comes in after its cabinet, and the cabinet leaves after its amp.

## [0.3.0] - 2026-12-27 "Finländaren"

The first stable version since 0.2.1. The program is the one of 0.3.0-rc.2: only the version number and the documentation change. This is what is new since 0.2.1; the sections of the pre-releases, below, have the details.

### Added

- See: a System page and `--check` that read the kernel, the hardware and the real-time settings, and say what to improve; a Model page; the log of the session (`l`).
- Measure: `--find-settings` finds the smallest period your card keeps, `--measure-latency` times the whole path with two cables, `--trace` records when each stage of each block ends, and nam-tui checks the rate the card really runs at.
- Play: when an unplugged card comes back, the session resumes. `Ctrl-O` opens a model or an IR from any folder. Calibrate input, Normalise output and Interface level set the gains nam-tui takes from each model's metadata.
- Without the interface, or without a sound card: `--headless` and `--render-wav`.
- `--rt-cpu` chooses the audio core, and `--device` takes a card's short name.

### Changed

- Options given on the command line apply to the session only, except the device: 0.2.1 saved them in the settings.
- `--check` has a new layout, and exits with 1 when it finds a blocking problem, such as a card held by another program.
- The documentation is split into short pages in `docs/`, and the first start opens models with the file browser instead of copying them into a folder.
- New page: [measured results](docs/results.md), with the latency, the load and the time of each stage on one machine.

### Fixed

- Changing the cabinet IR, the oversampling or the bypass no longer clicks or replays old audio.
- A saved model or IR that is missing is no longer forgotten, and a card that cannot be opened no longer replaces the saved one.
- Memory is locked only when the memlock limit is unlimited: with a lower one, loading a large model could abort nam-tui.

## [0.3.0-rc.2] - 2026-12-27 "Finländaren" (release candidate)

### Changed

- The documentation is brought up to date with what 0.3 contains: what a preset holds and when settings are saved, the roadmap, the architecture notes, and the latency figures of the README. The reconnection proposal, now implemented, is removed.

### Fixed

- A saved model or IR that is missing at start-up, for example on a drive that is not mounted, is no longer forgotten: nam-tui says that it is missing, starts without it and keeps it in the settings until another one is chosen.
- Loading a preset whose model is gone says so, instead of reporting the preset as loaded while the previous model keeps playing.

## [0.3.0-rc.1] - 2026-12-27 "Finländaren" (release candidate)

### Changed

- The quick start, the installation, first start, measuring and troubleshooting pages fill the gaps a first install runs into: the folder to go back to, zipped models, where the sound comes out, no sound without an error, and what happens without real-time permissions.

### Fixed

- Loading a preset saved with the cabinet off no longer turns it on, and a preset whose IR is missing no longer leaves the previous IR in place.
- `--measure-latency` sets the Input and Output settings to 0 dB while it measures: with low ones, it missed the pulses and blamed the cables. It also refuses to give a result when the card runs more than 1% below the requested rate, instead of printing wrong times.
- When the model reloads faster than the screen refreshes, a change of Calibrate input, Normalise output or Interface level made meanwhile is applied, instead of waiting for the next model.
- During a session, a card unplugged while nam-tui tries its formats is waited for, even if it had refused a format just before.

## [0.3.0-dev.7] - 2026-12-26 "Finländaren" (pre-release)

### Added

- `--measure-latency` measures the latency from the guitar input to the output, converters included, with two cables: 20 clicks with the chain bypassed, 20 through the model and IR, and the medians beside the header's estimate.
- A short guitar DI recording, `tests/fixtures/audio/guitar_di.wav`, which the tests render through several models. Use it to try `--render-wav` without recording anything.

### Changed

- The DSP page and the README describe Standard activations as the exact functions, without comparing them to another engine.
- The README is shorter: what nam-tui does, what it needs and a quick start. The details moved to [installing](docs/install.md), [using](docs/usage.md), [measuring](docs/measure.md), [rendering a WAV file](docs/render.md) and [troubleshooting](docs/troubleshooting.md).

### Fixed

- When the card is unplugged while new audio settings are being applied to it, nam-tui waits for it to come back, instead of reporting that the card refused the settings.
- When the card refuses every format, the error is the one from the attempt that got the furthest, not from the last format tried, which the card may never have supported.

## [0.3.0-dev.6] - 2026-12-25 "Finländaren" (pre-release)

### Added

- `--find-settings` finds the smallest period your card keeps with your model and IR, and offers to save it. It plays silence, tries periods from 256 frames down and confirms the best one for three minutes; after a failed confirmation it tries three periods before going up. A setting fails on any xrun, late cycle, playback timeout or dropped frame, on a block that takes 70% of its budget or more, when the card strays more than 1% from 48 kHz, or when the session stops or the card refuses it. It shows the chain's estimated latency, as the header does, and usually takes 5 to 15 minutes, twice as long with an IR. If nothing holds with your IR, it offers nothing.
- When the card is unplugged during a session, nam-tui waits and resumes the same session when it comes back (same model, IR and settings), including in `--headless`. It finds the card again by its name, even under another number. Settings changed while it waits are tried when the card is back; if the card refuses them, nam-tui goes back to the previous ones. The header shows `waiting`, and `--metrics-json` counts the reconnections.
- nam-tui measures the rate the card really runs at and warns when it falls short of the requested rate: some USB interfaces accept a small period they cannot keep (a UMC202HD at 16 frames runs at 36 kHz instead of 48 kHz, with no xrun). `--metrics-json` gives `measured_rate_hz`.
- `--headless` runs a session without the interface, for scripts and tests: it stops on Ctrl-C or after `--duration N` seconds, writes its metrics and trace as usual, prints a summary, and does not save settings. Tests run by hand through the `snd-aloop` virtual card carry a tone through the chain and check that a session's output matches `--render-wav` bit for bit.
- Interface level, on the Amp page, and `--interface-dbu`: the level your interface reaches at 0 dBFS, in dBu, used by the model's input calibration instead of the 12 dBu assumed so far. At 12 dBu nothing changes.
- `Ctrl-O` in the model list or the IR list opens a file browser, to open a model or an IR from any folder without adding it to the model or IR folders.
- The System page and `--check` show the kernel's clock source, with a warning on a slow one such as hpet: reading the clock then costs hundreds of nanoseconds or more, and the timings of `--metrics`, `--trace` and `--bench` come out longer. `--bench-json`, `--metrics-json` and the header of `--trace` files carry it too.

### Changed

- The README helps a first install more: the package commands for libasound, the values `ulimit` should print, a note for Debian without `sudo`, the models put in place before the first start, the input channel, how to get a 48 kHz DI track, the options it left out, and a commented `--render-wav` summary. A new [glossary](docs/glossary.md) explains the words the documentation uses.
- The README gives a udev rule that lets the `audio` group keep the CPUs out of deep idle states while nam-tui plays, and [hardware testing](docs/hardware-testing.md) gives what was measured on a real card.

### Fixed

- `--rt-cpu` accepts a CPU isolated with `isolcpus=`. The kernel leaves isolated CPUs out of the set every program inherits, so nam-tui refused the very core set aside for audio; it now adds that CPU to its own set before starting any thread.
- An IR loaded through a relative path is saved with its absolute path, so it loads again from any folder.
- A model, IR or model folder whose path is not UTF-8 no longer makes the whole settings save fail: that path is not remembered (one such model folder leaves the whole list of folders as it was saved before), and the rest is saved.
- An option that takes no value, such as `--no-rt`, refuses one (`--no-rt=yes`) instead of accepting it.
- When an IR fails to load, the error names the file.

## [0.3.0-dev.5] - 2026-12-20 "Finländaren" (pre-release)

### Added

- `--render-wav IN OUT` runs a WAV file through the same chain as a session, block by block, with no audio device, and writes the result as a 32-bit float WAV: for tests, reamping and comparing models or settings. `--preset`, `--ir` and `--raw-model-gains` go with it.
- Amp page: Calibrate input and Normalise output turn off the two gains nam-tui reads from each model's metadata; both stay on by default, as before. A change reloads the playing model, through the usual crossfade. Both are saved in the settings and in presets, and `--render-wav` follows them.

### Fixed

- The quality governor waits again before rising back to a level it has just dropped from (30 s, then longer): the reload that followed the drop used to clear that wait.
- During a crossfade between two models, the outgoing model now follows the same smoothed input gain as the incoming one.
- The first model to load while the sound is already playing fades in from the dry signal, instead of cutting in.

## [0.3.0-dev.4] - 2026-12-15 "Finländaren" (pre-release)

### Added

- Release archives include `THIRD_PARTY_LICENSES.md`, the license texts of the Rust dependencies and the NOTICE files they ship, generated with cargo-about by `scripts/update-licenses.sh`, and the documents the README links to: `AGENTS.md`, `CONTRIBUTING.md`, `RELEASING.md`, `SECURITY.md` and `CODE_OF_CONDUCT.md`.
- `scripts/check-links.sh` checks the relative links of Markdown files; the CI runs it on the repository, and `check-release.sh` on the release archive.
- `--trace PATH` records, for the first `--trace-seconds` of a session (10 by default), when each of the eleven stages of each block ends, into memory reserved beforehand, and writes it as tab-separated text when nam-tui exits, with a summary of each stage. Without `--trace`, the audio loop runs no tracing code.
- `--trace-report PATH` prints the summary of a `--trace` file again, and `--trace-export PATH` writes it as Chrome trace JSON, which Perfetto opens, with one slice per stage and the frames available at each wake-up. Neither opens the sound card.
- Model page: the delay the NAM trainer removed from the capture before training, as the file records it (calibrated or set by hand, or not detected, with the trainer's warnings). It is shown only: nam-tui does not use it.
- With `--trace`, the title of the screen shows `TRACE` while the trace records, then `TRACE full` or `TRACE stopped`, and the Log view says where the file will be written.
- `scripts/check-zero-cost.sh` checks, on the release binary, that the block processing without tracing reads no clock, with the two traced variants as a control; the CI runs it, and runs Miri on the trace module.
- `docs/engineering.md`: each guarantee, what enforces it and the command that replays it, and what is not proven.

### Changed

- `check-release.sh` stops when the release archive is missing, instead of skipping the archive checks: `--archive PATH` checks an archive elsewhere, and `--no-archive` skips those checks on purpose.
- Options given on the command line apply to the session only and are no longer written to `settings.json`, except the device. A `--no-rt` given once used to stay in force after real time had been fixed.
- `env-check.sh` only warns when `/dev/snd` is missing, so it can run on a build machine without a sound card, and it works from any directory.
- Documentation: building from source on a fresh Debian, Ubuntu or Fedora, real-time permissions with their commands, `<CARD>` in every example, a release procedure a third party can follow, and the corrections of an independent audit of the documentation.
- In a release archive, `run-bench.sh` runs the benchmark itself and writes `bench-<UTC time>.json` in the current directory; the archive no longer has a `scripts/bench.sh`, which differed from the one in the repository.
- `--metrics-json`: the input, inference, cabinet and output times now follow each other without gaps, from the end of the capture read to the end of the conversion for playback. Without `--metrics`, the audio loop no longer reads the clock or an atomic flag for these timers; with it, it reads the clock five times per block instead of eight.
- `--metrics-json` no longer writes the `metrics_enabled` field: the file only exists with `--metrics-json`, which turns metrics on, so the field was always `true`.
- `docs/screenshot.txt` says that its screens are drawn from made-up data.
- Several tests could not fail; they now check what their names say.
- Dependencies: `serde_json` 1.0.157, for RUSTSEC-2026-0649, RUSTSEC-2026-0650 and RUSTSEC-2026-0659, and `serde` 1.0.230, as 1.0.229 was withdrawn. nam-tui was not exposed: none of the three advisories applies to the way it reads model files (the `raw_value` feature is off, and no map has boolean keys). The update keeps `cargo deny` and `cargo audit` clean.
- `docs/ROADMAP.md` rewritten after an independent review: what 0.3 has done and has left, and a 0.4 that redoes the impulse responses, the gain chain and the interface.
- The README says that the allocation counter covers the processing loop, and names the one state shown only by colour.
- The README states the two level gains applied to every model, with the ranges measured on 136 files; the roadmap now plans stereo output for 0.4 and two level switches before 0.3.0.
- `docs/engineering.md` and the roadmap give the figures of a full mutation run on this version's code.

### Fixed

- Cabinet: switching the cabinet off during an IR change now fades it out at once, instead of waiting up to about 190 ms for the change to finish. The IR you chose last is the one that comes back when you switch it on again.
- `--check` reports the device it is asked to check, and fails when that device does not exist or cannot both capture and play; it used to show only unknown lines and exit with 0.
- The audio thread's TID on the Audio page and in `--metrics-json` is now the kernel thread ID, usable with `chrt -p` or `perf`; it used to be a `pthread_t` value.
- Arrow keys no longer remove the IR or open a selector: actions run only on Enter. On the Audio page, Hardening now toggles with the arrows, like Real-time.
- The preset name field accepts 64 characters, as its message says; accented names used to be cut earlier.
- Bypass: the dry signal now lines up with the processed one when the impulse response starts with silence or was resampled, and when the model runs at another sample rate than the card. These delays are measured in the guitar band when the IR or the model loads; before, the first was left out, and the second was taken from a figure that was 5 samples too high for a 44.1 kHz model on a 48 kHz card. The latency shown in the header includes them.
- The title of the screen no longer loses its last letters in narrow terminals such as 60 × 18: its tagline is left out when it does not fit.
- Model page: the Memory line is gone. It read 0.0 MiB for every model, and the figure the engine offers is the size of a structure, not of the model's weights.
- A model load refused because another one was running could make nam-tui forget that the running one was a quality change, and skip resetting the adaptive mode when it finished.
- After a failed model load, the header showed the file that failed while the previous model kept playing; it now shows the model that plays.
- A panic on the audio or loader thread no longer touches the terminal while the interface is still drawing: its message is kept and printed once nam-tui has restored the terminal.
- During the 10 ms crossfade between a model that needs the resampler and one that does not, the dry delay now follows the slower of the two chains; the oversampling delay of the other model used to be dropped.
- `--check` and the System page look for a program holding the sound card on the requested device only; a sound server playing to another output of the same card, such as HDMI, no longer makes them report the card as busy.
- An IRQ CPU list that cannot be read is now reported as unknown, as the 0.3.0-dev.3 notes already said; it used to count as an empty list and pass.
- On a PREEMPT_RT kernel, the System page no longer suggests adding `threadirqs`: its interrupts already run as threads.
- At 60 × 18, the help can be scrolled and the save-preset window shows all its text.
- With `NO_COLOR`, the selected row of the System page is shown in reverse video, as on the other pages.
- The engine state is written as text in every layout, not only in the medium one.
- Loading a preset whose IR cannot be loaded now says so, instead of only "Preset loaded".
- The Details panel no longer scrolls past its last line.
- Text from model files is cleaned of every Unicode format character; a few, such as U+061C, used to get through.
- The model filter counts its 128-character limit in characters, not bytes.
- The IR folder scan stops at the same depth and entry limits as the model scan; it used to stop only after finding 5,000 files.
- Long text fields from a model file are cut on a character boundary instead of ending with a replacement character.

## [0.3.0-dev.3] - 2026-12-05 "Finländaren" (pre-release)

### Added

- Model page: what the file declares (name, author, gear, levels, loudness, training error), what was read from it, its measured cost as a share of the block, and the calibration applied, in a Details view that scrolls.
- Model selector: the selected file's declared metadata is shown before you load it.
- `--metrics-json` also reports the p50, p95 and p99.9 block times.
- Log view: press `l` to read back the last 64 messages of the session, including the start-up messages that only flash by in the status bar.
- `--device` takes short forms: a card name (`U192k`), a card number (`4`), or either one followed by a device number (`U192k,1`). Settings and presets always store the full `hw:` form, which 0.2.1 also reads.
- When the sound card cannot be opened, the log lists the cards that can both play and record, by name.
- Every script in `scripts/` has a `--help` and refuses arguments it does not use.

### Changed

- Header: each counter has the same name in every layout that shows it (`Lat`, `Xruns`, `Clip`, `Loads`, `Audio alloc`), and the help explains each pair of numbers.
- Signal panel: the level label sits left of the bar instead of in the middle of it.
- The audio loop, the functions it calls, and the functions called between the start of the audio streams and the loop are checked at build time: clippy refuses a list of calls that allocate, format, lock or block, including ALSA's own allocation functions. A list cannot name everything (cloning a `String`, `to_vec`, code inside NeuralAmpModeler-rs or libasound); at run time, the allocation counter still sees every Rust allocation on the audio thread, dependencies included.
- Audio page: the card picker saves the card by name (`hw:CARD=U192k,DEV=0`) instead of its number, which changes when another audio device appears, and highlights the card in use.
- Setting labels have a column as wide as the longest one; `Adaptive quality` no longer runs into its value.
- `--check` and the System page: any finite memlock limit is a warning, since nam-tui locks memory only when the limit is unlimited; with `--no-rt`, memory locking and the scheduling policy are reported as off on purpose, not as problems.
- Help, footers and selectors name the keys that really work (`Backspace`, `Enter`, `F5`, `Shift`), and the status bar keeps its help line when several messages arrive.
- `--help`: the period keeps the buffer's number of periods, saved settings replace the defaults, and every line fits in 80 columns.

### Fixed

- Bypass: switching the cabinet on or off, loading an IR with a different latency or changing oversampling while bypassed no longer makes the bypassed signal jump or drop out for a moment. The dry delay now follows the chain only while the dry signal cannot be heard.
- Oversampling: the switch is now faded before the cabinet. The new oversampling filters start from silence, and the cabinet's impulse response could carry that start-up past the end of the fade.
- Cabinet: a new IR, or an IR switched back on, first runs silently for its own length, up to 8192 samples (about 170 ms), before it is faded in; before, the fade could mix in the start-up of its convolution. For a longer IR, the end of its tail is still building up when the fade starts.
- Start of a session: everything that allocates, locks or logs now happens before the audio streams start (only a refused `SCHED_FIFO` is logged afterwards, from normal scheduling), and the audio thread switches to `SCHED_FIFO` last, just before its loop. This work used to run in real time after the streams had started, eating into the two periods of silence that cover the start.
- Memory is locked only when real time is requested and the memlock limit is unlimited. With a finite limit, locking all future memory could make a later allocation fail and abort nam-tui, for example when loading a large model; the log now says why memory was not locked.
- After recovering from an xrun, the scheduling policy on screen is the one the audio thread really has, and a notice appears if `SCHED_FIFO` could not be restored.
- `check-release.sh`: a `grep` that cannot read its input now fails the check instead of passing, and the manifest path check no longer misses a bad path in a long manifest.
- Audio page: the RT selection line shows `none` when no core was selected (hardening off, before the first session, or after a failed selection) instead of empty fields.
- With `NO_COLOR` set, the selected row of a list is shown in reverse video; it was invisible because background colors are not drawn.
- On the Linux console, which has no alternate screen, text left on screen before nam-tui started no longer shows through the interface, and the interface no longer stays on screen after exit.
- Audio page: the hardening and RT selection lines are no longer cut off when hardening is on, and the hardening line, now labelled `Applied`, lists the steps the session actually got and those that failed, instead of repeating the setting.
- Model page: the metadata line was never visible; the page now shows a summary that fits.
- Recovery after an xrun no longer allocates memory inside ALSA: the software parameters are allocated once, when the device is opened.
- System page and `--check`: a CPU list in sysfs that cannot be read is reported as unknown instead of empty, and CPU lists are bounded (1024 CPUs, 64 KiB) as in NeuralAmpModeler-rs.
- Only a card that really ran is saved at exit or in a preset: a card that failed to open no longer replaces the saved one.
- `nam-tui --help=1` no longer panics, `--help` and `--version` no longer read `settings.json`, and combining `--check`, `--list-devices` and `--bench`, or giving `--bench-cpu` without `--bench`, is refused instead of silently ignored.
- Exit codes: nam-tui exits with 1 after a fatal audio engine error, when `--metrics-json` could not be written, when `--check` finds no usable card, and when `--list-devices` finds no card. A settings file that cannot be written is reported once the terminal is restored.
- `--check`: an unreadable kernel version is unknown, not a failure. System page: unreadable interrupts say so instead of claiming there is no PCI controller, and the summary counts the checks that could not be read.
- Scripts: the snapshot's `run.sh` passes your arguments to `--check` too, both `run.sh` check the whole x86-64-v3 instruction set, `check-release.sh` refuses a tag that does not match `Cargo.toml`, and `build-release.sh` checks the SBOM tools before building and says where its default tag comes from.
- Model page: the validation ESR was labelled `Training ESR`.
- `docs/screenshot.txt`: the System page shows labels instead of internal identifiers.

## [0.3.0-dev.2] - 2026-12-02 "Finländaren" (pre-release)

Second pre-release of 0.3 "Finländaren". It removes clicks and stale audio on
transitions (cabinet IR changes, bypass, oversampling changes), several of
which are also present in 0.2.1, and makes the measurements trustworthy before
the measurement work starts. 0.2.1 remains the stable version.

### Added

- Full-screen snapshot tests of the interface (text only): every page, the
  popups that do not depend on the machine, engine states, alerts and the
  layout size thresholds.
- Tests for telemetry percentiles and CPU load, the noise gate, FTZ/DAZ, the
  latency estimate, settings and presets, ALSA error classes, engine messages,
  kernel preemption parsing and key handling.
- `scripts/build-release.sh --list` lists the published releases, and any
  release can be rebuilt from its tag, taken from the public repository by
  default (`--from` for another clone). 0.2.1 rebuilds byte for byte, archive
  included.
- Transition tests for the cabinet, oversampling, bypass and the end of an
  audio session; tests for every sample format conversion.

### Changed

- The interface code is split into small modules. No behaviour change.
- `scripts/build-nightly.sh` is now `scripts/build-snapshot.sh`; snapshot
  versions look like `0.3.0-dev+20261201.abcdef0`.
- Script messages are in English.
- `scripts/check-release.sh` reads the user, host and paths to look for from
  the build machine instead of listing them, searches the raw bytes of the
  binary and every file of the archive, and skips the search for a local
  build.
- Documentation: roadmap rewritten, build section of the README, latency
  estimate described as implemented, credit to Mike Oliphant for the test
  models.
- Changing oversampling while playing goes through a short fade (10 ms down,
  10 ms of silence, 10 ms up) instead of a click.
- Cabinet: a new IR, or an IR switched back on, first runs for its partition
  latency at zero weight; IR changes wait until the current transition has
  finished.
- Block-time statistics restart with each audio session, and `--metrics-json`
  reports the settings of the session actually running.
- `--bench`: the field called `ns_per_sample_p95` was the worst of five passes;
  it is now `ns_per_sample_worst_pass` (bench schema 3).

### Fixed

- Cabinet: removing or replacing an IR no longer replays the old IR's tail;
  changing the IR while the cabinet is off no longer applies it for 10 ms; an IR
  switched back on no longer replays old audio; a second IR change within
  10 ms no longer cuts the previous IR off.
- Bypass: the dry delay line no longer replays stale audio.
- Changing oversampling no longer clears the dry path, which clicked even with
  a resampled model or no model.
- Audio thread: building an ALSA error no longer allocates, and the end of an
  audio session (error formatting, logging, closing ALSA) no longer runs under
  `SCHED_FIFO`.
- A captured NaN or infinite sample is replaced by silence and reported; it no
  longer silences the model until it is reloaded.
- Presets: values are bounded like the engine bounds them, an invalid device is
  ignored, the 64-character name limit counts characters, a `.json` suffix is
  accepted and only regular files are listed.
- `q` closes the help, like Esc.
- Settings: an empty or relative `XDG_CONFIG_HOME` is ignored, and settings and
  presets are written through a unique temporary file that is synced and
  cleaned up.
- The audio thread gets its original CPU affinity back when RT hardening is
  switched off.
- The loader is the only writer of its progress message.

## [0.3.0-dev] - 2026-11-29 "Finländaren" (pre-release)

Pre-release of 0.3 "Finländaren": it works on our machine, it is not finished. Measurements and tuning are still to come; 0.2.1 remains the stable version.

### Added

- System page (after Presets): kernel preemption model, isolation parameters on the kernel command line, CPU governor, SMT, C-states, transparent huge pages, the sound card's interrupts (vectors, affinity, threads), the audio core, real-time limits, memory locking, the audio thread's policy, who holds the card and which sound servers are running. Each line has a status and, where it helps, a recommendation. The page only reads: nam-tui never changes system settings.
- `--check` prints the same report, including the audio core NeuralAmpModeler-rs would choose when hardening is on; `--check --json` prints it as JSON.
- `--rt-cpu N` chooses the audio core. It requires `--rt-hardening`, and it is refused if the CPU is not available to the process.

### Changed

- `--check` uses one layout and ends with a summary that counts warnings and tips. It exits with an error only on a blocking problem, which now includes the card being held by another program.
- On the Audio page, the period moves through common sizes (8, 16, 24, 32, 48, 64, 96, 128 ... 1024) instead of a fixed step of 16 frames.
- The Audio page shows the reason for the audio core choice and the housekeeping CPUs in plain words.

### Fixed

- French strings left in the interface, in `--list-devices` and in `--check`.

## [0.2.1] - 2026-11-28 "El Finlandés"

### Fixed

- `SharedText` (status messages shared between threads) could return a torn
  value on weakly ordered CPUs: the writer now issues a release fence before
  writing the bytes, and the reader an acquire fence before re-reading the
  sequence. Found by Miri; no effect on x86 in practice.
- Gain changes are now smoothed per sample during a transition, so turning a
  gain no longer produces audible steps with 512- and 1024-frame periods. At
  rest the gain is applied exactly as in 0.2.0 (bit-identical output).
- Retired models and IRs are no longer leaked when the return queue to the
  loader is full: they are parked and handed back on later blocks. A
  `retired_leaks` counter reports the last-resort case.
- FTZ/DAZ are checked on every block and restored if something cleared them
  (`ftz_restores` counter).
- The DSP load graph used an automatic scale, so any constant load filled the
  whole graph; it now uses a fixed 0–100 % scale.
- Level meter labels in the header, and the quality display for models whose
  quality cannot be adjusted.
- `--check` now verifies the kernel version (6.3 or later) instead of only
  printing it, compares `RLIMIT_RTPRIO` with the requested priority, and exits
  with a non-zero status when a check fails.
- An internal helper that dereferenced a raw pointer is now an `unsafe fn`, and
  the libasound error callback pointer is atomic on the C side.
- README: wrong NeuralAmpModeler-rs link, stale notes, the IR directory
  (`~/.local/share/nam/irs`), the `--rate` description (models at other rates
  are resampled) and the expected glibc error message.

### Changed

- The interface, command-line help, messages, scripts and documentation are in
  English.
- `--list-devices` shows stable card names (`hw:CARD=<id>,DEV=<n>`), and the
  examples use them.
- `--help` fits in 80 columns and lists the default model, IR, settings and
  preset locations.
- `run.sh` checks for AVX2 and FMA before starting the binary.
- The README and the documentation were rewritten and checked against the
  code.

### Added

- `AGENTS.md`: rules for coding agents, including the real-time constraints.
- A `SAFETY` justification for every `unsafe` block; undocumented `unsafe`
  blocks and unsafe operations in `unsafe fn` are now compile errors.
- Tests: bit-exact constant-gain reference, identical smoothing time on every
  path, no gain steps on a 12 dB change, retirement queue saturation, fixed
  scale of the DSP load graph.
- CI: shellcheck on the scripts.

## [0.2.0] - 2026-11-26 "El Finlandés"

### Added

- Migration to NeuralAmpModeler-rs 4.0.0, with WaveNet, LSTM and slimmable
  Container models covered by fixtures.
- Optional per-stage metrics (`--metrics-json`) and a deterministic offline
  benchmark (`--bench`, `scripts/bench.sh`).
- Frozen audio references and allocation audits for the full block path.
- Self-contained integration fixtures (Linear, WaveNet, LSTM, Container).
- CI (format, clippy, tests, deny, scoped Miri) and reproducible release tooling.

### Changed

- Adaptive quality: user ceiling, 10 s hold, 30 s to 600 s exponential backoff,
  and SlimOverride honored even when adaptation is off.
- Click-free model fades with 2x/4x oversampling and per-model X2/X4 engines.
- Model and IR survive buffer/period changes; the ALSA session is recreated
  without losing settings.
- Host license changed to BSD-3-Clause; libasound and fixture notices completed.

### Fixed

- `desired_model` is no longer published before the load is accepted.
- Concurrent `SharedText` writes cannot expose partial text.
- UI rollback is armed when audio configuration is refused.
- Model fades with oversampling no longer click.
- The outgoing model keeps its own input calibration during a fade.
- DSP load uses counter deltas, not a cumulative average.
- X2/X4 engines are no longer shared between models.
- ALSA recovery hardened (xruns, `ESTRPIPE`) and IR queue cleanup fixed.

### Known limits

- No hot USB reconnect after disconnect; restart the application.
- Linux kernel >= 6.3, glibc >= 2.39, x86-64-v3 only.
- No calibration, MusicalNoiseGate or silence detection.
- Partial hardware ALSA tests; `snd-aloop` local only.

## 0.1.0 - 2026-11-25

- First version (unpublished).

[Unreleased]: https://github.com/Spinrad/nam-tui/compare/v0.3.0...HEAD
[0.3.0]: https://github.com/Spinrad/nam-tui/compare/v0.2.1...v0.3.0
[0.3.0-rc.2]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-rc.1...v0.3.0-rc.2
[0.3.0-rc.1]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev.7...v0.3.0-rc.1
[0.3.0-dev.7]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev.6...v0.3.0-dev.7
[0.3.0-dev.6]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev.5...v0.3.0-dev.6
[0.3.0-dev.5]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev.4...v0.3.0-dev.5
[0.3.0-dev.4]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev.3...v0.3.0-dev.4
[0.3.0-dev.3]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev.2...v0.3.0-dev.3
[0.3.0-dev.2]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev...v0.3.0-dev.2
[0.3.0-dev]: https://github.com/Spinrad/nam-tui/compare/v0.2.1...v0.3.0-dev
[0.2.1]: https://github.com/Spinrad/nam-tui/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/Spinrad/nam-tui/releases/tag/v0.2.0
