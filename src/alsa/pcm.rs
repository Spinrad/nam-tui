//! Direct `hw:` PCM access through libasound.
//!
//! The transfer strategy is RW (`snd_pcm_readi`/`snd_pcm_writei`) in
//! non-blocking mode, with ALSA poll descriptors used for waiting.  This keeps
//! one clearly visible copy per direction, which is easy to audit and can be
//! compared with MMAP later without changing the rest of the engine.

use std::ffi::CString;
use std::fmt;

use alsa_sys::*;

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

#[derive(Debug, Clone)]
pub struct PcmError {
    pub operation: &'static str,
    pub code: i32,
    pub message: String,
}

impl PcmError {
    pub fn new(operation: &'static str, code: i32) -> Self {
        Self {
            operation,
            code,
            message: error_text(code),
        }
    }

    pub fn is_again(&self) -> bool {
        self.code == -libc::EAGAIN
    }

    pub fn is_xrun(&self) -> bool {
        self.code == -libc::EPIPE
    }

    pub fn is_suspended(&self) -> bool {
        self.code == -libc::ESTRPIPE
    }

    pub fn is_disconnected(&self) -> bool {
        self.code == -libc::ENODEV
    }
}

impl fmt::Display for PcmError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "{} : {} (code {})",
            self.operation, self.message, self.code
        )
    }
}

impl std::error::Error for PcmError {}

