# How we know it works

Each guarantee below comes with what enforces it and the command that replays
it. Where a check has limits, they are written next to it. A claim in this
repository that has no line here is a description, not a guarantee.

## Guarantees

| Guarantee | Enforced by | Replay |
|---|---|---|
| Inside its processing loop, the audio thread does not allocate, lock, sleep or do file I/O. | At build time, every nam-tui function the loop calls carries `#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]`, and `clippy.toml` lists the calls they may not make. At run time, a counting allocator (`src/alloc_audit.rs`) counts every Rust allocation the loop makes, NeuralAmpModeler-rs included; the engine tests require zero, and the header shows the live count. | `cargo clippy --locked --all-targets -- -D warnings` and `cargo test --locked` |
| Changes to the sound do not go unnoticed. | Frozen audio references, compared sample by sample at 1e-6. | `cargo test --locked` |
| The processed and the dry signal line up. | Models with a known delay (`Linear` fixtures) and Dirac impulse responses at 48 and 44.1 kHz: the announced latency equals the measured delay, with an IR and through the resampler. A real amp oversampled at 2× and 4×, moved back by the announced latency, matches the same amp without oversampling. | `cargo test --locked` |
| `--render-wav` runs the chain of a session. | It drives the same block processing as the audio thread. A test compares its output, bit for bit, with the chain the engine tests drive, for three models, with and without an IR and 2× oversampling; another renders the same file twice and compares the two. | `cargo test --locked` |
| Through ALSA, a session's output matches `--render-wav` bit for bit. | A test run by hand on the `snd-aloop` virtual card, [described below](#the-loopback-test). | `sudo modprobe snd-aloop`, then `cargo test --locked --test duplex_loopback -- --ignored --exact loopback_matches_render_sample_by_sample` |
| The lock-free queues, the telemetry seqlock and the trace buffer have no data race that Miri can find. | Miri, 8 seeds, in CI. | `MIRIFLAGS=-Zmiri-many-seeds=0..8 cargo +nightly miri test --lib ipc::`, then `telemetry::` and `audio::trace` |
| Every `unsafe` block says why it is sound. | `#![deny(clippy::undocumented_unsafe_blocks)]` and `#![deny(unsafe_op_in_unsafe_fn)]`: clippy refuses an `unsafe` block without a `SAFETY:` comment, and the compiler refuses an unsafe call outside an `unsafe` block, even inside an `unsafe fn`. | `cargo clippy --locked --all-targets -- -D warnings` |
| Tracing costs nothing when it is off. | The audio loop is generic over its tracer, and the default one is empty. A script reads the release binary: the block processing without tracing calls no clock, and the two traced versions do. The loop around it reads the clock for its own deadlines and the DSP load, traced or not. | `scripts/check-zero-cost.sh`, in CI |
| A panic on the audio or loader thread does not touch the terminal. | Only the thread that installed the panic hook restores the terminal; the other threads keep their message, which is printed once nam-tui has restored the terminal. | `cargo test --locked --test panic_hook` |
| What you change in the interface is saved, however the session ends. | A test runs the program in a pseudo-terminal, on a card that does not exist, changes a setting, then quits, closes the terminal or sends `SIGHUP`, `SIGTERM` or `SIGINT`, and reads the settings back. | `cargo test --locked --test interface_session` |
| A published release can be rebuilt bit for bit. | `scripts/build-release.sh` builds a tag in a fresh clone; the release procedure builds it twice and compares the two archives. 0.3.0-dev.3 was rebuilt later with the same SHA-256. | [RELEASING.md](../RELEASING.md), step 7 |
| Dependencies are allowed, audited and credited. | `cargo deny` (licenses, advisories, bans, sources) and `cargo audit` in CI; `THIRD_PARTY_LICENSES.md` is generated from `Cargo.lock` and shipped in the archive. `.cargo/audit.toml` accepts three advisories on indirect dependencies (`paste`, and `lru` through ratatui), each with its reason. | `cargo deny check`, `cargo audit`, `scripts/update-licenses.sh` |
| Documentation links lead somewhere. | `scripts/check-links.sh`, in CI and on the release archive. | `scripts/check-links.sh .` |

## The loopback test

The test starts a headless session on the `snd-aloop` virtual card, plays a
sweep and impulses at the other end, records what comes back and compares it
with the render of the same file: the test requires the same samples and the
same delay at the start and at the end, from the end of the first second (the
first model fades in), for a linear model and a WaveNet. It needs `snd-aloop`
and real-time limits; a session with xruns (the virtual card's timer is not
representative) is run again, up to three times. Checked on 22 December 2026:
identical in every clean session.

## Tests that can fail

A test is only worth something if it fails when the code is wrong. Two habits
check that:

- a bug fix comes with a test that fails without the fix; before the fix is
  committed, the bug is put back in a copy of the tree and the test is shown
  failing;
- every change runs `cargo mutants --in-diff` on its own diff. A surviving
  mutant gets a test or, when it cannot change what the program does, a
  comment at the mutated line that says why. This is how changes are made
  here; nothing in the CI enforces it.

On the dev.4 code, before its last fixes, a full run over the whole crate tried
3,932 mutants: 2,819 caught, 867 missed, 23 timeouts, 223 that did not build.
That is 76% of the mutants that built, against 69% on 5 December 2026. Of the
missed ones, 297 are in code that needs a sound card (`src/alsa/`,
`src/audio/duplex.rs`, `src/rt.rs`) and 170 in the benchmark; most of the others
are in the quality governor (`src/nam/manager.rs`), the audio loop
(`src/audio/engine.rs`) and the key handling (`src/ui/actions.rs`). The reports
of these runs are not kept in the repository. The command is

    cargo mutants --gitignore=true --jobs 2 --timeout 240

and it takes about 29 hours of computing with two jobs.

## What is not proven

- The allocation counter sees Rust allocations only, and only inside the
  processing loop: not while the streams start, not at shutdown. A `malloc`
  inside libasound, or anything in the kernel, is not counted.
- The lint refuses only the calls it can name: it does not see `Clone::clone`
  on a `String` or a `Vec`, conversions such as `to_vec`, or code inside
  NeuralAmpModeler-rs and libasound. The list of the functions the loop calls
  is kept by review.
- `scripts/check-zero-cost.sh` reads only the block processing. The five
  marks the loop itself makes (`wait`, `read`, `wait_out`, `write`, `end`)
  are empty when tracing is off; that is checked by reading the code, not by
  the script.
- When libasound reports an error, nam-tui's callback formats the message with
  `vsnprintf`. Whether libasound ever calls it from the audio thread, and
  whether `vsnprintf` allocates there, is not established.
- The frozen references were produced by nam-tui itself: they show that the
  sound did not change, not that it is right. What is right is checked on
  signals with a known answer, as in the alignment line above.
- CI has no sound card. The ALSA paths are only exercised by hand, on one
  interface; its results are in the
  [hardware test protocol](hardware-testing.md).
- No test can promise a session without xruns: that depends on the machine.
  `--check` and the System page show what is in the way.
- The real latency, converters included, was measured on one interface only; see
  the [results](hardware-testing.md#measured-latency).
- Benchmarks are not compared with a stored baseline yet.
- `--render-wav` checks the signal processing only: not ALSA, not timing, not
  xruns. Adaptive compute, which depends on timing, is off in it.
