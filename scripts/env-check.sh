#!/usr/bin/env bash
# Diagnostic de l'environnement nam-tui. Ne modifie rien.
# Usage : ./scripts/env-check.sh

set -u

if [ -t 1 ]; then
    C_OK=$'\033[32m'; C_WARN=$'\033[33m'; C_ERR=$'\033[31m'; C_OFF=$'\033[0m'
else
    C_OK=''; C_WARN=''; C_ERR=''; C_OFF=''
fi

errors=0
warnings=0

section() { printf '\n== %s ==\n' "$1"; }
ok()      { printf '  %sOK%s   %s\n' "$C_OK" "$C_OFF" "$1"; }
warn()    { printf '  %sATTENTION%s %s\n' "$C_WARN" "$C_OFF" "$1"; warnings=$((warnings + 1)); }
err()     { printf '  %sERREUR%s %s\n' "$C_ERR" "$C_OFF" "$1"; errors=$((errors + 1)); }
have()    { command -v "$1" >/dev/null 2>&1; }

section "Système"
if [ -r /etc/os-release ]; then
    # shellcheck disable=SC1091
    . /etc/os-release
    ok "Distribution : ${PRETTY_NAME:-inconnue}"
else
    warn "Fichier /etc/os-release illisible"
fi
ok "Noyau : $(uname -srm)"
arch=$(uname -m)
printf '  Info  Architecture : %s\n' "$arch"
if [ "$arch" != "x86_64" ] && [ "$arch" != "aarch64" ]; then
    err "Architecture non supportée : $arch (x86_64 ou aarch64 attendu)"
fi

kernel_release=$(uname -r | cut -d- -f1)
kernel_major=$(printf '%s' "$kernel_release" | cut -d. -f1)
kernel_minor=$(printf '%s' "$kernel_release" | cut -d. -f2)
if [ -n "$kernel_major" ] && [ -n "$kernel_minor" ] \
   && { [ "$kernel_major" -gt 6 ] || { [ "$kernel_major" -eq 6 ] && [ "$kernel_minor" -ge 3 ]; }; }; then
    ok "Noyau ≥ 6.3 (memfd MFD_NOEXEC_SEAL)"
else
    err "Le moteur NAM exige Linux ≥ 6.3 (noyau détecté : $kernel_release)"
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
        ok "Toutes les instructions x86-64-v3 requises sont présentes"
    else
        err "Instructions manquantes :$missing"
    fi
elif [ "$arch" = "aarch64" ]; then
    if grep -qw asimd /proc/cpuinfo || grep -qw neon /proc/cpuinfo; then
        ok "NEON/ASIMD présent (baseline aarch64)"
    else
        err "NEON/ASIMD absent"
    fi
fi

section "Chaîne Rust (≥ 1.99)"
rustc_ok=0
if have rustc; then
    rustc_version=$(rustc --version)
    printf '  Info  rustc PATH : %s\n' "$rustc_version"
    version_number=$(printf '%s' "$rustc_version" | awk '{print $2}')
    major=$(printf '%s' "$version_number" | cut -d. -f1)
    minor=$(printf '%s' "$version_number" | cut -d. -f2)
    if [ -n "$major" ] && [ -n "$minor" ] \
       && { [ "$major" -gt 1 ] || { [ "$major" -eq 1 ] && [ "$minor" -ge 99 ]; }; }; then
        rustc_ok=1
        ok "rustc PATH ≥ 1.99"
    fi
fi
if [ -x "$HOME/.cargo/bin/rustc" ]; then
    rustup_rustc_version=$("$HOME/.cargo/bin/rustc" --version)
    printf '  Info  rustc rustup : %s\n' "$rustup_rustc_version"
    version_number=$(printf '%s' "$rustup_rustc_version" | awk '{print $2}')
    major=$(printf '%s' "$version_number" | cut -d. -f1)
    minor=$(printf '%s' "$version_number" | cut -d. -f2)
    if [ -n "$major" ] && [ -n "$minor" ] \
       && { [ "$major" -gt 1 ] || { [ "$major" -eq 1 ] && [ "$minor" -ge 99 ]; }; }; then
        rustc_ok=1
        ok "rustc rustup ≥ 1.99"
    fi
fi
if [ "$rustc_ok" -eq 0 ]; then
    err "Aucun rustc ≥ 1.99 trouvé (1.99 requis par le moteur)"
fi
cargo_ok=0
if have cargo; then
    printf '  Info  cargo PATH : %s\n' "$(cargo --version)"
    cargo_ok=1
fi
if [ -x "$HOME/.cargo/bin/cargo" ]; then
    printf '  Info  cargo rustup : %s\n' "$("$HOME/.cargo/bin/cargo" --version)"
    cargo_ok=1
fi
if [ "$cargo_ok" -eq 0 ]; then
    err "cargo introuvable"
fi
if have cargo; then
    path_cargo_version=$(cargo --version | awk '{print $2}')
    path_major=$(printf '%s' "$path_cargo_version" | cut -d. -f1)
    path_minor=$(printf '%s' "$path_cargo_version" | cut -d. -f2)
    if [ -n "$path_major" ] && [ -n "$path_minor" ] \
       && { [ "$path_major" -lt 1 ] || { [ "$path_major" -eq 1 ] && [ "$path_minor" -lt 99 ]; }; } \
       && [ -x "$HOME/.cargo/bin/cargo" ]; then
        warn "cargo du PATH est $path_cargo_version ; utilisez $HOME/.cargo/bin/cargo (≥ 1.99)"
    fi
