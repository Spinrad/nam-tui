//! Read-only collectors for `/proc`, `/sys` and `/boot`.
//!
//! Every read goes through `SysRoot`; all parsing and status decisions are
//! delegated to the pure functions in `parse` and `rules`.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::parse::{
    parse_cmdline, parse_debugfs_preempt, parse_kernel_config, parse_kernel_version, parse_tgid,
    parse_thp, try_parse_cpu_list,
};
use super::rules::{
    cmdline_info, cmdline_isolation, cmdline_threadirqs, cpu_cstates, cpu_governor, cpu_smt,
    cpu_thp, kernel_clocksource, kernel_preempt, kernel_release, rt_memlock, rt_rtprio,
    GovernorInput, PreemptInput,
};
use super::{Permission, Scope, Status, SystemCheck, SystemReport};

#[derive(Clone, Debug)]
struct ProcessInfo {
    comm: String,
    stat: Option<super::parse::PidStat>,
}

type ProcessTable = HashMap<u32, ProcessInfo>;

#[derive(Clone, Debug)]
pub struct SysRoot {
    pub proc: PathBuf,
    pub sys: PathBuf,
    pub boot: PathBuf,
}

impl Default for SysRoot {
    fn default() -> Self {
        Self {
            proc: PathBuf::from("/proc"),
            sys: PathBuf::from("/sys"),
            boot: PathBuf::from("/boot"),
        }
    }
}

#[derive(Clone, Debug)]
pub struct CollectContext {
    pub audio_core: Option<usize>,
    pub requested_rt_priority: i32,
    pub device: String,
}

/// The only conversion from a read failure to the status and permission of a
/// check. Every collector reports read failures through this function.
pub(crate) fn read_failure(kind: ErrorKind) -> (Status, Permission) {
    match kind {
        ErrorKind::PermissionDenied => (Status::Unknown, Permission::RootOnly),
        ErrorKind::NotFound => (Status::Unknown, Permission::User),
        _ => (Status::Unknown, Permission::Unknown),
    }
}

/// Which failure a multi-source collector reports when no source produced a
/// value. A permission refusal always wins: it is the one error root can fix.
fn reported_failure(failures: &[ErrorKind]) -> Option<ErrorKind> {
    if failures.contains(&ErrorKind::PermissionDenied) {
        Some(ErrorKind::PermissionDenied)
    } else if failures.contains(&ErrorKind::Other) {
        Some(ErrorKind::Other)
    } else {
        failures.first().copied()
    }
}

/// What the kernel says of the speed of a CPU.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct CpuSpeed {
    pub governor: String,
    pub current_khz: u64,
    pub max_khz: u64,
}

impl SysRoot {
    fn read(&self, base: &Path, relative: &str) -> Result<String, ErrorKind> {
        std::fs::read_to_string(base.join(relative)).map_err(|error| error.kind())
    }

    fn proc(&self, relative: &str) -> Result<String, ErrorKind> {
        self.read(&self.proc, relative)
    }

    fn sys(&self, relative: &str) -> Result<String, ErrorKind> {
        self.read(&self.sys, relative)
    }

    fn boot(&self, relative: &str) -> Result<String, ErrorKind> {
        self.read(&self.boot, relative)
    }

    /// The kernel's current clock source name, or an empty string when unreadable.
    pub fn clocksource(&self) -> String {
        self.sys("devices/system/clocksource/clocksource0/current_clocksource")
            .map(|value| value.trim().to_string())
            .unwrap_or_default()
    }

    /// The speeds are 0 where the system does not say, as in a virtual machine.
    pub fn cpu_speed(&self, cpu: usize) -> CpuSpeed {
        let read = |file: &str| {
            self.sys(&format!("devices/system/cpu/cpu{cpu}/cpufreq/{file}"))
                .map(|value| value.trim().to_string())
                .unwrap_or_default()
        };
        CpuSpeed {
            governor: read("scaling_governor"),
            current_khz: read("scaling_cur_freq").parse().unwrap_or(0),
            max_khz: read("cpuinfo_max_freq").parse().unwrap_or(0),
        }
    }

    /// Another nam-tui with a running audio thread, by process number.
    pub fn playing_process(&self, own: u32) -> Option<u32> {
        let named = |path: PathBuf, name: &str| {
            std::fs::read_to_string(path).is_ok_and(|comm| comm.trim() == name)
        };
        let processes = std::fs::read_dir(&self.proc).ok()?.flatten();
        let mut processes = processes.filter_map(|entry| {
            let number = entry.file_name().to_str()?.parse::<u32>().ok()?;
            Some((number, entry.path()))
        });
        let playing = processes.find(|(number, path)| {
            *number != own
                && named(path.join("comm"), "nam-tui")
                && std::fs::read_dir(path.join("task")).is_ok_and(|tasks| {
                    (tasks.flatten()).any(|task| named(task.path().join("comm"), "nam-audio"))
                })
        });
        playing.map(|(number, _)| number)
    }

    /// Parses a CPU list under `/sys`, or returns an empty list when unreadable
    /// or malformed.
    pub fn cpu_list(&self, relative: &str) -> Vec<usize> {
        self.sys(relative)
            .ok()
            .and_then(|value| try_parse_cpu_list(value.trim()).ok())
            .unwrap_or_default()
    }
}

fn unknown(
    id: &'static str,
    section: &'static str,
    source: impl Into<String>,
    kind: ErrorKind,
) -> SystemCheck {
    let (status, permission) = read_failure(kind);
    SystemCheck::new(
        id,
        section,
        status,
        "unknown",
        source,
        permission,
        Scope::Both,
    )
}

fn card_unknown(id: &'static str, section: &'static str) -> SystemCheck {
    let mut check = unknown(id, section, "card unknown", ErrorKind::NotFound);
    check.value = "card unknown".to_string();
    check
}

fn cmdline_arg(args: &[super::parse::CmdlineArg], key: &str) -> Option<String> {
    args.iter()
        .find(|arg| arg.key == key)
        .map(|arg| match &arg.value {
            Some(value) => format!("{key}={value}"),
            None => key.to_string(),
        })
}

pub struct Collector {
    root: SysRoot,
    ctx: CollectContext,
}

enum CardIrqReadError {
    NoPciController,
    Read(String),
}

impl Collector {
    pub fn new(root: SysRoot, ctx: CollectContext) -> Self {
        Self { root, ctx }
    }

    pub fn real(ctx: CollectContext) -> Self {
        Self::new(SysRoot::default(), ctx)
    }

    pub fn collect(&self) -> SystemReport {
        let mut checks = Vec::new();
        checks.push(self.kernel_release());
        let realtime = self
            .root
            .sys("kernel/realtime")
            .map(|value| value.trim() == "1");
        checks.push(self.kernel_preempt(realtime));
        checks.push(self.kernel_clocksource());
        checks.extend(self.cmdline(realtime.unwrap_or(false)));
        checks.push(self.governor());
        checks.push(self.smt());
        checks.push(self.cstates());
        checks.push(self.thp());
        checks.push(self.rtprio());
        checks.push(self.memlock());
        let processes = self.scan_processes();
        checks.extend(self.irq_and_sound(&processes));
        SystemReport::new(checks)
    }

    fn kernel_release(&self) -> SystemCheck {
        match self.root.proc("sys/kernel/osrelease") {
            Ok(value) => kernel_release(value.trim()),
            Err(error) => unknown(
                "kernel.release",
                "kernel",
                "/proc/sys/kernel/osrelease",
                error,
            ),
        }
    }

