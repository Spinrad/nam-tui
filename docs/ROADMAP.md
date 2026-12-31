# Roadmap

nam-tui is a personal project. This roadmap shows direction, not commitments:
the order changes whenever a measurement disagrees with us, which is often.
There is no calendar either. A version ships when what it contains is
measured, clean and documented, not on a date.

## Goal

A guitar amp modeler in a Linux terminal that exposes **every** option of
NeuralAmpModeler-rs and the Linux real-time tuning around it (scheduling, CPU
isolation, IRQ thread priorities), measures what each of them really changes,
and eventually runs on embedded hardware.

In the long run: a Swiss Army knife around the NAM engines, still in a terminal.
Play, measure, compare, record.

It is a learning project. The point is to understand why a guitar processor
glitches, not just to make it stop. Two rules keep it from growing into a
spaceship:

- every new feature either measures something or fixes a defect found while
  playing;
- nothing goes on screen unless it changes the sound or the latency.

## How we work

Slowly, and with receipts. What we check, and how you can check it again, is
in [How we know it works](engineering.md).

- **Read before writing.** Every feature starts as a read-only study: what the
  code does today, file and line, what the engine already offers, what could
  go wrong. Code comes after the study has been checked.
- **Measure before believing.** A number without a source is not shown, an
  estimate is labeled as one, and the worst case counts more than the
  average. A measurement publishes its method and its limits before its
  figures.
- **A claim needs a test.** A bug fix comes with a test that fails when the
  bug is put back. Expected values are worked out by hand, never copied from
  what the code happens to print.
- **Let the compiler check what it can.** Functions on the audio thread may not
  call anything on a list of calls that allocate, format, lock or block: clippy
  fails if they do, and a run-time counter catches the allocations
  a list cannot name. The library exports only what the binary and its
  integration tests use, so dead code shows up as a warning.
- **Tools, not oracles.** Most of the code is written by AI agents. A suggestion
  is never accepted because an agent made it, and a good idea is never rejected
  because an agent made it: either way, it is checked in the code and measured.
- **Small steps.** Short batches, one commit each, one report each, and a stop
  whenever a rule cannot be followed.
- **NeuralAmpModeler-rs is used as published.** Never patched, never forked.
  If something looks wrong in the engine, it goes upstream as an issue.
- **Options rather than verdicts.** When two treatments are both defensible,
  both become options, and the default stays what you hear today until a
  measurement settles it.

## Questions we are exploring

This is also a lab notebook. Some of the questions driving the work:

- How much of the latency is the buffers, and how much is the converters and
  USB? Nobody tells you; a loopback cable will.
- How low can a USB interface go on a stock distribution kernel, and what
  does each tuning step (preemption, IRQ threads, CPU isolation, C-states)
  actually buy, measured one at a time?
- What does the terminal's own redrawing cost the audio thread?
- Is the level reaching the model the level it was trained at? With which
  guitar?
- Which gate do you forget about first, the engine's or ours? Ours used to
  soften the pick attack; the measurement said so, and it was fixed. The rest is
  for the ears.
- Which effects can share the audio thread with a neural amp model without
  breaking the budget?

Some answers will be boring. Those get written down too. Here is one: a neural
amp model has no single "latency". Its response peaks a few samples late, by an
amount that moves with the input level, and a capture blended from two
microphones can have two. So nam-tui does not shift the dry signal by a model's
delay; it may show the peak later, as a property of the capture.

## 0.3 "Finländaren" — see, measure, harden

The big one, released as 0.3.0 after seven `dev` pre-releases and two release
candidates. It took longer than planned, on purpose.

Completing the engine's options and the tuning helpers moved to 0.4, so that
0.3 ships measured, tested through ALSA and robust.

### See — done

- A read-only **System** page and `--check` (with `--check --json`): preemption
  model, boot parameters, governor, SMT, C-states, transparent huge pages, the
  sound card's interrupts, the audio core, real-time limits, memory locking,
  sound servers holding the card.
- `--rt-cpu N` to choose the audio core yourself, validated instead of silently
  ignored.
- A **Model** page: what the file declares, what was read from it, its
  measured cost as a share of the block, the calibration applied, and the
  delay the trainer removed from the capture.
- On the Amp page, one switch for the model's input calibration, one for its
  output normalization, and the level of your interface.

### Measure — done

- **`--trace`**: when each of the eleven stages of each block ends, recorded
  into memory reserved beforehand, written when nam-tui quits, read again with
  `--trace-report`, opened in Perfetto with `--trace-export`. Off by default,
  and then it costs nothing: a script checks the block processing in the release
  binary.
- **The bypass lines up with the processed signal**: the delays of a resampled
  or late-starting impulse response and of the engine's resampler are measured
  when they load, instead of trusted.
