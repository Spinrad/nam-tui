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
    println!("nam-tui {} — startup check", crate::version::display());
    println!("================================");
    let mut report = Report::new();

    let kernel = kernel_release();
    report.line(kernel_level(&kernel), format!("Kernel: {kernel}"));
    report.line(
        Level::Info,
        format!("Architecture: {}", std::env::consts::ARCH),
    );

    check_cpu(&mut report);
    check_alsa(&mut report);
    check_limits(&mut report, config.rt_priority);
    check_scheduling(&mut report);
    check_directories(&mut report, config);

    println!("================================");
    if report.failures == 0 {
        println!("All checks passed.");
        true
    } else {
        println!(
            "{} {}, {} {}: fix the errors above before starting nam-tui.",
            report.failures,
            if report.failures == 1 {
                "error"
            } else {
                "errors"
            },
            report.warnings,
            if report.warnings == 1 {
                "warning"
            } else {
                "warnings"
            }
        );
        false
    }
}

fn kernel_release() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|value| value.trim().to_string())
        .unwrap_or_else(|_| "inconnu".to_string())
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

fn check_alsa(report: &mut Report) {
    if !Path::new("/dev/snd").exists() {
        report.line(
            Level::Fail,
            "/dev/snd missing: no direct ALSA access in this environment",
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
        report.line(Level::Warn, "no ALSA card detected");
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
            Level::Warn,
            "no hw: PCM combines capture and playback; duplex engine will fail",
        );
    }
}

fn check_limits(report: &mut Report, rt_priority: i32) {
    for (name, resource) in [
        ("RLIMIT_RTPRIO", libc::RLIMIT_RTPRIO),
        ("RLIMIT_MEMLOCK", libc::RLIMIT_MEMLOCK),
    ] {
        // SAFETY: `rlimit` is a plain C struct; zeroing it is a valid initial state before getrlimit fills it.
        let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
        // SAFETY: `resource` is one of the libc constants above and `limit` is a valid writable local struct.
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
            let level = if resource == libc::RLIMIT_RTPRIO {
                if limit.rlim_cur == libc::RLIM_INFINITY || limit.rlim_cur >= rt_priority as u64 {
                    Level::Ok
                } else {
                    Level::Warn
                }
            } else if limit.rlim_cur == libc::RLIM_INFINITY || limit.rlim_cur >= 64 * 1024 * 1024 {
                Level::Ok
            } else {
                Level::Warn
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

fn check_scheduling(report: &mut Report) {
    report.line(
        Level::Info,
        "Real-time scheduling is applied by the audio thread at startup.",
    );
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
            format!("No .wav IR found in {}", join_paths(&ir_dirs)),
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
mod tests {
    use super::*;

    #[test]
    fn limit_formatting_is_readable() {
        assert_eq!(format_limit(libc::RLIM_INFINITY), "unlimited");
        assert_eq!(format_limit(8 * 1024 * 1024), "8388608 bytes");
    }
}
