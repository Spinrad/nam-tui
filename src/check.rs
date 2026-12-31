//! Static launch-time diagnostic for the host environment.
//!
//! This is deliberately not the full 12-point RT audit: it does not start the
//! audio thread, change scheduling, or inject xruns.  It reports the facts that
//! can be checked safely before the TUI starts.

use std::path::Path;

use neural_amp_modeler_rs::rt_hardening::CpuSelectionReason;
use serde::Serialize;

use crate::alsa::devices;
use crate::cli::Config;
use crate::irs;
use crate::models;
use crate::rt::Hardening;
use crate::system::collect::{CollectContext, Collector};
use crate::system::rules::{self, CoreReason};
use crate::system::strings;
use crate::system::{Permission, Scope, Status, SystemCheck, SystemReport};
use crate::text::plural;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
    Info,
    Unknown,
}

const TAG_OK: &str = "[ OK ]";
const TAG_INFO: &str = "[INFO]";
const TAG_HINT: &str = "[TIP ]";
const TAG_WARN: &str = "[WARN]";
const TAG_FAIL: &str = "[FAIL]";
const TAG_UNKNOWN: &str = "[ ?? ]";

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Self::Ok => TAG_OK,
            Self::Warn => TAG_WARN,
            Self::Fail => TAG_FAIL,
            Self::Info => TAG_INFO,
            Self::Unknown => TAG_UNKNOWN,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Info => "info",
            Self::Unknown => "unknown",
        }
    }

    fn status(self) -> Status {
        match self {
            Self::Ok => Status::Ok,
            Self::Warn => Status::Warn,
            Self::Fail => Status::Fail,
            Self::Info => Status::Info,
            Self::Unknown => Status::Unknown,
        }
    }
}

fn status_tag(status: Status) -> &'static str {
    match status {
        Status::Ok => TAG_OK,
        Status::Info => TAG_INFO,
        Status::Hint => TAG_HINT,
        Status::Warn => TAG_WARN,
        Status::Fail => TAG_FAIL,
        Status::Unknown => TAG_UNKNOWN,
    }
}

#[derive(Clone, Debug)]
struct StartupLine {
    level: Level,
    text: String,
}

struct Report {
    out: String,
    lines: Vec<StartupLine>,
    failures: u32,
    warnings: u32,
}

impl Report {
    fn new() -> Self {
        Self {
            out: String::new(),
            lines: Vec::new(),
            failures: 0,
            warnings: 0,
        }
    }

    fn line(&mut self, level: Level, message: impl AsRef<str>) {
        if level == Level::Fail {
            self.failures += 1;
        } else if level == Level::Warn {
            self.warnings += 1;
        }
        let text = message.as_ref().to_string();
        self.lines.push(StartupLine {
            level,
            text: text.clone(),
        });
        self.out.push_str(level.tag());
        self.out.push(' ');
        self.out.push_str(&text);
        self.out.push('\n');
    }
}

/// Lines counted by the final summary: the historical ones plus the System
/// section as it is displayed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    failures: u32,
    warnings: u32,
    hints: u32,
}

impl Counts {
    fn summary(self) -> String {
        if self.failures > 0 {
            return format!(
                "{} {}, {} {}: fix the errors above before starting nam-tui.",
                self.failures,
                plural(self.failures, "error", "errors"),
                self.warnings,
                plural(self.warnings, "warning", "warnings")
            );
        }
        let warnings = format!(
            "{} {}",
            self.warnings,
            plural(self.warnings, "warning", "warnings")
        );
        if self.warnings > 0 {
            if self.hints > 0 {
                format!(
                    "No blocking problems; {warnings} and {} {} above.",
                    self.hints,
                    plural(self.hints, "tip", "tips")
                )
            } else {
                format!("No blocking problems; {warnings} above.")
            }
        } else if self.hints > 0 {
            format!(
                "All checks passed; {} {} above.",
                self.hints,
                plural(self.hints, "tip", "tips")
            )
        } else {
            "All checks passed.".to_string()
        }
    }
}

const HIDDEN_CHECK_IDS: [&str; 3] = ["kernel.release", "rt.rtprio", "rt.memlock"];

/// Checks that the System section displays, in report order.
fn displayed_checks(report: &SystemReport) -> impl Iterator<Item = &SystemCheck> {
    report
        .checks
        .iter()
        .filter(|check| check.scope == Scope::Both && !HIDDEN_CHECK_IDS.contains(&check.id))
}

/// Shows the rows printed by --check: Both scope only, without HIDDEN_CHECK_IDS.
pub(crate) fn visible_checks(report: &SystemReport) -> Vec<&SystemCheck> {
    let mut checks = Vec::new();
    for &section in rules::SECTION_IDS {
        checks.extend(displayed_checks(report).filter(|check| check.section == section));
    }
    checks
}

fn overall_rank(status: Status) -> u8 {
    match status {
        Status::Fail => 2,
        Status::Warn => 1,
        _ => 0,
    }
}

fn overall(report: &Report, system: &SystemReport) -> &'static str {
    let rank = report
        .lines
        .iter()
        .map(|line| overall_rank(line.level.status()))
        .chain(
            visible_checks(system)
                .into_iter()
                .map(|check| overall_rank(check.status)),
        )
        .max()
        .unwrap_or(0);
    match rank {
        2 => "fail",
        1 => "warn",
        _ => "ok",
    }
}

fn count(report: &Report, system: &SystemReport) -> Counts {
    let mut counts = Counts {
        failures: report.failures,
        warnings: report.warnings,
        hints: 0,
    };
    for check in visible_checks(system) {
        match check.status {
            Status::Fail => counts.failures += 1,
            Status::Warn => counts.warnings += 1,
            Status::Hint => counts.hints += 1,
            _ => {}
        }
    }
    counts
}

#[derive(Serialize)]
struct JsonReport {
    schema_version: u16,
    nam_tui_version: String,
    overall: &'static str,
    counts: JsonCounts,
    startup: Vec<JsonStartup>,
    checks: Vec<JsonCheck>,
}

