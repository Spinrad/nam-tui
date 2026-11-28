# Contribuer

## Prérequis

- Rust 1.99.1 (voir `rust-toolchain.toml`) ;
- noyau ≥ 6.3, CPU x86-64-v3 ;
- ALSA (`libasound2-dev`, `pkg-config`) ;
- pour les tests matériels : une carte ALSA et, si possible, `snd-aloop`.

## Contrôles avant commit

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo doc --no-deps
cargo deny check
cargo audit
scripts/check-release.sh
```

Les références audio figées, l'audit d'allocation et les tests d'intégration
doivent rester verts. Un test sans matériel est `#[ignore]` avec une raison
explicite ; il ne doit jamais « passer » silencieusement.

## Règles temps réel non négociables

- zéro allocation, verrou ou I/O dans la boucle audio ;
- jamais d'attente active entre le thread SCHED_FIFO et un thread SCHED_OTHER ;
- jamais de `set_effective_layers` ;
- `NeuralAmpModeler-rs` reste figé à `=4.0.0` ;
- toute modification audio doit passer les golden et l'audit d'allocation ;
- `panic = "unwind"` est requis par `catch_unwind` du thread audio.
