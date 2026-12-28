//! Block-stage tracing.
//!
//! A block is a sequence of stages; each [`Stage`] event marks the end of one.
//! The duration of a stage runs from the previous event to its own, and the
//! previous event of a block's first stage is the end of the block before it.
//!
//! The [`Tracer`] methods read the clock themselves: a caller that passed a
//! timestamp would pay for it even with [`NoTrace`].

use std::collections::HashSet;
use std::fmt;
use std::path::Path;
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;

use crate::text::clean_text;

/// Clock reads per block made by [`StageStats`], for the four intervals it
/// measures: `Read`, `Input`, `Fade`, `Cab` and `Out`.
pub const STAGE_STATS_CLOCK_READS: u32 = 5;

/// One stage of the audio block.  The discriminants are the wire order and the
/// names are stable; `name` is the only text form.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// End of the capture wait (`wait_capture`).
    Wait,
    /// End of the capture read, backlog discarding included.
    Read,
    /// End of mono conversion, FTZ, oversampling state, gate, input gain and
    /// peak.
    Input,
    /// End of `render_model`.
    Model,
    /// End of the model fade, output gain and oversampling envelope.
    Fade,
    /// End of `CabSlot::process`.
    Cab,
    /// End of the real-time status check, bypass mix and output peak.
    Mix,
    /// End of `mono_to_playback`.
    Out,
    /// End of the playback wait.
    WaitOut,
    /// End of the playback write.
    Write,
    /// End of `record_cycle` and the end-of-block telemetry.
    End,
}

/// Every stage, in wire order.
pub const STAGES: [Stage; 11] = [
    Stage::Wait,
    Stage::Read,
    Stage::Input,
    Stage::Model,
    Stage::Fade,
    Stage::Cab,
    Stage::Mix,
    Stage::Out,
    Stage::WaitOut,
    Stage::Write,
    Stage::End,
];

impl Stage {
    /// The stage with this discriminant.
    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Wait),
            1 => Some(Self::Read),
            2 => Some(Self::Input),
            3 => Some(Self::Model),
            4 => Some(Self::Fade),
            5 => Some(Self::Cab),
            6 => Some(Self::Mix),
            7 => Some(Self::Out),
            8 => Some(Self::WaitOut),
            9 => Some(Self::Write),
            10 => Some(Self::End),
            _ => None,
        }
    }

    /// The lowercase name, with `_` as the separator.
    pub fn name(self) -> &'static str {
        match self {
            Self::Wait => "wait",
            Self::Read => "read",
            Self::Input => "input",
            Self::Model => "model",
            Self::Fade => "fade",
            Self::Cab => "cab",
            Self::Mix => "mix",
            Self::Out => "out",
            Self::WaitOut => "wait_out",
            Self::Write => "write",
            Self::End => "end",
        }
    }

    /// The stage with this name, as written in a trace file.
    pub fn from_name(name: &str) -> Option<Self> {
        STAGES.iter().copied().find(|stage| stage.name() == name)
    }
}

/// Receives the end of each [`Stage`].
pub trait Tracer {
    /// Marks the end of `stage`. Implementations read the clock themselves:
    /// a caller that passed a timestamp would pay for it even with NoTrace.
    fn mark(&mut self, stage: Stage);

    /// Marks the end of the capture wait, with the frames the device reported
    /// available. The loop already has that number; nothing is computed for it.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mark_wait(&mut self, _available_frames: u32) {
        self.mark(Stage::Wait);
    }

    /// Starts a new audio session (start or reconfiguration), like
    /// `reset_session` does for the shared telemetry.
    fn reset(&mut self);
}

/// A tracer that does nothing, and costs nothing.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoTrace;

impl Tracer for NoTrace {
    #[inline(always)]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mark(&mut self, _stage: Stage) {}

    #[inline(always)]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn reset(&mut self) {}
}

/// A monotonic clock in nanoseconds.
pub trait Clock {
    fn now_ns(&mut self) -> u64;
}

/// `CLOCK_MONOTONIC`, the clock bpftrace reports, in nanoseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct MonotonicClock;

impl Clock for MonotonicClock {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn now_ns(&mut self) -> u64 {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `now` is a live, properly aligned `timespec` owned by this
        // frame, and CLOCK_MONOTONIC is a valid clock id; the call only writes
        // through that pointer.
        let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
        debug_assert_eq!(result, 0, "clock_gettime(CLOCK_MONOTONIC) failed");
        timespec_to_ns(now.tv_sec, now.tv_nsec)
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn timespec_to_ns(sec: i64, nsec: i64) -> u64 {
    sec as u64 * 1_000_000_000 + nsec as u64
}

/// A clock that returns literal values in order, and counts its reads.
#[cfg(test)]
pub struct FakeClock {
    values: Vec<u64>,
    index: usize,
    reads: u32,
}

#[cfg(test)]
impl FakeClock {
    /// Builds a clock from the values returned by successive reads.
    pub fn new(values: &[u64]) -> Self {
        Self {
            values: values.to_vec(),
            index: 0,
            reads: 0,
        }
    }

    /// Number of reads since construction.
    pub fn reads(&self) -> u32 {
        self.reads
    }
}

#[cfg(test)]
impl Clock for FakeClock {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn now_ns(&mut self) -> u64 {
        self.reads += 1;
        let value = *self
            .values
            .get(self.index)
            .expect("FakeClock read too many");
        self.index += 1;
        value
    }
}

/// The sum, count and maximum of one measured interval.
#[derive(Clone, Copy, Debug, Default)]
pub struct Interval {
    sum_ns: u64,
    count: u32,
    max_ns: u64,
}

impl Interval {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn record(&mut self, ns: u64) {
        self.sum_ns += ns;
        self.count += 1;
        self.max_ns = self.max_ns.max(ns);
    }

    /// Total of the interval over the session, in nanoseconds.
    pub fn sum_ns(&self) -> u64 {
        self.sum_ns
    }

    /// Number of blocks recorded.
    pub fn count(&self) -> u32 {
        self.count
    }

    /// Largest value recorded, in nanoseconds.
    pub fn max_ns(&self) -> u64 {
        self.max_ns
    }

    /// Mean value, in nanoseconds; zero before the first block.
    pub fn average_ns(&self) -> f64 {
        if self.count == 0 {
            0.0
        } else {
            self.sum_ns as f64 / f64::from(self.count)
        }
    }
}

/// The `--metrics` tracer: the sum, count and maximum of four intervals.
///
/// The `match` on `stage` is constant at each call site after inlining, so
/// only the events it needs reach the clock.  Plain fields, no atomics: one
/// thread writes them, and the main thread reads them after the join.
///
/// A stage interval starts at the end of the previous stage.  After `reset`
/// that start is unknown until the next event, so an interval whose start is
/// unknown is not recorded: it would otherwise be measured from zero, that is
/// from the boot of the machine.
pub struct StageStats<C: Clock> {
    clock: C,
    read_ns: Option<u64>,
    input_ns: Option<u64>,
    fade_ns: Option<u64>,
    cab_ns: Option<u64>,
    input: Interval,
    inference: Interval,
    cabinet: Interval,
    output: Interval,
}

impl<C: Clock> StageStats<C> {
    /// Builds an empty accumulator.
    pub fn new(clock: C) -> Self {
        Self {
            clock,
            read_ns: None,
            input_ns: None,
            fade_ns: None,
            cab_ns: None,
            input: Interval::default(),
            inference: Interval::default(),
            cabinet: Interval::default(),
            output: Interval::default(),
        }
    }

    /// The input stage: mono conversion, FTZ, oversampling state, gate, input
    /// gain and peak, from the end of the capture read.
    pub fn input(&self) -> &Interval {
        &self.input
    }

    /// The inference stage: model rendering, from the end of the input stage.
    pub fn inference(&self) -> &Interval {
        &self.inference
    }

    /// The cabinet stage, from the end of the model fade.
    pub fn cabinet(&self) -> &Interval {
        &self.cabinet
    }

    /// The output stage: real-time status, bypass mix, output peak and playback
    /// conversion, from the end of the cabinet.
    pub fn output(&self) -> &Interval {
        &self.output
    }

    /// The clock this accumulator reads.
    pub fn clock(&self) -> &C {
        &self.clock
    }
}

impl<C: Clock> Tracer for StageStats<C> {
    #[inline]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mark(&mut self, stage: Stage) {
        match stage {
            Stage::Read => self.read_ns = Some(self.clock.now_ns()),
            Stage::Input => {
                let now = self.clock.now_ns();
                if let Some(start) = self.read_ns {
                    self.input.record(now - start);
                }
                self.input_ns = Some(now);
            }
            Stage::Fade => {
                let now = self.clock.now_ns();
                if let Some(start) = self.input_ns {
                    self.inference.record(now - start);
                }
                self.fade_ns = Some(now);
            }
            Stage::Cab => {
                let now = self.clock.now_ns();
                if let Some(start) = self.fade_ns {
                    self.cabinet.record(now - start);
                }
                self.cab_ns = Some(now);
            }
            Stage::Out => {
                let now = self.clock.now_ns();
                if let Some(start) = self.cab_ns {
                    self.output.record(now - start);
                }
            }
            Stage::Wait
            | Stage::Model
            | Stage::Mix
            | Stage::WaitOut
            | Stage::Write
            | Stage::End => {}
        }
    }

    #[inline]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn reset(&mut self) {
        self.read_ns = None;
        self.input_ns = None;
        self.fade_ns = None;
        self.cab_ns = None;
        self.input = Interval::default();
        self.inference = Interval::default();
        self.cabinet = Interval::default();
        self.output = Interval::default();
    }
}

/// Why a [`RingTrace`] stopped recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// Every slot of the ring has been written.
    Full,
    /// The audio session restarted after at least one block.
    Restart,
    /// The session ended before the ring filled.
    End,
}

impl StopReason {
    /// The value of the `stop=` header field.
    fn slug(self) -> &'static str {
        match self {
            Self::Full => "full",
            Self::Restart => "restart",
            Self::End => "end",
        }
    }

    /// The summary sentence.
    fn message(self) -> &'static str {
        match self {
            Self::Full => "stopped when full",
            Self::Restart => "stopped by an audio restart",
            Self::End => "ended with the session",
        }
    }
}

