# Reconnexion USB après ENODEV — proposition

## État actuel prouvé

`-ENODEV` est classé par `PcmError::is_disconnected`, transformé en
`AppError::Audio("périphérique audio déconnecté")` dans
`handle_stream_error`, puis fatal dans `run_engine`. L'UI reste ouverte et
affiche l'erreur ; les descripteurs sont fermés par `Drop`. Il faut relancer
l'application.

## Correctif proposé

1. Dans `run_engine`, traiter la sortie `Err` de session comme
   `SessionEnd::Disconnected` au lieu de `break` immédiat.
2. Attendre le retour de la carte avec un backoff borné (par exemple 500 ms,
   puis 1 s, 2 s, plafond 5 s, maximum 60 s) et vérifier périodiquement
   `snd_card_next`/`/proc/asound/cards` ou une réouverture `hw:`.
3. Relancer le chemin de démarrage existant (`Duplex::open`, `run_loop`) sans
   recréer `EngineShared`, `ModelManager` ni `CabSlot` : les réglages, le
   modèle et l'IR restent en mémoire.
4. Publier un état UI `Reconnecting`, un compteur de tentatives et un bouton
   « Réessayer » ; conserver `Quit`.
5. Si la carte revient, réinitialiser les compteurs ALSA, refaire `--check`
   logique et reprendre les streams. Si l'utilisateur quitte, arrêter.

## Risques

- Rebranchement avec un nom `hw:` différent ou une carte renumérotée.
- Modèle/IR chargés pendant la déconnexion : le loader doit rester vivant et
  les files ne doivent pas déborder.
- Un `snd_pcm_open` en boucle peut bloquer ; utiliser des timeouts et ne
  jamais faire attendre le thread SCHED_FIFO.
- Risque de double ouverture/descripteurs fuités : RAII `Duplex` obligatoire.
- Un xrun et un ENODEV peuvent arriver dans le même cycle ; prioriser ENODEV.
- Tests sans matériel : utiliser `snd-aloop` ; sinon test unitaire du
  classifieur uniquement.

## Effort estimé

- Classification/état/reconnexion : 1 à 2 jours.
- UI + tests `snd-aloop` + robustesse : 1 jour.
- Validation Behringer UMC202HD : 0,5 jour.

## Statut

**Proposition, go humain requis.** Aucune modification du comportement dans cette
version.
