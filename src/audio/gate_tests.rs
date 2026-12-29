use super::*;

const RATE: u32 = 48_000;

/// No Input gain, and an amp without latency.
pub(super) const ALONE: Around = Around {
    input_gain: 1.0,
    amp_latency: 0,
};

/// Our gate, on, with values that make the arithmetic easy to follow.
fn ours() -> GateSettings {
    GateSettings {
        enabled: true,
        kind: GateKind::NamTui,
        threshold_db: -40.0,
        hysteresis_db: 10.0,
        attack_ms: 1.0,
        hold_ms: 0,
        release_ms: 100,
        release_auto: false,
        ..GateSettings::default()
    }
}

fn musical() -> GateSettings {
    GateSettings {
        enabled: true,
        kind: GateKind::NamRs,
        nam_threshold_db: -40.0,
        ..GateSettings::default()
    }
}

fn expander(ratio: f32) -> GateSettings {
    GateSettings {
        enabled: true,
        kind: GateKind::Expander,
        expander_threshold_db: -40.0,
        expander_ratio: ratio,
        ..GateSettings::default()
    }
}

fn eco() -> GateSettings {
    GateSettings {
        enabled: true,
        kind: GateKind::Eco,
        eco_threshold_db: -40.0,
        ..GateSettings::default()
    }
}

/// The gains in front of the amp and after it, for each sample of `input`.
fn gains(gate: &mut Gate, input: &[f32], settings: &GateSettings) -> (Vec<f32>, Vec<f32>) {
    gains_by(gate, input, settings, 64)
}

fn gains_by(
    gate: &mut Gate,
    input: &[f32],
    settings: &GateSettings,
    block: usize,
) -> (Vec<f32>, Vec<f32>) {
    let (mut before, mut after) = (Vec::new(), Vec::new());
    for chunk in input.chunks(block) {
        gate.process(chunk, RATE, settings, ALONE);
        let mut ones = vec![1.0f32; chunk.len()];
        gate.apply_before(&mut ones);
        before.extend(ones);
        let mut ones = vec![1.0f32; chunk.len()];
        gate.apply_after(&mut ones);
        after.extend(ones);
    }
    (before, after)
}

fn frames(ms: usize) -> usize {
    ms * RATE as usize / 1_000
}

fn level(db: f32, ms: usize) -> Vec<f32> {
    vec![db_to_linear(db); frames(ms)]
}

fn sine(hz: f32, db: f32, ms: usize) -> Vec<f32> {
    let step = std::f32::consts::TAU * hz / RATE as f32;
    (0..frames(ms))
        .map(|index| db_to_linear(db) * (step * index as f32).sin())
        .collect()
}

fn db(gain: f32) -> f32 {
    20.0 * gain.log10()
}

/// A tone that loses `rate` dB per second from `from_db`, down to `to_db`.
fn falling(from_db: f32, to_db: f32, rate: f32) -> Vec<f32> {
    let length = ((from_db - to_db) / rate * RATE as f32) as usize;
    (0..length)
        .map(|index| db_to_linear(from_db - rate * index as f32 / RATE as f32))
        .collect()
}

#[test]
fn a_gate_that_is_off_touches_nothing() {
    let mut gate = Gate::new();
    let input = sine(200.0, -80.0, 50);
    for kind in GateKind::ALL {
        let settings = GateSettings {
            enabled: false,
            kind,
            ..ours()
        };
        for chunk in input.chunks(64) {
            assert_eq!(gate.process(chunk, RATE, &settings, ALONE), GateState::Off);
            assert!(!gate.before_applies && !gate.after_applies);
        }
        let mut samples = [f32::MIN_POSITIVE, -0.3];
        gate.apply_before(&mut samples);
        gate.apply_after(&mut samples);
        assert_eq!(samples, [f32::MIN_POSITIVE, -0.3]);
    }
}

