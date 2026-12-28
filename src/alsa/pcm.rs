//! Direct `hw:` PCM access through libasound.
//!
//! Two ways to move a block, both in not-blocking mode with ALSA poll
//! descriptors used for waiting: RW (`snd_pcm_readi`/`snd_pcm_writei`), and
//! MMAP (`snd_pcm_mmap_begin`/`snd_pcm_mmap_commit`), where nam-tui copies the
//! block in the card's ring itself.  Everything else is the same for both.

use std::ffi::CString;
use std::fmt;

use alsa_sys::*;
use serde::{Deserialize, Serialize};

use super::error_text;
use crate::error::AppError;
use crate::telemetry::FormatCode;

const SND_PCM_NONBLOCK: std::os::raw::c_int = 0x0001;
const MAX_POLL_FDS: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stream {
    Capture,
    Playback,
}

impl Stream {
    fn alsa(self) -> snd_pcm_stream_t {
        match self {
            Self::Capture => SND_PCM_STREAM_CAPTURE,
            Self::Playback => SND_PCM_STREAM_PLAYBACK,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[expect(
    clippy::enum_variant_names,
    reason = "the Le suffix names the ALSA little-endian byte order of each format"
)]
pub enum SampleFormat {
    FloatLe,
    S32Le,
    S16Le,
}

impl SampleFormat {
    pub fn alsa(self) -> snd_pcm_format_t {
        match self {
            Self::FloatLe => SND_PCM_FORMAT_FLOAT_LE,
            Self::S32Le => SND_PCM_FORMAT_S32_LE,
            Self::S16Le => SND_PCM_FORMAT_S16_LE,
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn bytes_per_sample(self) -> usize {
        match self {
            Self::FloatLe | Self::S32Le => 4,
            Self::S16Le => 2,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::FloatLe => "FLOAT_LE",
            Self::S32Le => "S32_LE",
            Self::S16Le => "S16_LE",
        }
    }

    pub fn code(self) -> FormatCode {
        match self {
            Self::FloatLe => FormatCode::FloatLe,
            Self::S32Le => FormatCode::S32Le,
            Self::S16Le => FormatCode::S16Le,
        }
    }

    fn from_alsa(format: snd_pcm_format_t) -> Option<Self> {
        match format {
            SND_PCM_FORMAT_FLOAT_LE => Some(Self::FloatLe),
            SND_PCM_FORMAT_S32_LE => Some(Self::S32Le),
            SND_PCM_FORMAT_S16_LE => Some(Self::S16Le),
            _ => None,
        }
    }
}

/// How blocks go to and from the card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transfer {
    Mmap,
    /// Any other name too: settings from a later version still load.
    #[default]
    #[serde(other)]
    Rw,
}

impl Transfer {
    pub fn label(self) -> &'static str {
        match self {
            Self::Rw => "RW",
            Self::Mmap => "MMAP",
        }
    }

    /// The name used on the command line and in the settings.
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "rw" => Some(Self::Rw),
            "mmap" => Some(Self::Mmap),
            _ => None,
        }
    }

    fn access(self) -> snd_pcm_access_t {
        match self {
            Self::Rw => SND_PCM_ACCESS_RW_INTERLEAVED,
            Self::Mmap => SND_PCM_ACCESS_MMAP_INTERLEAVED,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PcmError {
    pub operation: &'static str,
    pub code: i32,
}

impl PcmError {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn new(operation: &'static str, code: i32) -> Self {
        Self { operation, code }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_again(&self) -> bool {
        self.code == -libc::EAGAIN
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_xrun(&self) -> bool {
        self.code == -libc::EPIPE
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_suspended(&self) -> bool {
        self.code == -libc::ESTRPIPE
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn is_disconnected(&self) -> bool {
        self.code == -libc::ENODEV
    }
}

impl fmt::Display for PcmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{}: {} (code {})",
            self.operation,
            error_text(self.code),
            self.code
        )
    }
}

impl std::error::Error for PcmError {}

impl From<PcmError> for AppError {
    fn from(error: PcmError) -> Self {
        AppError::alsa(error.operation, error.code, error_text(error.code))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub rate: u32,
    pub period: u32,
    pub buffer: u32,
    pub input_channel: u32,
    pub min_capture_channels: u32,
    pub max_period: u32,
    /// MMAP falls back on RW when the card refuses it.
    pub transfer: Transfer,
}

#[derive(Clone, Copy, Debug)]
pub struct StreamConfig {
    pub rate: u32,
    pub channels: u32,
    pub format: SampleFormat,
    pub period: u32,
    pub buffer: u32,
    pub periods: u32,
    pub transfer: Transfer,
}

impl StreamConfig {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn frame_bytes(&self) -> usize {
        self.channels as usize * self.format.bytes_per_sample()
    }
}

/// A part of the card's ring, between `snd_pcm_mmap_begin` and its commit.
struct MmapRegion {
    start: *mut u8,
    offset: snd_pcm_uframes_t,
    frames: u32,
}

struct HwParams(*mut snd_pcm_hw_params_t);

impl HwParams {
    fn new() -> Result<Self, PcmError> {
        let mut pointer: *mut snd_pcm_hw_params_t = std::ptr::null_mut();
        // SAFETY: the output pointer is a local null-initialized variable; the return value is checked and the pointer is owned by its RAII guard.
        let result = unsafe { snd_pcm_hw_params_malloc(&mut pointer) };
        if result < 0 {
            return Err(PcmError::new("hardware parameter allocation", result));
        }
        Ok(Self(pointer))
    }

    fn as_ptr(&self) -> *mut snd_pcm_hw_params_t {
        self.0
    }
}

impl Drop for HwParams {
    fn drop(&mut self) {
        // SAFETY: the guard owns the non-null ALSA object and is being dropped exactly once; no later use is possible.
        unsafe {
            snd_pcm_hw_params_free(self.0);
        }
    }
}

struct SwParams(*mut snd_pcm_sw_params_t);

impl SwParams {
    fn new() -> Result<Self, PcmError> {
        let mut pointer: *mut snd_pcm_sw_params_t = std::ptr::null_mut();
        // SAFETY: the output pointer is a local null-initialized variable; the return value is checked and the pointer is owned by its RAII guard.
        let result = unsafe { snd_pcm_sw_params_malloc(&mut pointer) };
        if result < 0 {
            return Err(PcmError::new("software parameter allocation", result));
        }
        Ok(Self(pointer))
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn as_ptr(&self) -> *mut snd_pcm_sw_params_t {
        self.0
    }
}

impl Drop for SwParams {
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn drop(&mut self) {
        // SAFETY: the guard owns the non-null ALSA object and is being dropped exactly once; no later use is possible.
        unsafe {
            snd_pcm_sw_params_free(self.0);
        }
    }
}

/// # Safety invariants
///
/// `handle` is non-null, opened by `Pcm::open_hw`, owned exclusively by this
/// value and closed only by `Drop`. Functions taking `&mut self` run on the
/// calling thread, and buffer lengths are checked against the negotiated
/// frames/channels/format before being passed to ALSA.
pub struct Pcm {
    handle: *mut snd_pcm_t,
    name: String,
    stream: Stream,
    config: StreamConfig,
    sw_params: SwParams,
}

impl Pcm {
    pub fn open_hw(name: &str, stream: Stream, request: &Request) -> Result<Self, PcmError> {
        // The software-parameter struct is allocated once here, off the audio
        // loop; the recovery path only refills it.
        let sw_params = SwParams::new()?;
        let c_name = CString::new(name).map_err(|_| PcmError::new("device name", -libc::EINVAL))?;
        let mut handle: *mut snd_pcm_t = std::ptr::null_mut();
        // SAFETY: `c_name` is a live CString for the call, `handle` is a local null pointer, and the returned handle is stored only on success; no handle exists before the call.
        let result = unsafe {
            snd_pcm_open(
                &mut handle,
                c_name.as_ptr(),
                stream.alsa(),
                SND_PCM_NONBLOCK,
            )
        };
        if result < 0 {
            return Err(PcmError::new("opening PCM", result));
        }

        let mut pcm = Self {
            handle,
            name: name.to_string(),
            stream,
            config: StreamConfig {
                rate: request.rate,
                channels: 0,
                format: SampleFormat::FloatLe,
                period: request.period,
                buffer: request.buffer,
                periods: 0,
                transfer: Transfer::Rw,
            },
            sw_params,
        };

        let config = with_rw_fallback(request.transfer, |transfer| {
            pcm.negotiate(request, transfer)
        })?;
        pcm.config = config;
        pcm.setup_software_params()?;
        Ok(pcm)
    }

    fn negotiate(
        &mut self,
        request: &Request,
        transfer: Transfer,
    ) -> Result<StreamConfig, PcmError> {
        let channel_candidates = self.channel_candidates(request)?;
        let formats = [
            SampleFormat::FloatLe,
            SampleFormat::S32Le,
            SampleFormat::S16Le,
        ];
        let mut last_error: Option<PcmError> = None;

        for format in formats {
            for &channels in &channel_candidates {
                match self.try_configuration(format, channels, transfer, request) {
                    Ok(config) => return Ok(config),
                    Err(error) => last_error = keep_error(last_error, error),
                }
            }
        }

        Err(last_error.unwrap_or_else(|| PcmError::new("parameter negotiation", -libc::EINVAL)))
    }

    fn channel_candidates(&self, request: &Request) -> Result<Vec<u32>, PcmError> {
        let params = HwParams::new()?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_any).
            unsafe { snd_pcm_hw_params_any(self.handle, params.as_ptr()) },
            "reading PCM capabilities",
        )?;
        let mut maximum = 0u32;
        // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_get_channels_max).
        let query = unsafe { snd_pcm_hw_params_get_channels_max(params.as_ptr(), &mut maximum) };
        let maximum = queried_maximum(query, maximum);
        channel_candidates_for(
            self.stream,
            request.input_channel,
            request.min_capture_channels,
            maximum,
        )
    }

    fn try_configuration(
        &mut self,
        format: SampleFormat,
        channels: u32,
        transfer: Transfer,
        request: &Request,
    ) -> Result<StreamConfig, PcmError> {
        let params = HwParams::new()?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_any).
            unsafe { snd_pcm_hw_params_any(self.handle, params.as_ptr()) },
            "hardware parameter initialization",
        )?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_set_access).
            unsafe {
                snd_pcm_hw_params_set_access(self.handle, params.as_ptr(), transfer.access())
            },
            "interleaved access selection",
        )?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_set_format).
            unsafe { snd_pcm_hw_params_set_format(self.handle, params.as_ptr(), format.alsa()) },
            "sample format selection",
        )?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_set_channels).
            unsafe { snd_pcm_hw_params_set_channels(self.handle, params.as_ptr(), channels) },
            "channel count selection",
        )?;

        let mut rate = request.rate;
        let mut rate_dir = 0;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_set_rate_near).
            unsafe {
                snd_pcm_hw_params_set_rate_near(
                    self.handle,
                    params.as_ptr(),
                    &mut rate,
                    &mut rate_dir,
                )
            },
            "sample-rate negotiation",
        )?;
        if rate != request.rate {
            return Err(PcmError::new("sample rate", -libc::EINVAL));
        }

        let mut period = request.period as snd_pcm_uframes_t;
        let mut period_dir = 0;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_set_period_size_near).
            unsafe {
                snd_pcm_hw_params_set_period_size_near(
                    self.handle,
                    params.as_ptr(),
                    &mut period,
                    &mut period_dir,
                )
            },
            "period-size negotiation",
        )?;
        // Not all drivers expose this constraint; the validated buffer must
        // still be an integer multiple of the period.
        // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_set_period_size_integer).
        let _ = unsafe { snd_pcm_hw_params_set_period_size_integer(self.handle, params.as_ptr()) };

        let mut buffer = snd_pcm_uframes_t::from(request.buffer);
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_set_buffer_size_near).
            unsafe {
                snd_pcm_hw_params_set_buffer_size_near(self.handle, params.as_ptr(), &mut buffer)
            },
            "buffer-size negotiation",
        )?;

        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params).
            unsafe { snd_pcm_hw_params(self.handle, params.as_ptr()) },
            "applying hardware parameters",
        )?;

        let mut actual_format = 0;
        let mut actual_channels = 0;
        let mut actual_rate = 0;
        let mut actual_period: snd_pcm_uframes_t = 0;
        let mut actual_buffer: snd_pcm_uframes_t = 0;
        let mut actual_periods = 0u32;
        let mut dir = 0;

        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_get_format).
            unsafe { snd_pcm_hw_params_get_format(params.as_ptr(), &mut actual_format) },
            "reading negotiated format",
        )?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_get_channels).
            unsafe { snd_pcm_hw_params_get_channels(params.as_ptr(), &mut actual_channels) },
            "reading negotiated channels",
        )?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_get_rate).
            unsafe { snd_pcm_hw_params_get_rate(params.as_ptr(), &mut actual_rate, &mut dir) },
            "reading negotiated rate",
        )?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_get_period_size).
            unsafe {
                snd_pcm_hw_params_get_period_size(params.as_ptr(), &mut actual_period, &mut dir)
            },
            "reading negotiated period",
        )?;
        check(
            // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_get_buffer_size).
            unsafe { snd_pcm_hw_params_get_buffer_size(params.as_ptr(), &mut actual_buffer) },
            "reading negotiated buffer",
        )?;
        // SAFETY: `params` is the live HwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_hw_params_get_periods).
        let periods_result = unsafe {
            snd_pcm_hw_params_get_periods(params.as_ptr(), &mut actual_periods, &mut dir)
        };

        if actual_rate != request.rate
            || SampleFormat::from_alsa(actual_format) != Some(format)
            || actual_channels != channels
        {
            return Err(PcmError::new(
                "unexpected negotiated configuration",
                -libc::EINVAL,
            ));
        }
        if actual_period < 8 || actual_period > u64::from(request.max_period) as snd_pcm_uframes_t {
            return Err(PcmError::new(
                "negotiated period out of range",
                -libc::EINVAL,
            ));
        }
        if actual_buffer < actual_period.saturating_mul(2) {
            return Err(PcmError::new(
                "negotiated buffer too small (minimum two periods)",
                -libc::EINVAL,
            ));
        }
        if !actual_buffer.is_multiple_of(actual_period) {
            return Err(PcmError::new(
                "buffer is not a multiple of the period",
                -libc::EINVAL,
            ));
        }
        let periods = if periods_result >= 0 && actual_periods > 0 {
            actual_periods
        } else {
            (actual_buffer / actual_period) as u32
        };

        Ok(StreamConfig {
            rate: actual_rate,
            channels: actual_channels,
            format,
            period: actual_period as u32,
            buffer: actual_buffer as u32,
            periods,
            transfer,
        })
    }

    fn setup_software_params(&mut self) -> Result<(), PcmError> {
        let params = &self.sw_params;
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_current).
            unsafe { snd_pcm_sw_params_current(self.handle, params.as_ptr()) },
            "reading software parameters",
        )?;

        // Manual start is used so capture and playback begin together. A
        // threshold above the ring size prevents any write-triggered
        // auto-start, including priming a full two-period queue.
        let start_threshold = (self.config.buffer as snd_pcm_uframes_t).saturating_add(1);
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_set_start_threshold).
            unsafe {
                snd_pcm_sw_params_set_start_threshold(self.handle, params.as_ptr(), start_threshold)
            },
            "start threshold",
        )?;
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_set_stop_threshold).
            unsafe {
                snd_pcm_sw_params_set_stop_threshold(
                    self.handle,
                    params.as_ptr(),
                    self.config.buffer as snd_pcm_uframes_t,
                )
            },
            "stop threshold",
        )?;
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_set_avail_min).
            unsafe {
                snd_pcm_sw_params_set_avail_min(
                    self.handle,
                    params.as_ptr(),
                    self.config.period as snd_pcm_uframes_t,
                )
            },
            "availability threshold",
        )?;
        if self.stream == Stream::Playback {
            check(
                // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_set_silence_threshold).
                unsafe { snd_pcm_sw_params_set_silence_threshold(self.handle, params.as_ptr(), 0) },
                "silence threshold",
            )?;
            check(
                // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_set_silence_size).
                unsafe { snd_pcm_sw_params_set_silence_size(self.handle, params.as_ptr(), 0) },
                "silence size",
            )?;
        }
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params).
            unsafe { snd_pcm_sw_params(self.handle, params.as_ptr()) },
            "applying software parameters",
        )?;
        Ok(())
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn config(&self) -> StreamConfig {
        self.config
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn frame_bytes(&self) -> usize {
        self.config.frame_bytes()
    }

    /// Updates `avail_min` and `start_threshold` after both streams have been
    /// negotiated.  `block` may be smaller than the stream's native period.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn update_sw_params(
        &mut self,
        avail_min: u32,
        start_threshold: u32,
    ) -> Result<(), PcmError> {
        // `snd_pcm_sw_params_current` fills the owned struct with the current
        // parameters on every call, so it survives a recovery unchanged.
        let params = &self.sw_params;
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_current).
            unsafe { snd_pcm_sw_params_current(self.handle, params.as_ptr()) },
            "reading software parameters",
        )?;
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_set_avail_min).
            unsafe {
                snd_pcm_sw_params_set_avail_min(
                    self.handle,
                    params.as_ptr(),
                    avail_min as snd_pcm_uframes_t,
                )
            },
            "availability threshold",
        )?;
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params_set_start_threshold).
            unsafe {
                snd_pcm_sw_params_set_start_threshold(
                    self.handle,
                    params.as_ptr(),
                    start_threshold as snd_pcm_uframes_t,
                )
            },
            "start threshold",
        )?;
        check(
            // SAFETY: `params` is the live SwParams guard and `self.handle` follows the Pcm invariant; output values are local and the return is checked (snd_pcm_sw_params).
            unsafe { snd_pcm_sw_params(self.handle, params.as_ptr()) },
            "applying software parameters",
        )?;
        Ok(())
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn prepare(&mut self) -> Result<(), PcmError> {
        // SAFETY: `self.handle` follows the Pcm invariant and remains alive for `snd_pcm_prepare`; the return value is checked.
        check(unsafe { snd_pcm_prepare(self.handle) }, "preparing PCM")
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn start(&mut self) -> Result<(), PcmError> {
        // SAFETY: `self.handle` follows the Pcm invariant and remains alive for `snd_pcm_start`; the return value is checked.
        check(unsafe { snd_pcm_start(self.handle) }, "starting PCM")
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn drop_stream(&mut self) -> Result<(), PcmError> {
        // SAFETY: `self.handle` follows the Pcm invariant and remains alive for `snd_pcm_drop`; the return value is checked.
        check(unsafe { snd_pcm_drop(self.handle) }, "dropping PCM")
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn avail_update(&self) -> Result<u32, PcmError> {
        // SAFETY: `self.handle` follows the Pcm invariant and remains alive for `snd_pcm_avail_update`; the return value is checked.
        let frames = unsafe { snd_pcm_avail_update(self.handle) };
        if frames < 0 {
            return Err(PcmError::new("PCM availability", frames as i32));
        }
        // ALSA reports only an xrun above: after a suspend or an unplug, it
        // would go on giving the last count.
        // SAFETY: `self.handle` follows the Pcm invariant and remains alive for `snd_pcm_state`, which only reads it.
        let state = unsafe { snd_pcm_state(self.handle) };
        match lost_stream(state) {
            Some(code) => Err(PcmError::new("PCM state", code)),
            None => Ok(frames as u32),
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn avail_delay(&self) -> Result<(u32, i32), PcmError> {
        let mut available: snd_pcm_sframes_t = 0;
        let mut delay: snd_pcm_sframes_t = 0;
        // SAFETY: `self.handle` follows the Pcm invariant and remains alive for `snd_pcm_avail_delay`; the return value is checked.
        let result = unsafe { snd_pcm_avail_delay(self.handle, &mut available, &mut delay) };
        if result < 0 {
            return Err(PcmError::new("PCM availability and delay", result));
        }
        let available = available.clamp(0, i64::from(u32::MAX)) as u32;
        let delay = delay.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        Ok((available, delay))
    }

    /// Waits for an event and decodes it through ALSA's own revents function.
    ///
    /// A timeout or EINTR returns `Ok(false)`; the caller must re-check
    /// availability and the engine quit flag.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn wait(&self, timeout_ms: i32) -> Result<bool, PcmError> {
        // SAFETY: the count is read for `self.handle` under the Pcm invariant and is checked against `MAX_POLL_FDS` before any array is used.
        let descriptor_count = unsafe { snd_pcm_poll_descriptors_count(self.handle) };
        if descriptor_count <= 0 || descriptor_count as usize > MAX_POLL_FDS {
            // SAFETY: `self.handle` follows the Pcm invariant and remains alive for `snd_pcm_wait`; the return value is checked.
            let result = unsafe { snd_pcm_wait(self.handle, timeout_ms) };
            if result < 0 {
                return Err(PcmError::new("waiting for PCM", result));
            }
            return Ok(result > 0);
        }

        // SAFETY: the pointer comes from the fixed `descriptors` array and `filled` was checked against its length.
        let mut descriptors: [libc::pollfd; MAX_POLL_FDS] = unsafe { std::mem::zeroed() };
        // SAFETY: `descriptors` has `MAX_POLL_FDS` elements, and the count was checked to fit in that array.
        let filled = unsafe {
            snd_pcm_poll_descriptors(
                self.handle,
                descriptors.as_mut_ptr(),
                descriptor_count as u32,
            )
        };
        if filled <= 0 {
            // SAFETY: `self.handle` follows the Pcm invariant and remains alive for `snd_pcm_wait`; the return value is checked.
            let result = unsafe { snd_pcm_wait(self.handle, timeout_ms) };
            if result < 0 {
                return Err(PcmError::new("waiting for PCM", result));
            }
            return Ok(result > 0);
        }

        let poll_result =
            // SAFETY: the pointer comes from the fixed `descriptors` array and `filled` was checked against its length.
            unsafe { libc::poll(descriptors.as_mut_ptr(), filled as libc::nfds_t, timeout_ms) };
        if poll_result < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::EINTR) {
                return Ok(false);
            }
            return Err(PcmError::new("poll PCM", errno_from_io(&error)));
        }
        if poll_result == 0 {
            return Ok(false);
        }

        let mut revents: std::os::raw::c_ushort = 0;
        // SAFETY: `descriptors` holds `filled` initialized entries from `snd_pcm_poll_descriptors`, and `revents` is a local output.
        let decode = unsafe {
            snd_pcm_poll_descriptors_revents(
                self.handle,
                descriptors.as_mut_ptr(),
                filled as u32,
                &mut revents,
            )
        };
        if decode < 0 {
            return Err(PcmError::new("decoding PCM poll events", decode));
        }
        Ok(revents != 0)
    }

    /// Reads up to `frames` frames, the way the stream was opened.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn read(&mut self, buffer: &mut [u8], frames: u32) -> Result<u32, PcmError> {
        match self.config.transfer {
            Transfer::Rw => self.readi(buffer, frames),
            Transfer::Mmap => self.mmap_read(buffer, frames),
        }
    }

    /// Writes up to `frames` frames, the way the stream was opened.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn write(&mut self, buffer: &[u8], frames: u32) -> Result<u32, PcmError> {
        match self.config.transfer {
            Transfer::Rw => self.writei(buffer, frames),
            Transfer::Mmap => self.mmap_write(buffer, frames),
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mmap_read(&mut self, buffer: &mut [u8], frames: u32) -> Result<u32, PcmError> {
        if buffer.len() < frames as usize * self.frame_bytes() {
            return Err(PcmError::new("capture buffer", -libc::EINVAL));
        }
        let region = self.mmap_begin(frames)?;
        let bytes = region.frames as usize * self.frame_bytes();
        // SAFETY: `region` holds `bytes` bytes that the card has filled and leaves alone until the commit below; `mmap_begin` never returns more than `frames`, and `buffer` was checked against them. The ring and a Rust buffer never overlap.
        unsafe { std::ptr::copy_nonoverlapping(region.start, buffer.as_mut_ptr(), bytes) };
        self.mmap_commit(&region)
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mmap_write(&mut self, buffer: &[u8], frames: u32) -> Result<u32, PcmError> {
        if buffer.len() < frames as usize * self.frame_bytes() {
            return Err(PcmError::new("playback buffer", -libc::EINVAL));
        }
        let region = self.mmap_begin(frames)?;
        let bytes = region.frames as usize * self.frame_bytes();
        // SAFETY: `region` holds `bytes` bytes that the card has played and leaves alone until the commit below; `mmap_begin` never returns more than `frames`, and `buffer` was checked against them. The ring and a Rust buffer never overlap.
        unsafe { std::ptr::copy_nonoverlapping(buffer.as_ptr(), region.start, bytes) };
        self.mmap_commit(&region)
    }

    /// The next part of the ring to read or to fill: at most `frames` frames,
    /// fewer when the ring holds fewer or at its end.
    ///
    /// `snd_pcm_mmap_readi` and `snd_pcm_mmap_writei` would do all this, but
    /// they start with a system call each time, which is what MMAP is there to
    /// avoid.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mmap_begin(&mut self, frames: u32) -> Result<MmapRegion, PcmError> {
        // ALSA asks for this before each access; it also reports an xrun.
        if self.avail_update()? == 0 {
            return Err(PcmError::new("mapped PCM", -libc::EAGAIN));
        }
        let mut areas: *const snd_pcm_channel_area_t = std::ptr::null();
        let mut offset: snd_pcm_uframes_t = 0;
        let mut count = frames as snd_pcm_uframes_t;
        check(
            // SAFETY: the handle follows the Pcm invariant, only a stream opened with MMAP access comes here, and the three outputs are local.
            unsafe { snd_pcm_mmap_begin(self.handle, &mut areas, &mut offset, &mut count) },
            "opening the mapped area",
        )?;
        let frame_bits = self.frame_bytes() * 8;
        // SAFETY: ALSA returned one area per channel, valid until the next hardware configuration; the pointer is checked first.
        let first = unsafe { areas.as_ref() }.filter(|area| {
            !area.addr.is_null() && area.step as usize == frame_bits && area.first % 8 == 0
        });
        let Some(first) = first else {
            return Err(PcmError::new("mapped area layout", -libc::EINVAL));
        };
        if count == 0 {
            return Err(PcmError::new("mapped PCM", -libc::EAGAIN));
        }
        let start = first.first as usize / 8 + offset as usize * self.frame_bytes();
        Ok(MmapRegion {
            // SAFETY: the first channel starts `first` bits into the ring and frames follow each other, so `offset` frames further is still in it.
            start: unsafe { first.addr.cast::<u8>().add(start) },
            offset,
            frames: count as u32,
        })
    }

    /// Hands the region back to the card and returns its length in frames.
    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn mmap_commit(&mut self, region: &MmapRegion) -> Result<u32, PcmError> {
        // SAFETY: the handle follows the Pcm invariant, and the values are those of the `snd_pcm_mmap_begin` just before.
        let result = unsafe {
            snd_pcm_mmap_commit(
                self.handle,
                region.offset,
                region.frames as snd_pcm_uframes_t,
            )
        };
        if result < 0 {
            Err(PcmError::new("closing the mapped area", result as i32))
        } else {
            Ok(result as u32)
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn readi(&mut self, buffer: &mut [u8], frames: u32) -> Result<u32, PcmError> {
        let needed = frames as usize * self.frame_bytes();
        if buffer.len() < needed {
            return Err(PcmError::new("capture buffer", -libc::EINVAL));
        }
        // SAFETY: `buffer` length is checked above against `frames * frame_bytes()`, and the handle follows the Pcm invariant.
        let result = unsafe {
            snd_pcm_readi(
                self.handle,
                buffer.as_mut_ptr().cast(),
                frames as snd_pcm_uframes_t,
            )
        };
        if result < 0 {
            Err(PcmError::new("reading PCM", result as i32))
        } else {
            Ok(result as u32)
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    fn writei(&mut self, buffer: &[u8], frames: u32) -> Result<u32, PcmError> {
        let needed = frames as usize * self.frame_bytes();
        if buffer.len() < needed {
            return Err(PcmError::new("playback buffer", -libc::EINVAL));
        }
        // SAFETY: `buffer` length is checked above against `frames * frame_bytes()`, and the handle follows the Pcm invariant.
        let result = unsafe {
            snd_pcm_writei(
                self.handle,
                buffer.as_ptr().cast(),
                frames as snd_pcm_uframes_t,
            )
        };
        if result < 0 {
            Err(PcmError::new("writing PCM", result as i32))
        } else {
            Ok(result as u32)
        }
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn link_master(master: &mut Pcm, slave: &mut Pcm) -> Result<(), PcmError> {
        check(
            // SAFETY: both PCM handles follow the Pcm invariant and remain alive for the call.
            unsafe { snd_pcm_link(master.handle, slave.handle) },
            "linking capture and playback",
        )
    }

    #[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
    pub fn unlink(&mut self) -> Result<(), PcmError> {
        // SAFETY: `self.handle` follows the Pcm invariant and is alive for the call.
        check(unsafe { snd_pcm_unlink(self.handle) }, "unlinking PCMs")
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        // SAFETY: this is the unique `Drop` of the owning `Pcm`; `handle` is non-null and is not used after `snd_pcm_close`.
        unsafe {
            snd_pcm_close(self.handle);
        }
    }
}

/// The error of a state that a stream does not leave by itself.
fn lost_stream(state: snd_pcm_state_t) -> Option<i32> {
    match state {
        SND_PCM_STATE_SUSPENDED => Some(-libc::ESTRPIPE),
        SND_PCM_STATE_DISCONNECTED => Some(-libc::ENODEV),
        _ => None,
    }
}

/// Tries the wanted transfer, then RW when the card refuses MMAP.  When both
/// fail, the reason is that of RW: MMAP is not what is wrong.
fn with_rw_fallback<T>(
    wanted: Transfer,
    mut negotiate: impl FnMut(Transfer) -> Result<T, PcmError>,
) -> Result<T, PcmError> {
    match negotiate(wanted) {
        Err(error) if wanted == Transfer::Mmap && !error.is_disconnected() => {
            negotiate(Transfer::Rw)
        }
        result => result,
    }
}

fn error_rank(operation: &str) -> u8 {
    match operation {
        "sample format selection" => 0,
        "channel count selection" => 1,
        _ => 2,
    }
}

/// Keeps the error of the attempt that got the furthest.  A card that is gone
/// wins over any refusal: the engine then waits for it.
fn keep_error(kept: Option<PcmError>, candidate: PcmError) -> Option<PcmError> {
    match kept {
        Some(current) if current.is_disconnected() => Some(current),
        _ if candidate.is_disconnected() => Some(candidate),
        Some(current) if error_rank(candidate.operation) <= error_rank(current.operation) => {
            Some(current)
        }
        _ => Some(candidate),
    }
}

fn queried_maximum(query: i32, maximum: u32) -> u32 {
    if query < 0 {
        0
    } else {
        maximum
    }
}

fn channel_candidates_for(
    stream: Stream,
    input_channel: u32,
    min_capture_channels: u32,
    maximum: u32,
) -> Result<Vec<u32>, PcmError> {
    let maximum = if maximum == 0 { 8 } else { maximum }.min(32);
    let mut candidates = Vec::new();
    match stream {
        Stream::Capture => {
            let minimum = input_channel
                .saturating_add(1)
                .max(min_capture_channels)
                .max(1);
            for channels in minimum..=maximum {
                candidates.push(channels);
            }
        }
        Stream::Playback => {
            if maximum >= 2 {
                candidates.push(2);
            }
            if maximum >= 1 {
                candidates.push(1);
            }
            for channels in 3..=maximum {
                candidates.push(channels);
            }
        }
    }
    if candidates.is_empty() {
        return Err(PcmError::new("channel negotiation", -libc::EINVAL));
    }
    Ok(candidates)
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn errno_from_io(error: &std::io::Error) -> i32 {
    -error.raw_os_error().unwrap_or(libc::EIO)
}

#[deny(clippy::disallowed_methods, clippy::disallowed_macros)]
fn check(result: std::os::raw::c_int, operation: &'static str) -> Result<(), PcmError> {
    if result < 0 {
        Err(PcmError::new(operation, result))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_have_expected_sizes_and_codes() {
        assert_eq!(SampleFormat::FloatLe.bytes_per_sample(), 4);
        assert_eq!(SampleFormat::S32Le.bytes_per_sample(), 4);
        assert_eq!(SampleFormat::S16Le.bytes_per_sample(), 2);
        assert_eq!(SampleFormat::FloatLe.code(), FormatCode::FloatLe);
        assert_eq!(SampleFormat::S16Le.code(), FormatCode::S16Le);
    }

    /// Building a `PcmError` on the audio thread (EPIPE, EAGAIN...)
    /// must not allocate; the message is only produced when it is displayed.
    #[test]
    fn pcm_error_new_does_not_allocate() {
        crate::alloc_audit::enter_audio();
        let before = crate::alloc_audit::allocations();
        let error = PcmError::new("reading PCM", -libc::EPIPE);
        let after = crate::alloc_audit::allocations();
        std::hint::black_box(&error);
        crate::alloc_audit::leave_audio();
        assert_eq!(
            after,
            before,
            "PcmError::new allocated {} time(s)",
            after - before
        );
    }

    #[test]
    fn pcm_error_display_keeps_its_format() {
        assert_eq!(
            format!("{}", PcmError::new("reading PCM", -libc::EPIPE)),
            format!(
                "reading PCM: {} (code {})",
                error_text(-libc::EPIPE),
                -libc::EPIPE
            )
        );
    }

    #[test]
    fn disconnect_errno_is_classified() {
        assert!(PcmError::new("test", -libc::ENODEV).is_disconnected());
        assert!(!PcmError::new("test", -libc::EIO).is_disconnected());
    }

    #[test]
    fn io_errno_is_converted_to_alsa_negative_codes() {
        let error = std::io::Error::from_raw_os_error(libc::EAGAIN);
        assert_eq!(errno_from_io(&error), -libc::EAGAIN);
        assert_eq!(
            PcmError::new("test", errno_from_io(&error)).code,
            -libc::EAGAIN
        );
    }

    #[test]
    fn frame_bytes_multiplies_channels_and_sample_size() {
        let config = StreamConfig {
            rate: 48_000,
            channels: 2,
            format: SampleFormat::S32Le,
            period: 128,
            buffer: 256,
            periods: 2,
            transfer: Transfer::Rw,
        };
        assert_eq!(config.frame_bytes(), 8);
    }

    #[test]
    fn alsa_error_predicates_match_negative_errnos() {
        let xrun = PcmError::new("test", -libc::EPIPE);
        assert!(xrun.is_xrun());
        assert!(!xrun.is_again());
        assert!(!xrun.is_suspended());

        let again = PcmError::new("test", -libc::EAGAIN);
        assert!(!again.is_xrun());
        assert!(again.is_again());
        assert!(!again.is_suspended());

        let suspended = PcmError::new("test", -libc::ESTRPIPE);
        assert!(!suspended.is_xrun());
        assert!(!suspended.is_again());
        assert!(suspended.is_suspended());

        for code in [-libc::EIO, -libc::ENODEV] {
            let other = PcmError::new("test", code);
            assert!(!other.is_xrun());
            assert!(!other.is_again());
            assert!(!other.is_suspended());
        }
    }

    fn candidates(
        stream: Stream,
        input_channel: u32,
        min_capture_channels: u32,
        maximum: u32,
    ) -> Vec<u32> {
        channel_candidates_for(stream, input_channel, min_capture_channels, maximum)
            .expect("channel candidates")
    }

    #[test]
    fn channel_candidates_respect_the_minimum_the_maximum_and_the_32_cap() {
        assert_eq!(candidates(Stream::Capture, 0, 0, 4), vec![1, 2, 3, 4]);
        assert_eq!(candidates(Stream::Capture, 0, 2, 4), vec![2, 3, 4]);
        assert_eq!(candidates(Stream::Capture, 2, 1, 4), vec![3, 4]);
        assert_eq!(candidates(Stream::Capture, 0, 1, 4), vec![1, 2, 3, 4]);

        assert_eq!(
            candidates(Stream::Capture, 0, 1, 0),
            (1..=8).collect::<Vec<_>>()
        );
        assert_eq!(
            candidates(Stream::Capture, 0, 1, 64),
            (1..=32).collect::<Vec<_>>()
        );
        let error = channel_candidates_for(Stream::Capture, 4, 1, 4).expect_err("no candidate");
        assert_eq!(error.code, -libc::EINVAL);
        let error = channel_candidates_for(Stream::Capture, 0, 40, 64).expect_err("no candidate");
        assert_eq!(error.code, -libc::EINVAL);

        assert_eq!(candidates(Stream::Playback, 0, 1, 4), vec![2, 1, 3, 4]);
        assert_eq!(candidates(Stream::Playback, 0, 1, 1), vec![1]);
        assert_eq!(
            candidates(Stream::Playback, 0, 1, 0),
            vec![2, 1, 3, 4, 5, 6, 7, 8]
        );
        assert_eq!(
            candidates(Stream::Playback, 0, 1, 64),
            std::iter::once(2)
                .chain(std::iter::once(1))
                .chain(3..=32)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn negotiation_errors_are_ranked_by_operation() {
        assert_eq!(error_rank("sample format selection"), 0);
        assert_eq!(error_rank("channel count selection"), 1);
        assert_eq!(error_rank("applying hardware parameters"), 2);
        assert_eq!(error_rank("sample rate"), 2);
    }

    #[test]
    fn a_deeper_failure_replaces_the_kept_error() {
        let kept = keep_error(None, PcmError::new("sample format selection", -22));
        let kept = keep_error(kept, PcmError::new("applying hardware parameters", -71));
        let kept = keep_error(kept, PcmError::new("sample format selection", -22));
        let error = kept.expect("an error");
        assert_eq!(error.operation, "applying hardware parameters");
        assert_eq!(error.code, -71);
    }

    #[test]
    fn a_channel_failure_yields_to_an_applying_failure() {
        let kept = keep_error(None, PcmError::new("channel count selection", -22));
        let kept = keep_error(kept, PcmError::new("applying hardware parameters", -71));
        let error = kept.expect("an error");
        assert_eq!(error.operation, "applying hardware parameters");
        assert_eq!(error.code, -71);
    }

    #[test]
    fn equal_rank_keeps_the_first_error() {
        let kept = keep_error(None, PcmError::new("applying hardware parameters", -71));
        let kept = keep_error(kept, PcmError::new("sample rate", -22));
        let error = kept.expect("an error");
        assert_eq!(error.operation, "applying hardware parameters");
        assert_eq!(error.code, -71);
    }

    #[test]
    fn only_format_refusals_keep_the_first() {
        let kept = keep_error(None, PcmError::new("sample format selection", -22));
        let kept = keep_error(kept, PcmError::new("sample format selection", -16));
        let error = kept.expect("an error");
        assert_eq!(error.operation, "sample format selection");
        assert_eq!(error.code, -22);
    }

    #[test]
    fn a_disconnected_card_is_not_hidden_by_a_format_refusal() {
        let kept = keep_error(None, PcmError::new("applying hardware parameters", -19));
        let kept = keep_error(kept, PcmError::new("sample format selection", -22));
        let error = kept.expect("an error");
        assert_eq!(error.code, -19);
        assert!(error.is_disconnected());
    }

    #[test]
    fn a_disconnected_card_is_kept_whatever_failed_before_or_after() {
        let kept = keep_error(None, PcmError::new("sample format selection", -22));
        let kept = keep_error(kept, PcmError::new("sample format selection", -19));
        let kept = keep_error(kept, PcmError::new("applying hardware parameters", -22));
        let error = kept.expect("an error");
        assert_eq!(error.code, -19);
        assert_eq!(error.operation, "sample format selection");
    }

    #[test]
    fn channel_candidates_reject_the_maximum_when_the_query_fails() {
        assert_eq!(queried_maximum(-libc::EIO, 12), 0);
        assert_eq!(queried_maximum(0, 12), 12);
        assert_eq!(queried_maximum(0, 0), 0);
    }

    #[test]
    fn a_suspended_or_unplugged_stream_is_an_error() {
        let error = |state| lost_stream(state).map(|code| PcmError::new("PCM state", code));
        assert!(error(SND_PCM_STATE_SUSPENDED).is_some_and(|error| error.is_suspended()));
        assert!(error(SND_PCM_STATE_DISCONNECTED).is_some_and(|error| error.is_disconnected()));
        for state in [
            SND_PCM_STATE_PREPARED,
            SND_PCM_STATE_RUNNING,
            SND_PCM_STATE_XRUN,
        ] {
            assert_eq!(lost_stream(state), None);
        }
    }

    /// What `with_rw_fallback` answers, and what it tried, for a card that
    /// answers `error` to each transfer in turn.
    fn fallback(wanted: Transfer, errors: &[i32]) -> (Result<Transfer, i32>, Vec<Transfer>) {
        let mut tried = Vec::new();
        let result = with_rw_fallback(wanted, |transfer| {
            let error = errors[tried.len()];
            tried.push(transfer);
            if error == 0 {
                Ok(transfer)
            } else {
                Err(PcmError::new("interleaved access selection", error))
            }
        });
        (result.map_err(|error| error.code), tried)
    }

    #[test]
    fn mmap_falls_back_on_rw_and_rw_on_nothing() {
        use Transfer::{Mmap, Rw};
        const REFUSED: i32 = -libc::EINVAL;
        const GONE: i32 = -libc::ENODEV;
        assert_eq!(fallback(Mmap, &[0]), (Ok(Mmap), vec![Mmap]));
        assert_eq!(fallback(Mmap, &[REFUSED, 0]), (Ok(Rw), vec![Mmap, Rw]));
        // A card that is gone is waited for, not asked again.
        assert_eq!(fallback(Mmap, &[GONE]), (Err(GONE), vec![Mmap]));
        let busy = -libc::EBUSY;
        assert_eq!(
            fallback(Mmap, &[REFUSED, busy]),
            (Err(busy), vec![Mmap, Rw])
        );
        assert_eq!(fallback(Rw, &[REFUSED]), (Err(REFUSED), vec![Rw]));
    }

    #[test]
    fn a_transfer_goes_by_the_same_name_everywhere() {
        for (transfer, name, label) in
            [(Transfer::Rw, "rw", "RW"), (Transfer::Mmap, "mmap", "MMAP")]
        {
            assert_eq!(Transfer::from_name(name), Some(transfer));
            assert_eq!(serde_json::to_value(transfer).expect("name"), name);
            let read: Transfer = serde_json::from_value(name.into()).expect("transfer");
            assert_eq!(read, transfer);
            assert_eq!(transfer.label(), label);
        }
        assert_eq!(Transfer::from_name("MMAP"), None);
        let later: Transfer = serde_json::from_value("io_uring".into()).expect("transfer");
        assert_eq!(later, Transfer::Rw);
    }

    /// ALSA's `null` device, which plays nothing and records nothing.
    fn null_pcm(stream: Stream, transfer: Transfer) -> Pcm {
        let request = Request {
            rate: 48_000,
            period: 128,
            buffer: 256,
            input_channel: 0,
            min_capture_channels: 2,
            max_period: 1024,
            transfer,
        };
        Pcm::open_hw("null", stream, &request).expect("open the null device")
    }

    #[test]
    fn mmap_waits_when_the_ring_has_nothing_to_read_or_no_room() {
        let mut capture = null_pcm(Stream::Capture, Transfer::Mmap);
        let mut playback = null_pcm(Stream::Playback, Transfer::Mmap);
        let mut block = vec![0; 256 * capture.frame_bytes()];
        let error = capture.read(&mut block, 256).expect_err("empty ring");
        assert!(error.is_again(), "{error}");
        assert_eq!(playback.write(&block, 256).expect("fill the ring"), 256);
        let error = playback.write(&block, 256).expect_err("full ring");
        assert!(error.is_again(), "{error}");
    }

    #[test]
    fn a_buffer_shorter_than_the_block_is_refused() {
        for transfer in [Transfer::Rw, Transfer::Mmap] {
            let mut capture = null_pcm(Stream::Capture, transfer);
            let mut playback = null_pcm(Stream::Playback, transfer);
            assert_eq!(capture.config().transfer, transfer);
            let mut short = vec![0; 32 * capture.frame_bytes() - 1];
            let error = capture.read(&mut short, 32).expect_err("short read");
            assert_eq!(
                (error.operation, error.code),
                ("capture buffer", -libc::EINVAL)
            );
            let short = vec![0; 32 * playback.frame_bytes() - 1];
            let error = playback.write(&short, 32).expect_err("short write");
            assert_eq!(
                (error.operation, error.code),
                ("playback buffer", -libc::EINVAL)
            );
        }
    }

    #[test]
    fn the_virtual_pcm_negotiates_the_capture_minimum_through_the_query() {
        let request = Request {
            rate: 48_000,
            period: 128,
            buffer: 256,
            input_channel: 0,
            min_capture_channels: 2,
            max_period: 1024,
            transfer: Transfer::Rw,
        };
        let pcm = Pcm::open_hw("null", Stream::Capture, &request).expect("open the null capture");
        assert!(pcm.config().channels >= 2);
        assert_eq!(
            pcm.channel_candidates(&request).expect("candidates"),
            (2..=32).collect::<Vec<_>>()
        );
    }
}
