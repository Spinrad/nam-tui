//! Sample format conversion between ALSA PCM buffers and mono `f32` NAM
//! buffers.  Conversion is scalar and predictable; it is not the DSP hot spot.

use crate::alsa::pcm::SampleFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConvertError {
    BufferTooSmall,
    InvalidChannel,
    InvalidFrameCount,
}

pub fn capture_to_mono(
    raw: &[u8],
    frames: u32,
    channels: u32,
    format: SampleFormat,
    channel: u32,
    output: &mut [f32],
) -> Result<(), ConvertError> {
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

    for (frame, output_sample) in output.iter_mut().take(frames as usize).enumerate() {
        let offset = frame * frame_bytes + channel as usize * sample_bytes;
        let value = match format {
            SampleFormat::FloatLe => {
                let bytes = &raw[offset..offset + 4];
                f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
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
    Ok(())
}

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
}
