# Glossary

The words this documentation uses, in the sense it uses them.

**ALSA.** The sound layer of the Linux kernel. nam-tui talks to it directly,
through a hardware device (`hw:`), without JACK, PipeWire or PulseAudio.

**`hw:` device.** An ALSA name for one card and one device on it, such as
`hw:CARD=U192k,DEV=0`. `--device` also takes shorter forms; see
`--list-devices`.

**TUI.** Text user interface: a program drawn with characters in a terminal.

**NAM, model, capture.** Neural Amp Modeler trains a small neural network on
recordings of an amplifier or a pedal. The result, a `.nam` file, is a model,
also called a capture. nam-tui plays models; it does not train them.

**NeuralAmpModeler-rs, NAM-RS.** The engine: the library that reads a model and
plays it. `NAM-RS` is its short name on the screen, where room is scarce. It has
nothing to do with the `nam-rs` crate, another project.

**Full rig.** A model of an amplifier and its cabinet together. It needs no
IR.

**IR, cabinet.** An impulse response: a short WAV file that captures how a
speaker cabinet and its microphone color the sound. nam-tui's cabinet
applies it after the model.

**DI, reamping.** A DI track is a recording of the guitar alone, before any
amp. Reamping means playing a DI track through an amp, or here a model,
after the fact: see `--render-wav`.

**Frame.** One sample per channel at one instant. At 48 kHz, 48 frames last
1 ms.

**Period.** The number of frames the card hands over at a time. nam-tui
processes one block per period (`--period`, 128 frames by default).

**Buffer.** The frames ALSA holds between the card and nam-tui: a few
periods (`--buffer`, `--periods`). A larger buffer gives more room, and more
latency.

**Latency.** The time between a note played and the note heard. The period,
the buffer and the converters of the card add to it, and so do, in nam-tui,
the resampler, oversampling and the cabinet.

**Xrun.** The card ran out of samples to play, or had nowhere to put the
ones it recorded, because a block came too late: a click or a dropout.

**Real-time priority, memory locking.** A thread with real-time priority
runs before ordinary programs; locked memory cannot be swapped out. Both
help the audio thread stay on time. They need the
[real-time permissions](install.md#real-time-permissions).

**Preemption model.** How readily the kernel interrupts what it is doing for
a more urgent task. `--check` and the System page show yours; a fully
preemptible or real-time (PREEMPT_RT) kernel helps keep latency low.

**SCHED_FIFO.** The real-time scheduling policy nam-tui asks for its audio
thread: such a thread runs as soon as it is ready, before every ordinary
program, until it waits again.

**CPU isolation (`isolcpus`).** A boot parameter that keeps ordinary work off
some CPUs. Hardening, on `AUTO`, notices them: the audio thread takes one and has
it to itself.

**Governor.** The kernel's policy for the CPU frequency. `performance` keeps it
high; `schedutil` lowers it when the CPU is idle, and raising it again takes
time; `powersave` does the same with some drivers and stays at the lowest
frequency with the others.

**C-states, PM QoS.** C-states are the CPU's sleep states: the deeper, the
longer it takes to wake up. A PM QoS request (`/dev/cpu_dma_latency`) asks the
kernel to keep wake-ups short for as long as it is held. CPU sleep, on the Audio
page, sets it.

**SMT.** Simultaneous multithreading, or Hyper-Threading: two logical CPUs share
one core, so a busy sibling can slow the audio thread down.

**Transparent huge pages.** Large memory pages the kernel builds in the
background; building them can pause a program at a bad moment.

**Clock source.** The counter the kernel reads to tell the time. On x86 it
should be the TSC: on HPET, reading the time costs about a microsecond, and
nam-tui's timings come out longer.

**Late cycle.** A wait for the card that gave up after 200 ms, because no
input arrived or there was no room to play: the card stalled, without an
xrun being reported.

**dBFS.** Decibels relative to full scale: 0 dBFS is the loudest level a
digital signal can carry, and every other level is negative.

**dBu.** A unit of analog voltage level. The dBu of an interface at
0 dBFS says which voltage its full digital scale stands for.

**Input calibration, output normalization.** Two gains that each model gets.
The first goes from your interface's level in dBu (12 dBu unless you set
Interface level on the Amp page) to the one the file declares. The second brings
the model to a loudness of −18 dB, measured by nam-tui or read in the file. Both
can be turned off on the Amp page.

**DC.** A constant offset of the signal, which has no sound of its own.

**Aliasing.** What distortion creates above the highest frequency the sample
rate can hold, and which folds back down as notes that are not in tune with
yours. High notes and high gain make the most of it.

**Oversampling.** Running the model on a signal at two or four times the sample
rate, to reduce aliasing. The tone stays the same. It takes two or four times the
CPU, and adds 0.25 or 0.375 ms.

**Slimmable model, quality.** Some models can run a smaller version of
themselves. The quality setting chooses how small, and adaptive compute can
lower it when the CPU cannot keep up.

**Noise gate.** Turns the sound down when the guitar falls below a threshold, to
cut hum and hiss between notes.

**Bypass.** Lets the dry guitar through, without the model and the cabinet,
delayed so that it stays in time.

**Preset.** A saved copy of all the settings (model, IR, gains, gate, card,
latency and the rest), made on the Presets page.
