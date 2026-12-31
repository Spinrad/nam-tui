//! Linux real-time setup, delegated to `NeuralAmpModeler-rs`.
//!
//! Scheduling, memory locking, DAZ/FTZ, THP, PM QoS and affinity are provided
//! by the crate's `rt-hardening` module.  This file only adapts them to the
//! TUI's fixed priority/no-RT policy and keeps the optional hardening behind a
//! runtime flag.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::rt_hardening::{
    apply_housekeeping_affinity, disable_thp, mlockall_current, promote_sched_fifo,
    request_cpu_dma_latency, select_cpu_with_source, set_cpu_affinity, CpuSelectionReceipt,
    PmQosGuard, SysfsTopologySource, SystemSysfsSource,
};

use serde::{Deserialize, Serialize};

use crate::shared::{lock, EngineShared};
use crate::system::collect::SysRoot;
use crate::system::parse::format_cpu_list;
use crate::system::rules::CoreReason;
use crate::telemetry::Telemetry;

/// Bits for the hardening steps reported in the Audio page "Applied" line.
pub const HARDENING_THP: u8 = 1;
pub const HARDENING_PM_QOS: u8 = 1 << 1;
pub const HARDENING_AFFINITY: u8 = 1 << 2;
#[cfg(test)]
pub const HARDENING_ALL: u8 = HARDENING_THP | HARDENING_PM_QOS | HARDENING_AFFINITY; // The `^` mutation is equivalent: the three bits are disjoint, so XOR equals OR.

/// Success and failure masks for the hardening steps of one session.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct HardeningSteps {
    succeeded: u8,
    failed: u8,
}

impl HardeningSteps {
    /// Records one step from its result: `Ok` sets the success bit, `Err` the
    /// failure bit, and the other step bits are kept.
    fn record_step<T, E>(&mut self, step: u8, result: &std::result::Result<T, E>) {
        if result.is_ok() {
            self.succeeded |= step;
        } else {
            self.failed |= step;
        }
    }
}

pub struct RtReport {
    pub rt_enabled: bool,
    pub policy: i32,
    pub priority: i32,
    pub mlock: bool,
    pub hardening: bool,
    pub hardening_succeeded: u8,
    pub hardening_failed: u8,
    pub housekeeping_cpus: Vec<usize>,
    pub is_isolated: bool,
    pub nohz_full: bool,
    pub core_reason: Option<CoreReason>,
    pub selection_reason: String,
    pub messages: Vec<String>,
    /// Kept alive by the session; dropping it revokes the PM QoS request.
    pub pm_qos: Option<PmQosGuard>,
}

/// When a session hardens its real-time setup: a core of its own for the audio
/// thread, a limit on the sleep of the CPUs, no transparent huge pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Hardening {
    Off,
    On,
    /// When a CPU is isolated for the audio thread, or asked for by number.
    /// Any other name too: settings from a later version still load.
    #[default]
    #[serde(other)]
    Auto,
}

impl Hardening {
    pub fn label(self) -> &'static str {
        match self {
            Self::Off => "OFF",
            Self::On => "ON",
            Self::Auto => "AUTO",
        }
    }

    /// The name used on the command line and in the settings.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "off" => Some(Self::Off),
            "on" => Some(Self::On),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Auto => Self::On,
            Self::On => Self::Off,
            Self::Off => Self::Auto,
        }
    }

    /// Whether a session started now is hardened.  Reads three small files at
    /// most: nothing is tried or measured.
    pub fn applies(self, requested_cpu: Option<usize>) -> bool {
        self.applies_on(requested_cpu, CpuSets::read)
    }

    fn applies_on(self, requested_cpu: Option<usize>, sets: impl FnOnce() -> CpuSets) -> bool {
        match self {
            Self::Off => false,
            Self::On => true,
            Self::Auto => requested_cpu.is_some() || sets().has_an_isolated_candidate(),
        }
    }
}

/// How deep the CPUs may sleep between two blocks, with hardening on.
///
/// The kernel applies the request to every CPU for as long as the session
/// lasts, so it costs heat: see `docs/results.md`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CpuSleep {
    /// Never: idle CPUs spin at full speed.
    None,
    /// As deep as the system wants.
    Deep,
    /// Only the states that end within two microseconds.
    /// Any other name too: settings from a later version still load.
    #[default]
    #[serde(other)]
    Light,
}

impl CpuSleep {
    pub fn label(self) -> &'static str {
        match self {
            Self::None => "NONE",
            Self::Light => "LIGHT",
            Self::Deep => "DEEP",
        }
    }

    /// The name used on the command line and in the settings.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "none" => Some(Self::None),
            "light" => Some(Self::Light),
            "deep" => Some(Self::Deep),
            _ => None,
        }
    }

    pub fn deeper(self) -> Self {
        match self {
            Self::None => Self::Light,
            Self::Light => Self::Deep,
            Self::Deep => Self::None,
        }
    }

    /// The longest wake-up to ask for, in microseconds.  At 0, Linux does not
    /// let a CPU sleep at all.  The lightest sleep takes 1 µs to leave on an
    /// AMD CPU, but 2 on many of Intel's.
    fn latency_us(self) -> Option<u32> {
        match self {
            Self::None => Some(0),
            Self::Light => Some(2),
            Self::Deep => None,
        }
    }
}

/// Sends the request of `sleep`, which holds until the guard is dropped.
fn limit_cpu_sleep<G>(
    sleep: CpuSleep,
    steps: &mut HardeningSteps,
    messages: &mut Vec<String>,
    request: impl FnOnce(u32) -> std::io::Result<G>,
) -> Option<G> {
    let Some(latency_us) = sleep.latency_us() else {
        messages.push("CPU sleep: DEEP, left to the system.".to_string());
        return None;
    };
    let result = request(latency_us);
    steps.record_step(HARDENING_PM_QOS, &result);
    match result {
        Ok(guard) => {
            messages.push(format!(
                "CPU sleep: {} (PM QoS, {latency_us} µs, NeuralAmpModeler-rs).",
                sleep.label()
            ));
            Some(guard)
        }
        Err(error) => {
            messages.push(format!("PM QoS unavailable ({error})."));
            None
        }
    }
}

/// Checks that a requested CPU belongs to the process affinity set.
pub fn validate_rt_cpu(cpu: usize, allowed: &[usize]) -> std::result::Result<(), String> {
    if allowed.contains(&cpu) {
        return Ok(());
    }
    Err(format!(
        "--rt-cpu {cpu}: CPU {cpu} is not available to this process (allowed: {}).",
        format_cpu_list(allowed)
    ))
}

/// CPUs this process is allowed to run on, from `sched_getaffinity`.
pub fn allowed_cpus() -> Vec<usize> {
    // SAFETY: cpu_set_t is a plain C bit set; zeroing gives a valid empty set.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: pid 0 targets the calling process, the buffer is sized for
    // cpu_set_t, and the kernel writes at most cpusetsize bytes.
    let result =
        unsafe { libc::sched_getaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &mut set) };
    if result != 0 {
        return Vec::new();
    }
    (0..libc::CPU_SETSIZE as usize)
        .filter(|&cpu| {
            // SAFETY: cpu is within CPU_SETSIZE and set was filled by the kernel.
            unsafe { libc::CPU_ISSET(cpu, &set) }
        })
        .collect()
}

/// Outcome of comparing a requested `--rt-cpu` with the process CPU sets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RtCpuDecision {
    InProcessAffinity,
    AddToAffinity,
    Refused,
}

/// Decides what `--rt-cpu` needs for a CPU, from the process affinity, the
/// isolated CPUs and the online CPUs.
fn decide_rt_cpu(
    cpu: usize,
    allowed: &[usize],
    isolated: &[usize],
    online: &[usize],
) -> RtCpuDecision {
    if allowed.is_empty() {
        return RtCpuDecision::Refused;
    }
    if allowed.contains(&cpu) {
        return RtCpuDecision::InProcessAffinity;
    }
    if isolated.contains(&cpu) && online.contains(&cpu) {
        return RtCpuDecision::AddToAffinity;
    }
    RtCpuDecision::Refused
}

