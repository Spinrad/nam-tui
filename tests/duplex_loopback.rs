//! Local-only ALSA loopback smoke test. It fails when snd-aloop is absent.

use nam_tui::Duplex;
use neural_amp_modeler_rs::common::spsc::RtStatusFlags;

fn loopback_present(module: bool, proc_entry: bool) -> bool {
    module || proc_entry
}

fn loopback_available() -> bool {
    loopback_present(
        std::path::Path::new("/sys/module/snd_aloop").exists(),
        std::path::Path::new("/proc/asound/Loopback").exists(),
    )
}

#[test]
fn loopback_decision_follows_the_module_or_proc_entry() {
    assert!(!loopback_present(false, false));
    assert!(loopback_present(true, false));
    assert!(loopback_present(false, true));
    assert!(loopback_present(true, true));
}

#[test]
#[ignore = "needs snd-aloop"]
fn loopback_open_recover_and_reopen() {
    if !loopback_available() {
        panic!("snd-aloop is not loaded: run `sudo modprobe snd-aloop` first");
    }
    let rt = RtStatusFlags::new();
    let device = "hw:Loopback,0,0";
    let mut duplex = Duplex::open(device, 48_000, 128, 256, 0).expect("open loopback");
    let block = duplex.block();
    let frame_bytes = duplex.playback_config().channels as usize
        * duplex.playback_config().format.bytes_per_sample();
    let silence = vec![0u8; block as usize * frame_bytes * 2];
    duplex.arm(&silence).expect("arm");
    duplex
        .recover_rt(&silence, true, 0, &rt)
        .expect("recover xrun");
    drop(duplex);

    let reopened = Duplex::open(device, 48_000, 128, 256, 0).expect("reopen loopback");
    assert_eq!(reopened.block(), block);
    drop(reopened);
}
