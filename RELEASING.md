# Releasing

1. Start from a clean `main`, with no concurrent process using the repository.
2. Update the version and codename in `Cargo.toml`, then `Cargo.lock`,
   `CHANGELOG.md`, release notes and documentation.
3. Run `cargo fmt --check`, clippy, tests, reference audio tests, allocation
   audit, `cargo doc`, `cargo deny check` and `cargo audit`.
4. Commit on a release branch, merge it into `main` with `--no-ff`, and wait for
   a green CI run **before creating the tag**.
5. Create an annotated tag `vX.Y.Z` on `main`.
6. Rebuild from two clean clones of the public repository at different absolute
   paths and compare binary/archive SHA-256.
7. Run `scripts/check-release.sh vX.Y.Z`, smoke-test the extracted archive, and
   publish the archive, `.sha256` and release notes.
8. After the version bump, regenerate `docs/screenshot.txt` with the
   `write_main_screen_capture` test, update the README capture, and commit it.
9. Remove build caches and superseded artifacts, keeping the published archive,
   its checksum and the notes.