#[test]
fn the_size_of_the_blocks_changes_nothing() {
    let mut input = sine(110.0, -20.0, 200);
    input.extend(falling(-20.0, -70.0, 200.0));
    input.extend(sine(82.0, -34.0, 100));
    input.extend(level(-90.0, 300));
    input.resize(input.len().next_multiple_of(1_024), 0.0);
    let everything = GateSettings {
        release_auto: true,
        depth_db: Some(-30.0),
        low_cut_hz: 60,
        hold_ms: 7,
        ..ours()
    };
    let after = GateSettings {
        position: GatePosition::AfterAmp,
        ..everything
    };
    for settings in [everything, after, musical(), expander(4.0)] {
        let expected = gains_by(&mut Gate::new(), &input, &settings, 1_024);
        assert!(expected.0.iter().chain(&expected.1).any(|gain| *gain < 0.5));
        for block in [8, 32, 100, 128] {
            let actual = gains_by(&mut Gate::new(), &input, &settings, block);
            assert_eq!(actual, expected, "blocks of {block}");
        }
    }
}

#[test]
fn the_gate_opens_at_its_threshold() {
    let (before, _) = gains(&mut Gate::new(), &level(-40.1, 50), &ours());
    assert!(before.iter().all(|gain| *gain == 0.0));
    let (before, _) = gains(&mut Gate::new(), &level(-39.9, 50), &ours());
    assert_eq!(before[before.len() - 1], 1.0);
}

#[test]
fn an_open_gate_closes_at_the_hysteresis_below_its_threshold() {
    let mut gate = Gate::new();
    gains(&mut gate, &level(-20.0, 20), &ours());
    let (before, _) = gains(&mut gate, &level(-49.9, 200), &ours());
    assert!(before.iter().all(|gain| *gain == 1.0));
    let (before, _) = gains(&mut gate, &level(-50.1, 200), &ours());
    assert_eq!(before[before.len() - 1], 0.0);
    // Closed, it does not open for the level that kept it open.
    let (before, _) = gains(&mut gate, &level(-49.9, 200), &ours());
    assert!(before.iter().all(|gain| *gain == 0.0));
}

#[test]
fn the_attack_is_a_straight_line() {
    let settings = GateSettings {
        attack_ms: 10.0,
        ..ours()
    };
    let (before, _) = gains(&mut Gate::new(), &level(0.0, 20), &settings);
    let start = before.iter().position(|gain| *gain > 0.0).expect("opens");
    assert!(start < 4, "opens at {start}");
    assert!((before[start + 239] - 0.5).abs() < 0.001);
    assert!(before[start + 478] < 1.0);
    assert_eq!(before[start + 480], 1.0);
}

/// The threshold starts the attack; it goes on while the note holds the gate.
#[test]
fn a_short_peak_opens_the_gate_all_the_way() {
    let settings = GateSettings {
        attack_ms: 100.0,
        hold_ms: 50,
        ..ours()
    };
    let mut gate = Gate::new();
    let (before, _) = gains(&mut gate, &level(-30.0, 10), &settings);
    assert!(before[before.len() - 1] < 0.11);
    let (before, _) = gains(&mut gate, &level(-45.0, 100), &settings);
    assert_eq!(before[before.len() - 1], 1.0);
}

#[test]
fn the_hold_counts_from_the_closing_level() {
    let start = |hold_ms| {
        let settings = GateSettings { hold_ms, ..ours() };
        let mut gate = Gate::new();
        gains(&mut gate, &level(-20.0, 20), &settings);
        let (before, _) = gains(&mut gate, &level(-120.0, 600), &settings);
        before.iter().position(|gain| *gain < 1.0).expect("closes")
    };
    let none = start(0);
    // The level needs 6.9 ms to fall by 30 dB with its 1 ms constant.
    assert!((330..335).contains(&none), "{none}");
    assert_eq!(start(1), none + 48);
    assert_eq!(start(500), none + 24_000);
}

/// Loud, then nothing: the release in dB, measured over its length.
#[test]
fn a_fixed_release_falls_at_a_constant_rate() {
    for release_ms in [20, 100, 1_000] {
        let settings = GateSettings {
            release_ms,
            ..ours()
        };
        let mut gate = Gate::new();
        gains(&mut gate, &level(-20.0, 20), &settings);
        let (before, _) = gains(&mut gate, &level(-120.0, 1_100), &settings);
        let start = before.iter().position(|gain| *gain < 1.0).expect("closes");
        let length = frames(release_ms as usize);
        for part in [4, 2] {
            let expected = -120.0 / part as f32;
            let actual = db(before[start + length / part]);
            assert!((actual - expected).abs() < 0.3, "{release_ms} ms: {actual}");
        }
        assert!(before[start + length - length / 50] > 0.0);
        assert_eq!(before[start + length + length / 50], 0.0);
    }
}