#[derive(Serialize)]
struct JsonCounts {
    fail: u32,
    warn: u32,
    hint: u32,
}

#[derive(Serialize)]
struct JsonStartup {
    status: &'static str,
    text: String,
}

#[derive(Serialize)]
struct JsonCheck {
    id: &'static str,
    section: &'static str,
    label: &'static str,
    status: &'static str,
    value: String,
    source: String,
    permission: &'static str,
    recommendation_id: Option<&'static str>,
    recommendation: Option<&'static str>,
}

fn permission_str(permission: Permission) -> &'static str {
    match permission {
        Permission::User => "user",
        Permission::RootOnly => "root_only",
        Permission::Unknown => "unknown",
    }
}

fn json_check(check: &SystemCheck) -> JsonCheck {
    JsonCheck {
        id: check.id,
        section: check.section,
        label: strings::text("label", check.id).unwrap_or(check.id),
        status: check.status.as_str(),
        value: check.value.clone(),
        source: check.source.clone(),
        permission: permission_str(check.permission),
        recommendation_id: check.recommendation_id,
        recommendation: check
            .recommendation_id
            .map(|id| strings::text("recommendation", id).unwrap_or(id)),
    }
}

fn json_output(
    report: &Report,
    system: &SystemReport,
    version: &str,
) -> Result<String, serde_json::Error> {
    let counts = count(report, system);
    let document = JsonReport {
        schema_version: SystemReport::SCHEMA_VERSION,
        nam_tui_version: version.to_string(),
        overall: overall(report, system),
        counts: JsonCounts {
            fail: counts.failures,
            warn: counts.warnings,
            hint: counts.hints,
        },
        startup: report
            .lines
            .iter()
            .map(|line| JsonStartup {
                status: line.level.as_str(),
                text: line.text.clone(),
            })
            .collect(),
        checks: visible_checks(system).into_iter().map(json_check).collect(),
    };
    let mut out = serde_json::to_string_pretty(&document)?;
    out.push('\n');
    Ok(out)
}

/// Host data the launch check needs.  Production reads it once; a test
/// provides a fixed set so the decision does not depend on the machine.
pub struct CheckInputs {
    pub cards: Vec<devices::CardInfo>,
    pub dev_snd: bool,
    pub system: SystemReport,
}

impl CheckInputs {
    pub fn detect(config: &Config) -> Self {
        Self {
            cards: devices::enumerate_cards(),
            dev_snd: Path::new("/dev/snd").exists(),
            system: collect_system_report(config),
        }
    }
}

/// Prints the launch diagnostic and returns `true` when no blocking check failed.
pub fn run(config: &Config, inputs: &CheckInputs) -> bool {
    let mut report = Report::new();

    let (kernel_level, kernel_text) = kernel_line(kernel_release());
    report.line(kernel_level, kernel_text);
    report.line(
        Level::Info,
        format!("Architecture: {}", std::env::consts::ARCH),
    );

    check_cpu(&mut report);
    check_alsa(&mut report, &inputs.cards, &config.device, inputs.dev_snd);
    check_limits(&mut report, config.rt_priority);
    check_scheduling(&mut report, config.no_rt);
    check_directories(&mut report, config);

    let system_report = &inputs.system;
    if config.json {
        match json_output(&report, system_report, env!("CARGO_PKG_VERSION")) {
            Ok(json) => print!("{json}"),
            Err(error) => eprintln!("JSON report: {error}"),
        }
    } else {
        print!(
            "{}",
            format_output(&crate::version::display(), &report, system_report)
        );
    }
    check_passes(&report, system_report)
}

fn check_passes(report: &Report, system: &SystemReport) -> bool {
    report.failures == 0 && system_exit_code(system) == 0
}

fn collect_system_report(config: &Config) -> SystemReport {
    let prediction = config
        .rt_hardening
        .applies(config.rt_cpu)
        .then(|| crate::rt::predicted_audio_core(config.rt_cpu));
    let audio_core = prediction.as_ref().map(|receipt| receipt.selected_cpu);
    let core = match &prediction {
        Some(receipt) => predicted_core_check(
            receipt.selected_cpu,
            &receipt.reason,
            receipt.is_nohz_full,
            &receipt.housekeeping_cpus,
        ),
        None => not_pinned_check(config.rt_hardening),
    };
    let mut report = Collector::real(collect_context(config, audio_core)).collect();
    report.checks.push(core);
    report
}

fn collect_context(config: &Config, audio_core: Option<usize>) -> CollectContext {
    CollectContext {
        audio_core,
        requested_rt_priority: config.rt_priority,
        device: config.device.clone(),
    }
}

fn predicted_core_check(
    cpu: usize,
    reason: &CpuSelectionReason,
    nohz: bool,
    housekeeping: &[usize],
) -> SystemCheck {
    let mut check = rules::rt_core(
        Some(cpu),
        Some(CoreReason::from_selection(reason)),
        nohz,
        housekeeping,
    );
    check.value.push_str(" (predicted)");
    check
}

fn not_pinned_check(hardening: Hardening) -> SystemCheck {
    let value = if hardening == Hardening::Auto {
        "not pinned (hardening AUTO: no isolated CPU available)"
    } else {
        "not pinned (hardening off)"
    };
    SystemCheck::new(
        "rt.core",
        "rt",
        Status::Info,
        value,
        "NeuralAmpModeler-rs",
        Permission::User,
        Scope::Both,
    )
}

