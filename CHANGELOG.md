# Changelog

Toutes les dates sont en UTC. Format : Keep a Changelog.

## [0.2.0] - 2026-11-26 « El Finlandés »

### Ajouté

- Migration vers NeuralAmpModeler-rs 4.0.0, avec WaveNet, LSTM et conteneurs
  slimmables couverts par des fixtures de test.
- Métriques optionnelles par étage (`--metrics-json`) et benchmark hors ALSA
  déterministe (`--bench`, `scripts/bench.sh`).
- Références audio figées et audit d'allocation sur le chemin de bloc.
- Tests d'intégration autonomes (fixtures Linear, WaveNet, LSTM, Container).
- CI (format, clippy, tests, deny, Miri ciblé) et outillage de release
  reproductible.

### Modifié

- Qualité adaptative : plafond utilisateur, maintien de 10 s, back-off
  exponentiel de 30 s à 600 s et respect de `SlimOverride` même quand
  l'adaptation est désactivée.
- Fondus de modèles sans clic en oversampling 2×/4×, avec moteurs X2/X4
  propres à chaque modèle.
- Changement de buffer/période : modèle et IR conservés ; la session ALSA est
  recréée sans perdre les réglages.
- Licence du host passée en BSD 3-Clause ; notices libasound et fixtures
  complétées.

### Corrigé

- `desired_model` n'est plus publié avant que le chargement soit accepté.
- L'écriture concurrente de `SharedText` ne peut plus produire de texte partiel.
- Le drapeau de rollback UI est armé lorsque la configuration audio est refusée.
- Le fondu de modèle avec oversampling ne produit plus de clic.
- Le modèle sortant reste alimenté avec sa propre calibration d'entrée pendant
  le fondu, et non avec celle du nouveau modèle.
- La charge DSP est calculée sur les deltas de compteurs, et non comme une
  moyenne depuis le lancement.
- Modèle et IR ne sont plus rechargés du disque à chaque changement de buffer.
- La qualité adaptative ne redescend plus en oscillation sous charge.
- `SlimOverride` reste appliqué lorsque l'adaptation est en mode `Off`.
- Le signe de l'errno de `poll` est normalisé vers la convention ALSA.
- Le pointeur du gestionnaire d'erreurs ALSA est effacé avec son garde.
- Le chargeur n'est plus réveillé 1000 fois par seconde (100 Hz).
- La télémétrie d'oversampling est republiée correctement après un modèle
  rééchantillonné.
- Reprise ALSA renforcée (xruns, `ESTRPIPE`) et nettoyage de la queue IR.

### Limites connues

- Pas de reconnexion USB à chaud après débranchement : relancer l'application.
- Noyau Linux ≥ 6.3, glibc ≥ 2.39, x86-64-v3 (AVX2/FMA) uniquement.
- Pas de calibration, de MusicalNoiseGate ni de détecteur de silence.
- Tests ALSA matériels partiels ; `snd-aloop` local uniquement.

## [0.1.0] - 2026-11-25

- Première version (non publiée).

[Unreleased]: https://github.com/Spinrad/nam-tui/compare/v0.2.0...HEAD
[0.2.0]: https://github.com/Spinrad/nam-tui/releases/tag/v0.2.0
