# Changelog

All dates are UTC. Format: Keep a Changelog.

## [Unreleased]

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
- `--check` prints the same report, including the audio core nam-rs would choose when hardening is on; `--check --json` prints it as JSON.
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

[Unreleased]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev.2...HEAD
[0.3.0-dev.2]: https://github.com/Spinrad/nam-tui/compare/v0.3.0-dev...v0.3.0-dev.2
[0.3.0-dev]: https://github.com/Spinrad/nam-tui/compare/v0.2.1...v0.3.0-dev
[0.2.1]: https://github.com/Spinrad/nam-tui/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/Spinrad/nam-tui/releases/tag/v0.2.0
