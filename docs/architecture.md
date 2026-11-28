# Architecture

## Vue d'ensemble

Trois threads seulement :

1. **UI** (thread principal) : Ratatui/Crossterm, lecture des télémesures,
   écriture des contrôles atomiques et des commandes de chargement.
2. **Audio** : possède les PCM ALSA et le modèle NAM actif, exécute
   `StaticModel::process()`, applique gains/calibration/bypass, publie les
   compteurs.
3. **Chargeur** : capture le `SystemSnapshot`, lit les fichiers `.nam`/`.namb`,
   construit et préchauffe les modèles, puis les transfère au thread audio.

```
UI ── commandes SPSC ──► Audio ── demandes SPSC ──► Chargeur
UI ◄── télémesures ───── Audio ◄── modèles prêts ── Chargeur
                              └── modèles retirés ─► Chargeur (drop)
```

Le thread audio ne bloque jamais sur un chargement. Il ne détruit jamais un
modèle : les modèles remplacés partent dans une file de retrait, vidée par le
chargeur hors temps réel. Les files sont créées par `SpscQueue::split()` en un
`Producer` et un `Consumer` non clonables ; leurs méthodes prennent `&mut self`,
donc le contrat un-producteur/un-consommateur est vérifié par le compilateur.

## Chargement des modèles

- `LoadRequest { path, quality, kind }` : message `Copy` de l'audio vers le
  chargeur, via un endpoint `Producer`/`Consumer` unique.
- Le chargeur appelle `load_and_build_model()` avec un `SystemSnapshot`
  capturé une fois, `dual_mono = false` et préchauffage initial différé.
- Il rééchantillonne un modèle de 8 000 à 176 400 Hz avec `NamResampler` ;
  il refuse un modèle sans
  canal mono, ou des multiplicateurs de calibration non finis.
- Il appelle `set_max_buffer_size(4096)` puis `reset(48000, 4096)` pour couvrir
  l'oversampling 4× d'un bloc natif de 1024 frames.
- Pour un `Container` slimmable, il applique la qualité avec
  `set_slimmable_size(quality, None)` **hors temps réel**, puis envoie le
  modèle prêt.
- `LoadOutcome::Loaded` transporte le modèle et ses métadonnées ;
  `LoadOutcome::Failed` transporte un chemin et un message de taille fixe, sans
  allocation à traiter côté audio.
- Le thread audio installe le modèle au début d'un cycle, publie ses
  métadonnées, et pousse l'ancien modèle dans `model_retired`.
- Le chargeur vide `model_retired` et exécute les `drop()` hors temps réel.
- Les métadonnées du pair (`model_memory_bytes`, `loudness`,
  `input_level_dbu`, `output_level_dbu`, `weights_layout`) sont préformatées
  hors RT et publiées dans la télémétrie pour la page Modèle.
- En cas d'échec, le modèle courant est conservé s'il existe ; sinon l'état
  passe à « échec ».

### Propriété mémoire du modèle

Le thread audio possède un `ModelManager` (voir `src/nam/manager.rs`) et son
`ModelSlot` :

- `current` : modèle actif.
- `pending` : modèle reçu mais non installable faute de place dans la file de
  retrait.
- `retired` : référence vers la file de retrait.

`ModelSlot::drop` pousse les modèles restants vers le chargeur. Si la file est
pleine au shutdown, le modèle est volontairement oublié plutôt que désalloué
sur le thread audio. C'est une fuite bornée de fin de processus, jamais un
`drop()` temps réel.

## Chemin audio normal

Pour chaque cycle :

1. Attendre la disponibilité d'un bloc de capture via les descripteurs `poll`
   d'ALSA, puis vérifier `snd_pcm_avail_update()`.
2. Si des frames se sont accumulées, jeter les plus anciennes et garder le bloc
   le plus récent (compteur `discarded_frames`).
