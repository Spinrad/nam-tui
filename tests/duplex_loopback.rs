//! Local-only ALSA loopback smoke test. It is a no-op when snd-aloop is absent.

use nam_tui::audio::duplex::Duplex;
use neural_amp_modeler_rs::common::spsc::RtStatusFlags;

fn loopback_available() -> bool {
    std::path::Path::new("/sys/module/snd_aloop").exists()
        || std::path::Path::new("/proc/asound/Loopback").exists()
}

#[test]
#[ignore = "nécessite snd-aloop"]
fn loopback_open_recover_and_reopen() {
    if !loopback_available() {
        eprintln!("snd-aloop absent: test de duplex ignoré localement");
        return;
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
