# Releasing

1. Start from a clean `main`, with no concurrent process using the repository.
2. Bump the version in `Cargo.toml` and the codename in `src/version.rs`, then
   `Cargo.lock`, `CHANGELOG.md`, release notes and documentation. Regenerate
   `docs/screenshot.txt` with the `write_screen_captures` test, update the
   README capture, and commit it in this step.
3. Run `cargo fmt --check`, clippy, tests, reference audio tests, allocation
   audit, `cargo doc`, `cargo deny check`, `cargo audit` and Miri as configured
   in CI.
4. Commit on a release branch, merge it into `main` with `--no-ff`, and wait for
   a green CI run **before creating any tag**.
5. Export `main` over the existing public worktree from `git archive`,
   preserving `public-repo/.git`, and remove files absent from the archive.
   Commit on top of the existing public commit with the noreply identity; never
   amend or force-push.
6. Create an annotated tag `vX.Y.Z` on that new public commit, with the same
   tagger identity. Do not push.
7. Rebuild from two clean clones of the public repository at different absolute
   paths and compare binary/archive SHA-256.
8. Run `scripts/check-release.sh vX.Y.Z`, smoke-test the extracted archive, and
   prepare the archive, `.sha256` and release notes with the public commit and
   fingerprints.
9. Remove build caches and superseded artifacts, keeping the published archive,
   its checksum and the notes.