impl From<PcmError> for AppError {
    fn from(error: PcmError) -> Self {
        AppError::alsa(error.operation, error.code, error.message)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub rate: u32,
    pub period: u32,
    pub buffer: u32,
    pub input_channel: u32,
    pub max_period: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct StreamConfig {
    pub rate: u32,
    pub channels: u32,
    pub format: SampleFormat,
    pub period: u32,
    pub buffer: u32,
    pub periods: u32,
}

impl StreamConfig {
    pub fn frame_bytes(&self) -> usize {
        self.channels as usize * self.format.bytes_per_sample()
    }
}

struct HwParams(*mut snd_pcm_hw_params_t);

impl HwParams {
    fn new() -> Result<Self, PcmError> {
        let mut pointer: *mut snd_pcm_hw_params_t = std::ptr::null_mut();
        let result = unsafe { snd_pcm_hw_params_malloc(&mut pointer) };
        if result < 0 {
            return Err(PcmError::new("allocation des paramètres matériels", result));
        }
        Ok(Self(pointer))
    }

    fn as_ptr(&self) -> *mut snd_pcm_hw_params_t {
        self.0
    }
}

impl Drop for HwParams {
    fn drop(&mut self) {
        unsafe {
            snd_pcm_hw_params_free(self.0);
        }
    }
}

struct SwParams(*mut snd_pcm_sw_params_t);

impl SwParams {
    fn new() -> Result<Self, PcmError> {
        let mut pointer: *mut snd_pcm_sw_params_t = std::ptr::null_mut();
        let result = unsafe { snd_pcm_sw_params_malloc(&mut pointer) };
        if result < 0 {
            return Err(PcmError::new("allocation des paramètres logiciels", result));
        }
        Ok(Self(pointer))
    }

    fn as_ptr(&self) -> *mut snd_pcm_sw_params_t {
        self.0
    }
}

impl Drop for SwParams {
    fn drop(&mut self) {
        unsafe {
            snd_pcm_sw_params_free(self.0);
        }
    }
}

pub struct Pcm {
    handle: *mut snd_pcm_t,
    name: String,
    stream: Stream,
    config: StreamConfig,
}

impl Pcm {
    pub fn open_hw(name: &str, stream: Stream, request: &Request) -> Result<Self, PcmError> {
        let c_name =
            CString::new(name).map_err(|_| PcmError::new("nom de périphérique", -libc::EINVAL))?;
        let mut handle: *mut snd_pcm_t = std::ptr::null_mut();
        let result = unsafe {
            snd_pcm_open(
                &mut handle,
                c_name.as_ptr(),
                stream.alsa(),
                SND_PCM_NONBLOCK,
            )
        };
        if result < 0 {
            return Err(PcmError::new("ouverture du PCM", result));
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
            },
        };

        let config = pcm.negotiate(request)?;
        pcm.config = config;
        pcm.setup_software_params()?;
        Ok(pcm)
    }

    fn negotiate(&mut self, request: &Request) -> Result<StreamConfig, PcmError> {
        let channel_candidates = self.channel_candidates(request)?;
        let formats = [
            SampleFormat::FloatLe,
            SampleFormat::S32Le,
            SampleFormat::S16Le,
        ];
        let mut last_error: Option<PcmError> = None;

        for format in formats {
            for &channels in &channel_candidates {
                match self.try_configuration(format, channels, request) {
                    Ok(config) => return Ok(config),
                    Err(error) => last_error = Some(error),
                }
            }
        }

        Err(last_error
            .unwrap_or_else(|| PcmError::new("négociation des paramètres", -libc::EINVAL)))
    }

    fn channel_candidates(&self, request: &Request) -> Result<Vec<u32>, PcmError> {
        let params = HwParams::new()?;
        check(
            unsafe { snd_pcm_hw_params_any(self.handle, params.as_ptr()) },
            "lecture des capacités du PCM",
        )?;
        let mut maximum = 0u32;
        let query = unsafe { snd_pcm_hw_params_get_channels_max(params.as_ptr(), &mut maximum) };
        if query < 0 || maximum == 0 {
            maximum = 8;
        }
        let maximum = maximum.min(32);

        let mut candidates = Vec::new();
        match self.stream {
            Stream::Capture => {
                let minimum = request.input_channel.saturating_add(1).max(1);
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
            return Err(PcmError::new("négociation des canaux", -libc::EINVAL));
        }
        Ok(candidates)
    }

    fn try_configuration(
        &mut self,
        format: SampleFormat,
        channels: u32,
        request: &Request,
    ) -> Result<StreamConfig, PcmError> {
        let params = HwParams::new()?;
        check(
            unsafe { snd_pcm_hw_params_any(self.handle, params.as_ptr()) },
            "initialisation des paramètres matériels",
        )?;
        check(
            unsafe {
                snd_pcm_hw_params_set_access(
                    self.handle,
                    params.as_ptr(),
                    SND_PCM_ACCESS_RW_INTERLEAVED,
                )
            },
            "sélection de l'accès RW entrelacé",
        )?;
        check(
            unsafe { snd_pcm_hw_params_set_format(self.handle, params.as_ptr(), format.alsa()) },
            "sélection du format d'échantillon",
        )?;
        check(
            unsafe { snd_pcm_hw_params_set_channels(self.handle, params.as_ptr(), channels) },
            "sélection du nombre de canaux",
        )?;

        let mut rate = request.rate;
        let mut rate_dir = 0;
        check(
            unsafe {
                snd_pcm_hw_params_set_rate_near(
                    self.handle,
                    params.as_ptr(),
                    &mut rate,
                    &mut rate_dir,
                )
            },
            "négociation du taux d'échantillonnage",
        )?;
        if rate != request.rate {
            return Err(PcmError::new("taux d'échantillonnage", -libc::EINVAL));
        }

        let mut period = request.period as snd_pcm_uframes_t;
        let mut period_dir = 0;
        check(
            unsafe {
                snd_pcm_hw_params_set_period_size_near(
                    self.handle,
                    params.as_ptr(),
                    &mut period,
                    &mut period_dir,
                )
            },
            "négociation de la taille de période",
        )?;
        // Not all drivers expose this constraint; the validated buffer must
        // still be an integer multiple of the period.
        let _ = unsafe { snd_pcm_hw_params_set_period_size_integer(self.handle, params.as_ptr()) };

        let mut buffer = snd_pcm_uframes_t::from(request.buffer);
        check(
            unsafe {
                snd_pcm_hw_params_set_buffer_size_near(self.handle, params.as_ptr(), &mut buffer)
            },
            "négociation de la taille du tampon",
        )?;

        check(
            unsafe { snd_pcm_hw_params(self.handle, params.as_ptr()) },
            "application des paramètres matériels",
        )?;

        let mut actual_format = 0;
        let mut actual_channels = 0;
        let mut actual_rate = 0;
        let mut actual_period: snd_pcm_uframes_t = 0;
        let mut actual_buffer: snd_pcm_uframes_t = 0;
        let mut actual_periods = 0u32;
        let mut dir = 0;

        check(
            unsafe { snd_pcm_hw_params_get_format(params.as_ptr(), &mut actual_format) },
            "lecture du format négocié",
        )?;
        check(
            unsafe { snd_pcm_hw_params_get_channels(params.as_ptr(), &mut actual_channels) },
            "lecture des canaux négociés",
        )?;
        check(
            unsafe { snd_pcm_hw_params_get_rate(params.as_ptr(), &mut actual_rate, &mut dir) },
            "lecture du taux négocié",
        )?;
        check(
            unsafe {
                snd_pcm_hw_params_get_period_size(params.as_ptr(), &mut actual_period, &mut dir)
            },
            "lecture de la période négociée",
        )?;
        check(
            unsafe { snd_pcm_hw_params_get_buffer_size(params.as_ptr(), &mut actual_buffer) },
            "lecture du tampon négocié",
        )?;
        let periods_result = unsafe {
            snd_pcm_hw_params_get_periods(params.as_ptr(), &mut actual_periods, &mut dir)
        };

        if actual_rate != request.rate
            || SampleFormat::from_alsa(actual_format) != Some(format)
            || actual_channels != channels
        {
            return Err(PcmError::new(
                "configuration négociée inattendue",
                -libc::EINVAL,
            ));
        }
        if actual_period < 8 || actual_period > u64::from(request.max_period) as snd_pcm_uframes_t {
            return Err(PcmError::new(
                "période négociée hors limites",
                -libc::EINVAL,
            ));
        }
        if actual_buffer < actual_period.saturating_mul(2) {
            return Err(PcmError::new(
                "tampon négocié trop petit (minimum deux périodes)",
                -libc::EINVAL,
            ));
        }
        if !actual_buffer.is_multiple_of(actual_period) {
            return Err(PcmError::new(
                "tampon non multiple de la période",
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
        })
    }

    fn setup_software_params(&mut self) -> Result<(), PcmError> {
        let params = SwParams::new()?;
        check(
            unsafe { snd_pcm_sw_params_current(self.handle, params.as_ptr()) },
            "lecture des paramètres logiciels",
        )?;

        // Manual start is used so capture and playback begin together. A
        // threshold above the ring size prevents any write-triggered
        // auto-start, including priming a full two-period queue.
        let start_threshold = (self.config.buffer as snd_pcm_uframes_t).saturating_add(1);
        check(
            unsafe {
                snd_pcm_sw_params_set_start_threshold(self.handle, params.as_ptr(), start_threshold)
            },
            "seuil de démarrage",
        )?;
        check(
            unsafe {
                snd_pcm_sw_params_set_stop_threshold(
                    self.handle,
                    params.as_ptr(),
                    self.config.buffer as snd_pcm_uframes_t,
                )
            },
            "seuil d'arrêt",
        )?;
        check(
            unsafe {
                snd_pcm_sw_params_set_avail_min(
                    self.handle,
                    params.as_ptr(),
                    self.config.period as snd_pcm_uframes_t,
                )
            },
            "seuil de disponibilité",
        )?;
        if self.stream == Stream::Playback {
            check(
                unsafe { snd_pcm_sw_params_set_silence_threshold(self.handle, params.as_ptr(), 0) },
                "seuil de silence",
            )?;
            check(
                unsafe { snd_pcm_sw_params_set_silence_size(self.handle, params.as_ptr(), 0) },
                "taille de silence",
            )?;
        }
        check(
            unsafe { snd_pcm_sw_params(self.handle, params.as_ptr()) },
            "application des paramètres logiciels",
        )?;
        Ok(())
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn config(&self) -> StreamConfig {
        self.config
    }

    pub fn frame_bytes(&self) -> usize {
        self.config.frame_bytes()
    }

    /// Updates `avail_min` and `start_threshold` after both streams have been
    /// negotiated.  `block` may be smaller than the stream's native period.
    pub fn update_sw_params(
        &mut self,
        avail_min: u32,
        start_threshold: u32,
    ) -> Result<(), PcmError> {
        let params = SwParams::new()?;
        check(
            unsafe { snd_pcm_sw_params_current(self.handle, params.as_ptr()) },
            "lecture des paramètres logiciels",
        )?;
        check(
            unsafe {
                snd_pcm_sw_params_set_avail_min(
                    self.handle,
                    params.as_ptr(),
                    avail_min as snd_pcm_uframes_t,
                )
            },
            "seuil de disponibilité",
        )?;
        check(
            unsafe {
                snd_pcm_sw_params_set_start_threshold(
                    self.handle,
                    params.as_ptr(),
                    start_threshold as snd_pcm_uframes_t,
                )
            },
            "seuil de démarrage",
        )?;
        check(
            unsafe { snd_pcm_sw_params(self.handle, params.as_ptr()) },
            "application des paramètres logiciels",
        )?;
        Ok(())
    }

    pub fn prepare(&mut self) -> Result<(), PcmError> {
        check(
            unsafe { snd_pcm_prepare(self.handle) },
            "préparation du PCM",
        )
    }

    pub fn start(&mut self) -> Result<(), PcmError> {
        check(unsafe { snd_pcm_start(self.handle) }, "démarrage du PCM")
    }

    pub fn drop_stream(&mut self) -> Result<(), PcmError> {
        check(unsafe { snd_pcm_drop(self.handle) }, "arrêt brutal du PCM")
    }

    pub fn avail_update(&self) -> Result<u32, PcmError> {
        let frames = unsafe { snd_pcm_avail_update(self.handle) };
        if frames < 0 {
            Err(PcmError::new("disponibilité PCM", frames as i32))
        } else {
            Ok(frames as u32)
        }
    }

    pub fn avail_delay(&self) -> Result<(u32, i32), PcmError> {
        let mut available: snd_pcm_sframes_t = 0;
        let mut delay: snd_pcm_sframes_t = 0;
        let result = unsafe { snd_pcm_avail_delay(self.handle, &mut available, &mut delay) };
        if result < 0 {
            return Err(PcmError::new("disponibilité et délai PCM", result));
        }
        let available = available.clamp(0, i64::from(u32::MAX)) as u32;
        let delay = delay.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
        Ok((available, delay))
    }

    /// Waits for an event and decodes it through ALSA's own revents function.
    ///
    /// A timeout or EINTR returns `Ok(false)`; the caller must re-check
    /// availability and the engine quit flag.
    pub fn wait(&self, timeout_ms: i32) -> Result<bool, PcmError> {
        let descriptor_count = unsafe { snd_pcm_poll_descriptors_count(self.handle) };
        if descriptor_count <= 0 || descriptor_count as usize > MAX_POLL_FDS {
            let result = unsafe { snd_pcm_wait(self.handle, timeout_ms) };
            if result < 0 {
                return Err(PcmError::new("attente PCM", result));
            }
            return Ok(result > 0);
        }

        let mut descriptors: [libc::pollfd; MAX_POLL_FDS] = unsafe { std::mem::zeroed() };
        let filled = unsafe {
            snd_pcm_poll_descriptors(
                self.handle,
                descriptors.as_mut_ptr(),
                descriptor_count as u32,
            )
        };
        if filled <= 0 {
            let result = unsafe { snd_pcm_wait(self.handle, timeout_ms) };
            if result < 0 {
                return Err(PcmError::new("attente PCM", result));
            }
            return Ok(result > 0);
        }

        let poll_result =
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
        let decode = unsafe {
            snd_pcm_poll_descriptors_revents(
                self.handle,
                descriptors.as_mut_ptr(),
                filled as u32,
                &mut revents,
            )
        };
        if decode < 0 {
            return Err(PcmError::new("décodage des événements PCM", decode));
        }
        Ok(revents != 0)
    }

    pub fn readi(&mut self, buffer: &mut [u8], frames: u32) -> Result<u32, PcmError> {
        let needed = frames as usize * self.frame_bytes();
        if buffer.len() < needed {
            return Err(PcmError::new("tampon de capture", -libc::EINVAL));
        }
        let result = unsafe {
            snd_pcm_readi(
                self.handle,
                buffer.as_mut_ptr().cast(),
                frames as snd_pcm_uframes_t,
            )
        };
        if result < 0 {
            Err(PcmError::new("lecture PCM", result as i32))
        } else {
            Ok(result as u32)
        }
    }

    pub fn writei(&mut self, buffer: &[u8], frames: u32) -> Result<u32, PcmError> {
        let needed = frames as usize * self.frame_bytes();
        if buffer.len() < needed {
            return Err(PcmError::new("tampon de lecture", -libc::EINVAL));
        }
        let result = unsafe {
            snd_pcm_writei(
                self.handle,
                buffer.as_ptr().cast(),
                frames as snd_pcm_uframes_t,
            )
        };
        if result < 0 {
            Err(PcmError::new("écriture PCM", result as i32))
        } else {
            Ok(result as u32)
        }
    }

    pub fn link_master(master: &mut Pcm, slave: &mut Pcm) -> Result<(), PcmError> {
        check(
            unsafe { snd_pcm_link(master.handle, slave.handle) },
            "liaison capture/lecture",
        )
    }

    pub fn unlink(&mut self) -> Result<(), PcmError> {
        check(unsafe { snd_pcm_unlink(self.handle) }, "dissociation PCM")
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        unsafe {
            snd_pcm_close(self.handle);
        }
    }
}

fn errno_from_io(error: &std::io::Error) -> i32 {
    -error.raw_os_error().unwrap_or(libc::EIO)
}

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
        };
        assert_eq!(config.frame_bytes(), 8);
    }
}
