//! Pure parsers for kernel and ALSA text. No filesystem access.

/// Format a CPU list such as `0-3,8,10-11`.
pub fn format_cpu_list(cpus: &[usize]) -> String {
    let mut sorted = cpus.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts = Vec::new();
    let mut index = 0;
    while index < sorted.len() {
        let start = sorted[index];
        let mut end = start;
        while index + 1 < sorted.len() && sorted[index + 1] == end + 1 {
            index += 1;
            end = sorted[index];
        }
        parts.push(if start == end {
            start.to_string()
        } else {
            format!("{start}-{end}")
        });
        index += 1;
    }
    parts.join(",")
}

/// Longest accepted CPU-list input (64 KiB), matching NeuralAmpModeler-rs.
const MAX_CPU_LIST_INPUT_BYTES: usize = 64 * 1024;

/// Largest accepted CPU index, matching `CPU_SETSIZE` in NeuralAmpModeler-rs.
const MAX_CPU_LIST_ENTRIES: usize = libc::CPU_SETSIZE as usize;

/// Why a CPU list could not be expanded within its budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuListError {
    InputTooLong,
    CpuIndexOutOfRange,
    TooManyCpus,
}

/// Parses a Linux CPU list such as `0-3,8,10-11` under NeuralAmpModeler-rs's bounds.
///
/// Malformed parts are skipped. A budget violation returns an error and never
/// a partial expansion.
pub fn try_parse_cpu_list(text: &str) -> Result<Vec<usize>, CpuListError> {
    if text.len() > MAX_CPU_LIST_INPUT_BYTES {
        return Err(CpuListError::InputTooLong);
    }
    let mut result = Vec::new();
    for part in text.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start, end)) = part.split_once('-') {
            let (Ok(start), Ok(end)) = (start.trim().parse::<usize>(), end.trim().parse::<usize>())
            else {
                continue;
            };
            if start > end {
                continue;
            }
            if end >= MAX_CPU_LIST_ENTRIES {
                return Err(CpuListError::CpuIndexOutOfRange);
            }
            let span = end - start + 1;
            if span > MAX_CPU_LIST_ENTRIES - result.len() {
                return Err(CpuListError::TooManyCpus);
            }
            result.extend(start..=end);
        } else if let Ok(cpu) = part.parse::<usize>() {
            if cpu >= MAX_CPU_LIST_ENTRIES {
                return Err(CpuListError::CpuIndexOutOfRange);
            }
            if result.len() >= MAX_CPU_LIST_ENTRIES {
                return Err(CpuListError::TooManyCpus);
            }
            result.push(cpu);
        }
    }
    result.sort_unstable();
    result.dedup();
    Ok(result)
}

/// Parse the `Tgid:` line of `/proc/<pid>/status`.
pub fn parse_tgid(text: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        line.strip_prefix("Tgid:")
            .and_then(|value| value.trim().parse().ok())
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CmdlineArg {
    pub key: String,
    pub value: Option<String>,
}

/// Parse `/proc/cmdline`, including quoted values.
pub fn parse_cmdline(text: &str) -> Vec<CmdlineArg> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    for ch in text.chars().chain(std::iter::once(' ')) {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => quote = Some(ch),
            (None, c) if c.is_whitespace() => {
                if !current.is_empty() {
                    let (key, value) = match current.split_once('=') {
                        Some((key, value)) => (key.to_string(), Some(value.to_string())),
                        None => (current.clone(), None),
                    };
                    args.push(CmdlineArg { key, value });
                    current.clear();
                }
            }
            (None, c) => current.push(c),
        }
    }
    args
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterruptLine {
    pub irq: u32,
    pub total: u64,
    pub description: String,
}

