# Tests matériels — protocole

Ces tests sont **à exécuter** lorsqu'une interface audio externe représentative
est disponible. Ils ne l'ont pas été sur la machine de développement
(`/dev/snd` absent).

## Matériel et logiciels à consigner

- Interface audio exacte et version de firmware.
- Carte ALSA (`/proc/asound/cards`), driver (`/proc/asound/card*/id`).
- Noyau (`uname -a`), distribution, version ALSA (`pkg-config --modversion alsa`).
- CPU et présence AVX2/FMA (`lscpu`), version Rust (≥ 1.99), commit de `nam-tui`.
- Modèle exact (nom, `.nam`/`.namb`, architecture A1/A2/LSTM/ConvNet/Linear,
  taux natif, taille).
- Configuration : taux, période demandée, périodes, période/tampon réellement
  négociés (affichés par l'interface et journalisés).
- SCHED_FIFO effectif, priorité, `mlock`.

## Préparation

1. Vérifier les PCM et capacités :

```sh
nam-tui --list-devices
```

2. Démarrer prudemment en 128 frames / 2 périodes :

```sh
nam-tui --device hw:1,0 --period 128 --periods 2 \
  --model /chemin/modele-A2.nam
```

3. Vérifier dans l'en-tête : taux 48000, canaux capture/lecture, formats,
   période/tampon réels, liaison, RT, mlock, architecture et topologie du
   modèle, qualité appliquée.

4. Ne pas modifier automatiquement le governor, les IRQ, la puissance ou le
   noyau. Ces essais sont séparés et documentés.

## Mesures DSP

Pour chaque combinaison supportée :

- périodes 32, 64, 128 (puis 256 si 32/64 instables) ;
- tampons 2 et 3 périodes ;
- modèle A2 réel, pas une boucle vide.

Laisser tourner au moins plusieurs minutes, puis relever dans l'interface :

- DSP moyen, p50, p95, p99, p99.9, maximum ;
- xruns capture et lecture ;
- frames jetées, cycles en retard ;
- charge CPU externe (`top`/`pidstat`) si utile.

Répéter avec `--no-rt` pour comparer, sans prétendre que le résultat RT est
meilleur sans mesure.

## Latence analogique aller-retour

La latence affichée par `nam-tui` est une estimation logicielle. Pour mesurer
le trajet ADC → DAC :

1. Relier physiquement une sortie de l'interface à une entrée (câble jack,
   atténuation adaptée si nécessaire).
2. Envoyer un signal connu (impulsion, chirp ou bruit corrélé) dans l'entrée
   capturée, avec le traitement du host.
3. Enregistrer simultanément le signal d'entrée et le signal de sortie bouclé
   avec un outil d'acquisition séparé, ou utiliser plus tard l'utilitaire de
   mesure de boucle dédié.
4. Mesurer le décalage par corrélation croisée, en identifiant :
   - latence ADC,
   - latence du tampon ALSA capture,
   - traitement NAM,
   - tampon lecture,
   - latence DAC.
5. Consigner la valeur en millisecondes et en échantillons, avec la période et
   le tampon exacts.

Ne pas déduire cette valeur de `snd_pcm_delay()` seul.

## Modèles et qualité

- Tester WaveNet A1, A2, LSTM, ConvNet, Linear et un `.namb` si disponible.
- Charger des modèles 44,1 kHz et 96 kHz : vérifier le son, la latence
  compensée et l'absence de clic ; l'oversampling doit être ignoré pendant le
  SRC.
- Tester le gate : seuil, hystérésis, hold et release ; vérifier l'absence de clic lors de
  l'ouverture/fermeture et le comportement du bypass.
- Charger plusieurs IR `.wav`, basculer Cabinet ON/OFF et vérifier que le
  timbre change réellement, puis vérifier la latence, l'alignement du bypass
  et l'absence de clic au remplacement/retrait de l'IR, y compris la queue.
- Changer de modèle et de qualité : vérifier le crossfade de 10 ms et l'absence
  de clic.
- Tenter de charger un modèle stéréo/multicanal : il doit être refusé.
- Comparer Activation Standard/Fast et oversampling off/2×/4× à l'oreille,
  vérifier que le bypass reste aligné (delay sec compensé) ;
  vérifier la charge CPU et la latence ajoutée affichée.
- Vérifier les VU-mètres avec un générateur/signal de guitare : entrée et
  sortie doivent suivre les gains, et l'écrêtage doit s'incrémenter au-delà de
  0 dBFS sans bloquer l'audio.
- Changer de périphérique PCM, période/périodes/tampon/canal, priorité RT et
  appliquer : vérifier la réouverture ALSA et l'actualisation de l'en-tête.
- Appliquer une période volontairement refusée par le pilote : vérifier le
  rollback vers la session précédente et la sauvegarde de la config effective.
- Modifier période/tampon/canal depuis l'UI puis appliquer : le moteur doit
  redémarrer, renégocier les paramètres, recharger le modèle et afficher les
  valeurs réelles. Mesurer la coupure audio et vérifier l'absence de xrun
  résiduel au redémarrage.
- Tester un conteneur slimmable : changer la qualité pendant la lecture doit
  recharger le modèle hors temps réel, conserver le son courant pendant le
  chargement, puis basculer. Mesurer l'éventuel clic et la durée de chargement.
- Vérifier qu'un modèle non slimmable affiche « qualité non réglable ».
- Provoquer un échec de chargement : le modèle courant doit rester actif.

## Récupération et robustesse

- Surcharger volontairement le CPU (compilation, charge) et vérifier les
  compteurs d'xrun et la reprise.
- Suspendre/reprendre la machine ou l'interface si le matériel le permet.
- Débrancher/rebrancher l'interface USB : l'erreur `ENODEV` doit être visible
  et le host ne doit pas paniquer ; un redémarrage propre est attendu.
- Tester des périodes 32/64 et un tampon 2/3 périodes.
- Tester un chargement de modèle A2 pendant la lecture : le son courant doit
  continuer, puis le nouveau modèle s'activer ; un échec doit être affiché.
- Vérifier `mlock`, SCHED_FIFO, THP, PM QoS et affinité réels ; comparer
  `--rt-hardening` activé/désactivé.

## Tableau de résultats à remplir

| Interface | Noyau | ALSA | Modèle | Période | Tampon | DSP moy. | p99 | Xruns | Latence analogique |
|---|---|---|---|---|---|---|---|---|---|
| | | | | | | | | | |

Aucune case ne doit être remplie sans mesure réelle. Un test non exécuté doit
rester marqué « non exécuté ».
