//! The wait loop against a scripted card: a fake `/proc/asound` tree, opening
//! errors chosen by the test, and the devices the interface really sends.
//!
//! The tests look at what plays and on which card, not at how many openings
//! the loop needs, except where a retry must be bounded.

use std::collections::VecDeque;
use std::path::PathBuf;

use super::*;

const U192K: &str = "hw:CARD=U192k,DEV=0";
const GENERIC: &str = "hw:CARD=Generic,DEV=0";
/// Wake-ups after which the scripted wait stops a loop that never ends.
const MAX_WAKE_UPS: u32 = 40;

struct Tree(PathBuf);

impl Tree {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("nam-tui-wait-loop-{label}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("asound tree");
        Self(path)
    }

    fn plug(&self, number: u32, id: &str) {
        let dir = self.0.join(format!("card{number}"));
        std::fs::create_dir_all(dir.join("pcm0c")).expect("capture pcm");
        std::fs::create_dir_all(dir.join("pcm0p")).expect("playback pcm");
        std::fs::write(dir.join("id"), format!("{id}\n")).expect("card id");
    }

    fn unplug(&self, number: u32) {
        std::fs::remove_dir_all(self.0.join(format!("card{number}"))).expect("unplug");
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// How a session that runs ends.
enum End {
    Unplug(u32),
    Apply(EngineConfig),
    /// Settings applied just as card 1 leaves, another one maybe in its place.
    ApplyAndUnplug(EngineConfig, Option<&'static str>),
    /// A `Reconfigure` whose settings were already taken.
    StrayApply,
}

/// What happens while the engine waits.
enum Step {
    Apply(EngineConfig),
    /// A `Reconfigure` whose settings were already taken.
    StrayApply,
    Plug(u32, &'static str),
}

struct Script {
    tree: Tree,
    /// Card id and period refused with EINVAL.
    refused: Vec<(&'static str, u32)>,
    /// Every opening is refused with EINVAL once a card was plugged back.
    refuse_all_after_replug: bool,
    /// Openings that fail with EBUSY once a card was plugged back.
    busy: u32,
    /// Card id that another program holds during the whole test.
    held: Option<&'static str>,
    ends: VecDeque<End>,
    steps: VecDeque<Step>,
}

impl Script {
    /// U192k is card 1 when the session starts.
    fn new(label: &str) -> Self {
        let tree = Tree::new(label);
        tree.plug(1, "U192k");
        Self {
            tree,
            refused: Vec::new(),
            refuse_all_after_replug: false,
            busy: 0,
            held: None,
            ends: VecDeque::from([End::Unplug(1)]),
            steps: VecDeque::new(),
        }
    }
}

#[derive(Default)]
struct Seen {
    /// Card and period of every session that ran.
    ran: Vec<(String, u32)>,
    /// Device and period of every opening refused with EINVAL.
    refused: Vec<(String, u32)>,
    /// The notice shown at each entry in the wait.
    notices: Vec<String>,
    /// Every non-empty notice seen before a session cleared it or a wait
    /// started.
    messages: Vec<String>,
    /// For every session that ran, whether the interface was told of a refusal.
    told_refused: Vec<bool>,
    /// The card was never found again.
    lost: bool,
    /// The loop was still retrying at the last allowed wake-up.
    endless: bool,
}

struct State {
    script: Script,
    seen: Seen,
    replugged: bool,
    wake_ups: u32,
}

fn config(device: &str, period: u32) -> EngineConfig {
    EngineConfig {
        device: device.to_string(),
        period,
        buffer: period * 2,
        rate: 48_000,
        input_channel: 0,
        rt_priority: 70,
        no_rt: true,
        rt_hardening: crate::rt::Hardening::Off,
        cpu_sleep: Default::default(),
        transfer: Default::default(),
        rt_cpu: None,
        initial_model: None,
    }
}

fn refusal(code: i32, message: &str) -> SessionFailure {
    SessionFailure::setup(AppError::alsa("opening PCM", -code, message))
}

fn drive(engine: &EngineShared, start: EngineConfig, script: Script) -> Seen {
    let asound = AsoundRoot::new(&script.tree.0);
    let mut state = State {
        script,
        seen: Seen::default(),
        replugged: false,
        wake_ups: 0,
    };
    let mut run_session =
        |state: &mut State, config: &EngineConfig, expected_card: &mut String, _resuming: bool| {
            // `run_inner` starts by clearing the notice.
            let notice = engine.telemetry.notice.read();
            if !notice.is_empty() {
                state.seen.messages.push(notice);
            }
            engine.telemetry.notice.clear();
            if !asound.card_present(&config.device) {
                return Err(refusal(libc::ENODEV, "No such device"));
            }
            if state.replugged && state.script.busy > 0 {
                state.script.busy -= 1;
                return Err(refusal(libc::EBUSY, "Device or resource busy"));
            }
            let card = asound.expected_card(&config.device);
            if state
                .script
                .held
                .is_some_and(|id| card.contains(&format!("CARD={id},")))
            {
                return Err(refusal(libc::EBUSY, "Device or resource busy"));
            }
            let refused = state.script.refused.iter().any(|(id, period)| {
                card.contains(&format!("CARD={id},")) && *period == config.period
            });
            if refused || (state.script.refuse_all_after_replug && state.replugged) {
                state
                    .seen
                    .refused
                    .push((config.device.clone(), config.period));
                return Err(refusal(libc::EINVAL, "Invalid argument"));
            }
            // Like `run_inner`, once the card is open.
            expected_card.clone_from(&card);
            state.seen.ran.push((card, config.period));
            state
                .seen
                .told_refused
                .push(engine.rollback.load(Ordering::Acquire));
            match state.script.ends.pop_front() {
                Some(End::Unplug(number)) => {
                    state.script.tree.unplug(number);
                    Err(SessionFailure::disconnected())
                }
                Some(End::Apply(next)) => {
                    *lock(&engine.pending_config) = Some(next);
                    Ok(SessionEnd::Restart)
                }
                Some(End::ApplyAndUnplug(next, other)) => {
                    state.script.tree.unplug(1);
                    if let Some(id) = other {
                        state.script.tree.plug(1, id);
                    }
                    *lock(&engine.pending_config) = Some(next);
                    Ok(SessionEnd::Restart)
                }
                Some(End::StrayApply) => Ok(SessionEnd::Restart),
                None => Ok(SessionEnd::Stop),
            }
        };
    let mut wait = |state: &mut State, card: &str| {
        let notice = engine.telemetry.notice.read();
        state.seen.notices.push(notice.clone());
        if !notice.is_empty() {
            state.seen.messages.push(notice);
        }
        loop {
            match state.script.steps.pop_front() {
                Some(Step::Apply(next)) => {
                    *lock(&engine.pending_config) = Some(next);
                    return WaitOutcome::Reconfigure;
                }
                Some(Step::StrayApply) => return WaitOutcome::Reconfigure,
                Some(Step::Plug(number, id)) => {
                    state.script.tree.plug(number, id);
                    state.replugged = true;
                }
                None => {}
            }
            if asound.card_present(card) {
                state.wake_ups += 1;
                if state.wake_ups > MAX_WAKE_UPS {
                    state.seen.endless = true;
                    return WaitOutcome::Quit;
                }
                return WaitOutcome::CardBack;
            }
            if state.script.steps.is_empty() {
                state.seen.lost = true;
                return WaitOutcome::Quit;
            }
        }
    };
    drive_sessions_with_asound(
        engine,
        start,
        &mut state,
        &mut run_session,
        &mut wait,
        &asound,
    );
    state.seen
}

fn ran(sessions: &[(&str, u32)]) -> Vec<(String, u32)> {
    sessions
        .iter()
        .map(|(card, period)| ((*card).to_string(), *period))
        .collect()
}

// 1. A busy card is waited for: it refused nothing.

#[test]
fn a_busy_card_does_not_undo_settings_that_were_running() {
    let engine = EngineShared::new();
    let mut script = Script::new("busy-running");
    script.busy = 1;
    script.ends = VecDeque::from([End::Apply(config(U192K, 64)), End::Unplug(1)]);
    script.steps = VecDeque::from([Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config(U192K, 256), script);
    assert_eq!(seen.ran, ran(&[(U192K, 256), (U192K, 64), (U192K, 64)]));
}

#[test]
fn a_busy_card_does_not_drop_settings_applied_while_waiting() {
    let engine = EngineShared::new();
    let mut script = Script::new("busy-pending");
    script.busy = 1;
    script.steps = VecDeque::from([Step::Apply(config(U192K, 64)), Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 64)]));
}

#[test]
fn a_busy_card_is_waited_for_with_the_busy_message_and_no_limit() {
    let engine = EngineShared::new();
    let mut script = Script::new("busy-long");
    script.busy = 20;
    script.steps = VecDeque::from([Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128)]));
    assert_eq!(
        seen.notices.last().map(String::as_str),
        Some("audio device busy: hw:CARD=U192k,DEV=0 (another program holds it); waiting")
    );
    assert!(engine.fatal().is_none());
}

// 2. The previous settings go back to their own card.

#[test]
fn a_refusal_by_another_card_goes_back_to_the_card_that_was_playing() {
    let engine = EngineShared::new();
    let mut script = Script::new("other-refuses");
    script.tree.plug(0, "Generic");
    script.refused = vec![("Generic", 64)];
    script.steps = VecDeque::from([Step::Apply(config(GENERIC, 64)), Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128)]));
}

