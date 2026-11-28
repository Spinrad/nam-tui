# Roadmap

nam-tui is a personal project. This roadmap shows direction, not commitments; the order may change.

## Goal

A minimal terminal front end for NeuralAmpModeler-rs that exposes every engine option and the Linux real-time tuning around it (scheduling, CPU isolation, IRQ thread priorities), measures what each of them changes, and eventually runs on embedded hardware.

## Next: system visibility and measurements

- A read-only **System** page in the TUI: kernel preemption model; boot parameters (`isolcpus`, `nohz_full`, `rcu_nocbs`, `threadirqs`, `irqaffinity`, `mitigations`); CPU governor and frequency, SMT, C-states and PM QoS, transparent huge pages; the audio interface IRQ (thread, priority, affinity); the audio core selected by the engine; `rtprio`/`memlock` limits; sound servers holding the card. Each item gets a status and a recommendation.
- `--check` reporting the same data, with JSON output.
- A separate privileged tuning script: dry run by default, explicit apply, undo. Boot parameters are suggested, never written. nam-tui itself never runs as root.
- Measurements: round-trip latency with a loopback cable, benchmark versus live session, hardware performance counters, A/B runs for CPU isolation, build variants (`x86-64-v3` vs `native`, thin vs fat LTO, profile-guided optimization), activation precision and oversampling, ALSA MMAP versus read/write access. Every change is compared against a fixed baseline, and the worst-case block time (maximum, p99.9, xruns) matters more than the average. Method and results in `docs/performance.md`.

## Then: sound and engine options

- Input and output calibration (raw, normalized and calibrated output modes).
- Musical noise gate, and silence detection that skips inference.
- Remaining engine options: fast activations, fast preset browsing, `.nam` to `.namb` conversion.
- In-memory rebuild of dynamic WaveNet models when the quality level changes.

## Then: robustness and pedal use

- USB hot reconnect after `ENODEV` ([proposal](proposals/enodev-reconnect.md)).
- Loopback (`snd-aloop`) tests for xrun and session recovery.
- Crash reports.
- Headless mode with a systemd unit; preset changes over MIDI or a footswitch.

## Later: embedded

- Raspberry Pi image (64-bit) with a read-only root filesystem.
- Per-core build flags (Cortex-A72/A76), measured against published reference figures.

## Ongoing quality work

- Mutation testing on telemetry, the quality governor and its back-off.
- Coverage of the ALSA duplex path and UI event handling.
- Splitting the largest modules (UI, engine, model manager).
- Evaluating a safe ALSA wrapper instead of raw bindings.
- Regression references when upgrading NeuralAmpModeler-rs (odd block sizes, every oversampling mode).
