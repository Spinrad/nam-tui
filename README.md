# nam-tui 0.2.0 « El Finlandés »

> ⚠️ **Experimental, amateur tinkering.**
> nam-tui is a personal playground: vibe-coded like a pig, then audited, tested and
> re-tested until it stopped crackling. Much of the code was written with AI assistants;
> every change was then reviewed, covered by tests and tried on real hardware
> (Behringer UMC202HD). Works on our machines. On yours, maybe. No warranty (see `LICENSE`).
>
> Independent project, not affiliated with Neural Amp Modeler or TONE3000.
> Built on [NeuralAmpModeler-rs](https://crates.io/crates/NeuralAmpModeler-rs).

> ⚠️ **Projet expérimental, bricolage d'amateur.**
> nam-tui est un terrain de jeu personnel : vibecodé comme un porc, puis audité,
> testé et re-testé jusqu'à ce que ça arrête de crachoter. Une grosse partie du code
> a été écrite avec des assistants IA ; chaque changement a ensuite été relu, couvert
> par des tests et essayé sur une vraie carte son (Behringer UMC202HD).
> Ça marche chez nous. Chez vous, peut-être. Aucune garantie (voir `LICENSE`).
>
> Projet indépendant, non affilié à Neural Amp Modeler ni à TONE3000.
> Il s'appuie sur [NeuralAmpModeler-rs](https://crates.io/crates/NeuralAmpModeler-rs).

Processeur de guitare NAM minimal, en terminal, avec une faible latence visée.
Il parle directement à ALSA (`hw:`), sans JACK, PipeWire ni PulseAudio.
Le moteur NeuralAmpModeler-rs tourne dans le processus, sur un thread temps réel.

## Exécuter le binaire

- Linux x86_64 avec noyau **≥ 6.3** ;
- CPU **x86-64-v3** (AVX2 + FMA) ;
- **glibc ≥ 2.39** ;
- **libasound2** (paquet `libasound2t64` sur Ubuntu 24.04) ;
- carte ALSA matérielle, par exemple `hw:1,0` ;
- utilisateur dans le groupe `audio`, avec `rtprio` et `memlock` :

```sh
ulimit -r 95
ulimit -l unlimited
```

Testé sur **Linux Mint 22.2** (base Ubuntu 24.04), noyau 6.8, glibc 2.39.
Attendu compatible : **Ubuntu 24.04+**, **Debian 13+**, **Fedora 40+**.
Vérifiez les dépendances avant de lancer :

```sh
ldd --version | head -1          # doit indiquer 2.39 ou plus
ldconfig -p | grep libasound.so.2
uname -r                         # doit être >= 6.3
grep -m1 avx2 /proc/cpuinfo
```

Si `libasound.so.2` manque : `sudo apt install libasound2t64` (Ubuntu/Debian)
ou `sudo dnf install alsa-lib` (Fedora).

## Compiler depuis les sources

Il faut en plus **Rust 1.99.1** et les en-têtes ALSA (`libasound2-dev` +
`pkg-config` sur Debian/Ubuntu, `alsa-lib-devel` sur Fedora). Le reste des
prérequis d'exécution s'applique.

## Démarrage rapide

```sh
# lister les cartes et périphériques
nam-tui --list-devices

# diagnostic sans lancer l'interface
nam-tui --check --device hw:1,0

# lancer avec le matériel et les réglages persistants
nam-tui --device hw:1,0 --rt-hardening
```

Les modèles se placent dans `~/.local/share/nam/models` ; les IR dans
`~/.local/share/nam/ir`. `--models-dir` et `--ir-dir` permettent d'ajouter des
répertoires.

## Interface

La capture suivante est produite par un test `TestBackend` de Ratatui
([docs/screenshot.txt](docs/screenshot.txt)). **Capture générée par un test,
valeurs d'exemple.**

```text
┌───────────────────── NAM-TUI 0.2.0 « El Finlandés »  •  processeur guitare ──────────────────────┐
│ Ampli  wavenet_small  [actif]   NAM WaveNet / A1 small   Qualité 1.00 n/a                        │
│ ALSA   hw:0,0  48000 Hz  2ch ? -> 2ch ?  P128  B256 (2 p.)  canal 0  séparé                      │
│ DSP 52.5%  p99 52.5%  max 1400 µs  •  OS 4x  •  CAB on  •  lat 0.0 ms  •  xr 0/0  •  ign 0  •  r │
│ Chargeur actif  •  modèles 3/0  •  alloc/dealloc 0/0  •  blocs 1  •  RT SCHED_OTHER  •  mlock no │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
 Ampli | DSP | Cabinet | Audio | Modèle | Presets                                                   
┌────────────── Signal ──────────────┐┌───────────────────── Réglages — Ampli ─────────────────────┐
│ ████████Entrée    -7.5 dB ████     ││ > Entrée       -6.0 dB                                     │
│ ████████Sortie    -8.6 dB ███      ││   Sortie       +3.0 dB                                     │
│ E/S clip 0/0  •  OS 4x  •  CAB on  ││   Qualité      1.00 n/a  ########                          │
│ Lat 0.0 ms  •  P128 B256 (2 p.)    ││   Bypass       OFF                                         │
│ ┌ Charge DSP — 52.5% moy ────────┐ ││                                                            │
│ │################################│ ││                                                            │
│ │################################│ ││                                                            │
│ │################################│ ││                                                            │
│ │################################│ ││                                                            │
│ │################################│ ││                                                            │
│ │################################│ ││ Coût modèle : 120 ns/éch. (~61 µs/bloc à 4×)               │
│ │################################│ ││ Qualité : non réglable                                     │
│ │################################│ ││ Bypass : fondu sec/traité de 10 ms.                        │
│ └────────────────────────────────┘ ││                                                            │
└────────────────────────────────────┘└────────────────────────────────────────────────────────────┘
┌ État ────────────────────────────────────────────────────────────────────────────────────────────┐
│ > 4 modèles .nam trouvés.                                                                        │
│ Modèle : model loaded                                                                            │
│ Tab page  ↑↓/←→  a appliquer  b bypass  m modèles  ? aide  q quitter                             │
└──────────────────────────────────────────────────────────────────────────────────────────────────┘
```

Pages : **Ampli**, **DSP**, **Cabinet**, **Audio**, **Modèle**, **Presets**.
Raccourcis : `Tab`/`Maj-Tab` pages, `↑↓←→` sélection et réglage, `a` appliquer
l'audio, `b` ou `Espace` bypass, `m` modèles, `r` rescanner, `?` aide,
`q` quitter. Dans les sélecteurs, `r` rescanne, `Échap` ferme. La taille
minimale est 60×18.

## Options CLI

```text
--device hw:CARTE,DEV  Périphérique ALSA matériel (défaut : hw:0,0)
--period N             Période en frames (défaut : 128, max 1024)
--buffer N             Tampon en frames (défaut : 256, 2-8 périodes)
--periods N            Raccourci : tampon = période x N (2-8)
--rate N               Taux d'échantillonnage (v0 : 48000 uniquement)
--model CHEMIN         Modèle initial (défaut : premier modèle trouvé)
--models-dir DIR       Répertoire de modèles (option répétable)
--ir-dir DIR           Répertoire d'IR .wav (option répétable)
--input-channel N      Canal d'entrée capturé (défaut : 0)
--list-devices         Liste les cartes et PCM hw: disponibles
--check                Diagnostic de lancement (sans démarrer l'UI)
--no-rt                N'essaie pas SCHED_FIFO
--rt-hardening         Active THP/PM QoS/affinité via nam-rs
--rt-priority N        Priorité SCHED_FIFO (1-99, défaut : 70)
--metrics              Active les timers par étage
--metrics-json CHEMIN  Active les timers et écrit un snapshot JSON
--bench                Benchmark hors ALSA (signal déterministe)
--bench-json CHEMIN    Écrit le résultat du bench en JSON
--bench-cpu N          Épingle le thread de bench sur le CPU N
-h, --help             Affiche cette aide
-V, --version          Affiche la version
```

`--help` reste la référence pour les options et leur comportement.

Les tests de référence audio utilisent une tolérance documentée de **1e-6**
(max et RMS) pour absorber les différences CPU/FMA sans masquer un changement
DSP ; elle sera vérifiée au premier passage de la CI publique.

## Bench et métriques

Le bench est hors ALSA, donc utilisable sans carte :

```sh
nam-tui --bench --model modele.nam
nam-tui --bench --bench-json resultat.json
scripts/bench.sh modele.nam [autre.nam ...]
```

`scripts/bench.sh` construit la release, lance `perf stat` s'il est autorisé et
écrit des JSON horodatés. Les timers par étage sont optionnels :

```sh
nam-tui --metrics-json metriques.json
```

Le JSON contient les temps input/inférence/cab/output, l'ALSA, le scheduler,
l'affinité, mlock, THP, le gouverneur, les IRQ, le profil de dispatch et la
sélection RT. Aucune écriture n'a lieu dans la boucle audio.

## Matériel testé

- Behringer **UMC202HD**, 48 kHz, périodes 128/256, tampon 2–4 périodes.
- Le reste de la validation est hors ligne (`--check`, tests d'intégration,
  bench sans ALSA). Voir [docs/hardware-testing.md](docs/hardware-testing.md).

## Dépannage

**Périphérique occupé** : message ALSA attendu
`Device or resource busy` / `Périphérique occupé`. PipeWire/PulseAudio peut
garder `hw:1,0`. Arrêtez le serveur ou utilisez une carte dédiée ; `nam-tui`
refuse volontairement les PCM logiciels.

**rtprio/memlock refusés** : messages attendus
`SCHED_FIFO refusé` / `mlock: Operation not permitted`. Ajoutez l'utilisateur au
groupe `audio`, puis reconnectez la session ; vérifiez `ulimit -r` et
`ulimit -l`. En attendant, `--no-rt` fonctionne mais augmente le risque de
xrun.

**Noyau < 6.3** : message attendu autour de
`MFD_NOEXEC_SEAL`/`memfd_create`. La mémoire scellée des buffers n'est pas
disponible ; mettez à jour le noyau.

**CPU sans AVX2/FMA** : le binaire peut échouer avec `Illegal instruction`
(SIGILL) ou être refusé à la compilation (`target-cpu=x86-64-v3`). Utilisez une
machine compatible ; aucune variante générique n'est fournie.

**glibc trop ancienne** : message attendu
une erreur `GLIBC_2.xx not found`. Seule la glibc 2.39 est testée ;
utilisez Ubuntu 24.04+, Debian 13+ ou Fedora 40+.

**libasound manquante** : message attendu
`libasound.so.2: cannot open shared object file`. Installez `libasound2t64`
(Ubuntu/Debian) ou `alsa-lib` (Fedora), puis `ldconfig`.

**Xruns** : augmentez `--buffer`/`--periods`, vérifiez les IRQ, l'isolation et
la charge système. Le compteur `xr` de l'UI et `--check` donnent le diagnostic.

## Licence et crédits

Le host `nam-tui` est distribué sous **BSD 3-Clause** (voir `LICENSE`).
Le moteur [NeuralAmpModeler-rs](https://github.com/mikeoliphant/NeuralAmpModeler-rs)
4.0.0 est une dépendance Apache-2.0 ; les fixtures de test viennent de
NeuralAmpModelerCore (MIT). Les autres dépendances et libasound (LGPL-2.1)
sont listées dans `THIRD_PARTY_NOTICES.md`.
