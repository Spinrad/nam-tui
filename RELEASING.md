# Releasing

nam-tui is developed in a private repository and published to
`Spinrad/nam-tui` as one commit per release. These are the steps, in order.

1. Start from a clean `main`, with no other process using the repository.
2. Bump the version in `Cargo.toml` and the codename in `src/version.rs`, build
   once so that `Cargo.lock` follows, then update `CHANGELOG.md` and the
   documentation, with the version badges and the Download table of the README.
   Regenerate the text screenshots and commit them in this step:

   ```sh
   cargo test --locked ui::tests::write_screen_captures -- --ignored --exact
   ```

   Retake the PNG screenshots in `docs/screenshots/` if the screens changed.
3. Run the checks of the CI: `shellcheck scripts/*.sh`, `cargo fmt --check`,
   `scripts/check-links.sh .`,
   `cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`
   (frozen audio references and allocation audit included),
   `cargo build --release --locked` then `scripts/check-zero-cost.sh`,
   `cargo deny check` and `cargo audit`; Miri runs in the CI only. Run
   `cargo doc --no-deps` too, which the CI does not. Then run
   `scripts/update-licenses.sh --check`, which the CI does not run; if it
   reports the file out of date, run `scripts/update-licenses.sh` and commit
   `THIRD_PARTY_LICENSES.md`.
4. Export the tree to a working copy of the public repository: extract
   `git archive HEAD` over it, remove the files that are not in the archive,
   and make one commit with the project's noreply identity. Never amend or
   force-push a published commit.
5. Before pushing, two independent reviews of that public commit: a blind
   technical review (DSP, Linux real time, Rust), and a documentation audit by
   a different model, from the sources alone, that follows the README as a
   newcomer would.
6. Push, and wait for a green CI run. Only then create an annotated tag
   `vX.Y.Z` on that commit, with the same identity, and push the tag.
7. Build the release archive twice and compare the SHA-256 of the two builds:

   ```sh
   scripts/build-release.sh vX.Y.Z
   cp dist/nam-tui-X.Y.Z-linux-x86_64.tar.gz /tmp/first-nam-tui-X.Y.Z-linux-x86_64.tar.gz
   scripts/build-release.sh vX.Y.Z
   cmp /tmp/first-nam-tui-X.Y.Z-linux-x86_64.tar.gz dist/nam-tui-X.Y.Z-linux-x86_64.tar.gz && echo identical
   ```

   The script builds the tag from the public repository; `--from <path>`
   builds from another clone.
8. Run `scripts/check-release.sh vX.Y.Z`, smoke-test the extracted archive,
   and write the release notes with the public commit and the fingerprints.

   Run it in the repository where the tag lives, with the archive in its `dist/`
   (or pass `--archive PATH`). Without an archive the script stops, unless you
   pass `--no-archive`. It also checks that `THIRD_PARTY_LICENSES.md` is up to
   date, which needs cargo-about and jq, and that every relative link in the
   archive's Markdown files leads to a file of the archive.
9. Publish the archive and its `.sha256`:

   ```sh
   gh release create vX.Y.Z dist/nam-tui-X.Y.Z-linux-x86_64.tar.gz \
     dist/nam-tui-X.Y.Z-linux-x86_64.tar.gz.sha256 \
     --title 'nam-tui X.Y.Z "Codename"' --notes-file notes.md
   ```

   For a pre-release, add `--prerelease --latest=false`.
10. Remove build caches and superseded artifacts, keeping the published
    archive, its checksum and the notes.
