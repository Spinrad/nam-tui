# AGENTS.md

Rules for coding agents (and humans) working on nam-tui. Read them before changing anything.

## Real-time audio path

- Once its streams have started, the audio thread never allocates, frees, locks, logs or does file I/O, recovery included. It only waits on ALSA (`poll`) and reads and writes its PCMs; ALSA recovery runs on this thread in `SCHED_OTHER`. The only logging exception is a refused `SCHED_FIFO` promotion, which leaves the thread in `SCHED_OTHER`. Set-up work happens before the streams start. Use the existing SPSC queues, atomics and preallocated buffers. Models are built by the loader thread and IRs by the interface thread, never on the audio thread; both are freed by the loader thread.
- No busy waiting shared between the SCHED_FIFO thread and a SCHED_OTHER thread.
- The allocation detector tests must stay green.
- A new function called from the audio loop, from recovery, or between the start of the streams and the loop gets the `#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]` attribute.

## NeuralAmpModeler-rs

- The engine is NeuralAmpModeler-rs, pinned to an exact version in `Cargo.toml`. Never patch, vendor or fork it. Upgrades are separate, deliberate commits. Call it NeuralAmpModeler-rs in the docs, the comments and the messages. `NAM-RS`, its short name, is only for the labels and the help of the interface. Never write `nam-rs`, another crate; the values already saved in the settings keep it.
- Layers are skipped only when the user asks for it (Layers, `--layers`), through `src/nam/layers.rs`; all of them play by default. Nothing else calls `set_effective_layers`, adaptive quality included.
- Do not change the model resampler carry logic without a test that proves the change.

## Tests and audio references

- Never regenerate golden files and never loosen the 1e-6 tolerance without explicit approval. If a golden fails, stop and report.
- A regression test must fail when the bug it guards is reintroduced. Show that failure in your report.
- Run `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, the full test suite and the goldens before every commit.

## Text and documentation

- User-facing text and documentation are written in English.
- Never translate or rewrite text with automated replacements (sed, regular expressions, scripts). Rewrite by hand and review every string.
- Report what you actually did, including what you did not do. A check that can pass without the work being done proves nothing.

## Performance

- Only report measurements taken on an idle machine. Compare every change with a fixed baseline. The worst-case block time (maximum, p99.9, xruns) matters more than the average.

## Repository and releases

- One agent writes to the repository at a time.
- Never push, publish a tag or create a release. Never commit secrets, personal paths or host names.
- Keep commits atomic and commit messages factual.
- Settings and preset files written by earlier versions must keep loading: never change a serialized key.
- A new option goes in the list of `src/options.rs`, whose tests name what is missing. Then `cargo test --lib options::regenerate_the_documentation -- --ignored --exact` updates `docs/options.md`.

## Scope

- No new features in a fix release. When in doubt, stop and ask.
