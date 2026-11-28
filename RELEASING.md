# Procédure de release

1. Vérifier `git status`, être sur `main` à jour et sans autre processus concurrent.
2. Mettre à jour `Cargo.toml` (version, nom de code), `Cargo.lock`,
   `CHANGELOG.md`, `dist/RELEASE-NOTES-<version>.md` et `docs/`.
3. `cargo fmt --check`, clippy, tests, golden, allocation, doc, deny, audit.
4. Créer la branche `release/<version>`, committer, puis fusionner sur `main`
   avec `--no-ff`.
5. Vérifier les prérequis d'exécution (glibc ≥ 2.39, libasound2). Créer le tag `v<version>` (signé si une clé GPG existe) :
   `git tag -a v0.2.0 -m "nam-tui 0.2.0 « El Finlandés »"`.
6. Installer `jq` et, si possible, `cargo-cyclonedx`. Lancer
   `scripts/build-release.sh v0.2.0` depuis un arbre propre ; le script
   clone le tag, construit en `dist`, remappe les chemins et archive.
7. Construire une seconde fois et comparer les SHA-256 du binaire et de
   l'archive ; documenter toute différence.
8. `scripts/check-release.sh v0.2.0`, puis smoke test de l'archive décompressée.
9. Publier l'archive, son `.sha256` et les notes ; ne pas pousser sans accord.
10. Ménage : conserver l'archive et ses checksums, supprimer le reste de
    `dist/`, les cibles et les temporaires ; lister les stashes sans les
    supprimer.
