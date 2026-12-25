# USB reconnection after ENODEV — proposal

## Current behaviour

`-ENODEV` is classified by `PcmError::is_disconnected`; `handle_stream_error`
(`src/audio/duplex.rs`) returns `LoopError::Disconnected`, which
`src/audio/mod.rs` turns into an `AppError::Audio` "audio device disconnected"
error that ends the session in `run_engine`. The UI stays open and shows the
error; the descriptors are closed by `Drop`. The application has to be
restarted.

## Proposed change

1. In `run_engine`, treat a session ending with this error as
   `SessionEnd::Disconnected` instead of breaking out immediately.
2. Wait for the card to come back with a bounded back-off (for example 500 ms,
   then 1 s and 2 s, capped at 5 s, for at most 60 s), checking
   `snd_card_next`/`/proc/asound/cards` or trying to reopen the `hw:` device.
3. Rerun the existing startup path (`Duplex::open`, `run_loop`) without
   recreating `EngineShared`, `ModelManager` or `CabSlot`: settings, model and
   IR stay in memory.
4. Show a `Reconnecting` state in the UI, with an attempt counter and a
   "Retry" action; keep "Quit".
5. When the card is back, reset the ALSA counters, rerun the startup checks and
   resume the streams. If the user quits, stop.

## Risks

- The interface may come back under a different card number. Card names
  (`hw:CARD=<name>,DEV=0`, shown by `--list-devices`) stay stable and should be
  the recommended form.
- A model or IR may be loaded while the device is gone: the loader must stay
  alive and the queues must not overflow.
- Calling `snd_pcm_open` in a loop can block: use timeouts and never make the
  SCHED_FIFO thread wait.
- Double opens and leaked descriptors: `Duplex` must stay the single RAII owner.
- An xrun and `ENODEV` can happen in the same cycle; `ENODEV` takes priority.
- Testing without hardware: use `snd-aloop`; otherwise only the classifier can
  be unit-tested.

## Estimated effort

- Classification, state and reconnection: 1 to 2 days.
- UI, `snd-aloop` tests and robustness: 1 day.
- Validation on a Behringer UMC202HD: half a day.

## Status

Implemented: the engine waits for the card and resumes the same session.
Checked on a Behringer UMC202HD on 22 December 2026: unplugged and plugged
back during a session, the sound came back with the same model.
