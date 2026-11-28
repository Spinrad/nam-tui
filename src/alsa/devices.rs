//! libasound-based card and PCM enumeration.
//!
//! This is used by `--list-devices` and startup diagnostics.  It never parses
//! `aplay`/`arecord` output and never opens a PCM stream just to test it.

use std::ffi::CString;
use std::fmt::Write as _;

use alsa_sys::*;

use super::{c_string, error_text};

#[derive(Debug, Clone)]
pub struct DeviceInfo {
    pub card: i32,
    pub device: u32,
    pub name: String,
    pub playback: bool,
    pub capture: bool,
}

impl DeviceInfo {
    pub fn hw_name(&self) -> String {
        format!("hw:{},{}", self.card, self.device)
    }

    pub fn named_hw_name(&self, card_id: &str) -> String {
        format!("hw:CARD={card_id},DEV={}", self.device)
    }

    pub fn capability_label(&self) -> &'static str {
        match (self.playback, self.capture) {
            (true, true) => "playback + capture",
            (true, false) => "playback only",
            (false, true) => "capture only",
            (false, false) => "inutilisable",
        }
    }
}

#[derive(Debug, Clone)]
pub struct CardInfo {
    pub card: i32,
    pub id: String,
    pub name: String,
    pub devices: Vec<DeviceInfo>,
    pub error: Option<String>,
}

/// # Safety invariants
///
/// `Ctl`, `CardInfoHandle` and `PcmInfoHandle` own non-null ALSA objects. They
/// are created from a successful open/allocation, used on one thread, and
/// freed exactly once by their `Drop`.
struct Ctl(*mut snd_ctl_t);

impl Drop for Ctl {
    fn drop(&mut self) {
        // SAFETY: the guard owns the non-null ALSA object and is being dropped exactly once; no later use is possible.
        unsafe {
            snd_ctl_close(self.0);
        }
    }
}

struct CardInfoHandle(*mut snd_ctl_card_info_t);

impl Drop for CardInfoHandle {
    fn drop(&mut self) {
        // SAFETY: the guard owns the non-null ALSA object and is being dropped exactly once; no later use is possible.
        unsafe {
            snd_ctl_card_info_free(self.0);
        }
    }
}

struct PcmInfoHandle(*mut snd_pcm_info_t);

impl Drop for PcmInfoHandle {
    fn drop(&mut self) {
        // SAFETY: the guard owns the non-null ALSA object and is being dropped exactly once; no later use is possible.
        unsafe {
            snd_pcm_info_free(self.0);
        }
    }
}

pub fn enumerate_cards() -> Vec<CardInfo> {
    let mut cards = Vec::new();
    let mut card = -1;

    loop {
        // SAFETY: `card` is a local initialized output for ALSA card iteration.
        let result = unsafe { snd_card_next(&mut card) };
        if result < 0 || card < 0 {
            break;
        }
        cards.push(read_card(card));
    }

    cards
}

fn read_card(card: i32) -> CardInfo {
    let fallback_name = card_name_from_alsa(card);
    let ctl_name = CString::new(format!("hw:{card}")).expect("no NUL in card name");
    let mut raw_ctl: *mut snd_ctl_t = std::ptr::null_mut();
    // SAFETY: `ctl_name` is a live CString, `raw_ctl` is a local output pointer, and it is wrapped in `Ctl` only after a non-negative return.
    let open_result = unsafe { snd_ctl_open(&mut raw_ctl, ctl_name.as_ptr(), 0) };
    if open_result < 0 {
        return CardInfo {
            card,
            id: String::new(),
            name: fallback_name,
            devices: Vec::new(),
            error: Some(format!(
                "cannot open ALSA control: {}",
                error_text(open_result)
            )),
        };
    }
    let ctl = Ctl(raw_ctl);

    let mut raw_info: *mut snd_ctl_card_info_t = std::ptr::null_mut();
    // SAFETY: the output pointer is a local null-initialized variable; the return value is checked and the pointer is owned by its RAII guard.
    if unsafe { snd_ctl_card_info_malloc(&mut raw_info) } < 0 {
        return CardInfo {
            card,
            id: String::new(),
            name: fallback_name,
            devices: Vec::new(),
            error: Some("failed to allocate card information".to_string()),
        };
    }
    let card_info = CardInfoHandle(raw_info);
    // SAFETY: `ctl.0` and `card_info.0` are live RAII-owned handles and the return is checked.
    if unsafe { snd_ctl_card_info(ctl.0, card_info.0) } < 0 {
        return CardInfo {
            card,
            id: String::new(),
            name: fallback_name,
            devices: Vec::new(),
            error: Some("failed to read card information".to_string()),
        };
    }

    // SAFETY: the ALSA id is NUL-terminated and owned by the live CardInfoHandle; c_string copies it immediately.
    let id = unsafe { c_string(snd_ctl_card_info_get_id(card_info.0)) };
    // SAFETY: the ALSA name is NUL-terminated and owned by the live CardInfoHandle; c_string copies it immediately.
    let name = unsafe { c_string(snd_ctl_card_info_get_name(card_info.0)) };
    let name = if name.is_empty() { fallback_name } else { name };
    let devices = enumerate_pcm_devices(ctl.0, card);

    CardInfo {
        card,
        id,
        name,
        devices,
        error: None,
    }
}