// 3. A card chosen by its name is the card that opens.

#[test]
fn a_card_chosen_by_name_opens_even_on_the_old_number() {
    let engine = EngineShared::new();
    let mut script = Script::new("chosen-by-name");
    script.steps = VecDeque::from([Step::Plug(1, "Generic"), Step::Apply(config(GENERIC, 128))]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (GENERIC, 128)]));
}

// 4. The number the session started with keeps meaning the same card.  The
//    interface sends it at every `a`, whatever number the card has now.

#[test]
fn a_second_apply_while_waiting_keeps_the_card() {
    let engine = EngineShared::new();
    let mut script = Script::new("second-apply");
    script.steps = VecDeque::from([
        Step::Apply(config("hw:1,0", 64)),
        Step::Apply(config("hw:1,0", 32)),
        Step::Plug(4, "U192k"),
    ]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert!(!seen.lost, "ran: {:?}", seen.ran);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 32)]));
}

#[test]
fn a_second_apply_while_waiting_does_not_open_the_card_on_the_old_number() {
    let engine = EngineShared::new();
    let mut script = Script::new("second-apply-other");
    script.steps = VecDeque::from([
        Step::Apply(config("hw:1,0", 64)),
        Step::Plug(1, "Generic"),
        Step::Apply(config("hw:1,0", 32)),
        Step::Plug(4, "U192k"),
    ]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 32)]));
}

