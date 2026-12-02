//! Linux real-time setup, delegated to `NeuralAmpModeler-rs`.
//!
//! Scheduling, memory locking, DAZ/FTZ, THP, PM QoS and affinity are provided
//! by the crate's `rt-hardening` module.  This file only adapts them to the
//! TUI's fixed priority/no-RT policy and keeps the optional hardening behind a
//! runtime flag.

use std::sync::OnceLock;

use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::rt_hardening::{
    apply_housekeeping_affinity, disable_thp, mlockall_current, promote_sched_fifo,
    request_cpu_dma_latency, select_optimal_cpu_with_receipt, set_cpu_affinity, PmQosGuard,
};

use crate::shared::{lock, EngineShared};
use crate::system::parse::format_cpu_list;
use crate::system::rules::CoreReason;

pub struct RtReport {
    pub rt_enabled: bool,
    pub policy: i32,
    pub priority: i32,
    pub mlock: bool,
    pub hardening: bool,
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

/// Applies the crate's RT hardening and scheduler policy.
///
/// `hardening` is intentionally opt-in: THP and PM QoS are process/system-wide.
pub fn configure(
    no_rt: bool,
    requested_priority: i32,
    hardening: bool,
    requested_cpu: Option<usize>,
    rt_status: &RtStatusFlags,
) -> RtReport {
    let mut messages = Vec::new();
    let mlock = match mlockall_current() {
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
    };

    if hardening {
        match disable_thp() {
            Ok(()) => messages.push("THP disabled (nam-rs).".to_string()),
            Err(error) => messages.push(format!("THP unchanged ({error}).")),
        }
    }

    let pm_qos = if hardening {
        match request_cpu_dma_latency(0) {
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
                match set_cpu_affinity(&[cpu], rt_status) {
                    Ok(()) => messages.push(format!("Audio thread pinned to CPU {cpu} (nam-rs).")),
                    Err(error) => {
                        messages.push(format!("CPU affinity {cpu} unavailable (error {error})."))
                    }
                }
                if !housekeeping_cpus.is_empty() {
                    messages.push(housekeeping_message(&housekeeping_cpus));
                }
            }
            None => messages.push("no eligible CPU for affinity".to_string()),
        }
    } else {
        restore_original_affinity();
    }

    if no_rt {
        messages.push("Real-time disabled (--no-rt).".to_string());
    } else {
        match promote_sched_fifo(requested_priority, rt_status) {
            Ok(()) => messages
                .push("SCHED_FIFO requested through nam-rs (configurable priority).".to_string()),
            Err(error) => messages.push(format!(
                "SCHED_FIFO unavailable (error {error}); using normal scheduling."
            )),
        }
    }

    // The loader already sets this; doing it here also covers a --no-rt run
    // where promote_sched_fifo() is not called.
    neural_amp_modeler_rs::rt_hardening::set_ftz_daz();

    let (policy, priority) = current_scheduling();
    let rt_enabled = policy == libc::SCHED_FIFO || policy == libc::SCHED_RR;
    RtReport {
        rt_enabled,
        policy,
        priority,
        mlock,
        hardening,
        housekeeping_cpus,
        is_isolated,
        nohz_full,
        core_reason,
        selection_reason,
        messages,
        pm_qos,
    }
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
    fn drop(&mut self) {
        if let Some((rt_status, priority)) = self.restore {
            let _ = promote_sched_fifo(priority, rt_status);
        }
    }
}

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

#[cfg(test)]
mod tests {
    use super::*;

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
