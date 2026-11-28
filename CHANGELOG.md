# Changelog

All dates are UTC. Format: Keep a Changelog.

## [0.2.1] - 2026-11-28 "El Finlandés"

### Added

- End-to-end tests for constant-gain reference equality and path smoothing.
- Test saturation coverage for model/IR retirement parking.
- `retired_leaks` and `ftz_restores` telemetry counters.
- English user interface, CLI, diagnostics and documentation.
- Shellcheck CI stage and startup CPU checks.

### Changed

- Per-sample gain smoothing during transitions, with an exact fixed-gain path at rest.
- Startup check validates kernel, rtprio and memlock with actionable messages.
- Device examples use stable `hw:CARD=<id>,DEV=<n>` names.
- Public roadmap and release procedure.

### Fixed

- `desired_model` no longer published before a successful load.
- Concurrent `SharedText` writers and reader ordering.
- UI rollback flag arming.
- Model-switch click with oversampling.
- Outgoing model uses its own input calibration during a fade.
- DSP load is computed from counter deltas, not a lifetime average.
- Model and IR no longer reload from disk on every buffer change.
- Adaptive quality oscillation; SlimOverride in `Off` mode.
- `poll` errno sign and ALSA error-handler pointer lifetime.
- Loader wakeups reduced to 100 Hz.
- Oversampling telemetry after a resampled model.

### Known limits

- No hot USB reconnect after `ENODEV`; restart the application.
- Linux kernel >= 6.3, glibc 2.39 tested, x86-64-v3 only.
- No dBu calibration, MusicalNoiseGate or silence detector.
- Partial hardware ALSA coverage; `snd-aloop` local only.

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