/// The rate of the fade after `input`, in dB per second.
fn automatic_rate(input: &[f32], settings: &GateSettings) -> f32 {
    let mut gate = Gate::new();
    let mut input = input.to_vec();
    input.extend(level(-120.0, 200));
    let (before, _) = gains(&mut gate, &input, settings);
    let start = before.iter().rposition(|gain| *gain == 1.0).expect("open");
    let window = 96;
    (db(before[start + 1]) - db(before[start + 1 + window])) * RATE as f32 / window as f32
}

#[test]
fn an_automatic_release_follows_the_note() {
    let auto = GateSettings {
        release_auto: true,
        ..ours()
    };
    // A dead stop: the shortest release, 120 dB in 15 ms.
    let rate = automatic_rate(&level(-20.0, 50), &auto);
    assert!((rate - 8_000.0).abs() < 80.0, "{rate}");
    // 6 dB lost at 150 dB per second take 40 ms, so 160 ms for the release.
    let rate = automatic_rate(&falling(-20.0, -60.0, 150.0), &auto);
    assert!((rate - 750.0).abs() < 15.0, "{rate}");
    // A ringing note stops at Auto max.
    let ringing = falling(-20.0, -60.0, 20.0);
    let rate = automatic_rate(&ringing, &auto);
    assert!((rate - 300.0).abs() < 5.0, "{rate}");
    let slower = GateSettings {
        auto_max_ms: 800,
        ..auto
    };
    let rate = automatic_rate(&ringing, &slower);
    assert!((rate - 150.0).abs() < 5.0, "{rate}");
}

/// A soft note opens the gate without reaching 6 dB above the closing level;
/// its length must not pass for a slow fall.
#[test]
fn an_automatic_release_works_with_a_small_hysteresis() {
    for hysteresis_db in [0.0, 1.0, 3.0] {
        let auto = GateSettings {
            release_auto: true,
            hysteresis_db,
            ..ours()
        };
        // 1.5 dB above the threshold for 300 ms, then a dead stop.
        let rate = automatic_rate(&level(-38.5, 300), &auto);
        assert!(rate > 7_000.0, "{hysteresis_db} dB: {rate}");
        // The same fall as with 6 dB: 160 ms at 150 dB per second.
        let rate = automatic_rate(&falling(-20.0, -60.0, 150.0), &auto);
        assert!((rate - 750.0).abs() < 60.0, "{hysteresis_db} dB: {rate}");
    }
}

#[test]
fn the_fade_waits_when_the_guitar_comes_back() {
    let settings = GateSettings {
        release_ms: 400,
        hold_ms: 10,
        ..ours()
    };
    let mut gate = Gate::new();
    gains(&mut gate, &level(-20.0, 20), &settings);
    let (fading, _) = gains(&mut gate, &level(-70.0, 60), &settings);
    let reached = fading[fading.len() - 1];
    assert!((0.001..0.5).contains(&reached), "{reached}");
    // Between the two thresholds: neither quieter nor louder.
    let (waiting, _) = gains(&mut gate, &level(-45.0, 100), &settings);
    let held = waiting[waiting.len() - 1];
    assert!(held <= reached && held > 0.9 * reached, "{held}");
    assert!(waiting[200..].iter().all(|gain| *gain == held));
    // Then it goes on, after a new hold.
    let (after, _) = gains(&mut gate, &level(-120.0, 400), &settings);
    assert_eq!(after[frames(10)], held);
    assert_eq!(after[after.len() - 1], 0.0);
    let all = [fading, waiting, after].concat();
    assert!(all.windows(2).all(|pair| pair[1] <= pair[0]));
}

