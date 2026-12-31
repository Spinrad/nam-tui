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

   Nor does it ship IRs. If you have none, start with [those of Puke
   Amp](https://github.com/ElectricGuitarInnovationLab/Puke-Amp/tree/main/Models/IR):
   395 of them, by the RATLab, under
   [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/). Four cabinets
   (Mesa/Boogie, Orange, PRS and Sovtek), with several microphones and positions;
   nam-tui opens them all. The one our tests use is [an Orange 1x12 with a V30
   and an SM57](https://github.com/ElectricGuitarInnovationLab/Puke-Amp/blob/main/Models/IR/Orange%201x12/Orange_Celestion_V30_Shure_SM57_0_from_center_0_from_grill_LL.wav):
   that page has a button to download it.

   To have a collection listed as soon as you press `m`, keep it in
   `~/.local/share/nam/models`, and your IRs in `$XDG_DATA_HOME/nam/irs` (by
   default `~/.local/share/nam/irs`). To use other folders, give `--models-dir`
   and `--ir-dir`: they replace these ones, and can be repeated. Subfolders are
   searched too, but symbolic links inside these folders are ignored: give the
   real folder instead.

5. Set Interface level, on the Amp page, to the maximum input level of your
   interface: the amp then gets the guitar it expects. [Where to find that
   level, and what the pad does to it](#model-gains-and-interface-level).

## Settings

Settings are saved in `~/.config/nam-tui/settings.json` and presets in
`~/.config/nam-tui/presets/` (or under `$XDG_CONFIG_HOME`). What you change in
the interface is saved when you quit, or when its window closes (on the Audio
page, press `a` first, or the change is lost); options given on the command line
apply to that session only, except the device. To start again from the defaults,
quit nam-tui, then delete `settings.json`.

If nam-tui cannot read `settings.json`, after a mistake in it or because a later
version wrote it, it says so and starts from the defaults. Your file is not
lost: when you quit, it becomes `settings.json.bad`, next to the new one.

If the saved model or IR is missing at start-up (on a drive that is not mounted,
for example), nam-tui says so and starts with the first model of its folders, in
name order, and no IR. Your settings keep the missing file until you choose
another one. A model or an IR that only moved is found again, as long as it is
in your folders, those of `--models-dir` and `--ir-dir` included: nam-tui
recognizes the file by its content, and says so. An IR may even have a new name;
a model must keep its own, and another one under that name is not taken for it.
If the settings do not hold the content, as for an IR before 0.4.0-dev.4,
nam-tui goes by the name, if only one file has it.

A preset holds all these settings: the model, the IR, the sound settings, but
also the card, the period, the buffer and the real-time settings. Only Interface
level, DC filter and Limiter stay as you set them: they go with what you plug
nam-tui into, not with a sound. Loading a preset changes the sound at once; the
card, the input channel, the latency and the real-time settings wait until you
press `a`. If you ask for another model or preset while a model loads, it loads
next; only the last one you asked for counts. A model or an IR that moved is
found again as at start-up; if the model is not, nam-tui says so and the current
one keeps playing. If that model or the IR is missing, the cabinet you hear
stays when the preset would leave you with an amp and no cabinet. A preset saved
before 0.4.0-dev.5 leaves Quality change, Warm-up and IR engine as you set them.

## Interface

Pages: **Amp**, **DSP**, **Cabinet**, **Audio**, **Model**, **Presets**,
**System**. See the [screenshots](../README.md#screenshots).

The header shows the model, the ALSA configuration and the counters that matter
while you play: `Lat` (estimated latency), `Xruns`, `Loads` and `Audio alloc`.
`Clip` is in the Signal panel on a wide terminal (100 × 28 or more) and in the
header below that size; under 78 columns, `Clip` and `Audio alloc` are left out.
The help (`?`) explains each pair of numbers.

On the Amp, DSP, Cabinet and Audio pages, the two lines under the settings say
what the selected one does, and its default: ours, then that of the engine
(`NAM-RS`) when it has the same setting. On a small terminal, the
settings take their room.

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
that scrolls. The model's cost is shown as a share of the audio block, next to
the memory it takes, with its copies when it is oversampled. When the file
declares nothing, the page says so instead of guessing.

A `.nam` file that does not declare its sample rate is played at 48 kHz, and the
page says `48000 Hz, assumed`. If the model was captured at another rate, its
tone is off, and only the person who made it can tell.

Save as .namb writes the playing model next to its file, in the binary format of
the engine, with the same sound to the bit. A standard model from before A2 gets
seven times smaller. Most A2 files hardly change: they hold several sizes of the
model, and the format keeps the weights of those as text. The `.nam` file stays,
and nothing is ever replaced. `nam-tui --convert-namb amp.nam` does it without
the interface. With `--namb-layout`, it writes the weights in one of the two
other orders of the format: `lstm`, for an LSTM model, or `wavenet`, for a standard
model from before A2. The sound is the same to the bit, checked before the file
is written, and we measured no faster load; a model of another kind is refused.
Other programs may not read `.namb` files, so keep the originals.

The model selector shows the declared metadata of the highlighted file before
you load it, when the terminal has room for it (from 39 rows). Text that comes
from a model file is cleaned before it is displayed, so a creative metadata
field cannot scramble your terminal.

### The sound settings

- **DSP page**: the [noise gate](#the-noise-gate); Standard or Fast activations
  (Standard uses the exact activation functions, Fast cheaper approximations);
  2× or 4× [oversampling](glossary.md), which makes high notes cleaner under
  heavy distortion, for two or four times the CPU; the
  [resampler](#the-resampler) of the models that need one; and, for slimmable models,
  the quality: you set the ceiling, and adaptive compute can go lower when the
  CPU cannot keep up, unless you lock it. Below them come
  [Quality change](#quality-change), [Warm-up](#warm-up), [Layers](#layers), and
  the [DC filter and the limiter](#dc-filter-and-limiter).
- **Cabinet page**: a `.wav` impulse response, and
  [what sets its level](#the-level-of-an-ir), with Normalize,
  [its cuts](#the-cuts-of-an-ir), and [what runs it](#the-engine-of-an-ir).
  A cabinet captured as a 48 kHz `.nam` or `.namb` file works too, always at the
  level of its file. It adds the CPU load of a second model, except a `Linear`
  one, which is an IR and costs no more. The IR list shows every `.nam` file of
  your IR folders, so keep your amps out of them.
- **Bypass** crossfades in 10 ms with a dry signal aligned on the processed one.

A change of model, IR, cabinet, oversampling or bypass is crossfaded, so you can
make it while you play.

### The level of an IR

Not all IRs are recorded at the same level. Normalize, on the Cabinet page,
chooses what to do about it, for `.wav` files:

- `LOUDNESS (NAM-TUI)`, the default of a new installation: the amp is about as
  loud with a cabinet as without, whatever the IR. It only listens where a guitar
  plays, from 80 Hz to 5 kHz.
- `LOUDNESS (NAM-RS)`: that of the engine, over the whole range, as the ear
  weighs it.
- `RMS`: the energy of the IR, without any weighting.
- `PEAK`: the highest sample of the IR at 1. The sound is often so loud that it
  clips.
- `LEGACY (-18 dB)`: the level of the file, 18 dB lower.
- `OFF`: the level of the file.

None of them depends on the sample rate of the file. Settings and presets saved
before 0.4.0-dev.4 keep `PEAK`, unless you chose something else.

### The cuts of an IR

Low cut and High cut, on the Cabinet page, take away the boom under the guitar
and the fizz above it. They work on a `.wav` IR: nam-tui filters it once, when it
loads, so they cost next to nothing while you play, and add no latency. Low cut
goes from 20 to 500 Hz, High cut from 1 to 20 kHz, and the sound falls by 12 dB
per octave past them. With `Shift`, the arrows move by 1 and by 100 Hz; `Enter`
turns a cut off. A cut only takes away: Normalize sets the level before it. They
are part of a preset, and stay when you change the IR.

### The engine of an IR

IR engine, on the Cabinet page, chooses how a `.wav` IR is computed. The sound is
the same with all of them: only the CPU and the latency change. They all come
from NeuralAmpModeler-rs.

- `NAM-TUI`, the default: the first 128 samples of the IR are computed one by one,
  the rest in parts of 128. That split is ours. It adds no latency, and costs
  little, even with a long IR.
- `AUTO (NAM-RS)`: the split that the engine chooses by itself, in two
  to four large parts. It adds no latency either. With a long IR, it takes more CPU than
  ours, and one block now and then takes much more than the others.
- `DIRECT (NAM-RS)`: no parts at all. No latency, and the same work in every
  block, but that work grows with the length of the IR.
- `BLOCKS OF 32`, `64`, `128` or `256 (NAM-RS)`: the whole IR in parts of that
  many samples. The sound comes out that much later: 0.7 ms for 32, 5.3 ms for
  256. The larger the block, the less CPU it takes on average, but blocks larger
  than your period put all their work in one period out of several. The bypass and
  `Lat` follow.

### The resampler

nam-tui runs at 48 kHz. A model captured at another rate runs at its own, with a
conversion on the way in and another on the way out. Resampler, on the DSP page,
chooses the filter that does it; for a model at 48 kHz, it changes nothing.

- `MINIMUM PHASE`, the default, comes out as early as it can: 7 samples later for
  a model at 44.1 kHz, 0.15 ms. It moves the highest frequencies a little against
  the others.
- `LINEAR PHASE` delays every frequency by the same time, at a price: 67 samples
  for the same model, 1.4 ms, and a very short ringing before each attack as well
  as after it. The engine's documentation meant it for recordings more than for
  playing: `--render-wav` uses it too, from the settings or the preset.

The bypass and `Lat` follow. A change loads the model again, with a crossfade.

### Quality change

Most A2 files hold several sizes of the same amp, and Quality chooses between
them. Quality change, on the DSP page, says how to go from one to another, for
you and for adaptive quality:

- `RELOAD`, the default: one second after the last change, nam-tui loads the
  model again at its new size, away from the audio, then fades to it in 10 ms.
- `LIVE`: at once. The other size is already in memory: the engine gets it ready
  a little in each block, then fades to it in 32 ms. With an A2, all of it takes
  about a sixth of a second, and both sizes run until then. When the CPU cannot
  keep up, adaptive quality acts one second sooner, but starts by asking a little
  more of it: compare the two at your period.

A model made of a single network, cut to size by the engine, is always loaded
again. With `LIVE`, loading takes a little longer: nam-tui measures the cost of
every size, to show that of the one you hear. If you turn it on later, that cost
is missing until the next load.

### Warm-up

A model remembers what it just heard, over a tenth of a second or more. Before
you hear it, nam-tui lets it settle on silence: that is Warm-up, on by default.
When it is off, a model starts from an empty memory. It loads a little sooner,
which can help on a slow machine, but may start with a thump, even in silence: on
one of our test models, it is as loud as the interface can play. Turn your
speakers down before you try it. It applies to the next models that load, then to
their `LIVE` changes, and to `--render-wav`.

### Layers

A WaveNet model is a stack of layers: 23 in an A2. A standard model from before
has two stacks of 10. Layers, on the DSP page, plays the first ones of each stack
only: `5 of 10` is 10 layers out of 20. `ALL` is the default, and `Enter` goes
back to it.

It is no longer the sound of the capture, but another one. It is there to try
things, and to hear what a model is made of. It takes less CPU too: 10 layers of
our A2 test model take less than half of what its 23 do. `NORMALIZED (NAM-TUI)`
measures the loudness again, so the level stays about the same. The other models,
such as LSTM, play whole.

`--layers N` does the same on the command line, for a session, `--render-wav` or
`--bench`:

```sh
for n in 1 5 10 15 20 23; do
  nam-tui --render-wav guitar.wav layers-$n.wav --model amp.nam --layers $n
done
```

### DC filter and limiter

The last two lines of the DSP page are off by default, and most setups do not
need them. Loading a preset does not change them.

**DC filter** takes away a constant offset that some amp models leave on the
signal. You do not hear it, but it takes some room below 0 dBFS, and can make a
thump when it comes or goes. An IR removes it already, so the filter is for
playing without one. It costs next to nothing, and takes 0.02 dB off the low E
of a guitar.

**Limiter** decides what happens to a sound above 0 dBFS, which the interface
cannot play:

- `OFF`: the peaks are cut flat. It is harsh, and `Clip` counts them.
- `SOFT`: the peaks are still cut, from −1.5 dBFS, with as much distortion but
  less aliasing. It adds no latency.
- `TRUE PEAK`: the level goes down just before the peak, and comes back after
  it, so that nothing passes −0.5 dBFS. The sound stays clean, but it is less
  loud, and comes 1.5 ms later. `Lat` counts them.

The output meter and `Clip` read the level in front of the limiter, on purpose.
If `Clip` counts all the time, turn Output down: a limiter is there for the odd
peak.

## The noise gate

Gate, on the DSP page, takes the noise away when you do not play. It listens to
the guitar as it leaves the interface, so the Input gain and the model do not
move its threshold, unless you ask for it with Gate hears, below. Next to `ON`,
the page says whether it is `OPEN` or `CLOSED`.

The threshold matters more than anything else: too low, the noise stays; too
high, soft notes do not open the gate. `Enter` on Threshold sets it for you.
Plug the guitar in, set its volume as you play, put your hands on the strings,
press `Enter` and stay quiet for two seconds: every gate gets a threshold just
above your noise. If a knock or a note that dies away gets in, nothing changes,
and nam-tui says so; a note held at the same level passes for noise. Do it again
when you change guitar, pickup or the gain of the interface.

Gate type chooses between five gates, each with its own threshold. Four come
from NeuralAmpModeler-rs, and are applied after the amp:

- `NAM-RS (DEFAULT)`, the gate of a new installation. (The name is only short for
  [the engine](glossary.md); the `nam-rs` crate is another project.) It turns the sound down more and more as the guitar
  falls below the threshold. Soft on notes that die away.
- `EXPANDER (NAM-RS)` turns the noise down and never off, so the holes between
  phrases stay natural. Ratio, from 1.5 to 20, says by how much: at 2, what is
  20 dB below the threshold comes out 10 dB lower; at 4, 15 dB lower. It never
  takes more than the distance to the threshold.
- `ECO (NAM-RS)` cuts, and stops the amp model once the sound is off; the page
  then says `AMP STOPPED`. The CPU rests between songs: less heat, and less
  battery. The slowest block is the same while you play, so it does not let you
  choose a shorter period. It fades out in 12 ms, 45 ms after the guitar falls
  6 dB below the threshold.
- `CLASSIC (NAM-RS)` is the engine's first gate. It cuts and stops the amp model
  like `ECO`, with its times to set. Hysteresis, from 0 to 40 dB, is how far below
  the threshold the guitar falls before it closes; Hold, from 0 to 500 ms, how
  long it then waits; Fade, from 1 to 500 ms, how long it takes to open and to
  close. At first they are those of the engine: 10 dB, 43 ms and 5 ms.

`ECO` and `CLASSIC` look at the level of a whole period, so they act at the start
of one.

For these four, Gate hears says what the threshold is compared with. `GUITAR`
is the sound of the interface; with `GUITAR + INPUT`, it comes after the Input
gain: 6 dB more there, and the gate opens for notes 6 dB softer.

The noise left in one second of silence, on our guitar recording with some hiss
and hum added, through an A2 amp and a cabinet, each threshold set for that
noise:

| Gate | Noise |
|---|---|
| `NAM-RS` | 56 dB lower |
| `EXPANDER`, at 2 | 9 dB lower |
| `EXPANDER`, at 10 | 17 dB lower |
| `ECO` | none |
| `NAM-TUI`, before the amp | 78 dB lower: that of the amp itself |

`NAM-TUI` is our own. It opens, waits and closes, quicker than `NAM-RS` when you
stop, and everything can be set:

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

nam-tui applies two gains to each model: an input gain, from the level the file
declares and the one your interface reaches at 0 dBFS (12 dBu unless you set
Interface level on the Amp page, or `--interface-dbu`), and an output gain.
Calibrate input, on the same page, turns the first one off, and Output mode
chooses the second one:

- `NORMALIZED (NAM-TUI)`, the default of a new installation: every model at the
  same loudness, −18 dB, which nam-tui measures when the model loads.
- `NORMALIZED (NAM-RS)`: the same, with the loudness written in the file. It is
  `NORMALIZED` in earlier versions, and settings and presets saved with it keep
  it.
- `CALIBRATED`: the level the captured gear put out, on the same scale as
  Interface level. Set that level first: if it is wrong, so is this one. It can
  be loud: turn your speakers down before you try it.
- `RAW`: the model's own level.

A figure in a file is only as good as the way it was computed, and the NAM
trainer changed its calculation in October 2026. Ours is the current one, done
on every model, old or new. We played our guitar recording through the 29 amps
of [Puke Amp](https://github.com/ElectricGuitarInnovationLab/Puke-Amp): they came
out up to 20 dB apart with the figures of the files, and 4 dB with ours. The
measurement plays a noise that goes from soft to hard, behind the same input
gain as your guitar. It takes a fraction of a second, and nam-tui remembers it
until you quit. A capture with a gate, very quiet on soft notes, gets less gain
than it seems to need, so that it does not become far too loud.

A mode that needs a level the file does not declare adds nothing, and its line
says so. The Model page shows what is applied; the Input and Output settings of
the Amp page come on top. On one collection of 136 recent `.nam` files, measured
in December 2026 (the files are not ours to share), the input gain at 12 dBu was
not zero for 83 of them and ranged from −7.0 to +4.5 dB; the output gain, with
the loudness of the file, ranged from −9.8 to +18.3 dB. The input gain sits
before the model, so it changes how hard the model is driven: the sound, not
only the volume. Other NAM hosts may apply different gains, or none, so the same
model can sound different there.

Interface level, on the Amp page (or `--interface-dbu`), is the level in dBu
that your interface reaches at 0 dBFS, from −60 to 60. nam-tui assumes 12 dBu
until you set yours. Look for the maximum input level in the manual of your
interface: it is usually given with the gain knob at its minimum. Three things
on the front panel change it, and nam-tui sees none of them:

- **The input**, `INST` (or Hi-Z) or `LINE`: each has its own figure. A guitar
  goes into `INST`.
- **The gain knob**: every dB you turn it up takes one off the level. The knob
  rarely shows dB, so the minimum is the only place where you know the level.
- **The pad**: add what it takes away. With a 20 dB pad, −3 dBu becomes 17 dBu.

For example, Behringer gives −3 dBu for the instrument input of the UMC202HD,
and +20 dBu for the line input. Left at 12 dBu, a model that declares its input
level would get 15 dB too much from that instrument input. −3 dBu is also low
for strong pickups: if Guitar peak, below, says `CLIPS` with the gain at its
minimum, press the pad.

Guitar peak, on the same page, is the loudest your guitar has been: in dBu for
the Interface level you set, in dBFS at the interface, before the gate and every
gain, then where the model gets it, after the calibration and Input. To measure
a guitar, press `Enter` on the line, play as loud as you ever do for a few
seconds, and read it:

- `CLIPS`: the interface itself saturates, which no setting of nam-tui can undo.
  Turn its gain down or press its pad, and change Interface level to match.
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
`--render-wav`, `--convert-namb`, `--headless`, `--find-settings` and
`--measure-latency` exclude each other. `--headless` runs the same session as the interface, with the same
options, and prints a summary when it stops; it does not save settings.
`--trace` cannot be combined with `--metrics`, `--metrics-json` or any of these
modes but `--headless`. `--rt-cpu` is refused with Hardening `OFF` and with
`--no-rt`. Options apply to the session only; only the device is saved. nam-tui
exits with 0 on success and 1 on an error or a failed check.

`--engine-log LEVEL` shows what NeuralAmpModeler-rs itself reports: how it reads a
model or an IR, what it builds, what it obtains from the kernel. The levels are
`error`, `warn`, `info` and `debug`, each with those before it. The lines start
with `NAM-RS`. They go to the log of the interface (`l`), and to stderr in the
other modes. The audio thread never writes any while it processes the sound.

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
- The amp model runs even in silence, except with the `ECO` and `CLASSIC` gates.
- The log (`l`) keeps the last 64 messages of the session, those of the
  start-up and of the audio engine included, or 512 with `--engine-log`.
- On the Linux console, the kernel's built-in font lacks `—` and `…` and shows
  `?` instead; the usual console fonts (`console-setup`) have them.
