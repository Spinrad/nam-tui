# Third-party notices

## NeuralAmpModeler-rs

- Package: `NeuralAmpModeler-rs` 4.0.0
- Repository: https://github.com/fabiohl/NeuralAmpModeler-rs
- License: Apache License 2.0
- Copyright: Fábio Henrique de Lima Silva (fhl.bsb@gmail.com)

The crate ships this NOTICE file:

```text
NeuralAmpModeler-rs https://github.com/fabiohl/NeuralAmpModeler-rs
Copyright (c) 2026 Fábio Henrique de Lima Silva (fhl.bsb@gmail.com) All rights reserved.
```

This project consumes the crate as an external Cargo dependency. It does not
vendor or copy the crate's source. The complete license text and this NOTICE
are in `THIRD_PARTY_LICENSES.md`, generated from the crate package. If you
redistribute a binary that statically links this crate, include both.

The NAM model files used by the application are user-supplied and are not part
of this repository. Small test fixtures copied from Mike Oliphant's NeuralAmpModelerCore repository (https://github.com/mikeoliphant/NeuralAmpModelerCore) are
MIT-licensed; see `tests/fixtures/LICENSE-NeuralAmpModelerCore.txt`.

## Direct Rust dependencies

The following crates are used directly; all but `cc`, which only builds the
C shim, are linked into the binary. `THIRD_PARTY_LICENSES.md` holds their
license texts and those of the crates they depend on, build-only crates such as
`cc` excluded.

| Crate | Version | License |
|---|---:|---|
| `ratatui` | 0.29.0 | MIT |
| `crossterm` | 0.28.1 | MIT |
| `serde` | 1.0.230 | MIT OR Apache-2.0 |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 |
| `sha2` | 0.11.1 | MIT OR Apache-2.0 |
| `alsa-sys` | 0.3.1 | MIT |
| `libc` | 0.2.191 | MIT OR Apache-2.0 |
| `cc` (build only) | 1.11.3 | MIT OR Apache-2.0 |

`Cargo.lock` is the authoritative list of transitive dependencies and their
exact versions. In published release archives, the generated `sbom.cdx.json` is
the authoritative, machine-readable inventory. `cargo deny list` in this tree
reports the following license families: MIT, Apache-2.0, Apache-2.0 WITH
LLVM-exception, BSD-3-Clause, BSL-1.0 (`ryu`), Unlicense (`memchr`),
Unicode-3.0 (`unicode-ident`) and Zlib (`foldhash`). This notice does not
replace the license files shipped by each crate.


## System libraries

- `libasound.so.2` (ALSA), dynamically linked at runtime. The library is
  distributed under **LGPL-2.1-or-later**. `nam-tui` does not vendor or modify
  it; the distribution must retain the system library and its license.