    fn kernel_preempt(&self, realtime: Result<bool, ErrorKind>) -> SystemCheck {
        let mut failures = Vec::new();
        let realtime = match realtime {
            Ok(value) => Some(value),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        let current = match self.root.sys("kernel/debug/sched/preempt") {
            Ok(value) => parse_debugfs_preempt(&value),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        let cmdline = match self.root.proc("cmdline") {
            Ok(value) => Some(value),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        let version = match self.root.proc("sys/kernel/version") {
            Ok(value) => Some(parse_kernel_version(&value)),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        let release = match self.root.proc("sys/kernel/osrelease") {
            Ok(value) => value.trim().to_string(),
            Err(kind) => {
                failures.push(kind);
                String::new()
            }
        };
        // /proc/config.gz is deliberately skipped: no gzip dependency exists.
        let config = match self.root.boot(&format!("config-{release}")) {
            Ok(value) => Some(parse_kernel_config(&value)),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        let mut check = kernel_preempt(&PreemptInput {
            realtime,
            current,
            cmdline,
            version,
            config,
        });
        if let (Status::Unknown, Some(kind)) = (check.status, reported_failure(&failures)) {
            return unknown("kernel.preempt", "kernel", "none", kind);
        }
        if check.source == "/boot/config" {
            check.source = format!("/boot/config-{release}");
        }
        check
    }

    fn kernel_clocksource(&self) -> SystemCheck {
        match self
            .root
            .sys("devices/system/clocksource/clocksource0/current_clocksource")
        {
            Ok(value) => kernel_clocksource(Some(&value)),
            Err(error) => unknown(
                "kernel.clocksource",
                "kernel",
                "/sys/devices/system/clocksource/clocksource0/current_clocksource",
                error,
            ),
        }
    }

    fn cmdline(&self, rt: bool) -> Vec<SystemCheck> {
        let cmdline = match self.root.proc("cmdline") {
            Ok(value) => value,
            Err(error) => return cmdline_unknown(error),
        };
        let args = parse_cmdline(&cmdline);
        let clean = |value: String| {
            let value = value.trim();
            if value.is_empty() || value == "(null)" {
                None
            } else {
                Some(value.to_string())
            }
        };
        let sys_isolated = match self.root.sys("devices/system/cpu/isolated") {
            Ok(value) => clean(value),
            // The sysfs mirrors only refine `/proc/cmdline`, the primary source.
            Err(_) => None,
        };
        let sys_nohz = match self.root.sys("devices/system/cpu/nohz_full") {
            Ok(value) => clean(value),
            Err(_) => None,
        };
        let nohz_arg = sys_nohz
            .as_ref()
            .map(|value| format!("nohz_full={}", value.trim()));
        let mut checks = Vec::new();
        for (id, key, sys_value) in [
            ("cmdline.isolcpus", "isolcpus", sys_isolated.as_deref()),
            ("cmdline.nohz_full", "nohz_full", sys_nohz.as_deref()),
        ] {
            let cli = cmdline_arg(&args, key);
            let raw = sys_value
                .map(|value| format!("{key}={}", value.trim()))
                .or(cli.clone());
            let mut check =
                cmdline_isolation(id, raw.as_deref(), self.ctx.audio_core, nohz_arg.as_deref());
            if let (Some(sys), Some(cli)) = (sys_value, cli.as_deref()) {
                let sys_raw = format!("{key}={}", sys.trim());
                if sys_raw != cli {
                    check.value = format!(
                        "sys={} cmdline={}",
                        sys.trim(),
                        cli.split_once('=').map(|(_, value)| value).unwrap_or(cli)
                    );
                }
            }
            checks.push(check);
        }
        let rcu = cmdline_arg(&args, "rcu_nocbs");
        checks.push(cmdline_isolation(
            "cmdline.rcu_nocbs",
            rcu.as_deref(),
            self.ctx.audio_core,
            nohz_arg.as_deref(),
        ));
        checks.push(cmdline_threadirqs(
            args.iter().any(|arg| arg.key == "threadirqs"),
            rt,
        ));
        checks.push(cmdline_info(
            "cmdline.mitigations",
            value_only(&cmdline_arg(&args, "mitigations")),
        ));
        checks.push(cmdline_info(
            "cmdline.irqaffinity",
            value_only(&cmdline_arg(&args, "irqaffinity")),
        ));
        checks
    }

    fn governor(&self) -> SystemCheck {
        let core = self.ctx.audio_core.unwrap_or(0);
        let base = format!("devices/system/cpu/cpu{core}/cpufreq/");
        let mut failures = Vec::new();
        let driver = match self.root.sys(&format!("{base}scaling_driver")) {
            Ok(value) => Some(value.trim().to_string()),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        let governor = match self.root.sys(&format!("{base}scaling_governor")) {
            Ok(value) => Some(value.trim().to_string()),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        let epp = match self
            .root
            .sys(&format!("{base}energy_performance_preference"))
        {
            Ok(value) => Some(value.trim().to_string()),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        if let (true, Some(kind)) = (governor.is_none(), reported_failure(&failures)) {
            return unknown(
                "cpu.governor",
                "cpu",
                format!("/sys/{base}scaling_governor"),
                kind,
            );
        }
        let mut check = cpu_governor(&GovernorInput {
            driver,
            governor,
            epp,
            cpu: self.ctx.audio_core,
        });
        check.source = format!("/sys/{base}scaling_governor");
        check
    }

    fn smt(&self) -> SystemCheck {
        let mut failures = Vec::new();
        let mut invalid = false;
        let active = match self.root.sys("devices/system/cpu/smt/active") {
            Ok(value) => Some(value.trim() == "0"),
            Err(kind) => {
                failures.push(kind);
                None
            }
        };
        let core = self.ctx.audio_core.unwrap_or(0);
        let siblings = match self.root.sys(&format!(
            "devices/system/cpu/cpu{core}/topology/thread_siblings_list"
        )) {
            Ok(value) => match super::parse::try_parse_cpu_list(&value) {
                Ok(cpus) => cpus,
                Err(_) => {
                    failures.push(ErrorKind::InvalidData);
                    invalid = true;
                    Vec::new()
                }
            },
            Err(kind) => {
                failures.push(kind);
                Vec::new()
            }
        };
        let isolated = match self.root.sys("devices/system/cpu/isolated") {
            Ok(value) => match super::parse::try_parse_cpu_list(&value) {
                Ok(cpus) => cpus,
                Err(_) => {
                    failures.push(ErrorKind::InvalidData);
                    invalid = true;
                    Vec::new()
                }
            },
            Err(kind) => {
                failures.push(kind);
                Vec::new()
            }
        };
        if let (true, Some(kind)) = (active.is_none() || invalid, reported_failure(&failures)) {
            return unknown("cpu.smt", "cpu", "/sys/devices/system/cpu/smt/active", kind);
        }
        let all_isolated =
            !siblings.is_empty() && siblings.iter().all(|cpu| isolated.contains(cpu));
        cpu_smt(active, all_isolated)
    }

    fn cstates(&self) -> SystemCheck {
        let core = self.ctx.audio_core.unwrap_or(0);
        let dir = self
            .root
            .sys
            .join(format!("devices/system/cpu/cpu{core}/cpuidle"));
        let source = format!("/sys/devices/system/cpu/cpu{core}/cpuidle");
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) => return unknown("cpu.cstates", "cpu", source.as_str(), error.kind()),
        };
        let mut states = Vec::new();
        for entry in entries {
            match entry {
                Ok(entry) => states.push(entry),
                Err(error) => return unknown("cpu.cstates", "cpu", source.as_str(), error.kind()),
            }
        }
        states.sort_by_key(|entry| entry.file_name());
        let mut deepest = None;
        for entry in states {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            if !name.starts_with("state") {
                continue;
            }
            let disabled = match std::fs::read_to_string(path.join("disable")) {
                Ok(value) => value.trim() == "1",
                Err(error) => return unknown("cpu.cstates", "cpu", source.as_str(), error.kind()),
            };
            if disabled {
                continue;
            }
            let name = match std::fs::read_to_string(path.join("name")) {
                Ok(value) => value.trim().to_string(),
                Err(error) => return unknown("cpu.cstates", "cpu", source.as_str(), error.kind()),
            };
            let latency = match std::fs::read_to_string(path.join("latency")) {
                Ok(value) => value.trim().parse::<u32>().unwrap_or(0),
                Err(error) => return unknown("cpu.cstates", "cpu", source.as_str(), error.kind()),
            };
            deepest = Some((name, latency));
        }
        let mut check = cpu_cstates(deepest);
        check.source = source;
        check
    }

    fn thp(&self) -> SystemCheck {
        match self.root.sys("kernel/mm/transparent_hugepage/enabled") {
            Ok(value) => cpu_thp(parse_thp(&value).as_deref()),
            Err(error) => unknown(
                "cpu.thp",
                "cpu",
                "/sys/kernel/mm/transparent_hugepage/enabled",
                error,
            ),
        }
    }

    fn rtprio(&self) -> SystemCheck {
        let soft = crate::check::read_limit(libc::RLIMIT_RTPRIO).map(|(soft, _)| {
            if soft == libc::RLIM_INFINITY {
                u64::MAX
            } else {
                soft
            }
        });
        rt_rtprio(soft, self.ctx.requested_rt_priority)
    }

    fn memlock(&self) -> SystemCheck {
        let soft = crate::check::read_limit(libc::RLIMIT_MEMLOCK).map(|(soft, _)| {
            if soft == libc::RLIM_INFINITY {
                u64::MAX
            } else {
                soft
            }
        });
        let mut check = rt_memlock(soft);
        check.value = match soft {
            Some(u64::MAX) => "unlimited".to_string(),
            Some(bytes) => format!("{} MiB", bytes / (1024 * 1024)),
            None => "unknown".to_string(),
        };
        check
    }

    /// Returns the card and PCM device named by the requested device.
    ///
    /// `device_spec::canonical_device` writes `hw:CARD=<id>,DEV=<n>`,
    /// `hw:<card>,<device>` or `hw:<card>`; as in the ALSA `hw` plugin,
    /// a missing `DEV` means device 0.
    fn resolve_card(&self) -> Option<(u32, u32)> {
        let rest = self.ctx.device.trim().strip_prefix("hw:")?;
        let (card, device) = hw_card_and_device(rest);
        let card = card?;
        let device = match device {
            Some(value) => value.parse().ok()?,
            None => 0,
        };
        let index = if card.chars().all(|character| character.is_ascii_digit()) {
            card.parse().ok()?
        } else {
            (0..64).find(|index| {
                self.root
                    .proc(&format!("asound/card{index}/id"))
                    .ok()
                    .is_some_and(|value| value.trim() == card)
            })?
        };
        Some((index, device))
    }

    fn card_irq_data(
        &self,
        card: u32,
    ) -> std::result::Result<(String, Vec<u32>, String), CardIrqReadError> {
        let link = self.root.sys.join(format!("class/sound/card{card}/device"));
        let mut path = std::fs::canonicalize(link)
            .map_err(|error| CardIrqReadError::Read(error.to_string()))?;
        loop {
            let is_pci = path
                .join("subsystem")
                .canonicalize()
                .ok()
                .is_some_and(|target| target.ends_with("bus/pci"));
            if is_pci {
                break;
            }
            match path.parent() {
                Some(parent) => path = parent.to_path_buf(),
                None => return Err(CardIrqReadError::NoPciController),
            }
        }
        let address = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .ok_or_else(|| CardIrqReadError::Read("the PCI address is missing".to_string()))?;
        let msi = path.join("msi_irqs");
        let mut source = msi.display().to_string();
        let mut irqs = Vec::new();
        match std::fs::read_dir(&msi) {
            Ok(entries) => {
                for entry in entries.flatten() {
                    if let Ok(irq) = entry.file_name().to_string_lossy().parse::<u32>() {
                        if irq != 0 {
                            irqs.push(irq);
                        }
                    }
                }
            }
            Err(msi_error) => match std::fs::read_to_string(path.join("irq")) {
                Ok(value) => {
                    source = path.join("irq").display().to_string();
                    if let Ok(irq) = value.trim().parse::<u32>() {
                        if irq != 0 {
                            irqs.push(irq);
                        }
                    }
                }
                Err(_) => return Err(CardIrqReadError::Read(msi_error.to_string())),
            },
        }
        let interrupts = self
            .root
            .proc("interrupts")
            .ok()
            .map(|text| crate::system::parse::parse_interrupts(&text))
            .unwrap_or_default();
        irqs.retain(
            |irq| match self.root.sys(&format!("kernel/irq/{irq}/actions")) {
                Ok(actions) => !actions.trim().is_empty(),
                Err(ErrorKind::NotFound) => interrupts.iter().any(|line| line.irq == *irq),
                Err(_) => false,
            },
        );
        irqs.sort_unstable();
        Ok((address, irqs, source))
    }

    fn scan_processes(&self) -> ProcessTable {
        let mut table = HashMap::new();
        let Ok(entries) = std::fs::read_dir(&self.root.proc) else {
            return table;
        };
        for entry in entries.flatten() {
            let Some(pid) = entry.file_name().to_string_lossy().parse::<u32>().ok() else {
                continue;
            };
            let comm = std::fs::read_to_string(entry.path().join("comm"))
                .ok()
                .map(|v| v.trim().to_string());
            let Some(comm) = comm else {
                continue;
            };
            let stat = std::fs::read_to_string(entry.path().join("stat"))
                .ok()
                .and_then(|text| super::parse::parse_pid_stat(&text));
            table.insert(pid, ProcessInfo { comm, stat });
        }
        table
    }

    fn irq_and_sound(&self, processes: &ProcessTable) -> Vec<SystemCheck> {
        let Some((card, device)) = self.resolve_card() else {
            return vec![
                card_unknown("irq.vectors", "irq"),
                card_unknown("irq.affinity", "irq"),
                card_unknown("irq.thread", "irq"),
                card_unknown("sound.holder", "sound"),
                self.servers(processes),
            ];
        };
        let (address, irqs, source) = match self.card_irq_data(card) {
            Ok(data) => data,
            Err(CardIrqReadError::NoPciController) => {
                let mut vectors = unknown("irq.vectors", "irq", "card known", ErrorKind::NotFound);
                let mut affinity =
                    unknown("irq.affinity", "irq", "card known", ErrorKind::NotFound);
                let mut threads = unknown("irq.thread", "irq", "card known", ErrorKind::NotFound);
                for check in [&mut vectors, &mut affinity, &mut threads] {
                    check.value = "no PCI controller found".to_string();
                }
                return vec![
                    vectors,
                    affinity,
                    threads,
                    self.holder(card, device),
                    self.servers(processes),
                ];
            }
            Err(CardIrqReadError::Read(error)) => {
                let value = format!("cannot read the card's interrupts: {error}");
                let mut vectors = unknown("irq.vectors", "irq", "card known", ErrorKind::Other);
                let mut affinity = unknown("irq.affinity", "irq", "card known", ErrorKind::Other);
                let mut threads = unknown("irq.thread", "irq", "card known", ErrorKind::Other);
                for check in [&mut vectors, &mut affinity, &mut threads] {
                    check.value = value.clone();
                }
                return vec![
                    vectors,
                    affinity,
                    threads,
                    self.holder(card, device),
                    self.servers(processes),
                ];
            }
        };
        let mut vectors = crate::system::rules::irq_vectors(&irqs, &address);
        vectors.source = source;
        let mut invalid_affinity = false;
        let affinity: Vec<(u32, Vec<usize>)> = irqs
            .iter()
            .map(|irq| {
                let cpus = self
                    .root
                    .proc(&format!("irq/{irq}/effective_affinity_list"))
                    .or_else(|_| self.root.proc(&format!("irq/{irq}/smp_affinity_list")))
                    .ok()
                    .and_then(|text| crate::system::parse::try_parse_cpu_list(&text).ok())
                    .filter(|cpus| !cpus.is_empty());
                match cpus {
                    Some(cpus) => (*irq, cpus),
                    None => {
                        invalid_affinity = true;
                        (*irq, Vec::new())
                    }
                }
            })
            .collect();
        let aff = if invalid_affinity {
            unknown(
                "irq.affinity",
                "irq",
                "/proc/irq/N/smp_affinity_list",
                ErrorKind::InvalidData,
            )
        } else {
            crate::system::rules::irq_affinity(&affinity, self.ctx.audio_core)
        };
        let threaded: Vec<_> = irqs
            .iter()
            .map(|irq| (*irq, self.find_irq_thread(*irq, processes)))
            .collect();
        let threads = crate::system::rules::irq_thread(&threaded);
        vec![
            vectors,
            aff,
            threads,
            self.holder(card, device),
            self.servers(processes),
        ]
    }

    fn find_irq_thread(&self, irq: u32, processes: &ProcessTable) -> Option<(i32, i32)> {
        let prefix = format!("irq/{irq}-");
        processes
            .values()
            .find(|info| info.comm.starts_with(&prefix))
            .and_then(|info| info.stat.as_ref())
            .map(|stat| (stat.policy, stat.rt_priority))
    }

    fn holder(&self, card: u32, device: u32) -> SystemCheck {
        let mut streams = Vec::new();
        let mut source = format!("/proc/asound/card{card}");
        for pcm in [format!("pcm{device}p"), format!("pcm{device}c")] {
            let pcm_dir = self.root.proc.join(format!("asound/card{card}/{pcm}"));
            let Ok(subs) = std::fs::read_dir(&pcm_dir) else {
                continue;
            };
            for sub in subs.flatten() {
                let status_path = sub.path().join("status");
                if let Ok(text) = std::fs::read_to_string(&status_path) {
                    source = status_path.display().to_string();
                    let status = crate::system::parse::parse_alsa_status(&text);
                    if status.state != "closed" {
                        if let Some(pid) = status.owner_pid {
                            streams.push(self.resolve_owner(pid));
                        }
                    }
                    continue;
                }
                if let Ok(subsubs) = std::fs::read_dir(sub.path()) {
                    for subsub in subsubs.flatten() {
                        let status_path = subsub.path().join("status");
                        if let Ok(text) = std::fs::read_to_string(&status_path) {
                            source = status_path.display().to_string();
                            let status = crate::system::parse::parse_alsa_status(&text);
                            if status.state != "closed" {
                                if let Some(pid) = status.owner_pid {
                                    streams.push(self.resolve_owner(pid));
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut check = crate::system::rules::sound_holder(&streams, std::process::id());
        check.source = source;
        check
    }

    /// ALSA publishes the owner thread id; the process is its `Tgid`.
    fn resolve_owner(&self, owner: u32) -> (u32, String) {
        let Some(tgid) = self
            .root
            .proc(&format!("{owner}/status"))
            .ok()
            .and_then(|text| parse_tgid(&text))
        else {
            return (owner, "unknown".to_string());
        };
        let name = self
            .root
            .proc(&format!("{tgid}/comm"))
            .ok()
            .map(|comm| comm.trim().to_string())
            .filter(|comm| !comm.is_empty())
            .unwrap_or_else(|| "unknown".to_string());
        (tgid, name)
    }

    fn servers(&self, processes: &ProcessTable) -> SystemCheck {
        let mut found = Vec::new();
        for info in processes.values() {
            let name = match info.comm.as_str() {
                "pipewire" | "pipewire-pulse" => "pipewire",
                "pulseaudio" => "pulseaudio",
                "jackd" | "jackdbus" => "jack",
                _ => continue,
            };
            if !found.contains(&name) {
                found.push(name);
            }
        }
        crate::system::rules::sound_servers(&found)
    }
}

fn cmdline_unknown(error: ErrorKind) -> Vec<SystemCheck> {
    [
        "cmdline.isolcpus",
        "cmdline.nohz_full",
        "cmdline.rcu_nocbs",
        "cmdline.threadirqs",
        "cmdline.mitigations",
        "cmdline.irqaffinity",
    ]
    .into_iter()
    .map(|id| unknown(id, "kernel", "/proc/cmdline", error))
    .collect()
}

fn value_only(argument: &Option<String>) -> Option<&str> {
    argument
        .as_deref()
        .and_then(|value| value.split_once('=').map(|(_, value)| value))
}

/// Splits the arguments of an ALSA `hw` PCM into a card and a device number.
/// Positional (`0,1`) and explicit (`CARD=U192k,DEV=1`) arguments both occur.
fn hw_card_and_device(rest: &str) -> (Option<&str>, Option<&str>) {
    let mut card = None;
    let mut device = None;
    for (position, field) in rest.split(',').enumerate() {
        if let Some(value) = field.strip_prefix("CARD=") {
            card = Some(value);
        } else if let Some(value) = field.strip_prefix("DEV=") {
            device = Some(value);
        } else if !field.contains('=') {
            match position {
                0 => card = Some(field),
                1 => device = Some(field),
                _ => {}
            }
        }
    }
    (card, device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct TempRoot(PathBuf);
    impl TempRoot {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "nam-tui-system-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(path.join("proc/sys/kernel")).unwrap();
            std::fs::create_dir_all(path.join("sys/devices/system/cpu")).unwrap();
            std::fs::create_dir_all(path.join("boot")).unwrap();
            Self(path)
        }
        fn root(&self) -> SysRoot {
            SysRoot {
                proc: self.0.join("proc"),
                sys: self.0.join("sys"),
                boot: self.0.join("boot"),
            }
        }
        fn write(&self, area: &str, rel: &str, value: &str) -> PathBuf {
            let path = self.0.join(area).join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, value).unwrap();
            path
        }
        fn link(&self, area: &str, rel: &str, target: &Path) {
            let path = self.0.join(area).join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::os::unix::fs::symlink(target, path).unwrap();
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn context() -> CollectContext {
        CollectContext {
            audio_core: Some(0),
            requested_rt_priority: 70,
            device: "hw:0,0".to_string(),
        }
    }

    fn device_context(device: &str) -> CollectContext {
        CollectContext {
            audio_core: Some(0),
            requested_rt_priority: 70,
            device: device.to_string(),
        }
    }

    fn find_check<'a>(report: &'a SystemReport, id: &str) -> &'a SystemCheck {
        report
            .checks
            .iter()
            .find(|check| check.id == id)
            .unwrap_or_else(|| panic!("missing check {id}"))
    }

    fn write_status(temp: &TempRoot, card: u32, pcm: &str, state: &str, owner: Option<u32>) {
        let mut text = format!("state: {state}\n");
        if let Some(pid) = owner {
            text.push_str(&format!("owner_pid: {pid}\n"));
        }
        temp.write(
            "proc",
            &format!("asound/card{card}/{pcm}/sub0/status"),
            &text,
        );
    }

    fn write_process(temp: &TempRoot, pid: u32, comm: &str) {
        write_thread(temp, pid, pid, comm, comm);
    }

    fn write_thread(temp: &TempRoot, tid: u32, tgid: u32, thread_comm: &str, process_comm: &str) {
        temp.write(
            "proc",
            &format!("{tid}/status"),
            &format!("Name:\t{thread_comm}\nTgid:\t{tgid}\n"),
        );
        temp.write("proc", &format!("{tid}/comm"), &format!("{thread_comm}\n"));
        if tgid != tid {
            temp.write(
                "proc",
                &format!("{tgid}/comm"),
                &format!("{process_comm}\n"),
            );
        }
    }

    fn holder_check(temp: &TempRoot) -> SystemCheck {
        let report = Collector::new(temp.root(), context()).collect();
        find_check(&report, "sound.holder").clone()
    }

    fn holder_check_for(temp: &TempRoot, device: &str) -> SystemCheck {
        let report = Collector::new(temp.root(), device_context(device)).collect();
        find_check(&report, "sound.holder").clone()
    }

    fn servers_check(temp: &TempRoot) -> SystemCheck {
        let collector = Collector::new(temp.root(), context());
        let processes = collector.scan_processes();
        collector.servers(&processes)
    }

    #[test]
    fn the_cpu_speed_is_that_of_the_cpu_asked_for() {
        let temp = TempRoot::new();
        for (cpu, governor, current) in [
            (0, "powersave\n", "400000\n"),
            (6, "performance\n", "3600000\n"),
        ] {
            let folder = format!("devices/system/cpu/cpu{cpu}/cpufreq");
            temp.write("sys", &format!("{folder}/scaling_governor"), governor);
            temp.write("sys", &format!("{folder}/scaling_cur_freq"), current);
            temp.write("sys", &format!("{folder}/cpuinfo_max_freq"), "3700000\n");
        }
        let expected = CpuSpeed {
            governor: "performance".to_string(),
            current_khz: 3_600_000,
            max_khz: 3_700_000,
        };
        assert_eq!(temp.root().cpu_speed(6), expected);
        assert_eq!(temp.root().cpu_speed(1), CpuSpeed::default());
    }

    #[test]
    fn a_playing_nam_tui_is_found_by_its_audio_thread() {
        let temp = TempRoot::new();
        let process = |number: u32, name: &str, thread: &str| {
            temp.write("proc", &format!("{number}/comm"), &format!("{name}\n"));
            let task = format!("{number}/task/{}/comm", number + 1);
            temp.write("proc", &task, &format!("{thread}\n"));
        };
        process(10, "nam-tui", "nam-loader");
        process(20, "guitarix", "nam-audio");
        assert_eq!(temp.root().playing_process(1), None);
        process(30, "nam-tui", "nam-audio");
        assert_eq!(temp.root().playing_process(1), Some(30));
        assert_eq!(temp.root().playing_process(30), None);
    }

    fn clocksource_check(temp: &TempRoot) -> SystemCheck {
        let report = Collector::new(temp.root(), context()).collect();
        find_check(&report, "kernel.clocksource").clone()
    }

    #[test]
    fn kernel_clock_source_statuses_follow_the_source() {
        for (name, status, recommendation) in [
            ("tsc", Status::Ok, None),
            ("arch_sys_counter", Status::Ok, None),
            ("hpet", Status::Warn, Some("clocksource.slow")),
            ("acpi_pm", Status::Warn, Some("clocksource.slow")),
            ("jiffies", Status::Warn, Some("clocksource.slow")),
            ("refined-jiffies", Status::Warn, Some("clocksource.slow")),
            ("xen", Status::Info, None),
        ] {
            let temp = TempRoot::new();
            temp.write(
                "sys",
                "devices/system/clocksource/clocksource0/current_clocksource",
                &format!("{name}\n"),
            );
            let check = clocksource_check(&temp);
            assert_eq!(check.status, status, "{name}");
            assert_eq!(check.value, name, "{name}");
            assert_eq!(check.recommendation_id, recommendation, "{name}");
            assert_eq!(check.section, "kernel", "{name}");
            assert_eq!(
                check.source, "/sys/devices/system/clocksource/clocksource0/current_clocksource",
                "{name}"
            );
        }
    }

    #[test]
    fn kernel_clock_source_follows_the_preemption_model() {
        let temp = TempRoot::new();
        let report = Collector::new(temp.root(), context()).collect();
        let ids: Vec<&str> = report
            .checks
            .iter()
            .filter(|check| check.section == "kernel")
            .map(|check| check.id)
            .collect();
        let preempt = ids
            .iter()
            .position(|id| *id == "kernel.preempt")
            .expect("preemption model");
        assert_eq!(
            ids.get(preempt + 1).copied(),
            Some("kernel.clocksource"),
            "{ids:?}"
        );
    }

    #[test]
    fn kernel_clock_source_unreadable_is_unknown() {
        let temp = TempRoot::new();
        let check = clocksource_check(&temp);
        assert_eq!(check.status, Status::Unknown);
        assert_eq!(check.value, "unknown");
        assert_eq!(check.permission, Permission::User);
        assert_eq!(check.recommendation_id, None);
    }

    #[test]
    fn kernel_clock_source_empty_file_is_unknown() {
        let temp = TempRoot::new();
        temp.write(
            "sys",
            "devices/system/clocksource/clocksource0/current_clocksource",
            "\n",
        );
        let check = clocksource_check(&temp);
        assert_eq!(check.status, Status::Unknown);
        assert_eq!(check.value, "unknown");
        assert_eq!(check.permission, Permission::User);
    }

    #[test]
    fn sysroot_reads_the_clock_source_or_returns_empty() {
        let temp = TempRoot::new();
        temp.write(
            "sys",
            "devices/system/clocksource/clocksource0/current_clocksource",
            "hpet\n",
        );
        assert_eq!(temp.root().clocksource(), "hpet");
        let missing = TempRoot::new();
        assert_eq!(missing.root().clocksource(), "");
    }

    #[test]
    fn sysroot_reads_cpu_lists_or_returns_empty() {
        let temp = TempRoot::new();
        temp.write("sys", "devices/system/cpu/isolated", "6,7\n");
        temp.write("sys", "devices/system/cpu/online", "0-5,6,7\n");
        let root = temp.root();
        assert_eq!(root.cpu_list("devices/system/cpu/isolated"), vec![6, 7]);
        assert_eq!(
            root.cpu_list("devices/system/cpu/online"),
            vec![0, 1, 2, 3, 4, 5, 6, 7]
        );
        let missing = TempRoot::new();
        assert_eq!(
            missing.root().cpu_list("devices/system/cpu/isolated"),
            Vec::<usize>::new()
        );
        let malformed = TempRoot::new();
        malformed.write("sys", "devices/system/cpu/isolated", "0-10000000000\n");
        assert_eq!(
            malformed.root().cpu_list("devices/system/cpu/isolated"),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn kernel_clock_source_permission_denied_is_root_only() {
        use std::os::unix::fs::PermissionsExt;

        let running_as_root = std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status
                    .lines()
                    .find_map(|line| line.strip_prefix("Uid:"))
                    .map(|rest| rest.split_whitespace().nth(1) == Some("0"))
            })
            .unwrap_or(false);
        if running_as_root {
            return;
        }
        let temp = TempRoot::new();
        let path = temp.write(
            "sys",
            "devices/system/clocksource/clocksource0/current_clocksource",
            "tsc\n",
        );
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let check = clocksource_check(&temp);
        assert_eq!(check.status, Status::Unknown);
        assert_eq!(check.value, "unknown");
        assert_eq!(check.permission, Permission::RootOnly);
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum ReadCase {
        Nominal,
        Absent,
        Permission,
    }

    impl ReadCase {
        fn label(self) -> &'static str {
            match self {
                Self::Nominal => "nominal",
                Self::Absent => "file absent",
                Self::Permission => "permission denied (mode 000)",
            }
        }
    }

    #[derive(Clone, Copy)]
    struct ReadRow {
        id: &'static str,
        case: ReadCase,
        status: Status,
        permission: Permission,
    }

    const fn read_row(
        id: &'static str,
        case: ReadCase,
        status: Status,
        permission: Permission,
    ) -> ReadRow {
        ReadRow {
            id,
            case,
            status,
            permission,
        }
    }

    const NOMINAL: ReadCase = ReadCase::Nominal;
    const ABSENT: ReadCase = ReadCase::Absent;
    const DENIED: ReadCase = ReadCase::Permission;
    const INFO: Status = Status::Info;
    const HINT: Status = Status::Hint;
    const OK: Status = Status::Ok;
    const UNKNOWN: Status = Status::Unknown;
    const USER: Permission = Permission::User;
    const ROOT: Permission = Permission::RootOnly;

    const READ_ROWS: [ReadRow; 36] = [
        read_row("kernel.release", NOMINAL, INFO, USER),
        read_row("kernel.release", ABSENT, UNKNOWN, USER),
        read_row("kernel.release", DENIED, UNKNOWN, ROOT),
        read_row("kernel.preempt", NOMINAL, OK, USER),
        read_row("kernel.preempt", ABSENT, UNKNOWN, USER),
        read_row("kernel.preempt", DENIED, UNKNOWN, ROOT),
        read_row("cmdline.isolcpus", NOMINAL, OK, USER),
        read_row("cmdline.isolcpus", ABSENT, UNKNOWN, USER),
        read_row("cmdline.isolcpus", DENIED, UNKNOWN, ROOT),
        read_row("cmdline.nohz_full", NOMINAL, OK, USER),
        read_row("cmdline.nohz_full", ABSENT, UNKNOWN, USER),
        read_row("cmdline.nohz_full", DENIED, UNKNOWN, ROOT),
        read_row("cmdline.rcu_nocbs", NOMINAL, OK, USER),
        read_row("cmdline.rcu_nocbs", ABSENT, UNKNOWN, USER),
        read_row("cmdline.rcu_nocbs", DENIED, UNKNOWN, ROOT),
        read_row("cmdline.threadirqs", NOMINAL, OK, USER),
        read_row("cmdline.threadirqs", ABSENT, UNKNOWN, USER),
        read_row("cmdline.threadirqs", DENIED, UNKNOWN, ROOT),
        read_row("cmdline.mitigations", NOMINAL, INFO, USER),
        read_row("cmdline.mitigations", ABSENT, UNKNOWN, USER),
        read_row("cmdline.mitigations", DENIED, UNKNOWN, ROOT),
        read_row("cmdline.irqaffinity", NOMINAL, INFO, USER),
        read_row("cmdline.irqaffinity", ABSENT, UNKNOWN, USER),
        read_row("cmdline.irqaffinity", DENIED, UNKNOWN, ROOT),
        read_row("cpu.governor", NOMINAL, HINT, USER),
        read_row("cpu.governor", ABSENT, UNKNOWN, USER),
        read_row("cpu.governor", DENIED, UNKNOWN, ROOT),
        read_row("cpu.smt", NOMINAL, OK, USER),
        read_row("cpu.smt", ABSENT, UNKNOWN, USER),
        read_row("cpu.smt", DENIED, UNKNOWN, ROOT),
        read_row("cpu.cstates", NOMINAL, INFO, USER),
        read_row("cpu.cstates", ABSENT, UNKNOWN, USER),
        read_row("cpu.cstates", DENIED, UNKNOWN, ROOT),
        read_row("cpu.thp", NOMINAL, OK, USER),
        read_row("cpu.thp", ABSENT, UNKNOWN, USER),
        read_row("cpu.thp", DENIED, UNKNOWN, ROOT),
    ];

    fn seed_collector(id: &str, temp: &TempRoot) -> Vec<PathBuf> {
        match id {
            "kernel.release" => vec![temp.write("proc", "sys/kernel/osrelease", "6.8.0\n")],
            "kernel.preempt" => vec![
                temp.write("sys", "kernel/realtime", "0\n"),
                temp.write(
                    "sys",
                    "kernel/debug/sched/preempt",
                    "none voluntary (full) lazy\n",
                ),
                temp.write("proc", "cmdline", "quiet\n"),
                temp.write("proc", "sys/kernel/version", "#1 SMP PREEMPT_DYNAMIC\n"),
                temp.write("proc", "sys/kernel/osrelease", "6.8.0\n"),
                temp.write("boot", "config-6.8.0", "CONFIG_PREEMPT=y\n"),
            ],
            "cmdline.isolcpus"
            | "cmdline.nohz_full"
            | "cmdline.rcu_nocbs"
            | "cmdline.threadirqs"
            | "cmdline.mitigations"
            | "cmdline.irqaffinity" => {
                vec![temp.write(
                    "proc",
                    "cmdline",
                    "isolcpus=0 nohz_full=0 rcu_nocbs=0 threadirqs mitigations=off irqaffinity=0\n",
                )]
            }
            "cpu.governor" => vec![
                temp.write(
                    "sys",
                    "devices/system/cpu/cpu0/cpufreq/scaling_driver",
                    "intel_pstate\n",
                ),
                temp.write(
                    "sys",
                    "devices/system/cpu/cpu0/cpufreq/scaling_governor",
                    "powersave\n",
                ),
                temp.write(
                    "sys",
                    "devices/system/cpu/cpu0/cpufreq/energy_performance_preference",
                    "balance_performance\n",
                ),
            ],
            "cpu.smt" => vec![
                temp.write("sys", "devices/system/cpu/smt/active", "0\n"),
                temp.write(
                    "sys",
                    "devices/system/cpu/cpu0/topology/thread_siblings_list",
                    "0\n",
                ),
                temp.write("sys", "devices/system/cpu/isolated", "0\n"),
            ],
            "cpu.cstates" => vec![
                temp.write(
                    "sys",
                    "devices/system/cpu/cpu0/cpuidle/state0/name",
                    "POLL\n",
                ),
                temp.write(
                    "sys",
                    "devices/system/cpu/cpu0/cpuidle/state0/latency",
                    "0\n",
                ),
                temp.write(
                    "sys",
                    "devices/system/cpu/cpu0/cpuidle/state0/disable",
                    "0\n",
                ),
            ],
            "cpu.thp" => vec![temp.write(
                "sys",
                "kernel/mm/transparent_hugepage/enabled",
                "always [madvise] never\n",
            )],
            other => panic!("unknown collector in coverage table: {other}"),
        }
    }

    #[test]
    fn read_error_coverage_table() {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(READ_ROWS.len(), 36, "coverage table size");
        // SAFETY: geteuid has no arguments and no pointer outputs.
        let root = unsafe { libc::geteuid() } == 0;
        for row in READ_ROWS {
            let temp = TempRoot::new();
            let paths = if row.case == ReadCase::Absent {
                Vec::new()
            } else {
                seed_collector(row.id, &temp)
            };
            if row.case == ReadCase::Permission {
                if root {
                    continue;
                }
                // governor, smt and cstates fail on their primary source;
                // kernel.preempt has no single source, so all are denied.
                let denied: Vec<PathBuf> = match row.id {
                    "cpu.governor" => paths
                        .iter()
                        .filter(|path| path.ends_with("scaling_governor"))
                        .cloned()
                        .collect(),
                    "cpu.smt" => paths
                        .iter()
                        .filter(|path| path.ends_with("smt/active"))
                        .cloned()
                        .collect(),
                    "cpu.cstates" => paths
                        .iter()
                        .filter(|path| path.ends_with("state0/disable"))
                        .cloned()
                        .collect(),
                    _ => paths.clone(),
                };
                assert!(!denied.is_empty(), "collector {}: denied source", row.id);
                for path in &denied {
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap();
                }
            }
            let report = Collector::new(temp.root(), context()).collect();
            for path in &paths {
                std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
            }
            let check = report
                .checks
                .iter()
                .find(|check| check.id == row.id)
                .unwrap_or_else(|| {
                    panic!(
                        "collector {}, case {}: missing check",
                        row.id,
                        row.case.label()
                    )
                });
            assert_eq!(
                check.status,
                row.status,
                "collector {}, case {}: status (value {:?}, source {})",
                row.id,
                row.case.label(),
                check.value,
                check.source
            );
            assert_eq!(
                check.permission,
                row.permission,
                "collector {}, case {}: permission",
                row.id,
                row.case.label()
            );
        }
    }

    #[test]
    fn read_failure_maps_each_error_kind() {
        assert_eq!(
            read_failure(ErrorKind::PermissionDenied),
            (Status::Unknown, Permission::RootOnly)
        );
        assert_eq!(
            read_failure(ErrorKind::NotFound),
            (Status::Unknown, Permission::User)
        );
        assert_eq!(
            read_failure(ErrorKind::Other),
            (Status::Unknown, Permission::Unknown)
        );
    }

    #[test]
    fn invalid_smt_cpu_lists_report_unknown() {
        for (siblings, isolated) in [("0-10000000000\n", "0\n"), ("0\n", "0-10000000000\n")] {
            let temp = TempRoot::new();
            temp.write("sys", "devices/system/cpu/smt/active", "1\n");
            temp.write(
                "sys",
                "devices/system/cpu/cpu0/topology/thread_siblings_list",
                siblings,
            );
            temp.write("sys", "devices/system/cpu/isolated", isolated);
            let check = Collector::new(temp.root(), context()).smt();
            assert_eq!(
                check.status,
                Status::Unknown,
                "siblings {siblings:?}, isolated {isolated:?}"
            );
            assert_eq!(
                check.value, "unknown",
                "siblings {siblings:?}, isolated {isolated:?}"
            );
        }
    }

    #[test]
    fn nominal_values_are_collected_from_an_injected_root() {
        let temp = TempRoot::new();
        temp.write("proc", "sys/kernel/osrelease", "6.8.0\n");
        temp.write(
            "proc",
            "cmdline",
            "quiet isolcpus=0 nohz_full=0 threadirqs mitigations=off root=UUID=secret\n",
        );
        temp.write("sys", "devices/system/cpu/isolated", "0\n");
        temp.write(
            "sys",
            "devices/system/cpu/cpu0/cpufreq/scaling_driver",
            "intel_pstate\n",
        );
        temp.write(
            "sys",
            "devices/system/cpu/cpu0/cpufreq/scaling_governor",
            "powersave\n",
        );
        temp.write("sys", "devices/system/cpu/smt/active", "0\n");
        temp.write(
            "sys",
            "kernel/mm/transparent_hugepage/enabled",
            "always [madvise] never\n",
        );
        let report = Collector::new(temp.root(), context()).collect();
        let release = report
            .checks
            .iter()
            .find(|c| c.id == "kernel.release")
            .unwrap();
        assert_eq!(release.value, "6.8.0");
        let isolation = report
            .checks
            .iter()
            .find(|c| c.id == "cmdline.isolcpus")
            .unwrap();
        assert!(!isolation.value.contains("UUID"));
        let governor = report
            .checks
            .iter()
            .find(|c| c.id == "cpu.governor")
            .unwrap();
        assert_eq!(governor.status, Status::Hint);
    }

    #[test]
    fn missing_files_are_unknown_and_do_not_stop_others() {
        let temp = TempRoot::new();
        temp.write("proc", "sys/kernel/osrelease", "6.8.0\n");
        let report = Collector::new(temp.root(), context()).collect();
        assert_eq!(
            report
                .checks
                .iter()
                .find(|c| c.id == "kernel.release")
                .unwrap()
                .status,
            Status::Info
        );
        assert_eq!(
            report
                .checks
                .iter()
                .find(|c| c.id == "cpu.thp")
                .unwrap()
                .status,
            Status::Unknown
        );
    }

    #[test]
    fn permission_denied_maps_to_root_only() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempRoot::new();
        let path = temp.0.join("proc/sys/kernel/osrelease");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "6.8.0\n").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        // SAFETY: geteuid has no arguments and no pointer outputs.
        if unsafe { libc::geteuid() } == 0 {
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644));
            return;
        }
        let check = Collector::new(temp.root(), context()).kernel_release();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(check.status, Status::Unknown);
        assert_eq!(check.permission, Permission::RootOnly);
    }

    #[test]
    fn non_irq_pid_stat_is_not_read() {
        use std::os::unix::fs::PermissionsExt;
        let temp = TempRoot::new();
        let pid = temp.0.join("proc/4242");
        std::fs::create_dir_all(&pid).unwrap();
        std::fs::write(pid.join("comm"), "consumer\n").unwrap();
        std::fs::write(pid.join("stat"), "unreadable\n").unwrap();
        std::fs::set_permissions(pid.join("stat"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let report = Collector::new(temp.root(), context()).collect();
        assert!(report.checks.iter().any(|c| c.id == "sound.servers"));
    }

    #[test]
    fn governor_exact_strings() {
        let temp = TempRoot::new();
        temp.write(
            "sys",
            "devices/system/cpu/cpu0/cpufreq/scaling_driver",
            "acpi-cpufreq\n",
        );
        temp.write(
            "sys",
            "devices/system/cpu/cpu0/cpufreq/scaling_governor",
            "schedutil\n",
        );
        let context = CollectContext {
            audio_core: None,
            requested_rt_priority: 70,
            device: "hw:0,0".into(),
        };
        let report = Collector::new(temp.root(), context).collect();
        let check = report
            .checks
            .iter()
            .find(|c| c.id == "cpu.governor")
            .unwrap();
        assert_eq!(
            check.value,
            "schedutil (acpi-cpufreq) on CPU 0 (audio core unknown)"
        );

        let temp = TempRoot::new();
        temp.write(
            "sys",
            "devices/system/cpu/cpu3/cpufreq/scaling_driver",
            "intel_pstate\n",
        );
        temp.write(
            "sys",
            "devices/system/cpu/cpu3/cpufreq/scaling_governor",
            "powersave\n",
        );
        temp.write(
            "sys",
            "devices/system/cpu/cpu3/cpufreq/energy_performance_preference",
            "balance_performance\n",
        );
        let context = CollectContext {
            audio_core: Some(3),
            requested_rt_priority: 70,
            device: "hw:0,0".into(),
        };
        let report = Collector::new(temp.root(), context).collect();
        let check = report
            .checks
            .iter()
            .find(|c| c.id == "cpu.governor")
            .unwrap();
        assert_eq!(
            check.value,
            "powersave (intel_pstate) on CPU 3, epp balance_performance"
        );
    }

    #[test]
    fn card_resolution_by_name_and_index() {
        let temp = TempRoot::new();
        temp.write("proc", "asound/card0/id", "Other\n");
        temp.write("proc", "asound/card1/id", "Another\n");
        temp.write("proc", "asound/card2/id", "U192k\n");

        let by_name = Collector::new(temp.root(), device_context("hw:CARD=U192k,DEV=0"));
        assert_eq!(by_name.resolve_card(), Some((2, 0)), "hw:CARD=U192k,DEV=0");

        let by_name_dev1 = Collector::new(temp.root(), device_context("hw:CARD=U192k,DEV=1"));
        assert_eq!(
            by_name_dev1.resolve_card(),
            Some((2, 1)),
            "hw:CARD=U192k,DEV=1"
        );

        let by_index = Collector::new(temp.root(), device_context("hw:2,0"));
        assert_eq!(by_index.resolve_card(), Some((2, 0)), "hw:2,0");

        let by_index_without_dev = Collector::new(temp.root(), device_context("hw:2"));
        assert_eq!(by_index_without_dev.resolve_card(), Some((2, 0)), "hw:2");

        let by_name_without_dev = Collector::new(temp.root(), device_context("hw:CARD=U192k"));
        assert_eq!(
            by_name_without_dev.resolve_card(),
            Some((2, 0)),
            "hw:CARD=U192k"
        );

        let missing = Collector::new(temp.root(), device_context("hw:CARD=Inexistant,DEV=0"));
        assert_eq!(missing.resolve_card(), None, "hw:CARD=Inexistant,DEV=0");
    }

    #[test]
    fn unknown_card_reports_card_unknown() {
        let temp = TempRoot::new();
        temp.write("proc", "asound/card0/id", "Other\n");
        let collector = Collector::new(temp.root(), device_context("hw:CARD=Inexistant,DEV=0"));
        assert_eq!(collector.resolve_card(), None);
        let report = collector.collect();
        for id in ["irq.vectors", "irq.affinity", "irq.thread", "sound.holder"] {
            let check = find_check(&report, id);
            assert_eq!(check.status, Status::Unknown, "{id} status");
            assert_eq!(check.value, "card unknown", "{id} value");
        }
    }

    #[test]
    fn card_without_pci_parent_reports_no_controller() {
        let temp = TempRoot::new();
        let iface = temp.0.join("sys/devices/usb1/1-2/1-2:1.0");
        std::fs::create_dir_all(&iface).unwrap();
        temp.link("sys", "class/sound/card2/device", &iface);
        temp.write("proc", "asound/card2/id", "U192k\n");

        let report = Collector::new(temp.root(), device_context("hw:CARD=U192k,DEV=0")).collect();
        for id in ["irq.vectors", "irq.affinity", "irq.thread"] {
            let check = find_check(&report, id);
            assert_eq!(check.status, Status::Unknown, "{id} status");
            assert_eq!(check.value, "no PCI controller found", "{id} value");
        }
    }

    #[test]
    fn card_irq_read_failure_reports_the_error() {
        let temp = TempRoot::new();
        temp.link(
            "sys",
            "class/sound/card2/device",
            &temp.0.join("sys/devices/missing"),
        );
        temp.write("proc", "asound/card2/id", "U192k\n");

        let report = Collector::new(temp.root(), device_context("hw:CARD=U192k,DEV=0")).collect();
        for id in ["irq.vectors", "irq.affinity", "irq.thread"] {
            let check = find_check(&report, id);
            assert_eq!(check.status, Status::Unknown, "{id} status");
            assert!(
                check
                    .value
                    .starts_with("cannot read the card's interrupts: "),
                "{id} value: {}",
                check.value
            );
            assert!(
                check.value.len() > "cannot read the card's interrupts: ".len(),
                "{id} value has no error: {}",
                check.value
            );
        }
    }

    #[test]
    fn holder_reads_only_the_requested_device() {
        let temp = TempRoot::new();
        temp.write("proc", "asound/card0/id", "Test\n");
        write_process(&temp, 4321, "pipewire");
        write_status(&temp, 0, "pcm0p", "closed", None);
        write_status(&temp, 0, "pcm0c", "closed", None);
        write_status(&temp, 0, "pcm3p", "RUNNING", Some(4321));

        let hw00 = holder_check_for(&temp, "hw:0,0");
        assert_eq!(hw00.status, Status::Ok, "hw:0,0 status");
        assert_eq!(hw00.value, "free", "hw:0,0 value");

        let hw03 = holder_check_for(&temp, "hw:0,3");
        assert_eq!(hw03.status, Status::Fail, "hw:0,3 status");
        assert_eq!(hw03.value, "used by pipewire (pid 4321)", "hw:0,3 value");
    }

    #[test]
    fn holder_without_dev_uses_device_zero() {
        let temp = TempRoot::new();
        temp.write("proc", "asound/card0/id", "Test\n");
        write_process(&temp, 4321, "pipewire");
        write_status(&temp, 0, "pcm0p", "closed", None);
        write_status(&temp, 0, "pcm0c", "closed", None);
        write_status(&temp, 0, "pcm3p", "RUNNING", Some(4321));

        let by_name = holder_check_for(&temp, "hw:CARD=Test");
        assert_eq!(by_name.status, Status::Ok, "hw:CARD=Test status");
        assert_eq!(by_name.value, "free", "hw:CARD=Test value");

        let by_index = holder_check_for(&temp, "hw:0");
        assert_eq!(by_index.status, Status::Ok, "hw:0 status");
        assert_eq!(by_index.value, "free", "hw:0 value");

        let by_name_dev3 = holder_check_for(&temp, "hw:CARD=Test,DEV=3");
        assert_eq!(by_name_dev3.status, Status::Fail, "DEV=3 status");
        assert_eq!(
            by_name_dev3.value, "used by pipewire (pid 4321)",
            "DEV=3 value"
        );
    }

    #[test]
    fn threadirqs_follows_the_kernel_realtime_state() {
        for (cmdline, realtime, status, value, recommendation) in [
            ("quiet\n", "1\n", Status::Ok, "implied by PREEMPT_RT", None),
            ("quiet threadirqs\n", "1\n", Status::Ok, "present", None),
            (
                "quiet\n",
                "0\n",
                Status::Hint,
                "absent",
                Some("threadirqs.absent"),
            ),
        ] {
            let temp = TempRoot::new();
            temp.write("sys", "kernel/realtime", realtime);
            temp.write("proc", "cmdline", cmdline);
            let report = Collector::new(temp.root(), context()).collect();
            let check = find_check(&report, "cmdline.threadirqs");
            assert_eq!(check.status, status, "realtime {realtime:?}, {cmdline:?}");
            assert_eq!(check.value, value, "realtime {realtime:?}, {cmdline:?}");
            assert_eq!(
                check.recommendation_id, recommendation,
                "realtime {realtime:?}, {cmdline:?}"
            );
        }
    }

    #[test]
    fn sound_holder_tree() {
        let self_pid = std::process::id();
        for pcm in ["pcm0c", "pcm0p"] {
            let temp = TempRoot::new();
            write_status(&temp, 0, "pcm0c", "closed", None);
            write_status(&temp, 0, "pcm0p", "closed", None);
            let check = holder_check(&temp);
            assert_eq!(check.status, Status::Ok, "{pcm} closed: status");
            assert_eq!(check.value, "free", "{pcm} closed: value");

            let temp = TempRoot::new();
            write_process(&temp, self_pid, "nam-tui");
            write_status(&temp, 0, pcm, "RUNNING", Some(self_pid));
            let check = holder_check(&temp);
            assert_eq!(check.status, Status::Ok, "{pcm} self: status");
            assert_eq!(check.value, "used by nam-tui", "{pcm} self: value");

            let temp = TempRoot::new();
            let tid = self_pid + 100_000;
            write_thread(&temp, tid, self_pid, "nam-audio", "nam-tui");
            write_status(&temp, 0, pcm, "RUNNING", Some(tid));
            let check = holder_check(&temp);
            assert_eq!(check.status, Status::Ok, "{pcm} self thread: status");
            assert_eq!(check.value, "used by nam-tui", "{pcm} self thread: value");

            let temp = TempRoot::new();
            write_process(&temp, 4321, "pipewire");
            write_status(&temp, 0, pcm, "RUNNING", Some(4321));
            let check = holder_check(&temp);
            assert_eq!(check.status, Status::Fail, "{pcm} pipewire: status");
            assert_eq!(
                check.value, "used by pipewire (pid 4321)",
                "{pcm} pipewire: value"
            );

            let temp = TempRoot::new();
            write_thread(&temp, 60_001, 4321, "data-loop.0", "pipewire");
            write_status(&temp, 0, pcm, "RUNNING", Some(60_001));
            let check = holder_check(&temp);
            assert_eq!(check.status, Status::Fail, "{pcm} pipewire thread: status");
            assert_eq!(
                check.value, "used by pipewire (pid 4321)",
                "{pcm} pipewire thread: value"
            );

            let temp = TempRoot::new();
            write_status(&temp, 0, pcm, "RUNNING", Some(9999));
            let check = holder_check(&temp);
            assert_eq!(check.status, Status::Fail, "{pcm} missing owner: status");
            assert_eq!(
                check.value, "used by unknown (pid 9999)",
                "{pcm} missing owner: value"
            );

            let temp = TempRoot::new();
            std::fs::create_dir_all(temp.0.join("proc/4322/comm")).unwrap();
            write_status(&temp, 0, pcm, "RUNNING", Some(4322));
            let check = holder_check(&temp);
            assert_eq!(check.status, Status::Fail, "{pcm} unreadable: status");
            assert_eq!(
                check.value, "used by unknown (pid 4322)",
                "{pcm} unreadable: value"
            );
        }
    }

    #[test]
    fn sound_servers_tree() {
        let temp = TempRoot::new();
        let check = servers_check(&temp);
        assert_eq!(check.status, Status::Info, "none: status");
        assert_eq!(check.value, "none", "none: value");

        let temp = TempRoot::new();
        write_process(&temp, 100, "pipewire");
        write_process(&temp, 101, "pipewire-pulse");
        write_process(&temp, 102, "bash");
        let check = servers_check(&temp);
        assert_eq!(check.status, Status::Info, "pipewire family: status");
        assert_eq!(
            check.value, "pipewire (running, not used by nam-tui)",
            "pipewire family: value"
        );

        let temp = TempRoot::new();
        write_process(&temp, 200, "pulseaudio");
        let check = servers_check(&temp);
        assert_eq!(
            check.value, "pulseaudio (running, not used by nam-tui)",
            "pulseaudio: value"
        );

        let temp = TempRoot::new();
        write_process(&temp, 300, "jackd");
        write_process(&temp, 301, "jackdbus");
        let check = servers_check(&temp);
        assert_eq!(
            check.value, "jack (running, not used by nam-tui)",
            "jack family: value"
        );
    }

    fn seed_card_with_irq(temp: &TempRoot, affinity: &str) -> PathBuf {
        let base = temp.0.join("sys");
        let pci = base.join("devices/pci0000:00/0000:00:1f.3");
        std::fs::create_dir_all(pci.join("msi_irqs")).unwrap();
        std::fs::create_dir_all(base.join("bus/pci")).unwrap();
        std::fs::write(pci.join("msi_irqs/128"), "").unwrap();
        std::os::unix::fs::symlink(base.join("bus/pci"), pci.join("subsystem")).unwrap();
        temp.link("sys", "class/sound/card0/device", &pci);
        temp.write("proc", "asound/card0/id", "Test\n");
        temp.write("sys", "kernel/irq/128/actions", "snd_hda\n");
        temp.write("proc", "irq/128/effective_affinity_list", affinity)
    }

    fn affinity_check(temp: &TempRoot) -> SystemCheck {
        let report = Collector::new(temp.root(), context()).collect();
        find_check(&report, "irq.affinity").clone()
    }

    #[test]
    fn irq_affinity_unreadable_is_unknown() {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: geteuid has no arguments and no pointer outputs.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let temp = TempRoot::new();
        let path = seed_card_with_irq(&temp, "0\n");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        let check = affinity_check(&temp);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(check.status, Status::Unknown, "unreadable status");
        assert_eq!(check.value, "unknown", "unreadable value");
    }

    #[test]
    fn irq_affinity_empty_is_unknown() {
        let temp = TempRoot::new();
        seed_card_with_irq(&temp, "");
        let check = affinity_check(&temp);
        assert_eq!(check.status, Status::Unknown, "empty status");
        assert_eq!(check.value, "unknown", "empty value");
    }

    #[test]
    fn irq_affinity_valid_and_invalid_lists_keep_their_status() {
        let temp = TempRoot::new();
        seed_card_with_irq(&temp, "2\n");
        let check = affinity_check(&temp);
        assert_eq!(check.status, Status::Ok, "valid status");
        assert_eq!(check.value, "not on the audio core", "valid value");

        let temp = TempRoot::new();
        seed_card_with_irq(&temp, "0-10000000000\n");
        let check = affinity_check(&temp);
        assert_eq!(check.status, Status::Unknown, "invalid status");
        assert_eq!(check.value, "unknown", "invalid value");
    }

    #[test]
    fn legacy_pci_irq_source() {
        let temp = TempRoot::new();
        let base = temp.0.join("sys");
        let pci = base.join("devices/pci0000:00/0000:00:1f.3");
        std::fs::create_dir_all(&pci).unwrap();
        std::fs::create_dir_all(base.join("bus/pci")).unwrap();
        std::fs::write(pci.join("class"), "040300\n").unwrap();
        std::fs::write(pci.join("irq"), "16\n").unwrap();
        std::os::unix::fs::symlink(base.join("bus/pci"), pci.join("subsystem")).unwrap();
        temp.link("sys", "class/sound/card0/device", &pci);
        temp.write("proc", "asound/card0/id", "Test\n");
        temp.write(
            "proc",
            "interrupts",
            " 16: 1 IR-IO-APIC 16-fasteoi snd_hda\n",
        );
        let context = CollectContext {
            audio_core: Some(0),
            requested_rt_priority: 70,
            device: "hw:CARD=Test,DEV=0".into(),
        };
        let report = Collector::new(temp.root(), context).collect();
        let vectors = report
            .checks
            .iter()
            .find(|c| c.id == "irq.vectors")
            .unwrap();
        assert!(vectors.source.ends_with("irq"));
        assert!(vectors.value.contains("16"));
    }

    #[test]
    fn irq_thread_prefix_requires_the_separator() {
        let temp = TempRoot::new();
        let pid = temp.0.join("proc/777");
        std::fs::create_dir_all(&pid).unwrap();
        std::fs::write(pid.join("comm"), "irq/1280-other\n").unwrap();
        let fields = format!("{} 50 1", vec!["S"; 37].join(" "));
        std::fs::write(pid.join("stat"), format!("777 (irq/1280-other) {fields}\n")).unwrap();
        let collector = Collector::new(temp.root(), context());
        assert!(collector
            .find_irq_thread(128, &collector.scan_processes())
            .is_none());
    }

    #[test]
    fn usb_controller_tree_and_distractors() {
        use std::os::unix::fs::symlink;
        let temp = TempRoot::new();
        let base = temp.0.join("sys");
        let pci = base.join("devices/pci0000:00/0000:00:08.1/0000:05:00.3");
        std::fs::create_dir_all(pci.join("msi_irqs")).unwrap();
        std::fs::create_dir_all(base.join("bus/pci")).unwrap();
        std::fs::write(
            pci.join("class"),
            "0c0330
",
        )
        .unwrap();
        std::fs::write(
            pci.join("irq"),
            "16
",
        )
        .unwrap();
        std::fs::write(pci.join("msi_irqs/128"), "").unwrap();
        std::fs::write(pci.join("msi_irqs/129"), "").unwrap();
        std::fs::write(pci.join("msi_irqs/130"), "").unwrap();
        let parent = base.join("devices/pci0000:00/0000:00:08.1");
        std::fs::create_dir_all(parent.join("msi_irqs")).unwrap();
        std::fs::write(
            parent.join("class"),
            "060400
",
        )
        .unwrap();
        std::fs::write(parent.join("msi_irqs/999"), "").unwrap();
        let iface = pci.join("usb1/1-2/1-2:1.0");
        std::fs::create_dir_all(&iface).unwrap();
        symlink(base.join("bus/pci"), pci.join("subsystem")).unwrap();
        symlink(base.join("bus/pci"), parent.join("subsystem")).unwrap();
        let usb_bus = base.join("bus/usb");
        std::fs::create_dir_all(&usb_bus).unwrap();
        for path in [pci.join("usb1"), pci.join("usb1/1-2"), iface.clone()] {
            std::fs::create_dir_all(&path).unwrap();
            symlink(&usb_bus, path.join("subsystem")).unwrap();
        }
        temp.write(
            "proc",
            "asound/card1/id",
            "U192k
",
        );
        temp.link("sys", "class/sound/card1/device", &iface);
        temp.write("proc", "irq/128/effective_affinity_list", "0\n");
        temp.write("sys", "kernel/irq/128/actions", "xhci_hcd\n");
        temp.write("proc", "irq/129/smp_affinity_list", "2\n");
        let pid = temp.0.join("proc/1234");
        std::fs::create_dir_all(&pid).unwrap();
        std::fs::write(pid.join("comm"), "irq/128-xhci_hcd\n").unwrap();
        let mut fields = vec!["S"; 37].join(" ");
        fields.push_str(" 50 1");
        std::fs::write(
            pid.join("stat"),
            format!("1234 (irq/128-xhci_hcd) {fields}\n"),
        )
        .unwrap();
        let decoy = temp.0.join("proc/5678");
        std::fs::create_dir_all(&decoy).unwrap();
        std::fs::write(decoy.join("comm"), "irq/12-i8042\n").unwrap();
        std::fs::write(
            decoy.join("stat"),
            format!("5678 (irq/12-i8042) {fields}\n"),
        )
        .unwrap();
        let context = CollectContext {
            audio_core: Some(0),
            requested_rt_priority: 70,
            device: "hw:CARD=U192k,DEV=0".into(),
        };
        let collector = Collector::new(temp.root(), context);
        let report = collector.collect();
        let vectors = report
            .checks
            .iter()
            .find(|c| c.id == "irq.vectors")
            .unwrap();
        assert!(vectors.value.contains("0000:05:00.3"));
        assert!(vectors.source.ends_with("msi_irqs"));
        assert!(vectors.value.contains("128"));
        assert!(!vectors.value.contains("129"));
        assert!(!vectors.value.contains("130"));
        let threads = report.checks.iter().find(|c| c.id == "irq.thread").unwrap();
        assert_eq!(threads.status, Status::Ok);
        let affinity = report
            .checks
            .iter()
            .find(|c| c.id == "irq.affinity")
            .unwrap();
        assert_eq!(affinity.status, Status::Hint);
    }

    #[test]
    #[ignore = "collects the real machine"]
    fn system_collect_real() {
        let collector = Collector::real(CollectContext {
            audio_core: None,
            requested_rt_priority: 70,
            device: std::env::var("NAM_TUI_DEVICE").unwrap_or_else(|_| "hw:0,0".to_string()),
        });
        let report = collector.collect();
        for check in &report.checks {
            println!(
                "{} | {:?} | {} | {} | {:?}",
                check.id, check.status, check.value, check.source, check.permission
            );
        }
        let mut times = Vec::new();
        for _ in 0..20 {
            let start = std::time::Instant::now();
            let _ = collector.collect();
            times.push(start.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(|a, b| a.partial_cmp(b).unwrap());
        println!(
            "collect ms min={:.2} median={:.2} max={:.2}",
            times[0], times[10], times[19]
        );
        assert!(times[10] < 20.0, "collection median exceeds 20 ms");
    }
}
