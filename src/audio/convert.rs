//! Sample format conversion between ALSA PCM buffers and mono `f32` NAM
//! buffers.  Conversion is scalar and predictable; it is not the DSP hot spot.

use crate::alsa::pcm::SampleFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertError {
    BufferTooSmall,
    InvalidChannel,
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn capture_to_mono(
    raw: &[u8],
    frames: u32,
    channels: u32,
    format: SampleFormat,
    channel: u32,
    output: &mut [f32],
) -> Result<usize, ConvertError> {
    if channel >= channels {
        return Err(ConvertError::InvalidChannel);
    }
    if frames as usize > output.len() {
        return Err(ConvertError::BufferTooSmall);
    }
    let sample_bytes = format.bytes_per_sample();
    let frame_bytes = channels as usize * sample_bytes;
    if raw.len() < frames as usize * frame_bytes {
        return Err(ConvertError::BufferTooSmall);
    }

    let mut replaced = 0;
    for (frame, output_sample) in output.iter_mut().take(frames as usize).enumerate() {
        let offset = frame * frame_bytes + channel as usize * sample_bytes;
        let value = match format {
            SampleFormat::FloatLe => {
                let bytes = &raw[offset..offset + 4];
                let value = f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                if value.is_finite() {
                    value
                } else {
                    replaced += 1;
                    0.0
                }
            }
            SampleFormat::S32Le => {
                let bytes = &raw[offset..offset + 4];
                let value = i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
                value as f32 / 2_147_483_648.0
            }
            SampleFormat::S16Le => {
                let bytes = &raw[offset..offset + 2];
                let value = i16::from_le_bytes([bytes[0], bytes[1]]);
                value as f32 / 32_768.0
            }
        };
        *output_sample = value;
    }
    Ok(replaced)
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn mono_to_playback(
    input: &[f32],
    raw: &mut [u8],
    frames: u32,
    channels: u32,
    format: SampleFormat,
) -> Result<(), ConvertError> {
    if frames as usize > input.len() {
        return Err(ConvertError::BufferTooSmall);
    }
    let sample_bytes = format.bytes_per_sample();
    let frame_bytes = channels as usize * sample_bytes;
    if raw.len() < frames as usize * frame_bytes {
        return Err(ConvertError::BufferTooSmall);
    }

    for (frame, input_sample) in input.iter().take(frames as usize).enumerate() {
        let sample = sanitize(*input_sample);
        let frame_offset = frame * frame_bytes;
        for channel in 0..channels as usize {
            let offset = frame_offset + channel * sample_bytes;
            match format {
                SampleFormat::FloatLe => {
                    raw[offset..offset + 4].copy_from_slice(&sample.to_le_bytes());
                }
                SampleFormat::S32Le => {
                    let scaled = (sample * 2_147_483_647.0) as i32;
                    raw[offset..offset + 4].copy_from_slice(&scaled.to_le_bytes());
                }
                SampleFormat::S16Le => {
                    let scaled = (sample * 32_767.0) as i16;
                    raw[offset..offset + 2].copy_from_slice(&scaled.to_le_bytes());
                }
            }
        }
    }
    Ok(())
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
pub fn write_probe_playback(
    probe: &[f32],
    raw: &mut [u8],
    frames: u32,
    channels: u32,
    format: SampleFormat,
) -> Result<(), ConvertError> {
    if channels < 2 {
        return Err(ConvertError::InvalidChannel);
    }
    if frames as usize > probe.len() {
        return Err(ConvertError::BufferTooSmall);
    }
    let sample_bytes = format.bytes_per_sample();
    let frame_bytes = channels as usize * sample_bytes;
    if raw.len() < frames as usize * frame_bytes {
        return Err(ConvertError::BufferTooSmall);
    }

    for (frame, probe_sample) in probe.iter().take(frames as usize).enumerate() {
        let sample = sanitize(*probe_sample);
        let frame_offset = frame * frame_bytes;
        let offset = frame_offset + sample_bytes;
        match format {
            SampleFormat::FloatLe => {
                raw[offset..offset + 4].copy_from_slice(&sample.to_le_bytes());
            }
            SampleFormat::S32Le => {
                let scaled = (sample * 2_147_483_647.0) as i32;
                raw[offset..offset + 4].copy_from_slice(&scaled.to_le_bytes());
            }
            SampleFormat::S16Le => {
                let scaled = (sample * 32_767.0) as i16;
                raw[offset..offset + 2].copy_from_slice(&scaled.to_le_bytes());
            }
        }
        // With two channels the range below is empty, so `>=` would do the same.
        if channels > 2 {
            let zero_offset = frame_offset + 2 * sample_bytes;
            raw[zero_offset..frame_offset + frame_bytes].fill(0);
        }
    }
    Ok(())
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn sanitize(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn float_capture_selects_requested_channel() {
        let left = 0.25f32;
        let right = -0.5f32;
        let mut raw = Vec::new();
        raw.extend_from_slice(&left.to_le_bytes());
        raw.extend_from_slice(&right.to_le_bytes());
        let mut output = [0.0f32; 1];
        capture_to_mono(&raw, 1, 2, SampleFormat::FloatLe, 0, &mut output).expect("capture");
        assert_eq!(output[0], 0.25);
        capture_to_mono(&raw, 1, 2, SampleFormat::FloatLe, 1, &mut output).expect("capture");
        assert_eq!(output[0], -0.5);
    }

    #[test]
    fn s32_and_s16_scaling() {
        let raw_s32 = i32::MAX.to_le_bytes();
        let mut output = [0.0f32; 1];
        capture_to_mono(&raw_s32, 1, 1, SampleFormat::S32Le, 0, &mut output).expect("s32");
        assert!((output[0] - 1.0).abs() < 1.0e-6);

        let raw_s16 = (-16_384i16).to_le_bytes();
        capture_to_mono(&raw_s16, 1, 1, SampleFormat::S16Le, 0, &mut output).expect("s16");
        assert!((output[0] + 0.5).abs() < 1.0e-6);
    }

    #[test]
    fn playback_writes_all_channels_and_clips() {
        let input = [0.5f32, 2.0, -2.0];
        let mut raw = [0u8; 3 * 2 * 4];
        mono_to_playback(&input, &mut raw, 3, 2, SampleFormat::S32Le).expect("playback");
        let first = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
        let second = i32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        assert_eq!(first, second);
        assert!(first > 0);
        let max = i32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
        let min = i32::from_le_bytes([raw[16], raw[17], raw[18], raw[19]]);
        assert_eq!(max, i32::MAX);
        assert_eq!(min, i32::MIN);
    }

    #[test]
    fn non_finite_playback_values_become_silence() {
        let input = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY];
        let mut raw = [0u8; 3 * 2];
        mono_to_playback(&input, &mut raw, 3, 1, SampleFormat::S16Le).expect("playback");
        assert!(raw.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn capture_replaces_non_finite_samples_with_silence() {
        let samples = [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5];
        let mut raw = Vec::new();
        for sample in samples {
            raw.extend_from_slice(&sample.to_le_bytes());
        }
        let mut output = [1.0f32; 4];
        let replaced =
            capture_to_mono(&raw, 4, 1, SampleFormat::FloatLe, 0, &mut output).expect("capture");
        assert_eq!(output, [0.0, 0.0, 0.0, 0.5]);
        assert_eq!(replaced, 3);

        // Only the selected channel is inspected: a non-finite value in the
        // channel that is not read is neither replaced nor counted.
        let mut raw = Vec::new();
        for (left, right) in [
            (f32::NAN, 0.5f32),
            (f32::NAN, 0.25),
            (f32::NAN, -0.5),
            (f32::NAN, 1.0),
        ] {
            raw.extend_from_slice(&left.to_le_bytes());
            raw.extend_from_slice(&right.to_le_bytes());
        }
        let mut output = [1.0f32; 4];
        let replaced =
            capture_to_mono(&raw, 4, 2, SampleFormat::FloatLe, 1, &mut output).expect("capture");
        assert_eq!(output, [0.5, 0.25, -0.5, 1.0]);
        assert_eq!(replaced, 0);
    }

    #[test]
    fn rejects_invalid_channel_and_small_buffers() {
        let mut output = [0.0f32; 1];
        assert_eq!(
            capture_to_mono(&[0u8; 8], 1, 2, SampleFormat::FloatLe, 2, &mut output),
            Err(ConvertError::InvalidChannel)
        );
        assert_eq!(
            mono_to_playback(&[0.0], &mut [0u8; 2], 1, 2, SampleFormat::FloatLe),
            Err(ConvertError::BufferTooSmall)
        );
    }

    #[test]
    fn capture_reads_each_frame_of_the_requested_channel() {
        let mut output = [0.0f32; 3];

        let float_frames = [(0.1f32, -0.1f32), (0.2, -0.2), (0.3, -0.3)];
        let mut raw = Vec::new();
        for (left, right) in float_frames {
            raw.extend_from_slice(&left.to_le_bytes());
            raw.extend_from_slice(&right.to_le_bytes());
        }
        capture_to_mono(&raw, 3, 2, SampleFormat::FloatLe, 1, &mut output).expect("float ch1");
        assert_eq!(output, [-0.1, -0.2, -0.3]);
        capture_to_mono(&raw, 3, 2, SampleFormat::FloatLe, 0, &mut output).expect("float ch0");
        assert_eq!(output, [0.1, 0.2, 0.3]);

        let s32_frames = [(0i32, 1i32 << 30), (0, -(1i32 << 30)), (0, 1i32 << 29)];
        let mut raw = Vec::new();
        for (left, right) in s32_frames {
            raw.extend_from_slice(&left.to_le_bytes());
            raw.extend_from_slice(&right.to_le_bytes());
        }
        capture_to_mono(&raw, 3, 2, SampleFormat::S32Le, 1, &mut output).expect("s32 ch1");
        assert_eq!(output, [0.5, -0.5, 0.25]);
        capture_to_mono(&raw, 3, 2, SampleFormat::S32Le, 0, &mut output).expect("s32 ch0");
        assert_eq!(output, [0.0, 0.0, 0.0]);

        let s16_frames = [(0i16, 16_384i16), (0, -16_384), (0, 8_192)];
        let mut raw = Vec::new();
        for (left, right) in s16_frames {
            raw.extend_from_slice(&left.to_le_bytes());
            raw.extend_from_slice(&right.to_le_bytes());
        }
        capture_to_mono(&raw, 3, 2, SampleFormat::S16Le, 1, &mut output).expect("s16 ch1");
        assert_eq!(output, [0.5, -0.5, 0.25]);
        capture_to_mono(&raw, 3, 2, SampleFormat::S16Le, 0, &mut output).expect("s16 ch0");
        assert_eq!(output, [0.0, 0.0, 0.0]);
    }

    #[test]
    fn capture_rejects_a_raw_buffer_one_byte_short() {
        for format in [
            SampleFormat::FloatLe,
            SampleFormat::S32Le,
            SampleFormat::S16Le,
        ] {
            let width = format.bytes_per_sample();
            let short = vec![0u8; 3 * 2 * width - 1];
            let exact = vec![0u8; 3 * 2 * width];
            let mut output = [0.0f32; 3];
            assert_eq!(
                capture_to_mono(&short, 3, 2, format, 0, &mut output),
                Err(ConvertError::BufferTooSmall),
                "{format:?}"
            );
            assert_eq!(
                capture_to_mono(&exact, 3, 2, format, 1, &mut output),
                Ok(0),
                "{format:?}"
            );
            let four_frames = vec![0u8; 4 * 2 * width];
            let mut too_small = [0.0f32; 3];
            assert_eq!(
                capture_to_mono(&four_frames, 4, 2, format, 0, &mut too_small),
                Err(ConvertError::BufferTooSmall),
                "{format:?}, frames=4 with a 3-sample output"
            );
        }
    }

    #[test]
    fn playback_scales_each_frame_to_every_channel() {
        let input = [0.5f32, -0.25, 0.0];

        let mut raw = vec![0u8; 3 * 2 * 2];
        mono_to_playback(&input, &mut raw, 3, 2, SampleFormat::S16Le).expect("s16");
        let expected = [16_383i16, -8_191, 0];
        for (frame, value) in expected.iter().enumerate() {
            for channel in 0..2 {
                let offset = frame * 4 + channel * 2;
                let actual = i16::from_le_bytes([raw[offset], raw[offset + 1]]);
                assert_eq!(actual, *value, "s16 frame {frame} channel {channel}");
            }
        }

        let mut raw = vec![0u8; 3 * 2 * 4];
        mono_to_playback(&input, &mut raw, 3, 2, SampleFormat::S32Le).expect("s32");
        let expected = [1_073_741_824i32, -536_870_912, 0];
        for (frame, value) in expected.iter().enumerate() {
            for channel in 0..2 {
                let offset = frame * 8 + channel * 4;
                let actual = i32::from_le_bytes([
                    raw[offset],
                    raw[offset + 1],
                    raw[offset + 2],
                    raw[offset + 3],
                ]);
                assert_eq!(actual, *value, "s32 frame {frame} channel {channel}");
            }
        }

        let mut raw = vec![0u8; 3 * 2 * 4];
        mono_to_playback(&input, &mut raw, 3, 2, SampleFormat::FloatLe).expect("float");
        for (frame, value) in input.iter().enumerate() {
            for channel in 0..2 {
                let offset = frame * 8 + channel * 4;
                let actual = f32::from_le_bytes([
                    raw[offset],
                    raw[offset + 1],
                    raw[offset + 2],
                    raw[offset + 3],
                ]);
                assert_eq!(
                    actual.to_le_bytes(),
                    value.to_le_bytes(),
                    "float frame {frame} channel {channel}"
                );
            }
        }
    }

    #[test]
    fn playback_rejects_a_raw_buffer_one_byte_short() {
        let input = [0.5f32, -0.25, 0.0];
        for format in [
            SampleFormat::FloatLe,
            SampleFormat::S32Le,
            SampleFormat::S16Le,
        ] {
            let width = format.bytes_per_sample();
            let mut exact = vec![0u8; 3 * 2 * width];
            let mut short = vec![0u8; 3 * 2 * width - 1];
            assert_eq!(
                mono_to_playback(&input, &mut short, 3, 2, format),
                Err(ConvertError::BufferTooSmall),
                "{format:?}"
            );
            assert_eq!(
                mono_to_playback(&input, &mut exact, 3, 2, format),
                Ok(()),
                "{format:?}"
            );
        }
    }

    fn encoded_probe_sample(sample: f32, format: SampleFormat) -> Vec<u8> {
        let sample = if sample.is_finite() {
            sample.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        match format {
            SampleFormat::FloatLe => sample.to_le_bytes().to_vec(),
            SampleFormat::S32Le => ((sample * 2_147_483_647.0) as i32).to_le_bytes().to_vec(),
            SampleFormat::S16Le => ((sample * 32_767.0) as i16).to_le_bytes().to_vec(),
        }
    }

    #[test]
    fn probe_writes_channel_two_and_clears_the_outputs_after_it() {
        let input = [0.25f32, -0.5, 0.0, 0.125];
        let probe = [0.5f32, f32::NAN, 2.0, -2.0];
        for format in [
            SampleFormat::FloatLe,
            SampleFormat::S32Le,
            SampleFormat::S16Le,
        ] {
            for channels in [2u32, 4] {
                let sample_bytes = format.bytes_per_sample();
                let frame_bytes = channels as usize * sample_bytes;
                let mut raw = vec![0xaau8; 4 * frame_bytes];
                mono_to_playback(&input, &mut raw, 4, channels, format).expect("baseline");
                let before = raw.clone();
                write_probe_playback(&probe, &mut raw, 4, channels, format).expect("probe");
                for (frame, probe_sample) in probe.iter().copied().enumerate() {
                    let frame_offset = frame * frame_bytes;
                    assert_eq!(
                        &raw[frame_offset..frame_offset + sample_bytes],
                        &before[frame_offset..frame_offset + sample_bytes],
                        "{format:?} {channels} channels: frame {frame} channel 0 changed"
                    );
                    assert_eq!(
                        &raw[frame_offset + sample_bytes..frame_offset + 2 * sample_bytes],
                        encoded_probe_sample(probe_sample, format).as_slice(),
                        "{format:?} {channels} channels: frame {frame} channel 1"
                    );
                    for channel in 2..channels as usize {
                        let offset = frame_offset + channel * sample_bytes;
                        assert!(
                            raw[offset..offset + sample_bytes].iter().all(|byte| *byte == 0),
                            "{format:?} {channels} channels: frame {frame} channel {channel} is not zero"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn probe_rejects_fewer_than_two_channels_and_small_buffers_without_writing() {
        let probe = [0.5f32, -0.5];
        let mut one_channel = vec![0x5au8; 2 * 2 * 4];
        let before = one_channel.clone();
        assert_eq!(
            write_probe_playback(&probe, &mut one_channel, 2, 1, SampleFormat::FloatLe),
            Err(ConvertError::InvalidChannel)
        );
        assert_eq!(one_channel, before);

        let mut short_raw = vec![0x5au8; 2 * 2 * 4 - 1];
        let before = short_raw.clone();
        assert_eq!(
            write_probe_playback(&probe, &mut short_raw, 2, 2, SampleFormat::FloatLe),
            Err(ConvertError::BufferTooSmall)
        );
        assert_eq!(short_raw, before);

        let mut complete_raw = vec![0x5au8; 2 * 2 * 4];
        let before = complete_raw.clone();
        assert_eq!(
            write_probe_playback(&[], &mut complete_raw, 1, 2, SampleFormat::FloatLe),
            Err(ConvertError::BufferTooSmall)
        );
        assert_eq!(complete_raw, before);
    }
}
