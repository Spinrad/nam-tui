# Measured results

[Conditions](#conditions) · [Smallest period](#smallest-period) ·
[Latency and load](#latency-and-load) ·
[Where the time goes](#where-the-time-goes) ·
[When the CPU gives up](#when-the-cpu-gives-up) ·
[How deep the CPUs sleep](#how-deep-the-cpus-sleep) ·
[RW or MMAP](#rw-or-mmap)

What nam-tui's own tools gave on one machine. [Measuring](measure.md) explains
how to run them on yours, where the numbers will be different.

## Conditions

- nam-tui 0.3.0, on 27 December 2026.
- A laptop with an AMD Ryzen 5 3500U, on Ubuntu's 6.8.0 kernel with
  `preempt=full` and `threadirqs`. CPUs 6 and 7 are isolated from the other
  programs, the clock source is the TSC and the governor is `schedutil`.
- A Behringer UMC202HD, over USB: 48 kHz, two channels, S32_LE.
- `--rt-hardening --rt-cpu 6`: the audio thread runs on CPU 6 in SCHED_FIFO 70,
  with its memory locked.
- One model, a capture of a Fender Deluxe Reverb at full quality, without an IR
  or oversampling.

## Smallest period

![Output of --find-settings: 256, 128, 64 and 32 frames pass, with a worst block of 5, 6, 13 and 17% of the budget; 16 frames fail because the card runs at 35,994 Hz; 32 × 2 is confirmed for 3 minutes](screenshots/find-settings.png)

`--find-settings` kept 32 frames with two periods of buffer. At 16 frames the
CPU is not the limit: the card itself runs at 36 kHz instead of 48 kHz.

## Latency and load

![Slowest block against measured latency: 17% at 7.71 ms with 32 frames, 13% at 11.92 ms with 64, 6% at 20.58 ms with 128](charts/latency-load.svg)

| Period | Buffer | Chain bypassed | Whole chain | Header estimate | Slowest block |
|---|---|---|---|---|---|
| 32 | 64 | 7.62 ms | 7.71 ms | 4.33 ms | 17% |
| 64 | 128 | 11.83 ms | 11.92 ms | 8.67 ms | 13% |
| 128 | 256 | 20.50 ms | 20.58 ms | 17.31 ms | 6% |

The latency comes from `--measure-latency`, with two cables, and includes the
converters. The header estimate leaves them out: 3.3 ms on this card, whatever
the period. (0.3.0 counted one block too many, as in the picture above, 5.0 ms at
32 frames. The table leaves that block out.) Each figure is the median of 20
pulses, and the pulses agreed within 0.02 ms. The slowest block comes from the 30-second trials of `--find-settings`:
its time, as a share of the time it has. That tool refuses a setting from 70%.

A shorter period leaves less time to absorb a delay, so the slowest block weighs
more. With this model, there is still a lot of room left at 32 frames.

The other sessions, and an independent tool that agrees, are in [measured
latency](hardware-testing.md#measured-latency).

## Where the time goes

![Share of each stage in the work of a 32-frame block: model 71.5%, write 17.5%, read 7.0%, and 4% for the six others](charts/stages.svg)

`--trace` timed every stage of 15,000 blocks of 32 frames, 10 seconds of sound.
A block needs 48 µs of work on average, 7% of the 667 µs it has. The model takes
nearly three quarters of it. Copying the samples to and from the card takes
another quarter, and the time is nearly the same with 64 frames: that is the
price of short periods. Everything else in nam-tui adds up to 4%.

The chart shows averages, because they add up. `--trace-report` gives medians
and extremes, waits included:

```text
nam-tui trace: 15000 blocks, 10.0 s, period 32 at 48000 Hz (budget 666.7 µs), stopped when full
stage         median       p99       max  (µs)
wait           701.1     707.6     745.8
read             3.3       4.4       8.8
input            0.6       0.8       5.0
model           33.8      44.3      51.9
fade             0.2       0.2       3.8
cab              0.1       0.1       0.6
mix              0.2       0.4       4.2
out              0.3       0.4       9.6
wait_out         0.2       0.3       4.3
write            8.4      10.4      16.4
end              0.1       7.4      15.7
busy            47.0      63.7      74.6
slowest busy block: #2256, 74.6 µs (11.2% of the budget)
```

The median wait is longer than a period, and that is normal here: the blocks do
not come at a regular pace. One in three comes about 500 µs after the previous
one, the others about 750 µs after, and the average is 667 µs. These are whole
numbers of USB microframes (125 µs), so the pace seems to come from the card's
transfers.

## When the CPU gives up

The same day, this laptop twice ran the same model six to seven times slower,
for a few minutes, then went back to normal by itself. The benchmark ran during
the second time, and its report (`--bench-json`) gives the speed of its CPU: it
said 400 MHz.

| Same model | Usual | Slowed down |
|---|---|---|
| Cost of the model | 0.94 µs per sample, measured at load | 6.0 to 6.9 µs per sample, `--bench` |
| DSP load at 32 frames, on screen | 5 to 6% | 40% |

Even then, one minute at 32 frames passed without an xrun, but another session
counted more than 200 of them in two minutes. We do not know yet what slowed the
CPU down. The usual suspects are the laptop's own protections against heat or a
weak power supply, which act below the kernel and its governor. What to check:
[Troubleshooting](troubleshooting.md). Since then, we found that nam-tui itself
kept this laptop [hotter than it had to](#how-deep-the-cpus-sleep).

## How deep the CPUs sleep

An idle CPU sleeps, and the deeper it sleeps, the longer it takes to wake up.
With `--rt-hardening`, nam-tui therefore limits the sleep of every CPU while it
runs. Up to 0.4.0-dev.2 it allowed none, and a CPU that may not sleep spins at
full speed, doing nothing. CPU sleep, on the Audio page, now sets that limit. On
28 December 2026 we measured its three values on the same laptop, otherwise
idle, about three minutes each:

| CPU sleep | Temperature | Wake-up of the audio core, average and worst | Cost of the model, blocks of 32 |
|---|---|---|---|
| `NONE`, as before | 67 °C | 7 and 20 µs | 1.46 µs per sample |
| `LIGHT`, the default | 53 °C | 5 and 18 µs | 1.43 µs per sample |
| `DEEP`, no limit | 50 °C | 5 and 16 µs | 1.17 µs per sample |

The wake-ups come from `cyclictest`, every 667 µs, the pace of 32-frame blocks,
and the cost from `--bench`; a small script held the limit, and nam-tui was not
playing. The script allowed wake-ups of 1 µs for `LIGHT`; nam-tui allows 2, which
many Intel CPUs need. On this CPU it is the same: its lightest sleep takes 1 µs to
leave, the next one 400.

`NONE` costs 14 °C and gives nothing back. `DEEP` looks best here: when the other
cores really sleep, the CPU can run the one that works faster. But an earlier
test, without a limit and in other conditions, had seen a wake-up take 1.7 ms,
the time of two and a half blocks. So `LIGHT` is the default, and `DEEP` is worth
a try: watch the xruns.

## RW or MMAP

On 28 December 2026, `--trace` compared the two
[transfers](measure.md#rw-or-mmap) on the same laptop and the same card, with
what became 0.4.0-dev.3: 32 frames, two periods, hardening on `AUTO` (the audio
thread takes CPU 6 by itself), no limit on CPU sleep, one run of 15,000 blocks
each.

| | `RW` | `MMAP` |
|---|---|---|
| Reading a block, median | 3.3 µs | 0.4 µs |
| Writing a block, median | 8.9 µs | 2.0 µs |
| All the work of a block, median | 53.3 µs | 43.1 µs |
| Slowest block | 87.0 µs | 79.8 µs |

No xrun in either. MMAP saves 10 µs per block: a fifth of the work, and 1.5% of
the 667 µs a block has. After reading the kernel, we had promised less. The
latency does not depend on it.

One run of each, on one card: `RW` stays the default for now.