3. Lire exactement un bloc (`snd_pcm_readi`, transferts partiels gérés).
4. Convertir la capture en mono `f32`, canal d'entrée sélectionné.
5. Calculer le gain d'entrée effectif :
   `10^(gain_utilisateur_dB/20) × input_mult_adj`.
6. Remplir `model_input = input × gain_entrée`.
7. Appeler `StaticModel::process(model_input, model_output)`.
8. Appliquer `model_output × 10^(gain_sortie_dB/20) × output_mult_adj`.
9. Mélanger sec/traité (bypass 10 ms) vers `output`.
10. Convertir vers le format/canaux de lecture.
11. Attendre la capacité de lecture, écrire un bloc.
12. Mettre à jour les télémesures (atomiques + histogramme 10 µs).

Aucun parsing, allocation, mutex, écriture disque ou log dans ce chemin. Le
détecteur d'allocation global couvre les allocations Rust, y compris celles du
moteur lié ; il ne couvre pas d'éventuels appels natifs externes.

## Tampon et reconfiguration

Le tampon est une grandeur explicite envoyée à `snd_pcm_hw_params_set_buffer_size_near`.
La période est négociée séparément ; ALSA peut ajuster les deux valeurs et
impose un tampon multiple de la période. Le host valide la cible
`2 × période ≤ tampon ≤ 8 × période`, puis affiche les valeurs effectives
(période, tampon, nombre de périodes recalculé) dans l'en-tête.

L'UI conserve une cible de période et de tampon. Modifier la période ajuste le
tampon pour rester dans les bornes ; modifier le tampon avance par pas d'une
période. Rien n'est appliqué avant `a`/`Entrée`.

## Gate et activation

