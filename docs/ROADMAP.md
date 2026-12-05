# Roadmap

nam-tui is a personal project. This roadmap shows direction, not commitments:
the order changes whenever a measurement disagrees with us, which is often.

## Goal

A minimal terminal front end for NeuralAmpModeler-rs that exposes **every**
engine option and the Linux real-time tuning around it (scheduling, CPU
isolation, IRQ thread priorities), measures what each of them really changes,
and eventually runs on embedded hardware.

It is a learning project. The point is to understand why a guitar processor
glitches, not just to make it stop. Two rules keep it from growing into a
spaceship:

- every new feature either measures something or fixes a defect found while
  playing;
- nothing goes on screen unless it changes the sound or the latency.

## How we work

Slowly, and with receipts.

- **Read before writing.** Every feature starts as a read-only study: what the
  code does today, file and line, what the engine already offers, what could
  go wrong. Code comes after the study has been checked.
- **Measure before believing.** A number without a source is not shown, an
  estimate is labelled as one, and the worst case counts more than the
  average.
- **A claim needs a test.** A bug fix comes with a test that fails when the
  bug is put back. Expected values are worked out by hand, never copied from
  what the code happens to print.
- **Let the compiler check what it can.** Functions on the audio thread may not
  call anything on a list of calls that allocate, format, lock or block: clippy
  refuses the build if they do, and a run-time counter catches the allocations
  a list cannot name. The library exports only what the binary and its
  integration tests use, so dead code shows up as a warning.
- **Tools, not oracles.** Most of the code is written by AI agents. A suggestion
  is never accepted because an agent made it, and a good idea is never rejected
  because an agent made it: either way, it is checked in the code and measured.
- **Small steps.** Short batches, one commit each, one report each, and a stop
  whenever a rule cannot be followed.
- **NeuralAmpModeler-rs is used as published.** Never patched, never forked.
  If something looks wrong in the engine, it goes upstream as an issue.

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
- Does the noise gate's fade-in soften your pick attack? It currently follows
  the release time. We will listen before we decide.
- Which effects can share the audio thread with a neural amp model without
  breaking the budget?

Some answers will be boring. Those get written down too.

## 0.3 "Finländaren" — see, measure, tune, complete, harden

The big one. It ships as a single 0.3.0, with `0.3.0-dev.N` pre-releases at
each step. It is taking longer than planned, on purpose.

### See — done (0.3.0-dev)

- A read-only **System** page and `--check` (with `--check --json`): preemption
  model, boot parameters, governor, SMT, C-states, transparent huge pages, the
  sound card's interrupts, the audio core, real-time limits, memory locking,
  sound servers holding the card.
- `--rt-cpu N` to choose the audio core yourself, validated instead of silently
  ignored.

### Foundations — mostly done

- **Mutation testing.** The first full `cargo-mutants` run tried 2,434 mutants
  and killed about 55 % of them. In other words, a lot of code was covered by
  tests that would have kept passing if it had been deleted. The survivors are
  hunted down one area at a time: telemetry percentiles and CPU load, the noise
  gate, FTZ/DAZ, the latency estimate, settings and presets, ALSA error
  classes, kernel preemption parsing and key handling are done. Survivors that
  cannot change behaviour are documented, not "killed" for the scoreboard.
- **Splitting `ui/mod.rs`** — done. From about 3,300 lines to about 600, in
  small moves each proved identical to the original, with full-screen snapshot
  tests as a safety net. No behaviour change.

### Complete the engine

An inventory of the NeuralAmpModeler-rs 4.0 public API found that nam-tui
exposes 12 settings out of 41 configuration entities. The goal was *every*
option. Oops. Catching up:

- **Calibration, made visible.** Today nam-tui quietly assumes a 12 dBu
  interface and normalized output, without telling you. Next: input calibration
  on/off, your interface's level in dBu, and the Raw / Normalized / Calibrated
  output modes, with a permanent indicator in the header. Defaults stay exactly
  what you hear today.
- The engine's musical noise gate as an alternative mode, and skipping
  inference when the gate is closed.
- Model metadata in the selector without loading the whole model, faster preset
  browsing, optional `.nam` → `.namb` conversion (sub-millisecond loading).
- The cabinet IR partition size, once we know what it costs in latency and CPU.
- The engine's own telemetry, compared with ours.
- Using the engine's helpers where we had reinvented them (CPU lists, IR
  validation, error codes, crash diagnostics).

### Harden

A guitar processor should survive a yanked cable and an xrun in the middle of a
song.