#[test]
fn an_apply_after_a_second_unplug_keeps_the_card() {
    let engine = EngineShared::new();
    let mut script = Script::new("second-unplug");
    script.ends = VecDeque::from([End::Unplug(1), End::Unplug(4)]);
    script.steps = VecDeque::from([
        Step::Plug(4, "U192k"),
        Step::Apply(config("hw:1,0", 64)),
        Step::Plug(5, "U192k"),
    ]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert!(!seen.lost, "ran: {:?}", seen.ran);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128), (U192K, 64)]));
}

#[test]
fn an_apply_in_a_resumed_session_keeps_the_renumbered_card() {
    let engine = EngineShared::new();
    let mut script = Script::new("apply-resumed");
    script.ends = VecDeque::from([End::Unplug(1), End::Apply(config("hw:1,0", 64))]);
    script.steps = VecDeque::from([Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128), (U192K, 64)]));
}

#[test]
fn an_apply_in_a_resumed_session_does_not_open_the_card_on_the_old_number() {
    let engine = EngineShared::new();
    let mut script = Script::new("apply-resumed-other");
    script.ends = VecDeque::from([End::Unplug(1), End::Apply(config("hw:1,0", 64))]);
    script.steps = VecDeque::from([Step::Plug(1, "Generic"), Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128), (U192K, 64)]));
}