Le gate est appliqué sur l'entrée mono, avant le gain utilisateur. L'énergie
quadratique moyenne du bloc est comparée à des seuils linéaires (seuil
d'ouverture, seuil de fermeture réglable par hystérésis), puis
`DynamicHysteresis` applique un gain lissé avec hold/release. Le gate est
désactivé par défaut.

La précision d'activation (`Standard`/`Fast`) est poussée sur le thread audio
via `set_activation_tls` avant chaque bloc. Le coût du modèle est mesuré hors
temps réel après chargement avec `measure_cost_ns_per_sample`, puis publié dans
la télémétrie et affiché dans les pages Ampli/Modèle.

## Rééchantillonnage

Le host reste à 48 kHz. Un modèle dont le taux natif diffère est chargé à son
taux natif (`reset(native_rate, 4096)`), puis un `NamResampler` host→modèle et
modèle→host est construit hors RT. Le chemin audio appelle
`process_input_mono`, traite le modèle, puis `process_output_mono` avec un
carry préalloué pour les échantillons non consommés. La latence du resampler
est ajoutée à la compensation du bypass, et l'oversampling est ignoré pendant
le SRC. Les taux supportés vont de 8 000 à 176 400 Hz.

## Cabinet IR

Les IR `.wav` sont chargés par l'UI hors temps réel avec `CabSimIr::load`,
rééchantillonnés à 48 kHz et normalisés si demandé. Un `ConvEngine` UPOLS est
construit avec des partitions de 64 samples et enveloppé dans `CabSimAdapter`.
Le `CabSlot` audio reçoit l'adaptateur par file SPSC, applique la convolution
en place après le modèle et le gain de sortie, puis retire l'ancien adaptateur
vers le chargeur. La latence de partition est ajoutée au retard du chemin sec
pour garder le bypass aligné. Le remplacement d'un IR est crossfadé sur 10 ms ;
le retrait crossfade vers le signal sec. La queue de convolution de l'ancien IR
est ensuite drainée par `drain_tail`, avec un fondu d'entrée de 10 ms, jusqu'à
épuisement du budget. Aucun IR n'est chargé ou libéré sur le thread audio. Un test vérifie que le slot filtre bien l'impulsion quand il est actif
et laisse le signal intact quand il est désactivé.

Les drapeaux `RtStatusFlags` sont partagés avec l'oversampling et la cabine ;
les violations de contrat, l'entrée non finie et les erreurs de sous-bloc sont
consommées une fois par bloc et signalées dans la télémétrie, sans I/O sur le
thread audio.

Les modèles stéréo/multicanaux sont refusés au chargement : le host traite un
signal mono et ne doit pas ignorer silencieusement le canal droit.

## Mesure

Les références audio figées comparent les échantillons avec une tolérance
**max ≤ 1e-6 et RMS ≤ 1e-6**. Cette tolérance couvre les différences de
compilation (FMA, ordre de réduction) sans masquer un changement de DSP ; les
goldens doivent être rejoués au premier passage de la CI publique sur un autre
CPU. Les timers par étage sont désactivés par défaut. Quand `--metrics` est actif,
la boucle audio ajoute des `Instant::now()` et des stores atomiques pour
input, inférence, cabine et sortie ; aucune allocation ni I/O. Le snapshot
JSON est écrit par l'UI après l'arrêt du moteur. `--bench` charge un modèle
hors ALSA, utilise un signal déterministe, chauffe puis mesure des blocs
16/32/64/128/256/512 en ns/échantillon, ticks TSC/échantillon et pourcentage
du budget (5 passes, ≥1 s d'audio), et compare le changement de sous-modèle
Container à une référence préchauffée, avec fenêtres de 10 ms. Un cas « note puis silence » couvre gate, IR et
état du modèle. Le profil de dispatch (`specialized`/`dyn`) est publié dans
le JSON et la page Modèle. Avec `--rt-hardening`, la TUI et le chargeur sont
épinglés sur les `housekeeping_cpus` quand la liste est non vide.

## Messages partagés

`SharedText` utilise un tableau d’`AtomicU8`, un compteur de séquence et un
verrou d’écriture en `try_lock`. Le lecteur UI ne bloque jamais et retente en
cas d’écriture concurrente ; un écrivain audio qui perd le verrou abandonne sa
mise à jour. Les canaux sont séparés : `model_message` (audio), `loader_message`
(chargeur), `notice` (audio), `alsa_message` (callback ALSA). Aucun accès
non atomique ne subsiste.

## Setup temps réel

`src/rt.rs` délègue au module `rt_hardening` du crate : `mlockall_current`,
`promote_sched_fifo`, `disable_thp`, `request_cpu_dma_latency`,
`select_optimal_cpu_with_receipt` et `set_cpu_affinity`. Le THP, le PM QoS et
l'affinité sont activés par `--rt-hardening` ou le réglage persistant ; le
scheduler et le mlock restent appliqués selon `--no-rt`/priorité.

Les buffers audio, la delay line et le duplex ALSA sont préparés par session.
Chaque modèle possède ses propres moteurs d'oversampling X2/X4, alloués par le
chargeur avec le modèle ; le cabinet et les modèles survivent aux
redémarrages de session. L'armement ALSA et le thread de chargement sont
également préparés avant le passage en `SCHED_FIFO`. Le thread
repasse en `SCHED_OTHER` au début de chaque session et autour de
`duplex.recover_rt()` ; la configuration ALSA n'est donc pas exécutée en FIFO.
Le hardening THP/PM QoS/affinité est opt-in et documenté comme global au
processus/système.

## Oversampling

Le chemin DSP peut suréchantillonner le modèle en 2× ou 4× avec
`OversampleEngine`. Les buffers d'entrée/sortie suréchantillonnés sont
préalloués (4 × 1024 frames), les moteurs 2× et 4× sont créés hors boucle
temps réel, et le modèle est configuré pour un bloc maximal de 4096 frames.
Le changement de facteur réinitialise le filtre concerné sans allocation.
La latence du filtre (12 samples en 2×, 18 en 4×) est ajoutée à l'estimation
logicielle et affichée dans l'en-tête et le panneau Signal.

## Niveaux et écrêtage

Le thread audio calcule, sans allocation, la crête absolue du signal d'entrée
après gain et du signal de sortie final (après bypass et gain de sortie). Le
nombre d'échantillons dont la magnitude dépasse 1.0 est cumulé par session.
Les valeurs sont publiées en atomiques (`input_peak`, `output_peak`,
`input_clips`, `output_clips`) et affichées en dB avec une barre bornée à
-60 dB. Le calcul ajoute une passe linéaire sur le bloc, sans branche lourde.

## Interface et compatibilité TTY

La mise en page est calculée à chaque frame à partir de la taille du terminal.
Au-dessus de 100 colonnes et 28 lignes, un panneau Signal affiche des jauges
Ratatui entrée/sortie, la latence et un sparkline de charge DSP (8 s) ; la
partie droite est une page de réglages. Une barre `Tabs` sélectionne les pages
**Ampli / DSP / Cabinet / Audio / Modèle / Presets**. La page Audio liste les PCM `hw:`
duplex via libasound et permet de changer période, périodes, tampon, canal,
priorité RT et mode temps réel. Le sélecteur de modèles utilise une table avec
scrollbar. En dessous de 100 colonnes ou 28 lignes, l'en-tête est replié et la
page occupe toute la largeur. En dessous de 60x18, un écran « terminal trop
petit » est affiché. Les barres sont en ASCII, les couleurs sont ANSI standard
et les états sont aussi portés par du texte (`[actif]`, `ON`/`OFF`, `clip E/S`).

## Presets

Les presets sont des fichiers JSON dans `$XDG_CONFIG_HOME/nam-tui/presets/`.
Ils réutilisent exactement le schéma `Settings` : modèle et hash portable,
IR, gains, gate, qualité, modes adaptatifs, période/tampon, périphérique,
priorité RT et hardening. La page Presets permet de charger un preset ou de
sauvegarder l'état courant sous un nom validé (64 caractères max, pas de
séparateur de chemin).

## Persistance et rollback

Au démarrage, `settings.json` fournit une configuration de base ; les arguments
CLI sont appliqués par-dessus. Le fichier contient uniquement des valeurs
sérialisables (pas de buffers). Il est écrit de manière atomique à la sortie de
l'UI. Le thread audio publie le périphérique réellement ouvert afin qu'un
redémarrage raté ne sauvegarde pas une cible invalide.

Le wrapper de session conserve la dernière configuration valide. Si
l'ouverture d'une nouvelle configuration échoue pendant la phase de setup,
il rouvre l'ancienne, publie un message et ne transforme pas l'erreur en fatal.
Un échec d'exécution après démarrage reste fatal ; un second échec de setup
après rollback l'est aussi.

## Diagnostic de lancement et ordonnancement

Le thread de chargement est créé avant le passage en `SCHED_FIFO` et force
malgré tout `SCHED_OTHER` à son démarrage, pour rester sûr si son cycle de vie
change. Il vit désormais pendant toute la durée du moteur audio, à travers les
reconfigurations de session.

## Diagnostic de lancement

`nam-tui --check` exécute un diagnostic statique : architecture, jeu
d'instructions, noyau, `/dev/snd`, cartes et PCM duplex, limites RTPRIO et
MEMLOCK, mémoire verrouillée, ordonnancement courant, modèles et IR. Il ne
démarre pas le moteur audio et ne remplace pas l'audit RT complet.

## Reconfiguration ALSA depuis l'UI

Les paramètres de latence ne sont pas modifiables sur un flux PCM déjà ouvert.
L'UI maintient donc un brouillon (`period`, `buffer`, `input_channel`,
périphérique, priorité RT) et `a` applique l'ensemble :