fn widened_affinity(cpu: usize, allowed: &[usize]) -> std::result::Result<Vec<usize>, String> {
    if cpu >= libc::CPU_SETSIZE as usize {
        return Err(format!("CPU {cpu} is outside CPU_SETSIZE"));
    }
    let mut cpus: Vec<usize> = allowed
        .iter()
        .copied()
        .filter(|&allowed_cpu| allowed_cpu < libc::CPU_SETSIZE as usize)
        .collect();
    cpus.push(cpu);
    cpus.sort_unstable();
    cpus.dedup();
    Ok(cpus)
}

fn add_cpu_to_affinity_with<F>(
    cpu: usize,
    allowed: &[usize],
    set_affinity: F,
) -> std::result::Result<(), String>
where
    F: FnOnce(&libc::cpu_set_t) -> std::result::Result<(), String>,
{
    let refuse = |error: String| {
        format!(
            "--rt-cpu {cpu}: CPU {cpu} is isolated, but this process cannot be moved to it ({error})."
        )
    };
    let cpus = widened_affinity(cpu, allowed).map_err(refuse)?;
    // SAFETY: cpu_set_t is a plain C bit set; zeroing gives a valid empty set.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    for &allowed_cpu in &cpus {
        // SAFETY: allowed_cpu is within CPU_SETSIZE and set is a valid local mask.
        unsafe { libc::CPU_SET(allowed_cpu, &mut set) };
    }
    set_affinity(&set).map_err(refuse)
}

fn sched_affinity_result(result: i32) -> std::io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Adds `cpu` to the calling thread's affinity mask, keeping `allowed`.
///
/// Called before any other thread exists, so later threads inherit the widened
/// mask. Returns the user-facing refusal when the CPU is out of range or the
/// kernel rejects the move.
fn add_cpu_to_affinity(cpu: usize, allowed: &[usize]) -> std::result::Result<(), String> {
    add_cpu_to_affinity_with(cpu, allowed, |set| {
        // SAFETY: pid 0 targets the calling thread, the buffer is sized for
        // cpu_set_t, and the mask was built from CPUs validated against CPU_SETSIZE.
        let result =
            unsafe { libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), set) };
        sched_affinity_result(result).map_err(|error| error.to_string())
    })
}

fn apply_rt_cpu_with(
    cpu: usize,
    allowed: &[usize],
    isolated: &[usize],
    online: &[usize],
) -> std::result::Result<(), String> {
    // An empty affinity means sched_getaffinity failed: widening it would pin
    // the process to the requested CPU alone.
    if allowed.is_empty() {
        return Err(format!(
            "--rt-cpu {cpu}: the CPUs available to this process cannot be read."
        ));
    }
    match decide_rt_cpu(cpu, allowed, isolated, online) {
        RtCpuDecision::InProcessAffinity => Ok(()),
        RtCpuDecision::AddToAffinity => add_cpu_to_affinity(cpu, allowed),
        RtCpuDecision::Refused => validate_rt_cpu(cpu, allowed),
    }
}

/// Accepts `--rt-cpu`: refuses a CPU outside the process affinity unless the
/// kernel isolated it and it is online, then adds that one CPU to the process
/// affinity before any thread starts.
pub fn apply_rt_cpu(cpu: usize) -> std::result::Result<(), String> {
    let root = SysRoot::default();
    apply_rt_cpu_with(
        cpu,
        &allowed_cpus(),
        &root.cpu_list("devices/system/cpu/isolated"),
        &root.cpu_list("devices/system/cpu/online"),
    )
}

/// Remembers the calling thread's CPU affinity so it can be restored later.
///
/// Called once from `main` before any thread is created.  The first call wins.
pub fn remember_original_affinity() {
    let cpus = allowed_cpus();
    if !cpus.is_empty() {
        let _ = ORIGINAL_AFFINITY.set(cpus);
    }
}

/// Restores the remembered affinity on the calling thread.
///
/// No-op when nothing was remembered or when the kernel refuses the change.
pub fn restore_original_affinity() {
    let Some(cpus) = ORIGINAL_AFFINITY.get() else {
        return;
    };
    // SAFETY: cpu_set_t is a plain C bit set; zeroing gives a valid empty set.
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() }; // The `<=` mutation below is equivalent: ORIGINAL_AFFINITY only contains CPUs below CPU_SETSIZE.
    for &cpu in cpus {
        if cpu < libc::CPU_SETSIZE as usize {
            // SAFETY: cpu is within CPU_SETSIZE and set is a valid local mask.
            unsafe { libc::CPU_SET(cpu, &mut set) };
        }
    }
    // SAFETY: pid 0 targets the calling thread, the buffer is sized for
    // cpu_set_t, and the mask was built from CPUs validated against CPU_SETSIZE.
    let _ = unsafe { libc::sched_setaffinity(0, std::mem::size_of::<libc::cpu_set_t>(), &set) };
}

static ORIGINAL_AFFINITY: OnceLock<Vec<usize>> = OnceLock::new();

/// What NeuralAmpModeler-rs reads of the machine, but with the CPUs it may choose from
/// given: Linux would leave out the isolated ones, and after a session, all
/// but the one that the audio thread was pinned to.
struct ChoiceOfCpus<'a, S> {
    system: &'a S,
    cpus: &'a [usize],
}

impl<S: SysfsTopologySource> SysfsTopologySource for ChoiceOfCpus<'_, S> {
    fn read_cpu_indices(&self) -> Vec<usize> {
        self.system.read_cpu_indices()
    }

    fn read_sysfs_string(&self, path: &str) -> Option<String> {
        self.system.read_sysfs_string(path)
    }

    fn get_allowed_cpus(&self) -> Vec<usize> {
        self.cpus.to_vec()
    }

    fn get_irq_counts(&self) -> HashMap<usize, u64> {
        self.system.get_irq_counts()
    }
}

/// The CPUs that the choice of the audio core depends on.
struct CpuSets {
    /// Those this program was started with.
    allowed: Vec<usize>,
    isolated: Vec<usize>,
    online: Vec<usize>,
}

impl CpuSets {
    fn read() -> Self {
        let root = SysRoot::default();
        Self {
            allowed: ORIGINAL_AFFINITY
                .get()
                .cloned()
                .unwrap_or_else(allowed_cpus),
            isolated: root.cpu_list("devices/system/cpu/isolated"),
            online: root.cpu_list("devices/system/cpu/online"),
        }
    }

    /// The CPUs that NeuralAmpModeler-rs may choose from.
    ///
    /// Linux leaves the isolated CPUs out of what a program starts with, so
    /// they are added, unless something else (`taskset`, a service) restricted
    /// this program further: that was somebody's choice.
    fn candidates(&self, requested: Option<usize>) -> Vec<usize> {
        let unrestricted = (self.online.iter())
            .filter(|cpu| !self.isolated.contains(cpu))
            .eq(&self.allowed);
        let isolated = self.isolated.iter().copied().filter(|cpu| {
            self.online.contains(cpu)
                && !self.allowed.contains(cpu)
                && requested.map_or(unrestricted, |requested| requested == *cpu)
        });
        self.allowed.iter().copied().chain(isolated).collect()
    }

    fn has_an_isolated_candidate(&self) -> bool {
        (self.candidates(None).iter()).any(|cpu| self.isolated.contains(cpu))
    }

    /// NeuralAmpModeler-rs's choice among `candidates`: an isolated CPU if there is one.
    fn choose<S: SysfsTopologySource>(
        &self,
        requested: Option<usize>,
        candidates: &[usize],
        system: &S,
    ) -> CpuSelectionReceipt {
        let source = ChoiceOfCpus {
            system,
            cpus: candidates,
        };
        let mut receipt = select_cpu_with_source(requested, &source);
        // The other threads stay off the isolated CPUs that are left.
        receipt
            .housekeeping_cpus
            .retain(|cpu| self.allowed.contains(cpu));
        receipt
    }

    /// Chooses the audio core and moves the audio thread to it with `pin`.
    ///
    /// The system may refuse an isolated core (a control group): NeuralAmpModeler-rs then
    /// chooses among the CPUs this program started with.
    fn pin_audio_core<S: SysfsTopologySource>(
        &self,
        requested: Option<usize>,
        system: &S,
        mut pin: impl FnMut(usize) -> std::result::Result<(), i32>,
    ) -> (CpuSelectionReceipt, std::result::Result<(), i32>) {
        let mut receipt = self.choose(requested, &self.candidates(requested), system);
        let mut pinned = pin(receipt.selected_cpu);
        if pinned.is_err() && !self.allowed.contains(&receipt.selected_cpu) {
            receipt = self.choose(None, &self.allowed, system);
            pinned = pin(receipt.selected_cpu);
        }
        (receipt, pinned)
    }
}

