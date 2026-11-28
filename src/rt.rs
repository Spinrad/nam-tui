//! Linux real-time setup, delegated to `NeuralAmpModeler-rs`.
//!
//! Scheduling, memory locking, DAZ/FTZ, THP, PM QoS and affinity are provided
//! by the crate's `rt-hardening` module.  This file only adapts them to the
//! TUI's fixed priority/no-RT policy and keeps the optional hardening behind a
//! runtime flag.

use neural_amp_modeler_rs::common::spsc::RtStatusFlags;
use neural_amp_modeler_rs::rt_hardening::{
    apply_housekeeping_affinity, disable_thp, mlockall_current, promote_sched_fifo,
    request_cpu_dma_latency, select_optimal_cpu_with_receipt, set_cpu_affinity, PmQosGuard,
};

use crate::shared::{lock, EngineShared};

pub struct RtReport {
    pub rt_enabled: bool,
    pub policy: i32,
    pub priority: i32,
    pub mlock: bool,
    pub hardening: bool,
    pub housekeeping_cpus: Vec<usize>,
    pub is_isolated: bool,
    pub selection_reason: String,
    pub messages: Vec<String>,
    /// Kept alive by the session; dropping it revokes the PM QoS request.
    pub pm_qos: Option<PmQosGuard>,
}

/// Applies the crate's RT hardening and scheduler policy.
///
/// `hardening` is intentionally opt-in: THP and PM QoS are process/system-wide.
pub fn configure(
    no_rt: bool,
    requested_priority: i32,
    hardening: bool,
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
    let mut selection_reason = String::new();
    if hardening {
        match select_optimal_cpu_with_receipt(None) {
            Some(receipt) => {
                let cpu = receipt.selected_cpu;
                is_isolated = receipt.is_isolated;
                selection_reason = format!("{:?}", receipt.reason);
                housekeeping_cpus = receipt.housekeeping_cpus;
                match set_cpu_affinity(&[cpu], rt_status) {
                    Ok(()) => messages.push(format!("Audio thread pinned to CPU {cpu} (nam-rs).")),
                    Err(error) => {
                        messages.push(format!("CPU affinity {cpu} unavailable (error {error})."))
                    }
                }
                if !housekeeping_cpus.is_empty() {
                    messages.push(format!("CPU housekeeping: {:?}.", housekeeping_cpus));
                }
            }
            None => messages.push("no eligible CPU for affinity".to_string()),
        }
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
        _ => "inconnu",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_labels_cover_linux_policies() {
        assert_eq!(policy_label(libc::SCHED_FIFO), "SCHED_FIFO");
        assert_eq!(policy_label(libc::SCHED_OTHER), "SCHED_OTHER");
        assert_eq!(policy_label(12345), "inconnu");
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
}
