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
vendor or copy the crate's source. The complete license text is distributed by
the crate package (see the crate's `LICENSE.txt`) and can be retrieved with
Cargo. If you redistribute a binary that statically links this crate, include
the Apache-2.0 license and any `NOTICE` file shipped by the crate.

The NAM model files used by the application are user-supplied and are not part
of this repository. Small test fixtures copied from Mike Oliphant's NeuralAmpModelerCore repository (https://github.com/mikeoliphant/NeuralAmpModelerCore) are
MIT-licensed; see `tests/fixtures/LICENSE-NeuralAmpModelerCore.txt`.

## Direct Rust dependencies

The following crates are linked into the binary. Their license texts are
distributed by their Cargo packages and remain available through the Cargo
registry/cache used to build the project.

| Crate | Version | License |
|---|---:|---|
| `ratatui` | 0.29.0 | MIT |
| `crossterm` | 0.28.1 | MIT |
| `serde` | 1.0.229 | MIT OR Apache-2.0 |
| `serde_json` | 1.0.154 | MIT OR Apache-2.0 |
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
