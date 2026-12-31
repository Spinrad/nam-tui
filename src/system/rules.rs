//! Pure status rules. Inputs are values, never file handles.

use neural_amp_modeler_rs::rt_hardening::CpuSelectionReason;

use super::parse::{format_cpu_list, try_parse_cpu_list, KernelConfig, KernelVersionTokens};
use super::{Permission, Scope, Status, SystemCheck};

fn actionable(status: Status) -> bool {
    matches!(status, Status::Hint | Status::Warn | Status::Fail)
}

fn check(
    id: &'static str,
    section: &'static str,
    status: Status,
    value: impl Into<String>,
    source: &'static str,
    recommendation_id: Option<&'static str>,
    scope: Scope,
) -> SystemCheck {
    let mut check = SystemCheck::new(id, section, status, value, source, Permission::User, scope);
    check.recommendation_id = if actionable(status) {
        recommendation_id
    } else {
        None
    };
    check
}

fn rec(id: &'static str, suffix: &str) -> Option<&'static str> {
    // The accepted ids are finite and written out explicitly.
    Some(match (id, suffix) {
        ("cmdline.isolcpus", "absent") => "isolcpus.absent",
        ("cmdline.isolcpus", "miss") => "isolcpus.miss",
        ("cmdline.nohz_full", "absent") => "nohz_full.absent",
        ("cmdline.nohz_full", "miss") => "nohz_full.miss",
        ("cmdline.rcu_nocbs", "absent") => "rcu_nocbs.absent",
        ("cmdline.rcu_nocbs", "miss") => "rcu_nocbs.miss",
        _ => return None,
    })
}

pub fn kernel_release(release: &str) -> SystemCheck {
    check(
        "kernel.release",
        "kernel",
        Status::Info,
        release,
        "/proc/sys/kernel/osrelease",
        None,
        Scope::Both,
    )
}

#[derive(Clone, Debug, Default)]
pub struct PreemptInput {
    pub realtime: Option<bool>,
    pub current: Option<String>,
    pub cmdline: Option<String>,
    pub version: Option<KernelVersionTokens>,
    pub config: Option<KernelConfig>,
}

fn preempt_status(mode: &str) -> Status {
    match mode {
        "full" | "lazy" | "rt" => Status::Ok,
        "voluntary" | "none" => Status::Warn,
        _ => Status::Unknown,
    }
}

pub fn kernel_preempt(input: &PreemptInput) -> SystemCheck {
    let mut resolved: Option<(String, &'static str)> = None;
    if input.realtime == Some(true) {
        resolved = Some(("rt".to_string(), "/sys/kernel/realtime"));
    }
    if resolved.is_none() {
        if let Some(mode) = input.current.as_deref().filter(|m| !m.trim().is_empty()) {
            resolved = Some((
                mode.trim().to_ascii_lowercase(),
                "/sys/kernel/debug/sched/preempt",
            ));
        }
    }
    if resolved.is_none() {
        if let Some(value) = input.cmdline.as_deref().and_then(|c| {
            c.split_whitespace()
                .find_map(|arg| arg.strip_prefix("preempt="))
        }) {
            resolved = Some((value.to_ascii_lowercase(), "/proc/cmdline"));
        }
    }
    if resolved.is_none() {
        if let Some(tokens) = &input.version {
            if tokens.rt {
                resolved = Some(("rt".to_string(), "/proc/sys/kernel/version"));
            } else if tokens.preempt && !tokens.dynamic {
                resolved = Some(("full".to_string(), "/proc/sys/kernel/version"));
            }
        }
    }
    if resolved.is_none() {
        if let Some(config) = &input.config {
            if let Some(mode) = &config.boot_mode {
                let value = if config.dynamic {
                    format!("{mode} (boot default)")
                } else {
                    mode.clone()
                };
                resolved = Some((value, "/boot/config"));
            }
        }
    }
    let (value, source) = resolved.unwrap_or_else(|| ("unknown".to_string(), "none"));
    let status = preempt_status(value.split_whitespace().next().unwrap_or("unknown"));
    let recommendation = if status == Status::Warn {
        Some("preempt.low")
    } else {
        None
    };
    check(
        "kernel.preempt",
        "kernel",
        status,
        value,
        source,
        recommendation,
        Scope::Both,
    )
}

pub fn kernel_clocksource(current: Option<&str>) -> SystemCheck {
    let source = "/sys/devices/system/clocksource/clocksource0/current_clocksource";
    let Some(name) = current.map(str::trim).filter(|name| !name.is_empty()) else {
        return check(
            "kernel.clocksource",
            "kernel",
            Status::Unknown,
            "unknown",
            source,
            None,
            Scope::Both,
        );
    };
    let (status, recommendation) = match name {
        "tsc" | "arch_sys_counter" => (Status::Ok, None),
        "hpet" | "acpi_pm" | "jiffies" | "refined-jiffies" => {
            (Status::Warn, Some("clocksource.slow"))
        }
        _ => (Status::Info, None),
    };
    check(
        "kernel.clocksource",
        "kernel",
        status,
        name,
        source,
        recommendation,
        Scope::Both,
    )
}

pub fn cmdline_isolation(
    id: &'static str,
    raw: Option<&str>,
    audio_core: Option<usize>,
    nohz_raw: Option<&str>,
) -> SystemCheck {
    let Some(raw) = raw else {
        return check(
            id,
            "kernel",
            Status::Hint,
            "absent",
            "/proc/cmdline",
            rec(id, "absent"),
            Scope::Both,
        );
    };
    let cpus = raw
        .split_once('=')
        .map(|(_, value)| try_parse_cpu_list(value).unwrap_or_default())
        .unwrap_or_default();
    let Some(core) = audio_core else {
        return check(
            id,
            "kernel",
            Status::Info,
            raw,
            "/proc/cmdline",
            None,
            Scope::Both,
        );
    };
    let all_cores = id == "cmdline.rcu_nocbs" && !raw.contains('=');
    let nohz_covers = nohz_raw
        .and_then(|value| value.split_once('='))
        .is_some_and(|(_, value)| {
            try_parse_cpu_list(value)
                .unwrap_or_default()
                .contains(&core)
        });
    if all_cores || cpus.contains(&core) || (id == "cmdline.rcu_nocbs" && nohz_covers) {
        check(
            id,
            "kernel",
            Status::Ok,
            raw,
            "/proc/cmdline",
            None,
            Scope::Both,
        )
    } else {
        check(
            id,
            "kernel",
            Status::Warn,
            raw,
            "/proc/cmdline",
            rec(id, "miss"),
            Scope::Both,
        )
    }
}

pub fn cmdline_threadirqs(present: bool, rt: bool) -> SystemCheck {
    let status = if present || rt {
        Status::Ok
    } else {
        Status::Hint
    };
    let value = if present {
        "present"
    } else if rt {
        "implied by PREEMPT_RT"
    } else {
        "absent"
    };
    check(
        "cmdline.threadirqs",
        "kernel",
        status,
        value,
        "/proc/cmdline",
        if status == Status::Hint {
            Some("threadirqs.absent")
        } else {
            None
        },
        Scope::Both,
    )
}

pub fn cmdline_info(id: &'static str, value: Option<&str>) -> SystemCheck {
    check(
        id,
        "kernel",
        Status::Info,
        value.unwrap_or("absent"),
        "/proc/cmdline",
        None,
        Scope::Both,
    )
}

#[derive(Clone, Debug, Default)]
pub struct GovernorInput {
    pub driver: Option<String>,
    pub governor: Option<String>,
    pub epp: Option<String>,
    /// CPU the values were read from; `None` means the audio core is unknown.
    pub cpu: Option<usize>,
}

pub fn cpu_governor(input: &GovernorInput) -> SystemCheck {
    let Some(governor) = input.governor.as_deref() else {
        return check(
            "cpu.governor",
            "cpu",
            Status::Unknown,
            "unknown",
            "/sys/devices/system/cpu/cpuN/cpufreq/scaling_governor",
            None,
            Scope::Both,
        );
    };
    let driver = input.driver.as_deref().unwrap_or("unknown");
    let active_driver = driver == "intel_pstate" || driver == "amd-pstate-epp";
    let status = match governor {
        "performance" => Status::Ok,
        "powersave" if active_driver => Status::Hint,
        "powersave" => Status::Warn,
        "schedutil" | "ondemand" | "conservative" => Status::Hint,
        _ => Status::Unknown,
    };
    let rec = match status {
        Status::Hint if governor == "powersave" => Some("governor.pstate_powersave"),
        Status::Hint => Some("governor.dynamic"),
        Status::Warn => Some("governor.powersave_min"),
        _ => None,
    };
    let mut value = format!("{governor} ({driver}) on CPU {}", input.cpu.unwrap_or(0));
    if let Some(epp) = input.epp.as_deref() {
        value.push_str(&format!(", epp {epp}"));
    }
    if input.cpu.is_none() {
        value.push_str(" (audio core unknown)");
    }
    check(
        "cpu.governor",
        "cpu",
        status,
        value,
        "/sys/devices/system/cpu/cpuN/cpufreq/scaling_governor",
        rec,
        Scope::Both,
    )
}

pub fn cpu_smt(disabled: Option<bool>, audio_siblings_isolated: bool) -> SystemCheck {
    let status = match disabled {
        Some(true) => Status::Ok,
        Some(false) if audio_siblings_isolated => Status::Ok,
        Some(false) => Status::Hint,
        None => Status::Unknown,
    };
    check(
        "cpu.smt",
        "cpu",
        status,
        match disabled {
            Some(true) => "off",
            Some(false) => "on",
            None => "unknown",
        },
        "/sys/devices/system/cpu/smt/active",
        if status == Status::Hint {
            Some("smt.sibling_busy")
        } else {
            None
        },
        Scope::Both,
    )
}

pub fn cpu_cstates(deepest: Option<(String, u32)>) -> SystemCheck {
    let value = deepest
        .map(|(name, latency)| format!("{name}, {latency} us exit latency"))
        .unwrap_or_else(|| "unknown".to_string());
    check(
        "cpu.cstates",
        "cpu",
        Status::Info,
        value,
        "/sys/devices/system/cpu/cpuN/cpuidle",
        None,
        Scope::Both,
    )
}

pub fn cpu_thp(selected: Option<&str>) -> SystemCheck {
    let status = match selected {
        Some("never" | "madvise") => Status::Ok,
        Some("always") => Status::Hint,
        _ => Status::Unknown,
    };
    check(
        "cpu.thp",
        "cpu",
        status,
        selected.unwrap_or("unknown"),
        "/sys/kernel/mm/transparent_hugepage/enabled",
        if status == Status::Hint {
            Some("thp.always")
        } else {
            None
        },
        Scope::Both,
    )
}

pub fn irq_vectors(vectors: &[u32], controller: &str) -> SystemCheck {
    let list = vectors
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    check(
        "irq.vectors",
        "irq",
        Status::Info,
        format!("IRQ {list} (controller {controller})"),
        "/sys/class/sound/cardN/device/irq",
        None,
        Scope::Both,
    )
}

pub fn irq_affinity(vectors: &[(u32, Vec<usize>)], audio_core: Option<usize>) -> SystemCheck {
    let Some(core) = audio_core else {
        return check(
            "irq.affinity",
            "irq",
            Status::Info,
            "audio core unknown",
            "/proc/irq/N/smp_affinity_list",
            None,
            Scope::Both,
        );
    };
    let hit = vectors.iter().any(|(_, cpus)| cpus.contains(&core));
    check(
        "irq.affinity",
        "irq",
        if hit { Status::Hint } else { Status::Ok },
        if hit {
            "can run on the audio core"
        } else {
            "not on the audio core"
        },
        "/proc/irq/N/smp_affinity_list",
        if hit { Some("irq.on_audio_core") } else { None },
        Scope::Both,
    )
}

pub fn irq_thread(vectors: &[(u32, Option<(i32, i32)>)]) -> SystemCheck {
    let all = vectors.iter().all(|(_, thread)| thread.is_some());
    let value = vectors
        .iter()
        .map(|(irq, thread)| match thread {
            Some((policy, priority)) => {
                let policy = match *policy {
                    libc::SCHED_FIFO => "FIFO".to_string(),
                    libc::SCHED_RR => "RR".to_string(),
                    libc::SCHED_OTHER => "OTHER".to_string(),
                    other => other.to_string(),
                };
                format!("IRQ {irq}: {policy} {priority}")
            }
            None => format!("IRQ {irq}: no thread"),
        })
        .collect::<Vec<_>>()
        .join("; ");
    check(
        "irq.thread",
        "irq",
        if all { Status::Ok } else { Status::Hint },
        value,
        "/proc/irq/N",
        if all { None } else { Some("irq.not_threaded") },
        Scope::Both,
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoreReason {
    FullyIsolated,
    ExplicitCli,
    ConservativeHeuristic,
}

impl CoreReason {
    pub fn from_selection(reason: &CpuSelectionReason) -> Self {
        match reason {
            CpuSelectionReason::ExplicitCli { .. } => Self::ExplicitCli,
            CpuSelectionReason::FullyIsolated { .. } => Self::FullyIsolated,
            _ => Self::ConservativeHeuristic,
        }
    }

    pub fn as_u8(self) -> u8 {
        match self {
            Self::FullyIsolated => 1,
            Self::ExplicitCli => 2,
            Self::ConservativeHeuristic => 3,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FullyIsolated => "isolated core",
            Self::ExplicitCli => "set with --rt-cpu",
            Self::ConservativeHeuristic => "chosen by heuristic",
        }
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::FullyIsolated),
            2 => Some(Self::ExplicitCli),
            3 => Some(Self::ConservativeHeuristic),
            _ => None,
        }
    }
}

pub fn rt_core(
    cpu: Option<usize>,
    reason: Option<CoreReason>,
    nohz: bool,
    housekeeping: &[usize],
) -> SystemCheck {
    let status = match reason {
        Some(CoreReason::FullyIsolated | CoreReason::ExplicitCli) => Status::Ok,
        Some(CoreReason::ConservativeHeuristic) => Status::Hint,
        None => Status::Unknown,
    };
    let reason = reason.map_or("unknown", CoreReason::label);
    let housekeeping = format_cpu_list(housekeeping);
    let housekeeping = if housekeeping.is_empty() {
        "?"
    } else {
        housekeeping.as_str()
    };
    let mut value = format!(
        "CPU {}, {reason}, housekeeping CPUs {housekeeping}",
        cpu.map_or_else(|| "?".to_string(), |c| c.to_string())
    );
    if nohz {
        value.push_str(", nohz_full");
    }
    check(
        "rt.core",
        "rt",
        status,
        value,
        "NeuralAmpModeler-rs",
        if status == Status::Hint {
            Some("core.heuristic")
        } else {
            None
        },
        Scope::Both,
    )
}

pub fn rt_rtprio(soft: Option<u64>, requested: i32) -> SystemCheck {
    let status = match soft {
        Some(value) if value == u64::MAX || value >= requested as u64 => Status::Ok,
        Some(_) => Status::Warn,
        None => Status::Unknown,
    };
    check(
        "rt.rtprio",
        "rt",
        status,
        soft.map_or_else(|| "unknown".to_string(), |v| v.to_string()),
        "getrlimit(RLIMIT_RTPRIO)",
        if status == Status::Warn {
            Some("rtprio.low")
        } else {
            None
        },
        Scope::Both,
    )
}

/// Memory is locked only when the limit is unlimited: a finite limit can
/// refuse a large allocation later.
pub(crate) fn memlock_status(soft: Option<u64>) -> Status {
    match soft {
        Some(value) if value == u64::MAX => Status::Ok,
        Some(_) => Status::Warn,
        None => Status::Unknown,
    }
}

pub fn rt_memlock(soft: Option<u64>) -> SystemCheck {
    let status = memlock_status(soft);
    check(
        "rt.memlock",
        "rt",
        status,
        soft.map_or_else(|| "unknown".to_string(), |v| v.to_string()),
        "getrlimit(RLIMIT_MEMLOCK)",
        if status == Status::Warn {
            Some("memlock.low")
        } else {
            None
        },
        Scope::Both,
    )
}

pub fn rt_mlockall(effective: bool) -> SystemCheck {
    check(
        "rt.mlockall",
        "rt",
        if effective { Status::Ok } else { Status::Warn },
        if effective { "locked" } else { "not locked" },
        "mlockall",
        if effective {
            None
        } else {
            Some("mlockall.failed")
        },
        Scope::TuiOnly,
    )
}

pub fn rt_mlockall_off() -> SystemCheck {
    check(
        "rt.mlockall",
        "rt",
        Status::Info,
        "off (--no-rt)",
        "mlockall",
        None,
        Scope::TuiOnly,
    )
}

pub fn rt_scheduler_off() -> SystemCheck {
    check(
        "rt.scheduler",
        "rt",
        Status::Info,
        "SCHED_OTHER (--no-rt)",
        "sched_getscheduler",
        None,
        Scope::TuiOnly,
    )
}

pub fn rt_scheduler(policy: Option<i32>) -> SystemCheck {
    let fifo = policy == Some(libc::SCHED_FIFO);
    check(
        "rt.scheduler",
        "rt",
        if fifo { Status::Ok } else { Status::Warn },
        if fifo { "SCHED_FIFO" } else { "other" },
        "sched_getscheduler",
        if fifo {
            None
        } else {
            Some("scheduler.not_fifo")
        },
        Scope::TuiOnly,
    )
}

pub fn sound_holder(open_streams: &[(u32, String)], self_pid: u32) -> SystemCheck {
    if open_streams.is_empty() {
        return check(
            "sound.holder",
            "sound",
            Status::Ok,
            "free",
            "/proc/asound/cardN/pcmNp/subN/status",
            None,
            Scope::Both,
        );
    }
    if open_streams.iter().all(|(pid, _)| *pid == self_pid) {
        return check(
            "sound.holder",
            "sound",
            Status::Ok,
            "used by nam-tui",
            "/proc/asound/cardN/pcmNp/subN/status",
            None,
            Scope::Both,
        );
    }
    if let Some((pid, name)) = open_streams.iter().find(|(pid, _)| *pid != self_pid) {
        return check(
            "sound.holder",
            "sound",
            Status::Fail,
            format!("used by {name} (pid {pid})"),
            "/proc/asound/cardN/pcmNp/subN/status",
            Some("card.busy"),
            Scope::Both,
        );
    }
    check(
        "sound.holder",
        "sound",
        Status::Ok,
        "free",
        "/proc/asound/cardN/pcmNp/subN/status",
        None,
        Scope::Both,
    )
}

pub fn sound_servers(servers: &[&str]) -> SystemCheck {
    let mut names = servers.to_vec();
    names.sort_unstable();
    check(
        "sound.servers",
        "sound",
        Status::Info,
        if names.is_empty() {
            "none".to_string()
        } else {
            format!("{} (running, not used by nam-tui)", names.join(","))
        },
        "/proc/*/comm",
        None,
        Scope::Both,
    )
}

#[cfg(test)]
pub const RULE_IDS: &[&str] = &[
    "kernel.release",
    "kernel.preempt",
    "kernel.clocksource",
    "cmdline.isolcpus",
    "cmdline.nohz_full",
    "cmdline.rcu_nocbs",
    "cmdline.threadirqs",
    "cmdline.mitigations",
    "cmdline.irqaffinity",
    "cpu.governor",
    "cpu.smt",
    "cpu.cstates",
    "cpu.thp",
    "irq.vectors",
    "irq.affinity",
    "irq.thread",
    "rt.core",
    "rt.rtprio",
    "rt.memlock",
    "rt.mlockall",
    "rt.scheduler",
    "sound.holder",
    "sound.servers",
];

pub const SECTION_IDS: &[&str] = &["kernel", "cpu", "irq", "rt", "sound"];

/// One check per rule, plus every actionable recommendation id.
#[cfg(test)]
pub fn sample_checks() -> Vec<SystemCheck> {
    let mut checks = vec![
        kernel_release("6.8.0"),
        kernel_preempt(&PreemptInput {
            current: Some("voluntary".into()),
            ..Default::default()
        }),
        kernel_clocksource(Some("hpet")),
        cmdline_isolation("cmdline.nohz_full", None, Some(2), None),
        cmdline_isolation("cmdline.nohz_full", Some("nohz_full=1"), Some(2), None),
        cmdline_isolation("cmdline.rcu_nocbs", None, Some(2), None),
        cmdline_isolation("cmdline.rcu_nocbs", Some("rcu_nocbs=1"), Some(2), None),
        cmdline_threadirqs(false, false),
        cmdline_info("cmdline.mitigations", None),
        cpu_governor(&GovernorInput {
            driver: Some("intel_pstate".into()),
            governor: Some("powersave".into()),
            epp: None,
            cpu: Some(2),
        }),
        cpu_governor(&GovernorInput {
            driver: Some("acpi-cpufreq".into()),
            governor: Some("schedutil".into()),
            epp: None,
            cpu: Some(2),
        }),
        cpu_governor(&GovernorInput {
            driver: Some("acpi-cpufreq".into()),
            governor: Some("powersave".into()),
            epp: None,
            cpu: Some(2),
        }),
        cpu_smt(Some(false), false),
        cpu_cstates(None),
        cpu_thp(Some("always")),
        irq_vectors(&[128], "0000:05:00.3"),
        irq_affinity(&[(128, vec![2])], Some(2)),
        irq_thread(&[(128, None)]),
        rt_core(
            Some(2),
            Some(CoreReason::ConservativeHeuristic),
            false,
            &[0],
        ),
        rt_rtprio(Some(1), 70),
        rt_memlock(Some(1)),
        rt_mlockall(false),
        rt_scheduler(Some(libc::SCHED_OTHER)),
        sound_holder(&[(11, "pipewire".into())], 10),
        sound_servers(&["pipewire"]),
    ];
    // Add the remaining missing recommendation families.
    checks.push(cmdline_isolation("cmdline.isolcpus", None, Some(2), None));
    checks.push(cmdline_isolation(
        "cmdline.isolcpus",
        Some("isolcpus=1"),
        Some(2),
        None,
    ));
    checks.push(cmdline_isolation(
        "cmdline.nohz_full",
        Some("nohz_full=1"),
        Some(2),
        None,
    ));
    checks.push(cmdline_isolation(
        "cmdline.rcu_nocbs",
        Some("rcu_nocbs=1"),
        Some(2),
        None,
    ));
    checks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::parse::{parse_debugfs_preempt, parse_kernel_config, parse_kernel_version};

    fn assert_recommendations(checks: &[SystemCheck]) {
        for check in checks {
            match check.status {
                Status::Ok | Status::Info | Status::Unknown => {
                    assert_eq!(check.recommendation_id, None, "{}", check.id)
                }
                Status::Hint | Status::Warn | Status::Fail => {
                    let id = check.recommendation_id.expect("actionable recommendation");
                    assert!(
                        crate::system::strings::text("recommendation", id).is_some(),
                        "{} -> missing table row {id}",
                        check.id
                    );
                }
            }
        }
    }

    #[test]
    fn core_reason_labels_match_the_system_page_text() {
        assert_eq!(CoreReason::FullyIsolated.label(), "isolated core");
        assert_eq!(CoreReason::ExplicitCli.label(), "set with --rt-cpu");
        assert_eq!(
            CoreReason::ConservativeHeuristic.label(),
            "chosen by heuristic"
        );
    }

    #[test]
    fn preempt_order_and_config_fallback() {
        let mut input = PreemptInput::default();
        assert_eq!(kernel_preempt(&input).status, Status::Unknown);

        input.realtime = Some(true);
        assert_eq!(kernel_preempt(&input).status, Status::Ok);

        input.realtime = None;
        input.current = parse_debugfs_preempt("none voluntary (full) lazy");
        assert_eq!(kernel_preempt(&input).status, Status::Ok);
        assert_eq!(kernel_preempt(&input).value, "full");

        input.current = None;
        input.cmdline = Some("quiet preempt=voluntary".into());
        assert_eq!(kernel_preempt(&input).status, Status::Warn);

        input.cmdline = None;
        input.version = Some(parse_kernel_version("#1 SMP PREEMPT_DYNAMIC"));
        input.config = Some(parse_kernel_config(include_str!(
            "fixtures/kernel_config_dynamic.txt"
        )));
        let check = kernel_preempt(&input);
        assert_eq!(check.status, Status::Warn);
        assert_eq!(check.value, "voluntary (boot default)");

        input.version = Some(KernelVersionTokens {
            rt: false,
            dynamic: true,
            preempt: true,
        });
        let dynamic = kernel_preempt(&input);
        assert_eq!(dynamic.status, Status::Warn);
        assert_eq!(dynamic.value, "voluntary (boot default)");

        input.version = Some(parse_kernel_version(include_str!(
            "fixtures/kernel_version_plain.txt"
        )));
        input.config = Some(KernelConfig {
            boot_mode: Some("full".into()),
            dynamic: false,
        });
        assert_eq!(kernel_preempt(&input).status, Status::Ok);
        assert_eq!(kernel_preempt(&input).value, "full");
    }

    #[test]
    fn isolation_and_rcu_nohz() {
        assert_eq!(
            cmdline_isolation("cmdline.isolcpus", None, Some(2), None).status,
            Status::Hint
        );
        assert_eq!(
            cmdline_isolation("cmdline.isolcpus", Some("isolcpus=1-2"), Some(2), None).status,
            Status::Ok
        );
        assert_eq!(
            cmdline_isolation("cmdline.isolcpus", Some("isolcpus=1"), Some(2), None).status,
            Status::Warn
        );
        assert_eq!(
            cmdline_isolation("cmdline.isolcpus", Some("isolcpus=1"), None, None).status,
            Status::Info
        );
        assert_eq!(
            cmdline_isolation("cmdline.rcu_nocbs", Some("rcu_nocbs"), Some(2), None).status,
            Status::Ok
        );
        assert_eq!(
            cmdline_isolation(
                "cmdline.rcu_nocbs",
                Some("rcu_nocbs=1"),
                Some(2),
                Some("nohz_full=2")
            )
            .status,
            Status::Ok
        );
        assert_eq!(
            cmdline_isolation("cmdline.rcu_nocbs", Some("rcu_nocbs=1"), Some(2), None).status,
            Status::Warn
        );
        assert_eq!(cmdline_threadirqs(false, false).status, Status::Hint);
        assert_eq!(cmdline_threadirqs(true, false).status, Status::Ok);
        assert_eq!(cmdline_threadirqs(false, true).status, Status::Ok);
    }

    #[test]
    fn threadirqs_matrix_including_preempt_rt() {
        let implied = cmdline_threadirqs(false, true);
        assert_eq!(implied.status, Status::Ok);
        assert_eq!(implied.value, "implied by PREEMPT_RT");
        assert_eq!(implied.recommendation_id, None);

        let present_on_rt = cmdline_threadirqs(true, true);
        assert_eq!(present_on_rt.status, Status::Ok);
        assert_eq!(present_on_rt.value, "present");
        assert_eq!(present_on_rt.recommendation_id, None);

        let absent = cmdline_threadirqs(false, false);
        assert_eq!(absent.status, Status::Hint);
        assert_eq!(absent.value, "absent");
        assert_eq!(absent.recommendation_id, Some("threadirqs.absent"));
    }

    #[test]
    fn governor_matrix() {
        let mut input = GovernorInput {
            driver: Some("intel_pstate".into()),
            governor: Some("powersave".into()),
            epp: Some("balance_performance".into()),
            cpu: Some(3),
        };
        let check = cpu_governor(&input);
        assert_eq!(check.status, Status::Hint);
        assert_eq!(
            check.value,
            "powersave (intel_pstate) on CPU 3, epp balance_performance"
        );
        input.cpu = None;
        assert_eq!(
            cpu_governor(&input).value,
            "powersave (intel_pstate) on CPU 0, epp balance_performance (audio core unknown)"
        );
        input.cpu = Some(3);
        input.driver = Some("amd-pstate".into());
        assert_eq!(cpu_governor(&input).status, Status::Warn);
        input.driver = Some("amd-pstate-epp".into());
        assert_eq!(cpu_governor(&input).status, Status::Hint);
        input.driver = Some("acpi-cpufreq".into());
        input.governor = Some("performance".into());
        assert_eq!(cpu_governor(&input).status, Status::Ok);
        input.governor = Some("schedutil".into());
        assert_eq!(cpu_governor(&input).status, Status::Hint);
        assert_eq!(
            cpu_governor(&GovernorInput::default()).status,
            Status::Unknown
        );
    }

    #[test]
    fn scopes_and_recommendations() {
        let checks = vec![
            kernel_release("6.8.0"),
            kernel_preempt(&PreemptInput::default()),
            cmdline_isolation("cmdline.isolcpus", None, Some(1), None),
            cmdline_info("cmdline.mitigations", None),
            cmdline_threadirqs(false, false),
            cpu_governor(&GovernorInput {
                driver: Some("intel_pstate".into()),
                governor: Some("powersave".into()),
                epp: None,
                cpu: Some(1),
            }),
            cpu_smt(Some(false), false),
            cpu_cstates(None),
            cpu_thp(Some("always")),
            irq_vectors(&[128], "0000:05:00.3"),
            irq_affinity(&[(128, vec![1])], Some(1)),
            irq_thread(&[(128, None)]),
            rt_core(Some(1), Some(CoreReason::FullyIsolated), true, &[0]),
            rt_rtprio(Some(70), 70),
            rt_memlock(Some(1)),
            rt_mlockall(false),
            rt_scheduler(Some(libc::SCHED_OTHER)),
            sound_holder(&[], 10),
            sound_servers(&[]),
        ];
        assert_recommendations(&checks);
        assert_eq!(checks[18].scope, Scope::Both);
        assert_eq!(rt_core(None, None, false, &[]).scope, Scope::Both);
        assert_eq!(rt_mlockall(true).scope, Scope::TuiOnly);
        assert_eq!(rt_scheduler(None).scope, Scope::TuiOnly);
        assert_eq!(cpu_smt(None, false).value, "unknown");
        assert_eq!(
            irq_thread(&[(16, Some((libc::SCHED_FIFO, 50))), (17, None)]).value,
            "IRQ 16: FIFO 50; IRQ 17: no thread"
        );
        assert_eq!(
            irq_affinity(&[(128, vec![1])], Some(1)).value,
            "can run on the audio core"
        );
        assert_eq!(
            irq_affinity(&[(128, vec![2])], Some(1)).value,
            "not on the audio core"
        );
        assert_eq!(
            irq_vectors(&[33, 34], "0000:05:00.3").value,
            "IRQ 33, 34 (controller 0000:05:00.3)"
        );
        assert_eq!(
            cpu_cstates(Some(("C10".into(), 890))).value,
            "C10, 890 us exit latency"
        );
        assert_eq!(
            sound_holder(&[(10, "nam-tui".into())], 10).value,
            "used by nam-tui"
        );
        assert_eq!(
            sound_holder(&[(11, "pipewire".into())], 10).value,
            "used by pipewire (pid 11)"
        );
        assert_eq!(
            sound_servers(&["pipewire", "jack"]).value,
            "jack,pipewire (running, not used by nam-tui)"
        );
    }

    #[test]
    fn recommendation_ids_are_explicit() {
        assert_eq!(
            cmdline_isolation("cmdline.isolcpus", None, Some(1), None).recommendation_id,
            Some("isolcpus.absent")
        );
        assert_eq!(
            kernel_preempt(&PreemptInput {
                current: Some("voluntary".into()),
                ..Default::default()
            })
            .recommendation_id,
            Some("preempt.low")
        );
        assert_eq!(
            kernel_preempt(&PreemptInput {
                current: Some("full".into()),
                ..Default::default()
            })
            .recommendation_id,
            None
        );
        assert_eq!(
            rt_core(Some(1), Some(CoreReason::ConservativeHeuristic), false, &[]).recommendation_id,
            Some("core.heuristic")
        );
        assert_eq!(
            rt_core(Some(1), Some(CoreReason::FullyIsolated), false, &[]).recommendation_id,
            None
        );
        assert_eq!(rt_rtprio(Some(1), 70).status, Status::Warn);
        assert_eq!(rt_rtprio(Some(1), 70).recommendation_id, Some("rtprio.low"));
        assert_eq!(rt_memlock(Some(1)).status, Status::Warn);
        assert_eq!(rt_memlock(Some(1)).recommendation_id, Some("memlock.low"));
        assert_eq!(
            rt_mlockall(false).recommendation_id,
            Some("mlockall.failed")
        );
        assert_eq!(
            rt_scheduler(Some(libc::SCHED_OTHER)).recommendation_id,
            Some("scheduler.not_fifo")
        );
        assert_eq!(
            sound_holder(&[(11, "jackd".into())], 10).recommendation_id,
            Some("card.busy")
        );
    }

    #[test]
    fn heuristic_recommendation_is_grammatical() {
        assert_eq!(
            crate::system::strings::text("recommendation", "core.heuristic"),
            Some(
                "No isolated core was found, so NeuralAmpModeler-rs chose a core with a heuristic. Isolating a core with isolcpus= and nohz_full=, or choosing one with --rt-cpu, gives steadier timing."
            )
        );
    }

    #[test]
    fn memlock_recommendation_requires_unlimited() {
        assert_eq!(
            crate::system::strings::text("recommendation", "memlock.low"),
            Some(
                "Set the MEMLOCK limit to unlimited (for example `@audio - memlock unlimited` in /etc/security/limits.d/audio.conf): nam-tui locks memory only when the limit is unlimited."
            )
        );
    }

    #[test]
    fn memlock_status_follows_the_unlimited_rule() {
        assert_eq!(memlock_status(Some(u64::MAX)), Status::Ok);
        assert_eq!(memlock_status(Some(64 * 1024 * 1024)), Status::Warn);
        assert_eq!(memlock_status(Some(0)), Status::Warn);
        assert_eq!(memlock_status(None), Status::Unknown);
    }

    #[test]
    fn no_rt_checks_are_informational() {
        let mlockall = rt_mlockall_off();
        assert_eq!(mlockall.status, Status::Info);
        assert_eq!(mlockall.value, "off (--no-rt)");
        assert_eq!(mlockall.recommendation_id, None);
        let scheduler = rt_scheduler_off();
        assert_eq!(scheduler.status, Status::Info);
        assert_eq!(scheduler.value, "SCHED_OTHER (--no-rt)");
        assert_eq!(scheduler.recommendation_id, None);
    }

    #[test]
    fn required_state_matrix() {
        assert_eq!(rt_rtprio(Some(u64::MAX), 70).status, Status::Ok);
        assert_eq!(rt_rtprio(Some(70), 70).status, Status::Ok);
        assert_eq!(rt_rtprio(Some(69), 70).status, Status::Warn);
        assert_eq!(rt_rtprio(None, 70).status, Status::Unknown);

        assert_eq!(rt_memlock(Some(u64::MAX)).status, Status::Ok);
        assert_eq!(rt_memlock(Some(64 * 1024 * 1024)).status, Status::Warn);
        assert_eq!(rt_memlock(Some(64 * 1024 * 1024 - 1)).status, Status::Warn);
        assert_eq!(rt_memlock(Some(0)).status, Status::Warn);
        assert_eq!(rt_memlock(None).status, Status::Unknown);

        assert_eq!(cpu_smt(Some(true), false).status, Status::Ok);
        assert_eq!(cpu_smt(Some(false), true).status, Status::Ok);
        assert_eq!(cpu_smt(Some(false), false).status, Status::Hint);
        assert_eq!(cpu_smt(None, false).status, Status::Unknown);

        assert_eq!(cpu_thp(Some("never")).status, Status::Ok);
        assert_eq!(cpu_thp(Some("madvise")).status, Status::Ok);
        assert_eq!(cpu_thp(Some("always")).status, Status::Hint);
        assert_eq!(cpu_thp(None).status, Status::Unknown);

        assert_eq!(
            irq_affinity(&[(128, vec![2])], Some(2)).status,
            Status::Hint
        );
        assert_eq!(irq_affinity(&[(128, vec![1])], Some(2)).status, Status::Ok);
        assert_eq!(irq_affinity(&[(128, vec![1])], None).status, Status::Info);

        assert_eq!(
            irq_thread(&[(16, Some((libc::SCHED_FIFO, 50)))]).status,
            Status::Ok
        );
        assert_eq!(irq_thread(&[(16, None)]).status, Status::Hint);

        assert_eq!(
            rt_core(Some(2), Some(CoreReason::FullyIsolated), false, &[]).status,
            Status::Ok
        );
        assert_eq!(
            rt_core(Some(2), Some(CoreReason::ExplicitCli), false, &[]).status,
            Status::Ok
        );
        assert_eq!(
            rt_core(Some(2), Some(CoreReason::ExplicitCli), false, &[0]).value,
            "CPU 2, set with --rt-cpu, housekeeping CPUs 0"
        );
        assert_eq!(
            rt_core(Some(2), Some(CoreReason::FullyIsolated), true, &[0, 1]).value,
            "CPU 2, isolated core, housekeeping CPUs 0-1, nohz_full"
        );
        assert_eq!(
            rt_core(Some(2), Some(CoreReason::ConservativeHeuristic), false, &[]).value,
            "CPU 2, chosen by heuristic, housekeeping CPUs ?"
        );
        assert_eq!(
            rt_core(Some(2), Some(CoreReason::ConservativeHeuristic), false, &[]).status,
            Status::Hint
        );
        assert_eq!(rt_core(Some(2), None, false, &[]).status, Status::Unknown);
        assert_eq!(rt_mlockall(true).status, Status::Ok);
        assert_eq!(rt_mlockall(false).status, Status::Warn);
        assert_eq!(rt_scheduler(Some(libc::SCHED_FIFO)).status, Status::Ok);
        assert_eq!(rt_scheduler(Some(libc::SCHED_OTHER)).status, Status::Warn);
        assert_eq!(rt_scheduler(None).status, Status::Warn);

        assert_eq!(
            cmdline_isolation("cmdline.nohz_full", None, Some(2), None).status,
            Status::Hint
        );
        assert_eq!(
            cmdline_isolation("cmdline.nohz_full", Some("nohz_full=2"), Some(2), None).status,
            Status::Ok
        );
        assert_eq!(
            cmdline_isolation("cmdline.nohz_full", Some("nohz_full=1"), Some(2), None).status,
            Status::Warn
        );

        let mut input = GovernorInput {
            driver: Some("acpi-cpufreq".into()),
            governor: Some("ondemand".into()),
            epp: None,
            cpu: Some(2),
        };
        assert_eq!(cpu_governor(&input).status, Status::Hint);
        input.governor = Some("conservative".into());
        assert_eq!(cpu_governor(&input).status, Status::Hint);
        input.governor = Some("weird".into());
        assert_eq!(cpu_governor(&input).status, Status::Unknown);

        assert_eq!(sound_holder(&[], 10).status, Status::Ok);
        assert_eq!(sound_holder(&[], 10).value, "free");
        assert_eq!(
            sound_holder(&[(10, "nam-tui".into())], 10).status,
            Status::Ok
        );
        assert_eq!(
            sound_holder(&[(10, "nam-tui".into())], 10).value,
            "used by nam-tui"
        );
        assert_eq!(
            sound_holder(&[(11, "pipewire".into())], 10).status,
            Status::Fail
        );
    }
}
