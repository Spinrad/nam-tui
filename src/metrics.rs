//! Off-real-time metrics snapshots for diagnostics and benchmarks.

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::audio::trace::{Clock, StageStats};
use crate::cli::Config;
use crate::shared::{lock, EngineShared};

#[derive(Serialize)]
struct Snapshot {
    schema_version: u32,
    generated_unix_seconds: u64,
    package_version: &'static str,
    config: ConfigSnapshot,
    audio: AudioSnapshot,
    model_profile: String,
    stages: Stages,
    rt: RtSnapshot,
    quality: QualitySnapshot,
    kernel: KernelSnapshot,
}

#[derive(Serialize)]
struct ConfigSnapshot {
    device: String,
    period: u32,
    buffer: u32,
    rate: u32,
    input_channel: u32,
    no_rt: bool,
    rt_hardening: bool,
    rt_priority: i32,
    model: Option<String>,
    ir: Option<String>,
}

#[derive(Serialize)]
struct AudioSnapshot {
    blocks: u64,
    transfer: &'static str,
    measured_rate_hz: u32,
    process_total_ns: u64,
    process_last_ns: u64,
    process_max_ns: u64,
    p50_us: f32,
    p95_us: f32,
    p999_us: f32,
    capture_xruns: u64,
    reconnects: u64,
    playback_xruns: u64,
    playback_timeouts: u64,
    discarded_frames: u64,
    late_cycles: u64,
    audio_allocations: u64,
    audio_deallocations: u64,
    retired_leaks: u64,
    ftz_restores: u64,
    estimated_latency_us: u32,
    model_profile: String,
    oversample_factor: u8,
    oversample_latency_frames: u32,
    resampler_latency_frames: u32,
    cab_latency_frames: u32,
    limiter_latency_frames: u32,
}

#[derive(Serialize)]
struct Stages {
    input_avg_ns: f64,
    input_max_ns: u64,
    inference_avg_ns: f64,
    inference_max_ns: u64,
    cab_avg_ns: f64,
    cab_max_ns: u64,
    output_avg_ns: f64,
    output_max_ns: u64,
}

#[derive(Serialize)]
struct RtSnapshot {
    policy: u8,
    priority: i32,
    cpu: i32,
    tid: i64,
    sched_err: i32,
    getsched_err: i32,
    affinity_err: i32,
    isolated: bool,
    reason: String,
    housekeeping_cpus: String,
    mlock: bool,
}

#[derive(Serialize)]
struct QualitySnapshot {
    ceiling: f32,
    effective: f32,
    applied: f32,
    supported: bool,
    adaptive_state: u8,
    backoff_seconds: u32,
}

#[derive(Serialize)]
struct KernelSnapshot {
    osrelease: String,
    arch: &'static str,
    cpus_allowed: String,
    transparent_hugepage: String,
    cpu_governor: String,
    clock_source: String,
    irq_lines: Vec<String>,
}

impl Snapshot {
    fn capture<C: Clock>(
        engine: &EngineShared,
        config: &Config,
        stats: Option<&StageStats<C>>,
    ) -> Self {
        Self::capture_with_clock_source(
            engine,
            config,
            stats,
            crate::system::collect::SysRoot::default().clocksource(),
        )
    }

