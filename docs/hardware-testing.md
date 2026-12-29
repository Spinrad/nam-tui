# Hardware test protocol

Basic tests, unplugging the card and the latency measurement have been run on a
Behringer **UMC202HD** (48 kHz, periods from 16 to 256 frames, buffers of 2 to 4
periods). The rest of this protocol is still to be run on real hardware. Results
are only recorded from actual measurements. In the commands, replace `<CARD>`
with your card's name.

## What to record

- Exact audio interface and firmware version.
- ALSA card and driver (`/proc/asound/cards`).
- Kernel (`uname -a`), distribution, ALSA version (`pkg-config --modversion alsa`).
- CPU and AVX2/FMA support (`lscpu`), Rust version (≥ 1.99), nam-tui commit.
- Exact model (name, `.nam` or `.namb`, architecture: WaveNet A1 sizes such as
  standard or lite, the A2 slimmable WaveNet with its Full and Lite sizes, LSTM,
  ConvNet or Linear; native rate, size).
- Configuration: rate, requested period, periods, and the period and buffer
  actually negotiated (shown in the interface and logged).
- Effective SCHED_FIFO, priority and `mlock`.

## Setup

1. Check the PCMs and their capabilities:

   ```sh
   nam-tui --list-devices
   nam-tui --check --device <CARD>
   ```

2. Start conservatively with 128 frames and 2 periods:

   ```sh
   nam-tui --device <CARD> --period 128 --periods 2 \
     --model /path/to/model-A2.nam
   ```

3. Check the header: 48000 Hz, capture and playback channels, formats, actual
   period and buffer, stream linking, real-time scheduling, `mlock`, model
   architecture and topology, applied quality.

4. Do not change the CPU governor, IRQs, power settings or the kernel
   automatically. Those experiments are run separately and documented.

## DSP measurements

For each supported combination:

- periods of 32, 64 and 128 frames (then 256 if 32 or 64 are unstable);
- buffers of 2 and 3 periods;
- a real A2 model, not an empty loop.

Let it run for several minutes with `--metrics-json metrics.json`. Record the
average DSP load, the p99 and the maximum shown in the header (the maximum
appears only when the terminal is at least 100 columns wide and 28 lines high),
then from the snapshot:

- p50, p95 and p99.9 block times and the maximum processing time;
- capture and playback xruns;
- discarded frames and late cycles;
- external CPU load (`top`, `pidstat`) when useful.

Repeat with `--no-rt` for comparison. Do not claim that real-time scheduling is
better without a measurement.

## Analog round-trip latency

The latency shown by nam-tui is a software estimate. `--measure-latency`
measures the whole path with two cables. To measure it with other tools:

1. Connect an output of the interface to an input with a cable (with suitable
   attenuation if needed).
2. Send a known signal (impulse, chirp or correlated noise) into the captured
   input, with nam-tui processing it.
3. Record the input signal and the looped-back output at the same time with a
   separate acquisition tool.
4. Measure the offset by cross-correlation and break it down into:
   - ADC latency,
   - ALSA capture buffer,
   - NAM processing,
   - playback buffer,
   - DAC latency.
5. Record the value in milliseconds and in samples, with the exact period and
   buffer.

Do not derive this value from `snd_pcm_delay()` alone.

## Models and quality

- Test WaveNet A1, A2, LSTM, ConvNet, Linear, and a `.namb` file if available.
- Load 44.1 kHz and 96 kHz models: check the sound, the compensated latency and
  the absence of clicks. Oversampling must be disabled while the model is
  resampled.
- Test both gates: no click when they open, close or are switched, the pick
  attack intact after a silence, notes that ring out to the end, and correct
  behavior in bypass. Try `NAM-TUI` before and after the amp, with `AUTO` and a
  fixed release.
- Load several `.wav` IRs, toggle the cabinet on and off and check that the
  tone actually changes. Check the latency, the bypass alignment and the
  absence of clicks when an IR is replaced or removed, including its tail.
- Change model and quality: check the 10 ms crossfade and the absence of
  clicks.
- Try to load a stereo or multichannel model: it must be rejected.
- Compare Standard and Fast activations, and oversampling off, 2× and 4×, by
  ear. Check that the bypass stays aligned (compensated dry delay), and check
  the CPU load and the added latency shown.
- Check the level meters with a signal generator or a guitar: input and output
  must follow the gains, and the clip counters must increase above 0 dBFS
  without interrupting the audio.
- Turn the input and output gains quickly with 512- and 1024-frame periods: the
  change must be smooth, with no audible steps.
- Change the PCM device, period, periods, buffer, channel and RT priority, then
  apply: check that ALSA is reopened and the header is updated.
- Apply a period the driver refuses: check the rollback to the previous session
  and that the effective configuration is the one saved.
- Change period, buffer or channel from the UI, then apply: the engine must
  restart and renegotiate the parameters while keeping the model and the IR in
  memory (no reload), and show the actual values. Measure the audio gap and
  check that no xrun remains after the restart.
- Test a slimmable model: changing the quality during playback reloads the
  model outside real time, keeps the current sound while loading, then
  switches. Measure any click and the load time.
