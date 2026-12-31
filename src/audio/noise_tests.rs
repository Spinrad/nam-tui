use super::*;
use crate::audio::dsp::db_to_linear;
use crate::audio::gate::{Around, Gate, GateKind, GateState};

const RATE: u32 = 48_000;

fn frames(ms: usize) -> usize {
    ms * RATE as usize / 1_000
}

fn tone(hz: f32, db: f32, ms: usize) -> Vec<f32> {
    let step = std::f32::consts::TAU * hz / RATE as f32;
    (0..frames(ms))
        .map(|index| db_to_linear(db) * (step * index as f32).sin())
        .collect()
}

/// Hiss, and the hum and buzz of a single coil when asked.
fn pickup(hiss_db: f32, hum: bool, ms: usize, mut seed: u32) -> Vec<f32> {
    let amplitude = db_to_linear(hiss_db);
    (0..frames(ms))
        .map(|index| {
            let mut sum = 0.0;
            for _ in 0..6 {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                sum += seed as f32 / u32::MAX as f32 - 0.5;
            }
            let hiss = 1.414 * sum;
            let turn = (index % 960) as f32 / 960.0;
            let buzz = if turn < 0.03 { 8.0 } else { 0.0 };
            let coil = 3.0 * (std::f32::consts::TAU * turn).sin() + buzz;
            amplitude * (hiss + if hum { coil } else { 0.0 })
        })
        .collect()
}

fn settings() -> GateSettings {
    GateSettings {
        enabled: true,
        ..GateSettings::default()
    }
}

/// One request, over `input`, after a first block without one.
fn measure_by(input: &[f32], settings: &GateSettings, block: usize) -> Option<NoiseReading> {
    let mut meter = NoiseMeter::default();
    assert_eq!(meter.process(&[0.9; 64], RATE, 0, settings), None);
    let mut readings: Vec<NoiseReading> = input
        .chunks(block)
        .filter_map(|chunk| meter.process(chunk, RATE, 5, settings))
        .collect();
    assert!(readings.len() <= 1);
    readings.pop()
}

fn measure(input: &[f32]) -> Option<NoiseReading> {
    measure_by(input, &settings(), 64)
}

#[test]
fn a_reading_takes_a_second_and_a_half() {
    let input = tone(1_000.0, -60.0, 1_500);
    assert!(measure(&input).is_some());
    assert!(measure(&input[1..]).is_none());
    // And the request is answered once.
    assert!(measure(&tone(1_000.0, -60.0, 5_000)).is_some());
}

/// The audio restarts during a measurement: the new session takes it over.
#[test]
fn a_session_answers_a_request_made_before_it() {
    let mut meter = NoiseMeter::default();
    let input = tone(1_000.0, -60.0, 3_000);
    let answers = input
        .chunks(64)
        .filter_map(|chunk| meter.process(chunk, RATE, 7, &settings()))
        .count();
    assert_eq!(answers, 1);
}

/// Changing the low cut starts the measurement again, with the new one.
#[test]
fn the_low_cut_may_change_during_a_measurement() {
    let hum = tone(50.0, -40.0, 1_500);
    let cut = GateSettings {
        low_cut_hz: 200,
        ..settings()
    };
    for (first, then) in [(settings(), cut), (cut, settings())] {
        let mut meter = NoiseMeter::default();
        for chunk in hum[..frames(1_000)].chunks(48) {
            assert_eq!(meter.process(chunk, RATE, 5, &first), None);
        }
        let reading = hum
            .chunks(48)
            .find_map(|chunk| meter.process(chunk, RATE, 5, &then));
        assert_eq!(reading, measure_by(&hum, &then, 48));
        // Afterwards, the low cut is free to change.
        for chunk in hum.chunks(48) {
            assert_eq!(meter.process(chunk, RATE, 5, &first), None);
        }
    }
}

