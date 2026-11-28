## Résumé

## Contrôles

- [ ] `cargo fmt --check`
- [ ] `cargo clippy --locked --all-targets -- -D warnings`
- [ ] `cargo test --locked`
- [ ] golden audio et audit d'allocation
- [ ] `cargo doc --no-deps` sans avertissement
- [ ] `scripts/check-release.sh`

## Temps réel

- [ ] aucune allocation/verrou/I/O ajouté dans la boucle audio
- [ ] `nam-rs` toujours à `=4.0.0`
- [ ] aucun changement audio non couvert par les références