fn format_system_section(report: &SystemReport) -> String {
    let mut out = String::new();
    let mut section = None;
    for check in visible_checks(report) {
        if section != Some(check.section) {
            out.push('\n');
            out.push_str(strings::text("section", check.section).unwrap_or(check.section));
            out.push('\n');
            section = Some(check.section);
        }
        let label = strings::text("label", check.id).unwrap_or(check.id);
        out.push_str(&format!(
            "{} {label}: {}\n",
            status_tag(check.status),
            check.value
        ));
        if let Some(id) = check.recommendation_id {
            let text = strings::text("recommendation", id).unwrap_or(id);
            out.push_str(&format!("       {text}\n"));
        }
        if check.status == Status::Unknown {
            let note = match check.permission {
                Permission::RootOnly => strings::text("note", "unknown.root"),
                Permission::User => strings::text("note", "unknown.absent"),
                Permission::Unknown => None,
            };
            if let Some(note) = note {
                out.push_str(&format!("       {note}\n"));
            }
        }
    }
    out
}

fn format_output(version: &str, report: &Report, system: &SystemReport) -> String {
    let mut out = format!("nam-tui {version} — startup check\n================================\n");
    out.push_str(&report.out);
    out.push_str(&format_system_section(system));
    out.push_str("================================\n");
    out.push_str(&count(report, system).summary());
    out.push('\n');
    out
}

fn system_exit_code(report: &SystemReport) -> i32 {
    if displayed_checks(report).any(|check| check.status == Status::Fail) {
        1
    } else {
        0
    }
}

fn kernel_release() -> std::result::Result<String, String> {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|value| value.trim().to_string())
        .map_err(|error| error.to_string())
}

fn kernel_line(release: std::result::Result<String, String>) -> (Level, String) {
    match release {
        Ok(release) => (kernel_level(&release), format!("Kernel: {release}")),
        Err(error) => (
            Level::Unknown,
            format!("Kernel: unknown (cannot read /proc/sys/kernel/osrelease: {error})"),
        ),
    }
}

fn kernel_level(release: &str) -> Level {
    let mut parts = release
        .split('.')
        .filter_map(|part| part.parse::<u32>().ok());
    match (parts.next(), parts.next()) {
        (Some(major), Some(minor)) if major > 6 || (major == 6 && minor >= 3) => Level::Ok,
        _ => Level::Fail,
    }
}

fn check_cpu(report: &mut Report) {
    #[cfg(target_arch = "x86_64")]
    {
        let features = [
            ("avx2", std::arch::is_x86_feature_detected!("avx2")),
            ("fma", std::arch::is_x86_feature_detected!("fma")),
            ("bmi1", std::arch::is_x86_feature_detected!("bmi1")),
            ("bmi2", std::arch::is_x86_feature_detected!("bmi2")),
            ("f16c", std::arch::is_x86_feature_detected!("f16c")),
            ("lzcnt", std::arch::is_x86_feature_detected!("lzcnt")),
            ("movbe", std::arch::is_x86_feature_detected!("movbe")),
        ];
        let missing = features
            .iter()
            .filter(|(_, present)| !present)
            .map(|(name, _)| *name)
            .collect::<Vec<_>>();
        if missing.is_empty() {
            report.line(Level::Ok, "CPU x86-64-v3: AVX2/FMA/BMI1/2/F16C/LZCNT/MOVBE");
        } else {
            report.line(
                Level::Fail,
                format!("CPU incompatible: {} missing", missing.join(", ")),
            );
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            report.line(Level::Ok, "CPU aarch64: NEON (baseline)");
        } else {
            report.line(Level::Fail, "aarch64 CPU without NEON: unsupported");
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    report.line(Level::Fail, "architecture not supported");
}

fn alsa_card_level(cards: usize) -> Level {
    if cards == 0 {
        Level::Fail
    } else {
        Level::Ok
    }
}

fn alsa_duplex_level(duplex: usize) -> Level {
    if duplex == 0 {
        Level::Fail
    } else {
        Level::Ok
    }
}

fn check_alsa(report: &mut Report, cards: &[devices::CardInfo], requested: &str, dev_snd: bool) {
    if !dev_snd {
        report.line(
            Level::Fail,
            "/dev/snd missing: no direct ALSA access in this environment",
        );
        requested_device_line(report, cards, requested);
        return;
    }
    let duplex = cards
        .iter()
        .flat_map(|card| &card.devices)
        .filter(|device| device.playback && device.capture)
        .count();
    if cards.is_empty() {
        report.line(alsa_card_level(cards.len()), "no ALSA card detected");
    } else {
        report.line(
            Level::Ok,
            format!(
                "{} {}, {} duplex {}: {}",
                cards.len(),
                if cards.len() == 1 { "card" } else { "cards" },
                duplex,
                if duplex == 1 { "PCM" } else { "PCMs" },
                cards
                    .iter()
                    .map(|card| format!("{}:{}", card.card, card.id))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        );
    }
    if duplex == 0 {
        report.line(
            alsa_duplex_level(duplex),
            "no hw: PCM combines capture and playback; duplex engine will fail",
        );
    }
    requested_device_line(report, cards, requested);
}

/// Reports the device the session was asked to use.  The lookup is a free
/// function so a test can pass a fixed card list instead of the hardware.
fn requested_device_line(report: &mut Report, cards: &[devices::CardInfo], requested: &str) {
    match find_requested_device(cards, requested) {
        None => report.line(
            Level::Fail,
            format!("Requested device: {requested} not found; see --list-devices"),
        ),
        Some(pcm) if !(pcm.playback && pcm.capture) => report.line(
            Level::Fail,
            format!(
                "Requested device: {requested} cannot both capture and play; see --list-devices"
            ),
        ),
        Some(_) => report.line(
            Level::Ok,
            format!("Requested device: {requested} can capture and play"),
        ),
    }
}

/// Finds the PCM named by a canonical `hw:` device, by card index or card id.
fn find_requested_device<'a>(
    cards: &'a [devices::CardInfo],
    requested: &str,
) -> Option<&'a devices::DeviceInfo> {
    let rest = requested.strip_prefix("hw:")?;
    let mut fields = rest.split(',');
    let card = fields.next()?;
    let device = fields.next().unwrap_or("0");
    let device = device
        .strip_prefix("DEV=")
        .unwrap_or(device)
        .parse::<u32>()
        .ok()?;
    let card = match card.strip_prefix("CARD=") {
        Some(id) => cards.iter().find(|card| card.id == id)?,
        None => {
            let index = card.parse::<i32>().ok()?;
            cards.iter().find(|card| card.card == index)?
        }
    };
    card.devices.iter().find(|pcm| pcm.device == device)
}

fn check_limits(report: &mut Report, rt_priority: i32) {
    for (name, resource) in [
        ("RLIMIT_RTPRIO", libc::RLIMIT_RTPRIO),
        ("RLIMIT_MEMLOCK", libc::RLIMIT_MEMLOCK),
    ] {
        if let Some((soft_raw, hard_raw)) = read_limit(resource) {
            let soft = if resource == libc::RLIMIT_RTPRIO {
                format_priority_limit(soft_raw)
            } else {
                format_limit(soft_raw)
            };
            let hard = if resource == libc::RLIMIT_RTPRIO {
                format_priority_limit(hard_raw)
            } else {
                format_limit(hard_raw)
            };
            let level = if resource == libc::RLIMIT_RTPRIO {
                if soft_raw == libc::RLIM_INFINITY || soft_raw >= rt_priority as u64 {
                    Level::Ok
                } else {
                    Level::Warn
                }
            } else {
                memlock_check_level(soft_raw)
            };
            if resource == libc::RLIMIT_RTPRIO {
                report.line(
                    level,
                    format!("{name}: soft {soft} (requested {rt_priority}), hard {hard}"),
                );
            } else {
                report.line(level, format!("{name}: soft {soft}, hard {hard}"));
            }
        } else {
            report.line(Level::Warn, format!("{name}: read failed"));
        }
    }
}

/// Reads a resource limit for both `--check` and the System collector.
pub(crate) fn read_limit(resource: libc::__rlimit_resource_t) -> Option<(u64, u64)> {
    // SAFETY: `rlimit` is a plain C struct; zeroing is a valid initial state.
    let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
    // SAFETY: `resource` is a libc limit constant and `limit` is writable.
    if unsafe { libc::getrlimit(resource, &mut limit) } == 0 {
        Some((limit.rlim_cur, limit.rlim_max))
    } else {
        None
    }
}

fn format_limit(value: libc::rlim_t) -> String {
    if value == libc::RLIM_INFINITY {
        "unlimited".to_string()
    } else {
        format!("{value} bytes")
    }
}

fn format_priority_limit(value: libc::rlim_t) -> String {
    if value == libc::RLIM_INFINITY {
        "unlimited".to_string()
    } else {
        value.to_string()
    }
}

fn scheduling_message(no_rt: bool) -> &'static str {
    if no_rt {
        "Real-time scheduling is off (--no-rt)."
    } else {
        "Real-time scheduling is applied by the audio thread at startup."
    }
}