fn card_name_from_alsa(card: i32) -> String {
    let mut pointer: *mut std::os::raw::c_char = std::ptr::null_mut();
    // SAFETY: `pointer` is a local output, checked non-null, copied immediately, and freed exactly once with `libc::free`.
    if unsafe { snd_card_get_name(card, &mut pointer) } == 0 && !pointer.is_null() {
        // SAFETY: snd_card_get_name returned a NUL-terminated string, checked non-null.
        let name = unsafe { c_string(pointer) };
        // SAFETY: the pointer was returned by `snd_card_get_name`, checked non-null, and freed exactly once here.
        unsafe {
            libc::free(pointer.cast());
        }
        if !name.is_empty() {
            return name;
        }
    }
    format!("card {card}")
}

fn enumerate_pcm_devices(ctl: *mut snd_ctl_t, card: i32) -> Vec<DeviceInfo> {
    let mut raw_info: *mut snd_pcm_info_t = std::ptr::null_mut();
    // SAFETY: the output pointer is a local null-initialized variable; the return value is checked and the pointer is owned by its RAII guard.
    if unsafe { snd_pcm_info_malloc(&mut raw_info) } < 0 {
        return Vec::new();
    }
    let info = PcmInfoHandle(raw_info);
    let mut devices = Vec::new();
    let mut device: i32 = -1;

    loop {
        // SAFETY: `ctl` is alive for the call and `device` is a local initialized output.
        let result = unsafe { snd_ctl_pcm_next_device(ctl, &mut device) };
        if result < 0 || device < 0 {
            break;
        }

        let playback = query_stream(ctl, info.0, device as u32, SND_PCM_STREAM_PLAYBACK);
        let playback_name = if playback {
            // SAFETY: the ALSA name is NUL-terminated and owned by the live PcmInfoHandle; c_string copies it immediately.
            unsafe { c_string(snd_pcm_info_get_name(info.0)) }
        } else {
            String::new()
        };
        let capture = query_stream(ctl, info.0, device as u32, SND_PCM_STREAM_CAPTURE);
        let capture_name = if capture {
            // SAFETY: the ALSA name is NUL-terminated and owned by the live PcmInfoHandle; c_string copies it immediately.
            unsafe { c_string(snd_pcm_info_get_name(info.0)) }
        } else {
            String::new()
        };
        if !playback && !capture {
            continue;
        }

        let name = if playback_name.is_empty() {
            capture_name
        } else {
            playback_name
        };
        devices.push(DeviceInfo {
            card,
            device: device as u32,
            name: if name.is_empty() {
                format!("PCM {device}")
            } else {
                name
            },
            playback,
            capture,
        });
    }

    devices
}

fn query_stream(
    ctl: *mut snd_ctl_t,
    info: *mut snd_pcm_info_t,
    device: u32,
    stream: snd_pcm_stream_t,
) -> bool {
    // SAFETY: `info` is the live `PcmInfoHandle` passed by the caller; the three setters only initialize that info object for the subsequent query, and no output pointer is retained.
    unsafe {
        snd_pcm_info_set_device(info, device);
        snd_pcm_info_set_subdevice(info, 0);
        snd_pcm_info_set_stream(info, stream);
        snd_ctl_pcm_info(ctl, info) >= 0
    }
}

pub fn format_listing(cards: &[CardInfo]) -> String {
    let mut output = String::new();
    if cards.is_empty() {
        output.push_str(
            "No accessible ALSA card.\n\
             Check that /dev/snd exists and the user has the required permissions.\n",
        );
        return output;
    }

    output.push_str("ALSA cards and hardware PCMs:\n");
    for card in cards {
        let id = if card.id.is_empty() {
            String::new()
        } else {
            format!(" [{}]", card.id)
        };
        let _ = writeln!(output, "\nCard {}: {}{}", card.card, card.name, id);
        if let Some(error) = &card.error {
            let _ = writeln!(output, "  ({error})");
        }
        if card.devices.is_empty() && card.error.is_none() {
            output.push_str("");
        }
        for device in &card.devices {
            let named = if card.id.is_empty() {
                String::new()
            } else {
                format!(" / {}", device.named_hw_name(&card.id))
            };
            let _ = writeln!(
                output,
                "  {:<12}{:<36} {:16} {}",
                device.hw_name(),
                named,
                device.capability_label(),
                device.name
            );
        }
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_empty_listing_with_a_clear_message() {
        let listing = format_listing(&[]);
        assert!(listing.contains("No accessible"));
        assert!(listing.contains("/dev/snd"));
    }

    #[test]
    fn formats_capabilities_independently() {
        let cards = vec![CardInfo {
            card: 1,
            id: "PCH".to_string(),
            name: "HD-Audio".to_string(),
            devices: vec![
                DeviceInfo {
                    card: 1,
                    device: 0,
                    name: "ALC236".to_string(),
                    playback: true,
                    capture: true,
                },
                DeviceInfo {
                    card: 1,
                    device: 2,
                    name: "HDMI".to_string(),
                    playback: true,
                    capture: false,
                },
            ],
            error: None,
        }];
        let listing = format_listing(&cards);
        assert!(listing.contains("hw:1,0"));
        assert!(listing.contains("playback + capture"));
        assert!(listing.contains("playback only"));
        assert!(!listing.contains("hw:1,2      capture only"));
    }
}
