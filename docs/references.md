# Références techniques

Documentation consultée avant l'implémentation, avec les décisions qui en
découlent. Aucun code des projets cités n'a été copié ou adapté.

## Moteur NAM

- [NeuralAmpModeler-rs — dépôt](https://github.com/fabiohl/NeuralAmpModeler-rs)
- [Documentation API](https://docs.rs/NeuralAmpModeler-rs)
- [README du crate](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/README.md)
- [Architecture du moteur](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/architecture.md)
- [Contrat de qualité](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/quality-contract.json)
- [Spécification `.namb`](https://github.com/fabiohl/NeuralAmpModeler-rs/blob/main/docs/namb-spec.md)
- [Neural Amp Modeler upstream](https://github.com/sdatkinson/neural-amp-modeler)
- [NeuralAudio](https://github.com/mikeoliphant/NeuralAudio)

Observations décisives :

- MSRV **1.99.0**, édition 2024 du crate, `x86-64-v3` sur x86_64, NEON sur aarch64
  (AVX2/FMA/BMI/F16C/LZCNT/MOVBE).
- Noyau Linux **≥ 6.3** pour `memfd_create(MFD_NOEXEC_SEAL)` dans les
  delay-lines. Le noyau 6.8 de la machine convient.
- `load_and_build_model(path, &SystemSnapshot, dual_mono, LoadOptions)` fait
  tout le travail hors temps réel : I/O, JSON/binaire, allocation des poids,
  prewarm SIMD.
- `StaticModel::process(input, output)` est le point d'entrée temps réel. Le
  crate documente zéro allocation, zéro verrou et zéro I/O bloquante dans ce
  chemin, et exige que le host active DAZ/FTZ sur le thread audio
  (`math::common::set_daz_ftz()`).
- Les multiplicateurs `input_mult_adj` et `output_mult_adj` sont fournis par le
  loader et doivent être appliqués par le host autour du modèle.
- `StaticModel::set_slimmable_size()` existe, mais pour un `Container` il
  exécute un `reset()` du sous-modèle ciblé : ce n'est pas une opération à
  faire sur le thread audio. Le host recharge donc le modèle hors temps réel
  pour appliquer une nouvelle qualité.
- Les modèles non-48 kHz sont rééchantillonnés par `NamResampler` (8 k..176,4 k) ; ils sont
  refusés explicitement.

## ALSA

- [PCM — documentation officielle](https://www.alsa-project.org/alsa-doc/alsa-lib/pcm.html)
- [Interface PCM](https://www.alsa-project.org/alsa-doc/alsa-lib/group___p_c_m.html)
- [Accès MMAP direct](https://www.alsa-project.org/alsa-doc/alsa-lib/group___p_c_m___direct.html)
- [Programmes de test ALSA](https://github.com/alsa-project/alsa-lib/tree/master/test)

Observations retenues :

- Les paramètres matériels se négocient par contraintes ; le host relit les
  valeurs effectives après `snd_pcm_hw_params()` et refuse une configuration
  qui dépasse la taille de bloc maximale.
- `snd_pcm_wait()` et `snd_pcm_poll_descriptors()` ne prouvent pas qu'une
  période complète est disponible. Le code vérifie toujours
  `snd_pcm_avail_update()` après l'attente.
- `snd_pcm_link()` synchronise les transitions d'état ; il ne prouve pas à lui
  seul une horloge commune. Le host tente la liaison et sait fonctionner sans.
- `snd_pcm_delay()` donne un délai dans le tampon ALSA, pas la latence
  ADC → DAC. L'interface l'affiche comme une estimation logicielle.
- RW entrelacé (`snd_pcm_readi`/`snd_pcm_writei`) a été retenu pour v0 : une
  copie par sens, code simple et vérifiable. MMAP reste une expérience future à
  mesurer.
- Les seuils logiciels sont choisis pour un démarrage manuel :
  `start_threshold` au-dessus du tampon afin d'éviter un auto-démarrage,
  `avail_min` à la taille de bloc effective.
- Une période négociée plus grande que l'autre flux est gérée en prenant le
  plus petit bloc et en ajustant `avail_min`.

## PiPedal

- [Dépôt](https://github.com/rerdavies/pipedal)
- [Guide de latence audio](https://github.com/rerdavies/pipedal/blob/main/docs/AudioLatency.md)
- [Implémentation ALSA](https://github.com/rerdavies/pipedal/blob/main/src/PiPedalAlsa.cpp)

Observations : séparation capture/lecture, négociation de tampon, thread audio
temps réel, récupération d'erreurs, mesure physique de latence par boucle
analogique. Ces idées ont guidé la structure, sans reprendre l'architecture ni
le code.

## Ardour

- [Dépôt](https://github.com/Ardour/ardour)
- [Backend ALSA](https://github.com/Ardour/ardour/tree/master/libs/backends/alsa)
- [Doxygen AlsaAudioBackend](https://ardour.org/files/doxygen/classARDOUR_1_1AlsaAudioBackend.html)

Observations : thread de traitement séparé, synchronisation duplex, mesure de
charge DSP, gestion d'état du périphérique. Ardour est beaucoup plus large que
nam-tui ; seuls les principes ont été retenus.

## Temps réel Linux

- [Documentation noyau RT](https://www.kernel.org/doc/html/latest/core-api/real-time/index.html)
- [sched(7)](https://man7.org/linux/man-pages/man7/sched.7.html)
- [cpuidle](https://www.kernel.org/doc/html/latest/admin-guide/pm/cpuidle.html)
- [ALSA low latency howto](https://www.alsa-project.org/wiki/Low_latency_howto)

Observations : SCHED_FIFO est tenté avec une priorité configurable (70 par
défaut, pas 90 imposé), sans exiger PREEMPT_RT. `mlockall()` est tenté et son
échec est signalé. Les réglages CPU latency PM QoS, affinité, IRQ, governor et
noyau restent des expérimentations futures, jamais appliqués automatiquement.

## Interface terminal

- [Ratatui 0.29](https://docs.rs/ratatui/0.29.0/ratatui/)
- [Crossterm 0.28](https://docs.rs/crossterm/0.28.1/crossterm/)

Observations : rafraîchissement à 15 Hz, lecture d'atomiques uniquement,
restauration du terminal par hook de panique. Aucun accès ALSA ou moteur NAM
depuis l'UI.

## Note historique

La première version hébergeait le plugin LV2 `neural_amp_modeler.lv2` via un
petit hôte Atom/Worker/URID. Cette voie a été retirée : le projet n'utilise plus
LV2, ni Lilv, ni plugin externe.