1. L'UI construit un `EngineConfig` sans modèle, avec période, tampon,
   périphérique et paramètres RT, et le dépose dans
   `EngineShared::pending_config`.
2. Elle envoie `AudioCommand::Reconfigure`.
3. Le thread audio termine la session courante, ferme les PCM et repasse en
   `SCHED_OTHER`. Le chargeur persiste.
4. La boucle de session (`run_engine`) relit `pending_config` et prépare la
   nouvelle session hors RT, puis active `SCHED_FIFO`.
5. Le `ModelManager` et le `CabSlot` persistants conservent modèle, IR,
   moteurs d'oversampling, gains, bypass et cible de qualité. Aucun fichier de
   modèle ou d'IR n'est relu pour un changement de période/tampon.

Une erreur d'ouverture pendant le setup restaure la dernière session valide.
Une erreur d'exécution après démarrage reste fatale. Les paramètres restent des
brouillons tant que `a`/`Entrée` n'a pas été utilisé.

## Modèle initial

Au démarrage, si `--model` n'est pas fourni, `models::first_available_model`
parcourt les répertoires configurés, trie les modèles et choisit le premier
modèle valide. Le chemin est mémorisé dans `desired_model` ; la session
persistante n'a pas besoin de le recharger après une reconfiguration ALSA.