    fn capture_with_clock_source<C: Clock>(
        engine: &EngineShared,
        config: &Config,
        stats: Option<&StageStats<C>>,
        clock_source: String,
    ) -> Self {
        let t = &engine.telemetry;
        let blocks = t.blocks.load(Ordering::Relaxed);
        let cpu = t.rt_cpu.load(Ordering::Relaxed);
        let session_active = t.sample_rate.load(Ordering::Relaxed) != 0;
        let period = match t.period_frames.load(Ordering::Relaxed) {
            0 => config.period,
            period => period,
        };
        let buffer = match t.buffer_frames.load(Ordering::Relaxed) {
            0 => config.buffer,
            buffer => buffer,
        };
        let rate = match t.sample_rate.load(Ordering::Relaxed) {
            0 => config.rate,
            rate => rate,
        };
        let active_device = lock(&engine.active_device).clone();
        let device = if active_device.is_empty() {
            config.device.clone()
        } else {
            active_device
        };
        let input_channel = if session_active {
            t.input_channel.load(Ordering::Relaxed)
        } else {
            config.input_channel
        };
        let rt_hardening = if session_active {
            t.rt_hardening.load(Ordering::Relaxed)
        } else {
            config.rt_hardening.applies(config.rt_cpu)
        };
        let rt_priority = if session_active {
            t.rt_priority.load(Ordering::Relaxed)
        } else {
            config.rt_priority
        };
        let percentiles = t.percentiles();
        Self {
            schema_version: 1,
            generated_unix_seconds: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs()),
            package_version: env!("CARGO_PKG_VERSION"),
            config: ConfigSnapshot {
                device,
                period,
                buffer,
                rate,
                input_channel,
                no_rt: config.no_rt,
                rt_hardening,
                rt_priority,
                model: config.model.as_ref().map(|p| p.display().to_string()),
                ir: config.initial_ir.as_ref().map(|p| p.display().to_string()),
            },
            audio: AudioSnapshot {
                blocks,
                transfer: t.transfer_text(),
                measured_rate_hz: t.measured_rate_hz.load(Ordering::Relaxed),
                process_total_ns: t.process_total_ns.load(Ordering::Relaxed),
                process_last_ns: t.last_process_ns.load(Ordering::Relaxed),
                process_max_ns: t.process_max_ns.load(Ordering::Relaxed),
                p50_us: percentiles.p50_us,
                p95_us: percentiles.p95_us,
                p999_us: percentiles.p999_us,
                capture_xruns: t.capture_xruns.load(Ordering::Relaxed),
                reconnects: t.reconnects.load(Ordering::Relaxed),
                playback_xruns: t.playback_xruns.load(Ordering::Relaxed),
                playback_timeouts: t.playback_timeouts.load(Ordering::Relaxed),
                discarded_frames: t.discarded_frames.load(Ordering::Relaxed),
                late_cycles: t.late_cycles.load(Ordering::Relaxed),
                audio_allocations: t.audio_allocations.load(Ordering::Relaxed),
                audio_deallocations: t.audio_deallocations.load(Ordering::Relaxed),
                retired_leaks: t.retired_leaks.load(Ordering::Relaxed),
                ftz_restores: t.ftz_restores.load(Ordering::Relaxed),
                estimated_latency_us: t.estimated_latency_us.load(Ordering::Relaxed),
                model_profile: t.model_profile.read(),
                oversample_factor: t.oversample_factor.load(Ordering::Relaxed),
                oversample_latency_frames: t.oversample_latency_frames.load(Ordering::Relaxed),
                resampler_latency_frames: t.resampler_latency_frames.load(Ordering::Relaxed),
                cab_latency_frames: t.cab_latency_frames.load(Ordering::Relaxed),
                limiter_latency_frames: t.limiter_latency_frames.load(Ordering::Relaxed),
            },
            model_profile: t.model_profile.read(),
            stages: Stages {
                input_avg_ns: stats.map_or(0.0, |stats| stats.input().average_ns()),
                input_max_ns: stats.map_or(0, |stats| stats.input().max_ns()),
                inference_avg_ns: stats.map_or(0.0, |stats| stats.inference().average_ns()),
                inference_max_ns: stats.map_or(0, |stats| stats.inference().max_ns()),
                cab_avg_ns: stats.map_or(0.0, |stats| stats.cabinet().average_ns()),
                cab_max_ns: stats.map_or(0, |stats| stats.cabinet().max_ns()),
                output_avg_ns: stats.map_or(0.0, |stats| stats.output().average_ns()),
                output_max_ns: stats.map_or(0, |stats| stats.output().max_ns()),
            },
            rt: RtSnapshot {
                policy: t.rt_policy.load(Ordering::Relaxed),
                priority: t.rt_priority.load(Ordering::Relaxed),
                cpu,
                tid: t.rt_tid.load(Ordering::Relaxed),
                sched_err: t.rt_sched_err.load(Ordering::Relaxed),
                getsched_err: t.rt_getsched_err.load(Ordering::Relaxed),
                affinity_err: t.rt_affinity_err.load(Ordering::Relaxed),
                isolated: t.rt_isolated.load(Ordering::Relaxed),
                reason: t.rt_reason.read(),
                housekeeping_cpus: t.rt_housekeeping.read(),
                mlock: t.mlock.load(Ordering::Relaxed),
            },
            quality: QualitySnapshot {
                ceiling: f32::from_bits(t.quality_ceiling.load(Ordering::Relaxed)),
                effective: f32::from_bits(t.effective_quality.load(Ordering::Relaxed)),
                applied: f32::from_bits(t.applied_quality.load(Ordering::Relaxed)),
                supported: t.quality_supported.load(Ordering::Relaxed),
                adaptive_state: t.adaptive_state.load(Ordering::Relaxed),
                backoff_seconds: t.quality_backoff_secs.load(Ordering::Relaxed),
            },
            kernel: KernelSnapshot {
                osrelease: read_trim("/proc/sys/kernel/osrelease"),
                arch: std::env::consts::ARCH,
                cpus_allowed: proc_status_field("Cpus_allowed_list"),
                transparent_hugepage: read_trim("/sys/kernel/mm/transparent_hugepage/enabled"),
                cpu_governor: if cpu >= 0 {
                    read_trim(&format!(
                        "/sys/devices/system/cpu/cpu{cpu}/cpufreq/scaling_governor"
                    ))
                } else {
                    String::new()
                },
                clock_source,
                irq_lines: irq_lines(),
            },
        }
    }
}

