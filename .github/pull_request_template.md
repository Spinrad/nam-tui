## Summary

## Checks

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --locked --all-targets -- -D warnings`
- [ ] `cargo test --locked`
- [ ] frozen audio references and allocation audit
- [ ] `cargo doc --no-deps` with no warnings
- [ ] `scripts/check-release.sh`

## Real-time rules

- [ ] no allocation, lock or I/O added to the audio loop
- [ ] `nam-rs` still pinned to `=4.0.0`
- [ ] no audio change without reference coverage