## Qualité

La cible de qualité est une valeur atomique 0..1 réglée par l'UI.

- Modèle `Container` slimmable : le host attend 400 ms de stabilité de la
  cible, envoie une `LoadRequest` de type `Quality` avec le même chemin, et le
  chargeur applique la qualité hors temps réel. Le modèle courant continue de
  jouer jusqu'à l'installation du nouveau. L'échange est crossfadé sur 10 ms
  avec l'ancien modèle, puis celui-ci est retiré vers le chargeur.
- Modèle `WavenetDyn` : la requête est staged via `set_slimmable_size`, puis
  `try_slimmable_rebuild_from_pending` effectue le rebuild de canaux hors RT
  avant la livraison.
- Modèle sans conteneur slimmable : la qualité est affichée « non réglable » et
  aucun rechargement n'est lancé.
- Le FSM `AdaptiveCompute` du crate est utilisé dans le manager :
  - `Off` : aucune adaptation ;
  - `Conservative` : `Full→Reduced` au-dessus de 70 %, `Reduced→Minimal`
    au-dessus de 85 %, récupération sous 35 %/42,5 % ;
  - `Aggressive` : `Full→Reduced` au-dessus de 55 %, `Reduced→Minimal`
    au-dessus de 70 %, récupération sous 27,5 %/35 %.
  Trois blocs consécutifs confirment une dégradation, cinq une récupération.
- La cible effective est `min(curseur utilisateur, slimmable_size())` :
  l'automate ne peut que descendre sous le plafond utilisateur.
- Une remontée attend 10 s après le dernier changement de qualité ; une
  descente est immédiate. Le chargement garde son debounce de 1 s.
- Après une descente depuis un niveau L, les remontées vers L sont bloquées
  30 s, puis 60 s, 120 s… jusqu'à 10 min. Un maintien réussi remet le compteur
  à zéro ; changement de modèle, de curseur ou de mode efface l'historique.
  Le délai restant est publié dans la télémétrie.
- L'automate est remis à `Full` après l'installation d'un modèle chargé pour la
  qualité.
- `SlimOverride` : `Auto`, `ForceFull` (1.0), `ForceLite` (0.25).
- La télémétrie expose l'état FSM, le plafond utilisateur et la qualité
  effective.
- Un échec de rechargement de qualité désactive les rechargements de qualité
  jusqu'au prochain chargement utilisateur.
- Aucune transition de qualité n'est exécutée sur le thread audio.

## Négociation ALSA

- Capture et lecture sont négociées séparément.
- Formats essayés dans l'ordre : `FLOAT_LE`, `S32_LE`, `S16_LE`.
- Capture : canaux de `input_channel + 1` jusqu'au maximum du PCM.
- Lecture : deux canaux d'abord, puis un, puis les canaux supérieurs.
- Host 48 000 Hz ; modèle natif rééchantillonné si nécessaire (`NamResampler`).
- Période entière, tampon multiple de la période, au moins deux périodes.
- Si les périodes réelles diffèrent entre capture et lecture, le plus petit
  bloc est utilisé et `avail_min` est ajusté sur les deux flux.