- **A hardware bench**: a first version. `--find-settings` finds the smallest
  period your card keeps with your model and IR; a setting fails on any xrun,
  late cycle, playback timeout or dropped frame, on a block that takes 70% of
  its budget or more, or when the card strays more than 1% from 48 kHz, or when
  the session stops or the card refuses it. Sweeping the model quality, the
  activations and the oversampling waits for 0.4.
- **The rate the card really runs at**: measured during every session. Some USB
  interfaces accept a small period they cannot keep, with no xrun reported.
- `--measure-latency`: the real latency with two cables, chain bypassed then
  through the model and IR, beside the header's estimate
  ([results](hardware-testing.md#measured-latency)).
- Method and figures: [hardware-testing.md](hardware-testing.md).

### Harden — done

A guitar processor should survive a yanked cable and an xrun in the middle of a
song.

- USB hot reconnect after `ENODEV`: the engine waits for the card and resumes
  the same session ([how](architecture.md#recovery)). Checked on a Behringer
  UMC202HD.
- A WAV-to-WAV mode: `--render-wav` runs a WAV file through the whole chain, for
  tests and reamping. The tests render a short DI recording of a real guitar.
- A headless mode: `--headless` runs a session without the interface, for
  scripts and tests.
- Loopback (`snd-aloop`) tests, run by hand. One opens the streams, recovers
  them and opens them again; one checks that a tone comes back at the right
  pitch and level; one checks that the output matches `--render-wav` bit for
  bit; one checks that `--measure-latency` says so when no pulse comes back.

## 0.4 "Der Finne" — the sound path, redone, and a new interface

Studying how the reference NAM implementations handle impulse responses and
levels showed that ours deserves a redesign, not patches. It moves to 0.4,
together with the gain chain, which touches the same code.

The order of what is left: the new engine and the levels first, then everything
that needs the interface to drive the audio engine (the Measure page, gapless
presets, recording), and the new interface last.

### Left over from 0.3

- **Kernel events next to ours**: bpftrace scripts that record interrupts,
  wake-ups and USB completions on the same clock as `--trace`, merged after the
  session. nam-tui itself gets no probe and no privilege.
- How much the interface itself costs (a terminal redrawing is noise for the
  scheduler too).
- The loopback tests in CI, if the runners allow it, with forced xruns.
- Crash reports from the engine's diagnostic bundle (a panic already restores
  the terminal).
- Respecting the engine's threading contracts to the letter.

### Complete the engine

An inventory of the NeuralAmpModeler-rs 4.0 public API found that nam-tui
exposed 12 settings out of 41 configuration entities. The goal was *every*
option. Oops. Catching up, except the gain chain and the impulse responses,
which have their own part below:

- Skipping inference when the gate is closed
  ([done](usage.md#the-noise-gate), with the engine's own gate for that).
- Memory-mapped ALSA transfers as an option
  ([done](measure.md#rw-or-mmap)), with the measurement against the current mode
  ([done](results.md#rw-or-mmap)).
- The engine's own telemetry, compared with ours.
- Using the engine's helpers where we had reinvented them (CPU lists, IR
  validation, error codes, crash diagnostics).
- One list of every option, checked against the interface, the command line,
  the settings file, the help and NeuralAmpModeler-rs, with the reason for each
  engine option left out (done: [every option](options.md)).
- **NeuralAmpModeler-rs 5.0**, published on 28 December 2026 (done). The switch
  came alone, with its sound compared with that of 4.0. What it brings came
  after, one piece at a time (done, except stereo).
- A warning when a model does not declare its sample rate, and 48 kHz is
  assumed (done).

### Tune

- **Hardening on `AUTO`**: nam-tui notices a kernel started for real-time audio
  and uses it, with nothing to type (done).
- **The benchmark where you play**: on the audio core by itself, with the
  conditions of the run in its report (done).
- **`--compare`**: any option against itself with another value (`RW` and
  `MMAP`, CPU sleep, hardening), one after the other and several times over, then
  a table and a verdict, *no difference* included.
- **The machine at a glance**, on top of the System page: ready for real time or
  not, which CPU plays, which ones do the rest, and what is missing.
- **A Measure page**: finding the period, the real latency, the benchmark,
  `--compare` and the trace, started from the interface instead of the command
  line, with their progress. The last results stay on the page, with their date
  and settings, so that two runs can be compared.
- **The speed of the audio CPU**, on the System page and in `--check`, with a
  warning when it stays far below normal while nam-tui plays. Our own laptop
  [did that to us](results.md#when-the-cpu-gives-up), and nothing on screen said
  so.
- An **(i)** button on every System page line: what the setting does, why it
  matters for audio, how to read it, how to change it now, how to make it
  permanent, the risk and how to undo it.
- A separate tuning script, run as root on purpose and with big warnings:
  dry run by default, explicit apply, undo. Live changes only (governor, IRQ
  priority and affinity, USB autosuspend, C-states, transparent huge pages…),
  gone at reboot. Permanent settings and boot parameters are shown, never
  written. nam-tui itself never runs as root. The bots asked again. Still
  *non*.

### Levels and oversampling, put right

A talk with the developer of another project showed us a few blind spots. We
checked them in our code, and most were real. Until they are fixed, [here is
what to know](troubleshooting.md#known-issues).

- **A test of the sound you get by default** (done): a guitar, a real amp model,
  a real IR and the settings of a new installation, checked for clipping, level
  and tone. It came first, and failed: half of the samples clipped in the two
  loudest seconds.
- **IRs at a sane level** (done): Normalize starts on `LOUDNESS` on a new
  installation. `PEAK`, the former default, can add more than 10 dB and clip the
  output. Saved settings and presets keep theirs.
- **The Interface level belongs to the interface** (done), not to a preset:
  loading a preset no longer changes it.
- **`Lat` without the block it counted twice** (done). What is left between it
  and [the cable](hardware-testing.md#measured-latency) is now the same at every
  period: the fixed part of the card.
- **The pad and the input switches of your interface** (done), explained [where
  you set its level](usage.md#model-gains-and-interface-level). Later, maybe, an
  interface recognized by its USB identifier, with the levels of a published
  table, if its author agrees.
- **Loudness measured, not believed** (done): `NORMALIZED` trusted the figure
  written in the model, and the way it is computed has changed. nam-tui now
  measures each model when it loads, on a new installation; the figure of the
  file stays as a choice.
- **Oversampling that keeps the tone** (done). A model used to run at a higher
  rate than the one it learned, which moved its response up by an octave at 2×
  and two at 4×. The engine now has a better way, which replaced ours: two or
  four copies of the model share the work, each at its own rate.
- **An output limiter and a filter against DC** (done), as options, off by
  default. They came once the levels were right, and the meter reads the level in
  front of the limiter: a limiter that hides a wrong level fixes nothing.

### The sound path

- **Impulse responses, redone**: a cabinet without latency (done: the engine
  already had the convolver), a level that does not depend on the IR's original
  sample rate (done), cabinets in `.nam` format (done), previous and next IR in
  the folder (done), `--ir` for a session (done), IRs of similar loudness
  (done). An active IR never lets the bare amp through when it changes or fails
  to load (done).
- **The gain chain, adjustable**: today nam-tui applies the model's calibration
  for your interface's level (12 dBu unless you enter yours), with normalized
  output; the Model page shows it, and the Amp page turns each part on or off.
  The Raw / Normalized / Calibrated output modes and the peak of the guitar, at
  the interface and at the model, are done. Next: a setup page
  that shows the chain layer by layer: interface (dBu at 0 dBFS), model (the
  level it was trained at), guitar (an optional trim per guitar), preset.
  Interface calibration with a loopback cable, guided guitar level measurement.
  Saved settings stay exactly what you hear today.
- **The noise gate, redone** (done): the four of the engine, or ours, before or
  after the amp, and a threshold that sets itself above your noise.
- **A library of models and IRs**: give it folders, nam-tui reads what each
  file declares and measures what it can (cost, response peak, calibration),
  then lets you search and filter. The files stay the truth. A model or an IR
  that has moved is found again (done).
- **Packs of free IRs, from the library**: choose a pack published under an open
  license, such as [the one our tests use](usage.md#first-start), and nam-tui
  downloads it, with its license.
- **More from an IR**: a low cut and a high cut (done), and several IRs blended into one
  when they load, which costs no more to play than one.
- **A new interface**: a layout designed from text mock-ups at 120 × 40 and
  80 × 24, meters with a dB scale, peak hold and a clip light, shown next to the
  calibration they depend on, a **stage mode** (a read-only screen of its own:
  what you need while you play, nothing a stray key can change, no periodic
  redraw), a **panic key** (instant mute with a
  short fade, for feedback and loud cables). One palette, rendered for
  graphical terminals (true color) and for the Linux console (16 colors, safe
  glyphs). No themes. Pick a terminal you like instead.
- **A model card**: a small drawing of the model's architecture, read from
  the file (blocks, channels, kernel, dilations, the widths of each quality
  step), with what can be derived from it exactly: the number of weights and
  how far back the model listens, in samples and milliseconds. Nothing
  estimated. An exception to the rule above, on purpose: it does not change
  the sound, it tells you what you are playing through.
- **One layer of commands**: today, an action belongs to a page and a line of
  the interface. MIDI, a pedal, scripts, the Measure page and the stage mode
  need the same actions without the page.
- **Gapless preset changes**: the gains, the gate and the model change together.
  When several presets are asked for in a row, the last one wins (that part is
  done). Like the Measure page, they need the interface to start and stop the
  audio engine itself, so they come together.
- **Presets at the same volume**, so that changing one does not change how loud
  you are.
- **Recording**: the dry guitar, the processed sound, or both at once, as WAV
  files. The audio thread only copies samples into memory reserved beforehand;
  another thread writes the files, and a recording that loses samples says so.
  A dry take goes straight into `--render-wav`, to try other models on it. The
  processed sound is taken before the limiter.
- **Latency classes per preset**: **Live** (the lowest stable setting measured
  for that model on that machine) and **Studio** (margin first, big models, and
  4× oversampling). Switching between them says up front
  whether the audio has to restart.
- **MIDI and a pedal**: preset changes over MIDI (program change) or a
  footswitch, then bypass and the main settings.

## 0.5 — effects and stereo

Two big pieces that need the 0.4 sound path to be settled first.

- **Effects through CLAP**, hosted by nam-tui itself on the audio thread, no
  plugin host app in between. The target is a small board of LSP plugins, mono
  first, then stereo with the stereo output: three-band EQ, delay, chorus,
  flanger, phaser, compressor, limiter, convolution reverb. No distortion: that
  is what the models are for. A generic parameter editor built from what each
  plugin declares, plugin latency counted in the measurements, and first an
  offline prototype outside nam-tui that loads one plugin, logs everything it
  asks of its host and measures its cost per block. Plugins are scanned in a
  process of their own, so that a bad one cannot take nam-tui down, and their
  delay is measured, not only believed. VST3: not planned. LV2: maybe
  [someday](#calf-plugins).
- **Stereo output**: one guitar in, two outputs or more, for impulse responses
  recorded with two microphones, models with several output channels and stereo
  effects. It touches the whole audio path (buffers, the dry signal, the
  cabinet, the meters), so a study of its real size comes first.

## Someday

Far away, in no particular order. Some of these ideas stretch the two rules
above. We will argue about that when we get there.

### Play along

Play another track, a backing track or a click, while you play the guitar: mixed
into the output after the amp, with its own level, and kept out of the dry
recording.

### Other NAM engines

NeuralAmpModeler-rs stays the default. Beside it, a choice of engines:
[NeuralAmpModelerCore](https://github.com/sdatkinson/NeuralAmpModelerCore), the
original in C++, and experimental forks of it, for parametric models for
example. Each is used as published, like ours, and marked as experimental when
it is. The point is to play the same guitar through several engines and to
measure the sound, the cost and the latency of each. A C++ engine must follow
the rules of the audio thread too, and our allocation counter only sees Rust: it
needs a better one first.

### JACK and PipeWire

As other ways in and out, for those who want nam-tui next to other programs.
Direct ALSA (`hw:`) stays the default and the reference: the latency we publish
is measured there, and a second path has to say what it adds.

### Calf plugins

The [Calf](https://calf-studio-gear.org) effects, long after the LSP board. They
are LV2 plugins, so nam-tui would need a second kind of host. That is only worth
it once CLAP works well, and if an effect is still missing.

### A small box

nam-tui on a Raspberry Pi 4 or 5, as a pedal. It starts with an aarch64 build.
Which of the two, which audio interface and which kernel will be decided by
measurements, not by enthusiasm. Not before the desktop version is solid.

## Not planned

- **Running as root.** See above. Still *non*.
- **Input impedance emulation.** Subtle, and a Hi-Z input already loads your
  pickups like an amp does.
- **Elk Audio OS.** Its real-time path skips ALSA, so a USB interface gains
  nothing, and nam-tui would become a remote control for someone else's host.
- **User themes.**
- Not now: a tuner, A/B model comparison.

## Ongoing quality work

- **Mutation testing.** The first full `cargo-mutants` run tried 2,434 mutants
  and killed about 55% of them: a lot of code was covered by tests that would
  have kept passing if it had been deleted. The latest full run, on the dev.4
  code, tried 3,932 and caught 2,819, with 223 that did not build: 76% of
  those that built, against 69% on 5 December 2026. A third of the survivors
  are in code that needs a sound card, a fifth in the benchmark. Every change
  now runs the mutants of its own diff, and survivors that cannot change
  behavior are written down, not "killed" for the scoreboard.
- `loom` for the lock-free parts (queues, the telemetry seqlock): some
  interleavings are too rare for an ordinary test to ever meet. Miri already
  runs on them in CI.
- A stronger allocation detector, a stored performance baseline with a
  regression verdict, size limits and typed errors when reading files.
- Splitting the largest modules (engine, model manager, settings, the System
  page).
- Evaluating a safe ALSA wrapper instead of raw bindings.
- Regression references when upgrading NeuralAmpModeler-rs (odd block sizes,
  every oversampling mode).
