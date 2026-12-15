//! Linux real-time setup, delegated to `NeuralAmpModeler-rs`.
//!
//! Scheduling, memory locking, DAZ/FTZ, THP, PM QoS and affinity are provided
//! by the crate's `rt-hardening` module.  This file only adapts them to the
//! TUI's fixed priority/no-RT policy and keeps the optional hardening behind a
//! runtime flag.

use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::rt_hardening::{
    apply_housekeeping_affinity, disable_thp, mlockall_current, promote_sched_fifo,
    request_cpu_dma_latency, select_optimal_cpu_with_receipt, set_cpu_affinity, PmQosGuard,
};

use crate::shared::{lock, EngineShared};
use crate::system::parse::format_cpu_list;
use crate::system::rules::CoreReason;
use crate::telemetry::Telemetry;

/// Bits for the hardening steps reported in the Audio page "Applied" line.
pub const HARDENING_THP: u8 = 1;
pub const HARDENING_PM_QOS: u8 = 1 << 1;
pub const HARDENING_AFFINITY: u8 = 1 << 2;
pub const HARDENING_ALL: u8 = HARDENING_THP | HARDENING_PM_QOS | HARDENING_AFFINITY;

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

    /// Records a step that failed before producing a result.
    fn record_failure(&mut self, step: u8) {
        self.failed |= step;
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
    let mut set: libc::cpu_set_t = unsafe { std::mem::zeroed() };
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

/// The validated CLI value, in the form nam-rs expects.
fn selection_cpu(requested: Option<usize>) -> Option<usize> {
    requested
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
    hardening: bool,
    requested_cpu: Option<usize>,
    rt_status: &RtStatusFlags,
) -> RtReport {
    let mut messages = Vec::new();
    let mut hardening_steps = HardeningSteps::default();
    let memory_lock = memory_lock_decision(no_rt, if no_rt { None } else { memlock_limit_bytes() });
    let mlock = if memory_lock == MemoryLock::Lock {
        match mlockall_current() {
            Ok(()) => {
                messages.push("Memory locked (mlockall, nam-rs).".to_string());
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
            Ok(()) => messages.push("THP disabled (nam-rs).".to_string()),
            Err(error) => messages.push(format!("THP unchanged ({error}).")),
        }
    }

    let pm_qos = if hardening {
        let result = request_cpu_dma_latency(0);
        hardening_steps.record_step(HARDENING_PM_QOS, &result);
        match result {
            Ok(guard) => {
                messages.push("PM QoS CPU DMA active (nam-rs).".to_string());
                Some(guard)
            }
            Err(error) => {
                messages.push(format!("PM QoS unavailable ({error})."));
                None
            }
        }
    } else {
        None
    };

    let mut housekeeping_cpus = Vec::new();
    let mut is_isolated = false;
    let mut nohz_full = false;
    let mut core_reason = None;
    let mut selection_reason = String::new();
    if hardening {
        match select_optimal_cpu_with_receipt(selection_cpu(requested_cpu)) {
            Some(receipt) => {
                let cpu = receipt.selected_cpu;
                is_isolated = receipt.is_isolated;
                nohz_full = receipt.is_nohz_full;
                let reason = CoreReason::from_selection(&receipt.reason);
                core_reason = Some(reason);
                selection_reason = reason.label().to_string();
                housekeeping_cpus = receipt.housekeeping_cpus;
                let affinity = set_cpu_affinity(&[cpu], rt_status);
                hardening_steps.record_step(HARDENING_AFFINITY, &affinity);
                match affinity {
                    Ok(()) => messages.push(format!("Audio thread pinned to CPU {cpu} (nam-rs).")),
                    Err(error) => {
                        messages.push(format!("CPU affinity {cpu} unavailable (error {error})."))
                    }
                }
                if !housekeeping_cpus.is_empty() {
                    messages.push(housekeeping_message(&housekeeping_cpus));
                }
            }
            None => {
                messages.push("no eligible CPU for affinity".to_string());
                hardening_steps.record_failure(HARDENING_AFFINITY);
            }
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
        messages.push("SCHED_FIFO requested through nam-rs (configurable priority).".to_string());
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

/// Pins the calling not-RT thread to the housekeeping CPUs selected by the
/// audio setup. Returns false when hardening did not select any CPU.
pub fn pin_housekeeping(engine: &EngineShared) -> bool {
    let cpus = lock(&engine.housekeeping_cpus).clone();
    if cpus.is_empty() {
        restore_original_affinity();
        return false;
    }
    apply_housekeeping_affinity(&cpus).is_ok()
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
    fn record_failure_sets_only_its_bit_and_keeps_the_others() {
        let mut steps = HardeningSteps {
            succeeded: HARDENING_THP,
            failed: HARDENING_PM_QOS,
        };
        steps.record_failure(HARDENING_AFFINITY);
        assert_eq!(steps.succeeded, HARDENING_THP);
        assert_eq!(steps.failed, HARDENING_PM_QOS | HARDENING_AFFINITY);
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
        let report = prepare(true, false, None, &rt_status);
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
        let report = prepare(true, false, None, &rt_status);
        let after = current_scheduling();
        assert_eq!(after, before);
        assert_eq!(after.0, libc::SCHED_OTHER);
        assert!(!report.rt_enabled);
    }

    #[test]
    fn promote_without_real_time_stays_in_sched_other() {
        set_normal_scheduling();
        let rt_status = RtStatusFlags::new();
        let mut report = prepare(true, false, None, &rt_status);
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
    fn housekeeping_pin_is_a_noop_without_selection() {
        let engine = EngineShared::new();
        assert!(!pin_housekeeping(&engine));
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
    fn housekeeping_message_uses_the_readable_cpu_list() {
        assert_eq!(
            housekeeping_message(&[0, 1, 4, 5, 6, 7]),
            "Housekeeping CPUs: 0-1,4-7."
        );
    }

    #[test]
    fn rt_cpu_option_is_forwarded_to_the_selection() {
        assert_eq!(selection_cpu(Some(3)), Some(3));
        assert_eq!(selection_cpu(None), None);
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
    fn pin_housekeeping_without_cpus_restores_the_original_affinity() {
        std::thread::spawn(|| {
            remember_original_affinity();
            let original = allowed_cpus();
            let allowed = allowed_cpus();
            if allowed.len() >= 2 {
                let rt_status = RtStatusFlags::new();
                set_cpu_affinity(&[allowed[0]], &rt_status).expect("pin the test thread");
                assert_ne!(allowed_cpus(), original);
            } else {
                eprintln!("only one CPU is allowed; skipping the pin");
            }
            let engine = EngineShared::new();
            *lock(&engine.housekeeping_cpus) = Vec::new();
            assert!(!pin_housekeeping(&engine));
            assert_eq!(allowed_cpus(), original);
        })
        .join()
        .expect("housekeeping affinity test thread");
    }
}
