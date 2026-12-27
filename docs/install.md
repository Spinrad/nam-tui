# Installing nam-tui

[Requirements](#requirements) · [Real-time permissions](#real-time-permissions) ·
[Install from a release](#install-from-a-release) ·
[Build from source](#build-from-source)

## Requirements

To run the release binary:

- Linux x86_64, kernel ≥ 6.3;
- an x86-64-v3 CPU (AVX2, FMA…);
- glibc 2.39 (tested; Ubuntu 24.04+, Debian 13+ and Fedora 40+ are expected to
  work);
- libasound: `sudo apt install libasound2t64` on Ubuntu 24.04 and Debian 13,
  `sudo dnf install alsa-lib` on Fedora;
- `curl` to download a release: `sudo apt install curl` on Ubuntu and Debian;
- a hardware ALSA device; the right to use real-time scheduling and to lock
  memory is recommended, not required (see [below](#real-time-permissions)).

Quick check:

```sh
uname -r                          # 6.3 or later
grep -o -m1 -w avx2 /proc/cpuinfo # prints avx2; run.sh checks the rest
ldd --version | head -1           # glibc version
/sbin/ldconfig -p | grep libasound.so.2  # /sbin: not in PATH on Debian
```

## Real-time permissions

Add your user to the `audio` group, then allow real-time priority and memory
locking for that group:

```sh
sudo usermod -aG audio "$USER"
printf '@audio - rtprio 95\n@audio - memlock unlimited\n' |
  sudo tee /etc/security/limits.d/audio.conf
```

With `--rt-hardening`, nam-tui also asks the CPU not to sleep deeply while it
plays (PM QoS), which needs write access to `/dev/cpu_dma_latency`. On one
laptop this took the worst wake-up of the audio core from 1.7 ms to 16 µs. To
allow the `audio` group:

```sh
echo 'KERNEL=="cpu_dma_latency", GROUP="audio", MODE="0660"' |
  sudo tee /etc/udev/rules.d/99-cpu-dma-latency.rules
sudo udevadm control --reload &&
  sudo udevadm trigger --name-match=cpu_dma_latency
```

The CPU uses a little more power while nam-tui runs, and goes back to normal
once it stops.

On a Debian installed with a root password, your user may not be allowed to use
`sudo`. Become root with `su -`, then run the commands of this page that start
with `sudo` or contain `| sudo tee`, without the word `sudo` and with your user
name in place of `"$USER"`. Type `exit` before anything else: the models and
nam-tui itself belong to your own user.

Log out and back in (if `ulimit -r` still shows 0, reboot), then check: `ulimit
-r` should print `95`, and `ulimit -l` `unlimited`. Without these permissions,
nam-tui still runs: it falls back to normal scheduling, with a higher risk of
xruns, and says so in its log (`l`). `--no-rt` asks for normal scheduling from
the start. Like every command-line option except `--device`, it applies to that
session only. With a memlock limit other than `unlimited`, nam-tui runs without
locking memory and says so in its log too.

## Install from a release

For 0.3.0-rc.2. Replace `<CARD>` with your card's name, the one in brackets in
the output of `--list-devices`, for example `U192k` for a Behringer UMC202HD.
For 0.2.1, replace every `0.3.0-rc.2` below with `0.2.1`, and give `--device`
the full name, such as `hw:CARD=U192k,DEV=0`: 0.2.1 does not take short names.

```sh
curl -LO https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-rc.2/nam-tui-0.3.0-rc.2-linux-x86_64.tar.gz
curl -LO https://github.com/Spinrad/nam-tui/releases/download/v0.3.0-rc.2/nam-tui-0.3.0-rc.2-linux-x86_64.tar.gz.sha256
sha256sum -c nam-tui-0.3.0-rc.2-linux-x86_64.tar.gz.sha256
tar -xzf nam-tui-0.3.0-rc.2-linux-x86_64.tar.gz
cd nam-tui-0.3.0-rc.2-linux-x86_64
./nam-tui --list-devices
./nam-tui --check --device <CARD>
mkdir -p ~/.local/share/nam/models
cp /path/to/your/models/*.nam* ~/.local/share/nam/models/
./run.sh --device <CARD>
```

nam-tui comes without models: the `cp` line puts yours in place (unzip them
first if they came as `.zip` files). See [Using nam-tui](usage.md#first-start),
step 3, for IRs and other folders.

`run.sh` checks the CPU flags that x86-64-v3 adds (AVX2, FMA and the others),
runs `--check`, then starts nam-tui with `--rt-hardening`, even if the check
reported a problem. It runs from its own folder, so give `--model` a full path.
The PM QoS request of `--rt-hardening` needs write access to
`/dev/cpu_dma_latency`, usually reserved to root (see the [real-time
permissions](#real-time-permissions)): without it, the Audio page shows `failed:
PM QoS` and nam-tui runs on. Published archives also contain `SHA256SUMS` for
every file and a CycloneDX SBOM (`sbom.cdx.json`); from 0.3.0-dev.4, the license
texts of the Rust dependencies (`THIRD_PARTY_LICENSES.md`) too.

## Build from source

You need git, a C compiler (for a small ALSA shim), the ALSA headers and Rust.
The exact Rust version is pinned in `rust-toolchain.toml` (1.99.1, a stable
release). The Rust packaged by most distributions is older: install it with
[rustup](https://rustup.rs), which then picks the pinned version automatically,
for every version of nam-tui.

```sh
sudo apt install git build-essential pkg-config libasound2-dev curl   # Debian, Ubuntu
# Fedora: sudo dnf install git gcc pkgconf-pkg-config alsa-lib-devel curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

Then open a new terminal, so that `cargo` is found, and go on:

```sh
git clone https://github.com/Spinrad/nam-tui.git
cd nam-tui
scripts/env-check.sh     # checks the build environment
cargo build --release
./target/release/nam-tui --check --device <CARD>
```

The x86-64-v3 target is set in `.cargo/config.toml`, as NeuralAmpModeler-rs
requires.

### A specific version

Check out its tag, then build as above. Each tag carries its own README and
toolchain file.

```sh
git checkout v0.2.1      # or v0.3.0-rc.2
cargo build --release
```

### Rebuilding a release

Each published release can be rebuilt from its tag. Release binaries are built
twice on the same system and must match to the last byte. On Ubuntu 24.04 with
the same GCC (13.3.0 for the current releases), your build should match too; on
another distribution, it may differ:

```sh
scripts/build-release.sh --list     # releases you can build
scripts/build-release.sh v0.2.1     # build one; the archive lands in dist/
```

The script takes the tag from the public repository, so you build the published
commit. Use `--from <path>` to build from another clone, for example your own
before you push a tag. Compare the `nam-tui` line of the archive's `SHA256SUMS`
with the one in the published archive. The archive as a whole only matches if
the same SBOM tooling is installed: `jq` and the `cargo-cyclonedx` version
listed under `metadata.tools` in the archive's `sbom.cdx.json`.

### Which script does what

| Script | What it does |
|---|---|
| `scripts/env-check.sh` | Checks the build environment: Rust, ALSA headers, target, real-time limits. |
| `scripts/build-snapshot.sh` | Builds the current tree into a dated archive under `dist/`, with a version such as `0.3.0-dev.3+20261204.6c237a1`. For testing work in progress. |
| `scripts/build-release.sh [--list] [--from <repository>] [vX.Y.Z]` | Lists the published releases, or rebuilds one from its tag, reproducibly. |
| `scripts/check-zero-cost.sh [BINARY]` | Checks, in the release binary, that the block processing without tracing reads no clock, and that the traced variants do. |
| `scripts/check-release.sh vX.Y.Z` | Checks versions, changelog, tag and archive contents before a release (see [RELEASING.md](../RELEASING.md)). |
| `scripts/bench.sh` | Offline benchmark from a source checkout, with `perf stat` when allowed. |
| `scripts/update-licenses.sh [--check]` | Regenerates `THIRD_PARTY_LICENSES.md`, the license texts of the Rust dependencies, with cargo-about; `--check` only compares. |
| `scripts/check-links.sh <directory>` | Checks that the relative links of the Markdown files under the directory, `.git` and `target` excluded, lead to existing files or directories. |

Rust nightly is only used by the CI, to run Miri. Building nam-tui never needs
it.