#[test]
fn the_depth_is_what_a_closed_gate_leaves() {
    let settings = GateSettings {
        depth_db: Some(-20.0),
        ..ours()
    };
    let mut gate = Gate::new();
    gains(&mut gate, &level(-20.0, 20), &ours());
    let (before, _) = gains(&mut gate, &level(-90.0, 300), &settings);
    let closed = before[before.len() - 1];
    assert!((closed - 0.1).abs() < 1.0e-6);
    // Less depth on a closed gate goes up without a jump, whatever the attack.
    let less = GateSettings {
        depth_db: Some(-6.0),
        attack_ms: 0.1,
        ..settings
    };
    let (before, _) = gains(&mut gate, &level(-90.0, 50), &less);
    assert!(before[0] - closed < 0.003);
    assert!(before.windows(2).all(|pair| pair[1] - pair[0] < 0.003));
    assert!((before[before.len() - 1] - 0.501).abs() < 0.001);
    // Back to silence, it closes the rest of the way.
    let (before, _) = gains(&mut gate, &level(-90.0, 300), &ours());
    assert_eq!(before[before.len() - 1], 0.0);
}

#[test]
fn the_low_cut_is_for_the_detector_only() {
    let settings = GateSettings {
        low_cut_hz: 200,
        ..ours()
    };
    let opens = |hz, settings: &GateSettings| {
        let (before, _) = gains(&mut Gate::new(), &sine(hz, -30.0, 300), settings);
        before[before.len() - 1] == 1.0
    };
    assert!(opens(50.0, &ours()));
    assert!(!opens(50.0, &settings));
    assert!(opens(1_000.0, &settings));
}

#[test]
fn the_low_cut_is_a_second_order_butterworth() {
    let mut filter = LowCut::default();
    filter.tune(100.0, RATE as f32);
    for (hz, expected) in [(50.0, -12.3), (100.0, -3.0), (1_000.0, 0.0)] {
        filter.z1 = 0.0;
        filter.z2 = 0.0;
        let filtered: Vec<f32> = sine(hz, 0.0, 1_000)
            .iter()
            .map(|sample| filter.next(*sample))
            .collect();
        let peak = filtered[24_000..]
            .iter()
            .fold(0.0f32, |peak, x| peak.max(x.abs()));
        assert!((db(peak) - expected).abs() < 0.1, "{hz} Hz: {}", db(peak));
    }
}

#[test]
fn each_gate_applies_at_its_place() {
    let quiet = level(-90.0, 100);
    let after = GateSettings {
        position: GatePosition::AfterAmp,
        ..ours()
    };
    for (settings, front) in [
        (ours(), true),
        (after, false),
        (musical(), false),
        (eco(), false),
    ] {
        let mut gate = Gate::new();
        gains(&mut gate, &quiet, &settings);
        let (before, after) = gains(&mut gate, &quiet, &settings);
        let (applied, free) = if front {
            (before, after)
        } else {
            (after, before)
        };
        assert!(applied.iter().all(|gain| *gain < 1.0e-6), "{settings:?}");
        assert!(free.iter().all(|gain| *gain == 1.0), "{settings:?}");
    }
}

/// The figure the documentation gives, and the automatic threshold relies on.
#[test]
fn nam_rs_takes_45_db_off_what_is_15_db_below_its_threshold() {
    let (_, after) = gains(&mut Gate::new(), &level(-55.0, 500), &musical());
    let reduction = db(after[after.len() - 1]);
    assert!((reduction + 45.0).abs() < 0.1, "{reduction}");
}

/// NAM-RS is the gate of the engine and nothing else.
#[test]
fn nam_rs_is_the_gate_of_the_engine() {
    let mut input = sine(110.0, -20.0, 200);
    input.extend(falling(-20.0, -80.0, 150.0));
    input.extend(sine(330.0, -30.0, 100));
    input.resize(input.len().next_multiple_of(64), 0.0);
    let (_, actual) = gains(&mut Gate::new(), &input, &musical());
    let mut engine = MusicalNoiseGate::new(RATE);
    engine.set_threshold(-40.0, true);
    let mut expected = vec![1.0f32; input.len()];
    for (chunk, out) in input.chunks(64).zip(expected.chunks_mut(64)) {
        engine.process_trigger(chunk, &[], chunk.len(), true);
        engine.apply_gain(out, &mut [], chunk.len(), true);
    }
    assert_eq!(actual, expected);
    assert!(actual.contains(&1.0) && actual.iter().any(|gain| *gain < 0.01));
}