// 5. Only settings that ran are worth going back to.

#[test]
fn two_refused_settings_go_back_to_the_ones_that_ran() {
    let engine = EngineShared::new();
    let mut script = Script::new("two-refused");
    script.refused = vec![("U192k", 64), ("U192k", 32)];
    script.steps = VecDeque::from([
        Step::Apply(config(U192K, 64)),
        Step::Apply(config(U192K, 32)),
        Step::Plug(4, "U192k"),
    ]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert!(!seen.endless, "refused: {:?}", seen.refused);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128)]));
}

// 6. A setting the card refuses is not retried for ever.

#[test]
fn previous_settings_refused_too_end_in_an_error() {
    let engine = EngineShared::new();
    let mut script = Script::new("all-refused");
    script.refuse_all_after_replug = true;
    script.steps = VecDeque::from([Step::Apply(config(U192K, 64)), Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert!(!seen.endless, "refused: {:?}", seen.refused);
    let previous = seen.refused.iter().filter(|(_, period)| *period == 128);
    assert_eq!(
        usize::try_from(super::MAX_REFUSED_OPENINGS).expect("small"),
        previous.count(),
        "refused: {:?}",
        seen.refused
    );
    assert!(engine
        .fatal()
        .is_some_and(|message| message.contains("Invalid argument")));
    assert_eq!(engine.telemetry.engine_state(), EngineState::Error);
}

#[test]
fn refused_openings_limit_is_the_documented_three() {
    assert_eq!(super::MAX_REFUSED_OPENINGS, 3);
}

// 7. The interface learns that its settings were refused.

#[test]
fn a_refusal_after_the_wait_tells_the_interface() {
    let engine = EngineShared::new();
    let mut script = Script::new("tells-interface");
    script.refused = vec![("U192k", 64)];
    script.steps = VecDeque::from([Step::Apply(config(U192K, 64)), Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128)]));
    assert!(engine.rollback.load(Ordering::Acquire));
}

#[test]
fn settings_accepted_after_a_refusal_are_not_announced_as_refused() {
    let engine = EngineShared::new();
    let mut script = Script::new("stale-flag");
    script.tree.plug(0, "Generic");
    script.refused = vec![("Generic", 64)];
    script.steps = VecDeque::from([
        Step::Apply(config(GENERIC, 64)),
        Step::Apply(config(U192K, 32)),
        Step::Plug(4, "U192k"),
    ]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 32)]));
    // Read while the session runs: that is when the interface looks at it.
    assert_eq!(seen.told_refused, [false, false]);
    assert!(!engine.rollback.load(Ordering::Acquire));
}

// 8. In a running session, a card held by another program is a refusal: the
//    sound comes back on the card that was playing.

#[test]
fn applying_a_held_card_in_a_running_session_goes_back_to_the_playing_card() {
    let engine = EngineShared::new();
    let mut script = Script::new("held-card");
    script.tree.plug(0, "Generic");
    script.held = Some("Generic");
    script.ends = VecDeque::from([End::Apply(config(GENERIC, 128))]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert!(!seen.endless, "still waiting: {:?}", seen.notices.last());
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128)]));
    assert_eq!(seen.told_refused, [false, true]);
}

