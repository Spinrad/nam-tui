//! Both transfers, RW and MMAP, on ALSA's own virtual devices: a capture that
//! reads a file and a playback that writes one.  No sound card is involved, so
//! this says nothing about timing; it proves that no frame is lost, repeated or
//! moved.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nam_tui::{Duplex, Transfer};

const PERIOD: u32 = 32;
const BUFFER: u32 = 64;
const CHANNELS: usize = 2;
const TIMEOUT: Duration = Duration::from_millis(200);

/// Describes the virtual card to alsa-lib and returns the file it plays into.
/// One test per process may do this: alsa-lib reads its configuration once.
fn virtual_card(directory: &Path, capture: &[u8]) -> PathBuf {
    let input = directory.join("capture.raw");
    let output = directory.join("playback.raw");
    let config = directory.join("alsa.conf");
    std::fs::write(&input, capture).expect("write the capture");
    let text = format!(
        "pcm.files {{
    type asym
    capture.pcm {{ type file slave.pcm {{ type null }} file /dev/null infile \"{}\" format raw }}
    playback.pcm {{ type file slave.pcm {{ type null }} file \"{}\" format raw truncate true }}
}}
",
        input.display(),
        output.display()
    );
    std::fs::write(&config, text).expect("write the configuration");
    std::env::set_var("ALSA_CONFIG_PATH", &config);
    output
}

/// Copies the capture to the playback in blocks of these sizes, in turn.
fn copy_through(transfer: Transfer, blocks: &[u32], frames: u32) {
    let mut duplex =
        Duplex::open_with_capture_channels("files", 48_000, PERIOD, BUFFER, 0, 2, transfer)
            .expect("open the virtual card");
    let capture = duplex.capture_config();
    assert_eq!(capture.transfer, transfer);
    assert_eq!(duplex.playback_config().transfer, transfer);
    assert_eq!(capture.frame_bytes(), CHANNELS * 4);
    assert_eq!(duplex.playback_config().frame_bytes(), CHANNELS * 4);

    duplex.arm(&vec![0; 32 * 1024]).expect("start");
    let mut buffer = vec![0u8; BUFFER as usize * CHANNELS * 4];
    let mut done = 0;
    for block in blocks.iter().cycle() {
        let block = (*block).min(frames - done);
        if block == 0 {
            break;
        }
        let deadline = Instant::now() + TIMEOUT;
        assert!(duplex.wait_capture(deadline).expect("wait").is_some());
        let bytes = &mut buffer[..block as usize * CHANNELS * 4];
        duplex.read_capture(bytes, block, TIMEOUT).expect("read");
        assert!(duplex.wait_playback(deadline).expect("wait"));
        duplex.write_playback(bytes, block, TIMEOUT).expect("write");
        done += block;
    }
}

#[test]
fn rw_and_mmap_carry_every_frame() {
    let directory = std::env::temp_dir().join(format!("nam-tui-transfer-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("directory");
    let frames = 4_000u32;
    let signal: Vec<u8> = (0..frames * CHANNELS as u32)
        .flat_map(|sample| (sample as f32 / 65_536.0).to_le_bytes())
        .collect();
    let output = virtual_card(&directory, &signal);

    // Whole periods, then sizes that stop in the middle of the ring and go
    // over its end.
    let uneven: &[u32] = &[24, 7, 33, 64, 1];
    for blocks in [&[PERIOD][..], uneven] {
        for transfer in [Transfer::Rw, Transfer::Mmap] {
            copy_through(transfer, blocks, frames);
            let played = std::fs::read(&output).expect("read the playback");
            // Two periods of silence come first, as in a session.
            let silence = 2 * PERIOD as usize * CHANNELS * 4;
            assert_eq!(played.len(), silence + signal.len(), "{transfer:?}");
            assert!(played[..silence].iter().all(|byte| *byte == 0));
            assert!(
                played[silence..] == signal[..],
                "{transfer:?}, blocks of {blocks:?}: the frames differ"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&directory);
}
