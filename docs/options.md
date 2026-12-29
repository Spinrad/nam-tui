# Every option

[Settings](#settings) · [Command line](#command-line) ·
[What nam-tui leaves out](#what-nam-tui-leaves-out)

The complete list, for reference. nam-tui's tests write this page and compare it
with the interface, the command line and the settings. What the options do, and
how to choose them, is in [Using nam-tui](usage.md).

## Settings

*Saved as* gives the name in `settings.json` and in the presets, with the value
of a new installation. `settings.json` is in `~/.config/nam-tui`, or in
`$XDG_CONFIG_HOME/nam-tui`.

### Amp page

| Setting | Command line | Saved as |
|---|---|---|
| Input |  | `input_db`: `0.0` |
| Output |  | `output_db`: `0.0` |
| Quality |  | `quality`: `1.0` |
| Bypass |  | `bypass`: `false` |
| Calibrate input |  | `calibrate_input`: `true` |
| Output mode |  | `output_mode`: `"measured"`, `normalise_output`: `true` |
| Interface level | `--interface-dbu` | `interface_dbu`: `12.0` |

### DSP page

| Setting | Command line | Saved as |
|---|---|---|
| Gate |  | `gate_enabled`: `false` |
| Gate type |  | `gate_type`: `"nam-rs"` |
| Threshold |  | `gate_nam_threshold_db`: `-60.0`, `gate_threshold_db`: `-60.0`, `gate_expander_threshold_db`: `-60.0`, `gate_eco_threshold_db`: `-60.0` |
| Ratio |  | `gate_expander_ratio`: `2.0` |
| Gate hears |  | `gate_after_input`: `false` |
| Position |  | `gate_position`: `"before-amp"` |
| Hysteresis |  | `gate_hysteresis_db`: `6.0` |
| Attack |  | `gate_attack_ms`: `1.0` |
| Hold |  | `gate_hold_ms`: `30` |
| Release |  | `gate_release_ms`: `200`, `gate_release_auto`: `true` |
| Auto max |  | `gate_auto_max_ms`: `400` |
| Depth |  | `gate_depth_db`: `null` |
| Detector low cut |  | `gate_low_cut_hz`: `0` |
| Activation |  | `activation_fast`: `false` |
| Oversampling |  | `oversample`: `0` |
| Adaptive quality |  | `adaptive_mode`: `0`, `adaptive`: `false` |
| Quality lock |  | `slim_override`: `0` |
| Layers | `--layers` | `layers`: `0` |
| DC filter |  | `dc_filter`: `false` |
| Limiter |  | `limiter`: `"off"` |

### Cabinet page

| Setting | Command line | Saved as |
|---|---|---|
| IR, Remove | `--ir` | `ir`: `null`, `ir_hash`: `null` |
| Cabinet |  | `cab_enabled`: `false` |
| Normalize |  | `ir_normalize`: `true`, `ir_normalize_by`: `"loudness"` |
| Low cut |  | `ir_low_cut_hz`: `0` |
| High cut |  | `ir_high_cut_hz`: `0` |

### Audio page

| Setting | Command line | Saved as |
|---|---|---|
| Device | `--device` | `device`: `"hw:0,0"` |
| Period | `--period` | `period`: `128` |
| Periods, Buffer | `--periods`, `--buffer` | `buffer`: `256` |
| Channel | `--input-channel` | `input_channel`: `0` |
| Transfer | `--transfer` | `transfer`: `"rw"` |
| RT priority | `--rt-priority` | `rt_priority`: `70` |
| Real-time | `--no-rt` | `no_rt`: `false` |
| Hardening | `--hardening`, `--rt-hardening` | `hardening`: `"auto"`, `rt_hardening`: `false` |
| CPU sleep | `--cpu-sleep` | `cpu_sleep`: `"light"` |

### Model page

| Setting | Command line | Saved as |
|---|---|---|
| Choose | `--model` | `model`: `null`, `model_basename`: `null`, `model_hash`: `null`, `model_search_paths`: `[]` |

### Not in the interface

`--models-dir`, `--ir-dir`, `--rt-cpu`: they are not saved, so give them each time.

## Command line

What `nam-tui --help` lists. An option given on the command line applies to the
session only; only the device is saved.

```text
  --device <CARD>     Sound card: a name (U192k) or number (4), optionally with
                      a device (U192k,1), or a full hw: PCM (default: hw:0,0;
                      see --list-devices)
  --period N          Period in frames (default: 128, max 1024);
                      the buffer keeps its number of periods
  --buffer N          Buffer in frames (default: 256, 2-8 periods)
  --periods N         Shortcut: buffer = period x N (2-8)
  --rate N            Sample rate; only 48000 is supported
                      (models at other rates are resampled)
  --model PATH        Initial model (default: first model found)
  --models-dir DIR    Model directory (repeatable)
  --ir PATH           Initial cabinet IR; turns the cabinet on
  --ir-dir DIR        Cabinet IR directory (repeatable)
  --input-channel N   Captured input channel, 0-31 (default: 0)
  --interface-dbu DB  Your interface's input level at 0 dBFS, in dBu, for the
                      model's input calibration (-60 to 60, default: 12)
  --layers N          Play the first N layers of the model only, or all (the
                      default); also with --bench
  --transfer MODE     How blocks go to and from the card: rw (default) or
                      mmap; a card that refuses mmap gets rw
  --list-devices      List ALSA cards and hw: PCMs
  --check             Startup check (does not start the UI)
  --json              With --check, print the report as JSON on stdout
  --no-rt             Run without real-time scheduling (SCHED_FIFO)
  --rt-hardening      Real-time hardening through the engine: audio core
                      selection and pinning, PM QoS, transparent huge pages off
  --hardening MODE    When to apply it: auto (default: when a CPU is isolated
                      with isolcpus=), on (same as --rt-hardening) or off
  --cpu-sleep MODE    With hardening, how deep the CPUs may sleep between
                      blocks: none, light (default) or deep
  --rt-cpu N          Pin the audio thread to CPU N instead of letting the
                      engine choose one (not with --hardening off)
  --headless          Run the session without the interface; stop with Ctrl-C
  --duration N        With --headless, stop after N seconds (1-86400)
  --find-settings     Find the smallest period your card keeps, then offer to
                      save it (needs the card, 5 to 15 minutes)
  --measure-latency   Measure the latency from input 1 to output 1, with two
                      cables (needs the card, about a minute)
  --rt-priority N     SCHED_FIFO priority (1-99, default: 70)
  --metrics           Enable per-stage timers
  --metrics-json PATH Enable timers and write a JSON snapshot
                      (implies --metrics)
  --trace PATH        Record when each stage of each block ends, as TSV
  --trace-seconds N   How long --trace records (1-300, default: 10); at most
                      64 MiB of trace: longer is refused at small periods
  --trace-report PATH Print the summary of a --trace file
  --trace-export PATH Write a --trace file as Perfetto JSON to stdout
  --convert-namb PATH Write the .nam model PATH as a .namb file next to it
  --bench             Offline benchmark, no audio device needed
  --bench-json PATH   Write the benchmark result as JSON (implies --bench)
  --bench-cpu N       Run the benchmark on CPU N instead of the audio core
  --render-wav IN OUT Process the WAV file IN through the same chain as a
                      session and write OUT (32-bit float, mono); no audio
                      device needed
  --preset NAME       With --render-wav, start from a saved preset
  --raw-model-gains   With --render-wav, leave out the model's input
                      calibration and output normalization
  -h, --help          Show this help
  -V, --version       Show the version
```

## What nam-tui leaves out

What NeuralAmpModeler-rs 5.0.0 lets a program choose, and nam-tui does not offer.

| In NeuralAmpModeler-rs | Why not |
|---|---|
| `GateParams` | An older gate that also stops the model during silence, with its hold and its fade to set. The `ECO` gate of the DSP page does that job, with those of the engine. |
| `NamResampler::new_linear` | A linear-phase resampler, for models that do not run at 48 kHz. It adds more latency, and rings a little before each attack as well as after. |
| `ConvEngine`, `CabSimAdapter` | An IR engine for blocks of one fixed size. The adapter takes any size, and adds a block of latency. nam-tui runs its IRs in `LinearModel`, which adds none. |
| `LinearImplementation::Auto` | Splits an IR in two or three large parts. The cost of a long IR then falls on one block out of many; nam-tui uses parts of 128 samples. |
| `WeightsLayout` | Two other orders for the weights of a `.namb` file, each for one kind of model. The files that nam-tui writes keep the original order, which fits every model; we timed the others, and they load no faster. |
| `LoggerConfig` | The log of the engine. nam-tui reports its errors in its own messages; the rest of that log is not shown. |
| `ChannelMode::DualMono`, stereo IRs | A second model, or a second IR, for a right channel. nam-tui is mono for now: it builds one model, and refuses a stereo IR. |
| `PrewarmPolicy` | Whether a model is warmed up when it loads. nam-tui always does it, in small steps of its own, so that quitting never waits for it. |
| `update_weights`, `set_activation_modulation` | Change the weights or the modulation of an A2 model while it plays, for a program that computes them. nam-tui plays the model as it is in the file. |
| `avx512` | Kernels for recent CPUs, for research. The engine's author measured them slower than the AVX2 ones on every model it tried. If you build nam-tui yourself, a feature of the same name turns them on. |
| `fft-radix4-planner`, `heap-audit`, `testing`, `pinned`, `on-demand` | Tools for the development of the engine itself. |
