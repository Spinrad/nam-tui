# Technical references

Documentation read before and during implementation, with the decisions that
came out of it. No code from the projects below has been copied or adapted.

## NAM engine

- [NeuralAmpModeler-rs repository](https://github.com/fabiohl/NeuralAmpModeler-rs)
- [API documentation](https://docs.rs/NeuralAmpModeler-rs)
- [Crate README](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/README.md)
- [Engine architecture](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/architecture.md)
- [Quality contract](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/quality-contract_x86_zen3_laptop.json)
- [`.namb` specification](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/namb-spec.md)
- [Neural Amp Modeler (upstream project)](https://github.com/sdatkinson/neural-amp-modeler)
- [NeuralAmpModelerCore (upstream C++ engine)](https://github.com/sdatkinson/NeuralAmpModelerCore)
- [NeuralAudio](https://github.com/mikeoliphant/NeuralAudio)

What shaped nam-tui:

- The crate requires Rust **1.99.0** (edition 2024) and `x86-64-v3` on x86_64
  (AVX2, FMA, BMI, F16C, LZCNT, MOVBE), or NEON on aarch64 (nam-tui has not
  been built or tested on aarch64 yet).
- It needs Linux **≥ 6.3** for `memfd_create(MFD_NOEXEC_SEAL)` in its delay
  lines (`src/dsp/mirror_buf/posix.rs`, and its README).
- `load_and_build_model(path, &SystemSnapshot, dual_mono, LoadOptions)` does all
  the work outside real time: I/O, JSON or binary parsing, weight allocation,
  SIMD prewarm.
- `StaticModel::process(input, output)` is the real-time entry point. The crate
  documents no allocation, no lock and no blocking I/O on this path, and
  requires the host to enable DAZ/FTZ on the audio thread
  (`math::common::set_daz_ftz()`).
- The `input_mult_adj` and `output_mult_adj` multipliers come from the loader
  and must be applied by the host around the model.
- `StaticModel::set_slimmable_size()` changes the quality of a `Container`. Up to
  4.0, it reset the selected sub-model at once, which must not happen on the
  audio thread, so nam-tui reloads the model outside real time to apply a new
  quality. Since 5.0, it can prepare the sub-model a little at each block, which
  is what nam-tui does with Quality change on `LIVE`.
- Models whose native rate is not 48 kHz are resampled with `NamResampler`
  (8 kHz to 176.4 kHz); rates outside that range are rejected explicitly.

## ALSA

- [PCM interface overview](https://www.alsa-project.org/alsa-doc/alsa-lib/pcm.html)
- [PCM API](https://www.alsa-project.org/alsa-doc/alsa-lib/group___p_c_m.html)
- [Direct (MMAP) access](https://www.alsa-project.org/alsa-doc/alsa-lib/group___p_c_m___direct.html)
- [alsa-lib test programs](https://github.com/alsa-project/alsa-lib/tree/master/test)
- What MMAP can and cannot save, read in
  [`sound/usb/pcm.c`](https://github.com/torvalds/linux/blob/v6.8/sound/usb/pcm.c)
  and [`sound/core/pcm_native.c`](https://github.com/torvalds/linux/blob/v6.8/sound/core/pcm_native.c)
  (Linux 6.8), and in
  [`src/pcm/pcm_hw.c`](https://github.com/alsa-project/alsa-lib/blob/v1.2.11/src/pcm/pcm_hw.c)
  (alsa-lib 1.2.11)

What shaped nam-tui:

- Hardware parameters are negotiated through constraints. nam-tui reads back
  the effective values after `snd_pcm_hw_params()` and rejects a configuration
  above the maximum block size.
- `snd_pcm_wait()` and `snd_pcm_poll_descriptors()` do not guarantee that a
  full period is available, so the code always checks `snd_pcm_avail_update()`
  after waiting.
- `snd_pcm_link()` synchronizes state transitions; on its own it does not prove
  a shared clock. nam-tui tries to link the streams and also works without it.
- `snd_pcm_delay()` is the delay inside the ALSA buffer, not the ADC → DAC
  latency. Read just after the write, it contains the block. The interface adds
  the processing delays, and shows the sum as a software estimate.
- Interleaved read/write access (`snd_pcm_readi`/`snd_pcm_writei`) is the
  default: one copy per direction, simple and verifiable code. MMAP access is an
  option. It goes through `snd_pcm_mmap_begin` and `snd_pcm_mmap_commit`:
  `snd_pcm_mmap_readi` and `snd_pcm_mmap_writei` ask the kernel for the
  position each time (`hwsync`, in alsa-lib's `pcm.c`), and that system call is
  what MMAP is there to avoid.
- Software thresholds are set for a manual start: `start_threshold` above the
  buffer size to prevent an automatic start, and `avail_min` at the effective
  block size.
- When one stream negotiates a larger period than the other, the smaller block
  is used and `avail_min` is adjusted.

## PiPedal

- [Repository](https://github.com/rerdavies/pipedal)
- [Audio latency guide](https://github.com/rerdavies/pipedal/blob/main/docs/AudioLatency.md)
- [ALSA implementation](https://github.com/rerdavies/pipedal/blob/main/src/PiPedalAlsa.cpp)

Takeaways: separate capture and playback, buffer negotiation, a real-time audio
thread, error recovery, and physical latency measurement with an analog
loopback. These ideas guided the structure; neither the architecture nor the
code was reused.

## Ardour

- [Repository](https://github.com/Ardour/ardour)
- [ALSA backend](https://github.com/Ardour/ardour/tree/master/libs/backends/alsa)
- [AlsaAudioBackend reference](https://ardour.org/files/doxygen/classARDOUR_1_1AlsaAudioBackend.html)

Takeaways: a separate processing thread, duplex synchronization, DSP load
measurement, device state handling. Ardour is far broader than nam-tui; only
the principles were kept.

## Linux real time

- [Kernel real-time documentation](https://www.kernel.org/doc/html/latest/core-api/real-time/index.html)
- [sched(7)](https://man7.org/linux/man-pages/man7/sched.7.html)
- [cpuidle](https://www.kernel.org/doc/html/latest/admin-guide/pm/cpuidle.html)
- [ALSA low latency howto](https://www.alsa-project.org/wiki/Low_latency_howto)
  (from the Linux 2.6 era; still useful for the concepts)

Takeaways: SCHED_FIFO is requested with a configurable priority (70 by default)
and PREEMPT_RT is not required. `mlockall()` is called only when real time is
requested and the memlock limit is unlimited; otherwise the log says why memory
was not locked. CPU latency PM QoS, CPU affinity and transparent huge pages are
only changed with hardening. IRQ priorities, the CPU governor and kernel
parameters are never changed by nam-tui.

- [A Preliminary Assessment of the Real-Time Capabilities of Real-Time Linux on Raspberry Pi 5](https://antonio.paolillo.be/publications/workshops/ecrtsOspert2024_dewit_rtlinux_paper.pdf)
  (Dewit, Paolillo, Goossens, OSPERT 2024) and its
  [reproducible setup](https://github.com/apaolillo/rtlinux)

On a Raspberry Pi 5 under full load for one hour (stress-ng and iperf3,
cyclictest at a 100 µs interval and priority 99), the worst scheduling latency
was 36.8 ms with the stock 6.6 kernel and 124 µs with PREEMPT_RT, neither of
them tuned. 36.8 ms would underrun any buffer shorter than about 1,770 frames at
48 kHz; 124 µs is about a tenth of a 64-frame period. On that board, only
PREEMPT_RT kept the worst case within a small buffer. On any machine, a
cyclictest run at nam-tui's own priority, idle and under load, gives the
scheduling floor that nam-tui's worst block times are compared against.

## Terminal interface

- [Ratatui 0.29](https://docs.rs/ratatui/0.29.0/ratatui/)
- [Crossterm 0.28](https://docs.rs/crossterm/0.28.1/crossterm/)

Takeaways: the screen refreshes at about 15 Hz and only reads atomics; a panic
hook restores the terminal. The UI never touches the audio streams: it only
lists devices and prepares cabinet IRs, outside real time.

## History

The first version hosted the `neural_amp_modeler.lv2` plugin through a small
Atom/Worker/URID host. That approach was removed: the project no longer uses
LV2, Lilv or any external plugin.