#[test]
fn an_apply_during_an_unplug_waits_for_the_playing_card_by_its_name() {
    let engine = EngineShared::new();
    let mut script = Script::new("apply-unplug-renumber");
    script.ends = VecDeque::from([End::ApplyAndUnplug(config("hw:1,0", 64), None)]);
    script.steps = VecDeque::from([Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert!(!seen.lost, "ran: {:?}", seen.ran);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 64)]));
    assert!(
        seen.ran.iter().all(|(card, _)| card == U192K),
        "ran: {:?}",
        seen.ran
    );
    assert!(!engine.rollback.load(Ordering::Acquire));
    assert!(
        seen.messages
            .iter()
            .any(|message| message == "audio device disconnected; waiting for hw:CARD=U192k,DEV=0"),
        "messages: {:?}",
        seen.messages
    );
    assert!(
        seen.messages
            .iter()
            .all(|message| !message.contains("Configuration refused")),
        "messages: {:?}",
        seen.messages
    );
}

#[test]
fn an_apply_during_an_unplug_does_not_open_the_card_on_the_old_number() {
    let engine = EngineShared::new();
    let mut script = Script::new("apply-unplug-other");
    script.ends = VecDeque::from([End::ApplyAndUnplug(config("hw:1,0", 64), Some("Generic"))]);
    script.steps = VecDeque::from([Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 64)]));
    assert!(
        seen.ran.iter().all(|(card, _)| card == U192K),
        "ran: {:?}",
        seen.ran
    );
    assert!(!engine.rollback.load(Ordering::Acquire));
    assert!(
        seen.messages
            .iter()
            .any(|message| message == "audio device disconnected; waiting for hw:CARD=U192k,DEV=0"),
        "messages: {:?}",
        seen.messages
    );
    assert!(
        seen.messages
            .iter()
            .all(|message| !message.contains("Configuration refused")),
        "messages: {:?}",
        seen.messages
    );
}

#[test]
fn an_apply_during_an_unplug_refused_on_return_restores_the_previous_settings() {
    let engine = EngineShared::new();
    let mut script = Script::new("apply-unplug-refused");
    script.refused = vec![("U192k", 64)];
    script.ends = VecDeque::from([End::ApplyAndUnplug(config(U192K, 64), None)]);
    script.steps = VecDeque::from([Step::Plug(4, "U192k")]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128)]));
    assert!(engine.rollback.load(Ordering::Acquire));
    assert!(
        seen.messages
            .iter()
            .any(|message| message.contains("the card refused the new settings")),
        "messages: {:?}",
        seen.messages
    );
    assert!(
        seen.messages
            .iter()
            .all(|message| !message.contains("Configuration refused")),
        "messages: {:?}",
        seen.messages
    );
}

#[test]
fn an_apply_to_another_absent_card_goes_back_to_the_playing_settings_at_once() {
    let engine = EngineShared::new();
    let mut script = Script::new("other-card-absent");
    script.ends = VecDeque::from([End::Apply(config(GENERIC, 64))]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 128)]));
    assert!(engine.rollback.load(Ordering::Acquire));
    assert!(seen.notices.is_empty(), "notices: {:?}", seen.notices);
    assert!(
        seen.messages
            .iter()
            .any(|message| message.contains("Configuration refused")),
        "messages: {:?}",
        seen.messages
    );
}

