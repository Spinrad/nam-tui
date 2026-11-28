# Changelog

All dates are UTC. Format: Keep a Changelog.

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

## [0.1.0] - 2026-11-25

- First version (unpublished).

[Unreleased]: https://github.com/Spinrad/nam-tui/compare/v0.2.1...HEAD
[0.2.1]: https://github.com/Spinrad/nam-tui/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/Spinrad/nam-tui/releases/tag/v0.2.0