/// What a [`RingTrace`] publishes to the interface, once per change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum TraceState {
    /// No `--trace`, or nothing recorded yet.
    Off = 0,
    /// At least one block is recorded.
    Recording = 1,
    /// The ring is full and stopped.
    Full = 2,
    /// An audio restart stopped the capture.
    Restarted = 3,
}

impl TraceState {
    /// The state with this discriminant.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Recording,
            2 => Self::Full,
            3 => Self::Restarted,
            _ => Self::Off,
        }
    }
}

/// The shared cell a [`RingTrace`] writes its state to.  The audio thread
/// stores into it, the interface loads from it, and it never allocates, locks
/// or reads the clock.  A store happens on a state change only, never per
/// block.
pub struct TraceStateCell {
    state: AtomicU8,
    #[cfg(test)]
    writes: AtomicUsize,
}

impl TraceStateCell {
    pub fn new() -> Self {
        Self {
            state: AtomicU8::new(TraceState::Off as u8),
            #[cfg(test)]
            writes: AtomicUsize::new(0),
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn get(&self) -> TraceState {
        TraceState::from_u8(self.state.load(Ordering::Acquire))
    }

    /// Stores `state`, unless it is already the published one.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn set(&self, state: TraceState) {
        if self.get() == state {
            return;
        }
        self.state.store(state as u8, Ordering::Release);
        #[cfg(test)]
        self.writes.fetch_add(1, Ordering::Relaxed);
    }

    /// Number of stores since construction.
    #[cfg(test)]
    pub fn writes(&self) -> usize {
        self.writes.load(Ordering::Relaxed)
    }
}

impl Default for TraceStateCell {
    fn default() -> Self {
        Self::new()
    }
}

/// One recorded stage end.  The layout is part of the trace model: 16 bytes
/// with 8-byte alignment, so a ring stays dense.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Slot {
    /// `CLOCK_MONOTONIC` nanoseconds.
    pub t_ns: u64,
    /// Block number, from 1, incremented at each `Wait`.
    pub block: u32,
    /// Frames the device reported available; meaningful on `wait` only.
    pub frames: u16,
    /// The [`Stage`] discriminant.
    pub stage: u8,
    /// Padding, named so the layout is explicit; always zero.
    pub padding: u8,
}

impl Slot {
    /// The pattern every slot is filled with before the audio thread starts:
    /// `u64::MAX` is not a valid `CLOCK_MONOTONIC` reading and it is not zero,
    /// so the pages really are written.
    const EMPTY: Self = Self {
        t_ns: u64::MAX,
        block: 0,
        frames: 0,
        stage: 0,
        padding: 0,
    };
}

/// Slots per block: one per [`Stage`].
pub const SLOTS_PER_BLOCK: usize = 11;
/// Bytes per [`Slot`], the unit of the trace limit.
pub const SLOT_BYTES: u64 = 16;
/// A trace may not reserve more than 64 MiB of slots.
pub const TRACE_LIMIT_BYTES: u64 = 64 * 1024 * 1024;

/// The blocks, slots and bytes of a trace of a given duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceCapacity {
    /// Whole blocks, `ceil(seconds × rate / period)`.
    pub blocks: u64,
    /// Blocks times eleven slots per block.
    pub slots: u64,
    /// Slots times sixteen bytes per slot.
    pub bytes: u64,
}

/// `ceil(seconds × rate / period)` blocks of eleven 16-byte slots, with the
/// period and rate asked for in the configuration.
pub fn trace_capacity(seconds: u32, rate: u32, period: u32) -> TraceCapacity {
    // The CLI refuses a period below 8 before this is called; the guard keeps
    // this pure function total for every caller.
    let period = u64::from(period.max(1));
    let blocks = (u64::from(seconds) * u64::from(rate)).div_ceil(period);
    let slots = blocks * SLOTS_PER_BLOCK as u64;
    TraceCapacity {
        blocks,
        slots,
        bytes: slots * SLOT_BYTES,
    }
}

/// The session values a trace file records in its header.  The optional
/// fields are the ones a trace may omit; the parser fills them in when the
/// file has them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceHeader {
    /// The nam-tui version that wrote the file.
    pub version: Option<String>,
    /// The requested card, in its full `hw:` form.
    pub device: Option<String>,
    /// The requested rate.
    pub rate: u32,
    /// The requested period.
    pub period: u32,
    /// The requested number of periods.
    pub periods: Option<u32>,
    /// How blocks moved: `RW`, `MMAP`, or one each way.
    pub transfer: Option<String>,
    /// The process ID of nam-tui.
    pub pid: u32,
    /// The kernel thread ID of the audio thread, as `--metrics-json` reports.
    pub tid: i64,
    /// The kernel release, as the System page reports it.
    pub kernel: Option<String>,
    /// The kernel's current clock source, when it could be read.
    pub clock_source: Option<String>,
    /// Complete blocks, as the writer counted them.
    pub blocks: Option<u32>,
    /// Why recording stopped.
    pub stop: StopReason,
}

/// One line of a trace, independent of where it came from: the ring handed
/// back after a session, or a TSV file read again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceRow {
    /// Block number, from 1, incremented at each `Wait`.
    pub block: u32,
    /// The stage whose end this row records.
    pub stage: Stage,
    /// `CLOCK_MONOTONIC` nanoseconds.
    pub t_ns: u64,
    /// Frames the device reported available; meaningful on `wait` only.
    pub frames: Option<u16>,
}

/// The nearest-rank quantile of a sorted slice: the value at
/// `ceil(q × n) − 1`, from 0 for an empty slice.
fn nearest_rank(sorted: &[u64], q: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (q * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted.get(index).copied().unwrap_or(0)
}

/// The `--trace` tracer: every stage end is one slot of a ring reserved
/// before the audio thread starts.
///
/// The clock is read once per mark until the ring is full; after that, marks
/// only test the stop flag.  A `reset` after the first block stops the capture
/// with `Restart` and keeps what was recorded.  The main thread reads the
/// slots after the join.  The state goes to `state`, once per change and
/// never per block.
pub struct RingTrace<C: Clock> {
    clock: C,
    slots: Vec<Slot>,
    written: usize,
    block: u32,
    stop: Option<StopReason>,
    state: Arc<TraceStateCell>,
}

impl<C: Clock> RingTrace<C> {
    /// Reserves `blocks` blocks of slots and writes every slot with the empty
    /// marker, so the pages are mapped before the audio thread runs.  This
    /// runs on the main thread, before the audio thread starts.
    pub fn new(clock: C, blocks: u32, state: Arc<TraceStateCell>) -> Self {
        let capacity = blocks as usize * SLOTS_PER_BLOCK;
        Self {
            clock,
            slots: vec![Slot::EMPTY; capacity],
            written: 0,
            block: 0,
            stop: None,
            state,
        }
    }

    /// Slots written so far.
    pub fn written(&self) -> usize {
        self.written
    }

    /// Slots reserved, written or not.
    pub fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Number of complete blocks, that is blocks whose `End` was recorded.
    pub fn blocks(&self) -> u32 {
        self.recorded()
            .iter()
            .filter(|slot| slot.stage == Stage::End as u8)
            .count() as u32
    }

    /// Why recording stopped; `End` when the session simply ended.
    pub fn stop_reason(&self) -> StopReason {
        self.stop.unwrap_or(StopReason::End)
    }

    /// The slots written, in order.
    pub fn recorded(&self) -> &[Slot] {
        self.slots.get(..self.written).unwrap_or(&[])
    }

    /// The clock this trace reads.
    pub fn clock(&self) -> &C {
        &self.clock
    }

    /// The rows of this trace, and the header that describes them.  This is
    /// the one place that reads the slots; the summary and the TSV start here.
    pub fn rows(&self, mut header: TraceHeader) -> (TraceHeader, Vec<TraceRow>) {
        header.blocks = Some(self.blocks());
        header.stop = self.stop_reason();
        if header.stop == StopReason::Restart {
            // Read at the end of the session: that of the new configuration.
            header.transfer = None;
        }
        let rows = self
            .recorded()
            .iter()
            .filter_map(|slot| {
                let stage = Stage::from_u8(slot.stage)?;
                Some(TraceRow {
                    block: slot.block,
                    stage,
                    t_ns: slot.t_ns,
                    frames: (stage == Stage::Wait).then_some(slot.frames),
                })
            })
            .collect();
        (header, rows)
    }

    /// The TSV file, built from the rows.
    pub fn tsv(&self, header: &TraceHeader) -> String {
        let (header, rows) = self.rows(header.clone());
        trace_tsv(&header, &rows)
    }

    /// The human summary, built from the rows.
    pub fn summary(&self, header: &TraceHeader) -> String {
        let (header, rows) = self.rows(header.clone());
        trace_summary(&header, &rows)
    }

    /// Writes one slot, or stops without reading the clock when the ring is
    /// full.  `get_mut` keeps the audio loop free of a panicking index.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn record(&mut self, stage: Stage, frames: u16) {
        if self.stop.is_some() {
            return;
        }
        let Some(slot) = self.slots.get_mut(self.written) else {
            self.stop = Some(StopReason::Full);
            self.state.set(TraceState::Full);
            return;
        };
        if stage == Stage::Wait {
            self.block = self.block.saturating_add(1);
        }
        *slot = Slot {
            t_ns: self.clock.now_ns(),
            block: self.block,
            frames,
            stage: stage as u8,
            padding: 0,
        };
        self.written += 1;
        if self.written == 1 {
            self.state.set(TraceState::Recording);
        }
        if self.written == self.slots.len() {
            self.stop = Some(StopReason::Full);
            self.state.set(TraceState::Full);
        }
    }
}

