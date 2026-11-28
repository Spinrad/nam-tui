//! Static launch-time diagnostic for the host environment.
//!
//! This is deliberately not the full 12-point RT audit: it does not start the
//! audio thread, change scheduling, or inject xruns.  It reports the facts that
//! can be checked safely before the TUI starts.

use std::path::Path;

use crate::alsa::devices;
use crate::cli::Config;
use crate::irs;
use crate::models;
use crate::rt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Level {
    Ok,
    Warn,
    Fail,
    Info,
}

struct Report {
    failures: u32,
    warnings: u32,
}

impl Report {
    fn new() -> Self {
        Self {
            failures: 0,
            warnings: 0,
        }
    }

    fn line(&mut self, level: Level, message: impl AsRef<str>) {
        let tag = match level {
            Level::Ok => "[ OK ]",
            Level::Warn => "[WARN]",
            Level::Fail => "[FAIL]",
            Level::Info => "[INFO]",
        };
        if level == Level::Fail {
            self.failures += 1;
        } else if level == Level::Warn {
            self.warnings += 1;
        }
        println!("{tag} {}", message.as_ref());
    }
}

/// Prints the launch diagnostic and returns `true` when no blocking check failed.
pub fn run(config: &Config) -> bool {
    println!("nam-tui — diagnostic de lancement");
    println!("================================");
    let mut report = Report::new();

    report.line(Level::Info, format!("OS : {}", kernel_release()));
    report.line(
        Level::Info,
        format!("Architecture : {}", std::env::consts::ARCH),
    );

    check_cpu(&mut report);
    check_alsa(&mut report);
    check_limits(&mut report);
    check_scheduling(&mut report);
    check_directories(&mut report, config);

    println!("================================");
    if report.failures == 0 {
        println!("Résultat : prêt ({} avertissement(s)).", report.warnings);
        true
    } else {
        println!(
            "Résultat : {} point(s) bloquant(s), {} avertissement(s).",
            report.failures, report.warnings
        );
        false
    }
}

fn kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|value| value.trim().to_string())
        .unwrap_or_else(|_| "inconnu".to_string())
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
            report.line(
                Level::Ok,
                "CPU x86-64-v3 : AVX2/FMA/BMI1/2/F16C/LZCNT/MOVBE",
            );
        } else {
            report.line(
                Level::Fail,
                format!("CPU incompatible : {} manquant(s)", missing.join(", ")),
            );
        }
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            report.line(Level::Ok, "CPU aarch64 : NEON (baseline)");
        } else {
            report.line(Level::Fail, "CPU aarch64 sans NEON : non supporté");
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    report.line(Level::Fail, "architecture non prise en charge");
}

fn check_alsa(report: &mut Report) {
    if !Path::new("/dev/snd").exists() {
        report.line(
            Level::Fail,
            "/dev/snd absent : aucun accès ALSA direct dans cet environnement",
        );
        return;
    }
    let cards = devices::enumerate_cards();
    let duplex = cards
        .iter()
        .flat_map(|card| &card.devices)
        .filter(|device| device.playback && device.capture)
        .count();
    if cards.is_empty() {
        report.line(Level::Warn, "aucune carte ALSA détectée");
    } else {
        report.line(
            Level::Ok,
            format!(
                "{} carte(s), {} PCM duplex : {}",
                cards.len(),
                duplex,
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
            Level::Warn,
            "aucun PCM hw: ne combine capture et lecture ; le moteur duplex échouera",
        );
    }
}

fn check_limits(report: &mut Report) {
    for (name, resource) in [
        ("RLIMIT_RTPRIO", libc::RLIMIT_RTPRIO),
        ("RLIMIT_MEMLOCK", libc::RLIMIT_MEMLOCK),
    ] {
        let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrlimit(resource, &mut limit) } == 0 {
            let soft = if resource == libc::RLIMIT_RTPRIO {
                format_priority_limit(limit.rlim_cur)
            } else {
                format_limit(limit.rlim_cur)
            };
            let hard = if resource == libc::RLIMIT_RTPRIO {
                format_priority_limit(limit.rlim_max)
            } else {
                format_limit(limit.rlim_max)
            };
            let level = if limit.rlim_cur == 0 {
                Level::Warn
            } else {
                Level::Info
            };
            report.line(level, format!("{name} : soft {soft}, hard {hard}"));
        } else {
            report.line(Level::Warn, format!("{name} : lecture impossible"));
        }
    }
    if let Some(locked) = locked_memory_kib() {
        report.line(Level::Info, format!("VmLck courant : {} kio", locked));
    }
}

fn format_limit(value: libc::rlim_t) -> String {
    if value == libc::RLIM_INFINITY {
        "illimité".to_string()
    } else {
        format!("{value} octets")
    }
}

fn format_priority_limit(value: libc::rlim_t) -> String {
    if value == libc::RLIM_INFINITY {
        "illimité".to_string()
    } else {
        value.to_string()
    }
}

fn locked_memory_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find(|line| line.starts_with("VmLck:"))
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
}

fn check_scheduling(report: &mut Report) {
    let (policy, priority) = rt::current_scheduling();
    report.line(
        Level::Info,
        format!(
            "Ordonnancement du processus de diagnostic : {} (priorité {priority})",
            rt::policy_label(policy)
        ),
    );
    report.line(
        Level::Info,
        "Le thread audio appliquera SCHED_FIFO au démarrage ; ce diagnostic ne le fait pas.",
    );
}

fn check_directories(report: &mut Report, config: &Config) {
    let models_dirs = config.resolved_models_dirs();
    let model_count = models::scan_models(&models_dirs).len();
    if model_count == 0 {
        report.line(
            Level::Warn,
            format!(
                "aucun modèle .nam/.namb trouvé dans {}",
                join_paths(&models_dirs)
            ),
        );
    } else {
        report.line(Level::Ok, format!("{model_count} modèle(s) trouvé(s)"));
    }

    let ir_dirs = config.resolved_ir_dirs();
    let ir_count = irs::scan_irs(&ir_dirs).len();
    if ir_count == 0 {
        report.line(
            Level::Info,
            format!("aucun IR .wav trouvé dans {}", join_paths(&ir_dirs)),
        );
    } else {
        report.line(Level::Ok, format!("{ir_count} IR .wav trouvé(s)"));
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
mod tests {
    use super::*;

    #[test]
    fn limit_formatting_is_readable() {
        assert_eq!(format_limit(libc::RLIM_INFINITY), "illimité");
        assert_eq!(format_limit(8 * 1024 * 1024), "8388608 octets");
    }
}
