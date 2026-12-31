# Architecture

## Overview

nam-tui runs three threads around its engine, NeuralAmpModeler-rs ("the engine"
below):

1. **UI** (main thread): Ratatui/Crossterm. Reads telemetry, writes atomic
   controls and sends commands to the audio thread.
2. **Audio** (`nam-audio`): owns the ALSA PCMs and the active NAM model, runs
   `StaticModel::process()`, applies gains, calibration, bypass and the cabinet
   IR, and publishes counters.
3. **Loader** (`nam-loader`): captures the `SystemSnapshot`, reads `.nam` and
   `.namb` files, builds and prewarms models, then hands them to the audio
   thread.

```
UI ── commands, IRs (SPSC) ──► Audio ── load requests (SPSC) ──► Loader
UI ◄── telemetry ─────────────── Audio ◄── ready models ────────── Loader
                                     └──── retired models/IRs ───► Loader (drop)
```

`nam-audio` runs at `SCHED_FIFO` once its streams have started; the interface,
which is the main thread, and `nam-loader` run at normal priority. When an IR
is chosen, its alignment is measured on the interface thread; when a model
loads, the resampler's delay is measured on `nam-loader`. A `--trace` file is
written by the main thread, after the audio thread has been joined.

The audio thread never waits on a load, and never frees a model or an IR while
it runs in real time: replaced objects go to a retirement queue that the loader
drains outside real time. Queues are created by `SpscQueue::split()`, which
returns a `Producer` and a `Consumer` that cannot be cloned; their methods take
`&mut self`, so the single-producer/single-consumer contract is enforced by the
compiler.

## Model loading

- `LoadRequest` (path, quality, kind of load, the two gain switches, the
  interface level, the oversampling factor, the number of layers, the phase of the
  resampler and the warm-up) is a `Copy` message sent from the audio thread to the
  loader through a single `Producer`/`Consumer` pair.
- The loader calls the engine's `ModelLoader` with a `SystemSnapshot` captured
  once, `ChannelMode::Mono` and the initial prewarm deferred
  (`PrewarmPolicy::SkipInitial`).
- To play the first layers of a model only (`src/nam/layers.rs`), the WaveNet
  models from before A2 have `set_effective_layers`, called again after the
  quality, which builds some of them again. The engine leaves an A2 whole, so
  nam-tui cuts it in the file as read: the weights and the options of the last
  layers go, the head stays, and the engine builds what is left. Only an A2 as
  the trainer exports it, checked by the number of its weights, is cut. A test
  compares the result with the same arithmetic written down in a few lines.
- Models with a native rate between 8,000 and 176,400 Hz are accepted and
  resampled with `NamResampler`. Models that are not mono, or whose calibration
  multipliers are not finite, are rejected.
- The loader calls `set_max_buffer_size(4096)` and resets the model for a
  4096-frame block, which covers the largest block (1024 frames) resampled for a
  model at 176,400 Hz.
- Prewarm runs in steps of 1024 samples, with progress published to the UI. The
  model cost is then measured with `measure_cost_ns_per_sample`, at the size that
  plays, or at every size of a `Container` when Quality change is `LIVE`. Without
  Warm-up, the model is reset last with `set_prewarm_on_reset(false)`, and starts
  cold. The load still settles it once or twice on the way: the engine does it
  after measuring the cost, and the loudness needs it.
- For slimmable models, the requested quality is applied with
  `set_slimmable_size_immediate(quality)` **outside real time**; `WavenetDyn`
  models are then rebuilt with `try_slimmable_rebuild_from_pending` before
  delivery.
- `LoadOutcome::Loaded` carries the model and its metadata.
  `LoadOutcome::Failed` carries the kind of load and a fixed-size message, so
  the audio thread has nothing to allocate.
- Metadata (`loudness`, `input_level_dbu`, `output_level_dbu`, dispatch
  profile) is formatted outside real time and published in the telemetry
  for the Model page.
- If a load fails, the current model, if any, keeps playing; otherwise the
  model state becomes "failed".
- One model loads at a time. The last one the user asks for meanwhile waits in
  the `ModelManager`, and is requested at the end of the load, with the settings
  in force by then.

### Model and IR ownership

The audio thread owns a `ModelManager` (`src/nam/manager.rs`) and its
`ModelSlot`:

- `current`: the active model;
- `fading`: the previous model during the 10 ms model crossfade (480 frames at
  48 kHz);
- `rendered_without_model` and `fade_from_dry`: when blocks have already been
  rendered without a model, the first model to arrive fades in from the dry
  signal over the same 10 ms, as there is no previous model to fade from. The
  dry signal is the undelayed input that was playing, so the sound does not jump
  back; during the fade, the model lags behind it by the latency of its chain
  (resampler, oversampling). The dry signal then goes through the same output
  gain, cabinet and bypass as without a model. A model installed before the
  first block starts at once;
- `parking`: two fixed slots for retired models when the retirement queue is
  full;
- `retired`: the producer end of the retirement queue.

A retired model is pushed to the queue. If the queue is full, it is parked, and
parked models are pushed again at the start of the next blocks. If both the
queue and the parking slots are full, the model is deliberately leaked with
`mem::forget` rather than freed on the audio thread, and the `retired_leaks`
counter is incremented. The counter is shown on the DSP page and exported by
`--metrics-json`; in normal operation it stays at zero.

`CabSlot` (`src/audio/cab.rs`) follows the same rules for cabinet IRs.

When the slot is dropped at shutdown, the playing and fading models are pushed
to the loader; if its queue is full, they are leaked rather than freed. Models
still parked from an earlier change are freed by the audio thread itself,
after it has left real-time scheduling: `run_inner` calls
`set_normal_scheduling` before the slot goes out of scope. `CabSlot` does the
same for IRs.