- Check that a non-slimmable model shows "not adjustable" for quality.
- Trigger a load failure: the current model must stay active.

## Recovery and robustness

- Overload the CPU on purpose (a build, a load generator) and check the xrun
  counters and the recovery.
- Suspend and resume the machine or the interface if the hardware allows it.
- Unplug and replug the USB interface: the engine must show `waiting`, keep the
  model and the IR, and resume the same session when the card returns; a card
  held by another program must show the busy message and keep waiting.
  nam-tui must not panic. `--headless` prints the waiting and back lines on
  stderr.
- Test periods of 32 and 64 frames with buffers of 2 and 3 periods.
- Load an A2 model during playback: the current sound must continue, then the
  new model must take over; a failure must be shown.
- Check the actual `mlock`, SCHED_FIFO, THP, PM QoS and affinity, and compare
  with and without `--rt-hardening`.
- Check that `retired_leaks` stays at 0 and note any `ftz_restores` (DSP page or
  `--metrics-json`).

## Results

| Interface | Kernel | ALSA | Model | Period | Buffer | Avg DSP | p99 | Xruns | Analog latency |
|---|---|---|---|---|---|---|---|---|---|
| Behringer UMC202HD (USB 2.0) | 6.8.0 (Ubuntu), `preempt=full`, `threadirqs`, audio core isolated | snd-usb-audio | WaveNet (a Fender Deluxe Reverb capture) | 32 | 64 | 4.7% | not measured (p99.9: 60 µs) | 0 in 20 min | [below](#measured-latency) |
| Behringer UMC202HD (USB 2.0) | same | snd-usb-audio | same | 64 | 128 | 4.5% | not measured (p99.9: 110 µs) | 0 in 3 min | [below](#measured-latency) |
| Behringer UMC202HD (USB 2.0) | same | snd-usb-audio | same | 16 | 32 | not usable | not usable | 0, but the card runs at 36 kHz | not run |

No cell is filled in without a real measurement. A test that has not been run
is marked "not run".

These rows come from one laptop (AMD Ryzen 5 3500U, TSC clock, `performance`
governor on the audio core, nam-tui with `--rt-hardening --rt-cpu`) on 23
December 2026, at rest. At 16 frames, ALSA accepts the period but the card
moves 36,000 frames a second instead of 48,000, with no xrun; nam-tui now
measures this and warns. At 64 × 2, the worst block was 131 µs with the
audio thread in real time on the isolated core, 456 µs without
`--rt-hardening`, and 817 µs without real time. `cyclictest` on the audio
core woke up at worst after 1,681 µs with the CPU idle states free, and after
16 µs with them held off (`/dev/cpu_dma_latency` at 0). With other programs
running, xruns appeared at 32 frames; `--find-settings`, on another day,
settled on 64 × 2. The build was a development tree between 0.3.0-dev.5 and
0.3.0-dev.6. The card ran at S32_LE, two channels, 48 kHz; the audio thread
ran SCHED_FIFO 70 with memory locked. The interface's firmware and the ALSA
library version were not recorded.

## Measured latency

| Interface | Period | Buffer | Chain bypassed | Whole chain | Header estimate | `alsa_delay` |
|---|---|---|---|---|---|---|
| Behringer UMC202HD | 128 | 256 | 20.50 ms (1 session) | 20.58 ms | 17.31 ms | not run |
| Behringer UMC202HD | 64 | 128 | 11.83 to 12.10 ms (7 sessions) | 11.81 to 12.08 ms | 8.67 ms | 11.85 ms |
| Behringer UMC202HD | 32 | 64 | 7.52 to 7.62 ms (3 sessions) | 7.58 to 7.71 ms | 4.33 ms | 7.54 ms |

Measured with `--measure-latency` and two jack cables on 26 and 27 December
2026, on the same laptop, without an IR or oversampling. Every session found its
40 pulses; inside a session, the pulses agreed within 0.12 ms. On the 26th, a
high-gain amp capture and a development tree between 0.3.0-dev.6 and
0.3.0-dev.7; on the 27th, a Fender Deluxe Reverb capture and 0.3.0: one session
at 128 frames, one at 64 and two at 32.

- `alsa_delay` (package `zita-alsa-pcmi-utils`) measures the same loop, from
  output 1 to input 2, with its own code and without nam-tui. The two agree, so
  this latency comes from the interface and its driver.
- The estimate is 6.5 periods at every setting. What it leaves out is the same
  at every period, 3.1 to 3.4 ms: the converters and the USB transfer of this
  card. (The versions measured counted the block twice. The table has the
  estimate they gave, without the extra block.)
- From one session to the next, the result at 64 frames moved in steps of 6
  frames, which is the length of one USB microframe (125 µs) at 48 kHz.
- The whole chain and the bypass differ by less than 0.1 ms. That is within
  what the detection can tell on a distorted pulse: do not read the model's own
  delay from it.

The load that goes with these periods, and where the time of a block goes, are
in [Measured results](results.md).

One interface on one laptop: another card or another machine will give other
numbers.
