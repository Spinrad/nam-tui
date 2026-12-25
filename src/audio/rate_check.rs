//! Measures the rate the card really runs at.
//!
//! Some USB interfaces accept a period they cannot keep: ALSA reports no
//! xrun, `appl_ptr` follows `hw_ptr`, and yet the card delivers fewer frames
//! per second than requested.  The engine only records the instant its streams
//! enter `Running`; the monitor below compares frames processed with elapsed
//! time off the audio thread and decides when the card stays too slow.

use std::sync::atomic::Ordering;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::telemetry::{EngineState, Telemetry};

/// Length of one measurement window and of the warm-up before the first one.
pub const WINDOW_NS: u64 = 2_000_000_000;
/// Fraction below the requested rate that counts as too slow.
pub const SLOW_TOLERANCE: f64 = 0.01;
/// Number of consecutive slow windows that judges the card too slow.
pub const SLOW_WINDOWS: u32 = 2;

/// What one measurement window says about the card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowOutcome {
    /// Measured rate within 1 % of the requested rate.
    OnRate,
    /// Measured rate more than 1 % below the requested rate.
    Slow,
    /// The window cannot be used: no time, or a state change occurred.
    Skipped,
}

/// The warning decided for one session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RateAlert {
    pub measured_hz: u32,
    pub requested_hz: u32,
    pub period_frames: u32,
}

/// The footer warning for a card that does not keep the requested rate.
pub fn footer_message(measured_hz: u32, requested_hz: u32) -> String {
    format!(
        "the card runs at {measured_hz} Hz instead of {requested_hz} Hz at this period: use a larger period"
    )
}

/// The log line written once when the card is judged too slow.
pub fn log_message(measured_hz: u32, requested_hz: u32, period_frames: u32) -> String {
    format!(
        "card rate: {measured_hz} Hz measured for {requested_hz} Hz requested, period {period_frames}"
    )
}

/// The stderr line printed once in a headless session.
pub fn headless_message(measured_hz: u32, requested_hz: u32, period_frames: u32) -> String {
    format!(
        "headless: the card runs at {measured_hz} Hz instead of {requested_hz} Hz at period {period_frames}"
    )
}

static ORIGIN: OnceLock<Instant> = OnceLock::new();

/// Sets the process-wide monotonic origin before the audio thread starts.
pub fn init_clock() {
    let _ = ORIGIN.get_or_init(Instant::now);
}

/// Nanoseconds on the monotonic clock shared by the engine and the monitor.
#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn monotonic_ns(now: Instant) -> u64 {
    let origin = *ORIGIN.get_or_init(Instant::now);
    now.saturating_duration_since(origin)
        .as_nanos()
        .min(u128::from(u64::MAX)) as u64
}

/// Frames per second over one window; `None` when no time elapsed.
pub fn window_rate(frames: u64, elapsed: Duration) -> Option<f64> {
    if elapsed.is_zero() {
        return None;
    }
    Some(frames as f64 / elapsed.as_secs_f64())
}

/// The outcome of one window against the requested rate.
pub fn window_outcome(frames: u64, elapsed: Duration, requested_hz: u32) -> WindowOutcome {
    if requested_hz == 0 {
        return WindowOutcome::Skipped;
    }
    let Some(rate) = window_rate(frames, elapsed) else {
        return WindowOutcome::Skipped;
    };
    if rate < f64::from(requested_hz) * (1.0 - SLOW_TOLERANCE) {
        WindowOutcome::Slow
    } else {
        WindowOutcome::OnRate
    }
}

/// Folds one window into the consecutive-slow count and the decision.
pub fn next_decision(
    consecutive_slow: u32,
    outcome: WindowOutcome,
    measured_hz: f64,
) -> (u32, Option<u32>) {
    match outcome {
        WindowOutcome::Skipped => (consecutive_slow, None),
        WindowOutcome::OnRate => (0, None),
        WindowOutcome::Slow => {
            let count = consecutive_slow.saturating_add(1);
            if count >= SLOW_WINDOWS {
                (count, Some(round_hz(measured_hz)))
            } else {
                (count, None)
            }
        }
    }
}

fn round_hz(measured_hz: f64) -> u32 {
    if !measured_hz.is_finite() || measured_hz <= 0.0 {
        0
    } else if measured_hz >= f64::from(u32::MAX) {
        u32::MAX
    } else {
        measured_hz.round() as u32
    }
}

