//! WAV reading and writing for the offline render mode.
//!
//! The live session takes its samples from ALSA; this module is the only WAV
//! code in the repository and it is never called from the audio path.  The
//! reader accepts the formats the host uses (PCM 16/24/32 and float 32,
//! including `WAVE_FORMAT_EXTENSIBLE`) and uses the same symmetric scale as
//! `src/audio/convert.rs`.  The writer produces mono float32 and replaces the
//! target through a temporary file in the same directory.

use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The selected channel of a WAV file and the information the renderer needs.
#[derive(Debug, Clone, PartialEq)]
pub struct WavData {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u16,
}

#[derive(Debug)]
pub struct WavError {
    path: PathBuf,
    kind: WavErrorKind,
}

#[derive(Debug)]
enum WavErrorKind {
    NotRegularFile,
    NotRiffWave,
    BigEndian,
    MissingFmt,
    MissingData,
    UnsupportedFormat {
        tag: u16,
        bits: u16,
    },
    Truncated {
        chunk: String,
        declared: usize,
        available: usize,
    },
    PartialFrames,
    NoSamples,
    NonFiniteSample {
        frame: usize,
        channel: u32,
    },
    MissingChannel {
        channel: u32,
        count: u16,
    },
    BlockAlign {
        block_align: u16,
        channels: u16,
        bits: u16,
        expected: usize,
    },
    Read {
        error: io::Error,
    },
    Write {
        error: io::Error,
    },
}

impl WavError {
    fn new(path: &Path, kind: WavErrorKind) -> Self {
        Self {
            path: path.to_path_buf(),
            kind,
        }
    }
}

impl fmt::Display for WavError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.path.display();
        match &self.kind {
            WavErrorKind::NotRegularFile => write!(f, "{path}: not a regular file"),
            WavErrorKind::NotRiffWave => write!(f, "{path}: not a RIFF/WAVE file"),
            WavErrorKind::BigEndian => {
                write!(f, "{path}: big-endian WAV files (RIFX) are not supported")
            }
            WavErrorKind::MissingFmt => write!(f, "{path}: no fmt chunk"),
            WavErrorKind::MissingData => write!(f, "{path}: no data chunk"),
            WavErrorKind::UnsupportedFormat { tag, bits } => write!(
                f,
                "{path}: unsupported WAV format {tag} with {bits} bits (supported: 16, 24 and 32-bit PCM, 32-bit float)"
            ),
            WavErrorKind::Truncated {
                chunk,
                declared,
                available,
            } => write!(
                f,
                "{path}: truncated: the {chunk} chunk declares {declared} bytes, {available} are present"
            ),
            WavErrorKind::PartialFrames => {
                write!(f, "{path}: the data chunk does not hold a whole number of frames")
            }
            WavErrorKind::NoSamples => write!(f, "{path}: no samples"),
            WavErrorKind::NonFiniteSample { frame, channel } => write!(
                f,
                "{path}: sample {frame} of channel {channel} is not a finite number"
            ),
            WavErrorKind::MissingChannel { channel, count } => write!(
                f,
                "input channel {channel} does not exist in {path}, which has {count} channel(s)"
            ),
            WavErrorKind::BlockAlign {
                block_align,
                channels,
                bits,
                expected,
            } => write!(
                f,
                "{path}: the fmt chunk declares {block_align} bytes per frame; {channels} channel(s) of {bits} bits need {expected}"
            ),
            WavErrorKind::Read { error } => write!(f, "{path}: cannot read: {error}"),
            WavErrorKind::Write { error } => write!(f, "{path}: cannot write: {error}"),
        }
    }
}

impl std::error::Error for WavError {}

/// Reads the selected channel of a WAV file as `f32` at its native rate.
pub fn read_wav(path: &Path, channel: u32) -> Result<WavData, WavError> {
    let metadata = std::fs::metadata(path)
        .map_err(|error| WavError::new(path, WavErrorKind::Read { error }))?;
    if !metadata.is_file() {
        return Err(WavError::new(path, WavErrorKind::NotRegularFile));
    }
    let data =
        std::fs::read(path).map_err(|error| WavError::new(path, WavErrorKind::Read { error }))?;
    parse_wav(path, &data, channel)
}

struct Fmt {
    format: u16,
    channels: u16,
    sample_rate: u32,
    bits: u16,
}