/// The TSV file: a commented header, then one line per row.  `dt_ns` is
/// computed here, from the row before.
pub fn trace_tsv(header: &TraceHeader, rows: &[TraceRow]) -> String {
    let mut out = String::new();
    out.push_str("# nam-tui trace\n");
    out.push_str("# schema=1\n");
    if let Some(version) = &header.version {
        out.push_str(&format!("# version={}\n", clean_text(version, usize::MAX)));
    }
    out.push_str("# clock=CLOCK_MONOTONIC\n");
    if let Some(clock_source) = &header.clock_source {
        out.push_str(&format!(
            "# clock_source={}\n",
            clean_text(clock_source, usize::MAX)
        ));
    }
    if let Some(device) = &header.device {
        out.push_str(&format!("# device={}\n", clean_text(device, usize::MAX)));
    }
    out.push_str(&format!("# rate={}\n", header.rate));
    out.push_str(&format!("# period={}\n", header.period));
    if let Some(periods) = header.periods {
        out.push_str(&format!("# periods={}\n", periods));
    }
    if let Some(transfer) = &header.transfer {
        out.push_str(&format!(
            "# transfer={}\n",
            clean_text(transfer, usize::MAX)
        ));
    }
    out.push_str(&format!("# pid={}\n", header.pid));
    out.push_str(&format!("# tid={}\n", header.tid));
    if let Some(kernel) = &header.kernel {
        out.push_str(&format!("# kernel={}\n", clean_text(kernel, usize::MAX)));
    }
    if let Some(blocks) = header.blocks {
        out.push_str(&format!("# blocks={}\n", blocks));
    }
    out.push_str(&format!("# stop={}\n", header.stop.slug()));
    out.push_str("block\tstage\tt_ns\tdt_ns\tframes\n");
    let mut previous: Option<u64> = None;
    for row in rows {
        let dt = previous.map_or(0, |previous| row.t_ns.saturating_sub(previous));
        previous = Some(row.t_ns);
        match row.frames {
            Some(frames) => out.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\n",
                row.block,
                row.stage.name(),
                row.t_ns,
                dt,
                frames
            )),
            None => out.push_str(&format!(
                "{}\t{}\t{}\t{}\t-\n",
                row.block,
                row.stage.name(),
                row.t_ns,
                dt
            )),
        }
    }
    out
}

/// The human summary: complete blocks only, nearest-rank quantiles in µs.
pub fn trace_summary(header: &TraceHeader, rows: &[TraceRow]) -> String {
    const NS_PER_US: f64 = 1_000.0;
    let complete_blocks: HashSet<u32> = rows
        .iter()
        .filter(|row| row.stage == Stage::End)
        .map(|row| row.block)
        .collect();
    let complete = header.blocks.unwrap_or(complete_blocks.len() as u32);
    let (first, last) = rows
        .first()
        .zip(rows.last())
        .map_or((0, 0), |(first, last)| (first.t_ns, last.t_ns));
    let seconds = last.saturating_sub(first) as f64 / 1_000_000_000.0;
    let budget_us = if header.rate == 0 {
        0.0
    } else {
        f64::from(header.period) / f64::from(header.rate) * 1_000_000.0
    };
    let mut stage_values: [Vec<u64>; STAGES.len()] = std::array::from_fn(|_| Vec::new());
    let mut busy_values: Vec<u64> = Vec::new();
    let mut slowest = (0u32, 0u64);
    let mut previous: Option<u64> = None;
    let mut block_number = 0u32;
    let mut busy_ns = 0u64;
    for row in rows {
        let dt = previous.map_or(0, |previous| row.t_ns.saturating_sub(previous));
        previous = Some(row.t_ns);
        if !complete_blocks.contains(&row.block) {
            continue;
        }
        if row.block != block_number {
            block_number = row.block;
            busy_ns = 0;
        }
        if let Some(values) = stage_values.get_mut(row.stage as usize) {
            values.push(dt);
        }
        if row.stage != Stage::Wait && row.stage != Stage::WaitOut {
            busy_ns += dt;
        }
        if row.stage == Stage::End {
            busy_values.push(busy_ns);
            if busy_ns > slowest.1 {
                slowest = (row.block, busy_ns);
            }
        }
    }
    let transfer = header
        .transfer
        .as_deref()
        .map_or_else(String::new, |transfer| {
            format!(", {}", clean_text(transfer, usize::MAX))
        });
    let mut out = format!(
        "nam-tui trace: {} blocks, {:.1} s, period {} at {} Hz{} (budget {:.1} µs), {}\n",
        complete,
        seconds,
        header.period,
        header.rate,
        transfer,
        budget_us,
        header.stop.message()
    );
    out.push_str(&format!(
        "{:<10}{:>10}{:>10}{:>10}  (µs)\n",
        "stage", "median", "p99", "max"
    ));
    for (stage, values) in STAGES.iter().zip(stage_values.iter_mut()) {
        values.sort_unstable();
        out.push_str(&format!(
            "{:<10}{:>10.1}{:>10.1}{:>10.1}\n",
            stage.name(),
            nearest_rank(values, 0.5) as f64 / NS_PER_US,
            nearest_rank(values, 0.99) as f64 / NS_PER_US,
            values.last().copied().unwrap_or(0) as f64 / NS_PER_US,
        ));
    }
    busy_values.sort_unstable();
    out.push_str(&format!(
        "{:<10}{:>10.1}{:>10.1}{:>10.1}\n",
        "busy",
        nearest_rank(&busy_values, 0.5) as f64 / NS_PER_US,
        nearest_rank(&busy_values, 0.99) as f64 / NS_PER_US,
        busy_values.last().copied().unwrap_or(0) as f64 / NS_PER_US,
    ));
    let slowest_us = slowest.1 as f64 / NS_PER_US;
    let percent = if budget_us > 0.0 {
        slowest_us / budget_us * 100.0
    } else {
        0.0
    };
    out.push_str(&format!(
        "slowest busy block: #{}, {:.1} µs ({:.1}% of the budget)\n",
        slowest.0, slowest_us, percent
    ));
    out
}

/// Why a trace file could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TraceParseError {
    line: usize,
    kind: TraceParseErrorKind,
}

/// The reason of a [`TraceParseError`].  The caller prefixes the message with
/// the path and the line number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TraceParseErrorKind {
    NotATrace,
    UnsupportedSchema(String),
    MissingHeaderField(&'static str),
    BadValue(&'static str, String),
    ExpectedColumnLine,
    ExpectedFieldCount(usize),
    UnknownStage(String),
    BadNumber(&'static str, String),
    TimeGoesBackwards,
    DtMismatch,
}

impl TraceParseError {
    /// The one-based line the error refers to.
    pub fn line(&self) -> usize {
        self.line
    }
}

impl fmt::Display for TraceParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.kind {
            TraceParseErrorKind::NotATrace => write!(
                f,
                "not a nam-tui trace (the first line must be \"# nam-tui trace\")"
            ),
            TraceParseErrorKind::UnsupportedSchema(value) => {
                write!(f, "unsupported schema {value}; this version reads schema 1")
            }
            TraceParseErrorKind::MissingHeaderField(key) => {
                write!(f, "missing header field {key}")
            }
            TraceParseErrorKind::BadValue(key, value) => {
                write!(f, "bad value for {key}: {value}")
            }
            TraceParseErrorKind::ExpectedColumnLine => write!(
                f,
                "expected the column line block, stage, t_ns, dt_ns, frames"
            ),
            TraceParseErrorKind::ExpectedFieldCount(count) => {
                write!(f, "expected 5 tab-separated fields, found {count}")
            }
            TraceParseErrorKind::UnknownStage(name) => write!(f, "unknown stage {name}"),
            TraceParseErrorKind::BadNumber(column, value) => {
                write!(f, "bad number in column {column}: {value}")
            }
            TraceParseErrorKind::TimeGoesBackwards => write!(f, "t_ns goes backwards"),
            TraceParseErrorKind::DtMismatch => {
                write!(f, "dt_ns does not match the previous line")
            }
        }
    }
}

impl std::error::Error for TraceParseError {}