#[derive(Clone, Copy, Default)]
struct Events {
    capture_xruns: u64,
    playback_xruns: u64,
    playback_timeouts: u64,
    late_cycles: u64,
    discarded_frames: u64,
    reconnects: u64,
}

impl Events {
    fn read(telemetry: &Telemetry) -> Self {
        Self {
            capture_xruns: telemetry.capture_xruns.load(Ordering::Relaxed),
            playback_xruns: telemetry.playback_xruns.load(Ordering::Relaxed),
            playback_timeouts: telemetry.playback_timeouts.load(Ordering::Relaxed),
            late_cycles: telemetry.late_cycles.load(Ordering::Relaxed),
            discarded_frames: telemetry.discarded_frames.load(Ordering::Relaxed),
            reconnects: telemetry.reconnects.load(Ordering::Relaxed),
        }
    }

    fn increased_since(&self, previous: &Self) -> bool {
        self.capture_xruns > previous.capture_xruns
            || self.playback_xruns > previous.playback_xruns
            || self.playback_timeouts > previous.playback_timeouts
            || self.late_cycles > previous.late_cycles
            || self.discarded_frames > previous.discarded_frames
            || self.reconnects > previous.reconnects
    }
}

/// Off-real-time rate monitor.  It reads the telemetry once per UI update and
/// never runs on the audio thread.
#[derive(Default)]
pub struct RateMonitor {
    session_start_ns: u64,
    window_start: Option<(u64, u64)>,
    window_tainted: bool,
    consecutive_slow: u32,
    warned: bool,
    average_prev: Option<(u64, u64)>,
    average_frames: u64,
    average_ns: u64,
    measured_rate_hz: u32,
    last_blocks: u64,
    last_period: u32,
    last_rate: u32,
    last_state: Option<EngineState>,
    last_events: Events,
}

impl RateMonitor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn observe(&mut self, telemetry: &Telemetry, now: Instant) -> Option<RateAlert> {
        let state = telemetry.engine_state();
        let start_ns = telemetry.running_since_ns.load(Ordering::Relaxed);
        let blocks = telemetry.blocks.load(Ordering::Relaxed);
        let period = telemetry.period_frames.load(Ordering::Relaxed);
        let rate = telemetry.sample_rate.load(Ordering::Relaxed);
        let events = Events::read(telemetry);
        let now_ns = monotonic_ns(now);

        if state != EngineState::Running || start_ns == 0 || period == 0 || rate == 0 {
            if start_ns == 0 {
                telemetry.rate_warning_hz.store(0, Ordering::Relaxed);
                telemetry.measured_rate_hz.store(0, Ordering::Relaxed);
                self.measured_rate_hz = 0;
            }
            if self.session_start_ns != 0 && self.session_start_ns == start_ns {
                self.taint();
                self.average_prev = None;
            }
            self.remember(state, blocks, period, rate, events);
            return None;
        }

        let new_session = self.session_start_ns == 0
            || self.session_start_ns != start_ns
            || blocks < self.last_blocks
            || period != self.last_period
            || rate != self.last_rate;
        if new_session {
            self.reset_session(start_ns, blocks, period, rate, events);
            self.measured_rate_hz = 0;
            telemetry.measured_rate_hz.store(0, Ordering::Relaxed);
            telemetry.rate_warning_hz.store(0, Ordering::Relaxed);
        }

        let changed = self.last_state != Some(EngineState::Running)
            || events.increased_since(&self.last_events);
        if changed {
            self.taint();
            self.average_prev = None;
        }