/// The core that Hardening on `AUTO` takes, when it applies.
pub(crate) fn auto_core(requested: Option<usize>) -> Option<usize> {
    let applies = Hardening::Auto.applies(requested);
    applies.then(|| predicted_audio_core(requested).selected_cpu)
}

/// The core that a hardened session would take.
pub(crate) fn predicted_audio_core(requested: Option<usize>) -> CpuSelectionReceipt {
    let sets = CpuSets::read();
    sets.choose(requested, &sets.candidates(requested), &SystemSysfsSource)
}

fn automatic_hardening_message(applies: bool) -> &'static str {
    if applies {
        "Hardening: AUTO, on for this CPU setup."
    } else {
        "Hardening: AUTO, off: no isolated CPU available."
    }
}

fn housekeeping_message(cpus: &[usize]) -> String {
    format!("Housekeeping CPUs: {}.", format_cpu_list(cpus))
}

/// What the memlock policy decided for this session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemoryLock {
    Lock,
    Skip,
    SkipWithNotice { limit_kib: u64 },
}

impl MemoryLock {
    /// Message to add to the report when memory is not locked because of a
    /// finite limit.
    fn notice(&self) -> Option<String> {
        match *self {
            Self::SkipWithNotice { limit_kib } => Some(format!(
                "Memory not locked: the memlock limit is {limit_kib} KiB; set it to unlimited to lock memory."
            )),
            Self::Lock | Self::Skip => None,
        }
    }
}

/// Decides whether `mlockall` may run.
///
/// `mlockall(MCL_CURRENT|MCL_FUTURE)` makes every later allocation count
/// against `RLIMIT_MEMLOCK`; with a finite limit a large model can fail to
/// allocate and abort the process.  Memory is therefore only locked when the
/// limit is unlimited, and the report says why it was skipped otherwise.
/// `--no-rt` disables the lock and says nothing.
fn memory_lock_decision(no_rt: bool, limit_bytes: Option<u64>) -> MemoryLock {
    if no_rt {
        return MemoryLock::Skip;
    }
    match limit_bytes {
        None => MemoryLock::Lock,
        Some(bytes) => MemoryLock::SkipWithNotice {
            limit_kib: bytes / 1024,
        },
    }
}

/// Current `RLIMIT_MEMLOCK`, or `None` when it is unlimited.
fn memlock_limit_bytes() -> Option<u64> {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: getrlimit writes the two limits of the current process into a
    // valid local struct.
    let result = unsafe { libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut limit) };
    if result != 0 {
        // The resource always exists; if the query fails, keep the historical
        // mlockall attempt rather than inventing a limit.
        return None;
    }
    (limit.rlim_cur != libc::RLIM_INFINITY).then_some(limit.rlim_cur)
}

/// Applies the real-time preparation: memory locking policy, THP, PM QoS and
/// CPU affinity.  Scheduling is left to [`promote`], which runs after the
/// streams are armed.
///
/// `hardening` is intentionally opt-in: THP and PM QoS are process/system-wide.
pub fn prepare(
    no_rt: bool,
    hardening: Hardening,
    cpu_sleep: CpuSleep,
    requested_cpu: Option<usize>,
    rt_status: &RtStatusFlags,
) -> RtReport {
    let mut messages = Vec::new();
    let automatic = hardening == Hardening::Auto;
    let hardening = hardening.applies(requested_cpu);
    if automatic {
        messages.push(automatic_hardening_message(hardening).to_string());
    }
    let mut hardening_steps = HardeningSteps::default();
    let memory_lock = memory_lock_decision(no_rt, if no_rt { None } else { memlock_limit_bytes() });
    let mlock = if memory_lock == MemoryLock::Lock {
        match mlockall_current() {
            Ok(()) => {
                messages.push("Memory locked (mlockall, NeuralAmpModeler-rs).".to_string());
                true
            }
            Err(error) => {
                messages.push(format!(
                    "Memory locking unavailable ({error}); check RLIMIT_MEMLOCK."
                ));
                false
            }
        }
    } else {
        false
    };
    if let Some(notice) = memory_lock.notice() {
        messages.push(notice);
    }

    if hardening {
        let thp = disable_thp();
        hardening_steps.record_step(HARDENING_THP, &thp);
        match thp {
            Ok(()) => messages.push("THP disabled (NeuralAmpModeler-rs).".to_string()),
            Err(error) => messages.push(format!("THP unchanged ({error}).")),
        }
    }

    let pm_qos = if hardening {
        limit_cpu_sleep(
            cpu_sleep,
            &mut hardening_steps,
            &mut messages,
            request_cpu_dma_latency,
        )
    } else {
        None
    };

    let mut housekeeping_cpus = Vec::new();
    let mut is_isolated = false;
    let mut nohz_full = false;
    let mut core_reason = None;
    let mut selection_reason = String::new();
    if hardening {
        let (receipt, affinity) =
            CpuSets::read().pin_audio_core(requested_cpu, &SystemSysfsSource, |cpu| {
                set_cpu_affinity(&[cpu], rt_status)
            });
        let cpu = receipt.selected_cpu;
        is_isolated = receipt.is_isolated;
        nohz_full = receipt.is_nohz_full;
        let reason = CoreReason::from_selection(&receipt.reason);
        core_reason = Some(reason);
        selection_reason = reason.label().to_string();
        housekeeping_cpus = receipt.housekeeping_cpus;
        hardening_steps.record_step(HARDENING_AFFINITY, &affinity);
        match affinity {
            Ok(()) => messages.push(format!(
                "Audio thread pinned to CPU {cpu} (NeuralAmpModeler-rs)."
            )),
            Err(error) => messages.push(format!("CPU affinity {cpu} unavailable (error {error}).")),
        }
        if !housekeeping_cpus.is_empty() {
            messages.push(housekeeping_message(&housekeeping_cpus));
        }
    } else {
        restore_original_affinity();
    }

    if no_rt {
        messages.push("Real-time disabled (--no-rt).".to_string());
    } else {
        // The request is announced before the promotion so the whole report can
        // be logged before the streams start.  A refusal is logged afterwards,
        // while the thread is still in SCHED_OTHER.
        messages.push(
            "SCHED_FIFO requested through NeuralAmpModeler-rs (configurable priority).".to_string(),
        );
    }

    // The loader already sets this; doing it here also covers a --no-rt run
    // where promote_sched_fifo() is not called.
    neural_amp_modeler_rs::rt_hardening::set_ftz_daz();

    let (policy, priority) = current_scheduling();
    RtReport {
        rt_enabled: false,
        policy,
        priority,
        mlock,
        hardening,
        hardening_succeeded: hardening_steps.succeeded,
        hardening_failed: hardening_steps.failed,
        housekeeping_cpus,
        is_isolated,
        nohz_full,
        core_reason,
        selection_reason,
        messages,
        pm_qos,
    }
}

/// Promotes the calling thread to SCHED_FIFO after the streams are armed.
///
/// The report is updated from the scheduling actually obtained, so the caller
/// publishes the real result without allocating.  On failure the thread stays
/// in `SCHED_OTHER` and the caller may log the returned error code.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn promote(
    report: &mut RtReport,
    no_rt: bool,
    requested_priority: i32,
    rt_status: &RtStatusFlags,
) -> std::result::Result<(), i32> {
    // A successful promotion must not keep the previous session's error.
    rt_status.rt_sched_err.store(0, Ordering::Relaxed);
    let result = if no_rt {
        Ok(())
    } else {
        promote_sched_fifo(requested_priority, rt_status)
    };
    let (policy, priority) = current_scheduling();
    report.policy = policy;
    report.priority = priority;
    report.rt_enabled = policy == libc::SCHED_FIFO || policy == libc::SCHED_RR;
    result
}

/// Notice raised when real-time scheduling was requested but not obtained.
pub const SCHED_FIFO_NOTICE: &str = "SCHED_FIFO unavailable: higher risk of xruns";