- Si la période/le tampon réels diffèrent de la demande, l'écart est affiché
  et journalisé ; aucune configuration supérieure à 1024 frames n'est acceptée.

## Démarrage et synchronisation

1. Paramètres matériels et logiciels.
2. `prepare()` sur les deux flux.
3. Tentative de `snd_pcm_link(playback, capture)`.
4. Amorçage de la lecture avec deux blocs de silence : le premier bloc de
   capture arrive après une période, et le second donne la marge nécessaire au
   premier passage NAM sans sous-run de démarrage.
5. `start()` de la lecture (le capture suit si lié), sinon `start()` des deux.
6. `start_threshold` est réglé au-dessus de la taille du tampon pour empêcher
   tout auto-démarrage, y compris lors de l'amorçage de deux blocs.

La liaison est optionnelle. En cas d'échec, les flux démarrent séparément et la
télémesure l'indique.

## Récupération

- `EPIPE` : distingue surrun capture et sous-run lecture, incrémente le bon
  compteur, dissocie si nécessaire, jette l'état, prépare, ré-amorce, relie si
  possible, redémarre.
- `ESTRPIPE` : reconstruction complète via `recover_rt()`, sans tentative de
  reprise immédiatement annulée.
- `EAGAIN` : attente et reprise, jamais de busy-spin.
- Transferts partiels : boucles avec budget de temps.
- `ENODEV` : erreur fatale affichée.
- Retard de lecture : le bloc est abandonné, `playback_timeouts` est
  incrémenté et la récupération passe par `recover_rt()`.
- Toutes les récupérations ALSA passent par `Duplex::recover_rt()`, qui suspend
  `SCHED_FIFO` avant `snd_pcm_drop/arm` et le restaure ensuite.
- Backlog de capture : au-delà d'une demi-période d'avance, les frames les plus
  anciennes sont lues et jetées pour privilégier l'entrée fraîche.

## Gains, bypass

- Gains entrée/sortie : cibles atomiques, lissage exponentiel 10 ms.
- Calibration du modèle : multiplicateurs fixes appliqués autour du modèle.
- Bypass : le modèle continue de tourner ; fondu linéaire sec/traité sur 480
  échantillons à 48 kHz (10 ms). Le signal sec est l'entrée brute (unit gain).

## Télémesures

- Temps de traitement : conversions + gains + `process()`.
- Temps de cycle : lecture + traitement + attente/écriture.
- Histogramme 2048 × 10 µs pour p50/p95/p99/p99.9 ; maximum séparé.
- Charge DSP moyenne = temps de traitement / budget de période.
- Délais ALSA capture/lecture et estimation logicielle :
  `(délai capture + délai lecture + bloc) / taux`, hors ADC/DAC.
- Xruns, frames jetées, cycles en retard, allocations Rust audio, état du
  chargeur.

## Prérequis durs

- `x86-64-v3` sur x86_64, ou NEON sur aarch64.
- Linux ≥ 6.3 pour les delay-lines `memfd`.
- Rust ≥ 1.99.

## Modules

- `src/audio/duplex.rs` : PCM, démarrage, attentes et récupération.
- `src/audio/engine.rs` : boucle de traitement et télémétrie.
- `src/nam/loader.rs` : chargement hors RT.
- `src/nam/manager.rs` : possession des modèles, files de retrait, qualité.
- `src/ipc.rs` : files SPSC découpées en endpoints uniques
  `Producer`/`Consumer` ; commandes UI/audio.

## Choix volontairement non faits

- Pas de MMAP en v0 (à comparer plus tard).
- Pas de FIFO logiciel supplémentaire.
- Pas de backend multiple.
- Pas de MIDI/pédalier.
- Pas de PM QoS, affinité CPU, IRQ, governor ou PREEMPT_RT appliqués
  automatiquement.
- Pas de LV2, Lilv ou plugin externe.