## Audio path

`BlockProcessor` (`src/audio/engine.rs`) owns the per-block state: gain
smoothers, bypass crossfade and sample rate. The gate, the
DC filter and the limiter come with the audio buffers, allocated before the
streams start. Each cycle:

1. Wait for a capture block through the ALSA `poll` descriptors, then check
   `snd_pcm_avail_update()`.
2. If the frames waiting beyond the current block reach half a block (rounded
   down), drop the oldest frames and keep the most recent block
   (`discarded_frames` counter).
3. Read exactly one block (`snd_pcm_readi`, or a copy from the mapped buffer
   when Transfer is `MMAP`; partial transfers handled).
4. Convert the selected capture channel to mono `f32`.
5. Check that FTZ/DAZ are still set (`stmxcsr`); restore them only if they are
   missing, and count each restore in `ftz_restores`.
6. Work out the gate's gains from the dry input, and apply them to it if the
   gate sits before the amp.
7. Apply the input gain: `input × 10^(input_dB / 20) × input_mult_adj`.
8. Run `StaticModel::process()`, with oversampling or resampling when active,
   unless the `ECO` or `CLASSIC` gate leaves nothing of it.
9. Apply `output_mult_adj` and the output gain `10^(output_dB / 20)`.
10. Apply the gate's gains if it sits after the amp.
11. Apply the cabinet IR, then the DC filter.
12. Mix dry and processed signals (10 ms bypass crossfade), measure the output
    peak, then apply the limiter.
13. Convert to the playback format and channels, wait for playback space and
    write one block.
14. Update the telemetry (atomics and a 2048 × 10 µs histogram).

There is no parsing, allocation, mutex, disk write or logging on this path. The
global allocation detector covers Rust allocations, including those of the
linked engine; it does not cover native calls made by external libraries such
as libasound.

Functions that run on the audio thread carry `#[deny(clippy::disallowed_methods,
clippy::disallowed_macros)]`, and so do the functions called between the start
of the streams and the loop (the promotion to `SCHED_FIFO` and the publication
of its result); that stretch itself is a few lines of `run_inner`, checked by
review. `clippy.toml` lists the calls they must not make: allocation,
formatting, locks and blocking I/O. The lint checks every path at compile time,
but only for the calls it can name: it cannot see `Clone::clone` on a `String`
or `Vec`, conversions such as `to_vec` or `String::from`, or code inside
NeuralAmpModeler-rs and libasound. The allocation audit checks at run time, on
the paths the tests and sessions exercise, every Rust allocation on the audio
thread, dependencies included.

### Gain smoothing

Input and output gains have atomic targets and a 10 ms exponential smoother in
the dB domain. When the smoothed value is within 1e-3 dB of its target, it
snaps to the target and the gain is computed once per block, with the same
arithmetic as a fixed gain (`source × (db_to_linear(target) × input_mult_adj)`).
During a transition, the gain is recomputed for every sample with the same
association, so a gain change produces no audible steps even with 1024-frame
periods. Each smoother advances exactly once per sample, whichever path the
block takes (model, no model, bypass, crossfade).

## Buffer and reconfiguration

The buffer size is passed explicitly to
`snd_pcm_hw_params_set_buffer_size_near`. The period is negotiated separately;
ALSA may adjust both values and requires the buffer to be a multiple of the
period. nam-tui asks for a buffer of 2 to 8 periods; it refuses a negotiated
buffer under two periods, but accepts one above eight if the driver imposes it.
The header shows the negotiated values (period, buffer, resulting number of
periods).

The UI keeps a target period and buffer. Changing the period keeps the number of
periods, so the buffer follows; changing the buffer moves in steps of one
period. Nothing is applied until `a` is pressed.

## Gate and activation precision

`src/audio/gate.rs` holds five gates. They listen to the dry mono input, before
the user gain, and give one gain per sample, so the period changes nothing,
except for `ECO` and `CLASSIC`. The gate is off by default.

- `NAM-RS` is the engine's `MusicalNoiseGate`, with the times it was built with.
  Its gains go to the output of the amp, in front of the cabinet, like those of
  the next three.
- `EXPANDER` and `ECO` are two modes of the engine's `UnifiedNoiseGate`. The
  gains of the expander are delayed by the latency of the amp model. `ECO`
  compares the mean level of whole blocks. When every gain of a block is zero, no
  model is fading in or out and `should_skip_inference` agrees, the model does
  not run and its output is silence. Its memory is kept as it was: the last
  thing it heard was as quiet as what comes before the next note. Such a block
  says nothing of the cost of the model, so adaptive quality ignores it. The
  gain of the engine jumps when a note comes during its fade-out; nam-tui spreads
  that jump over half a millisecond.
- `CLASSIC` is the engine's `DynamicHysteresis`, with the `GateParams` made from
  the settings. Like the pipeline of the engine, it compares the mean square of
  each block with two thresholds, and the model stops once it is closed, under
  the same conditions as with `ECO`. Its ramps are straight lines that start from
  the current gain, so a note during the fade does not make it jump.
- `NAM-TUI` compares the mean square of the input, over a time constant of 1 ms,
  with an open threshold and a close threshold (open threshold minus the
  hysteresis). It opens in a straight line, over the attack, and closes at a
  constant rate in dB: Release is the time to fall by 120 dB, below which it is
  silent. While the level is back above the close threshold, or has been for
  less than the hold, the fade waits.

The automatic release measures how long the level took to fall over the last 6
dB above the close threshold, and fades for four times as long, from 15 ms to
Auto max. With a hysteresis below 6 dB, it measures the fall over the hysteresis
and scales it. A muted string crosses those 6 dB in a few milliseconds; a
ringing note takes much longer. One measurement on one level is enough, without
a second, slower envelope.

