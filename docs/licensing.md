# Licensing and distribution

- The nam-tui code is original and distributed under the **BSD 3-Clause**
  license (see `LICENSE`).
- Direct Rust dependencies are listed in `THIRD_PARTY_NOTICES.md`.
  `THIRD_PARTY_LICENSES.md` holds the license texts of the Rust dependencies,
  transitive ones included and build-only or test-only ones excluded, and the
  NOTICE files at the root of those crates. `scripts/update-licenses.sh`
  regenerates it with cargo-about, and `scripts/check-release.sh` refuses a
  release where it is out of date. `Cargo.lock` is the reference for exact
  versions. The release archive includes `THIRD_PARTY_LICENSES.md` from
  0.3.0-dev.4, and a CycloneDX SBOM (`sbom.cdx.json`).
- The **NeuralAmpModeler-rs** 5.0.0 engine is an external Cargo dependency
  published under **Apache-2.0** (see `THIRD_PARTY_NOTICES.md`). It is linked
  into the binary, but its code is not copied into this repository.
- libasound (LGPL-2.1-or-later) is linked dynamically.
- NAM models (`.nam`, `.namb`) and cabinet IRs are provided by the user and
  carry their own licenses; none are included. Of the fifteen test models in
  `tests/fixtures/models/`, one comes from Steven Atkinson's
  NeuralAmpModelerCore, three from Mike Oliphant's fork of it (MIT, see
  `tests/fixtures/README.md`), and a fifth adds metadata to one of those. The
  others were generated or written for the tests. One test IR comes from the
  Puke Amp Asset Library (CC BY 4.0, same page). None of them is shipped in the
  binary or in the release archives.
- The noise that measures the loudness of a model,
  `src/nam/loudness_input.wav`, comes from Steven Atkinson's
  [neural-amp-modeler](https://github.com/sdatkinson/neural-amp-modeler) (MIT),
  and the calculation in `src/nam/loudness.rs` follows its
  `nam/models/base.py`. The file is part of the binary: `THIRD_PARTY_NOTICES.md`
  has its license, and must go with it.
- No code from the NAM LV2 plugin, NeuralAudio, PiPedal or Ardour has been
  copied or adapted. These projects were read to understand interfaces and
  engineering principles.
- An earlier version hosted an external GPL LV2 plugin. That approach was
  removed; the project no longer uses LV2 or the `neural_amp_modeler.lv2`
  bundle.
- Distributing a binary that statically links NeuralAmpModeler-rs
  (Apache-2.0) requires including the Apache-2.0 license and the attribution
  notices of the crate's `NOTICE` file. `THIRD_PARTY_LICENSES.md` contains
  both. This document is not legal advice and draws no conclusion about
  compliance.