- USB hot reconnect after `ENODEV` ([proposal](proposals/enodev-reconnect.md)).
- Loopback (`snd-aloop`) tests: forced xruns, session restarts.
- Crash reports that restore the terminal first.
- Respecting the engine's threading contracts to the letter.
- Settings written durably, for the day the pedal gets unplugged mid-save.
- A headless mode, needed by the benchmark below anyway.

### Measure

- **`--measure-latency`**: real round-trip latency with two loopback cables,
  through the whole chain (model, IR, oversampling). nam-tui will show the
  estimate and the measurement side by side; the gap is what the converters
  and USB add, and it has a name instead of a shrug.
- **A hardware bench**: period × periods × model × activations × oversampling ×
  IR, a few minutes per configuration, worst block time, p99.9, xruns. The
  answer is the lowest configuration that does not xrun *on your machine*.
  Bisection keeps the combinatorics polite.
- How much the interface itself costs (a terminal redrawing is noise for the
  scheduler too).
- A fixed baseline, the worst case over the average, every result in absolute
  and relative terms. Method and figures will go in `docs/performance.md`.

### Tune

- **A setup suite**: calibration, latency and presets in one place. The gain
  chain is shown on a single line, layer by layer: interface (dBu at 0 dBFS),
  model (the level it was trained at), guitar (an optional trim per guitar),
  preset. You see what the model expects, what your card delivers and what you
  actually send it.
- Interface calibration with a loopback cable, guided guitar level
  measurement, a trim you accept or not.
- Latency classes per preset: **Live** (the lowest stable setting measured for
  that model on that machine) and **Studio** (margin first, big models, 4×
  oversampling). Switching between them says up front whether the audio has to
  restart.
- An **(i)** button on every System page line: what the setting does, why it
  matters for audio, how to read it, how to change it now, how to make it
  permanent, the risk and how to undo it.
- A separate tuning script, run as root on purpose and with big warnings:
  dry run by default, explicit apply, undo. Live changes only (governor, IRQ
  priority and affinity, USB autosuspend, C-states, transparent huge pages…),
  gone at reboot. Permanent settings and boot parameters are shown, never
  written. nam-tui itself never runs as root. The bots asked again. Still
  *non*.

### Polish

- A panic key: instant mute with a short fade, for feedback and loud cables.
- A stage mode: one static screen, no periodic redraw.
- Nicer meters (dB scale, peak hold, clip light).
- One design pass once the pages exist: a single palette, rendered
  automatically for graphical terminals (true colour) and for the Linux console
  (16 colours, safe glyphs), and `NO_COLOR` respected. No themes. Pick a
  terminal you like instead.

## 0.4 — pedal and plugins

- Preset changes over MIDI (program change) or a footswitch.
- **Effects through CLAP**, hosted by nam-tui itself on the audio thread, no
  plugin host app in between. The target is a small board of LSP plugins, mono:
  three-band EQ, delay, chorus, flanger, phaser, compressor, limiter,
  convolution reverb. No distortion: that is what the models are for.
- A generic parameter editor in the TUI, built from what each plugin declares,
  and plugin latency counted in the measurements.
- First step: an offline prototype outside nam-tui that loads one plugin, logs
  everything it asks of its host and measures its cost per block.
- VST3 and LV2: not planned for now.

## Someday — a small box

nam-tui on a small single-board computer, as a pedal. Which board, which audio
interface and which kernel will be decided by measurements, not by
enthusiasm. Not before the desktop version is solid.

## Not planned

- **JACK or PipeWire.** Direct `hw:` access is the point. nam-tui is not a
  patch bay.
- **Running as root.** See above. Still *non*.
- **Input impedance emulation.** Subtle, and a Hi-Z input already loads your
  pickups like an amp does.
- **Elk Audio OS.** Its real-time path skips ALSA, so a USB interface gains
  nothing, and nam-tui would become a remote control for someone else's host.
- **User themes.**
- Not now: recording, a tuner, A/B model comparison, gapless preset changes.

## Ongoing quality work

- Mutation testing, module by module, with equivalent mutants written down.
- `loom` for the lock-free parts (queues, the telemetry seqlock): some
  interleavings are too rare for an ordinary test to ever meet.
- A stronger allocation detector, a stored performance baseline with a
  regression verdict, size limits and typed errors when reading files.
- Splitting the largest modules (UI, engine, model manager).
- Evaluating a safe ALSA wrapper instead of raw bindings.
- Regression references when upgrading NeuralAmpModeler-rs (odd block sizes,
  every oversampling mode).
