# Using nam-tui

[First start](#first-start) · [Settings](#settings) · [Interface](#interface) ·
[Model gains](#model-gains-and-interface-level) · [Real time](#real-time) ·
[Command-line options](#command-line-options) · [Good to know](#good-to-know)

The examples call `nam-tui`. From the extracted archive, use `./nam-tui`; after
a build from source, `./target/release/nam-tui`. You can also put it in your
`PATH`, for example with `install -Dm755 nam-tui ~/.local/bin/nam-tui`. Replace
`<CARD>` with your card's name. Words such as period, xrun or IR are explained
in the [glossary](glossary.md).

## First start

1. Plug in your interface and find its name (from the extracted archive, type
   `./nam-tui` instead of `nam-tui`, here and below). Card names are stable
   across reboots and replugging, unlike card numbers:

   ```sh
   nam-tui --list-devices
   ```

   `--device` takes a card name (`U192k` for a Behringer UMC202HD), a card
   number (`4`), either one followed by a device number (`U192k,1`), or a full
   ALSA name (`hw:CARD=U192k,DEV=0`). Prefer the name: numbers move when
   another audio device appears. The default, `hw:0,0`, is often the built-in
   sound card. Once a card has run, nam-tui remembers it as a full `hw:`
   string, so give the name and you only need `--device` the first time.

2. Check your system. The report tells you what stands between you and low
   latency, and what to do about it. Spoiler: usually the kernel.

   ```sh
   nam-tui --check --device <CARD> --rt-hardening
   ```

3. Start nam-tui:

   ```sh
   nam-tui --device <CARD> --rt-hardening
   ```

   nam-tui listens to channel 0, the first input of the interface. Channels
   count from 0: if your guitar is in the second input, choose 1 on the Audio
   page (`Channel`) and press `a`. If nam-tui says that this channel is invalid,
   start it with `--input-channel 1`. The header shows the channel in use
   (`ch0`, or `channel 0` in a small terminal).

4. Open a model: press `m`, then `Ctrl-O`, and pick a `.nam` or `.namb` file in
   any folder. For an IR, go to the Cabinet page, press `Enter` on the IR line,
   then `Ctrl-O`. nam-tui remembers both for the next start.

   nam-tui ships no models. Captures are shared on
   [TONE3000](https://www.tone3000.com), among others; check each one's license.
   They often come as `.zip` files: unzip them first.

   To have a collection listed as soon as you press `m`, keep it in
   `~/.local/share/nam/models`, and your IRs in `$XDG_DATA_HOME/nam/irs` (by
   default `~/.local/share/nam/irs`). To use other folders, give `--models-dir`
   and `--ir-dir`: they replace these ones, and can be repeated. Subfolders are
   searched too, but symbolic links inside these folders are ignored: give the
   real folder instead.

## Settings

Settings are saved in `~/.config/nam-tui/settings.json` and presets in
`~/.config/nam-tui/presets/` (or under `$XDG_CONFIG_HOME`). What you change in
the interface is saved when you quit (on the Audio page, press `a` first, or the
change is lost); options given on the command line apply to that session only,
except the device. To start again from the defaults, quit nam-tui, then delete
`settings.json`.

If the saved model or IR is missing at start-up (on a drive that is not mounted,
for example), nam-tui says so and starts with the first model of its folders, in
name order, and no IR. Your settings keep the missing file until you choose
another one.

A preset holds all these settings: the model, the IR, the sound settings, but
also the card, the period, the buffer and the real-time settings. Loading one
changes the sound at once; the card, the input channel, the latency and the
real-time settings wait until you press `a`. If the model file of a preset is
gone, nam-tui looks for one with the same name in the model folders; if there is
none, it says so and the current model keeps playing. If that model or the IR is
missing, the cabinet you hear stays when the preset would leave you with an amp
and no cabinet.

## Interface

Pages: **Amp**, **DSP**, **Cabinet**, **Audio**, **Model**, **Presets**,
**System**. See the [screenshots](../README.md#screenshots).

The header shows the model, the ALSA configuration and the counters that matter
while you play: `Lat` (estimated latency), `Xruns`, `Loads` and `Audio alloc`.
`Clip` is in the Signal panel on a wide terminal (100 × 28 or more) and in the
header below that size; under 78 columns, `Clip` and `Audio alloc` are left out.
The help (`?`) explains each pair of numbers.

| Key | Action |
|---|---|
| `Tab` / `Shift-Tab` | Next / previous page |
| `↑` `↓` | Select a control |
| `←` `→` | Adjust a value (with `Shift`: finer steps; on Period, jump to the smallest or largest period); on the IR line and on Choose, load the previous or next file |
| `Enter` | Run the selected action: open, load, remove or select |
| `a` | Apply audio settings (ALSA restarts; model and IR stay loaded) |
| `b` or `Space` | Toggle bypass |
| `m` | Choose a model |
| `Ctrl-O` | In the model or IR list: open a file from any folder |
| `s` | Save a preset (Presets page); an existing preset with the same name is replaced without asking |
| `r` or `F5` | Rescan the model directories; on the System page, `r` refreshes the report |
| `l` | Read the log |
| `?` | Help |
| `Esc` | Close a selector, the log or the help |
| `q` | Quit; in the help and the log, close them; in the model filter and the preset name, type a `q` |
| `Ctrl-C` | Quit |

In the model selector, type to filter the list; `Backspace` deletes a character,
`Delete` or `Ctrl-U` clears the filter, and `PageUp`, `PageDown`, `Home` and
`End` move through long lists.

`Ctrl-O` in the model list or the IR list opens a file browser: open a model or
an IR from any folder, without adding it to your folders. The IR list opens from
the Cabinet page: select the IR line and press `Enter`. In the browser, `Enter`
opens a folder or the file, `Backspace` goes up a folder, `.` shows or hides
hidden files and `Esc` goes back to the list. nam-tui remembers that file for
the next start, like one from the list.

To compare files without opening a list, press `←` or `→` on the IR line of the
Cabinet page, or on Choose on the Model page: nam-tui loads the previous or the
next file of the folder of the current one, in the order of the file browser,
and starts again at the other end. A file that does not load is reported, and
the next press goes past it. On the IR line, the arrows stay in one format:
`.wav`, or `.nam`.

The minimum terminal size is 60 × 18. Every state is also written as text, so
the interface works on the Linux console and with `NO_COLOR` set, with one
exception: below 78 columns the clip counters are left out, and a clip shows
only as a level of +0.0 dB or more.

### The Model page

The Model page shows what the file declares (name, author, gear, input and
output levels, loudness, validation ESR, training delay), what nam-tui read from
it, what was measured at load, and the calibration applied, in a Details panel
that scrolls. The model's cost is shown as a share of the audio block. When the
file declares nothing, the page says so instead of guessing.

A `.nam` file that does not declare its sample rate is played at 48 kHz, and the
page says `48000 Hz, assumed`. If the model was captured at another rate, its
tone is off, and only the person who made it can tell.

The model selector shows the declared metadata of the highlighted file before
you load it, when the terminal has room for it (from 39 rows). Text that comes
from a model file is cleaned before it is displayed, so a creative metadata
field cannot scramble your terminal.

### The sound settings

- **DSP page**: the [noise gate](#the-noise-gate); Standard or Fast activations
  (Standard uses the exact activation functions, Fast cheaper approximations);
  2× or 4× oversampling; and, for slimmable models, the quality: you set the
  ceiling, and adaptive compute can go lower when the CPU cannot keep up, unless
  you lock it.
- **Cabinet page**: a `.wav` impulse response, and what sets its level, with
  Normalize. `PEAK`, the default, brings the highest sample of the IR to 1, so
  two IRs can differ by several dB. `LOUDNESS` brings them much closer to
  each other, and to the amp without a cabinet: use it to compare IRs. It is
  often much quieter than `PEAK`: turn Output up. `OFF` keeps the level of the
  file, whatever its sample rate.
  A cabinet captured as a 48 kHz `.nam` or `.namb` file works too, always at the
  level of its file. It adds the CPU load of a second model, except a `Linear`
  one, which is an IR and costs no more. The IR list shows every `.nam` file of
  your IR folders, so keep your amps out of them.
- **Bypass** crossfades in 10 ms with a dry signal aligned on the processed one.

A change of model, IR, cabinet, oversampling or bypass is crossfaded or held, so
you can make it while you play.

## The noise gate

Gate, on the DSP page, takes the noise away when you do not play. It listens to
the guitar as it leaves the interface, so the Input gain and the model do not
move its threshold. Next to `ON`, the page says whether it is `OPEN` or
`CLOSED`.

The threshold matters more than anything else: too low, the noise stays; too
high, soft notes do not open the gate. `Enter` on Threshold sets it for you.
Plug the guitar in, set its volume as you play, put your hands on the strings,
press `Enter` and stay quiet for two seconds: both gates get a threshold just
above your noise. If a knock or a note that dies away gets in, nothing changes,
and nam-tui says so; a note held at the same level passes for noise. Do it again
when you change guitar, pickup or the gain of the interface.

Gate type chooses between two gates, each with its own threshold:

- `NAM-RS`, the gate of NeuralAmpModeler-rs, applied after the amp. (The name is
  only short for the engine: the `nam-rs` crate is another project.) It turns
  the sound down more and more as the guitar falls below the threshold. Soft on
  notes that die away, and nothing else to set.
- `NAM-TUI`, our own. It opens, waits and closes, quicker than the other when
  you stop, and everything can be set:

| Setting | What it does | From | To |
|---|---|---|---|
| Position | `BEFORE AMP`: the tone cleans up as the note fades. `AFTER AMP`: the note fades, its tone stays. | | |
| Hysteresis | How far below the threshold an open gate closes. More of it keeps long notes; less lets softer notes in. | 0 dB | 40 dB |
| Attack | Time to open. Long values swell like a volume pedal. | 0.1 ms | 500 ms |
| Hold | How long the guitar stays quiet before the gate closes. Below 10 ms, low notes can make it flutter. | 0 ms | 500 ms |
| Release | Time to fade to silence, or `AUTO` with `Enter`: fast when you stop, slow when a note rings. | 1 ms | 1000 ms |
| Auto max | The slowest fade `AUTO` may choose. | 50 ms | 1000 ms |
| Depth | What a closed gate leaves: `SILENCE`, or some of the noise, which hides the holes between phrases on a clean sound. | −80 dB | −6 dB |
| Detector low cut | The gate ignores what is below, like hum. The sound keeps it. | 40 Hz | 200 Hz |

In bypass you hear the guitar without the amp, and without a gate applied after
it. `BEFORE AMP` still gates it.

## Model gains and interface level

nam-tui applies two gains read from each model's metadata: an input gain
computed for the level your interface reaches at 0 dBFS (12 dBu unless you set
Interface level on the Amp page, or `--interface-dbu`), and an output gain.
Calibrate input, on the same page, turns the first one off, and Output mode
chooses the second one:

- `NORMALIZED`, the default: every model at a loudness of −18 dB.
- `CALIBRATED`: the level the captured gear put out, on the same scale as
  Interface level. Set that level first: if it is wrong, so is this one. It can
  be loud: turn your speakers down before you try it.
- `RAW`: the model's own level.

A mode that needs a level the file does not declare adds nothing, and its line
says so. The Model page shows what is applied; the Input and Output settings of
the Amp page come on top. On one collection of 136 recent `.nam` files, measured
in December 2026 (the files are not ours to share), the input gain at 12 dBu was
not zero for 83 of them and ranged from −7.0 to +4.5 dB; the output gain,
normalized, ranged from −9.8 to +18.3 dB. The input gain sits before the model,
so it changes how hard the model is driven: the sound, not only the volume.
Other NAM hosts may apply different gains, or none, so the same model can sound
different there.

Interface level, on the Amp page (or `--interface-dbu`), is the level in dBu
that your interface reaches at 0 dBFS, from −60 to 60. An interface's manual may
give it as the maximum input level, for one position of the gain knob: it
changes when you turn that knob. 12 dBu is the level nam-tui assumes by default.

Guitar peak, on the same page, is the loudest your guitar has been: in dBu for
the Interface level you set, in dBFS at the interface, before the gate and every
gain, then where the model gets it, after the calibration and Input. To measure
a guitar, press `Enter` on the line, play as loud as you ever do for a few
seconds, and read it:

- `CLIPS`: the interface itself saturates, which no setting of nam-tui can undo.
  Turn its gain down, and change Interface level to match.
- `OVER`: the model gets more than full scale, which it never heard when it was
  trained. Check Interface level, then lower Input.

## Real time

With the [permissions](install.md#real-time-permissions) in place, the audio
thread runs under SCHED_FIFO with its memory locked. Hardening, on the Audio
page, adds more through NeuralAmpModeler-rs: audio core selection and pinning,
PM QoS, transparent huge pages off. The page shows which of these steps the
session actually got.

- `AUTO`, the default of a new installation: on when the kernel keeps a CPU away
  from the rest of the system (`isolcpus=`), off otherwise. The line says which,
  and why. At startup, nam-tui only reads a few files of the kernel for this:
  nothing is tried or measured. If you come from an earlier version, your setting
  is still `ON` or `OFF`: choose `AUTO` once and press `a`.
- `ON` and `OFF` are always the same. `--rt-hardening` is `ON` for a session, and
  `--hardening` takes any of the three.

The audio thread takes an isolated CPU when there is one. Without any, the
engine picks a suitable core. `--rt-cpu N` chooses another, and turns `AUTO` on.
Where `taskset` or a service already limits nam-tui to some CPUs, nam-tui stays
on those.

CPU sleep, on the same page or with `--cpu-sleep`, is how deep the CPUs may sleep
between two blocks when hardening is on: `LIGHT` by default, `NONE` for no sleep
at all, `DEEP` to leave it to the system. [We measured all
three](results.md#how-deep-the-cpus-sleep). `NONE` heats a laptop for nothing.

Once the audio thread runs in real time, it does not allocate, lock, log or
touch the disk. If `SCHED_FIFO` is refused, the thread stays in normal
scheduling and logs it once. The `Audio alloc` counter in the header shows any
Rust allocation at run time, because nobody here takes a bot's word for it. How
this is checked, and what the checks cannot see: [How we know it
works](engineering.md).

Unless `--no-rt` is given, memory is locked when the memlock limit is unlimited.
With a lower limit, nam-tui does not lock it and says why in its log (`l`),
rather than risk a crash later.

To choose the period, and to see what your system does to the audio, see
[Measuring](measure.md).

## Command-line options

`nam-tui --help` lists them. [Every option](options.md) shows the same list, with
the settings of the interface and their names in `settings.json`.

`--check`, `--list-devices`, `--bench`, `--trace-report`, `--trace-export`,
`--render-wav`, `--headless`, `--find-settings` and `--measure-latency` exclude
each other. `--headless` runs the same session as the interface, with the same
options, and prints a summary when it stops; it does not save settings.
`--trace` cannot be combined with `--metrics`, `--metrics-json` or any of these
modes but `--headless`. `--rt-cpu` is refused with Hardening `OFF` and with
`--no-rt`. Options apply to the session only; only the device is saved. nam-tui
exits with 0 on success and 1 on an error or a failed check.

## Good to know

- If the card is unplugged during a session, nam-tui waits and resumes the same
  session when it comes back, with the same model and IR. A card that comes back
  held by another program (a sound server, for example) is waited for too. At
  start-up, nam-tui does not wait: if the card is missing, busy or refused,
  quit, fix the cause and start again.
- Only a card that really ran is saved. The card picker on the Audio page saves
  it by name, so plugging in another audio device does not send nam-tui to the
  wrong card.
- Two identical interfaces get names such as `U192k` and `U192k_1` in the
  order they are detected, so a saved name may point to the other unit after
  replugging.
- Some USB interfaces accept a period they cannot keep. A UMC202HD at 16 frames
  runs at three quarters of 48 kHz, with no xrun reported. nam-tui measures the
  rate it really gets and says so; use a larger period.
- With `NO_COLOR`, the selected row is shown in reverse video.
- Without a model loaded, the sound passes through, but the input meter and
  the input clip counter stay at zero.
- There is no silence detection: the model runs even when the gate is closed.
- The log (`l`) keeps the last 64 messages of the session, those of the
  start-up and of the audio engine included.
- On the Linux console, the kernel's built-in font lacks `—` and `…` and shows
  `?` instead; the usual console fonts (`console-setup`) have them.