#[test]
fn each_gate_has_its_own_threshold() {
    let input = sine(200.0, -30.0, 100);
    let shut = |settings: &GateSettings| {
        let (before, after) = gains(&mut Gate::new(), &input, settings);
        before[before.len() - 1] * after[after.len() - 1] < 0.5
    };
    assert!(!shut(&GateSettings {
        nam_threshold_db: 0.0,
        ..ours()
    }));
    for settings in [musical(), expander(20.0), eco()] {
        assert!(!shut(&GateSettings {
            threshold_db: 0.0,
            ..settings
        }));
    }
    for settings in [
        GateSettings {
            expander_threshold_db: 0.0,
            ..expander(20.0)
        },
        GateSettings {
            eco_threshold_db: 0.0,
            ..eco()
        },
    ] {
        assert!(shut(&settings));
    }
}

/// A note that rings between the two thresholds, while the gate is switched on,
/// moved, changed and switched off.
#[test]
fn switching_gates_neither_clicks_nor_cuts_a_note() {
    let mut gate = Gate::new();
    let off = GateSettings {
        enabled: false,
        ..ours()
    };
    let after = GateSettings {
        position: GatePosition::AfterAmp,
        ..ours()
    };
    let note = level(-45.0, 50);
    gains(&mut gate, &level(-20.0, 20), &off);
    gains(&mut gate, &note, &off);
    for settings in [ours(), after, ours(), off] {
        let (before, after) = gains(&mut gate, &note, &settings);
        assert!(before.iter().chain(&after).all(|gain| *gain == 1.0));
    }

    // The same with a closed gate on one side: 10 ms, without a jump.
    let hiss = level(-90.0, 300);
    gains(&mut gate, &hiss, &ours());
    for settings in [
        off,
        musical(),
        off,
        eco(),
        musical(),
        expander(20.0),
        ours(),
        after,
        eco(),
        off,
    ] {
        let previous = gate.gains_before[63] * gate.gains_after[63];
        let (before, after) = gains(&mut gate, &hiss, &settings);
        let mut last = previous;
        for (before, after) in before.iter().zip(&after) {
            let gain = before * after;
            assert!((gain - last).abs() < 0.03, "{last} -> {gain}, {settings:?}");
            last = gain;
        }
    }
    assert!(!gate.before_applies && !gate.after_applies);
}

/// Noise between the two thresholds never opened the gate, on or off.
#[test]
fn a_gate_switched_on_closes_on_the_noise() {
    for kind in [GateKind::NamRs, GateKind::NamTui] {
        let mut gate = Gate::new();
        let noise = level(-45.0, 50);
        let elsewhere = GateSettings {
            enabled: kind == GateKind::NamRs,
            kind: GateKind::NamRs,
            nam_threshold_db: -90.0,
            ..ours()
        };
        gains(&mut gate, &noise, &elsewhere);
        let (before, after) = gains(&mut gate, &noise, &ours());
        assert!(before[485..].iter().all(|gain| *gain == 0.0), "{kind:?}");
        assert_eq!(after[after.len() - 1], 1.0);
    }
}

/// The next gate is in before the last one leaves.
#[test]
fn a_closed_gate_lets_nothing_through_while_it_moves() {
    let after = GateSettings {
        position: GatePosition::AfterAmp,
        ..ours()
    };
    let hiss = level(-90.0, 50);
    let mut gate = Gate::new();
    gains(&mut gate, &hiss, &ours());
    for settings in [after, musical(), ours(), musical(), after, ours()] {
        let (before, after) = gains(&mut gate, &hiss, &settings);
        for (before, after) in before.iter().zip(&after) {
            assert!(before * after < 1.0e-6, "{settings:?}: {before} {after}");
        }
        // 20 ms later, only the one you chose is left.
        assert_eq!(gate.blend.weights.iter().sum::<f32>(), 1.0);
    }
}

#[test]
fn a_gate_switched_on_takes_ten_ms() {
    let mut gate = Gate::new();
    let off = GateSettings {
        enabled: false,
        ..musical()
    };
    let hiss = level(-110.0, 20);
    gains(&mut gate, &hiss, &off);
    let (_, after) = gains(&mut gate, &hiss, &musical());
    assert!((after[239] - 0.5).abs() < 0.01, "{}", after[239]);
    assert!(after[485] < 0.001);
    let (_, after) = gains(&mut gate, &hiss, &off);
    assert!((after[239] - 0.5).abs() < 0.01, "{}", after[239]);
    assert_eq!(after[485], 1.0);
}