/// Publishes the scheduling a recovery actually obtained.
///
/// Called on the audio thread after the re-promotion: only atomic stores and
/// the lock-free notice, so it may run in SCHED_OTHER or in SCHED_FIFO.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn publish_scheduling_result(
    engine: &EngineShared,
    requested_fifo: bool,
    policy: i32,
    priority: i32,
) {
    engine
        .telemetry
        .rt_policy
        .store(policy.clamp(0, 255) as u8, Ordering::Relaxed);
    engine
        .telemetry
        .rt_priority
        .store(priority, Ordering::Relaxed);
    if !requested_fifo {
        return;
    }
    let real_time = policy == libc::SCHED_FIFO || policy == libc::SCHED_RR;
    if real_time {
        // Withdraw the warning a previous recovery raised: the thread has the
        // policy the notice was about.  Only this exact text is cleared, so a
        // notice from another source is left alone.
        engine
            .telemetry
            .notice
            .clear_if_equals(SCHED_FIFO_NOTICE.as_bytes());
    } else {
        engine.telemetry.notice.write(SCHED_FIFO_NOTICE.as_bytes());
    }
}

/// Reads the scheduling the thread actually obtained after a recovery and
/// publishes it, together with the promotion error (zero when the promotion
/// succeeded).  A refused re-promotion leaves the thread in `SCHED_OTHER` and
/// raises the usual notice, without writing to the Log.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub(crate) fn publish_recovery_scheduling(
    engine: &EngineShared,
    no_rt: bool,
    rt_status: &RtStatusFlags,
) {
    let (policy, priority) = current_scheduling();
    publish_scheduling_result(engine, !no_rt, policy, priority);
    let sched_err = if no_rt {
        0
    } else {
        rt_status.rt_sched_err.load(Ordering::Relaxed)
    };
    engine
        .telemetry
        .rt_sched_err
        .store(sched_err, Ordering::Relaxed);
}

/// The CPUs that the audio setup leaves to the calling thread, which is not the
/// audio thread.  They may change with each session.
#[derive(Default)]
pub struct Housekeeping {
    cpus: Vec<usize>,
}

impl Housekeeping {
    /// Moves the thread when the CPUs have changed since the last call.
    /// Without hardening, it may run anywhere again.
    pub fn follow(&mut self, engine: &EngineShared) {
        {
            let cpus = lock(&engine.housekeeping_cpus);
            if *cpus == self.cpus {
                return;
            }
            self.cpus.clone_from(&cpus);
        }
        if self.cpus.is_empty() {
            restore_original_affinity();
        } else {
            // NeuralAmpModeler-rs logs a refusal, and the thread then stays where it is.
            let _ = apply_housekeeping_affinity(&self.cpus);
        }
    }
}

/// Leaves FIFO for ALSA recovery work and restores it through the crate's
/// promotion path on drop.
pub struct RealtimeSuspend<'a> {
    restore: Option<(&'a RtStatusFlags, i32)>,
}

impl<'a> RealtimeSuspend<'a> {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn new(no_rt: bool, priority: i32, rt_status: &'a RtStatusFlags) -> Self {
        if no_rt {
            Self { restore: None }
        } else {
            set_normal_scheduling();
            Self {
                restore: Some((rt_status, priority)),
            }
        }
    }
}

impl Drop for RealtimeSuspend<'_> {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn drop(&mut self) {
        if let Some((rt_status, priority)) = self.restore {
            // Clear the previous error so a successful re-promotion publishes 0.
            rt_status.rt_sched_err.store(0, Ordering::Relaxed);
            let _ = promote_sched_fifo(priority, rt_status);
        }
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn set_normal_scheduling() {
    let parameter = libc::sched_param { sched_priority: 0 };
    // SAFETY: pid 0 means the calling thread; parameter is a valid local sched_param.
    unsafe {
        libc::sched_setscheduler(0, libc::SCHED_OTHER, &parameter);
    }
}

/// Restores `SCHED_OTHER` when dropped.
///
/// Declared after the duplex streams so it is destroyed before them: no ALSA
/// close can run under FIFO, including on an early return or a panic.
#[derive(Default)]
pub struct NormalSchedulingGuard;

impl NormalSchedulingGuard {
    pub fn new() -> Self {
        Self
    }
}

impl Drop for NormalSchedulingGuard {
    fn drop(&mut self) {
        set_normal_scheduling();
    }
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn current_scheduling() -> (i32, i32) {
    // SAFETY: pid 0 targets the calling thread and sched_getscheduler has no pointer output.
    let policy = unsafe { libc::sched_getscheduler(0) };
    // SAFETY: sched_param is a plain C struct; zeroing gives a valid initial value.
    let mut parameter: libc::sched_param = unsafe { std::mem::zeroed() };
    // SAFETY: pid 0 targets the calling thread and parameter is a valid writable local struct.
    let result = unsafe { libc::sched_getparam(0, &mut parameter) };
    let priority = if result == 0 {
        parameter.sched_priority
    } else {
        0
    };
    (policy, priority)
}

pub fn policy_label(policy: i32) -> &'static str {
    match policy {
        libc::SCHED_FIFO => "SCHED_FIFO",
        libc::SCHED_RR => "SCHED_RR",
        libc::SCHED_OTHER => "SCHED_OTHER",
        libc::SCHED_BATCH => "SCHED_BATCH",
        libc::SCHED_IDLE => "SCHED_IDLE",
        _ => "unknown",
    }
}

/// The calling thread's kernel thread ID (TID), the value `chrt -p` and
/// `perf` expect.  `pthread_self` is an opaque handle, not a TID.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn kernel_thread_id() -> i64 {
    // SAFETY: gettid has no preconditions and cannot fail.
    unsafe { libc::gettid() as i64 }
}