#[test]
fn a_refusal_on_another_card_while_the_playing_card_is_unplugged_restores_it_by_name() {
    let mut absent = Script::new("refusal-unplug-absent");
    absent.ends = VecDeque::from([End::ApplyAndUnplug(config(GENERIC, 64), None)]);
    absent.steps = VecDeque::from([Step::Plug(1, "Generic"), Step::Plug(4, "U192k")]);
    let mut busy = Script::new("refusal-unplug-busy");
    busy.held = Some("Generic");
    busy.ends = VecDeque::from([End::ApplyAndUnplug(config(GENERIC, 64), Some("Generic"))]);
    busy.steps = VecDeque::from([Step::Plug(4, "U192k")]);
    for (label, script) in [("absent", absent), ("busy", busy)] {
        let engine = EngineShared::new();
        let seen = drive(&engine, config("hw:1,0", 128), script);
        assert_eq!(
            seen.ran,
            ran(&[(U192K, 128), (U192K, 128)]),
            "{label}: ran: {:?}",
            seen.ran
        );
        assert!(
            seen.ran.iter().all(|(card, _)| card == U192K),
            "{label}: ran: {:?}",
            seen.ran
        );
        assert!(engine.rollback.load(Ordering::Acquire), "{label}");
        assert!(
            seen.messages
                .iter()
                .any(|message| message.contains("Configuration refused")),
            "{label}: messages: {:?}",
            seen.messages
        );
    }
}

// 9. Two quick `a` send two commands for one set of settings: the second
//    command finds nothing to apply and must not end the engine.

#[test]
fn a_stray_reconfigure_while_waiting_keeps_waiting() {
    let engine = EngineShared::new();
    let mut script = Script::new("stray-waiting");
    script.steps = VecDeque::from([
        Step::Apply(config(U192K, 64)),
        Step::StrayApply,
        Step::Plug(4, "U192k"),
    ]);
    let seen = drive(&engine, config(U192K, 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 64)]));
}

#[test]
fn a_stray_reconfigure_in_a_running_session_keeps_playing() {
    let engine = EngineShared::new();
    let mut script = Script::new("stray-running");
    script.ends = VecDeque::from([End::Apply(config("hw:1,0", 64)), End::StrayApply]);
    let seen = drive(&engine, config("hw:1,0", 128), script);
    assert_eq!(seen.ran, ran(&[(U192K, 128), (U192K, 64), (U192K, 64)]));
}

// 10. Random sequences.  Whatever happens, a session that runs plays either the
//     latest settings asked for or the last ones that ran, on their own card,
//     and the engine ends only when asked to.

struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
}

struct World {
    tree: Tree,
    random: Random,
    /// Present number of U192k and of Generic.
    numbers: [Option<u32>; 2],
    held: [bool; 2],
    /// Events left before every card is back and free.
    events: u32,
    /// The interface sends the number until another card is chosen.
    by_name: bool,
    asked: Option<(usize, u32)>,
    asked_while_waiting: bool,
    refused: bool,
    good: Option<(usize, u32)>,
    waiting: bool,
    stopped: bool,
    trace: Vec<String>,
}

const IDS: [&str; 2] = ["U192k", "Generic"];

impl World {
    fn put(&mut self, card: usize, number: Option<u32>) {
        if let Some(old) = self.numbers[card].take() {
            self.tree.unplug(old);
        }
        if let Some(number) = number {
            if self.numbers[1 - card] != Some(number) {
                self.tree.plug(number, IDS[card]);
                self.numbers[card] = Some(number);
            }
        }
        self.trace
            .push(format!("{} -> {:?}", IDS[card], self.numbers[card]));
    }

    fn move_cards(&mut self) {
        let card = usize::from(self.random.below(2) == 1);
        match self.random.below(4) {
            0 => self.put(card, None),
            1 | 2 => {
                let number = u32::try_from(self.random.below(4)).expect("small");
                self.put(card, Some(number));
            }
            _ => {
                self.held[card] = !self.held[card];
                self.trace
                    .push(format!("{} held: {}", IDS[card], self.held[card]));
            }
        }
    }

    fn settle(&mut self) {
        self.held = [false, false];
        self.put(0, None);
        self.put(1, None);
        self.put(0, Some(6));
        self.put(1, Some(1));
    }