/// At the start of a session nothing plays yet: no hiss gets through.
#[test]
fn a_session_starts_with_a_closed_gate() {
    for settings in [ours(), musical()] {
        let (before, after) = gains(&mut Gate::new(), &level(-80.0, 20), &settings);
        assert!(before.iter().zip(&after).all(|(a, b)| a * b < 1.0e-3));
    }
}

#[test]
fn the_state_says_what_you_hear() {
    for settings in [ours(), musical()] {
        let mut gate = Gate::new();
        assert_eq!(
            gate.process(&[0.0; 64], RATE, &settings, ALONE),
            GateState::Closed
        );
        for chunk in level(-10.0, 50).chunks(64) {
            gate.process(chunk, RATE, &settings, ALONE);
        }
        assert_eq!(
            gate.process(&[0.3; 64], RATE, &settings, ALONE),
            GateState::Open
        );
        assert_eq!(gate.process(&[], RATE, &settings, ALONE), GateState::Open);
    }
}

/// `distance × (1 − 1/ratio)`, whatever the distance: never silence.
#[test]
fn the_expander_takes_a_share_of_the_distance() {
    for (level_db, ratio, expected) in [
        (-60.0, 2.0, -10.0),
        (-60.0, 4.0, -15.0),
        (-60.0, 20.0, -19.0),
        (-80.0, 2.0, -20.0),
        (-30.0, 20.0, 0.0),
    ] {
        // Above the 90 Hz under which its detector hears less.
        let tone = sine(1_000.0, level_db + 3.01, 1_500);
        let (before, after) = gains(&mut Gate::new(), &tone, &expander(ratio));
        let actual = db(after[after.len() - 1]);
        let context = format!("{level_db} dB at {ratio}: {actual}");
        assert!((actual - expected).abs() < 0.3, "{context}");
        assert!(before.iter().all(|gain| *gain == 1.0));
    }
}

/// The gain it works out is for the guitar; the amp plays it later.
#[test]
fn the_expander_waits_for_the_amp() {
    let mut input = level(-90.0, 200);
    input.extend(sine(1_000.0, -10.0, 50));
    let run = |amp_latency| {
        let mut gate = Gate::new();
        let mut gains = Vec::new();
        for chunk in input.chunks(64) {
            let around = Around {
                amp_latency,
                ..ALONE
            };
            gate.process(chunk, RATE, &expander(10.0), around);
            let mut ones = vec![1.0f32; chunk.len()];
            gate.apply_after(&mut ones);
            gains.extend(ones);
        }
        gains
    };
    let (at_once, later) = (run(0), run(37));
    let from = frames(150);
    assert!(at_once[from..]
        .windows(2)
        .any(|pair| pair[1] - pair[0] > 1.0e-4));
    for index in from..input.len() - 37 {
        assert_eq!(later[index + 37], at_once[index], "sample {index}");
    }
}

#[test]
fn eco_stops_the_amp_only_while_nothing_of_it_is_heard() {
    let mut gate = Gate::new();
    let mut input = level(-20.0, 100);
    input.extend(level(-80.0, 200));
    input.extend(level(-20.0, 100));
    let mut states = Vec::new();
    for chunk in input.chunks(64) {
        states.push(gate.process(chunk, RATE, &eco(), ALONE));
        let mut ones = vec![1.0f32; chunk.len()];
        gate.apply_after(&mut ones);
        if gate.amp_stops() {
            assert!(ones.iter().all(|gain| *gain == 0.0));
        }
    }
    let stopped = GateState::AmpStopped;
    let first = states.iter().position(|state| *state == stopped);
    let last = states.iter().rposition(|state| *state == stopped);
    // 45 ms of hold and 12 of fade after the note, to the block of the next.
    let first = first.expect("stops") * 64;
    assert!((frames(150)..frames(165)).contains(&first), "{first}");
    assert_eq!(last, Some(frames(300) / 64 - 1));
    assert_eq!(states.last(), Some(&GateState::Open));
}