`src/audio/noise.rs` sets the thresholds. The interface raises a request number
in the controls; the audio thread skips half a second, listens to the raw guitar
for a second, and answers in the telemetry with the same number. The noise
counts as steady when its ten windows of 100 ms stay within 3 dB of each other.
`NAM-RS` gets a threshold 15 dB above the mean level, which takes 45 dB off it
(its reduction is 0.2 dB per squared dB), and the expander the same one;
`NAM-TUI` gets a close threshold 2 dB above the loudest level its own detector
reached, and `ECO` and `CLASSIC` 4 dB, without the low cut: the level of a short
block moves more.

Switching a gate on, off, to the other type or to the other position fades over
10 ms, because that of the engine starts closed and stops at once. The next gate
fades in before the last one fades out, so a closed gate lets nothing through on
the way. Gate hears gives the user gain to the gates of the engine
(`process_trigger_scaled`), which scale what they listen to. `NAM-TUI` listens
even when it is not applied: between its two thresholds, only what came before
says whether it is open. The gate state in the telemetry is `CLOSED` when the
gate takes more than 0.5 dB away, and `AMP STOPPED` when the model does not run.

The activation precision (`Standard` or `Fast`) is set on the audio thread with
`set_activation_tls` before each block, and on the loader thread before the
cost measurement. The measured model cost is published in the telemetry and
shown on the Amp and Model pages.

## Resampling

The host runs at 48 kHz. A model with a different native rate is reset at its
native rate, and host→model and model→host `NamResampler`s are built outside
real time. The audio path calls `process_input_mono`, runs the model, then
`process_output_mono`, with a preallocated carry buffer for the samples that
were not consumed. Resampler chooses between the two filters of the engine,
minimum or linear phase (`NamResampler::new_linear`). The latency is measured
when the model loads, with noise in the guitar band, and added to the bypass
delay compensation. A resampled model is not oversampled.

## Cabinet IR

`.wav` IRs are loaded by the UI thread, outside real time, with
`CabSimLoadedIr::load_from_path`, which resamples them to 48 kHz; a stereo file
is refused. Normalize sets their level, with one of the policies of the engine
(`IrLevelPolicy`) or with ours, `LOUDNESS (NAM-TUI)`: a gain of 1 for pink noise
between 80 Hz and 5 kHz, computed from the frequency response of the IR at 144
points. Pink noise weighs the lows and mids as loud guitar tones do; white noise,
or the energy of the IR, would let the presence of a cabinet decide its level. A
`CabConvolver` (`src/audio/cab.rs`) is built around NeuralAmpModeler-rs's
`LinearModel`: the first 128 samples of the IR are convolved directly, the rest
by FFT, one partition ahead, so the convolution adds no latency. An IR shorter
than 256 samples is convolved directly from end to end. Left alone, the engine
takes the largest power of two up to half the IR as its partition, which makes a
long IR expensive; nam-tui sets it to 128 through the model's public fields. IR
engine runs a `.wav` IR in another way: `LinearModel` as the engine splits it, or
not split at all, or `ConvEngine` behind `CabSimAdapter`, which adds the latency
of one of its blocks. The size of those blocks does not follow the period, which
can change while the IR stays loaded: the adapter takes any period. The audio
`CabSlot` receives the convolver through an SPSC queue and applies it in
place after the model and the output gain, then retires the previous one to the
loader.

Low cut and High cut are second-order Butterworth filters, applied to the samples
of a `.wav` IR after its level is set. The IR is lengthened by what the low cut
lets ring, down to 100 dB below its peak.

A `.nam` file goes through the loader of the amp models, on the UI thread, with
neither calibration nor normalization. A `Linear` model holds an IR: its weights
go into the same convolution. Any other model runs as it is, as a second model
on the audio thread; it must run at the session rate, since the cabinet has no
resampler. Clearing the memory of a model costs too much for the audio thread,
so switching it off does not: its warm-up, below, replaces that memory before
the fade, up to the 8192 samples of the warm-up. An LSTM declares more (half a
second); on our test model, nothing of the old sound is left by then.

The delay of the IR's own start, measured when it loads, before the cuts (see
below), and the block that `ConvEngine` adds go into the dry-path delay, to keep
the bypass aligned. A cabinet that runs as a model counts no delay, like the amp
model.
Replacing an IR crossfades over 10 ms; removing it crossfades to the dry signal.
A new IR, or an IR switched back on, first runs at zero weight for its own
length (for a model, the memory it declares), up to 8192 samples (about 170 ms),
so the fade mixes in its settled output rather than the start-up of its
convolution. For a longer IR, the part of its tail beyond 8192 samples is still
building up when the fade starts. A model and a cabinet that change together, as
with a preset, never leave the amp bare: a new model waits for the end of the
fade-in of an arriving cabinet, and a cabinet that is removed or switched off
stays until the model being loaded has faded in. IR changes wait until the
current transition has finished. The previous IR is retired at the end of the
crossfade and its tail is not replayed; an IR that is switched off is reset, so
it never replays old audio when switched back on. No IR is loaded on the audio
thread, and none is freed there while it runs in real time.

## DC filter and limiter

`src/audio/output.rs` wraps two tools of the engine, both off by default. Off,
they do not touch a sample.

- `DcBlocker`, a first-order high-pass at 5 Hz, sits behind the cabinet and in
  front of the bypass. Turning it on or off crossfades over 10 ms.
- `OutputLimiter` comes last, behind the bypass, so it holds whatever goes to
  the interface. The output peak is measured in front of it: a level that is too
  high still shows. `SOFT` is the engine's `SoftClip`, `TRUE PEAK` its
  `TruePeak`, whose 72 frames of latency are added to the software latency
  estimate; the dry signal goes through them too. There is no choice for the
  engine's `Clamp`: the conversion to the format of the card does the same.