/// The same, from the bytes of the file; `path` only names it in errors.
pub(crate) fn parse_wav(path: &Path, data: &[u8], channel: u32) -> Result<WavData, WavError> {
    if data.len() >= 4 && &data[0..4] == b"RIFX" {
        return Err(WavError::new(path, WavErrorKind::BigEndian));
    }
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return Err(WavError::new(path, WavErrorKind::NotRiffWave));
    }
    let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let riff_end = 8usize
        .checked_add(riff_size)
        .ok_or_else(|| WavError::new(path, WavErrorKind::NotRiffWave))?;
    if riff_end > data.len() {
        return Err(WavError::new(
            path,
            WavErrorKind::Truncated {
                chunk: "RIFF".to_string(),
                declared: riff_end,
                available: data.len(),
            },
        ));
    }
    if riff_end < 12 {
        return Err(WavError::new(path, WavErrorKind::NotRiffWave));
    }

    let mut fmt: Option<Fmt> = None;
    let mut data_chunk: Option<(usize, usize)> = None;
    let mut pos = 12usize;
    while riff_end - pos >= 8 {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes([data[pos + 4], data[pos + 5], data[pos + 6], data[pos + 7]])
            as usize;
        let payload = pos + 8;
        let available = riff_end - payload;
        if size > available {
            return Err(WavError::new(
                path,
                WavErrorKind::Truncated {
                    chunk: chunk_label(id),
                    declared: size,
                    available,
                },
            ));
        }
        let payload_end = payload + size;
        if id == b"fmt " {
            fmt = Some(parse_fmt(path, &data[payload..payload_end])?);
        } else if id == b"data" && data_chunk.is_none() {
            data_chunk = Some((payload, size));
        }
        let padded = payload_end + (size & 1);
        pos = padded.min(riff_end);
    }

    let fmt = fmt.ok_or_else(|| WavError::new(path, WavErrorKind::MissingFmt))?;
    let (data_start, data_size) =
        data_chunk.ok_or_else(|| WavError::new(path, WavErrorKind::MissingData))?;
    if channel >= u32::from(fmt.channels) {
        return Err(WavError::new(
            path,
            WavErrorKind::MissingChannel {
                channel,
                count: fmt.channels,
            },
        ));
    }
    if data_size == 0 {
        return Err(WavError::new(path, WavErrorKind::NoSamples));
    }
    let bytes_per_sample = usize::from(fmt.bits / 8);
    let frame_size = usize::from(fmt.channels) * bytes_per_sample;
    if data_size % frame_size != 0 {
        return Err(WavError::new(path, WavErrorKind::PartialFrames));
    }
    let frames = data_size / frame_size;
    let mut samples = Vec::with_capacity(frames);
    let channel_offset = channel as usize * bytes_per_sample;
    for frame in 0..frames {
        let offset = data_start + frame * frame_size + channel_offset;
        let value = match (fmt.format, fmt.bits) {
            (1, 16) => {
                let raw = i16::from_le_bytes([data[offset], data[offset + 1]]);
                f32::from(raw) / 32_768.0
            }
            (1, 24) => {
                let raw = i32::from_le_bytes([0, data[offset], data[offset + 1], data[offset + 2]]);
                (raw >> 8) as f32 / 8_388_608.0
            }
            (1, 32) => {
                let raw = i32::from_le_bytes([
                    data[offset],
                    data[offset + 1],
                    data[offset + 2],
                    data[offset + 3],
                ]);
                raw as f32 / 2_147_483_648.0
            }
            (3, 32) => {
                let raw = f32::from_le_bytes([
                    data[offset],
                    data[offset + 1],
                    data[offset + 2],
                    data[offset + 3],
                ]);
                if !raw.is_finite() {
                    return Err(WavError::new(
                        path,
                        WavErrorKind::NonFiniteSample { frame, channel },
                    ));
                }
                raw
            }
            _ => {
                return Err(WavError::new(
                    path,
                    WavErrorKind::UnsupportedFormat {
                        tag: fmt.format,
                        bits: fmt.bits,
                    },
                ))
            }
        };
        samples.push(value);
    }
    Ok(WavData {
        samples,
        sample_rate: fmt.sample_rate,
        channels: fmt.channels,
    })
}

fn chunk_label(id: &[u8]) -> String {
    String::from_utf8_lossy(id).trim_end().to_string()
}