#[test]
fn a_new_request_starts_again() {
    let mut meter = NoiseMeter::default();
    meter.process(&[0.0; 64], RATE, 0, &settings());
    for chunk in tone(1_000.0, -10.0, 1_000).chunks(48) {
        assert_eq!(meter.process(chunk, RATE, 1, &settings()), None);
    }
    let quiet = tone(1_000.0, -60.0, 1_500);
    let readings: Vec<NoiseReading> = quiet
        .chunks(48)
        .filter_map(|chunk| meter.process(chunk, RATE, 2, &settings()))
        .collect();
    assert_eq!(readings.len(), 1);
    assert!((power_db(readings[0].mean) + 63.0).abs() < 0.1);
}

#[test]
fn the_reading_holds_what_each_gate_hears() {
    let reading = measure(&tone(1_000.0, -57.0, 1_500)).expect("reading");
    assert!(reading.steady);
    assert!((power_db(reading.mean) + 60.0).abs() < 0.05);
    // At 1 kHz the 1 ms level barely follows the wave.
    let loudest = power_db(reading.loudest);
    assert!((-60.0..-59.3).contains(&loudest), "{loudest}");
    // At 50 Hz it does, and reaches almost the peak.
    let reading = measure(&tone(50.0, -57.0, 1_500)).expect("reading");
    assert!((power_db(reading.mean) + 60.0).abs() < 0.05);
    let loudest = power_db(reading.loudest);
    assert!((-58.0..-57.0).contains(&loudest), "{loudest}");
}

#[test]
fn the_reading_follows_the_low_cut_of_the_detector() {
    let hum = tone(50.0, -40.0, 1_500);
    let cut = GateSettings {
        low_cut_hz: 200,
        ..settings()
    };
    let all = measure(&hum).expect("reading");
    let less = measure_by(&hum, &cut, 64).expect("reading");
    // NAM-RS has no such filter.
    assert_eq!(less.mean, all.mean);
    let difference = power_db(all.loudest) - power_db(less.loudest);
    assert!((23.0..25.0).contains(&difference), "{difference}");
}

#[test]
fn the_size_of_the_blocks_changes_nothing() {
    let input = pickup(-70.0, true, 1_600, 3);
    let expected = measure_by(&input, &settings(), 1_024);
    assert!(expected.is_some());
    for block in [16, 32, 100] {
        assert_eq!(measure_by(&input, &settings(), block), expected);
    }
}

#[test]
fn the_first_half_second_does_not_count() {
    let mut input = tone(300.0, -10.0, 480);
    input.extend(tone(300.0, -60.0, 1_020));
    let reading = measure(&input).expect("reading");
    assert!(reading.steady);
    assert!((power_db(reading.mean) + 63.0).abs() < 0.1);
    assert!(power_db(reading.loudest) < -59.0);
}

#[test]
fn a_note_or_a_knock_is_not_noise() {
    let quiet = pickup(-70.0, true, 1_500, 9);
    assert!(measure(&quiet).expect("reading").steady);
    let mut knock = quiet.clone();
    for sample in &mut knock[frames(1_000)..frames(1_010)] {
        *sample += 0.05;
    }
    assert!(!measure(&knock).expect("reading").steady);
    // A note that dies slowly, 4 dB per second.
    let note: Vec<f32> = tone(110.0, -30.0, 1_500)
        .iter()
        .enumerate()
        .map(|(index, sample)| sample * db_to_linear(-4.0 * index as f32 / RATE as f32))
        .collect();
    assert!(!measure(&note).expect("reading").steady);
    // 2.5 dB between the windows is still noise.
    let mut uneven = tone(1_000.0, -60.0, 1_000);
    uneven.extend(tone(1_000.0, -57.5, 500));
    assert!(measure(&uneven).expect("reading").steady);
}