fn memlock_check_level(soft: u64) -> Level {
    if rules::memlock_status(Some(soft)) == Status::Ok {
        Level::Ok
    } else {
        Level::Warn
    }
}

fn check_scheduling(report: &mut Report, no_rt: bool) {
    report.line(Level::Info, scheduling_message(no_rt));
}

fn check_directories(report: &mut Report, config: &Config) {
    let models_dirs = config.resolved_models_dirs();
    let model_count = models::scan_models(&models_dirs).len();
    if model_count == 0 {
        report.line(
            Level::Warn,
            format!("No .nam/.namb model found in {}", join_paths(&models_dirs)),
        );
    } else {
        report.line(
            Level::Ok,
            format!(
                "{model_count} {} in {}",
                if model_count == 1 { "model" } else { "models" },
                join_paths(&models_dirs)
            ),
        );
    }

    let ir_dirs = config.resolved_ir_dirs();
    let ir_count = irs::scan_irs(&ir_dirs).len();
    if ir_count == 0 {
        report.line(
            Level::Info,
            format!("No .wav or .nam IR found in {}", join_paths(&ir_dirs)),
        );
    } else {
        let noun = if ir_count == 1 { "IR" } else { "IRs" };
        report.line(
            Level::Ok,
            format!("{ir_count} {noun} in {}", join_paths(&ir_dirs)),
        );
    }
}

fn join_paths(paths: &[std::path::PathBuf]) -> String {
    if paths.is_empty() {
        "—".to_string()
    } else {
        paths
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

#[cfg(test)]
#[expect(
    clippy::too_many_lines,
    reason = "a test module: one function per case"
)]
mod tests {
    use super::*;