fn parse_fmt(path: &Path, bytes: &[u8]) -> Result<Fmt, WavError> {
    if bytes.len() < 16 {
        return Err(WavError::new(
            path,
            WavErrorKind::Truncated {
                chunk: "fmt".to_string(),
                declared: 16,
                available: bytes.len(),
            },
        ));
    }
    let raw_tag = u16::from_le_bytes([bytes[0], bytes[1]]);
    let channels = u16::from_le_bytes([bytes[2], bytes[3]]);
    let sample_rate = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    let block_align = u16::from_le_bytes([bytes[12], bytes[13]]);
    let bits = u16::from_le_bytes([bytes[14], bytes[15]]);
    let format = if raw_tag == 0xFFFE {
        if bytes.len() < 40 {
            return Err(WavError::new(
                path,
                WavErrorKind::Truncated {
                    chunk: "fmt".to_string(),
                    declared: 40,
                    available: bytes.len(),
                },
            ));
        }
        let cb_size = u16::from_le_bytes([bytes[16], bytes[17]]);
        if cb_size < 22 || 18 + usize::from(cb_size) > bytes.len() {
            return Err(WavError::new(
                path,
                WavErrorKind::UnsupportedFormat { tag: raw_tag, bits },
            ));
        }
        let valid_bits = u16::from_le_bytes([bytes[18], bytes[19]]);
        let guid_tail = &bytes[28..40];
        if guid_tail
            != [
                0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
            ]
        {
            return Err(WavError::new(
                path,
                WavErrorKind::UnsupportedFormat { tag: raw_tag, bits },
            ));
        }
        let subformat = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]);
        if subformat != 1 && subformat != 3 {
            return Err(WavError::new(
                path,
                WavErrorKind::UnsupportedFormat {
                    tag: subformat as u16,
                    bits,
                },
            ));
        }
        if valid_bits != bits {
            return Err(WavError::new(
                path,
                WavErrorKind::UnsupportedFormat {
                    tag: subformat as u16,
                    bits: valid_bits,
                },
            ));
        }
        subformat as u16
    } else {
        raw_tag
    };
    if !matches!((format, bits), (1, 16) | (1, 24) | (1, 32) | (3, 32)) {
        return Err(WavError::new(
            path,
            WavErrorKind::UnsupportedFormat { tag: format, bits },
        ));
    }
    let expected = usize::from(channels) * usize::from(bits / 8);
    if usize::from(block_align) != expected {
        return Err(WavError::new(
            path,
            WavErrorKind::BlockAlign {
                block_align,
                channels,
                bits,
                expected,
            },
        ));
    }
    Ok(Fmt {
        format,
        channels,
        sample_rate,
        bits,
    })
}

static TEMP_FILE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Builds the hidden temporary name next to the target; renaming within one
/// directory keeps the write working across filesystems.
fn temporary_path(target: &Path, process: u32, sequence: u64) -> Option<PathBuf> {
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let file_name = target.file_name()?;
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(file_name);
    temp_name.push(format!(".{process}-{sequence}.tmp"));
    Some(parent.join(temp_name))
}

