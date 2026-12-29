## Summary

## Checks

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --locked --all-targets -- -D warnings`
- [ ] `cargo test --locked`
- [ ] frozen audio references and allocation audit
- [ ] `cargo doc --no-deps` with no warnings

## Real-time rules

- [ ] no allocation, lock or I/O added to the audio loop
- [ ] `NeuralAmpModeler-rs` still pinned to `=5.0.0`
- [ ] no audio change without reference coverage