/// Parse `/proc/interrupts`; lines that are not IRQ rows are ignored.
pub fn parse_interrupts(text: &str) -> Vec<InterruptLine> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace().peekable();
            let irq = fields.next()?.trim_end_matches(':').parse().ok()?;
            let mut counts = Vec::new();
            while fields
                .peek()
                .is_some_and(|field| field.chars().all(|c| c.is_ascii_digit()))
            {
                counts.push(fields.next()?.parse().ok()?);
            }
            let rest: Vec<&str> = fields.collect();
            Some(InterruptLine {
                irq,
                total: counts.iter().sum(),
                description: rest.join(" "),
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PidStat {
    pub comm: String,
    pub policy: i32,
    pub rt_priority: i32,
}

/// Parse `/proc/<pid>/stat`; `comm` may contain spaces and parentheses.
pub fn parse_pid_stat(text: &str) -> Option<PidStat> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    if close <= open {
        return None;
    }
    let comm = text[open + 1..close].to_string();
    let fields: Vec<&str> = text[close + 1..].split_whitespace().collect();
    // After comm, fields[0] is state (field 3); policy is field 41, rt_priority field 40.
    let policy = fields.get(38)?.parse().ok()?;
    let rt_priority = fields.get(37)?.parse().ok()?;
    Some(PidStat {
        comm,
        policy,
        rt_priority,
    })
}

/// Return the bracketed choice from a THP file.
pub fn parse_thp(text: &str) -> Option<String> {
    let start = text.find('[')?;
    let end = text[start + 1..].find(']')? + start + 1;
    Some(text[start + 1..end].to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlsaStatus {
    pub state: String,
    pub owner_pid: Option<u32>,
}

/// Parse a PCM substream `status` file.
pub fn parse_alsa_status(text: &str) -> AlsaStatus {
    let mut state = String::new();
    let mut owner_pid = None;
    for line in text.lines() {
        if let Some((key, value)) = line.split_once(':') {
            match key.trim() {
                "state" => state = value.trim().to_string(),
                "owner_pid" => owner_pid = value.trim().parse().ok(),
                _ => {}
            }
        }
    }
    AlsaStatus { state, owner_pid }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KernelVersionTokens {
    pub rt: bool,
    pub dynamic: bool,
    pub preempt: bool,
}

/// Parse the flags in `/proc/sys/kernel/version`.
pub fn parse_kernel_version(text: &str) -> KernelVersionTokens {
    let upper = text.to_ascii_uppercase();
    KernelVersionTokens {
        rt: upper.contains("PREEMPT_RT"),
        dynamic: upper.contains("PREEMPT_DYNAMIC"),
        preempt: upper.split_whitespace().any(|token| token == "PREEMPT"),
    }
}

/// Parse PREEMPT configuration from a kernel config file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KernelConfig {
    pub boot_mode: Option<String>,
    pub dynamic: bool,
}

/// Parse exact PREEMPT config lines; order does not matter.
pub fn parse_kernel_config(text: &str) -> KernelConfig {
    let mut config = KernelConfig::default();
    for line in text.lines().map(str::trim) {
        match line {
            "CONFIG_PREEMPT_RT=y" => config.boot_mode = Some("rt".to_string()),
            "CONFIG_PREEMPT_LAZY=y" => config.boot_mode = Some("lazy".to_string()),
            "CONFIG_PREEMPT=y" => config.boot_mode = Some("full".to_string()),
            "CONFIG_PREEMPT_VOLUNTARY=y" => config.boot_mode = Some("voluntary".to_string()),
            "CONFIG_PREEMPT_NONE=y" => config.boot_mode = Some("none".to_string()),
            "CONFIG_PREEMPT_DYNAMIC=y" => config.dynamic = true,
            _ => {}
        }
    }
    config
}

/// Parse the current mode from debugfs, e.g. `none voluntary (full) lazy`.
pub fn parse_debugfs_preempt(text: &str) -> Option<String> {
    let start = text.find('(')?;
    let end = text[start + 1..].find(')')? + start + 1;
    Some(text[start + 1..end].trim().to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_lists_and_malformed_input() {
        assert_eq!(
            try_parse_cpu_list("0-3,8,10-11").expect("valid list"),
            vec![0, 1, 2, 3, 8, 10, 11]
        );
        assert_eq!(
            try_parse_cpu_list("").expect("valid list"),
            Vec::<usize>::new()
        );
        assert_eq!(try_parse_cpu_list("x,9-7,,3").expect("valid list"), vec![3]);
        assert_eq!(format_cpu_list(&[0, 1, 2, 3, 8, 10, 11]), "0-3,8,10-11");
        assert_eq!(
            format_cpu_list(&try_parse_cpu_list("0-3,8,10-11").expect("valid list")),
            "0-3,8,10-11"
        );
    }

    #[test]
    fn cpu_list_parser_is_bounded() {
        assert_eq!(
            try_parse_cpu_list("0-10000000000"),
            Err(CpuListError::CpuIndexOutOfRange)
        );
        assert_eq!(
            try_parse_cpu_list("0-1024"),
            Err(CpuListError::CpuIndexOutOfRange)
        );
        assert_eq!(try_parse_cpu_list("1023"), Ok(vec![1023]));
        assert_eq!(try_parse_cpu_list("0-1023"), Ok((0..1024).collect()));
        assert_eq!(
            try_parse_cpu_list("0-1023,0-1023"),
            Err(CpuListError::TooManyCpus)
        );
        let oversized = "1,".repeat(64 * 1024);
        assert_eq!(
            try_parse_cpu_list(&oversized),
            Err(CpuListError::InputTooLong)
        );
        assert_eq!(try_parse_cpu_list("3,2,1,0"), Ok(vec![0, 1, 2, 3]));
        for (valid, expected) in [
            ("0-3,8,10-11", vec![0, 1, 2, 3, 8, 10, 11]),
            ("", Vec::new()),
            ("x,9-7,,3", vec![3]),
        ] {
            assert_eq!(try_parse_cpu_list(valid), Ok(expected));
        }
    }

    #[test]
    fn cmdline_values_and_quotes() {
        let args = parse_cmdline("a=1 b \"c=d e\" flag");
        assert_eq!(
            args[0],
            CmdlineArg {
                key: "a".into(),
                value: Some("1".into())
            }
        );
        assert_eq!(args[1].key, "b");
        assert_eq!(args[2].key, "c");
        assert_eq!(args[2].value.as_deref(), Some("d e"));
        assert_eq!(args[3].value, None);
        assert!(parse_cmdline("").is_empty());
    }

    #[test]
    fn interrupts_skip_headers_and_sum_counts() {
        let text = include_str!("fixtures/proc_interrupts.txt");
        let lines = parse_interrupts(text);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].irq, 128);
        assert_eq!(lines[0].total, 5);
        assert!(lines[0].description.contains("0-edge"));
        assert!(lines[0].description.contains("xhci_hcd"));
    }

    #[test]
    fn pid_stat_preserves_parentheses_in_comm() {
        let text = format!("42 (worker (rt) x) S {}70 99", "1 ".repeat(36));
        let stat = parse_pid_stat(&text).expect("stat");
        assert_eq!(stat.comm, "worker (rt) x");
        assert_eq!(stat.policy, 99);
        assert_eq!(stat.rt_priority, 70);
        assert!(parse_pid_stat("").is_none());
    }

    #[test]
    fn tgid_is_read_from_proc_status() {
        assert_eq!(parse_tgid("Name:\tdata-loop.0\nTgid:\t4242\n"), Some(4242));
        assert_eq!(parse_tgid("Name:\tbash\n"), None);
        assert_eq!(parse_tgid(""), None);
    }

    #[test]
    fn thp_status_and_kernel_tokens() {
        assert_eq!(
            parse_thp(include_str!("fixtures/thp.txt")),
            Some("madvise".into())
        );
        assert_eq!(
            parse_alsa_status("state: RUNNING\nowner_pid: 123\n"),
            AlsaStatus {
                state: "RUNNING".into(),
                owner_pid: Some(123)
            }
        );
        let tokens = parse_kernel_version(include_str!("fixtures/kernel_version_dynamic.txt"));
        assert!(tokens.dynamic && !tokens.rt);
        assert_eq!(
            parse_cmdline(include_str!("fixtures/cmdline.txt"))[1]
                .value
                .as_deref(),
            Some("2-3")
        );
        let config = parse_kernel_config(include_str!("fixtures/kernel_config_dynamic.txt"));
        assert_eq!(config.boot_mode.as_deref(), Some("voluntary"));
        assert!(config.dynamic);
        assert_eq!(
            parse_debugfs_preempt("none voluntary (full) lazy"),
            Some("full".into())
        );
        assert!(parse_debugfs_preempt("none").is_none());
    }

    #[test]
    fn kernel_config_preempt_modes_with_and_without_dynamic() {
        for (line, mode) in [
            ("CONFIG_PREEMPT_NONE=y", "none"),
            ("CONFIG_PREEMPT_VOLUNTARY=y", "voluntary"),
            ("CONFIG_PREEMPT=y", "full"),
            ("CONFIG_PREEMPT_RT=y", "rt"),
            ("CONFIG_PREEMPT_LAZY=y", "lazy"),
        ] {
            let without = parse_kernel_config(line);
            assert_eq!(without.boot_mode.as_deref(), Some(mode), "{line}");
            assert!(!without.dynamic, "{line}");

            let with = parse_kernel_config(&format!("{line}\nCONFIG_PREEMPT_DYNAMIC=y\n"));
            assert_eq!(with.boot_mode.as_deref(), Some(mode), "{line}");
            assert!(with.dynamic, "{line}");
        }
    }

    #[test]
    fn kernel_config_ignores_not_set_lines() {
        let text = "\
# CONFIG_PREEMPT is not set
# CONFIG_PREEMPT_NONE is not set
# CONFIG_PREEMPT_RT is not set
# CONFIG_PREEMPT_DYNAMIC is not set
";
        assert_eq!(parse_kernel_config(text), KernelConfig::default());
    }

    #[test]
    fn kernel_config_real_fixture_is_voluntary_dynamic() {
        let config = parse_kernel_config(include_str!(
            "../../tests/fixtures/kernel-config-preempt-6.8.0-110-generic.txt"
        ));
        assert_eq!(config.boot_mode.as_deref(), Some("voluntary"));
        assert!(config.dynamic);
    }

    #[test]
    fn kernel_config_ignores_preempt_prefixes() {
        let text = "\
CONFIG_PREEMPT_BUILD=y
CONFIG_PREEMPTION=y
CONFIG_PREEMPT_COUNT=y
CONFIG_PREEMPT_RCU=y
CONFIG_PREEMPT_NOTIFIERS=y
CONFIG_HAVE_PREEMPT_DYNAMIC=y
CONFIG_HAVE_PREEMPT_DYNAMIC_CALL=y
CONFIG_DRM_I915_PREEMPT_TIMEOUT=640
CONFIG_DRM_I915_PREEMPT_TIMEOUT_COMPUTE=7500
CONFIG_DRM_XE_PREEMPT_TIMEOUT=640000
CONFIG_DRM_XE_PREEMPT_TIMEOUT_MAX=10000000
CONFIG_DRM_XE_PREEMPT_TIMEOUT_MIN=1
";
        assert_eq!(parse_kernel_config(text), KernelConfig::default());
    }
}