/// Writes a mono IEEE float32 WAV through a temporary file in the target
/// directory, then renames it into place.
pub fn write_float32_mono(path: &Path, samples: &[f32], sample_rate: u32) -> Result<(), WavError> {
    let write_error = |error: io::Error| WavError::new(path, WavErrorKind::Write { error });
    let invalid = || write_error(io::Error::from(io::ErrorKind::InvalidInput));
    let data_size = samples
        .len()
        .checked_mul(4)
        .and_then(|size| u32::try_from(size).ok())
        .ok_or_else(invalid)?;
    let riff_size = 36u32.checked_add(data_size).ok_or_else(invalid)?;
    let byte_rate = sample_rate.checked_mul(4).ok_or_else(invalid)?;
    let mut out = Vec::with_capacity(44 + data_size as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&3u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&4u16.to_le_bytes());
    out.extend_from_slice(&32u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_size.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }

    let sequence = TEMP_FILE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = temporary_path(path, std::process::id(), sequence).ok_or_else(invalid)?;
    let written = (|| -> io::Result<()> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(&out)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, path)
    })();
    if let Err(error) = written {
        let _ = std::fs::remove_file(&temp);
        return Err(write_error(error));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::alsa::pcm::SampleFormat;
    use crate::audio::convert::capture_to_mono;

    fn wav_path() -> &'static Path {
        Path::new("/tmp/ww1-test.wav")
    }

    fn chunk(id: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + payload.len() + (payload.len() & 1));
        out.extend_from_slice(id);
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(payload);
        if payload.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn riff_body(body: &[u8]) -> Vec<u8> {
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(body);
        out
    }

    fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
        let mut body = b"WAVE".to_vec();
        for chunk in chunks {
            body.extend_from_slice(chunk);
        }
        let mut out = b"RIFF".to_vec();
        out.extend_from_slice(&((body.len()) as u32).to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    fn fmt_payload(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        let block_align = channels.wrapping_mul(bits / 8);
        let byte_rate = rate.wrapping_mul(block_align as u32);
        let mut payload = Vec::with_capacity(16);
        payload.extend_from_slice(&tag.to_le_bytes());
        payload.extend_from_slice(&channels.to_le_bytes());
        payload.extend_from_slice(&rate.to_le_bytes());
        payload.extend_from_slice(&byte_rate.to_le_bytes());
        payload.extend_from_slice(&block_align.to_le_bytes());
        payload.extend_from_slice(&bits.to_le_bytes());
        payload
    }

    fn fmt_chunk(tag: u16, channels: u16, rate: u32, bits: u16) -> Vec<u8> {
        chunk(b"fmt ", &fmt_payload(tag, channels, rate, bits))
    }

    fn fmt_extensible_chunk(
        subformat: u16,
        channels: u16,
        rate: u32,
        bits: u16,
        valid_bits: u16,
    ) -> Vec<u8> {
        let mut payload = fmt_payload(0xFFFE, channels, rate, bits);
        payload.extend_from_slice(&22u16.to_le_bytes());
        payload.extend_from_slice(&valid_bits.to_le_bytes());
        payload.extend_from_slice(&0u32.to_le_bytes());
        payload.extend_from_slice(&(subformat as u32).to_le_bytes());
        payload.extend_from_slice(&[
            0x00, 0x00, 0x10, 0x00, 0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71,
        ]);
        chunk(b"fmt ", &payload)
    }

    fn pcm24_bytes(value: i32) -> [u8; 3] {
        let bytes = value.to_le_bytes();
        [bytes[0], bytes[1], bytes[2]]
    }

    fn parse(data: &[u8], channel: u32) -> Result<WavData, String> {
        parse_wav(wav_path(), data, channel).map_err(|error| error.to_string())
    }

    fn temp_directory(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "nam-tui-wav-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&path).expect("create temp directory");
        path
    }

    #[test]
    fn reader_reports_a_missing_file_with_the_cannot_read_form() {
        let root = temp_directory("missing-input");
        let path = root.join("missing.wav");
        let error = read_wav(&path, 0).expect_err("missing file");
        assert_eq!(
            error.to_string(),
            format!(
                "{}: cannot read: No such file or directory (os error 2)",
                path.display()
            )
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn refuses_a_path_that_is_not_a_regular_file_before_reading() {
        let root = temp_directory("not-regular");
        let mut paths = Vec::new();
        if Path::new("/dev/null").exists() {
            paths.push(PathBuf::from("/dev/null"));
        }
        if Path::new("/dev/zero").exists() {
            paths.push(PathBuf::from("/dev/zero"));
        } else {
            let fifo = root.join("input.fifo");
            let status = std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .expect("run mkfifo");
            assert!(status.success(), "mkfifo failed: {status}");
            paths.push(fifo);
        }
        for path in &paths {
            let error = read_wav(path, 0).expect_err("not a regular file");
            assert_eq!(
                error.to_string(),
                format!("{}: not a regular file", path.display())
            );
        }
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn refuses_a_fmt_chunk_whose_block_align_does_not_match_the_format() {
        let root = temp_directory("block-align");
        let path = root.join("malformed.wav");
        for mut fmt in [
            fmt_chunk(1, 1, 48_000, 24),
            fmt_extensible_chunk(1, 1, 48_000, 24, 24),
        ] {
            fmt[20..22].copy_from_slice(&4u16.to_le_bytes());
            let bytes = riff(&[fmt, chunk(b"data", &[0u8; 12])]);
            std::fs::write(&path, &bytes).expect("write malformed wav");
            let error = read_wav(&path, 0).expect_err("malformed block_align");
            assert_eq!(
                error.to_string(),
                format!(
                    "{}: the fmt chunk declares 4 bytes per frame; 1 channel(s) of 24 bits need 3",
                    path.display()
                )
            );
        }
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn reads_pcm16_with_the_capture_scale() {
        let values = [-32768i16, -16384, -1, 0, 1, 16384, 32767];
        let mut data = Vec::new();
        for value in values {
            data.extend_from_slice(&value.to_le_bytes());
        }
        let bytes = riff(&[fmt_chunk(1, 1, 48_000, 16), chunk(b"data", &data)]);
        let parsed = parse(&bytes, 0).expect("pcm16");
        assert_eq!(parsed.sample_rate, 48_000);
        assert_eq!(parsed.channels, 1);
        let expected = [
            -1.0f32,
            -0.5,
            -1.0 / 32_768.0,
            0.0,
            1.0 / 32_768.0,
            0.5,
            32_767.0 / 32_768.0,
        ];
        assert_eq!(parsed.samples, expected);
    }

    #[test]
    fn reads_pcm24_with_the_symmetric_scale() {
        let values = [-8_388_608i32, -4_194_304, -1, 0, 1, 4_194_304, 8_388_607];
        let mut data = Vec::new();
        for value in values {
            data.extend_from_slice(&pcm24_bytes(value));
        }
        let bytes = riff(&[fmt_chunk(1, 1, 48_000, 24), chunk(b"data", &data)]);
        let parsed = parse(&bytes, 0).expect("pcm24");
        assert_eq!(
            parsed.samples,
            [
                -1.0f32,
                -0.5,
                -1.0 / 8_388_608.0,
                0.0,
                1.0 / 8_388_608.0,
                0.5,
                8_388_607.0 / 8_388_608.0,
            ]
        );
    }

    #[test]
    fn reads_pcm32_with_the_capture_scale() {
        let values = [i32::MIN, -1_073_741_824, -1, 0, 1, 1_073_741_824, i32::MAX];
        let mut data = Vec::new();
        for value in values {
            data.extend_from_slice(&value.to_le_bytes());
        }
        let bytes = riff(&[fmt_chunk(1, 1, 48_000, 32), chunk(b"data", &data)]);
        let parsed = parse(&bytes, 0).expect("pcm32");
        assert_eq!(
            parsed.samples,
            [
                -1.0f32,
                -0.5,
                -1.0 / 2_147_483_648.0,
                0.0,
                1.0 / 2_147_483_648.0,
                0.5,
                2_147_483_647.0 / 2_147_483_648.0,
            ]
        );
    }

    #[test]
    fn reads_float32() {
        let values = [-0.75f32, 0.0, 0.25, 1.0];
        let mut data = Vec::new();
        for value in values {
            data.extend_from_slice(&value.to_le_bytes());
        }
        let bytes = riff(&[fmt_chunk(3, 1, 44_100, 32), chunk(b"data", &data)]);
        let parsed = parse(&bytes, 0).expect("float32");
        assert_eq!(parsed.samples, values);
        assert_eq!(parsed.sample_rate, 44_100);
    }

    #[test]
    fn reads_extensible_pcm_and_float_when_valid_bits_match() {
        let pcm_bytes = pcm24_bytes(-4_194_304)
            .into_iter()
            .chain(pcm24_bytes(4_194_304))
            .collect::<Vec<_>>();
        let pcm = riff(&[
            fmt_extensible_chunk(1, 1, 48_000, 24, 24),
            chunk(b"data", &pcm_bytes),
        ]);
        assert_eq!(parse(&pcm, 0).expect("extensible pcm").samples, [-0.5, 0.5]);

        let float_bytes: Vec<u8> = [0.25f32, -0.5]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let float = riff(&[
            fmt_extensible_chunk(3, 1, 48_000, 32, 32),
            chunk(b"data", &float_bytes),
        ]);
        assert_eq!(
            parse(&float, 0).expect("extensible float").samples,
            [0.25, -0.5]
        );
    }

    #[test]
    fn selects_one_channel_among_several() {
        let frames = [(0.25f32, -0.25f32, 0.75f32), (-0.5, 0.5, -0.75)];
        let mut data = Vec::new();
        for frame in frames {
            for value in [frame.0, frame.1, frame.2] {
                data.extend_from_slice(&value.to_le_bytes());
            }
        }
        let bytes = riff(&[fmt_chunk(3, 3, 48_000, 32), chunk(b"data", &data)]);
        assert_eq!(parse(&bytes, 0).expect("channel 0").samples, [0.25, -0.5]);
        assert_eq!(parse(&bytes, 1).expect("channel 1").samples, [-0.25, 0.5]);
        assert_eq!(parse(&bytes, 2).expect("channel 2").samples, [0.75, -0.75]);
    }

    #[test]
    fn skips_unknown_chunks_respects_odd_padding_and_accepts_any_order() {
        let data: Vec<u8> = [0.5f32, -0.5]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let bytes = riff(&[
            chunk(b"LIST", b"abc"),
            chunk(b"JUNK", b"12345"),
            chunk(b"data", &data),
            fmt_chunk(3, 1, 48_000, 32),
        ]);
        assert_eq!(parse(&bytes, 0).expect("reordered").samples, [0.5, -0.5]);
    }

    #[test]
    fn reader_bits_match_capture_conversion_for_s16_and_s32() {
        let pcm16_values: Vec<i16> = (-32_768..=32_767).step_by(97).collect();
        let mut raw16 = Vec::new();
        for value in &pcm16_values {
            raw16.extend_from_slice(&value.to_le_bytes());
        }
        let bytes16 = riff(&[fmt_chunk(1, 1, 48_000, 16), chunk(b"data", &raw16)]);
        let wav16 = parse(&bytes16, 0).expect("pcm16 bits");
        let mut converted16 = vec![0.0f32; pcm16_values.len()];
        capture_to_mono(
            &raw16,
            pcm16_values.len() as u32,
            1,
            SampleFormat::S16Le,
            0,
            &mut converted16,
        )
        .expect("capture s16");
        for (index, (wav, capture)) in wav16.samples.iter().zip(&converted16).enumerate() {
            assert_eq!(
                wav.to_bits(),
                capture.to_bits(),
                "pcm16 index {index}: {wav:?} != {capture:?}"
            );
        }

        let pcm32_values = [
            i32::MIN,
            i32::MIN + 1,
            -1_234_567_891,
            -1,
            0,
            1,
            1_234_567_891,
            i32::MAX - 1,
            i32::MAX,
        ];
        let mut raw32 = Vec::new();
        for value in pcm32_values {
            raw32.extend_from_slice(&value.to_le_bytes());
        }
        let bytes32 = riff(&[fmt_chunk(1, 1, 48_000, 32), chunk(b"data", &raw32)]);
        let wav32 = parse(&bytes32, 0).expect("pcm32 bits");
        let mut converted32 = vec![0.0f32; pcm32_values.len()];
        capture_to_mono(
            &raw32,
            pcm32_values.len() as u32,
            1,
            SampleFormat::S32Le,
            0,
            &mut converted32,
        )
        .expect("capture s32");
        for (index, (wav, capture)) in wav32.samples.iter().zip(&converted32).enumerate() {
            assert_eq!(
                wav.to_bits(),
                capture.to_bits(),
                "pcm32 index {index}: {wav:?} != {capture:?}"
            );
        }
    }

    #[test]
    fn rejects_a_file_that_is_not_riff_wave() {
        let error = parse(b"this is not a wave file", 0).expect_err("not a wave");
        assert_eq!(error, "/tmp/ww1-test.wav: not a RIFF/WAVE file");
        let error = parse(b"RIFF", 0).expect_err("short");
        assert_eq!(error, "/tmp/ww1-test.wav: not a RIFF/WAVE file");
        let mut wrong_wave = riff(&[
            fmt_chunk(3, 1, 48_000, 32),
            chunk(b"data", &0.25f32.to_le_bytes()),
        ]);
        wrong_wave[8..12].copy_from_slice(b"AVI ");
        assert_eq!(
            parse(&wrong_wave, 0).expect_err("wrong form type"),
            "/tmp/ww1-test.wav: not a RIFF/WAVE file"
        );
    }

    #[test]
    fn accepts_a_twelve_byte_riff_container_before_looking_for_a_fmt_chunk() {
        let bytes = riff(&[]);
        assert_eq!(bytes.len(), 12);
        assert_eq!(
            parse(&bytes, 0).expect_err("empty container"),
            "/tmp/ww1-test.wav: no fmt chunk"
        );
    }

    #[test]
    fn rejects_a_fmt_chunk_shorter_than_sixteen_bytes() {
        let bytes = riff(&[chunk(b"fmt ", &[0u8; 10]), chunk(b"data", &[0, 0])]);
        assert_eq!(
            parse(&bytes, 0).expect_err("short fmt"),
            "/tmp/ww1-test.wav: truncated: the fmt chunk declares 16 bytes, 10 are present"
        );
    }

    #[test]
    fn rejects_extensible_fmt_chunks_with_an_invalid_layout() {
        let mut short_payload = fmt_payload(0xFFFE, 1, 48_000, 16);
        short_payload.extend_from_slice(&22u16.to_le_bytes());
        let short = chunk(b"fmt ", &short_payload);
        assert_eq!(
            parse(&riff(&[short]), 0).expect_err("short extensible"),
            "/tmp/ww1-test.wav: truncated: the fmt chunk declares 40 bytes, 18 are present"
        );

        let mut small_cb = fmt_extensible_chunk(1, 1, 48_000, 16, 16);
        small_cb[8 + 16..8 + 18].copy_from_slice(&10u16.to_le_bytes());
        assert_eq!(
            parse(&riff(&[small_cb]), 0).expect_err("cb size too small"),
            "/tmp/ww1-test.wav: unsupported WAV format 65534 with 16 bits (supported: 16, 24 and 32-bit PCM, 32-bit float)"
        );

        let mut large_cb = fmt_extensible_chunk(1, 1, 48_000, 16, 16);
        large_cb[8 + 16..8 + 18].copy_from_slice(&30u16.to_le_bytes());
        assert_eq!(
            parse(&riff(&[large_cb]), 0).expect_err("cb size past chunk"),
            "/tmp/ww1-test.wav: unsupported WAV format 65534 with 16 bits (supported: 16, 24 and 32-bit PCM, 32-bit float)"
        );

        let mut bad_guid = fmt_extensible_chunk(1, 1, 48_000, 16, 16);
        bad_guid[8 + 28] = 1;
        assert_eq!(
            parse(&riff(&[bad_guid]), 0).expect_err("bad guid"),
            "/tmp/ww1-test.wav: unsupported WAV format 65534 with 16 bits (supported: 16, 24 and 32-bit PCM, 32-bit float)"
        );

        let bad_subformat = fmt_extensible_chunk(6, 1, 48_000, 16, 16);
        assert_eq!(
            parse(&riff(&[bad_subformat]), 0).expect_err("bad subformat"),
            "/tmp/ww1-test.wav: unsupported WAV format 6 with 16 bits (supported: 16, 24 and 32-bit PCM, 32-bit float)"
        );

        let short_valid_bits = fmt_extensible_chunk(1, 1, 48_000, 24, 20);
        assert_eq!(
            parse(&riff(&[short_valid_bits]), 0).expect_err("valid bits mismatch"),
            "/tmp/ww1-test.wav: unsupported WAV format 1 with 20 bits (supported: 16, 24 and 32-bit PCM, 32-bit float)"
        );
    }

    #[test]
    fn rejects_rifx() {
        let mut bytes = riff(&[fmt_chunk(1, 1, 48_000, 16), chunk(b"data", &[0, 0])]);
        bytes[0..4].copy_from_slice(b"RIFX");
        let error = parse(&bytes, 0).expect_err("rifx");
        assert_eq!(
            error,
            "/tmp/ww1-test.wav: big-endian WAV files (RIFX) are not supported"
        );
    }

    #[test]
    fn rejects_missing_fmt_and_data() {
        let no_fmt = riff(&[chunk(b"data", &[0, 0])]);
        assert_eq!(
            parse(&no_fmt, 0).expect_err("no fmt"),
            "/tmp/ww1-test.wav: no fmt chunk"
        );
        let no_data = riff(&[fmt_chunk(1, 1, 48_000, 16)]);
        assert_eq!(
            parse(&no_data, 0).expect_err("no data"),
            "/tmp/ww1-test.wav: no data chunk"
        );
    }

    #[test]
    fn duplicate_data_chunks_keep_the_first_one() {
        let bytes = riff(&[
            fmt_chunk(3, 1, 48_000, 32),
            chunk(b"data", &0.25f32.to_le_bytes()),
            chunk(b"data", &(-0.25f32).to_le_bytes()),
        ]);
        assert_eq!(parse(&bytes, 0).expect("duplicate data").samples, [0.25]);
    }

    #[test]
    fn rejects_unsupported_formats() {
        let mut data = vec![0u8; 2];
        let error = parse(
            &riff(&[fmt_chunk(1, 1, 48_000, 8), chunk(b"data", &data)]),
            0,
        )
        .expect_err("8 bit");
        assert_eq!(
            error,
            "/tmp/ww1-test.wav: unsupported WAV format 1 with 8 bits (supported: 16, 24 and 32-bit PCM, 32-bit float)"
        );
        data = vec![0u8; 8];
        let error = parse(
            &riff(&[fmt_chunk(3, 1, 48_000, 64), chunk(b"data", &data)]),
            0,
        )
        .expect_err("float64");
        assert_eq!(
            error,
            "/tmp/ww1-test.wav: unsupported WAV format 3 with 64 bits (supported: 16, 24 and 32-bit PCM, 32-bit float)"
        );
    }

    #[test]
    fn rejects_a_truncated_chunk_with_the_exact_counts() {
        let mut body = fmt_chunk(3, 1, 48_000, 32);
        body.extend_from_slice(b"data");
        body.extend_from_slice(&100u32.to_le_bytes());
        body.extend_from_slice(&[0, 0, 0, 0]);
        let bytes = riff_body(&body);
        let error = parse(&bytes, 0).expect_err("truncated data");
        assert_eq!(
            error,
            "/tmp/ww1-test.wav: truncated: the data chunk declares 100 bytes, 4 are present"
        );
    }

    #[test]
    fn rejects_a_truncated_file_before_the_chunks() {
        let mut bytes = riff(&[fmt_chunk(3, 1, 48_000, 32), chunk(b"data", &[0; 4])]);
        bytes.truncate(bytes.len() - 2);
        let error = parse(&bytes, 0).expect_err("truncated file");
        let expected = format!(
            "/tmp/ww1-test.wav: truncated: the RIFF chunk declares {} bytes, {} are present",
            bytes.len() + 2,
            bytes.len()
        );
        assert_eq!(error, expected);
    }

    #[test]
    fn rejects_data_that_is_not_a_whole_number_of_frames() {
        let bytes = riff(&[
            fmt_chunk(1, 2, 48_000, 16),
            chunk(b"data", &[0, 0, 0, 0, 0, 0]),
        ]);
        let error = parse(&bytes, 0).expect_err("partial frame");
        assert_eq!(
            error,
            "/tmp/ww1-test.wav: the data chunk does not hold a whole number of frames"
        );
    }

    #[test]
    fn rejects_empty_data() {
        let bytes = riff(&[fmt_chunk(1, 1, 48_000, 16), chunk(b"data", &[])]);
        assert_eq!(
            parse(&bytes, 0).expect_err("empty data"),
            "/tmp/ww1-test.wav: no samples"
        );
    }

    #[test]
    fn rejects_non_finite_samples_in_the_selected_channel() {
        let data: Vec<u8> = [0.0f32, f32::NAN, 0.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let bytes = riff(&[fmt_chunk(3, 1, 48_000, 32), chunk(b"data", &data)]);
        assert_eq!(
            parse(&bytes, 0).expect_err("nan"),
            "/tmp/ww1-test.wav: sample 1 of channel 0 is not a finite number"
        );

        let stereo: Vec<u8> = [0.5f32, f32::INFINITY, 0.25, 0.0]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let bytes = riff(&[fmt_chunk(3, 2, 48_000, 32), chunk(b"data", &stereo)]);
        assert_eq!(
            parse(&bytes, 1).expect_err("inf channel 1"),
            "/tmp/ww1-test.wav: sample 0 of channel 1 is not a finite number"
        );
        assert_eq!(
            parse(&bytes, 0).expect("unselected channel").samples,
            [0.5, 0.25]
        );
    }

    #[test]
    fn rejects_a_missing_input_channel() {
        let data: Vec<u8> = [0.5f32, -0.5]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect();
        let bytes = riff(&[fmt_chunk(3, 2, 48_000, 32), chunk(b"data", &data)]);
        assert_eq!(
            parse(&bytes, 2).expect_err("channel 2"),
            "input channel 2 does not exist in /tmp/ww1-test.wav, which has 2 channel(s)"
        );
    }

    #[test]
    fn writer_round_trips_float32_mono_to_the_bit() {
        let root = temp_directory("roundtrip");
        let path = root.join("out.wav");
        let samples = [
            -0.0f32,
            0.0,
            0.25,
            -0.75,
            1.0,
            -1.0,
            1.0e-30,
            f32::MIN_POSITIVE,
        ];
        write_float32_mono(&path, &samples, 48_000).expect("write");
        let read = read_wav(&path, 0).expect("read");
        assert_eq!(read.sample_rate, 48_000);
        assert_eq!(read.channels, 1);
        assert_eq!(read.samples.len(), samples.len());
        for (index, (actual, expected)) in read.samples.iter().zip(&samples).enumerate() {
            assert_eq!(actual.to_bits(), expected.to_bits(), "sample {index}");
        }
        let bytes = std::fs::read(&path).expect("bytes");
        assert_eq!(&bytes[0..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(u16::from_le_bytes([bytes[20], bytes[21]]), 3);
        assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 1);
        assert_eq!(
            u32::from_le_bytes([bytes[24], bytes[25], bytes[26], bytes[27]]),
            48_000
        );
        assert_eq!(u16::from_le_bytes([bytes[34], bytes[35]]), 32);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn writer_reports_cannot_write_with_the_target_path() {
        let root = temp_directory("write-error");
        let path = root.join("missing").join("out.wav");
        let error = write_float32_mono(&path, &[0.0], 48_000).expect_err("missing dir");
        assert_eq!(
            error.to_string(),
            format!(
                "{}: cannot write: No such file or directory (os error 2)",
                path.display()
            )
        );
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn temporary_path_keeps_the_hidden_name_next_to_the_target() {
        assert_eq!(
            temporary_path(Path::new("/a/b/out.wav"), 7, 3),
            Some(PathBuf::from("/a/b/.out.wav.7-3.tmp"))
        );
        assert_eq!(
            temporary_path(Path::new("out.wav"), 7, 3),
            Some(PathBuf::from("./.out.wav.7-3.tmp"))
        );
        assert_eq!(temporary_path(Path::new("/"), 7, 3), None);
    }

    #[test]
    fn writer_leaves_only_the_target_in_the_directory() {
        let root = temp_directory("writer-cleanup");
        let path = root.join("out.wav");
        write_float32_mono(&path, &[0.25], 48_000).expect("write");
        assert_eq!(directory_entries(&root), vec!["out.wav"]);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    #[test]
    fn writer_removes_the_temporary_file_when_the_rename_fails() {
        let root = temp_directory("rename-failure");
        let path = root.join("out.wav");
        std::fs::create_dir(&path).expect("target directory");
        let error =
            write_float32_mono(&path, &[0.25], 48_000).expect_err("rename over a directory");
        let prefix = format!("{}: cannot write: ", path.display());
        assert!(
            error.to_string().starts_with(&prefix),
            "unexpected error: {error}"
        );
        assert_eq!(directory_entries(&root), vec!["out.wav"]);
        std::fs::remove_dir_all(root).expect("cleanup");
    }

    fn directory_entries(path: &Path) -> Vec<String> {
        let mut entries: Vec<String> = std::fs::read_dir(path)
            .expect("read directory")
            .map(|entry| {
                entry
                    .expect("directory entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        entries.sort();
        entries
    }
}