fn read_trim(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn proc_status_field(name: &str) -> String {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines()
                .find_map(|line| line.strip_prefix(&format!("{name}:")))
                .map(|value| value.trim().to_string())
        })
        .unwrap_or_default()
}

fn irq_lines() -> Vec<String> {
    std::fs::read_to_string("/proc/interrupts")
        .map(|text| {
            text.lines()
                .filter(|line| {
                    let lower = line.to_ascii_lowercase();
                    lower.contains("snd")
                        || lower.contains("xhci")
                        || lower.contains("usb")
                        || lower.contains("hda")
                })
                .take(32)
                .map(|line| line.trim().to_string())
                .collect()
        })
        .unwrap_or_default()
}

pub fn write_snapshot<C: Clock>(
    engine: &EngineShared,
    config: &Config,
    stats: Option<&StageStats<C>>,
    path: &Path,
) -> std::result::Result<(), String> {
    let snapshot = Snapshot::capture(engine, config, stats);
    let json = serde_json::to_vec_pretty(&snapshot)
        .map_err(|error| format!("metrics serialization: {error}"))?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("creating {}: {error}", parent.display()))?;
        }
    }
    std::fs::write(path, json).map_err(|error| format!("writing {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::trace::{FakeClock, MonotonicClock, Stage, StageStats, Tracer};

    #[test]
    fn snapshot_can_be_written_to_disk() {
        let engine = EngineShared::new();
        let config = Config::default();
        let path =
            std::env::temp_dir().join(format!("nam-tui-metrics-{}.json", std::process::id()));
        write_snapshot::<MonotonicClock>(&engine, &config, None, &path).expect("write");
        let text = std::fs::read_to_string(&path).expect("read");
        let value: serde_json::Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["schema_version"], 1);
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn snapshot_is_valid_json() {
        let engine = EngineShared::new();
        engine.telemetry.record_cycle(1000);
        let config = Config::default();
        let snapshot = Snapshot::capture::<MonotonicClock>(&engine, &config, None);
        let json = serde_json::to_value(snapshot).expect("json");
        assert_eq!(json["schema_version"], 1);
        assert_eq!(json["audio"]["blocks"], 1);
        assert!(json["kernel"]["osrelease"].is_string());
    }

    #[test]
    fn stage_stats_are_published_in_the_snapshot() {
        let engine = EngineShared::new();
        let config = Config::default();
        // Two blocks: input 10 then 20, inference 500 then 400, cabinet 100
        // then 200, output 200 then 600.
        let mut stats = StageStats::new(FakeClock::new(&[
            1000, 1010, 1510, 1610, 1810, 5000, 5020, 5420, 5620, 6220,
        ]));
        for _ in 0..2 {
            for stage in [
                Stage::Wait,
                Stage::Read,
                Stage::Input,
                Stage::Model,
                Stage::Fade,
                Stage::Cab,
                Stage::Mix,
                Stage::Out,
                Stage::WaitOut,
                Stage::Write,
                Stage::End,
            ] {
                stats.mark(stage);
            }
        }
        let json =
            serde_json::to_value(Snapshot::capture(&engine, &config, Some(&stats))).expect("json");
        assert_eq!(json["stages"]["input_avg_ns"].as_f64(), Some(15.0));
        assert_eq!(json["stages"]["input_max_ns"], 20);
        assert_eq!(json["stages"]["inference_avg_ns"].as_f64(), Some(450.0));
        assert_eq!(json["stages"]["inference_max_ns"], 500);
        assert_eq!(json["stages"]["cab_avg_ns"].as_f64(), Some(150.0));
        assert_eq!(json["stages"]["cab_max_ns"], 200);
        assert_eq!(json["stages"]["output_avg_ns"].as_f64(), Some(400.0));
        assert_eq!(json["stages"]["output_max_ns"], 600);
    }

    #[test]
    fn block_time_percentiles_are_published_in_the_snapshot() {
        let engine = EngineShared::new();
        for ns in [500_u64, 1_000, 2_000, 4_000, 8_000] {
            engine.telemetry.record_cycle(ns);
        }
        let config = Config::default();
        let json =
            serde_json::to_value(Snapshot::capture::<MonotonicClock>(&engine, &config, None))
                .expect("json");
        let percentiles = engine.telemetry.percentiles();
        assert_eq!(
            json["audio"]["p50_us"].as_f64(),
            Some(f64::from(percentiles.p50_us))
        );
        assert_eq!(
            json["audio"]["p95_us"].as_f64(),
            Some(f64::from(percentiles.p95_us))
        );
        assert_eq!(
            json["audio"]["p999_us"].as_f64(),
            Some(f64::from(percentiles.p999_us))
        );
    }

    #[test]
    fn snapshot_uses_session_values_only_while_a_session_is_active() {
        let config = Config {
            input_channel: 1,
            rt_hardening: crate::rt::Hardening::Off,
            rt_priority: 40,
            ..Config::default()
        };
        let engine = EngineShared::new();
        engine.telemetry.input_channel.store(3, Ordering::Relaxed);
        engine.telemetry.rt_hardening.store(true, Ordering::Relaxed);
        engine.telemetry.rt_priority.store(70, Ordering::Relaxed);

        engine
            .telemetry
            .sample_rate
            .store(48_000, Ordering::Relaxed);
        let active =
            serde_json::to_value(Snapshot::capture::<MonotonicClock>(&engine, &config, None))
                .expect("json");
        assert_eq!(active["config"]["input_channel"], 3);
        assert_eq!(active["config"]["rt_hardening"], true);
        assert_eq!(active["config"]["rt_priority"], 70);

        engine.telemetry.sample_rate.store(0, Ordering::Relaxed);
        let idle =
            serde_json::to_value(Snapshot::capture::<MonotonicClock>(&engine, &config, None))
                .expect("json");
        assert_eq!(idle["config"]["input_channel"], 1);
        assert_eq!(idle["config"]["rt_hardening"], false);
        assert_eq!(idle["config"]["rt_priority"], 40);
    }

    #[test]
    fn metrics_snapshot_reports_the_active_session() {
        let config = Config {
            period: 256,
            buffer: 512,
            rate: 48_000,
            ..Config::default()
        };

        let engine = EngineShared::new();
        engine.telemetry.period_frames.store(64, Ordering::Relaxed);
        engine.telemetry.buffer_frames.store(128, Ordering::Relaxed);
        engine
            .telemetry
            .sample_rate
            .store(48_000, Ordering::Relaxed);
        let json =
            serde_json::to_value(Snapshot::capture::<MonotonicClock>(&engine, &config, None))
                .expect("json");
        assert_eq!(json["config"]["period"], 64);
        assert_eq!(json["config"]["buffer"], 128);
        assert_eq!(json["config"]["rate"], 48_000);

        let idle = EngineShared::new();
        let json = serde_json::to_value(Snapshot::capture::<MonotonicClock>(&idle, &config, None))
            .expect("json");
        assert_eq!(json["config"]["period"], 256);
        assert_eq!(json["config"]["buffer"], 512);
        assert_eq!(json["config"]["rate"], 48_000);
    }

    #[test]
    fn kernel_clock_source_is_published_in_the_snapshot() {
        let engine = EngineShared::new();
        let config = Config::default();
        for clock_source in ["tsc", "hpet", ""] {
            let snapshot = Snapshot::capture_with_clock_source::<MonotonicClock>(
                &engine,
                &config,
                None,
                clock_source.to_string(),
            );
            let json = serde_json::to_value(snapshot).expect("json");
            assert_eq!(json["kernel"]["clock_source"], clock_source);
            assert_eq!(json["schema_version"], 1);
        }
    }

    #[test]
    fn reconnect_counter_is_published_in_the_snapshot() {
        let engine = EngineShared::new();
        engine.telemetry.reconnects.store(2, Ordering::Relaxed);
        let json = serde_json::to_value(Snapshot::capture::<MonotonicClock>(
            &engine,
            &Config::default(),
            None,
        ))
        .expect("json");
        assert_eq!(json["audio"]["reconnects"], 2);
    }

    #[test]
    fn measured_rate_is_published_in_the_snapshot() {
        let engine = EngineShared::new();
        engine
            .telemetry
            .measured_rate_hz
            .store(36_352, Ordering::Relaxed);
        let json = serde_json::to_value(Snapshot::capture::<MonotonicClock>(
            &engine,
            &Config::default(),
            None,
        ))
        .expect("json");
        assert_eq!(json["audio"]["measured_rate_hz"], 36_352);
    }
}