        let mut alert = None;
        if now_ns >= start_ns.saturating_add(WINDOW_NS) {
            if self.window_start.is_none() {
                self.window_start = Some((now_ns, blocks));
                self.window_tainted = false;
                self.average_prev = Some((now_ns, blocks));
            } else {
                if let Some((prev_ns, prev_blocks)) = self.average_prev {
                    if now_ns >= prev_ns && blocks >= prev_blocks {
                        let elapsed_ns = now_ns - prev_ns;
                        if elapsed_ns > 0 {
                            self.average_frames +=
                                (blocks - prev_blocks).saturating_mul(u64::from(period));
                            self.average_ns += elapsed_ns;
                        }
                    }
                }
                self.average_prev = Some((now_ns, blocks));
            }
            if self.average_ns > 0 {
                self.measured_rate_hz =
                    round_hz(self.average_frames as f64 * 1.0e9 / self.average_ns as f64);
                telemetry
                    .measured_rate_hz
                    .store(self.measured_rate_hz, Ordering::Relaxed);
            }

            if let Some((window_ns, window_blocks)) = self.window_start {
                if now_ns >= window_ns.saturating_add(WINDOW_NS) {
                    let elapsed_ns = now_ns - window_ns;
                    let frames = blocks
                        .saturating_sub(window_blocks)
                        .saturating_mul(u64::from(period));
                    let outcome = if self.window_tainted {
                        WindowOutcome::Skipped
                    } else {
                        window_outcome(frames, Duration::from_nanos(elapsed_ns), rate)
                    };
                    let measured_hz = if elapsed_ns == 0 {
                        0.0
                    } else {
                        frames as f64 * 1.0e9 / elapsed_ns as f64
                    };
                    if !self.warned {
                        let (count, alert_hz) =
                            next_decision(self.consecutive_slow, outcome, measured_hz);
                        self.consecutive_slow = count;
                        if let Some(measured_hz) = alert_hz {
                            self.warned = true;
                            telemetry
                                .rate_warning_hz
                                .store(measured_hz, Ordering::Relaxed);
                            alert = Some(RateAlert {
                                measured_hz,
                                requested_hz: rate,
                                period_frames: period,
                            });
                        }
                    }
                    self.window_start = Some((now_ns, blocks));
                    self.window_tainted = false;
                }
            }
        }

