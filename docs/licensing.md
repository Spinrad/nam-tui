# Licence et distribution

- Le code de `nam-tui` est original et distribué sous **BSD 3-Clause** (voir `LICENSE`).
- Les dépendances Rust directes sont listées dans `THIRD_PARTY_NOTICES.md` ;
  `Cargo.lock` reste la source de vérité des versions transitives.
- Le moteur **NeuralAmpModeler-rs** 4.0.0 est une dépendance Cargo externe
  publiée sous **Apache-2.0** (voir `THIRD_PARTY_NOTICES.md`). Il est lié au
  binaire, mais son code n'est pas copié dans ce dépôt.
- Les modèles NAM (`.nam`/`.namb`) sont fournis par l'utilisateur et ont leurs
  propres licences ; ils ne sont pas inclus.
- Aucun code du plugin LV2 NAM, de NeuralAudio, de PiPedal ou d'Ardour n'a été
  copié ou adapté. Les sources citées ont été consultées pour comprendre les
  interfaces et les principes d'ingénierie.
- La version précédente hébergeait un plugin LV2 GPL externe. Cette voie a été
  retirée ; le projet n'utilise plus LV2 ni le bundle
  `neural_amp_modeler.lv2`.
- La distribution d'un binaire qui lie statiquement `NeuralAmpModeler-rs`
  (Apache-2.0) doit inclure la licence Apache-2.0 et les éventuels fichiers
  `NOTICE` du crate. `THIRD_PARTY_NOTICES.md` le rappelle ; ce document ne
  constitue pas un avis juridique et ne formule aucune conclusion de conformité.