/// Reads a trace TSV file.  The parser is strict: one malformed line refuses
/// the whole file.
#[expect(
    clippy::too_many_lines,
    reason = "one pass per section of the file, kept in one place"
)]
pub fn parse_trace(
    text: &str,
) -> std::result::Result<(TraceHeader, Vec<TraceRow>), TraceParseError> {
    let lines: Vec<&str> = text.lines().collect();
    match lines.first() {
        Some(first) if *first == "# nam-tui trace" => {}
        _ => return Err(parse_error(1, TraceParseErrorKind::NotATrace)),
    }

    let mut fields: Vec<(usize, &str, &str)> = Vec::new();
    let mut column_index = lines.len();
    for (offset, line) in lines.iter().enumerate().skip(1) {
        if !line.starts_with("# ") {
            column_index = offset;
            break;
        }
        let rest = line.get(2..).unwrap_or("");
        let Some((key, value)) = rest.split_once('=') else {
            return Err(parse_error(
                offset + 1,
                TraceParseErrorKind::ExpectedColumnLine,
            ));
        };
        fields.push((offset + 1, key, value));
    }

    let column_line_number = column_index + 1;
    let Some(column_line) = lines.get(column_index) else {
        return Err(parse_error(
            column_line_number,
            TraceParseErrorKind::ExpectedColumnLine,
        ));
    };
    if *column_line != "block\tstage\tt_ns\tdt_ns\tframes" {
        return Err(parse_error(
            column_line_number,
            TraceParseErrorKind::ExpectedColumnLine,
        ));
    }

    let require = |key: &'static str| {
        header_field(&fields, key).ok_or_else(|| {
            parse_error(
                column_line_number,
                TraceParseErrorKind::MissingHeaderField(key),
            )
        })
    };

    let (schema_line, schema_value) = require("schema")?;
    let schema: u32 = parse_header_number(schema_line, "schema", schema_value)?;
    if schema != 1 {
        return Err(parse_error(
            schema_line,
            TraceParseErrorKind::UnsupportedSchema(schema_value.to_string()),
        ));
    }
    let (clock_line, clock) = require("clock")?;
    if clock != "CLOCK_MONOTONIC" {
        return Err(parse_error(
            clock_line,
            TraceParseErrorKind::BadValue("clock", clock.to_string()),
        ));
    }
    let (rate_line, rate_value) = require("rate")?;
    let rate = parse_header_number(rate_line, "rate", rate_value)?;
    let (period_line, period_value) = require("period")?;
    let period = parse_header_number(period_line, "period", period_value)?;
    let (pid_line, pid_value) = require("pid")?;
    let pid = parse_header_number(pid_line, "pid", pid_value)?;
    let (tid_line, tid_value) = require("tid")?;
    let tid = parse_header_number(tid_line, "tid", tid_value)?;
    let (stop_line, stop_value) = require("stop")?;
    let stop = match stop_value {
        "full" => StopReason::Full,
        "restart" => StopReason::Restart,
        "end" => StopReason::End,
        _ => {
            return Err(parse_error(
                stop_line,
                TraceParseErrorKind::BadValue("stop", stop_value.to_string()),
            ));
        }
    };

    let version = header_field(&fields, "version").map(|(_, value)| value.to_string());
    let device = header_field(&fields, "device").map(|(_, value)| value.to_string());
    let periods = match header_field(&fields, "periods") {
        Some((line, value)) => Some(parse_header_number(line, "periods", value)?),
        None => None,
    };
    let transfer = header_field(&fields, "transfer").map(|(_, value)| value.to_string());
    let kernel = header_field(&fields, "kernel").map(|(_, value)| value.to_string());
    let clock_source = header_field(&fields, "clock_source").map(|(_, value)| value.to_string());
    let blocks = match header_field(&fields, "blocks") {
        Some((line, value)) => Some(parse_header_number(line, "blocks", value)?),
        None => None,
    };

    let mut rows = Vec::new();
    let mut previous: Option<u64> = None;
    for (offset, line) in lines.iter().enumerate().skip(column_index + 1) {
        let line_number = offset + 1;
        let columns: Vec<&str> = line.split('\t').collect();
        if columns.len() != 5 {
            return Err(parse_error(
                line_number,
                TraceParseErrorKind::ExpectedFieldCount(columns.len()),
            ));
        }
        let block = parse_column(line_number, "block", columns[0])?;
        let stage = Stage::from_name(columns[1]).ok_or_else(|| {
            parse_error(
                line_number,
                TraceParseErrorKind::UnknownStage(columns[1].to_string()),
            )
        })?;
        let t_ns: u64 = parse_column(line_number, "t_ns", columns[2])?;
        let dt_ns: u64 = parse_column(line_number, "dt_ns", columns[3])?;
        let frames = if columns[4] == "-" {
            None
        } else {
            Some(parse_column(line_number, "frames", columns[4])?)
        };
        match previous {
            Some(previous) if t_ns < previous => {
                return Err(parse_error(
                    line_number,
                    TraceParseErrorKind::TimeGoesBackwards,
                ));
            }
            Some(previous) if dt_ns != t_ns - previous => {
                return Err(parse_error(line_number, TraceParseErrorKind::DtMismatch));
            }
            None if dt_ns != 0 => {
                return Err(parse_error(line_number, TraceParseErrorKind::DtMismatch));
            }
            _ => {}
        }
        previous = Some(t_ns);
        rows.push(TraceRow {
            block,
            stage,
            t_ns,
            frames,
        });
    }

    Ok((
        TraceHeader {
            version,
            device,
            rate,
            period,
            periods,
            transfer,
            pid,
            tid,
            kernel,
            clock_source,
            blocks,
            stop,
        },
        rows,
    ))
}

fn header_field<'a>(
    fields: &'a [(usize, &'a str, &'a str)],
    key: &str,
) -> Option<(usize, &'a str)> {
    fields
        .iter()
        .rev()
        .find(|(_, field, _)| *field == key)
        .map(|(line, _, value)| (*line, *value))
}

fn parse_header_number<T>(
    line: usize,
    key: &'static str,
    value: &str,
) -> std::result::Result<T, TraceParseError>
where
    T: std::str::FromStr,
{
    value
        .parse()
        .map_err(|_| parse_error(line, TraceParseErrorKind::BadValue(key, value.to_string())))
}

fn parse_column<T>(
    line: usize,
    column: &'static str,
    value: &str,
) -> std::result::Result<T, TraceParseError>
where
    T: std::str::FromStr,
{
    value.parse().map_err(|_| {
        parse_error(
            line,
            TraceParseErrorKind::BadNumber(column, value.to_string()),
        )
    })
}

fn parse_error(line: usize, kind: TraceParseErrorKind) -> TraceParseError {
    TraceParseError { line, kind }
}

/// The Chrome trace JSON the Perfetto viewer opens.  Times are microseconds,
/// written from whole nanoseconds: no `f64` ever holds a timestamp.
pub fn perfetto_json(header: &TraceHeader, rows: &[TraceRow]) -> String {
    let pid = header.pid;
    let tid = header.tid;
    let mut events: Vec<String> = Vec::new();
    events.push(format!(
        "{{\"ph\":\"M\",\"pid\":{pid},\"tid\":{tid},\"name\":\"process_name\",\"args\":{{\"name\":\"nam-tui\"}}}}"
    ));
    events.push(format!(
        "{{\"ph\":\"M\",\"pid\":{pid},\"tid\":{tid},\"name\":\"thread_name\",\"args\":{{\"name\":\"audio\"}}}}"
    ));
    let mut previous: Option<u64> = None;
    for (index, row) in rows.iter().enumerate() {
        let dt = previous.map_or(0, |previous| row.t_ns.saturating_sub(previous));
        previous = Some(row.t_ns);
        if index != 0 {
            events.push(format!(
                "{{\"ph\":\"X\",\"pid\":{pid},\"tid\":{tid},\"name\":\"{}\",\"ts\":{},\"dur\":{},\"args\":{{\"block\":{}}}}}",
                row.stage.name(),
                format_microseconds(row.t_ns - dt),
                format_microseconds(dt),
                row.block
            ));
        }
        if row.stage == Stage::Wait {
            let frames = row
                .frames
                .map_or_else(|| "null".to_string(), |frames| frames.to_string());
            events.push(format!(
                "{{\"ph\":\"C\",\"pid\":{pid},\"tid\":{tid},\"name\":\"available frames\",\"ts\":{},\"args\":{{\"frames\":{frames}}}}}",
                format_microseconds(row.t_ns)
            ));
        }
    }
    let metadata = format!(
        "{{\"nam-tui\":{{\"schema\":1,\"version\":{},\"device\":{},\"rate\":{},\"period\":{},\"periods\":{},\"kernel\":{},\"stop\":{}}}}}",
        optional_json_string(&header.version),
        optional_json_string(&header.device),
        header.rate,
        header.period,
        header
            .periods
            .map_or_else(|| "null".to_string(), |periods| periods.to_string()),
        optional_json_string(&header.kernel),
        json_string(header.stop.slug()),
    );
    format!(
        "{{\"displayTimeUnit\":\"ns\",\"traceEvents\":[\n{}\n],\"metadata\":{metadata}}}\n",
        events.join(",\n")
    )
}

fn format_microseconds(ns: u64) -> String {
    format!("{}.{:03}", ns / 1_000, ns % 1_000)
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).expect("a string always serializes")
}

fn optional_json_string(value: &Option<String>) -> String {
    value
        .as_deref()
        .map_or_else(|| "null".to_string(), json_string)
}

/// Writes the TSV file, creating its parent directory when needed.  This runs
/// on the main thread, after the audio thread has been joined.
pub fn write_tsv(
    header: &TraceHeader,
    rows: &[TraceRow],
    path: &Path,
) -> std::result::Result<(), String> {
    let text = trace_tsv(header, rows);
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("creating {}: {error}", parent.display()))?;
        }
    }
    std::fs::write(path, text).map_err(|error| format!("writing {}: {error}", path.display()))
}

