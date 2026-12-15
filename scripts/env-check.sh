#!/usr/bin/env bash
# Build-environment check for nam-tui. It changes nothing.
# Usage: ./scripts/env-check.sh
# For runtime checks, use: nam-tui --check

set -u

usage() {
    cat <<'USAGE'
usage: scripts/env-check.sh [--help]

Checks the build environment: Rust, ALSA headers, CPU target and real-time
limits. It changes nothing. For a runtime check of your system, run
nam-tui --check.
USAGE
}

if [ "$#" -gt 0 ]; then
    for argument in "$@"; do
        case "$argument" in
            --help|-h)
                usage
                exit 0
                ;;
            *)
                printf "env-check: unexpected argument '%s'; see --help.\n" "$argument" >&2
                exit 1
                ;;
        esac
    done
fi

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root" || exit 1

if [ -t 1 ]; then
    C_OK=$'\033[32m'; C_WARN=$'\033[33m'; C_ERR=$'\033[31m'; C_OFF=$'\033[0m'
else
    C_OK=''; C_WARN=''; C_ERR=''; C_OFF=''
fi

errors=0
warnings=0

section() { printf '\n== %s ==\n' "$1"; }
ok()      { printf '  %sOK%s   %s\n' "$C_OK" "$C_OFF" "$1"; }
warn()    { printf '  %sWARNING%s %s\n' "$C_WARN" "$C_OFF" "$1"; warnings=$((warnings + 1)); }
err()     { printf '  %sERROR%s %s\n' "$C_ERR" "$C_OFF" "$1"; errors=$((errors + 1)); }
have()    { command -v "$1" >/dev/null 2>&1; }

section "System"
if [ -r /etc/os-release ]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    ok "Distribution: ${PRETTY_NAME:-unknown}"
else
    warn "Cannot read /etc/os-release"
fi
ok "Kernel: $(uname -srm)"
arch=$(uname -m)
printf '  Info  Architecture: %s\n' "$arch"
if [ "$arch" != "x86_64" ] && [ "$arch" != "aarch64" ]; then
    err "Unsupported architecture: $arch (x86_64 or aarch64 expected)"
fi

kernel_release=$(uname -r | cut -d- -f1)
kernel_major=$(printf '%s' "$kernel_release" | cut -d. -f1)
kernel_minor=$(printf '%s' "$kernel_release" | cut -d. -f2)
if [ -n "$kernel_major" ] && [ -n "$kernel_minor" ] \
   && { [ "$kernel_major" -gt 6 ] || { [ "$kernel_major" -eq 6 ] && [ "$kernel_minor" -ge 3 ]; }; }; then
    ok "Kernel >= 6.3 (memfd MFD_NOEXEC_SEAL)"
else
    err "The NAM engine requires Linux >= 6.3 (detected kernel: $kernel_release)"
fi

section "CPU"
if [ "$arch" = "x86_64" ]; then
    required_flags="avx avx2 bmi1 bmi2 f16c fma lzcnt movbe"
    missing=""
    for flag in $required_flags; do
        if [ "$flag" = "lzcnt" ]; then
            # Linux exposes LZCNT as "abm" on many CPUs.
            if ! grep -qw lzcnt /proc/cpuinfo && ! grep -qw abm /proc/cpuinfo; then
                missing="$missing $flag"
            fi
        elif ! grep -qw "$flag" /proc/cpuinfo; then
            missing="$missing $flag"
        fi
    done
    if [ -z "$missing" ]; then
        ok "All required x86-64-v3 instructions are present"
    else
        err "Missing instructions:$missing"
    fi
elif [ "$arch" = "aarch64" ]; then
    if grep -qw asimd /proc/cpuinfo || grep -qw neon /proc/cpuinfo; then
        ok "NEON/ASIMD present (aarch64 baseline)"
    else
        err "NEON/ASIMD absent"
    fi
fi

section "Rust toolchain (>= 1.99)"
rustc_ok=0
if have rustc; then
    rustc_version=$(rustc --version)
    printf '  Info  rustc PATH: %s\n' "$rustc_version"
    version_number=$(printf '%s' "$rustc_version" | awk '{print $2}')
    major=$(printf '%s' "$version_number" | cut -d. -f1)
    minor=$(printf '%s' "$version_number" | cut -d. -f2)
    if [ -n "$major" ] && [ -n "$minor" ] \
       && { [ "$major" -gt 1 ] || { [ "$major" -eq 1 ] && [ "$minor" -ge 99 ]; }; }; then
        rustc_ok=1
        ok "rustc in PATH >= 1.99"
    fi
fi
if [ -x "$HOME/.cargo/bin/rustc" ]; then
    rustup_rustc_version=$("$HOME/.cargo/bin/rustc" --version)
    printf '  Info  rustc rustup: %s\n' "$rustup_rustc_version"
    version_number=$(printf '%s' "$rustup_rustc_version" | awk '{print $2}')
    major=$(printf '%s' "$version_number" | cut -d. -f1)
    minor=$(printf '%s' "$version_number" | cut -d. -f2)
    if [ -n "$major" ] && [ -n "$minor" ] \
       && { [ "$major" -gt 1 ] || { [ "$major" -eq 1 ] && [ "$minor" -ge 99 ]; }; }; then
        rustc_ok=1
        ok "rustup rustc >= 1.99"
    fi
fi
if [ "$rustc_ok" -eq 0 ]; then
    err "No rustc >= 1.99 found (1.99 required by the engine)"
fi
cargo_ok=0
if have cargo; then
    printf '  Info  cargo PATH: %s\n' "$(cargo --version)"
    cargo_ok=1
fi
if [ -x "$HOME/.cargo/bin/cargo" ]; then
    printf '  Info  cargo rustup: %s\n' "$("$HOME/.cargo/bin/cargo" --version)"
    cargo_ok=1