    fn ask(&mut self, engine: &EngineShared) {
        let card = usize::from(self.random.below(4) == 0);
        let period = [32, 64, 128, 256][usize::try_from(self.random.below(4)).expect("small")];
        self.by_name |= card == 1;
        let device = match (card, self.by_name) {
            (0, false) => "hw:1,0",
            (0, true) => U192K,
            _ => GENERIC,
        };
        *lock(&engine.pending_config) = Some(config(device, period));
        self.asked = Some((card, period));
        self.asked_while_waiting = self.waiting;
        self.refused = false;
        self.trace.push(format!("a: {device} {period}"));
    }
}

#[test]
fn random_sequences_play_the_right_card_and_settings() {
    for seed in 1..=1000_u64 {
        let engine = EngineShared::new();
        let tree = Tree::new("random");
        tree.plug(1, "U192k");
        tree.plug(0, "Generic");
        let asound = AsoundRoot::new(&tree.0);
        let mut world = World {
            tree,
            random: Random(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15)),
            numbers: [Some(1), Some(0)],
            held: [false, false],
            events: 14,
            by_name: false,
            asked: Some((0, 128)),
            asked_while_waiting: false,
            refused: false,
            good: None,
            waiting: false,
            stopped: false,
            trace: Vec::new(),
        };
        let mut run_session = |world: &mut World,
                               config: &EngineConfig,
                               expected_card: &mut String,
                               _resuming: bool| {
            world.waiting = false;
            world
                .trace
                .push(format!("open {} {}", config.device, config.period));
            if !asound.card_present(&config.device) {
                return Err(refusal(libc::ENODEV, "No such device"));
            }
            let card = asound.expected_card(&config.device);
            let index = usize::from(card == GENERIC);
            if world.held[index] {
                return Err(refusal(libc::EBUSY, "Device or resource busy"));
            }
            if config.period == 32 || (index == 1 && config.period == 64) {
                world.refused |= world.asked == Some((index, config.period));
                return Err(refusal(libc::EINVAL, "Invalid argument"));
            }
            expected_card.clone_from(&card);
            let playing = Some((index, config.period));
            let trace = &world.trace;
            assert!(
                playing == world.asked || playing == world.good,
                "seed {seed}: {playing:?} plays; {trace:#?}"
            );
            assert!(
                playing == world.asked || !world.asked_while_waiting || world.refused,
                "seed {seed}: settings dropped without a refusal; {trace:#?}"
            );
            if playing != world.asked {
                world.by_name = true; // the interface takes the engine's device
            }
            world.asked = playing;
            world.good = playing;
            if world.events == 0 {
                world.stopped = true;
                return Ok(SessionEnd::Stop);
            }
            world.events -= 1;
            match world.random.below(5) {
                0 => Ok(SessionEnd::Restart), // a stray command
                1 => {
                    world.put(index, None);
                    Err(SessionFailure::disconnected())
                }
                2 => {
                    world.ask(&engine);
                    world.move_cards();
                    world.move_cards();
                    Ok(SessionEnd::Restart)
                }
                _ => {
                    world.ask(&engine);
                    Ok(SessionEnd::Restart)
                }
            }
        };
        let mut wait = |world: &mut World, card: &str| {
            world.waiting = true;
            world.trace.push(format!("wait {card}"));
            for _ in 0..100 {
                if world.events == 0 {
                    world.settle();
                } else {
                    world.events -= 1;
                    match world.random.below(6) {
                        0 => return WaitOutcome::Reconfigure, // a stray command
                        1 | 2 => {
                            world.ask(&engine);
                            return WaitOutcome::Reconfigure;
                        }
                        _ => world.move_cards(),
                    }
                }
                if asound.card_present(card) {
                    return WaitOutcome::CardBack;
                }
            }
            panic!("seed {seed}: {card} never found; {:#?}", world.trace);
        };
        drive_sessions_with_asound(
            &engine,
            config("hw:1,0", 128),
            &mut world,
            &mut run_session,
            &mut wait,
            &asound,
        );
        assert!(
            world.stopped,
            "seed {seed}: the engine left, fatal {:?}; {:#?}",
            engine.fatal(),
            world.trace
        );
    }
}