impl<C: Clock> Tracer for RingTrace<C> {
    #[inline]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mark(&mut self, stage: Stage) {
        self.record(stage, 0);
    }

    #[inline]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mark_wait(&mut self, available_frames: u32) {
        let frames = available_frames.min(u32::from(u16::MAX)) as u16;
        self.record(Stage::Wait, frames);
    }

    #[inline]
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn reset(&mut self) {
        if self.block >= 1 && self.stop.is_none() {
            self.stop = Some(StopReason::Restart);
            self.state.set(TraceState::Restarted);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ring whose state cell the test does not read.
    fn ring(clock: FakeClock, blocks: u32) -> RingTrace<FakeClock> {
        RingTrace::new(clock, blocks, Arc::new(TraceStateCell::new()))
    }

    /// Two complete blocks.  `FakeClock` is read at `Read`, `Input`, `Fade`,
    /// `Cab` and `Out` only, so its literals are those five per block.
    fn two_blocks(stats: &mut StageStats<FakeClock>) {
        for _ in 0..2 {
            for stage in STAGES {
                stats.mark(stage);
            }
        }
    }

    #[test]
    fn no_trace_is_zero_sized() {
        assert_eq!(std::mem::size_of::<NoTrace>(), 0);
    }

    #[test]
    fn stage_has_eleven_named_variants() {
        assert_eq!(STAGES.len(), 11);
        assert_eq!(Stage::Wait as u8, 0);
        assert_eq!(Stage::Read as u8, 1);
        assert_eq!(Stage::Input as u8, 2);
        assert_eq!(Stage::Model as u8, 3);
        assert_eq!(Stage::Fade as u8, 4);
        assert_eq!(Stage::Cab as u8, 5);
        assert_eq!(Stage::Mix as u8, 6);
        assert_eq!(Stage::Out as u8, 7);
        assert_eq!(Stage::WaitOut as u8, 8);
        assert_eq!(Stage::Write as u8, 9);
        assert_eq!(Stage::End as u8, 10);
        assert_eq!(
            STAGES.map(Stage::name),
            [
                "wait", "read", "input", "model", "fade", "cab", "mix", "out", "wait_out", "write",
                "end",
            ]
        );
    }

    #[test]
    fn stage_stats_accumulates_the_four_intervals() {
        // Block 1: input 10, inference 500, cabinet 100, output 200.
        // Block 2: input 20, inference 400, cabinet 200, output 600.
        let mut stats = StageStats::new(FakeClock::new(&[
            1000, 1010, 1510, 1610, 1810, 5000, 5020, 5420, 5620, 6220,
        ]));
        two_blocks(&mut stats);
        assert_eq!(stats.input().sum_ns(), 30);
        assert_eq!(stats.input().count(), 2);
        assert_eq!(stats.input().max_ns(), 20);
        assert_eq!(stats.inference().sum_ns(), 900);
        assert_eq!(stats.inference().count(), 2);
        assert_eq!(stats.inference().max_ns(), 500);
        assert_eq!(stats.cabinet().sum_ns(), 300);
        assert_eq!(stats.cabinet().count(), 2);
        assert_eq!(stats.cabinet().max_ns(), 200);
        assert_eq!(stats.output().sum_ns(), 800);
        assert_eq!(stats.output().count(), 2);
        assert_eq!(stats.output().max_ns(), 600);
        assert_eq!(stats.input().average_ns(), 15.0);
        assert_eq!(stats.inference().average_ns(), 450.0);
        assert_eq!(stats.cabinet().average_ns(), 150.0);
        assert_eq!(stats.output().average_ns(), 400.0);
        assert_eq!(Interval::default().average_ns(), 0.0);
    }

    #[test]
    fn monotonic_clock_does_not_go_backwards() {
        let mut clock = MonotonicClock;
        let first = clock.now_ns();
        let second = clock.now_ns();
        assert!(second >= first);
    }

    #[test]
    fn monotonic_clock_agrees_with_clock_gettime() {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `now` is a live, properly aligned `timespec` owned by this
        // frame, and CLOCK_MONOTONIC is a valid clock id; the call only writes
        // through that pointer.
        let result = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
        assert_eq!(result, 0);
        let direct = timespec_to_ns(now.tv_sec, now.tv_nsec);
        let read = MonotonicClock.now_ns();
        assert!(read >= direct);
        assert!(read - direct < 1_000_000_000);
    }

    #[test]
    fn timespec_converts_to_nanoseconds() {
        assert_eq!(timespec_to_ns(3, 4), 3_000_000_004);
        assert_eq!(timespec_to_ns(0, 999_999_999), 999_999_999);
    }

    #[test]
    fn stage_stats_reads_the_clock_five_times_per_block() {
        let mut stats = StageStats::new(FakeClock::new(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]));
        two_blocks(&mut stats);
        assert_eq!(stats.clock().reads(), 10);
        assert_eq!(stats.clock().reads(), 2 * STAGE_STATS_CLOCK_READS);
    }

    #[test]
    fn stage_stats_resets_between_sessions() {
        // Two blocks, a reset, then one block.  After the reset the sums,
        // counts and maxima are the last block alone: input 70, inference 20,
        // cabinet 100, output 200.  The input interval starts at the
        // post-reset Read (1 000 000), not at the previous session (6 220).
        let mut stats = StageStats::new(FakeClock::new(&[
            1000, 1010, 1510, 1610, 1810, 5000, 5020, 5420, 5620, 6220, 1_000_000, 1_000_070,
            1_000_090, 1_000_190, 1_000_390,
        ]));
        two_blocks(&mut stats);
        stats.reset();
        for stage in STAGES {
            stats.mark(stage);
        }
        assert_eq!(stats.input().sum_ns(), 70);
        assert_eq!(stats.input().count(), 1);
        assert_eq!(stats.input().max_ns(), 70);
        assert_eq!(stats.inference().sum_ns(), 20);
        assert_eq!(stats.inference().count(), 1);
        assert_eq!(stats.inference().max_ns(), 20);
        assert_eq!(stats.cabinet().sum_ns(), 100);
        assert_eq!(stats.cabinet().count(), 1);
        assert_eq!(stats.cabinet().max_ns(), 100);
        assert_eq!(stats.output().sum_ns(), 200);
        assert_eq!(stats.output().count(), 1);
        assert_eq!(stats.output().max_ns(), 200);
    }

    #[test]
    fn stage_stats_ignores_an_interval_whose_start_is_unknown() {
        // A mark that comes before any new Read has no start after the reset,
        // so the interval is not recorded at all.
        let mut stats = StageStats::new(FakeClock::new(&[
            1000, 1010, 1510, 1610, 1810, 5000, 5020, 5420, 5620, 6220, 1_000_000,
        ]));
        two_blocks(&mut stats);
        stats.reset();
        stats.mark(Stage::Input);
        assert_eq!(stats.input().sum_ns(), 0);
        assert_eq!(stats.input().count(), 0);
        assert_eq!(stats.input().max_ns(), 0);
    }

    fn mark_block(trace: &mut RingTrace<FakeClock>, frames: u32) {
        for stage in STAGES {
            if stage == Stage::Wait {
                trace.mark_wait(frames);
            } else {
                trace.mark(stage);
            }
        }
    }

    #[test]
    fn ring_slot_is_sixteen_bytes_and_eight_aligned() {
        assert_eq!(std::mem::size_of::<Slot>(), 16);
        assert_eq!(std::mem::align_of::<Slot>(), 8);
    }

    #[test]
    fn ring_trace_writes_a_non_zero_marker_in_every_slot() {
        let trace = ring(FakeClock::new(&[]), 2);
        assert_eq!(trace.capacity(), 22);
        assert!(trace.slots.iter().all(|slot| slot.t_ns != 0));
    }

    #[test]
    fn ring_trace_stops_when_the_slots_run_out() {
        // Two blocks of eleven slots.  The clock has one literal per slot and
        // no value for the twenty-third mark, which must not read it.
        let mut trace = ring(
            FakeClock::new(&[
                1000, 1010, 1020, 1030, 1040, 1050, 1060, 1070, 1080, 1090, 1100, 2000, 2010, 2020,
                2030, 2040, 2050, 2060, 2070, 2080, 2090, 2100,
            ]),
            2,
        );
        mark_block(&mut trace, 128);
        mark_block(&mut trace, 128);
        mark_block(&mut trace, 128);
        assert_eq!(trace.written(), 22);
        assert_eq!(trace.stop_reason(), StopReason::Full);
        assert_eq!(trace.blocks(), 2);
        assert_eq!(trace.clock().reads(), 22);
        let last = trace.recorded().last().expect("last slot");
        assert_eq!(last.stage, Stage::End as u8);
        assert_eq!(last.block, 2);
        let text = trace.tsv(&literal_header());
        assert!(text.contains("# blocks=2\n# stop=full\n"));
        assert!(trace
            .summary(&literal_header())
            .contains(", stopped when full\n"));
    }

    #[test]
    fn ring_trace_reset_after_a_block_stops_with_restart() {
        let mut trace = ring(FakeClock::new(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]), 2);
        mark_block(&mut trace, 128);
        trace.reset();
        assert_eq!(trace.stop_reason(), StopReason::Restart);
        trace.mark_wait(64);
        assert_eq!(trace.written(), 11);
        assert_eq!(trace.clock().reads(), 11);
    }

    #[test]
    fn a_restart_leaves_the_transfer_out_of_the_header() {
        let mut header = literal_header();
        header.transfer = Some("MMAP".to_string());
        let mut trace = ring(FakeClock::new(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]), 2);
        mark_block(&mut trace, 128);
        assert_eq!(trace.rows(header.clone()).0.transfer, header.transfer);
        trace.reset();
        assert_eq!(trace.rows(header).0.transfer, None);
    }

    #[test]
    fn ring_trace_reset_before_the_first_block_keeps_recording() {
        let mut trace = ring(FakeClock::new(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]), 2);
        trace.reset();
        mark_block(&mut trace, 128);
        assert_eq!(trace.written(), 11);
        assert_eq!(trace.stop_reason(), StopReason::End);
    }

    #[test]
    fn ring_trace_ends_with_the_session_after_one_block_and_a_half() {
        let mut trace = ring(
            FakeClock::new(&[
                1000, 1010, 1020, 1030, 1040, 1050, 1060, 1070, 1080, 1090, 1100, 2000, 2010, 2020,
                2030, 2040,
            ]),
            4,
        );
        mark_block(&mut trace, 128);
        for stage in [
            Stage::Wait,
            Stage::Read,
            Stage::Input,
            Stage::Model,
            Stage::Fade,
        ] {
            if stage == Stage::Wait {
                trace.mark_wait(64);
            } else {
                trace.mark(stage);
            }
        }
        assert_eq!(trace.written(), 16);
        assert_eq!(trace.blocks(), 1);
        assert_eq!(trace.stop_reason(), StopReason::End);
        let text = trace.tsv(&literal_header());
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 14 + 16);
        assert_eq!(lines[29], "2\tfade\t2040\t10\t-");
        let summary = trace.summary(&literal_header());
        assert!(summary.starts_with("nam-tui trace: 1 blocks, 0.0 s"));
        assert!(summary.contains("wait             0.0       0.0       0.0\n"));
        assert!(summary.contains("busy             0.1       0.1       0.1\n"));
    }

    #[test]
    fn ring_trace_saturates_the_frame_count() {
        let mut trace = ring(FakeClock::new(&[1000]), 1);
        trace.mark_wait(70_000);
        let slot = &trace.recorded()[0];
        assert_eq!(slot.frames, u16::MAX);
        assert_eq!(slot.stage, Stage::Wait as u8);
        assert_eq!(slot.block, 1);
    }

    /// A ring and the state cell it publishes to.
    fn state_ring(blocks: u32, values: &[u64]) -> (RingTrace<FakeClock>, Arc<TraceStateCell>) {
        let state = Arc::new(TraceStateCell::new());
        (
            RingTrace::new(FakeClock::new(values), blocks, Arc::clone(&state)),
            state,
        )
    }

    #[test]
    fn ring_trace_state_starts_off() {
        let (trace, state) = state_ring(2, &[]);
        assert_eq!(state.get(), TraceState::Off);
        assert_eq!(state.writes(), 0);
        assert_eq!(trace.written(), 0);
    }

    #[test]
    fn ring_trace_state_records_after_the_first_block() {
        let (mut trace, state) = state_ring(2, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        mark_block(&mut trace, 128);
        assert_eq!(state.get(), TraceState::Recording);
        assert_eq!(state.writes(), 1);
    }

    #[test]
    fn ring_trace_state_records_after_the_first_slot() {
        let (mut trace, state) = state_ring(2, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        trace.mark_wait(128);
        assert_eq!(trace.written(), 1);
        assert_eq!(state.get(), TraceState::Recording);
        assert_eq!(state.writes(), 1);
    }

    #[test]
    fn ring_trace_state_is_full_when_the_ring_is_full() {
        let (mut trace, state) = state_ring(
            2,
            &[
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
            ],
        );
        mark_block(&mut trace, 128);
        assert_eq!(state.get(), TraceState::Recording);
        mark_block(&mut trace, 128);
        assert_eq!(state.get(), TraceState::Full);
        assert_eq!(state.writes(), 2);
    }

    #[test]
    fn ring_trace_state_restarts_after_a_block() {
        let (mut trace, state) = state_ring(2, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        mark_block(&mut trace, 128);
        trace.reset();
        assert_eq!(state.get(), TraceState::Restarted);
        assert_eq!(state.writes(), 2);
    }

    #[test]
    fn ring_trace_state_stays_off_when_reset_before_a_block() {
        let (mut trace, state) = state_ring(2, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        trace.reset();
        assert_eq!(state.get(), TraceState::Off);
        assert_eq!(state.writes(), 0);
        mark_block(&mut trace, 128);
        assert_eq!(state.get(), TraceState::Recording);
        assert_eq!(state.writes(), 1);
    }

    #[test]
    fn ring_trace_state_does_not_move_once_full() {
        let (mut trace, state) = state_ring(
            2,
            &[
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22,
            ],
        );
        mark_block(&mut trace, 128);
        mark_block(&mut trace, 128);
        assert_eq!(state.get(), TraceState::Full);
        mark_block(&mut trace, 128);
        trace.reset();
        assert_eq!(state.get(), TraceState::Full);
        assert_eq!(state.writes(), 2);
    }

    #[test]
    fn ring_trace_state_does_not_move_once_restarted() {
        let (mut trace, state) = state_ring(2, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
        mark_block(&mut trace, 128);
        trace.reset();
        assert_eq!(state.get(), TraceState::Restarted);
        mark_block(&mut trace, 128);
        trace.reset();
        assert_eq!(state.get(), TraceState::Restarted);
        assert_eq!(state.writes(), 2);
    }

    #[test]
    fn ring_trace_publishes_two_changes_for_three_blocks() {
        let values: Vec<u64> = (0..33).collect();
        let (mut trace, state) = state_ring(3, &values);
        for _ in 0..3 {
            mark_block(&mut trace, 128);
        }
        assert_eq!(trace.stop_reason(), StopReason::Full);
        assert_eq!(state.get(), TraceState::Full);
        assert_eq!(state.writes(), 2);
    }

    #[test]
    fn trace_capacity_uses_the_requested_period_and_rate() {
        let capacity = trace_capacity(10, 48_000, 128);
        assert_eq!(capacity.blocks, 3_750);
        assert_eq!(capacity.slots, 41_250);
        assert_eq!(capacity.bytes, 660_000);
        let rounded = trace_capacity(1, 48_000, 1023);
        assert_eq!(rounded.blocks, 47);
        assert_eq!(rounded.slots, 517);
        let big = trace_capacity(300, 48_000, 8);
        assert_eq!(big.blocks, 1_800_000);
        assert_eq!(big.slots, 19_800_000);
        assert_eq!(big.bytes, 316_800_000);
        assert!(big.bytes > TRACE_LIMIT_BYTES);
    }

    fn literal_header() -> TraceHeader {
        TraceHeader {
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
            device: Some("hw:CARD=Test,DEV=0".to_string()),
            rate: 48_000,
            period: 128,
            periods: Some(2),
            transfer: None,
            pid: 4_242,
            tid: 12_345,
            kernel: Some("6.8.0-test".to_string()),
            clock_source: None,
            blocks: Some(2),
            stop: StopReason::End,
        }
    }

    /// Two complete blocks.  Block 1: read 10, input 10, model 100, fade 10,
    /// cab 10, mix 10, out 10, wait_out 10, write 10, end 10 µs.  Block 2:
    /// read 10, input 15, model 100, the rest 10, so its busy time is
    /// 185 µs against a 2 666.7 µs budget.
    fn two_literal_blocks() -> RingTrace<FakeClock> {
        let mut trace = ring(
            FakeClock::new(&[
                1_000_000, 1_010_000, 1_020_000, 1_120_000, 1_130_000, 1_140_000, 1_150_000,
                1_160_000, 1_170_000, 1_180_000, 1_190_000, 1_200_000, 1_210_000, 1_225_000,
                1_325_000, 1_335_000, 1_345_000, 1_355_000, 1_365_000, 1_375_000, 1_385_000,
                1_395_000,
            ]),
            3,
        );
        mark_block(&mut trace, 128);
        mark_block(&mut trace, 96);
        trace
    }

    /// The reference trace file, header included.
    fn reference_tsv() -> &'static str {
        concat!(
            "# nam-tui trace\n",
            "# schema=1\n",
            "# version=",
            env!("CARGO_PKG_VERSION"),
            "\n",
            "# clock=CLOCK_MONOTONIC\n",
            "# device=hw:CARD=Test,DEV=0\n",
            "# rate=48000\n",
            "# period=128\n",
            "# periods=2\n",
            "# pid=4242\n",
            "# tid=12345\n",
            "# kernel=6.8.0-test\n",
            "# blocks=2\n",
            "# stop=end\n",
            "block\tstage\tt_ns\tdt_ns\tframes\n",
            "1\twait\t1000000\t0\t128\n",
            "1\tread\t1010000\t10000\t-\n",
            "1\tinput\t1020000\t10000\t-\n",
            "1\tmodel\t1120000\t100000\t-\n",
            "1\tfade\t1130000\t10000\t-\n",
            "1\tcab\t1140000\t10000\t-\n",
            "1\tmix\t1150000\t10000\t-\n",
            "1\tout\t1160000\t10000\t-\n",
            "1\twait_out\t1170000\t10000\t-\n",
            "1\twrite\t1180000\t10000\t-\n",
            "1\tend\t1190000\t10000\t-\n",
            "2\twait\t1200000\t10000\t96\n",
            "2\tread\t1210000\t10000\t-\n",
            "2\tinput\t1225000\t15000\t-\n",
            "2\tmodel\t1325000\t100000\t-\n",
            "2\tfade\t1335000\t10000\t-\n",
            "2\tcab\t1345000\t10000\t-\n",
            "2\tmix\t1355000\t10000\t-\n",
            "2\tout\t1365000\t10000\t-\n",
            "2\twait_out\t1375000\t10000\t-\n",
            "2\twrite\t1385000\t10000\t-\n",
            "2\tend\t1395000\t10000\t-\n",
        )
    }

    #[test]
    fn tsv_matches_the_hand_written_two_block_file() {
        let trace = two_literal_blocks();
        assert_eq!(trace.tsv(&literal_header()), reference_tsv());
    }

    #[test]
    fn rows_are_the_slots_in_order_with_frames_only_on_wait() {
        let trace = two_literal_blocks();
        let (header, rows) = trace.rows(literal_header());
        assert_eq!(header.blocks, Some(2));
        assert_eq!(header.stop, StopReason::End);
        assert_eq!(rows.len(), 22);
        assert_eq!(
            rows[0],
            TraceRow {
                block: 1,
                stage: Stage::Wait,
                t_ns: 1_000_000,
                frames: Some(128),
            }
        );
        assert_eq!(
            rows[1],
            TraceRow {
                block: 1,
                stage: Stage::Read,
                t_ns: 1_010_000,
                frames: None,
            }
        );
        assert_eq!(
            rows[11],
            TraceRow {
                block: 2,
                stage: Stage::Wait,
                t_ns: 1_200_000,
                frames: Some(96),
            }
        );
        assert_eq!(
            rows[21],
            TraceRow {
                block: 2,
                stage: Stage::End,
                t_ns: 1_395_000,
                frames: None,
            }
        );
    }

    #[test]
    fn tsv_and_summary_start_from_the_rows() {
        let trace = two_literal_blocks();
        let (header, rows) = trace.rows(literal_header());
        assert_eq!(trace_tsv(&header, &rows), reference_tsv());
        assert_eq!(trace_tsv(&header, &rows), trace.tsv(&literal_header()));
        assert_eq!(
            trace_summary(&header, &rows),
            trace.summary(&literal_header())
        );
    }

    #[test]
    fn the_transfer_is_written_read_back_and_shown() {
        let trace = two_literal_blocks();
        let mut header = literal_header();
        header.transfer = Some("MMAP in, RW out".to_string());
        let text = trace.tsv(&header);
        assert!(text.contains("# periods=2\n# transfer=MMAP in, RW out\n# pid="));
        let (read, rows) = parse_trace(&text).expect("a valid trace");
        assert_eq!(read, header);
        let summary = trace_summary(&read, &rows);
        let expected = "period 128 at 48000 Hz, MMAP in, RW out (budget 2666.7 µs), ";
        assert!(summary.contains(expected), "{summary}");
    }

    #[test]
    fn summary_matches_the_hand_written_two_block_report() {
        let expected = concat!(
            "nam-tui trace: 2 blocks, 0.0 s, period 128 at 48000 Hz ",
            "(budget 2666.7 µs), ended with the session\n",
            "stage         median       p99       max  (µs)\n",
            "wait             0.0      10.0      10.0\n",
            "read            10.0      10.0      10.0\n",
            "input           10.0      15.0      15.0\n",
            "model          100.0     100.0     100.0\n",
            "fade            10.0      10.0      10.0\n",
            "cab             10.0      10.0      10.0\n",
            "mix             10.0      10.0      10.0\n",
            "out             10.0      10.0      10.0\n",
            "wait_out        10.0      10.0      10.0\n",
            "write           10.0      10.0      10.0\n",
            "end             10.0      10.0      10.0\n",
            "busy           180.0     185.0     185.0\n",
            "slowest busy block: #2, 185.0 µs (6.9% of the budget)\n",
        );
        let trace = two_literal_blocks();
        assert_eq!(trace.summary(&literal_header()), expected);
    }

    #[test]
    fn the_default_mark_wait_marks_wait() {
        struct Recorder {
            stages: Vec<Stage>,
        }

        impl Tracer for Recorder {
            fn mark(&mut self, stage: Stage) {
                self.stages.push(stage);
            }

            fn reset(&mut self) {}
        }

        let mut recorder = Recorder { stages: Vec::new() };
        recorder.mark_wait(70_000);
        assert_eq!(recorder.stages, vec![Stage::Wait]);
    }

    #[test]
    fn summary_keeps_the_first_of_two_equally_slow_blocks() {
        // Two blocks of 10 ns per stage: each busy time is 90 ns, so the
        // first block wins the tie.
        let mut trace = ring(
            FakeClock::new(&[
                1_000, 1_010, 1_020, 1_030, 1_040, 1_050, 1_060, 1_070, 1_080, 1_090, 1_100, 2_000,
                2_010, 2_020, 2_030, 2_040, 2_050, 2_060, 2_070, 2_080, 2_090, 2_100,
            ]),
            3,
        );
        mark_block(&mut trace, 128);
        mark_block(&mut trace, 96);
        let summary = trace.summary(&literal_header());
        assert!(summary.contains("slowest busy block: #1, 0.1 µs (0.0% of the budget)\n"));
    }

    #[test]
    fn trace_summary_skips_an_interrupted_block() {
        // Block 5 ends on an error path after `write`, without its `End`
        // line, and its stage durations are unlike any other block's.  Block
        // 10 is the slowest complete block, with a model stage of 900 µs.
        let interrupted = [
            555_000u64, 556_000, 557_000, 558_000, 559_000, 560_000, 561_000, 562_000, 563_000,
            564_000,
        ];
        let mut rows = Vec::new();
        let mut t_ns = 1_000_000u64;
        for block in 1..=10u32 {
            for (index, stage) in STAGES.iter().copied().enumerate() {
                if block == 5 && stage == Stage::End {
                    continue;
                }
                let dt = if block == 1 && stage == Stage::Wait {
                    0
                } else if block == 5 {
                    interrupted[index]
                } else if block == 10 && stage == Stage::Model {
                    900_000
                } else {
                    10_000
                };
                t_ns += dt;
                rows.push(TraceRow {
                    block,
                    stage,
                    t_ns,
                    frames: (stage == Stage::Wait).then_some(128),
                });
            }
        }
        let mut header = literal_header();
        header.period = 48;
        header.blocks = None;
        let expected = concat!(
            "nam-tui trace: 9 blocks, 0.0 s, period 48 at 48000 Hz ",
            "(budget 1000.0 µs), ended with the session\n",
            "stage         median       p99       max  (µs)\n",
            "wait            10.0      10.0      10.0\n",
            "read            10.0      10.0      10.0\n",
            "input           10.0      10.0      10.0\n",
            "model           10.0     900.0     900.0\n",
            "fade            10.0      10.0      10.0\n",
            "cab             10.0      10.0      10.0\n",
            "mix             10.0      10.0      10.0\n",
            "out             10.0      10.0      10.0\n",
            "wait_out        10.0      10.0      10.0\n",
            "write           10.0      10.0      10.0\n",
            "end             10.0      10.0      10.0\n",
            "busy            90.0     980.0     980.0\n",
            "slowest busy block: #10, 980.0 µs (98.0% of the budget)\n",
        );
        assert_eq!(trace_summary(&header, &rows), expected);
    }

    #[test]
    fn summary_without_a_rate_reports_a_zero_budget() {
        let trace = two_literal_blocks();
        let mut header = literal_header();
        header.rate = 0;
        let summary = trace.summary(&header);
        assert!(summary.contains("(budget 0.0 µs)"));
        assert!(summary.contains("slowest busy block: #2, 185.0 µs (0.0% of the budget)\n"));
    }

    #[test]
    fn the_byte_limit_is_never_a_whole_number_of_blocks() {
        // capacities are whole blocks of 11 slots of 16 bytes, so the byte
        // count is always a multiple of 176; 64 MiB is not one.  The
        // `>`-versus-`>=` distinction at the limit therefore cannot change a
        // decision.
        let bytes_per_block = SLOT_BYTES * SLOTS_PER_BLOCK as u64;
        assert_eq!(bytes_per_block, 176);
        assert_ne!(TRACE_LIMIT_BYTES % bytes_per_block, 0);
    }

    #[test]
    fn nearest_rank_quantiles_use_the_ceiling_index() {
        let one = [7u64];
        assert_eq!(nearest_rank(&one, 0.5), 7);
        assert_eq!(nearest_rank(&one, 0.99), 7);

        let two = [10u64, 20];
        assert_eq!(nearest_rank(&two, 0.5), 10);
        assert_eq!(nearest_rank(&two, 0.99), 20);

        let three = [10u64, 20, 30];
        assert_eq!(nearest_rank(&three, 0.5), 20);
        assert_eq!(nearest_rank(&three, 0.99), 30);

        let hundred: Vec<u64> = (1..=100).collect();
        assert_eq!(nearest_rank(&hundred, 0.5), 50);
        assert_eq!(nearest_rank(&hundred, 0.99), 99);

        let hundred_one: Vec<u64> = (1..=101).collect();
        assert_eq!(nearest_rank(&hundred_one, 0.5), 51);
        assert_eq!(nearest_rank(&hundred_one, 0.99), 100);
    }

    /// The rows of `reference_tsv`, written out.
    fn reference_rows() -> Vec<TraceRow> {
        vec![
            TraceRow {
                block: 1,
                stage: Stage::Wait,
                t_ns: 1_000_000,
                frames: Some(128),
            },
            TraceRow {
                block: 1,
                stage: Stage::Read,
                t_ns: 1_010_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::Input,
                t_ns: 1_020_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::Model,
                t_ns: 1_120_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::Fade,
                t_ns: 1_130_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::Cab,
                t_ns: 1_140_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::Mix,
                t_ns: 1_150_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::Out,
                t_ns: 1_160_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::WaitOut,
                t_ns: 1_170_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::Write,
                t_ns: 1_180_000,
                frames: None,
            },
            TraceRow {
                block: 1,
                stage: Stage::End,
                t_ns: 1_190_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::Wait,
                t_ns: 1_200_000,
                frames: Some(96),
            },
            TraceRow {
                block: 2,
                stage: Stage::Read,
                t_ns: 1_210_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::Input,
                t_ns: 1_225_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::Model,
                t_ns: 1_325_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::Fade,
                t_ns: 1_335_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::Cab,
                t_ns: 1_345_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::Mix,
                t_ns: 1_355_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::Out,
                t_ns: 1_365_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::WaitOut,
                t_ns: 1_375_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::Write,
                t_ns: 1_385_000,
                frames: None,
            },
            TraceRow {
                block: 2,
                stage: Stage::End,
                t_ns: 1_395_000,
                frames: None,
            },
        ]
    }

    #[test]
    fn parse_trace_reads_the_reference_tsv() {
        let (header, rows) = parse_trace(reference_tsv()).expect("parse the reference");
        assert_eq!(header, literal_header());
        assert_eq!(rows, reference_rows());
    }

    #[test]
    fn clock_source_header_follows_the_clock_line_and_is_optional() {
        let mut header = literal_header();
        header.clock_source = Some("hpet".to_string());
        let text = trace_tsv(&header, &reference_rows());
        assert!(
            text.contains("# clock=CLOCK_MONOTONIC\n# clock_source=hpet\n# device="),
            "{text}"
        );
        let without = trace_tsv(&literal_header(), &reference_rows());
        assert!(!without.contains("clock_source"), "{without}");
    }

    #[test]
    fn parse_trace_reads_a_dev5_trace_and_a_trace_with_clock_source() {
        let (old_header, old_rows) = parse_trace(reference_tsv()).expect("dev.5 trace");
        assert_eq!(old_header.clock_source, None);
        let with_line = reference_tsv().replace(
            "# clock=CLOCK_MONOTONIC\n",
            "# clock=CLOCK_MONOTONIC\n# clock_source=tsc\n",
        );
        let (new_header, new_rows) = parse_trace(&with_line).expect("new trace");
        assert_eq!(new_header.clock_source, Some("tsc".to_string()));
        assert_eq!(new_rows, old_rows);
        let regenerated = trace_tsv(&new_header, &new_rows);
        assert_eq!(regenerated, with_line);
        let (again_header, again_rows) = parse_trace(&regenerated).expect("round trip");
        assert_eq!(again_header, new_header);
        assert_eq!(again_rows, new_rows);
    }

    #[test]
    fn parse_trace_ignores_an_unknown_header_key() {
        let with_unknown = reference_tsv().replace(
            "# clock=CLOCK_MONOTONIC\n",
            "# clock=CLOCK_MONOTONIC\n# future_field=1\n",
        );
        let (header, rows) = parse_trace(&with_unknown).expect("unknown key ignored");
        assert_eq!(header, literal_header());
        assert_eq!(rows, reference_rows());
    }

    #[test]
    fn reference_tsv_round_trips_byte_for_byte() {
        let (header, rows) = parse_trace(reference_tsv()).expect("parse the reference");
        let regenerated = trace_tsv(&header, &rows);
        assert_eq!(regenerated, reference_tsv());
        let (again_header, again_rows) = parse_trace(&regenerated).expect("parse the regenerated");
        assert_eq!(again_header, header);
        assert_eq!(again_rows, rows);
    }

    #[test]
    fn summary_from_the_ring_equals_summary_from_the_parsed_tsv() {
        let trace = two_literal_blocks();
        let (ring_header, ring_rows) = trace.rows(literal_header());
        let (file_header, file_rows) = parse_trace(reference_tsv()).expect("parse the reference");
        assert_eq!(
            trace_summary(&ring_header, &ring_rows),
            trace_summary(&file_header, &file_rows)
        );
    }

    fn minimal_trace() -> &'static str {
        concat!(
            "# nam-tui trace\n",
            "# schema=1\n",
            "# clock=CLOCK_MONOTONIC\n",
            "# rate=48000\n",
            "# period=128\n",
            "# pid=4242\n",
            "# tid=12345\n",
            "# stop=end\n",
            "block\tstage\tt_ns\tdt_ns\tframes\n",
            "1\twait\t1000000\t0\t128\n",
        )
    }

    fn assert_parse_error(text: &str, line: usize, message: &str) {
        let error = parse_trace(text).expect_err("the trace must be refused");
        assert_eq!(error.line(), line, "{message}");
        assert_eq!(error.to_string(), message);
    }

    #[test]
    fn parse_trace_rejects_a_missing_marker() {
        assert_parse_error(
            "# not a nam-tui trace\n",
            1,
            "not a nam-tui trace (the first line must be \"# nam-tui trace\")",
        );
    }

    #[test]
    fn parse_trace_rejects_another_schema() {
        assert_parse_error(
            &minimal_trace().replace("# schema=1", "# schema=2"),
            2,
            "unsupported schema 2; this version reads schema 1",
        );
    }

    #[test]
    fn parse_trace_reports_a_missing_header_field_on_the_column_line() {
        assert_parse_error(
            &minimal_trace().replace("# rate=48000\n", ""),
            8,
            "missing header field rate",
        );
    }

    #[test]
    fn parse_trace_rejects_a_bad_header_value() {
        assert_parse_error(
            &minimal_trace().replace("# clock=CLOCK_MONOTONIC", "# clock=REALTIME"),
            3,
            "bad value for clock: REALTIME",
        );
    }

    #[test]
    fn parse_trace_expects_the_column_line() {
        assert_parse_error(
            &minimal_trace().replace(
                "block\tstage\tt_ns\tdt_ns\tframes\n",
                "block stage t_ns dt_ns frames\n",
            ),
            9,
            "expected the column line block, stage, t_ns, dt_ns, frames",
        );
    }

    #[test]
    fn parse_trace_expects_five_fields() {
        assert_parse_error(
            &minimal_trace().replace("1\twait\t1000000\t0\t128\n", "1\twait\t1000000\t0\n"),
            10,
            "expected 5 tab-separated fields, found 4",
        );
    }

    #[test]
    fn parse_trace_rejects_an_unknown_stage() {
        assert_parse_error(
            &minimal_trace().replace("1\twait\t1000000\t0\t128", "1\tbogus\t1000000\t0\t128"),
            10,
            "unknown stage bogus",
        );
    }

    #[test]
    fn parse_trace_rejects_a_bad_number() {
        assert_parse_error(
            &minimal_trace().replace("1\twait\t1000000\t0\t128", "1\twait\tx\t0\t128"),
            10,
            "bad number in column t_ns: x",
        );
    }

    #[test]
    fn parse_trace_rejects_a_backwards_time() {
        assert_parse_error(
            &format!("{}1\tread\t999999\t0\t-\n", minimal_trace()),
            11,
            "t_ns goes backwards",
        );
    }

    #[test]
    fn parse_trace_rejects_a_dt_that_does_not_match() {
        assert_parse_error(
            &format!("{}1\tread\t1010000\t9999\t-\n", minimal_trace()),
            11,
            "dt_ns does not match the previous line",
        );
    }

    fn expected_perfetto() -> &'static str {
        concat!(
            "{\"displayTimeUnit\":\"ns\",\"traceEvents\":[\n",
            "{\"ph\":\"M\",\"pid\":4242,\"tid\":12345,\"name\":\"process_name\",\"args\":{\"name\":\"nam-tui\"}},\n",
            "{\"ph\":\"M\",\"pid\":4242,\"tid\":12345,\"name\":\"thread_name\",\"args\":{\"name\":\"audio\"}},\n",
            "{\"ph\":\"C\",\"pid\":4242,\"tid\":12345,\"name\":\"available frames\",\"ts\":1000.000,\"args\":{\"frames\":128}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"read\",\"ts\":1000.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"input\",\"ts\":1010.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"model\",\"ts\":1020.000,\"dur\":100.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"fade\",\"ts\":1120.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"cab\",\"ts\":1130.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"mix\",\"ts\":1140.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"out\",\"ts\":1150.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"wait_out\",\"ts\":1160.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"write\",\"ts\":1170.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"end\",\"ts\":1180.000,\"dur\":10.000,\"args\":{\"block\":1}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"wait\",\"ts\":1190.000,\"dur\":10.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"C\",\"pid\":4242,\"tid\":12345,\"name\":\"available frames\",\"ts\":1200.000,\"args\":{\"frames\":96}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"read\",\"ts\":1200.000,\"dur\":10.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"input\",\"ts\":1210.000,\"dur\":15.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"model\",\"ts\":1225.000,\"dur\":100.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"fade\",\"ts\":1325.000,\"dur\":10.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"cab\",\"ts\":1335.000,\"dur\":10.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"mix\",\"ts\":1345.000,\"dur\":10.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"out\",\"ts\":1355.000,\"dur\":10.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"wait_out\",\"ts\":1365.000,\"dur\":10.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"write\",\"ts\":1375.000,\"dur\":10.000,\"args\":{\"block\":2}},\n",
            "{\"ph\":\"X\",\"pid\":4242,\"tid\":12345,\"name\":\"end\",\"ts\":1385.000,\"dur\":10.000,\"args\":{\"block\":2}}",
            "\n],\"metadata\":{\"nam-tui\":{\"schema\":1,\"version\":\"",
            env!("CARGO_PKG_VERSION"),
            "\",\"device\":\"hw:CARD=Test,DEV=0\",\"rate\":48000,\"period\":128,\"periods\":2,\"kernel\":\"6.8.0-test\",\"stop\":\"end\"}}}\n",
        )
    }

    #[test]
    fn perfetto_json_matches_the_hand_written_two_block_trace() {
        let trace = two_literal_blocks();
        let (header, rows) = trace.rows(literal_header());
        let json = perfetto_json(&header, &rows);
        assert_eq!(json, expected_perfetto());
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        assert!(value["traceEvents"].is_array());
    }

    #[test]
    fn perfetto_slices_add_up_to_the_trace_durations() {
        let trace = two_literal_blocks();
        let (header, rows) = trace.rows(literal_header());
        let json = perfetto_json(&header, &rows);
        let value: serde_json::Value = serde_json::from_str(&json).expect("valid JSON");
        let mut durations: std::collections::BTreeMap<String, f64> =
            std::collections::BTreeMap::new();
        for event in value["traceEvents"].as_array().expect("events") {
            if event["ph"] == "X" {
                let name = event["name"].as_str().expect("name").to_string();
                *durations.entry(name).or_insert(0.0) += event["dur"].as_f64().expect("dur");
            }
        }
        let mut expected: std::collections::BTreeMap<String, f64> =
            std::collections::BTreeMap::new();
        let mut previous: Option<u64> = None;
        for (index, row) in rows.iter().enumerate() {
            let dt = previous.map_or(0, |previous: u64| row.t_ns - previous);
            previous = Some(row.t_ns);
            if index == 0 {
                continue;
            }
            *expected.entry(row.stage.name().to_string()).or_insert(0.0) += dt as f64 / 1_000.0;
        }
        assert_eq!(durations, expected);
    }

    #[test]
    fn perfetto_escapes_header_strings() {
        let mut header = literal_header();
        header.device = Some("hw:\"q\"\\p".to_string());
        header.kernel = Some("k\"\\".to_string());
        let json = perfetto_json(&header, &[]);
        assert!(json.contains(r#""device":"hw:\"q\"\\p""#), "{json}");
        assert!(json.contains(r#""kernel":"k\"\\""#), "{json}");
    }

    #[test]
    fn perfetto_writes_null_for_missing_header_fields() {
        let (header, rows) = parse_trace(minimal_trace()).expect("parse the minimal trace");
        let json = perfetto_json(&header, &rows);
        assert!(json.contains(r#""version":null"#), "{json}");
        assert!(json.contains(r#""device":null"#), "{json}");
        assert!(json.contains(r#""periods":null"#), "{json}");
        assert!(json.contains(r#""kernel":null"#), "{json}");
    }

    #[test]
    fn microseconds_are_written_from_whole_nanoseconds() {
        assert_eq!(format_microseconds(0), "0.000");
        assert_eq!(format_microseconds(999), "0.999");
        assert_eq!(format_microseconds(1_000), "1.000");
        assert_eq!(format_microseconds(1_234_567), "1234.567");
        assert_eq!(format_microseconds(u64::MAX), "18446744073709551.615");
    }

    #[test]
    fn parse_trace_reports_a_malformed_header_line() {
        assert_parse_error(
            &minimal_trace().replace("# rate=48000", "# rate"),
            4,
            "expected the column line block, stage, t_ns, dt_ns, frames",
        );
    }

    #[test]
    fn parse_trace_rejects_a_non_zero_dt_on_the_first_line() {
        assert_parse_error(
            &minimal_trace().replace("1\twait\t1000000\t0\t128", "1\twait\t1000000\t1\t128"),
            10,
            "dt_ns does not match the previous line",
        );
    }

    #[test]
    fn parse_trace_accepts_equal_timestamps_with_a_zero_dt() {
        let text = format!("{}1\tread\t1000000\t0\t-\n", minimal_trace());
        let (_, rows) = parse_trace(&text).expect("equal timestamps are allowed");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].t_ns, 1_000_000);
        assert_eq!(rows[1].t_ns, 1_000_000);
    }

    #[test]
    fn parse_trace_reads_the_stop_reason() {
        let full = minimal_trace().replace("# stop=end", "# stop=full");
        assert_eq!(parse_trace(&full).expect("full").0.stop, StopReason::Full);
        let restart = minimal_trace().replace("# stop=end", "# stop=restart");
        assert_eq!(
            parse_trace(&restart).expect("restart").0.stop,
            StopReason::Restart
        );
    }

    #[test]
    fn summary_counts_the_end_rows_without_a_header_block_count() {
        let mut header = literal_header();
        header.blocks = None;
        let summary = trace_summary(&header, &reference_rows());
        assert!(summary.starts_with("nam-tui trace: 2 blocks,"), "{summary}");
    }
}
