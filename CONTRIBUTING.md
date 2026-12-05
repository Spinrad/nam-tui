# Contributing

## Requirements

- Rust 1.99.1 (see `rust-toolchain.toml`);
- Linux kernel >= 6.3, x86-64-v3 CPU;
- ALSA (`libasound2-dev`, `pkg-config`);
- for hardware tests: an ALSA card and, when possible, `snd-aloop`.

## Checks before committing

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo doc --no-deps
cargo deny check
cargo audit
```

`scripts/check-release.sh` is for releases only: it needs the release tag (see
RELEASING.md).

Audio reference tests compare samples with a **max and RMS tolerance of 1e-6**.
This covers CPU/FMA and reduction-order differences without hiding a DSP change.
Allocation audits and integration tests must stay green. A hardware-only test is
`#[ignore]` with an explicit reason; it must never "pass" silently.

## Non-negotiable real-time rules

- zero allocation, locks or I/O in the audio loop;
- no busy-waiting between the SCHED_FIFO thread and a SCHED_OTHER thread;
- never call `set_effective_layers`;
- `NeuralAmpModeler-rs` remains pinned to `=4.0.0`;
- every audio change must pass the frozen references and allocation audit;
- `panic = "unwind"` is required by the audio thread's `catch_unwind`.