/// A note during the fade-out, at every moment of it: the engine alone goes
/// from 0 to 1 in one sample.
#[test]
fn eco_never_jumps() {
    for block in [16, 32, 64, 128] {
        for fading_blocks in 0..=576 / block {
            let mut gate = Gate::new();
            let mut input = level(-20.0, 20);
            input.resize(input.len().next_multiple_of(block), 0.1);
            gains_by(&mut gate, &input, &eco(), block);
            let quiet = vec![0.0; block];
            let (mut last, mut waited) = (1.0f32, 0);
            while last == 1.0 && waited < 4_000 {
                let (_, after) = gains_by(&mut gate, &quiet, &eco(), block);
                last = after[after.len() - 1];
                waited += block;
            }
            let quiet = vec![0.0; block * fading_blocks];
            let (_, fade) = gains_by(&mut gate, &quiet, &eco(), block);
            last = fade.last().copied().unwrap_or(last);
            let (_, after) = gains_by(&mut gate, &level(-20.0, 20), &eco(), block);
            for gain in &after {
                assert!((gain - last).abs() < 0.041, "{block}: {last} -> {gain}");
                last = *gain;
            }
            assert_eq!(last, 1.0);
        }
    }
}

/// Apart from that, it is the gate of the engine and nothing else.
#[test]
fn eco_is_the_gate_of_the_engine() {
    let mut input = level(-20.0, 100);
    input.extend(level(-80.0, 200));
    input.extend(level(-20.0, 100));
    let (_, actual) = gains(&mut Gate::new(), &input, &eco());
    let mut engine = UnifiedNoiseGate::new(NoiseGateMode::EcoSilence, RATE);
    engine.set_threshold(-40.0, true);
    let mut expected = vec![1.0f32; input.len()];
    for (chunk, out) in input.chunks(64).zip(expected.chunks_mut(64)) {
        engine.process_trigger(chunk, &[], chunk.len(), true, 1.0);
        engine.apply_gain(out, &mut [], chunk.len(), true);
    }
    assert_eq!(actual, expected);
}

#[test]
fn the_other_gates_never_stop_the_amp() {
    let off = GateSettings {
        enabled: false,
        ..eco()
    };
    for settings in [ours(), musical(), expander(20.0), off] {
        let mut gate = Gate::new();
        for chunk in level(-100.0, 300).chunks(64) {
            gate.process(chunk, RATE, &eco(), ALONE);
        }
        assert!(gate.amp_stops());
        // Once the change is heard, the amp runs.
        gains(&mut gate, &level(-100.0, 20), &settings);
        for chunk in level(-100.0, 300).chunks(64) {
            gate.process(chunk, RATE, &settings, ALONE);
            assert!(!gate.amp_stops(), "{settings:?}");
        }
    }
}

/// The gates of the engine can hear what the amp gets; ours never does.
#[test]
fn a_gate_can_hear_the_input_gain() {
    let input = sine(1_000.0, -47.0, 300);
    for settings in [musical(), expander(20.0), eco(), ours()] {
        for (after_input, input_db, opens) in
            [(false, 20.0, false), (true, 20.0, true), (true, 0.0, false)]
        {
            let settings = GateSettings {
                after_input,
                ..settings
            };
            let around = Around {
                input_gain: db_to_linear(input_db),
                ..ALONE
            };
            let mut gate = Gate::new();
            for chunk in input.chunks(64) {
                gate.process(chunk, RATE, &settings, around);
            }
            let gain = gate.gains_before[31] * gate.gains_after[31];
            let opens = opens && settings.kind != GateKind::NamTui;
            assert_eq!(gain > 0.99, opens, "{settings:?}, {input_db} dB");
        }
    }
}

#[test]
fn broken_samples_do_not_break_the_gate() {
    let settings = GateSettings {
        low_cut_hz: 100,
        ..ours()
    };
    for settings in [ours(), settings, musical(), eco()] {
        let mut gate = Gate::new();
        for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
            gate.process(&[sample; 64], RATE, &settings, ALONE);
        }
        gains(&mut gate, &level(-120.0, 2_000), &settings);
        let (before, after) = gains(&mut gate, &sine(500.0, -10.0, 50), &settings);
        assert_eq!(before[before.len() - 1] * after[after.len() - 1], 1.0);
        let (before, after) = gains(&mut gate, &level(-120.0, 1_000), &settings);
        assert!(before[before.len() - 1] * after[after.len() - 1] < 1.0e-6);
    }
}