fi
if [ "$cargo_ok" -eq 0 ]; then
    err "cargo not found"
fi
if have cargo; then
    path_cargo_version=$(cargo --version | awk '{print $2}')
    path_major=$(printf '%s' "$path_cargo_version" | cut -d. -f1)
    path_minor=$(printf '%s' "$path_cargo_version" | cut -d. -f2)
    if [ -n "$path_major" ] && [ -n "$path_minor" ] \
       && { [ "$path_major" -lt 1 ] || { [ "$path_major" -eq 1 ] && [ "$path_minor" -lt 99 ]; }; } \
       && [ -x "$HOME/.cargo/bin/cargo" ]; then
        warn "cargo in PATH is $path_cargo_version; use $HOME/.cargo/bin/cargo (>= 1.99)"
    fi
fi
rustup_bin=""
if have rustup; then
    rustup_bin=$(command -v rustup)
elif [ -x "$HOME/.cargo/bin/rustup" ]; then
    rustup_bin="$HOME/.cargo/bin/rustup"
fi
if [ -n "$rustup_bin" ]; then
    printf '  Info  rustup toolchains:\n'
    "$rustup_bin" toolchain list 2>/dev/null | sed 's/^/        /'
else
    warn "rustup missing: check that rustc/cargo >= 1.99 are installed"
fi
if [ -f Cargo.lock ]; then
    ok "Cargo.lock present (locked dependencies)"
else
    err "Cargo.lock missing from the project root"
fi
if [ -f .cargo/config.toml ]; then
    if [ "$arch" = "x86_64" ] && ! grep -q 'x86-64-v3' .cargo/config.toml; then
        err ".cargo/config.toml does not set the x86-64-v3 target"
    elif [ "$arch" = "x86_64" ]; then
        ok "x86-64-v3 target configured for x86_64"
    else
        ok "No x86 flags forced for architecture $arch"
    fi
else
    err ".cargo/config.toml missing"
fi

section "NeuralAmpModeler-rs engine"
if [ -f Cargo.toml ] && grep -q 'NeuralAmpModeler-rs' Cargo.toml; then
    ok "NeuralAmpModeler-rs dependency declared"
else
    err "NeuralAmpModeler-rs dependency missing from Cargo.toml"
fi
if [ -f Cargo.lock ] && grep -q 'name = "NeuralAmpModeler-rs"' Cargo.lock; then
    version=$(awk '/name = "NeuralAmpModeler-rs"/{getline; print $3}' Cargo.lock | tr -d '"')
    ok "NeuralAmpModeler-rs locked (${version:-unknown version})"
else
    err "NeuralAmpModeler-rs missing from Cargo.lock"
fi

section "Build tools"
for tool in cc pkg-config git; do
    if have "$tool"; then
        ok "$tool: $(command -v "$tool")"
    else
        err "$tool not found"
    fi
done

section "ALSA"
if have pkg-config; then
    if alsa_version=$(pkg-config --modversion alsa 2>/dev/null); then
        ok "ALSA (pkg-config): $alsa_version"
    else
        err "alsa.pc not found; install libasound2-dev"
    fi
    if pkg-config --cflags --libs alsa >/dev/null 2>&1; then
        ok "ALSA flags: $(pkg-config --cflags --libs alsa)"
    else
        warn "pkg-config does not provide ALSA flags"
    fi
else
    warn "pkg-config missing: ALSA cannot be checked"
fi
if [ -f /usr/include/alsa/asoundlib.h ]; then
    ok "ALSA headers: /usr/include/alsa/asoundlib.h"
else
    err "ALSA headers missing (/usr/include/alsa/asoundlib.h)"
fi
if [ -e /dev/snd ]; then
    ok "/dev/snd accessible"
    printf '  Info  ALSA playback devices (aplay -l):\n'
    if have aplay; then
        aplay -l 2>&1 | sed 's/^/        /' | head -20
    else
        printf '        aplay missing (not required by nam-tui)\n'
    fi
else
    warn "/dev/snd missing: hardware PCMs are not accessible"
fi
if have modinfo; then
    if modinfo snd-aloop >/dev/null 2>&1; then
        ok "snd-aloop module available (load not attempted)"
    else
        warn "snd-aloop module not found (software loopback tests unavailable)"
    fi
else
    warn "modinfo not found (kmod): snd-aloop not checked"
fi

section "Real-time and memory"
printf '  Info  RLIMIT_RTPRIO (soft): %s\n' "$(ulimit -r 2>/dev/null || echo '?')"
printf '  Info  RLIMIT_MEMLOCK (soft): %s\n' "$(ulimit -l 2>/dev/null || echo '?')"
if [ "$(ulimit -r 2>/dev/null || echo 0)" = "0" ]; then
    warn "SCHED_FIFO will probably be refused (RLIMIT_RTPRIO=0); --no-rt remains available"
else
    ok "A real-time priority is allowed by the soft limit"
fi

section "Models"
default_models="$HOME/.local/share/nam/models"
if [ -d "$default_models" ]; then
    count=$(find "$default_models" -type f \( -name '*.nam' -o -name '*.namb' \) 2>/dev/null | wc -l)
    ok "Default directory: $default_models ($count models)"
else
    warn "Default directory missing: $default_models"
fi
printf '  Info  Use --models-dir for another directory.\n'

section "Summary"
printf '  Errors: %d\n  Warnings: %d\n' "$errors" "$warnings"
if [ "$errors" -gt 0 ]; then
    printf '  Some prerequisites are missing. The project may still build, but\n'
    printf '  audio execution requires the items listed above.\n'
    exit 1
fi
printf '  Build environment ready; if /dev/snd is accessible,\n'
printf '  you can run a first audio test.\n'
exit 0