    fn empty_config_dirs() -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "nam-tui-check-dirs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        let models = root.join("models");
        let irs = root.join("irs");
        std::fs::create_dir_all(&models).expect("create models dir");
        std::fs::create_dir_all(&irs).expect("create irs dir");
        (root, models, irs)
    }

    fn system_check(
        id: &'static str,
        section: &'static str,
        status: Status,
        value: &str,
        permission: Permission,
        scope: Scope,
        recommendation_id: Option<&'static str>,
    ) -> SystemCheck {
        let mut check = SystemCheck::new(id, section, status, value, "test", permission, scope);
        check.recommendation_id = recommendation_id;
        check
    }

    #[test]
    fn alsa_checks_fail_without_a_card_or_duplex_pcm() {
        assert_eq!(alsa_card_level(0), Level::Fail);
        assert_eq!(alsa_card_level(1), Level::Ok);
        assert_eq!(alsa_duplex_level(0), Level::Fail);
        assert_eq!(alsa_duplex_level(1), Level::Ok);
    }

    #[test]
    fn scheduling_message_follows_no_rt() {
        assert_eq!(
            scheduling_message(false),
            "Real-time scheduling is applied by the audio thread at startup."
        );
        assert_eq!(
            scheduling_message(true),
            "Real-time scheduling is off (--no-rt)."
        );
    }

    #[test]
    fn unreadable_kernel_release_is_unknown() {
        assert_eq!(
            kernel_line(Ok("6.8.0".to_string())),
            (Level::Ok, "Kernel: 6.8.0".to_string())
        );
        assert_eq!(
            kernel_line(Err("denied".to_string())),
            (
                Level::Unknown,
                "Kernel: unknown (cannot read /proc/sys/kernel/osrelease: denied)".to_string()
            )
        );
    }

    #[test]
    fn kernel_level_accepts_6_3_and_newer_only() {
        for (release, expected) in [
            ("5.15", Level::Fail),
            ("6.2", Level::Fail),
            ("6.3", Level::Ok),
            ("6.10", Level::Ok),
            ("7.0", Level::Ok),
        ] {
            assert_eq!(kernel_level(release), expected, "{release}");
        }
    }

    fn test_pcm(
        card: i32,
        card_id: &str,
        device: u32,
        playback: bool,
        capture: bool,
    ) -> devices::DeviceInfo {
        devices::DeviceInfo {
            card,
            card_id: card_id.to_string(),
            device,
            name: "test PCM".to_string(),
            playback,
            capture,
        }
    }

    fn test_card(card: i32, id: &str, devices: Vec<devices::DeviceInfo>) -> devices::CardInfo {
        devices::CardInfo {
            card,
            id: id.to_string(),
            name: id.to_string(),
            devices,
            error: None,
        }
    }

    #[test]
    fn check_alsa_always_reports_a_line() {
        let mut report = Report::new();
        check_alsa(&mut report, &devices::enumerate_cards(), "hw:0,0", true);
        assert!(!report.out.is_empty());
    }

    #[test]
    fn requested_device_is_reported_under_both_canonical_forms() {
        let cards = vec![test_card(
            2,
            "U192k",
            vec![test_pcm(2, "U192k", 0, true, true)],
        )];
        for requested in ["hw:2,0", "hw:CARD=U192k,DEV=0"] {
            let mut report = Report::new();
            requested_device_line(&mut report, &cards, requested);
            assert!(
                report.out.contains(&format!(
                    "Requested device: {requested} can capture and play"
                )),
                "{requested}: {}",
                report.out
            );
            assert!(
                report.out.contains("[ OK ] Requested device"),
                "{requested}: {}",
                report.out
            );
            // The full ALSA check must keep the line when it runs with the
            // injected card list.
            let mut full = Report::new();
            check_alsa(&mut full, &cards, requested, true);
            assert!(
                full.out.contains(&format!(
                    "Requested device: {requested} can capture and play"
                )),
                "{requested}: {}",
                full.out
            );
        }
    }

    #[test]
    fn run_fails_for_an_absent_requested_device() {
        let (root, models, irs) = empty_config_dirs();
        let config = Config {
            device: "hw:31,0".to_string(),
            check: true,
            models_dirs: vec![models],
            ir_dirs: vec![irs],
            ..Config::default()
        };
        let inputs = CheckInputs::detect(&config);
        assert!(!run(&config, &inputs), "{}", config.device);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn run_passes_with_injected_host_data() {
        let (root, models, irs) = empty_config_dirs();
        let config = Config {
            device: "hw:2,0".to_string(),
            check: true,
            models_dirs: vec![models],
            ir_dirs: vec![irs],
            ..Config::default()
        };
        let inputs = CheckInputs {
            cards: vec![test_card(
                2,
                "U192k",
                vec![test_pcm(2, "U192k", 0, true, true)],
            )],
            dev_snd: true,
            system: SystemReport::new(Vec::new()),
        };
        assert!(run(&config, &inputs), "{}", config.device);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn a_missing_requested_device_fails_the_check() {
        let cards = vec![test_card(
            2,
            "U192k",
            vec![test_pcm(2, "U192k", 0, true, true)],
        )];
        let mut report = Report::new();
        requested_device_line(&mut report, &cards, "hw:9,0");
        assert!(
            report
                .out
                .contains("Requested device: hw:9,0 not found; see --list-devices"),
            "{}",
            report.out
        );
        assert!(
            report.out.contains("[FAIL] Requested device"),
            "{}",
            report.out
        );
        assert!(!check_passes(&report, &SystemReport::new(Vec::new())));
    }

    #[test]
    fn a_non_duplex_requested_device_fails_the_check() {
        let cards = vec![test_card(
            2,
            "U192k",
            vec![test_pcm(2, "U192k", 0, true, false)],
        )];
        let mut report = Report::new();
        requested_device_line(&mut report, &cards, "hw:2,0");
        assert!(
            report.out.contains(
                "Requested device: hw:2,0 cannot both capture and play; see --list-devices"
            ),
            "{}",
            report.out
        );
        assert!(
            report.out.contains("[FAIL] Requested device"),
            "{}",
            report.out
        );
        assert!(!check_passes(&report, &SystemReport::new(Vec::new())));
    }

    #[test]
    fn requested_device_line_is_in_the_json_startup_list() {
        let cards = vec![test_card(
            2,
            "U192k",
            vec![test_pcm(2, "U192k", 0, true, true)],
        )];
        let mut report = Report::new();
        requested_device_line(&mut report, &cards, "hw:2,0");
        let json =
            json_output(&report, &SystemReport::new(Vec::new()), "0.3.0-test").expect("json");
        let value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        let line = value["startup"]
            .as_array()
            .expect("startup array")
            .iter()
            .find(|line| {
                line["text"]
                    .as_str()
                    .is_some_and(|text| text.starts_with("Requested device:"))
            })
            .expect("requested device line");
        assert_eq!(line["status"], "ok");
        assert_eq!(
            line["text"],
            "Requested device: hw:2,0 can capture and play"
        );
    }

    #[test]
    fn check_limits_reports_both_limits() {
        let mut report = Report::new();
        check_limits(&mut report, 70);
        assert!(report.out.contains("RLIMIT_RTPRIO"), "{}", report.out);
        assert!(report.out.contains("RLIMIT_MEMLOCK"), "{}", report.out);
    }

    #[test]
    fn memlock_check_level_follows_memlock_status() {
        assert_eq!(memlock_check_level(libc::RLIM_INFINITY), Level::Ok);
        assert_eq!(memlock_check_level(64 * 1024 * 1024), Level::Warn);
        assert_eq!(memlock_check_level(0), Level::Warn);
    }

    #[test]
    fn check_scheduling_is_reported() {
        let mut report = Report::new();
        check_scheduling(&mut report, false);
        assert_eq!(
            report.out,
            "[INFO] Real-time scheduling is applied by the audio thread at startup.\n"
        );
        let mut report = Report::new();
        check_scheduling(&mut report, true);
        assert_eq!(
            report.out,
            "[INFO] Real-time scheduling is off (--no-rt).\n"
        );
    }

    #[test]
    fn kernel_release_reads_a_version() {
        let release = kernel_release().expect("osrelease");
        assert!(
            release.chars().any(|character| character.is_ascii_digit()),
            "{release}"
        );
    }

    #[test]
    fn check_passes_requires_no_failure() {
        let mut report = Report::new();
        report.line(Level::Ok, "Kernel: 6.8.0");
        let system = SystemReport::new(Vec::new());
        assert!(check_passes(&report, &system));
        report.line(Level::Fail, "no ALSA card detected");
        assert!(!check_passes(&report, &system));
        let system = SystemReport::new(vec![system_check(
            "sound.holder",
            "sound",
            Status::Fail,
            "used",
            Permission::User,
            Scope::Both,
            None,
        )]);
        assert!(!check_passes(&Report::new(), &system));
    }

    #[test]
    fn limit_formatting_is_readable() {
        assert_eq!(format_limit(libc::RLIM_INFINITY), "unlimited");
        assert_eq!(format_limit(8 * 1024 * 1024), "8388608 bytes");
    }

    #[test]
    fn existing_report_lines_are_unchanged() {
        let mut report = Report::new();
        report.line(Level::Ok, "Kernel: 6.8.0");
        report.line(Level::Warn, "no ALSA card detected");
        report.line(Level::Fail, "CPU incompatible: avx2 missing");
        report.line(Level::Info, "Architecture: x86_64");
        assert_eq!(
            report.out,
            "[ OK ] Kernel: 6.8.0\n[WARN] no ALSA card detected\n[FAIL] CPU incompatible: avx2 missing\n[INFO] Architecture: x86_64\n"
        );
        assert_eq!((report.failures, report.warnings), (1, 1));
    }

    #[test]
    fn full_output_has_one_layout() {
        let mut report = Report::new();
        report.line(Level::Ok, "Kernel: 6.8.0");
        report.line(Level::Warn, "no ALSA card detected");
        let system = SystemReport::new(vec![
            system_check(
                "kernel.release",
                "kernel",
                Status::Info,
                "6.8.0",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "kernel.preempt",
                "kernel",
                Status::Unknown,
                "unknown",
                Permission::RootOnly,
                Scope::Both,
                None,
            ),
            system_check(
                "kernel.clocksource",
                "kernel",
                Status::Ok,
                "tsc",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "cmdline.threadirqs",
                "kernel",
                Status::Hint,
                "absent",
                Permission::User,
                Scope::Both,
                Some("threadirqs.absent"),
            ),
            system_check(
                "cpu.governor",
                "cpu",
                Status::Info,
                "powersave (intel_pstate) on CPU 3",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "cpu.smt",
                "cpu",
                Status::Warn,
                "on",
                Permission::User,
                Scope::Both,
                Some("smt.sibling_busy"),
            ),
            system_check(
                "cpu.cstates",
                "cpu",
                Status::Info,
                "C10, 890 us exit latency",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "cpu.thp",
                "cpu",
                Status::Hint,
                "always",
                Permission::User,
                Scope::Both,
                Some("thp.always"),
            ),
            system_check(
                "irq.vectors",
                "irq",
                Status::Unknown,
                "IRQ 33 (controller 0000:05:00.3)",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "irq.affinity",
                "irq",
                Status::Info,
                "not on the audio core",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "irq.thread",
                "irq",
                Status::Ok,
                "IRQ 33: FIFO 50",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "rt.core",
                "rt",
                Status::Ok,
                "CPU 3, set with --rt-cpu, housekeeping CPUs 0-2 (predicted)",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "rt.rtprio",
                "rt",
                Status::Warn,
                "1",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "rt.memlock",
                "rt",
                Status::Warn,
                "1",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "rt.scheduler",
                "rt",
                Status::Warn,
                "other",
                Permission::User,
                Scope::TuiOnly,
                Some("scheduler.not_fifo"),
            ),
            system_check(
                "sound.holder",
                "sound",
                Status::Fail,
                "used by pipewire (pid 11)",
                Permission::User,
                Scope::Both,
                None,
            ),
        ]);
        let expected = r#"nam-tui 0.3.0-test — startup check
================================
[ OK ] Kernel: 6.8.0
[WARN] no ALSA card detected

Kernel
[ ?? ] Preemption model: unknown
       Not readable without root.
[ OK ] Clock source: tsc
[TIP ] threadirqs: absent
       Optional: threadirqs runs interrupt handlers as kernel threads, so the sound card's interrupts can be given a higher priority. Add threadirqs to the kernel command line.

CPU
[INFO] Governor (audio core): powersave (intel_pstate) on CPU 3
[WARN] SMT: on
       Optional: the audio core shares a physical core with another logical CPU that other tasks can use. Isolate that sibling too, or disable SMT.
[INFO] Deepest C-state: C10, 890 us exit latency
[TIP ] Transparent huge pages: always
       Optional: transparent huge pages are set to always, so the kernel may compact memory in the background. madvise avoids this.

Interrupts
[ ?? ] Card IRQs: IRQ 33 (controller 0000:05:00.3)
       Not available on this system.
[INFO] Card IRQ affinity: not on the audio core
[ OK ] Card IRQ threads: IRQ 33: FIFO 50

Real-time
[ OK ] Audio core: CPU 3, set with --rt-cpu, housekeeping CPUs 0-2 (predicted)

Sound
[FAIL] Card: used by pipewire (pid 11)
================================
1 error, 2 warnings: fix the errors above before starting nam-tui.
"#;
        assert_eq!(format_output("0.3.0-test", &report, &system), expected);
        assert_eq!(
            count(&report, &system),
            Counts {
                failures: 1,
                warnings: 2,
                hints: 2,
            }
        );
    }

    #[test]
    fn summary_covers_each_case_with_plurals() {
        assert_eq!(
            Counts {
                failures: 1,
                warnings: 1,
                hints: 0,
            }
            .summary(),
            "1 error, 1 warning: fix the errors above before starting nam-tui."
        );
        assert_eq!(
            Counts {
                failures: 2,
                warnings: 3,
                hints: 0,
            }
            .summary(),
            "2 errors, 3 warnings: fix the errors above before starting nam-tui."
        );
        assert_eq!(
            Counts {
                failures: 0,
                warnings: 1,
                hints: 1,
            }
            .summary(),
            "No blocking problems; 1 warning and 1 tip above."
        );
        assert_eq!(
            Counts {
                failures: 0,
                warnings: 2,
                hints: 3,
            }
            .summary(),
            "No blocking problems; 2 warnings and 3 tips above."
        );
        assert_eq!(
            Counts {
                failures: 0,
                warnings: 1,
                hints: 0,
            }
            .summary(),
            "No blocking problems; 1 warning above."
        );
        assert_eq!(
            Counts {
                failures: 0,
                warnings: 2,
                hints: 0,
            }
            .summary(),
            "No blocking problems; 2 warnings above."
        );
        assert_eq!(
            Counts {
                failures: 0,
                warnings: 0,
                hints: 1,
            }
            .summary(),
            "All checks passed; 1 tip above."
        );
        assert_eq!(
            Counts {
                failures: 0,
                warnings: 0,
                hints: 2,
            }
            .summary(),
            "All checks passed; 2 tips above."
        );
        assert_eq!(Counts::default().summary(), "All checks passed.");
    }

    #[test]
    fn system_exit_code_is_one_only_for_a_fail() {
        let failing = SystemReport::new(vec![SystemCheck::new(
            "sound.holder",
            "sound",
            Status::Fail,
            "used by pipewire (pid 11)",
            "test",
            Permission::User,
            Scope::Both,
        )]);
        assert_eq!(system_exit_code(&failing), 1);
        let passing = SystemReport::new(vec![SystemCheck::new(
            "sound.holder",
            "sound",
            Status::Ok,
            "free",
            "test",
            Permission::User,
            Scope::Both,
        )]);
        assert_eq!(system_exit_code(&passing), 0);
    }

    #[test]
    fn predicted_core_is_marked_and_keeps_the_rule_status() {
        let reason = CpuSelectionReason::ExplicitCli {
            cpu: 3,
            in_cpuset: true,
        };
        let check = predicted_core_check(3, &reason, false, &[0, 1, 2]);
        assert_eq!(check.status, Status::Ok);
        assert_eq!(
            check.value,
            "CPU 3, set with --rt-cpu, housekeeping CPUs 0-2 (predicted)"
        );
        assert_eq!(check.scope, Scope::Both);
    }

    #[test]
    fn rt_core_is_not_pinned_without_hardening() {
        for (hardening, value) in [
            (Hardening::Off, "not pinned (hardening off)"),
            (
                Hardening::Auto,
                "not pinned (hardening AUTO: no isolated CPU available)",
            ),
        ] {
            let check = not_pinned_check(hardening);
            assert_eq!(check.status, Status::Info);
            assert_eq!(check.value, value);
            assert_eq!(check.recommendation_id, None);
            assert_eq!(check.scope, Scope::Both);
        }
    }

    #[test]
    fn predicted_core_is_passed_to_the_collector() {
        let config = Config::default();
        assert_eq!(collect_context(&config, Some(3)).audio_core, Some(3));
        assert_eq!(collect_context(&config, None).audio_core, None);
    }

    fn json_fixture() -> (Report, SystemReport) {
        let mut report = Report::new();
        report.line(Level::Ok, "Kernel: 6.8.0");
        report.line(Level::Info, "Architecture: x86_64");
        report.line(Level::Warn, "no ALSA card detected");
        let system = SystemReport::new(vec![
            system_check(
                "kernel.preempt",
                "kernel",
                Status::Ok,
                "full",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "kernel.clocksource",
                "kernel",
                Status::Ok,
                "tsc",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "cmdline.threadirqs",
                "kernel",
                Status::Hint,
                "absent",
                Permission::User,
                Scope::Both,
                Some("threadirqs.absent"),
            ),
            system_check(
                "cpu.governor",
                "cpu",
                Status::Info,
                "powersave (intel_pstate) on CPU 3",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "cpu.smt",
                "cpu",
                Status::Warn,
                "on",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "irq.vectors",
                "irq",
                Status::Unknown,
                "unknown",
                Permission::RootOnly,
                Scope::Both,
                None,
            ),
            system_check(
                "rt.core",
                "rt",
                Status::Ok,
                "CPU 3, set with --rt-cpu, housekeeping CPUs 0-2 (predicted)",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "sound.holder",
                "sound",
                Status::Fail,
                "used by pipewire (pid 11)",
                Permission::User,
                Scope::Both,
                Some("card.busy"),
            ),
            system_check(
                "kernel.release",
                "kernel",
                Status::Info,
                "6.8.0",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "rt.rtprio",
                "rt",
                Status::Warn,
                "1",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "rt.scheduler",
                "rt",
                Status::Warn,
                "other",
                Permission::User,
                Scope::TuiOnly,
                Some("scheduler.not_fifo"),
            ),
        ]);
        (report, system)
    }

    #[test]
    fn json_output_matches_the_expected_text() {
        let (report, system) = json_fixture();
        let expected = r#"{
  "schema_version": 1,
  "nam_tui_version": "0.3.0-test",
  "overall": "fail",
  "counts": {
    "fail": 1,
    "warn": 2,
    "hint": 1
  },
  "startup": [
    {
      "status": "ok",
      "text": "Kernel: 6.8.0"
    },
    {
      "status": "info",
      "text": "Architecture: x86_64"
    },
    {
      "status": "warn",
      "text": "no ALSA card detected"
    }
  ],
  "checks": [
    {
      "id": "kernel.preempt",
      "section": "kernel",
      "label": "Preemption model",
      "status": "ok",
      "value": "full",
      "source": "test",
      "permission": "user",
      "recommendation_id": null,
      "recommendation": null
    },
    {
      "id": "kernel.clocksource",
      "section": "kernel",
      "label": "Clock source",
      "status": "ok",
      "value": "tsc",
      "source": "test",
      "permission": "user",
      "recommendation_id": null,
      "recommendation": null
    },
    {
      "id": "cmdline.threadirqs",
      "section": "kernel",
      "label": "threadirqs",
      "status": "hint",
      "value": "absent",
      "source": "test",
      "permission": "user",
      "recommendation_id": "threadirqs.absent",
      "recommendation": "Optional: threadirqs runs interrupt handlers as kernel threads, so the sound card's interrupts can be given a higher priority. Add threadirqs to the kernel command line."
    },
    {
      "id": "cpu.governor",
      "section": "cpu",
      "label": "Governor (audio core)",
      "status": "info",
      "value": "powersave (intel_pstate) on CPU 3",
      "source": "test",
      "permission": "user",
      "recommendation_id": null,
      "recommendation": null
    },
    {
      "id": "cpu.smt",
      "section": "cpu",
      "label": "SMT",
      "status": "warn",
      "value": "on",
      "source": "test",
      "permission": "user",
      "recommendation_id": null,
      "recommendation": null
    },
    {
      "id": "irq.vectors",
      "section": "irq",
      "label": "Card IRQs",
      "status": "unknown",
      "value": "unknown",
      "source": "test",
      "permission": "root_only",
      "recommendation_id": null,
      "recommendation": null
    },
    {
      "id": "rt.core",
      "section": "rt",
      "label": "Audio core",
      "status": "ok",
      "value": "CPU 3, set with --rt-cpu, housekeeping CPUs 0-2 (predicted)",
      "source": "test",
      "permission": "user",
      "recommendation_id": null,
      "recommendation": null
    },
    {
      "id": "sound.holder",
      "section": "sound",
      "label": "Card",
      "status": "fail",
      "value": "used by pipewire (pid 11)",
      "source": "test",
      "permission": "user",
      "recommendation_id": "card.busy",
      "recommendation": "Another program is using the card, so nam-tui cannot open it. Close that program, or make your sound server release the card, then try again."
    }
  ]
}
"#;
        assert_eq!(
            json_output(&report, &system, "0.3.0-test").expect("json"),
            expected
        );
    }

    #[test]
    fn json_output_has_the_exact_schema_keys() {
        use std::collections::BTreeSet;

        fn keys(value: &serde_json::Value) -> BTreeSet<String> {
            value.as_object().expect("object").keys().cloned().collect()
        }

        fn expected(names: &[&str]) -> BTreeSet<String> {
            names.iter().map(|name| name.to_string()).collect()
        }

        let (report, system) = json_fixture();
        let json = json_output(&report, &system, env!("CARGO_PKG_VERSION")).expect("json");
        let value: serde_json::Value = serde_json::from_str(&json).expect("parse json");
        assert_eq!(
            keys(&value),
            expected(&[
                "schema_version",
                "nam_tui_version",
                "overall",
                "counts",
                "startup",
                "checks",
            ])
        );
        assert_eq!(keys(&value["counts"]), expected(&["fail", "warn", "hint"]));
        for line in value["startup"].as_array().expect("startup array") {
            assert_eq!(keys(line), expected(&["status", "text"]));
        }
        for check in value["checks"].as_array().expect("checks array") {
            assert_eq!(
                keys(check),
                expected(&[
                    "id",
                    "section",
                    "label",
                    "status",
                    "value",
                    "source",
                    "permission",
                    "recommendation_id",
                    "recommendation",
                ])
            );
        }
        assert_eq!(value["nam_tui_version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(value["schema_version"], 1);
    }

    #[test]
    fn overall_only_considers_warn_and_fail() {
        let no_blocking = SystemReport::new(vec![
            system_check(
                "cpu.smt",
                "cpu",
                Status::Hint,
                "on",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "cpu.cstates",
                "cpu",
                Status::Info,
                "C10, 890 us exit latency",
                Permission::User,
                Scope::Both,
                None,
            ),
            system_check(
                "irq.vectors",
                "irq",
                Status::Unknown,
                "unknown",
                Permission::User,
                Scope::Both,
                None,
            ),
        ]);
        assert_eq!(overall(&Report::new(), &no_blocking), "ok");
        let warning = SystemReport::new(vec![system_check(
            "cpu.smt",
            "cpu",
            Status::Warn,
            "on",
            Permission::User,
            Scope::Both,
            None,
        )]);
        assert_eq!(overall(&Report::new(), &warning), "warn");
        let failure = SystemReport::new(vec![system_check(
            "sound.holder",
            "sound",
            Status::Fail,
            "used by pipewire (pid 11)",
            Permission::User,
            Scope::Both,
            None,
        )]);
        assert_eq!(overall(&Report::new(), &failure), "fail");
        let mut startup_warning = Report::new();
        startup_warning.line(Level::Warn, "no ALSA card detected");
        assert_eq!(
            overall(&startup_warning, &SystemReport::new(vec![])),
            "warn"
        );
    }
}