#[test]
fn the_thresholds_leave_a_margin_above_the_noise() {
    let reading = NoiseReading {
        mean: 1.0e-7,
        loudest: 1.0e-6,
        loudest_raw: 1.0e-5,
        steady: true,
    };
    let thresholds = |soft, nam_tui, eco, classic| Thresholds {
        nam_rs: soft,
        nam_tui,
        expander: soft,
        eco,
        classic,
    };
    assert_eq!(
        reading.thresholds_db(6.0, 10.0),
        thresholds(-55.0, -52.0, -40.0, -36.0)
    );
    assert_eq!(
        reading.thresholds_db(10.0, 6.0),
        thresholds(-55.0, -48.0, -40.0, -40.0)
    );
    // Half dB steps, always up.
    let reading = NoiseReading {
        mean: 1.1e-7,
        loudest: 1.02e-6,
        loudest_raw: 1.02e-5,
        ..reading
    };
    assert_eq!(
        reading.thresholds_db(6.0, 10.0),
        thresholds(-54.5, -51.5, -39.5, -35.5)
    );
}

#[test]
fn a_silent_or_broken_input_still_gives_numbers() {
    let reading = measure(&vec![0.0; frames(1_500)]).expect("reading");
    assert!(reading.steady);
    let thresholds = reading.thresholds_db(6.0, 10.0);
    assert_eq!((thresholds.nam_rs, thresholds.nam_tui), (-105.0, -112.0));
    assert_eq!((thresholds.expander, thresholds.eco), (-105.0, -110.0));
    assert_eq!(thresholds.classic, -106.0);
    for sample in [f32::NAN, f32::INFINITY] {
        let mut input = tone(1_000.0, -60.0, 1_500);
        input[frames(700)] = sample;
        let reading = measure(&input).expect("reading");
        assert!(reading.mean.is_finite() && reading.loudest.is_finite());
        assert!(reading.loudest_raw.is_finite());
    }
}

/// What it is for: set by one second of noise, every gate stays shut on the
/// noise that follows, and opens for a soft note.
#[test]
fn measured_thresholds_shut_the_noise_and_let_soft_notes_in() {
    for (hum, low_cut_hz) in [(false, 0), (true, 0), (true, 100)] {
        for kind in GateKind::ALL {
            let mut gate_settings = GateSettings {
                kind,
                low_cut_hz,
                ..settings()
            };
            let noise = pickup(-75.0, hum, 1_500, 11);
            let reading = measure_by(&noise, &gate_settings, 64).expect("reading");
            let thresholds = reading.thresholds_db(
                gate_settings.hysteresis_db,
                gate_settings.classic_hysteresis_db,
            );
            gate_settings.nam_threshold_db = thresholds.nam_rs;
            gate_settings.threshold_db = thresholds.nam_tui;
            gate_settings.expander_threshold_db = thresholds.expander;
            // So that its reduction shows on the state.
            gate_settings.expander_ratio = 20.0;
            gate_settings.eco_threshold_db = thresholds.eco;
            gate_settings.classic_threshold_db = thresholds.classic;

            let alone = Around {
                input_gain: 1.0,
                amp_latency: 0,
            };
            let mut gate = Gate::new();
            let mut state = |input: &[f32]| {
                input
                    .chunks(64)
                    .map(|chunk| gate.process(chunk, RATE, &gate_settings, alone))
                    .collect::<Vec<_>>()
            };
            let context = format!("{kind:?}, hum {hum}, low cut {low_cut_hz}");
            let after = pickup(-75.0, hum, 20_000, 77);
            // These two open when they are switched on, and go back in 60 ms.
            let opens = matches!(kind, GateKind::Eco | GateKind::Classic);
            let start = if opens { frames(60) } else { 0 };
            state(&after[..start]);
            assert!(
                state(&after[start..])
                    .iter()
                    .all(|state| *state != GateState::Open),
                "{context}"
            );
            // 20 dB above the noise, far from the -20 dBFS of normal playing.
            let peak = power_db(reading.mean) + 23.0;
            let note = tone(220.0, peak, 100);
            assert_eq!(state(&note).last(), Some(&GateState::Open), "{context}");
            // Back to the noise, it closes again.
            assert_ne!(state(&after).last(), Some(&GateState::Open), "{context}");
        }
    }
}