fi
rustup_bin=""
if have rustup; then
    rustup_bin=$(command -v rustup)
elif [ -x "$HOME/.cargo/bin/rustup" ]; then
    rustup_bin="$HOME/.cargo/bin/rustup"
fi
if [ -n "$rustup_bin" ]; then
    printf '  Info  Toolchains rustup :\n'
    "$rustup_bin" toolchain list 2>/dev/null | sed 's/^/        /'
else
    warn "rustup absent : vérifiez que rustc/cargo ≥ 1.99 sont bien installés"
fi
if [ -f Cargo.lock ]; then
    ok "Cargo.lock présent (dépendances verrouillées)"
else
    err "Cargo.lock absent à la racine du projet"
fi
if [ -f .cargo/config.toml ]; then
    if [ "$arch" = "x86_64" ] && ! grep -q 'x86-64-v3' .cargo/config.toml; then
        err ".cargo/config.toml sans cible x86-64-v3"
    elif [ "$arch" = "x86_64" ]; then
        ok "Cible x86-64-v3 configurée pour x86_64"
    else
        ok "Pas de flags x86 imposés à l'architecture $arch"
    fi
else
    err ".cargo/config.toml absent"
fi

section "Moteur NeuralAmpModeler-rs"
if [ -f Cargo.toml ] && grep -q 'NeuralAmpModeler-rs' Cargo.toml; then
    ok "Dépendance NeuralAmpModeler-rs déclarée"
else
    err "Dépendance NeuralAmpModeler-rs absente de Cargo.toml"
fi
if [ -f Cargo.lock ] && grep -q 'name = "NeuralAmpModeler-rs"' Cargo.lock; then
    version=$(awk '/name = "NeuralAmpModeler-rs"/{getline; print $3}' Cargo.lock | tr -d '"')
    ok "NeuralAmpModeler-rs verrouillé (${version:-version inconnue})"
else
    err "NeuralAmpModeler-rs absent de Cargo.lock"
fi

section "Outils de compilation"
for tool in cc pkg-config git; do
    if have "$tool"; then
        ok "$tool : $(command -v "$tool")"
    else
        err "$tool introuvable"
    fi
done

section "ALSA"
if have pkg-config; then
    if alsa_version=$(pkg-config --modversion alsa 2>/dev/null); then
        ok "ALSA (pkg-config) : $alsa_version"
    else
        err "alsa.pc introuvable ; installez libasound2-dev"
    fi
    if pkg-config --cflags --libs alsa >/dev/null 2>&1; then
        ok "Flags ALSA : $(pkg-config --cflags --libs alsa)"
    else
        warn "pkg-config ne fournit pas les flags ALSA"
    fi
else
    warn "pkg-config absent : ALSA ne peut pas être vérifié"
fi
if [ -f /usr/include/alsa/asoundlib.h ]; then
    ok "En-têtes ALSA : /usr/include/alsa/asoundlib.h"
else
    err "En-têtes ALSA absents (/usr/include/alsa/asoundlib.h)"
fi
if [ -e /dev/snd ]; then
    ok "/dev/snd accessible"
    printf '  Info  Cartes ALSA :\n'
    if have aplay; then
        aplay -l 2>&1 | sed 's/^/        /' | head -20
    else
        printf '        aplay absent (non requis par nam-tui)\n'
    fi
else
    err "/dev/snd absent : les PCM matériels ne sont pas accessibles"
fi
if modinfo snd-aloop >/dev/null 2>&1; then
    ok "Module snd-aloop disponible (chargement non tenté)"
else
    warn "Module snd-aloop introuvable (tests de boucle logicielle indisponibles)"
fi

section "Temps réel et mémoire"
printf '  Info  RLIMIT_RTPRIO (soft) : %s\n' "$(ulimit -r 2>/dev/null || echo '?')"
printf '  Info  RLIMIT_MEMLOCK (soft) : %s\n' "$(ulimit -l 2>/dev/null || echo '?')"
if [ "$(ulimit -r 2>/dev/null || echo 0)" = "0" ]; then
    warn "SCHED_FIFO sera probablement refusé (RLIMIT_RTPRIO=0) ; --no-rt reste possible"
else
    ok "Une priorité temps réel est autorisée par la limite logicielle"
fi

section "Modèles"
default_models="$HOME/.local/share/nam/models"
if [ -d "$default_models" ]; then
    count=$(find "$default_models" -type f \( -name '*.nam' -o -name '*.namb' \) 2>/dev/null | wc -l)
    ok "Répertoire par défaut : $default_models ($count modèles)"
else
    warn "Répertoire par défaut absent : $default_models"
fi
printf '  Info  Utilisez --models-dir pour un autre répertoire.\n'

section "Résumé"
printf '  Erreurs : %d\n  Avertissements : %d\n' "$errors" "$warnings"
if [ "$errors" -gt 0 ]; then
    printf '  Certains prérequis manquent. Le projet peut être compilé, mais\n'
    printf '  l’exécution audio nécessite les éléments signalés ci-dessus.\n'
    exit 1
fi
printf '  Environnement prêt pour la compilation et, si /dev/snd est accessible,\n'
printf '  pour un premier test audio.\n'
exit 0
