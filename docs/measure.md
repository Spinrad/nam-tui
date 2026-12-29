# Measuring

[Check the system](#check-the-system) · [Find the period](#find-the-period) ·
[Measure the latency](#measure-the-latency) · [Benchmark](#benchmark) ·
[Metrics](#metrics) · [Trace](#trace) · [RW or MMAP](#rw-or-mmap)

nam-tui comes with its own measuring tools, so that a setting is kept because it
works on your machine, not because a forum said so. In the examples, replace
`<CARD>` with your card's name; from the extracted archive, call `./nam-tui`.

## Check the system

```sh
nam-tui --check --device <CARD> --rt-hardening
```

It reads the kernel and the hardware: preemption model, kernel clock source, CPU
isolation, governor, SMT, C-states, transparent huge pages, the sound card's
interrupts, the audio core, real-time limits, memory locking, who holds the card
and which sound servers are running. Each line has a status and, where it helps,
a recommendation. `--check --json` prints the same report as JSON.

The **System** page shows it inside nam-tui, with the lines that need a running
session. Both only read: nam-tui never writes your system's configuration. With
hardening, it does ask for a low CPU wake-up latency (PM QoS) and turns
transparent huge pages off for itself, only while it runs. The bots asked for
more. We said *non*.

## Find the period

```sh
nam-tui --device <CARD> --rt-hardening --find-settings
```

`--find-settings` looks for the smallest period your card keeps, with your model
and, if one is active, your IR. It plays silence: no need to play or to turn the
volume down. It tries 256, 128, 64, 32 and 16 frames, in that order, each for 30
seconds with a buffer of 2 periods, then of 3 if 2 fails, and stops going down
when both fail. It confirms the best setting for three minutes; if that fails,
it tries the same period with 3 periods, then the next larger period. Then it
offers to save the period and the buffer, nothing else. A setting fails on any
xrun, late cycle, playback timeout or dropped frame, on a block that takes 70%
of its time budget or more, when the card strays more than 1% from 48 kHz (some
USB interfaces accept a small period they cannot keep, with no xrun reported),
or when the session stops or the card refuses the setting. Run it on an idle
machine; it usually takes 5 to 15 minutes, twice as long with an IR, and at
worst about half an hour without an IR or about an hour with one. If nothing
holds with your IR, it offers nothing.

![Output of --find-settings, from 256 frames down to 16, with the share of the budget of the worst block and the rate of the card](screenshots/find-settings.png)

This picture and the next one come from 0.3.0, whose estimate counted one block
too many: at 32 frames, it now reads 0.67 ms less.

## Measure the latency

`Lat`, in the header, is an estimate: the ALSA buffers plus the processing
delays (oversampling, resampler, cabinet, limiter), without the converters. To measure
the whole path:

```sh
nam-tui --device <CARD> --rt-hardening --measure-latency
```

`--measure-latency` measures the latency from the guitar input to the output,
converters included, with two jack cables: output 2 to input 1, and output 1 to
input 2, inputs at line level, Direct Monitor off, headphones and speakers
unplugged. Output 2 plays 40 short clicks, one a second; they go into input 1
like a guitar, through the chain, and come back on input 2. The first 20 run
with the chain bypassed, the last 20 through your model and IR, with the Input
and Output settings at 0 dB. It prints both medians, their spread, and the
estimate the header shows, which leaves out the converters, the USB transfer and
the model's own delay. It gives no result if xruns happen, or if the card runs
more than 1% below 48 kHz.

![Output of --measure-latency at 32 frames: 7.62 ms bypassed, 7.71 ms through the whole chain, 4.98 ms estimated](screenshots/measure-latency.png)

Unplug the cable between output 2 and input 1 before you play: outside this
measurement, nam-tui plays on both outputs, and that cable would make a loop.

What it gave on one interface: [measured results](results.md#latency-and-load),
and [next to an independent tool](hardware-testing.md#measured-latency).

## Benchmark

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
binary, with hardening like `run.sh`, with the options you give it, such as
`--model model.nam`, and writes `bench-<UTC time>.json` in the current directory.

The benchmark takes the place of a session: with
[hardening](usage.md#real-time), the core that the audio thread would take and
the same limit on CPU sleep; without, the CPU that Linux chooses. It says which
one before it starts, and `--bench-cpu N` chooses another.

The JSON report keeps these conditions, and the speed of that CPU: at the end, at
its lowest and at most (`cpu_cur_freq_khz`, `cpu_lowest_freq_khz`,
`cpu_max_freq_khz`). nam-tui warns when the CPU went down to less than half its
speed, as [a slowed-down CPU](results.md#when-the-cpu-gives-up) changes
everything, and when another nam-tui is playing. A speed of 0 is one that the
system does not give, as for a CPU in `nohz_full=`.

## Metrics

During a live session, per-stage timers are optional:

```sh
nam-tui --device <CARD> --metrics-json metrics.json
```

The snapshot includes input, inference, cabinet and output times, p50, p95 and
p99.9 block times, ALSA and scheduling state, CPU affinity, memory locking, CPU
governor, and the counters of the audio thread. It is written after the engine
stops; nothing is written from the audio loop.

## Trace

To see where the time of each block goes, `--trace` records, for the first
seconds of the session, the moment each stage of each block ends:

```sh
nam-tui --device <CARD> --trace trace.tsv --trace-seconds 10
```

The audio thread writes into memory reserved before it starts, and nothing is
written to disk until nam-tui exits. The file is tab-separated text with a
commented header (`# key=value`); times are `CLOCK_MONOTONIC` nanoseconds, the
clock of `nsecs` in bpftrace. When nam-tui exits, it prints the median, p99 and
maximum of each stage, and the slowest block. Recording stops when the time is
up or when the audio restarts. Without `--trace`, the audio loop runs none of
this code.

A trace file can be read again later, or on another machine:

```sh
nam-tui --trace-report trace.tsv
nam-tui --trace-export trace.tsv > trace.json
```

`--trace-report` prints the same summary as at the end of the session.
`--trace-export` writes the trace in the JSON format of the Chrome trace viewer,
which [Perfetto](https://ui.perfetto.dev) opens: one track for the audio thread,
one slice per stage, and a counter for the frames available at each wake-up.
Neither opens the sound card.

![A trace of nam-tui in Perfetto: the model stage of block 14,999 is selected and lasts 34 µs](screenshots/perfetto.png)

What a trace says about 15,000 blocks: [where the time
goes](results.md#where-the-time-goes).

While a session records a trace, the title of the screen shows `TRACE`, then
`TRACE full` when the buffer is full, or `TRACE stopped` after an audio restart.
The Log view (`l`) says where the file will be written; nam-tui writes it when
it quits.

## RW or MMAP

Transfer, on the Audio page or with `--transfer`, chooses how blocks go to and
from the card. The sound is the same, sample for sample.

- `RW`, the default: nam-tui asks the kernel to copy each block, with a system
  call each time.
- `MMAP`: the card's buffer is mapped in nam-tui's memory, and nam-tui copies the
  block itself. If the card refuses, nam-tui says so and uses `RW`.

MMAP has a reputation. Before writing it, we read what the kernel and alsa-lib
do, and lowered our expectations. A little too much, it turned out:

- **It cannot lower the latency.** A block still waits for its period, the buffer
  and the USB transfer. MMAP only saves some work of the CPU.
- **It saves CPU time.** On our card, at 32 frames, a block takes 43 µs of work
  instead of 53, out of the 667 it has ([the figures](results.md#rw-or-mmap)).
- **On a USB card, one system call stays.** In its low-latency mode, the default,
  the driver (`snd-usb-audio`) asks to be told of each write, and only a system
  call can do that. To read and write a block, `RW` makes three, `MMAP` one.
- Another kind of card may gain more. We have not tried one.

To know what it does on yours, record a trace of each, with nothing else changed:

```sh
nam-tui --device <CARD> --headless --duration 12 --transfer rw --trace rw.tsv
nam-tui --device <CARD> --headless --duration 12 --transfer mmap --trace mmap.tsv
```

The first line of each report says which transfer the card accepted. Compare the
`read`, `write` and `busy` lines, then the xruns of a longer session.
