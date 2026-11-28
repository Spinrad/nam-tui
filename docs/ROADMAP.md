# Roadmap et dettes connues

## Dettes de qualité

- 21 mutants survivants dans `telemetry.rs` (branches d'horloge et
  d'arithmétique de percentiles).
- Le gouverneur de qualité et le back-off n'ont pas encore été passés à
  `cargo-mutants`.
- `src/audio/duplex.rs` est peu couvert ; le test `snd-aloop` est local et
  ignoré sans module noyau.
- Fonctions `too_many_arguments` dans le chemin audio et le bench.
- `src/ui/mod.rs` (shell, état, sélecteurs) et `src/nam/manager.rs` restent
  volumineux et méritent un découpage supplémentaire.
- Avis `lru`/`paste` transitifs via `ratatui`.
- Couverture globale 52 % ; Miri limité à `ipc` et `telemetry`.

## Chantiers à venir

- Calibration et `OutputMode`.
- `MusicalNoiseGate` et détecteur de silence.
- Reconnexion USB à chaud après `ENODEV`
  ([proposition](proposals/enodev-reconnect.md)).
- Support Raspberry Pi / embarqué.
- Variantes CPU et profils de build supplémentaires.