To go from one limiter to another, both run on the same signal. The next one
first runs unheard for the time of its latency, then fades in over 10 ms. During
a fade to or from `TRUE PEAK`, two copies 1.5 ms apart are heard at once, which
thins the sound out for those few milliseconds. A choice made during a change
waits for the end of it.

These two settings belong to the machine, like Interface level: presets carry
them, since they share the format of the settings, but do not apply them.

## Alignment of the dry signal

The dry delay matches the latency of the processed chain, so the bypass
crossfade mixes aligned signals. The oversampling latency is exact. The
resampler and the IR have no single delay: the resampler's depends on frequency,
and an IR may start with silence or be resampled. Their delays are measured when
they load, off the audio thread: noise in the guitar band (80 Hz to 5 kHz) goes
through them, and the delay is the lag of the correlation peak. When the peak is
unclear, nam-tui counts no delay for the IR and uses
NeuralAmpModeler-rs's figure for the resampler, and logs it. The model's own
delay is left out on purpose: it has no single value (see the
[roadmap](ROADMAP.md#questions-we-are-exploring)). A new delay is applied only
when the dry weight is zero at the start of a block, or on the first block of a
session: while the dry signal can be heard, a change of chain latency is held,
and the bypassed signal never jumps.

`RtStatusFlags` are shared with oversampling. Contract violations, non-finite
input and sub-block errors are read once per block and reported in the
telemetry, without I/O on the audio thread.

Stereo and multichannel models are rejected at load time: nam-tui processes a
mono signal and must not silently drop the right channel.

## Measurement

Frozen audio references compare samples with a tolerance of **max ≤ 1e-6 and
RMS ≤ 1e-6** (see `CONTRIBUTING.md`). Critical paths are also locked with
bit-exact tests (`to_bits`) against an independent reference.

Per-stage timers are off by default, and then cost nothing in release builds:
the audio loop is generic over a `Tracer` (`src/audio/trace.rs`), and the
default `NoTrace` is empty, so the compiler removes every call;
`scripts/check-zero-cost.sh` checks it for the block processing, on the release
binary, in CI. With `--metrics`, the audio thread runs the `StageStats` variant
instead, chosen once when it starts. It reads `CLOCK_MONOTONIC` five times per
block and keeps the sum, count and maximum of the input, inference, cabinet and
output stages in plain fields owned by the audio thread, with no allocation,
atomic or I/O. The audio thread hands it back when it ends, and the main thread
then writes the JSON snapshot. All three variants are compiled in; only the one
chosen at start runs.

`--trace` runs a third variant, `RingTrace`. Before the audio thread starts,
the main thread reserves one 16-byte slot per stage and per block for the
requested duration (at most 64 MiB) and writes every slot once, so the pages
are mapped before the audio thread writes to them. In the loop, each mark is a
clock read and a store. When the slots run out, or when the audio restarts,
recording stops and the remaining marks only test a flag. The audio thread
hands the slots back when it ends; the main thread then writes the TSV and the
summary. `RingTrace` also publishes its state (recording, full, stopped by a
restart) in a shared cell, once per change and never per block; the interface
reads it for the badge in the title. `NoTrace` and `StageStats` have no such
cell.

The audio loop is also generic over a `Probe` (`src/audio/probe.rs`), like the
trace: normal sessions carry `NoProbe`, a zero-sized type whose hooks compile
away. `LatencyProbe` records two inputs and plays a pulse on output 2 for
`--measure-latency`, leaving output 1 alone; its buffers are reserved by
the main thread before the audio thread starts.

The summary, `--trace-report` and `--trace-export` all start from the same
rows: the slots handed back after the session, or a TSV file parsed and
checked line by line, so a trace recorded on another machine gives the same
summary.

`--bench` loads a model without ALSA and uses a deterministic signal that is
continuous across blocks. It warms up, then measures blocks of 16 to 512
frames in ns/sample, TSC ticks/sample and percentage of the block budget, over
5 passes of at least 1 s of audio (median, minimum, worst pass). It also compares a
Container sub-model switch with a prewarmed reference, over 10 ms windows. A
"note then silence" case covers the gate, the IR and the model state, with
FTZ/DAZ disabled as a positive control. The dispatch profile (`specialized` or
`dyn`) is published in the JSON and on the Model page.

With hardening, the UI and loader threads are pinned to the `housekeeping_cpus`
returned by the engine when that list is not empty, and follow it from one
session to the next.

## Offline render

`--render-wav` (`src/render.rs`, `src/render_cli.rs`) drives the same
`BlockProcessor` as the audio thread, on the calling thread, one block of
`--period` frames after another; the last block may be shorter. It opens no
PCM, starts no thread and writes no settings. The model is loaded by
`load_model_blocking`, the code the loader thread runs, called directly; the
IR is built by `build_cab_convolver`, the function the interface uses. Both go
through the usual queues and are installed before the first block, so the
model manager starts without the first-model fade, and the cabinet plays from
the first sample, without the warm-up a session needs. Everything that
depends on time is frozen: adaptive compute is off. The quality lock of the
settings or the preset applies, as in a session.
DAZ/FTZ and the activation precision are set on the calling thread through
the engine's own entry points. The tracer is `NoTrace`. Samples are read from
the playback buffer as 32-bit floats; `src/wav.rs` reads the input, and
writes the output through a temporary file in the target folder, renamed
into place.

A test renders a WAV file and compares it, bit for bit, with the chain the
engine tests drive, for three models, with and without an IR and with and
without 2× oversampling (`offline_wav_path_matches_run_chain`). The render
says nothing about ALSA, timing or xruns.

## Shared messages

`SharedText` is an array of `AtomicU8` with a sequence counter (seqlock) and a
`try_lock` write guard. The UI reader takes no lock and retries while a write is
in progress: it copies the bytes, issues a `fence(Acquire)`, then re-reads the
sequence and retries if a write happened in between, so it cannot return a torn
value. An audio-thread writer that fails to take the guard drops its update.
Channels are separate: `model_message` (audio), `loader_message` (loader),
`notice` (audio) and `alsa_message` (ALSA error callback). There is no
non-atomic shared access.

The engine and the loader also append their messages to a log ring
(`EngineShared::log`, `src/shared.rs`), never from the real-time loop; the Log
view (`l`) shows the last 64, oldest first. NeuralAmpModeler-rs has a log of its
own, that nothing listens to unless `--engine-log` is given: `src/engine_log.rs`
then sends its lines there, or to stderr without the interface. The engine only
writes to it when it reads a file, builds a model or an IR, or sets up a thread,
never while it processes a block.

## Real-time setup

`src/rt.rs` delegates to the `rt_hardening` module of the engine:
`mlockall_current`, `promote_sched_fifo`, `disable_thp`,
`request_cpu_dma_latency`, `select_cpu_with_source`, `set_cpu_affinity` and
`apply_housekeeping_affinity`. The engine prefers an isolated CPU, but only
looks at those the thread may use, and Linux leaves isolated CPUs out of what a
program inherits: nam-tui adds them to the choice, unless something else already
restricted it. THP, PM QoS and CPU affinity are enabled by `Hardening`, decided
when a session starts: `AUTO` looks for an isolated CPU. Scheduling follows
`--no-rt` and `--rt-priority`. Memory is locked only when real time is requested
and `RLIMIT_MEMLOCK` is unlimited: with `MCL_FUTURE`, a finite limit can turn a
later allocation into an abort, so nam-tui logs why it did not lock instead.

Audio buffers, the dry delay line and the ALSA duplex are prepared per session.
An oversampled model owns its copies and filters, allocated by the loader
together with it; the cabinet and the models survive session restarts.
A session starts under `SCHED_OTHER`: the PCMs are opened and configured, memory,
THP, PM QoS and affinity are set up, the state is published and the set-up
messages are logged, then the streams are prepared, linked, primed with two
periods of silence and started. Only then does the thread switch to
`SCHED_FIFO` and enter its loop; on the success path, nothing between the start
of the streams and the loop allocates, locks, logs or waits. The loader thread,
too, is set up before the switch.
The audio thread drops back to `SCHED_OTHER` as soon as the session loop ends,
before any error is formatted or logged and before ALSA is closed, at the start
of each session and around `Duplex::recover_rt()`, so ALSA configuration never
runs under FIFO.

Every way of choosing a card (the option, the settings, presets and the card
picker) goes through `device_spec`, which turns short forms into
`hw:<n>,<dev>` or `hw:CARD=<id>,DEV=<dev>`; files only ever hold `hw:` forms.
A card is saved only after a session using it has run.

After an xrun, a suspend or a playback timeout, the thread's real policy is read
back and published; if `SCHED_FIFO` could not be restored, a notice says so.

THP, PM QoS and affinity settings are opt-in. THP and affinity change nam-tui
only; PM QoS affects the whole machine while it is held.

## Oversampling

The DSP path can oversample the model by 2× or 4×, with `SriModelBank`. The
signal is oversampled, then dealt out like cards to two or four copies of the
model. Each copy gets one sample out of two or four, so it plays at the rate the
model learned, and its response does not move. Their outputs are put back in
order and brought down to 48 kHz. What the distortion creates above the guitar's
range is filtered out there, instead of folding back as aliasing. The filter
latency (`latency_samples`: 12 frames at 2×, 18 at 4×) is added to the software
latency estimate shown in the header and in the Signal panel.

The loader builds the copies from the file, at the quality of the request, and
warms each one up. So changing the factor loads the model again, and the new one
arrives through the usual model crossfade. The CPU load is that of two or four
models. A linear model makes no aliasing, and a resampled one is already
filtered both ways: neither is oversampled.

## Levels and clipping

Without allocating, the audio thread computes the absolute peak of the input
after gain (only while a model is loaded: without one, the input peak and clip
counter stay at zero) and of the output (after bypass and output gain, in front of the
limiter).
Samples whose magnitude exceeds 1.0 are counted per session. The values are
published as atomics (`input_peak`, `output_peak`, `input_clips`,
`output_clips`) and shown in dB with a bar floored at −60 dB. The computation is
one linear pass over the block.

`guitar_peak` is the highest sample of the captured channel since the user reset
it, before the gate and every gain: the input peak above comes after them, so it
cannot tell that the interface itself clips.

## Interface and terminal compatibility

The layout is recomputed on every frame from the terminal size. From 100 columns
and 28 rows, a Signal panel shows input and output gauges, the latency and an
8 s DSP load sparkline; the right-hand side shows the settings of the current
page. A `Tabs` bar selects the **Amp / DSP / Cabinet / Audio / Model / Presets /
System** pages. The Audio page lists duplex `hw:` PCMs through libasound and
changes period, periods, buffer, channel, RT priority and real-time mode. The
System page reads, and never changes, the kernel and hardware settings that
matter for real-time audio. The model selector is a table with a scrollbar.
Below 100 columns or 28 rows, the Signal panel is dropped, the header takes its
lines and the page uses the full width. Below 60 × 18, a "terminal too small"
screen is shown. Level bars and the DSP sparkline are ASCII, the Signal gauges
use block characters and borders use box-drawing characters; colors are
standard ANSI, and every state is also given as text (`ON`/`OFF`, clip
counters), so the interface works on a plain TTY, with one exception: below 78
columns the clip counters are left out, and a clip shows only as a level of +0.0
dB or more. The pages and the popups that do not depend on the machine are
covered by full-screen snapshot tests (text only, 120 × 40 and 80 × 24, in
`tests/fixtures/ui/`).

## Presets

Presets are JSON files in `$XDG_CONFIG_HOME/nam-tui/presets/` (default
`~/.config/nam-tui/presets/`). They use the same schema as `Settings`: model and
portable hash, IR and its hash, gains, gate, quality, adaptive modes, period and buffer,
device, RT priority and hardening. The Presets page loads a preset or saves the
current state under a validated name (at most 64 characters, no path separator).
A preset holds what plays, values given on the command line included. It also
holds the interface level, for 0.3, but loading it leaves that level alone.
`settings.json` keeps those values out, except the device, until another value
has been applied during the session.

An IR whose path no longer exists is looked for in the IR folders: a file of that
name with the saved hash, then any file with it. A file saved before 0.4.0-dev.4
has no hash: the name alone then has to be the only one, since many packs have
their `01.wav`.

## Persistence and rollback

At startup, `settings.json` (`$XDG_CONFIG_HOME/nam-tui/`) provides the base
configuration and command-line options are applied on top. It is written
atomically (temporary file, then rename) when the UI exits. The audio thread
publishes the device it actually opened, so a failed restart does not save an
invalid target. Settings files written by 0.2.0 load unchanged.

The session wrapper keeps the last valid configuration. If opening a new
configuration fails during setup, it reopens the previous one and publishes a
message instead of failing. Once a session runs, xruns are recovered and an
unplugged card is waited for (see [Recovery](#recovery)); any other runtime
error is fatal, and so is a refusal right after a rollback; a busy or absent
card is waited for.

## Startup check

`nam-tui --check` runs a static check without starting the audio engine: kernel
version (≥ 6.3 required), architecture and instruction set (x86-64-v3),
`/dev/snd`, cards and duplex PCMs, `RLIMIT_RTPRIO` against the requested
priority, `RLIMIT_MEMLOCK`, and the model and IR directories. Each item is
reported as `OK`, `INFO`, `TIP`, `WARN`, `FAIL` or `??` (unknown); the exit
status is non-zero when at least one item fails.

The loader thread is created before the audio thread switches to `SCHED_FIFO`
and forces `SCHED_OTHER` when it starts, so it stays safe if its lifecycle
changes. It lives as long as the audio engine, across session
reconfigurations.

## ALSA reconfiguration from the UI

Latency parameters cannot be changed on an open PCM stream. The UI therefore
keeps a draft (`period`, `buffer`, `input_channel`, device, RT priority), and
`a` applies it:

1. The UI builds an `EngineConfig` without a model, with period, buffer, device
   and RT parameters, and stores it in `EngineShared::pending_config`.
2. It sends `AudioCommand::Reconfigure`.
3. The audio thread ends the current session, closes the PCMs and drops back to
   `SCHED_OTHER`. The loader keeps running.
4. The session loop (`run_engine`) reads `pending_config`, prepares the new
   session outside real time, then switches to `SCHED_FIFO`.
5. The persistent `ModelManager` and `CabSlot` keep the model, the IR, the
   oversampled copies, gains, bypass and quality target. No model or IR file
   is read again for a period or buffer change.

An open error during setup restores the last valid session. Parameters stay
drafts until `a` is pressed.

## Initial model

If neither `--model` nor `settings.json` names a model,
`models::first_available_model` scans the configured directories, sorts the
models and picks the first valid one. The path is stored in `desired_model`: the
main thread sets it at start-up, then only the loader writes it, once a load has
been accepted.

## Quality

The quality target is an atomic value between 0 and 1 set by the UI.

- Slimmable models (`Container`, `WavenetDyn`): after the target has been
  stable for 1 s, the host sends a `LoadRequest` of kind `Quality` with the same
  path. The loader reloads the model and applies the quality outside real time
  (see Model loading). The current model keeps playing until the new one is
  installed, then the two are crossfaded over 10 ms and the old one is retired.
- With Quality change on `LIVE`, a `Container` changes size on the audio thread,
  without the wait and without the loader: `set_slimmable_size`, given the
  real-time status, neither allocates nor resets. The engine feeds silence to the
  new size, one block of it per block played, then crossfades over 32 ms. The
  manager publishes the cost measured for that size when the model loaded. Until
  the change is over, adaptive quality does not listen to the load, which is that
  of two sizes. A `WavenetDyn` is a single network that has to be built again: it
  goes through the loader either way.
- Models without slimmable support show "fixed", and no reload is
  started.
- The engine's `AdaptiveCompute` state machine runs in the manager:
  - `Off`: no adaptation;
  - `Conservative`: `Full → Reduced` above 70% load, `Reduced → Minimal`
    above 85%, recovery below 35% and 42.5%;
  - `Aggressive`: `Full → Reduced` above 55%, `Reduced → Minimal` above 70%,
    recovery below 27.5% and 35%.

  Three consecutive blocks confirm a degradation, five a recovery. Adaptive
  quality never skips layers: that is for the user to ask.
- The effective target is `min(user setting, slimmable_size())`: adaptation can
  only go below the user's ceiling.
- Going down is immediate; going up waits 10 s after the last quality change.
- After a drop from level L, rises back to L wait 30 s, then 60 s, 120 s and
  so on, up to 10 minutes. A successful hold resets the back-off; a model,
  slider or mode change made by the user clears the history, the quality
  reload that follows a drop does not. The remaining delay is published in
  the telemetry.
- The state machine is reset to `Full` after a quality reload is installed, or a
  live change made.
- **Quality lock** (`SlimOverride`): `Auto`, `ForceFull` (1.0), `ForceLite`
  (0.25). It applies even when adaptation is `Off`.
- The telemetry exposes the state machine, the user ceiling and the effective
  quality.
- A failed quality reload disables quality reloads until the next model chosen
  by the user.
- Except with `LIVE`, no quality transition runs on the audio thread.

## ALSA negotiation

- Capture and playback are negotiated separately.
- Formats are tried in order: `FLOAT_LE`, `S32_LE`, `S16_LE`.
- Capture: from `input_channel + 1` channels up to the PCM maximum.
- Playback: two channels first, then one, then more.
- The host runs at 48,000 Hz; models at other rates are resampled
  (`NamResampler`).
- Integer period, buffer a multiple of the period, at least two periods.
- If capture and playback end up with different periods, the smaller block is
  used and `avail_min` is set on both streams.
- If the actual period differs from the request, it is shown and logged; no
  period above 1024 frames is accepted.

## Startup and synchronization

1. Hardware and software parameters.
2. `prepare()` on both streams.
3. Attempt `snd_pcm_link(playback, capture)`.
4. Prime playback with two blocks of silence: the first capture block arrives
   after one period, and the second block gives the first NAM pass enough
   margin to avoid a startup underrun.
5. `start()` playback (capture follows when linked), otherwise `start()` both.
6. `start_threshold` is set above the buffer size, so no stream starts on its
   own, including while priming the two blocks.

Linking is optional. If it fails, the streams start separately and the
telemetry shows it.

## Recovery

- `EPIPE`: distinguishes capture overrun from playback underrun, increments the
  matching counter, unlinks if needed, drops the state, prepares, relinks if
  possible, primes and restarts.
- `ESTRPIPE`: full rebuild through `recover_rt()`, without an immediate resume
  attempt that would be canceled.
- `EAGAIN`: wait and retry, never busy-spin.
- Partial transfers: loops with a time budget.
- `ENODEV` (device unplugged): the session ends, the engine enters
  `EngineState::Waiting` and probes `/proc/asound` every 500 ms for the card id,
  since the card number can change. When the card is back it resumes the same
  session with the same model, IR and settings; a card held by another program
  is waited for too, and `Quit` or `Reconfigure` leaves the wait. Opening errors
  are sorted by code: ENODEV, ENXIO, ENOENT, EBUSY, EAGAIN, EACCES and EPERM
  keep waiting with the settings being tried; anything else, `AppError::Audio`
  included, is a refusal. A refusal restores only the last session that got past
  set-up, on its own card, waiting for it when absent. A card number seen when a
  session ran keeps meaning that card by name, as long as no other card plays;
  once another card plays, the numbers seen for the first one are forgotten, and
  a number means the card that has it now. A device given by name is never
  rewritten. The first opening gets one try: any error is fatal, an absent or
  busy card included. Later, the last good settings are tried at most three
  times in a row before a fatal error; an unavailable card in between does not
  count as a refusal. Settings applied in a running session go back to the
  previous ones on any opening error, a busy card included, on the card by its
  name. If the card of those settings is the one that was playing and it is
  gone, nam-tui waits for it instead, and tries the new settings when it is
  back. A second command for settings already taken keeps the wait, or reopens
  the same session when one is running. `--headless` prints the waiting and back
  lines on stderr.
- Late playback: the block is dropped, `playback_timeouts` is incremented and
  recovery goes through `recover_rt()`.
- Every ALSA recovery goes through `Duplex::recover_rt()`, which suspends
  `SCHED_FIFO` before `snd_pcm_drop`/re-arming and restores it afterwards.
- Capture backlog: beyond half a period of lead, the oldest frames are read and
  discarded so that fresh input takes priority.

## Gains and bypass

- Input and output gains: atomic targets, 10 ms smoothing (see Gain smoothing).
- Model calibration: fixed multipliers applied around the model, read from its
  metadata when it loads. `Calibrate input`, `Output mode` and the interface
  level are part of the load request. The loader keeps the multipliers the
  engine computed for its defaults (input calibrated at 12 dBu, output
  normalized), uses 1.0 for a gain that is off, and calls its
  `compute_calibration_gains` for the rest, except `NORMALIZED (NAM-TUI)`: there,
  `src/nam/loudness.rs` measures the model, at full quality and behind its input
  gain, before it is delivered, with the noise and the calculation of the NAM
  trainer. It keeps the peak of that noise under +3 dBFS. When one of them
  changes, the interface reloads the playing model, so the change arrives
  through the usual model crossfade; the audio loop itself does not change.
- Bypass: the model keeps running; linear dry/processed crossfade over 480
  samples at 48 kHz (10 ms). The dry signal is the input, after a noise gate
  placed before the amp, at unity gain, delayed to line up with the processed
  signal.

## Telemetry

- Processing time: conversions, gains and `process()`.
- 2048 × 10 µs histogram for p50, p95, p99 and p99.9, plus a separate maximum.
  The histogram, the maximum and the stage timers restart with each audio
  session (start or reconfiguration); event counters such as xruns, discarded
  frames and allocations cover the whole run.
- Average DSP load: processing time divided by the period budget.
- ALSA capture and playback delays, and a software latency estimate in
  microseconds: `(capture delay + playback delay + oversampling + resampler +
  cabinet + limiter) / rate`. Both delays are read just after the write, so the playback
  one contains the block. A negative ALSA delay counts as 0, and the estimate is
  only updated when both delays are known. ADC and DAC latency is not included:
  that is what a loopback measurement adds.
- Xruns, discarded frames, late cycles, Rust allocations on the audio thread,
  loader state, `retired_leaks` and `ftz_restores`.

## Hard requirements

- `x86-64-v3` on x86_64 (AVX2, FMA, BMI1/2, F16C, LZCNT, MOVBE).
  NeuralAmpModeler-rs also supports NEON on aarch64; nam-tui has not been built
  or tested there yet.
- Linux ≥ 6.3, for the `memfd` delay lines of the engine (`MFD_NOEXEC_SEAL`, in
  its `src/dsp/mirror_buf/posix.rs`; documented in its README).
- Rust ≥ 1.99 to build.

## Modules

- `src/main.rs`: startup, thread creation, shutdown.
- `src/lib.rs`: the library the binary and the integration tests share.
- `src/cli.rs`: command-line parsing and validation.
- `src/cli_options.rs`: the command-line options and their help, for the parser,
  `--help` and the documentation.
- `src/options.rs`: the list of every option, compiled for the tests only. They
  compare it with the interface, the command line, the settings and the engine,
  and write [the page of options](options.md) from it.
- `src/device_spec.rs`: short device names turned into `hw:` names.
- `src/models.rs`, `src/irs.rs`: scanning the model and IR directories.
- `src/text.rs`: cleaning text read from files before it is displayed.
- `src/shared.rs`: state shared between threads, including the log ring.
- `src/error.rs`, `src/version.rs`: error types, version and codename.
- `src/engine_log.rs`: `--engine-log`, what the engine reports.
- `src/panic_hook.rs`: what a panic does to the terminal, thread by thread.
- `src/check.rs`: `--check`.
- `src/system/`: the System page and the `--check` report: collectors, parsers,
  rules and the texts shown.
- `src/rt.rs`: real-time setup through the engine.
- `src/audio/engine.rs`: session loop and `BlockProcessor`.
- `src/audio/duplex.rs`: PCM startup, waits and recovery.
- `src/audio/card.rs`: after an unplug, the card to wait for, found by its
  name in `/proc/asound`, since its number can change.
- `src/audio/rate_check.rs`: the rate the card really runs at, measured
  outside real time.
- `src/audio/trace.rs`: per-stage timers and `--trace`.
- `src/audio/align.rs`: the delay that lines the bypass up with the processed
  signal.
- `src/audio/probe.rs`: the latency probe for `--measure-latency`, and the
  zero-sized `NoProbe` of normal sessions.
- `src/audio/{gate,dsp,cab,convert,buffers}.rs`: gate, gain smoothing and
  bypass, cabinet slot and IR builder, sample conversion, preallocated
  buffers.
- `src/audio/noise.rs`: the noise measured to set the thresholds of the gates.
- `src/audio/output.rs`: the DC filter and the limiter.
- `src/alsa/`: libasound bindings, device listing, PCM negotiation.
- `src/alsa_error_shim.c`: the C shim for ALSA's error callback, compiled by
  `build.rs`.
- `src/nam/loader.rs`: loading outside real time, on the loader thread or,
  for `--render-wav`, directly.
- `src/nam/loudness.rs`, `src/nam/loudness_input.wav`: the loudness of a model,
  measured when it loads, and the noise it takes.
- `src/nam/layers.rs`: a WaveNet model cut to its first layers.
- `src/nam/convert.rs`: reading and writing `.namb` files.
- `src/nam/output_mode.rs`: the output modes, the engine's and ours.
- `src/nam/model.rs`: model messages shared by the loader and the audio thread.
- `src/nam/manager.rs`: model ownership, retirement queues, quality.
- `src/ipc.rs`: SPSC queues split into single `Producer`/`Consumer` ends;
  UI/audio commands.
- `src/telemetry.rs`: atomic counters, histogram, `SharedText`.
- `src/settings.rs`: settings and presets.
- `src/ui/mod.rs`: `App` state, event loop, key dispatch, page switching and
  the top-level `draw`.
- `src/ui/draw/`: header, Signal panel, footer, selectors and dialogs.
- `src/ui/widgets.rs`: shared rendering helpers (bars, labels, popups).
- `src/ui/theme.rs`: the palette and `NO_COLOR`.
- `src/ui/model_preview.rs`: metadata of the highlighted file in the model
  selector.
- `src/ui/file_browser.rs`: the file browser of the model and IR lists
  (`Ctrl-O`).
- `src/ui/hangup.rs`: a window that closes and the signals that end a program,
  so that the interface leaves as with `q`. crossterm reads a closed terminal for
  ever, so it is asked for keys only while the terminal is there.
- `src/ui/actions.rs`: activating and adjusting the controls of each page.
- `src/ui/{audio_controls,devices,system,cabinet,model_select,presets}.rs`:
  actions grouped by topic.
- `src/ui/pages/`: the content of each page.
- `src/ui/tests.rs`: UI tests, including the full-screen snapshots.
- `src/bench.rs`, `src/metrics.rs`: `--bench` and `--metrics-json`.
- `src/headless.rs`: `--headless`, a session without the interface, and its
  signal handling.
- `src/find_settings.rs`: `--find-settings`, the search and its report.
- `src/measure_latency.rs`: `--measure-latency`, two passes and the report.
- `src/wav.rs`, `src/render.rs`, `src/render_cli.rs`: WAV files, the offline
  render and `--render-wav`.
- `src/alloc_audit.rs`: allocation detector for the audio thread.

## Deliberate non-goals (for now)

- No extra software FIFO between capture and playback.
- No other audio backend.
- No MIDI or footswitch control yet.
- No IRQ priority, CPU governor or PREEMPT_RT change, ever, from nam-tui
  itself. PM QoS, THP and CPU affinity are only applied with hardening.
- No LV2, Lilv or external plugin host.