        self.remember(EngineState::Running, blocks, period, rate, events);
        alert
    }

    fn taint(&mut self) {
        if self.window_start.is_some() {
            self.window_tainted = true;
        }
    }

    fn remember(
        &mut self,
        state: EngineState,
        blocks: u64,
        period: u32,
        rate: u32,
        events: Events,
    ) {
        self.last_state = Some(state);
        self.last_blocks = blocks;
        self.last_period = period;
        self.last_rate = rate;
        self.last_events = events;
    }

    fn reset_session(
        &mut self,
        start_ns: u64,
        blocks: u64,
        period: u32,
        rate: u32,
        events: Events,
    ) {
        self.session_start_ns = start_ns;
        self.window_start = None;
        self.window_tainted = false;
        self.consecutive_slow = 0;
        self.warned = false;
        self.average_prev = None;
        self.average_frames = 0;
        self.average_ns = 0;
        self.measured_rate_hz = 0;
        self.remember(EngineState::Running, blocks, period, rate, events);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn running_telemetry(base: Instant, rate: u32, period: u32) -> Telemetry {
        init_clock();
        let telemetry = Telemetry::new();
        telemetry.sample_rate.store(rate, Ordering::Relaxed);
        telemetry.period_frames.store(period, Ordering::Relaxed);
        telemetry.set_engine_state(EngineState::Running);
        telemetry
            .running_since_ns
            .store(monotonic_ns(base), Ordering::Relaxed);
        telemetry
    }

    #[test]
    fn window_rate_is_frames_per_second() {
        assert_eq!(window_rate(36_352, Duration::from_secs(1)), Some(36_352.0));
        assert_eq!(window_rate(0, Duration::ZERO), None);
        let rate = window_rate(48_448, Duration::from_nanos(1_009_000_000)).expect("rate");
        assert!((rate - 48_015.857_284_440_05).abs() < 1e-9, "{rate}");
    }

    #[test]
    fn the_three_messages_name_the_rates_and_the_period() {
        assert_eq!(
            footer_message(36_352, 48_000),
            "the card runs at 36352 Hz instead of 48000 Hz at this period: use a larger period"
        );
        assert_eq!(
            log_message(36_352, 48_000, 16),
            "card rate: 36352 Hz measured for 48000 Hz requested, period 16"
        );
        assert_eq!(
            headless_message(36_352, 48_000, 16),
            "headless: the card runs at 36352 Hz instead of 48000 Hz at period 16"
        );
    }

    #[test]
    fn one_slow_window_is_not_enough() {
        let slow_hz = window_rate(36_352, Duration::from_secs(1)).expect("rate");
        let slow = window_outcome(36_352, Duration::from_secs(1), 48_000);
        assert_eq!(slow, WindowOutcome::Slow);
        assert_eq!(next_decision(0, slow, slow_hz), (1, None));
        assert_eq!(next_decision(1, slow, slow_hz), (2, Some(36_352)));

        let good = window_outcome(48_448, Duration::from_nanos(1_009_000_000), 48_000);
        assert_eq!(good, WindowOutcome::OnRate);
        assert_eq!(next_decision(1, good, 48_016.0), (0, None));

        assert_eq!(next_decision(1, WindowOutcome::Skipped, 0.0), (1, None));
        assert_eq!(
            window_outcome(47_519, Duration::from_secs(1), 48_000),
            WindowOutcome::Slow
        );
    }

    #[test]
    fn nothing_is_measured_before_two_seconds() {
        let base = Instant::now() + Duration::from_secs(30);
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.blocks.store(3_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(1)),
            None
        );
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_normal_card_never_warns() {
        let base = Instant::now() + Duration::from_secs(40);
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        for step in 1..=4 {
            telemetry.blocks.store(step * 6_000, Ordering::Relaxed);
            assert_eq!(
                monitor.observe(&telemetry, base + Duration::from_secs(step * 2)),
                None
            );
        }
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 48_000);
    }

    #[test]
    fn two_slow_windows_warn_once_per_session() {
        let base = Instant::now() + Duration::from_secs(50);
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.blocks.store(4_544, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(2)),
            None
        );
        telemetry.blocks.store(9_088, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(4)),
            None
        );
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 36_352);
        telemetry.blocks.store(13_632, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(6)),
            Some(RateAlert {
                measured_hz: 36_352,
                requested_hz: 48_000,
                period_frames: 16,
            })
        );
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 36_352);
        telemetry.blocks.store(18_176, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(8)),
            None
        );
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 36_352);

        let next = base + Duration::from_secs(30);
        telemetry
            .running_since_ns
            .store(monotonic_ns(next), Ordering::Relaxed);
        telemetry.blocks.store(0, Ordering::Relaxed);
        assert_eq!(monitor.observe(&telemetry, next), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 0);
        telemetry.blocks.store(4_544, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, next + Duration::from_secs(2)),
            None
        );
        telemetry.blocks.store(9_088, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, next + Duration::from_secs(4)),
            None
        );
        telemetry.blocks.store(13_632, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, next + Duration::from_secs(6)),
            Some(RateAlert {
                measured_hz: 36_352,
                requested_hz: 48_000,
                period_frames: 16,
            })
        );
    }

    #[test]
    fn a_window_containing_a_state_change_does_not_count() {
        let base = Instant::now() + Duration::from_secs(60);
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.blocks.store(6_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(2)),
            None
        );
        telemetry.blocks.store(10_544, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(4)),
            None
        );
        telemetry.blocks.store(15_088, Ordering::Relaxed);
        telemetry.capture_xruns.store(1, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(6)),
            None
        );
        telemetry.blocks.store(19_632, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(8)),
            Some(RateAlert {
                measured_hz: 36_352,
                requested_hz: 48_000,
                period_frames: 16,
            })
        );
    }

    #[test]
    fn waiting_clears_the_window_in_progress() {
        let base = Instant::now() + Duration::from_secs(70);
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.blocks.store(6_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(2)),
            None
        );
        telemetry.blocks.store(10_544, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(4)),
            None
        );
        telemetry.set_engine_state(EngineState::Waiting);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(5)),
            None
        );
        telemetry.set_engine_state(EngineState::Running);
        telemetry.blocks.store(15_088, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(6)),
            None
        );
        telemetry.blocks.store(19_632, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(8)),
            Some(RateAlert {
                measured_hz: 36_352,
                requested_hz: 48_000,
                period_frames: 16,
            })
        );
    }

    #[test]
    fn window_outcome_accepts_exactly_one_percent_short() {
        assert_eq!(
            window_outcome(47_520, Duration::from_secs(1), 48_000),
            WindowOutcome::OnRate
        );
        assert_eq!(
            window_outcome(47_521, Duration::from_secs(1), 48_000),
            WindowOutcome::OnRate
        );
        assert_eq!(
            window_outcome(47_519, Duration::from_secs(1), 48_000),
            WindowOutcome::Slow
        );
    }

    #[test]
    fn round_hz_rejects_non_finite_and_clamps_to_u32() {
        assert_eq!(round_hz(f64::INFINITY), 0);
        assert_eq!(round_hz(f64::NEG_INFINITY), 0);
        assert_eq!(round_hz(f64::NAN), 0);
        assert_eq!(round_hz(-1.0), 0);
        assert_eq!(round_hz(0.0), 0);
        assert_eq!(round_hz(36_352.4), 36_352);
        assert_eq!(round_hz(36_352.5), 36_353);
        assert_eq!(round_hz(f64::from(u32::MAX)), u32::MAX);
        assert_eq!(round_hz(f64::from(u32::MAX) + 1.0), u32::MAX);
    }

    #[test]
    fn every_event_counter_is_seen_one_by_one() {
        let none = Events::default();
        assert!(!none.increased_since(&none));
        let cases = [
            Events {
                capture_xruns: 1,
                ..none
            },
            Events {
                playback_xruns: 1,
                ..none
            },
            Events {
                playback_timeouts: 1,
                ..none
            },
            Events {
                late_cycles: 1,
                ..none
            },
            Events {
                discarded_frames: 1,
                ..none
            },
            Events {
                reconnects: 1,
                ..none
            },
        ];
        for events in cases {
            assert!(events.increased_since(&none));
            assert!(!none.increased_since(&events));
        }
    }

    #[test]
    fn init_clock_sets_the_origin_before_the_first_reading() {
        if std::env::var_os("NAM_TUI_CLOCK_CHILD").is_some() {
            assert!(ORIGIN.get().is_none());
            init_clock();
            assert!(ORIGIN.get().is_some());
            return;
        }
        let exe = std::env::current_exe().expect("test binary");
        let output = std::process::Command::new(exe)
            .arg("audio::rate_check::tests::init_clock_sets_the_origin_before_the_first_reading")
            .arg("--exact")
            .arg("--nocapture")
            .env("NAM_TUI_CLOCK_CHILD", "1")
            .output()
            .expect("run the child test");
        assert!(
            output.status.success(),
            "child failed: {}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "child did not run the test: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }

    fn active_monitor(base: Instant) -> (Telemetry, RateMonitor) {
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        (telemetry, monitor)
    }

    #[test]
    fn a_zero_rate_is_ignored_without_clearing_the_measurement() {
        let base = Instant::now() + Duration::from_secs(100);
        let (telemetry, mut monitor) = active_monitor(base);
        telemetry.measured_rate_hz.store(48_000, Ordering::Relaxed);
        telemetry.rate_warning_hz.store(36_352, Ordering::Relaxed);
        telemetry.sample_rate.store(0, Ordering::Relaxed);
        assert_eq!(monitor.observe(&telemetry, base), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 48_000);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 36_352);
    }

    #[test]
    fn a_zero_period_is_ignored_without_clearing_the_measurement() {
        let base = Instant::now() + Duration::from_secs(110);
        let (telemetry, mut monitor) = active_monitor(base);
        telemetry.measured_rate_hz.store(48_000, Ordering::Relaxed);
        telemetry.rate_warning_hz.store(36_352, Ordering::Relaxed);
        telemetry.period_frames.store(0, Ordering::Relaxed);
        assert_eq!(monitor.observe(&telemetry, base), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 48_000);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 36_352);
    }

    #[test]
    fn a_zero_start_clears_the_previous_session_values() {
        let base = Instant::now() + Duration::from_secs(120);
        let telemetry = Telemetry::new();
        telemetry.set_engine_state(EngineState::Waiting);
        telemetry.sample_rate.store(48_000, Ordering::Relaxed);
        telemetry.period_frames.store(16, Ordering::Relaxed);
        telemetry.measured_rate_hz.store(48_000, Ordering::Relaxed);
        telemetry.rate_warning_hz.store(36_352, Ordering::Relaxed);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_running_start_outside_running_keeps_the_previous_session_values() {
        let base = Instant::now() + Duration::from_secs(130);
        let telemetry = Telemetry::new();
        telemetry.set_engine_state(EngineState::Waiting);
        telemetry.sample_rate.store(48_000, Ordering::Relaxed);
        telemetry.period_frames.store(16, Ordering::Relaxed);
        telemetry
            .running_since_ns
            .store(monotonic_ns(base), Ordering::Relaxed);
        telemetry.measured_rate_hz.store(48_000, Ordering::Relaxed);
        telemetry.rate_warning_hz.store(36_352, Ordering::Relaxed);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 48_000);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 36_352);
    }

    fn window_in_progress(base: Instant) -> (Telemetry, RateMonitor) {
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.blocks.store(6_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(2)),
            None
        );
        assert!(monitor.window_start.is_some());
        assert!(!monitor.window_tainted);
        assert!(monitor.average_prev.is_some());
        (telemetry, monitor)
    }

    #[test]
    fn a_same_session_state_break_taints_the_window_and_restarts_the_average() {
        let base = Instant::now() + Duration::from_secs(140);
        let (telemetry, mut monitor) = window_in_progress(base);
        telemetry.period_frames.store(0, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(3)),
            None
        );
        assert!(monitor.window_tainted);
        assert!(monitor.average_prev.is_none());
    }

    #[test]
    fn a_new_start_reset_does_not_taint_the_old_session_window() {
        let base = Instant::now() + Duration::from_secs(150);
        let (telemetry, mut monitor) = window_in_progress(base);
        telemetry.set_engine_state(EngineState::Starting);
        telemetry.running_since_ns.store(0, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(3)),
            None
        );
        assert!(!monitor.window_tainted);
        assert!(monitor.average_prev.is_some());
    }

    fn session_marker(base: Instant, blocks: u64) -> (Telemetry, RateMonitor) {
        let telemetry = running_telemetry(base, 48_000, 16);
        telemetry.blocks.store(blocks, Ordering::Relaxed);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.measured_rate_hz.store(48_000, Ordering::Relaxed);
        telemetry.rate_warning_hz.store(36_352, Ordering::Relaxed);
        (telemetry, monitor)
    }

    #[test]
    fn a_new_running_start_starts_a_new_session() {
        let base = Instant::now() + Duration::from_secs(160);
        let (telemetry, mut monitor) = session_marker(base, 6_000);
        let next = base + Duration::from_secs(10);
        telemetry
            .running_since_ns
            .store(monotonic_ns(next), Ordering::Relaxed);
        assert_eq!(monitor.observe(&telemetry, next), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 0);
        assert_eq!(monitor.session_start_ns, monotonic_ns(next));
    }

    #[test]
    fn a_restarted_block_counter_starts_a_new_session() {
        let base = Instant::now() + Duration::from_secs(170);
        let (telemetry, mut monitor) = session_marker(base, 6_000);
        telemetry.blocks.store(1_000, Ordering::Relaxed);
        assert_eq!(monitor.observe(&telemetry, base), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_period_change_starts_a_new_session() {
        let base = Instant::now() + Duration::from_secs(180);
        let (telemetry, mut monitor) = session_marker(base, 6_000);
        telemetry.period_frames.store(32, Ordering::Relaxed);
        assert_eq!(monitor.observe(&telemetry, base), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_rate_change_starts_a_new_session() {
        let base = Instant::now() + Duration::from_secs(190);
        let (telemetry, mut monitor) = session_marker(base, 6_000);
        telemetry.sample_rate.store(44_100, Ordering::Relaxed);
        assert_eq!(monitor.observe(&telemetry, base), None);
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 0);
        assert_eq!(telemetry.rate_warning_hz.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn an_interval_that_does_not_move_forward_does_not_accumulate() {
        let base = Instant::now() + Duration::from_secs(200);
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.blocks.store(6_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(2)),
            None
        );
        telemetry.blocks.store(12_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(4)),
            None
        );
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 48_000);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(3)),
            None
        );
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 48_000);
    }

    #[test]
    fn a_zero_elapsed_interval_does_not_accumulate() {
        let base = Instant::now() + Duration::from_secs(210);
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.blocks.store(6_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(2)),
            None
        );
        telemetry.blocks.store(12_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(4)),
            None
        );
        telemetry.blocks.store(13_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(4)),
            None
        );
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 48_000);
    }

    #[test]
    fn an_empty_average_does_not_overwrite_the_published_rate() {
        let base = Instant::now() + Duration::from_secs(220);
        let telemetry = running_telemetry(base, 48_000, 16);
        let mut monitor = RateMonitor::new();
        assert_eq!(monitor.observe(&telemetry, base), None);
        telemetry.measured_rate_hz.store(48_000, Ordering::Relaxed);
        assert_eq!(
            monitor.observe(&telemetry, base + Duration::from_secs(2)),
            None
        );
        assert_eq!(telemetry.measured_rate_hz.load(Ordering::Relaxed), 48_000);
    }
}