/// Publishes the calling thread's TID where the Audio page and `--metrics-json`
/// read it.  Called on the audio thread before the streams start.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn publish_kernel_thread_id(telemetry: &Telemetry) {
    telemetry
        .rt_tid
        .store(kernel_thread_id(), Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publishes_the_kernel_thread_id_of_the_test_thread() {
        let telemetry = std::sync::Arc::new(Telemetry::new());
        let published = std::sync::Arc::clone(&telemetry);
        let (expected, pthread) = std::thread::spawn(move || {
            publish_kernel_thread_id(&published);
            // SAFETY: gettid has no preconditions.
            let expected = unsafe { libc::gettid() } as i64;
            // SAFETY: pthread_self has no preconditions.
            let pthread = unsafe { libc::pthread_self() } as i64;
            (expected, pthread)
        })
        .join()
        .expect("tid thread");
        assert_eq!(telemetry.rt_tid.load(Ordering::Relaxed), expected);
        assert_ne!(
            expected, pthread,
            "pthread_self must not be reported as a TID"
        );
        let pid_max = std::fs::read_to_string("/proc/sys/kernel/pid_max").expect("pid_max");
        let pid_max: i64 = pid_max.trim().parse().expect("pid_max value");
        assert!(
            expected <= pid_max,
            "tid {expected} above pid_max {pid_max}"
        );
    }

    #[test]
    fn memory_lock_never_runs_without_real_time() {
        assert_eq!(memory_lock_decision(true, None), MemoryLock::Skip);
        assert_eq!(memory_lock_decision(true, Some(65_536)), MemoryLock::Skip);
        assert_eq!(memory_lock_decision(true, Some(65_536)).notice(), None);
    }

    #[test]
    fn memory_lock_runs_only_with_an_unlimited_limit() {
        assert_eq!(memory_lock_decision(false, None), MemoryLock::Lock);
    }

    #[test]
    fn finite_memlock_limit_is_reported_in_kib() {
        assert_eq!(
            memory_lock_decision(false, Some(8_388_608)),
            MemoryLock::SkipWithNotice { limit_kib: 8192 }
        );
        assert_eq!(
            memory_lock_decision(false, Some(65_536)),
            MemoryLock::SkipWithNotice { limit_kib: 64 }
        );
    }

    #[test]
    fn finite_memlock_notice_is_exact() {
        assert_eq!(
            memory_lock_decision(false, Some(8_388_608))
                .notice()
                .as_deref(),
            Some(
                "Memory not locked: the memlock limit is 8192 KiB; set it to unlimited to lock memory."
            )
        );
    }

    #[test]
    fn record_step_success_sets_only_its_bit_and_keeps_the_others() {
        let mut steps = HardeningSteps {
            succeeded: HARDENING_PM_QOS,
            failed: HARDENING_AFFINITY,
        };
        steps.record_step(HARDENING_THP, &Ok::<(), ()>(()));
        assert_eq!(steps.succeeded, HARDENING_PM_QOS | HARDENING_THP);
        assert_eq!(steps.failed, HARDENING_AFFINITY);
    }

    #[test]
    fn record_step_failure_sets_only_its_bit_and_keeps_the_others() {
        let mut steps = HardeningSteps {
            succeeded: HARDENING_PM_QOS,
            failed: HARDENING_AFFINITY,
        };
        steps.record_step(HARDENING_THP, &Err::<(), ()>(()));
        assert_eq!(steps.succeeded, HARDENING_PM_QOS);
        assert_eq!(steps.failed, HARDENING_AFFINITY | HARDENING_THP);
    }

    #[test]
    fn recovery_publication_without_real_time_reports_sched_other() {
        set_normal_scheduling();
        let engine = EngineShared::new();
        engine
            .telemetry
            .rt_policy
            .store(libc::SCHED_FIFO as u8, std::sync::atomic::Ordering::Relaxed);
        engine.telemetry.notice.clear();
        publish_recovery_scheduling(&engine, true, &RtStatusFlags::new());
        assert_eq!(
            engine
                .telemetry
                .rt_policy
                .load(std::sync::atomic::Ordering::Relaxed),
            libc::SCHED_OTHER as u8
        );
        assert_eq!(
            engine
                .telemetry
                .rt_priority
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(engine.telemetry.notice.read(), "");
    }

    #[test]
    fn recovery_publication_with_real_time_requested_reports_other_and_notices() {
        set_normal_scheduling();
        let engine = EngineShared::new();
        engine
            .telemetry
            .rt_policy
            .store(libc::SCHED_FIFO as u8, std::sync::atomic::Ordering::Relaxed);
        engine.telemetry.notice.clear();
        publish_recovery_scheduling(&engine, false, &RtStatusFlags::new());
        assert_eq!(
            engine
                .telemetry
                .rt_policy
                .load(std::sync::atomic::Ordering::Relaxed),
            libc::SCHED_OTHER as u8
        );
        assert_eq!(
            engine
                .telemetry
                .rt_priority
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(
            engine.telemetry.notice.read(),
            "SCHED_FIFO unavailable: higher risk of xruns"
        );
    }

    #[test]
    fn recovery_publishes_the_policy_actually_obtained() {
        let engine = EngineShared::new();
        engine.telemetry.notice.clear();
        publish_scheduling_result(&engine, true, libc::SCHED_OTHER, 0);
        assert_eq!(
            engine
                .telemetry
                .rt_policy
                .load(std::sync::atomic::Ordering::Relaxed),
            libc::SCHED_OTHER as u8
        );
        assert_eq!(
            engine
                .telemetry
                .rt_priority
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert_eq!(
            engine.telemetry.notice.read(),
            "SCHED_FIFO unavailable: higher risk of xruns"
        );

        engine.telemetry.notice.clear();
        publish_scheduling_result(&engine, true, libc::SCHED_FIFO, 70);
        assert_eq!(
            engine
                .telemetry
                .rt_policy
                .load(std::sync::atomic::Ordering::Relaxed),
            libc::SCHED_FIFO as u8
        );
        assert_eq!(
            engine
                .telemetry
                .rt_priority
                .load(std::sync::atomic::Ordering::Relaxed),
            70
        );
        assert_eq!(engine.telemetry.notice.read(), "");
    }

    #[test]
    fn recovery_publication_publishes_the_scheduling_error() {
        set_normal_scheduling();
        let engine = EngineShared::new();
        engine
            .telemetry
            .rt_sched_err
            .store(0, std::sync::atomic::Ordering::Relaxed);
        let rt_status = RtStatusFlags::new();
        rt_status
            .rt_sched_err
            .store(libc::EPERM, std::sync::atomic::Ordering::Relaxed);
        engine.telemetry.notice.clear();
        publish_recovery_scheduling(&engine, false, &rt_status);
        assert_eq!(
            engine
                .telemetry
                .rt_sched_err
                .load(std::sync::atomic::Ordering::Relaxed),
            libc::EPERM
        );
        assert_eq!(
            engine.telemetry.notice.read(),
            "SCHED_FIFO unavailable: higher risk of xruns"
        );

        rt_status
            .rt_sched_err
            .store(0, std::sync::atomic::Ordering::Relaxed);
        publish_recovery_scheduling(&engine, false, &rt_status);
        assert_eq!(
            engine
                .telemetry
                .rt_sched_err
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }

    #[test]
    fn a_successful_recovery_clears_the_scheduling_notice() {
        set_normal_scheduling();
        let engine = EngineShared::new();
        let rt_status = RtStatusFlags::new();
        // A refused recovery raises the notice: the test thread is in
        // SCHED_OTHER and no priority was obtained.
        publish_recovery_scheduling(&engine, false, &rt_status);
        assert_eq!(engine.telemetry.notice.read(), SCHED_FIFO_NOTICE);
        // A later recovery obtains real time; the notice it was about is gone.
        publish_scheduling_result(&engine, true, libc::SCHED_FIFO, 70);
        assert_eq!(engine.telemetry.notice.read(), "");
    }

    #[test]
    fn a_successful_recovery_keeps_a_notice_of_another_kind() {
        let engine = EngineShared::new();
        engine
            .telemetry
            .notice
            .write(b"DSP contract violation detected and contained.");
        publish_scheduling_result(&engine, true, libc::SCHED_FIFO, 70);
        assert_eq!(
            engine.telemetry.notice.read(),
            "DSP contract violation detected and contained."
        );
    }

    #[test]
    fn prepare_without_real_time_locks_nothing_and_says_nothing() {
        let rt_status = RtStatusFlags::new();
        let report = prepare(true, Hardening::Off, CpuSleep::Light, None, &rt_status);
        assert!(!report.mlock);
        assert!(
            !report
                .messages
                .iter()
                .any(|message| message.starts_with("Memory")),
            "unexpected memory message: {:?}",
            report.messages
        );
    }

    /// The soft `Max locked memory` limit, read from `/proc/self/limits`.
    fn proc_memlock_soft_limit() -> Option<u64> {
        let limits = std::fs::read_to_string("/proc/self/limits").expect("/proc/self/limits");
        let line = limits
            .lines()
            .find(|line| line.starts_with("Max locked memory"))
            .expect("Max locked memory line");
        let soft = line["Max locked memory".len()..]
            .split_whitespace()
            .next()
            .expect("soft limit");
        if soft == "unlimited" {
            None
        } else {
            Some(soft.parse().expect("limit in bytes"))
        }
    }

    #[test]
    fn memlock_limit_matches_proc_self_limits() {
        // getrlimit cannot fail for RLIMIT_MEMLOCK, so its error branch stays untested.
        assert_eq!(memlock_limit_bytes(), proc_memlock_soft_limit());
    }

    #[test]
    fn prepare_leaves_scheduling_to_promote() {
        set_normal_scheduling();
        let rt_status = RtStatusFlags::new();
        let before = current_scheduling();
        let report = prepare(true, Hardening::Off, CpuSleep::Light, None, &rt_status);
        let after = current_scheduling();
        assert_eq!(after, before);
        assert_eq!(after.0, libc::SCHED_OTHER);
        assert!(!report.rt_enabled);
    }

    #[test]
    fn promote_without_real_time_stays_in_sched_other() {
        set_normal_scheduling();
        let rt_status = RtStatusFlags::new();
        let mut report = prepare(true, Hardening::Off, CpuSleep::Light, None, &rt_status);
        assert_eq!(promote(&mut report, true, 70, &rt_status), Ok(()));
        assert_eq!(current_scheduling().0, libc::SCHED_OTHER);
        assert!(!report.rt_enabled);
    }

    #[test]
    fn policy_labels_cover_linux_policies() {
        assert_eq!(policy_label(libc::SCHED_FIFO), "SCHED_FIFO");
        assert_eq!(policy_label(libc::SCHED_OTHER), "SCHED_OTHER");
        assert_eq!(policy_label(12345), "unknown");
    }

    #[test]
    fn normal_scheduling_is_other() {
        set_normal_scheduling();
        assert_eq!(current_scheduling().0, libc::SCHED_OTHER);
    }

    #[test]
    fn current_scheduling_returns_a_priority() {
        let (policy, priority) = current_scheduling();
        assert!(policy >= 0);
        assert!((0..=99).contains(&priority));
    }

    #[test]
    fn rt_cpu_validation_accepts_a_cpu_in_the_set() {
        assert_eq!(validate_rt_cpu(3, &[0, 1, 2, 3, 8]), Ok(()));
    }

    #[test]
    fn rt_cpu_validation_rejects_a_cpu_outside_the_set() {
        assert_eq!(
            validate_rt_cpu(4, &[0, 1, 2, 3, 8]),
            Err("--rt-cpu 4: CPU 4 is not available to this process (allowed: 0-3,8).".to_string())
        );
    }

    #[test]
    fn rt_cpu_validation_reports_an_empty_set() {
        assert_eq!(
            validate_rt_cpu(0, &[]),
            Err("--rt-cpu 0: CPU 0 is not available to this process (allowed: ).".to_string())
        );
    }

    #[test]
    fn rt_cpu_decision_accepts_a_cpu_already_in_the_affinity() {
        assert_eq!(
            decide_rt_cpu(3, &[0, 1, 2, 3, 8], &[6, 7], &[0, 1, 2, 3, 8]),
            RtCpuDecision::InProcessAffinity
        );
    }

    #[test]
    fn rt_cpu_decision_adds_an_isolated_cpu_outside_the_affinity() {
        assert_eq!(
            decide_rt_cpu(6, &[0, 1, 2, 3, 4, 5], &[6, 7], &[0, 1, 2, 3, 4, 5, 6, 7]),
            RtCpuDecision::AddToAffinity
        );
    }

    #[test]
    fn rt_cpu_decision_refuses_an_isolated_offline_cpu() {
        assert_eq!(
            decide_rt_cpu(7, &[0, 1, 2, 3, 4, 5], &[6, 7], &[0, 1, 2, 3, 4, 5, 6]),
            RtCpuDecision::Refused
        );
    }

    #[test]
    fn rt_cpu_decision_refuses_a_cpu_neither_allowed_nor_isolated() {
        assert_eq!(
            decide_rt_cpu(4, &[0, 1, 2, 3], &[6, 7], &[0, 1, 2, 3, 4, 5, 6, 7]),
            RtCpuDecision::Refused
        );
        assert_eq!(
            validate_rt_cpu(4, &[0, 1, 2, 3]),
            Err("--rt-cpu 4: CPU 4 is not available to this process (allowed: 0-3).".to_string())
        );
    }

    #[test]
    fn rt_cpu_decision_refuses_an_empty_isolated_list() {
        assert_eq!(
            decide_rt_cpu(6, &[0, 1, 2, 3, 4, 5], &[], &[0, 1, 2, 3, 4, 5, 6]),
            RtCpuDecision::Refused
        );
    }

    #[test]
    fn rt_cpu_decision_refuses_an_unreadable_empty_affinity() {
        assert_eq!(
            decide_rt_cpu(6, &[], &[6, 7], &[0, 1, 2, 3, 4, 5, 6, 7]),
            RtCpuDecision::Refused
        );
    }

    #[test]
    fn adding_an_out_of_range_cpu_reports_the_isolated_failure_text() {
        let cpu = libc::CPU_SETSIZE as usize;
        assert_eq!(
            add_cpu_to_affinity(cpu, &[0]),
            Err(format!(
                "--rt-cpu {cpu}: CPU {cpu} is isolated, but this process cannot be moved to it (CPU {cpu} is outside CPU_SETSIZE)."
            ))
        );
    }

    #[test]
    fn widened_affinity_keeps_the_allowed_cpus_and_adds_one() {
        let size = libc::CPU_SETSIZE as usize;
        assert_eq!(widened_affinity(3, &[2, 0, 1, size]), Ok(vec![0, 1, 2, 3]));
        assert_eq!(widened_affinity(1, &[0, 1, 2]), Ok(vec![0, 1, 2]));
        for cpu in [size, size + 1] {
            assert_eq!(
                widened_affinity(cpu, &[0]),
                Err(format!("CPU {cpu} is outside CPU_SETSIZE"))
            );
        }
    }

    #[test]
    fn adding_an_isolated_cpu_reports_the_kernel_refusal() {
        assert_eq!(
            add_cpu_to_affinity_with(1, &[0], |_| Err(
                "Operation not permitted (os error 1)".to_string()
            )),
            Err(
                "--rt-cpu 1: CPU 1 is isolated, but this process cannot be moved to it (Operation not permitted (os error 1))."
                    .to_string()
            )
        );
        assert_eq!(add_cpu_to_affinity_with(1, &[0], |_| Ok(())), Ok(()));
    }

    #[test]
    fn sched_affinity_result_maps_success_and_failure() {
        assert!(sched_affinity_result(0).is_ok());
        assert!(sched_affinity_result(-1).is_err());
    }

    #[test]
    fn apply_rt_cpu_with_uses_the_decision_and_the_existing_text() {
        assert_eq!(
            apply_rt_cpu_with(3, &[0, 1, 2, 3, 8], &[6, 7], &[0, 1, 2, 3, 8]),
            Ok(())
        );
        assert_eq!(
            apply_rt_cpu_with(4, &[0, 1, 2, 3], &[6, 7], &[0, 1, 2, 3, 4, 5, 6, 7]),
            Err("--rt-cpu 4: CPU 4 is not available to this process (allowed: 0-3).".to_string())
        );
        assert_eq!(
            apply_rt_cpu_with(7, &[0, 1, 2, 3, 4, 5], &[6, 7], &[0, 1, 2, 3, 4, 5, 6]),
            Err("--rt-cpu 7: CPU 7 is not available to this process (allowed: 0-5).".to_string())
        );
        let size = libc::CPU_SETSIZE as usize;
        assert_eq!(
            apply_rt_cpu_with(size, &[0], &[size], &[size]),
            Err(format!(
                "--rt-cpu {size}: CPU {size} is isolated, but this process cannot be moved to it (CPU {size} is outside CPU_SETSIZE)."
            ))
        );
    }

    #[test]
    fn apply_rt_cpu_with_refuses_an_unreadable_empty_affinity() {
        let cpu = libc::CPU_SETSIZE as usize;
        assert_eq!(
            apply_rt_cpu_with(cpu, &[], &[cpu], &[cpu]),
            Err(format!(
                "--rt-cpu {cpu}: the CPUs available to this process cannot be read."
            ))
        );
    }

    #[test]
    fn apply_rt_cpu_refuses_a_cpu_outside_the_process_sets() {
        let cpu = libc::CPU_SETSIZE as usize;
        let error = apply_rt_cpu(cpu).expect_err("out-of-range CPU must be refused");
        assert!(
            error.starts_with(&format!(
                "--rt-cpu {cpu}: CPU {cpu} is not available to this process (allowed: "
            )),
            "{error}"
        );
    }

    #[test]
    fn housekeeping_message_uses_the_readable_cpu_list() {
        assert_eq!(
            housekeeping_message(&[0, 1, 4, 5, 6, 7]),
            "Housekeeping CPUs: 0-1,4-7."
        );
    }

    /// A machine with two threads per core, as far as NeuralAmpModeler-rs reads it.
    struct SmtMachine {
        cpus: usize,
        isolated: &'static str,
    }

    impl SysfsTopologySource for SmtMachine {
        fn read_cpu_indices(&self) -> Vec<usize> {
            (0..self.cpus).collect()
        }

        fn read_sysfs_string(&self, path: &str) -> Option<String> {
            if path.ends_with("/isolated") {
                return Some(self.isolated.to_string());
            }
            let cpu = path.split("/cpu/cpu").nth(1)?;
            let (cpu, file) = cpu.split_once('/')?;
            let first = cpu.parse::<usize>().ok()? & !1;
            (file == "topology/thread_siblings_list").then(|| format!("{first}-{}", first + 1))
        }

        fn get_allowed_cpus(&self) -> Vec<usize> {
            panic!("the choice of CPUs is given, not read")
        }

        /// Of the first threads, that of CPU 2 is the least interrupted.
        fn get_irq_counts(&self) -> HashMap<usize, u64> {
            HashMap::from([(0, 50), (2, 10), (4, 100)])
        }
    }

    fn sets(allowed: &[usize], isolated: &[usize], online: usize) -> CpuSets {
        CpuSets {
            allowed: allowed.to_vec(),
            isolated: isolated.to_vec(),
            online: (0..online).collect(),
        }
    }

    #[test]
    fn isolated_cpus_join_the_choice_of_an_unrestricted_program() {
        let started_with = |allowed: &[usize]| sets(allowed, &[6, 7], 8).candidates(None);
        assert_eq!(started_with(&[0, 1, 2, 3, 4, 5]), [0, 1, 2, 3, 4, 5, 6, 7]);
        // `taskset` chose: nothing to add.
        assert_eq!(started_with(&[0, 1, 2, 3]), [0, 1, 2, 3]);
        assert_eq!(started_with(&[0, 1, 2, 3, 4, 5, 6]), [0, 1, 2, 3, 4, 5, 6]);
        // CPU 7 is off, then no CPU is isolated.
        assert_eq!(sets(&[0, 1], &[2, 3], 3).candidates(None), [0, 1, 2]);
        assert_eq!(sets(&[0, 1], &[], 2).candidates(None), [0, 1]);
    }

    #[test]
    fn automatic_hardening_needs_an_isolated_cpu_or_a_request() {
        let auto = |cpu, sets: CpuSets| Hardening::Auto.applies_on(cpu, || sets);
        let ordinary = || sets(&[0, 1, 2, 3], &[], 4);
        let prepared = || sets(&[0, 1], &[2, 3], 4);
        assert!(!auto(None, ordinary()));
        assert!(auto(Some(1), ordinary()));
        assert!(auto(None, prepared()));
        // `taskset` keeps the program off the isolated CPUs, or puts it there.
        assert!(!auto(None, sets(&[0], &[2, 3], 4)));
        assert!(auto(None, sets(&[2], &[2, 3], 4)));
        // The other two do not even look.
        let unread = || -> CpuSets { panic!("read for nothing") };
        assert!(Hardening::On.applies_on(None, unread));
        assert!(!Hardening::Off.applies_on(Some(1), unread));
    }

    #[test]
    fn automatic_hardening_takes_the_requested_core() {
        for cpu in CpuSets::read().allowed {
            assert_eq!(auto_core(Some(cpu)), Some(cpu));
        }
        assert_eq!(auto_core(None).is_some(), Hardening::Auto.applies(None));
    }

    #[test]
    fn hardening_has_three_names_in_a_loop() {
        let mut hardening = Hardening::default();
        for label in ["AUTO", "ON", "OFF"] {
            assert_eq!(hardening.label(), label);
            assert_eq!(Hardening::from_name(&label.to_lowercase()), Some(hardening));
            hardening = hardening.next();
        }
        assert_eq!(hardening, Hardening::Auto);
        assert_eq!(Hardening::from_name("maybe"), None);
        assert_eq!(
            automatic_hardening_message(false),
            "Hardening: AUTO, off: no isolated CPU available."
        );
        assert!(automatic_hardening_message(true).contains("on for this"));
    }

    #[test]
    fn a_requested_isolated_cpu_joins_the_choice_alone() {
        let ordinary = [0, 1, 2, 3, 4, 5];
        let request = |cpu| sets(&ordinary, &[6, 7], 8).candidates(Some(cpu));
        assert_eq!(request(7), [0, 1, 2, 3, 4, 5, 7]);
        assert_eq!(request(3), ordinary);
        assert_eq!(sets(&[0], &[6, 7], 8).candidates(Some(6)), [0, 6]);
        assert_eq!(sets(&[0], &[6, 7], 7).candidates(Some(7)), [0]);
    }

    #[test]
    fn the_audio_core_is_an_isolated_one_when_there_is_one() {
        let machine = SmtMachine {
            cpus: 8,
            isolated: "6-7",
        };
        let sets = sets(&[0, 1, 2, 3, 4, 5], &[6, 7], 8);
        let pinned = |requested| {
            let (receipt, result) = sets.pin_audio_core(requested, &machine, |_| Ok(()));
            assert_eq!(result, Ok(()));
            assert_eq!(receipt.housekeeping_cpus, [0, 1, 2, 3, 4, 5]);
            let reason = CoreReason::from_selection(&receipt.reason);
            (receipt.selected_cpu, receipt.is_isolated, reason)
        };
        assert_eq!(pinned(None), (6, true, CoreReason::FullyIsolated));
        assert_eq!(pinned(Some(7)), (7, true, CoreReason::ExplicitCli));
    }

    #[test]
    fn the_other_threads_stay_off_every_isolated_cpu() {
        let machine = SmtMachine {
            cpus: 8,
            isolated: "4-7",
        };
        let sets = sets(&[0, 1, 2, 3], &[4, 5, 6, 7], 8);
        let receipt = sets.choose(None, &sets.candidates(None), &machine);
        assert_eq!(receipt.selected_cpu, 6);
        assert_eq!(receipt.housekeeping_cpus, [0, 1, 2, 3]);
    }

    #[test]
    fn a_refused_isolated_core_leaves_the_choice_among_the_others() {
        let machine = SmtMachine {
            cpus: 8,
            isolated: "6-7",
        };
        let sets = sets(&[0, 1, 2, 3, 4, 5], &[6, 7], 8);
        let mut asked = Vec::new();
        let (receipt, result) = sets.pin_audio_core(None, &machine, |cpu| {
            asked.push(cpu);
            if cpu == 6 {
                Err(libc::EINVAL)
            } else {
                Ok(())
            }
        });
        assert_eq!((asked, result), (vec![6, 2], Ok(())));
        assert_eq!(receipt.selected_cpu, 2);
        assert!(!receipt.is_isolated);
        assert_eq!(receipt.topology.len(), 8, "every CPU of the machine");

        // A CPU of ours that is refused is not asked for twice.
        let mut asked = Vec::new();
        let (_, result) = sets.pin_audio_core(Some(2), &machine, |cpu| {
            asked.push(cpu);
            Err(libc::EPERM)
        });
        assert_eq!((asked, result), (vec![2], Err(libc::EPERM)));
    }

    #[test]
    fn a_second_session_chooses_among_the_same_cpus() {
        std::thread::spawn(|| {
            remember_original_affinity();
            let rt_status = RtStatusFlags::new();
            let session = || {
                let report = prepare(true, Hardening::On, CpuSleep::Deep, None, &rt_status);
                assert_eq!(
                    report.hardening_succeeded & HARDENING_AFFINITY,
                    HARDENING_AFFINITY
                );
                let named = (report.messages.iter())
                    .any(|message| message.starts_with("Housekeeping CPUs: "));
                assert_eq!(named, !report.housekeeping_cpus.is_empty());
                (allowed_cpus(), report.housekeeping_cpus)
            };
            let first = session();
            assert_eq!(first.0.len(), 1, "pinned");
            assert_eq!(session(), first);
        })
        .join()
        .expect("the thread of two sessions");
    }

    #[test]
    fn restore_original_affinity_undoes_a_pin() {
        std::thread::spawn(|| {
            remember_original_affinity();
            let original = allowed_cpus();
            let allowed = allowed_cpus();
            if allowed.len() < 2 {
                eprintln!("only one CPU is allowed; skipping the pin");
                restore_original_affinity();
                assert_eq!(allowed_cpus(), original);
                return;
            }
            let rt_status = RtStatusFlags::new();
            set_cpu_affinity(&[allowed[0]], &rt_status).expect("pin the test thread");
            assert_ne!(allowed_cpus(), original);
            restore_original_affinity();
            assert_eq!(allowed_cpus(), original);
        })
        .join()
        .expect("affinity test thread");
    }

    #[test]
    fn the_other_threads_follow_the_cpus_left_by_each_session() {
        std::thread::spawn(|| {
            remember_original_affinity();
            let original = allowed_cpus();
            let engine = EngineShared::new();
            let mut housekeeping = Housekeeping::default();
            housekeeping.follow(&engine);
            assert_eq!(allowed_cpus(), original);
            for cpu in [original[0], original[original.len() - 1]] {
                *lock(&engine.housekeeping_cpus) = vec![cpu];
                housekeeping.follow(&engine);
                assert_eq!(allowed_cpus(), [cpu]);
            }
            lock(&engine.housekeeping_cpus).clear();
            housekeeping.follow(&engine);
            assert_eq!(allowed_cpus(), original);
        })
        .join()
        .expect("housekeeping affinity test thread");
    }

    #[test]
    fn hardening_bit_flags_use_the_literal_values() {
        assert_eq!(HARDENING_THP, 1);
        assert_eq!(HARDENING_PM_QOS, 2);
        assert_eq!(HARDENING_AFFINITY, 4);
        assert_eq!(HARDENING_ALL, 7);
    }

    #[test]
    fn policy_labels_cover_every_linux_policy() {
        assert_eq!(policy_label(libc::SCHED_FIFO), "SCHED_FIFO");
        assert_eq!(policy_label(libc::SCHED_RR), "SCHED_RR");
        assert_eq!(policy_label(libc::SCHED_OTHER), "SCHED_OTHER");
        assert_eq!(policy_label(libc::SCHED_BATCH), "SCHED_BATCH");
        assert_eq!(policy_label(libc::SCHED_IDLE), "SCHED_IDLE");
        assert_eq!(policy_label(-1), "unknown");
    }

    #[test]
    fn promote_without_real_time_clears_the_previous_scheduling_error() {
        set_normal_scheduling();
        let rt_status = RtStatusFlags::new();
        rt_status
            .rt_sched_err
            .store(libc::EPERM, std::sync::atomic::Ordering::Relaxed);
        let mut report = prepare(true, Hardening::Off, CpuSleep::Light, None, &rt_status);
        assert_eq!(promote(&mut report, true, 70, &rt_status), Ok(()));
        assert_eq!(
            rt_status
                .rt_sched_err
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
        assert!(!report.rt_enabled);
        assert_eq!(report.policy, libc::SCHED_OTHER);
    }

    #[test]
    fn a_cpu_sleep_goes_by_the_same_name_everywhere() {
        for (sleep, name, label, next) in [
            (CpuSleep::None, "none", "NONE", CpuSleep::Light),
            (CpuSleep::Light, "light", "LIGHT", CpuSleep::Deep),
            (CpuSleep::Deep, "deep", "DEEP", CpuSleep::None),
        ] {
            assert_eq!(CpuSleep::from_name(name), Some(sleep));
            assert_eq!(serde_json::to_value(sleep).expect("name"), name);
            let read: CpuSleep = serde_json::from_value(name.into()).expect("sleep");
            assert_eq!(read, sleep);
            assert_eq!(sleep.label(), label);
            assert_eq!(sleep.deeper(), next);
        }
        assert_eq!(CpuSleep::from_name("LIGHT"), None);
        let later: CpuSleep = serde_json::from_value("c1e".into()).expect("sleep");
        assert_eq!(later, CpuSleep::Light);
    }

    /// What `limit_cpu_sleep` asks for, keeps, records and says.
    fn sleep_request(
        sleep: CpuSleep,
        granted: bool,
    ) -> (Option<u32>, Option<u32>, HardeningSteps, String) {
        let mut asked = None;
        let mut steps = HardeningSteps::default();
        let mut messages = Vec::new();
        let guard = limit_cpu_sleep(sleep, &mut steps, &mut messages, |latency_us| {
            asked = Some(latency_us);
            if granted {
                Ok(latency_us)
            } else {
                Err(std::io::Error::from_raw_os_error(libc::EACCES))
            }
        });
        assert_eq!(messages.len(), 1);
        (asked, guard, steps, messages.remove(0))
    }

    #[test]
    fn cpu_sleep_asks_for_two_microseconds_for_none_or_for_nothing() {
        let (asked, guard, steps, message) = sleep_request(CpuSleep::Light, true);
        assert_eq!((asked, guard), (Some(2), Some(2)));
        assert_eq!((steps.succeeded, steps.failed), (HARDENING_PM_QOS, 0));
        assert_eq!(
            message,
            "CPU sleep: LIGHT (PM QoS, 2 µs, NeuralAmpModeler-rs)."
        );

        let (asked, guard, steps, message) = sleep_request(CpuSleep::None, true);
        assert_eq!((asked, guard), (Some(0), Some(0)));
        assert_eq!((steps.succeeded, steps.failed), (HARDENING_PM_QOS, 0));
        assert_eq!(
            message,
            "CPU sleep: NONE (PM QoS, 0 µs, NeuralAmpModeler-rs)."
        );

        let (asked, guard, steps, message) = sleep_request(CpuSleep::Deep, true);
        assert_eq!((asked, guard), (None, None));
        assert_eq!((steps.succeeded, steps.failed), (0, 0));
        assert_eq!(message, "CPU sleep: DEEP, left to the system.");

        let (asked, guard, steps, message) = sleep_request(CpuSleep::Light, false);
        assert_eq!((asked, guard), (Some(2), None));
        assert_eq!((steps.succeeded, steps.failed), (0, HARDENING_PM_QOS));
        assert!(message.starts_with("PM QoS unavailable ("), "{message}");
    }

    #[test]
    fn prepare_without_real_time_reports_the_exact_report() {
        set_normal_scheduling();
        let rt_status = RtStatusFlags::new();
        let report = prepare(true, Hardening::Off, CpuSleep::Light, None, &rt_status);
        assert!(!report.rt_enabled);
        assert!(!report.mlock);
        assert!(!report.hardening);
        assert_eq!(report.hardening_succeeded, 0);
        assert_eq!(report.hardening_failed, 0);
        assert!(report.housekeeping_cpus.is_empty());
        assert!(!report.is_isolated);
        assert!(!report.nohz_full);
        assert!(report.core_reason.is_none());
        assert_eq!(report.selection_reason, "");
        assert_eq!(
            report.messages,
            vec!["Real-time disabled (--no-rt).".to_string()]
        );
        assert!(report.pm_qos.is_none());
        let (policy, priority) = current_scheduling();
        assert_eq!(report.policy, policy);
        assert_eq!(report.priority, priority);
    }

    #[test]
    fn set_normal_scheduling_leaves_batch_scheduling() {
        let parameter = libc::sched_param { sched_priority: 0 };
        // SAFETY: pid 0 targets the calling thread and parameter is a valid
        // local sched_param; SCHED_BATCH is unprivileged.
        let result = unsafe { libc::sched_setscheduler(0, libc::SCHED_BATCH, &parameter) };
        if result != 0 {
            eprintln!("SCHED_BATCH unavailable; skipping");
            return;
        }
        assert_eq!(current_scheduling().0, libc::SCHED_BATCH);
        set_normal_scheduling();
        assert_eq!(current_scheduling().0, libc::SCHED_OTHER);
    }

    #[test]
    fn normal_scheduling_guard_leaves_batch_scheduling() {
        let parameter = libc::sched_param { sched_priority: 0 };
        // SAFETY: pid 0 targets the calling thread and parameter is a valid
        // local sched_param; SCHED_BATCH is unprivileged.
        let result = unsafe { libc::sched_setscheduler(0, libc::SCHED_BATCH, &parameter) };
        if result != 0 {
            eprintln!("SCHED_BATCH unavailable; skipping");
            return;
        }
        assert_eq!(current_scheduling().0, libc::SCHED_BATCH);
        drop(NormalSchedulingGuard::new());
        assert_eq!(current_scheduling().0, libc::SCHED_OTHER);
    }

    fn proc_cpus_allowed_list() -> String {
        let status = std::fs::read_to_string("/proc/self/status").expect("/proc/self/status");
        status
            .lines()
            .find_map(|line| line.strip_prefix("Cpus_allowed_list:"))
            .map(|value| value.trim().to_string())
            .expect("Cpus_allowed_list in /proc/self/status")
    }

    #[test]
    fn allowed_cpus_matches_the_kernel_cpu_mask() {
        assert_eq!(format_cpu_list(&allowed_cpus()), proc_cpus_allowed_list());
    }
}
