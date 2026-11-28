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

    pub fn capability_label(&self) -> &'static str {
        match (self.playback, self.capture) {
            (true, true) => "lecture + capture",
            (true, false) => "lecture seule",
            (false, true) => "capture seule",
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

struct Ctl(*mut snd_ctl_t);

impl Drop for Ctl {
    fn drop(&mut self) {
        unsafe {
            snd_ctl_close(self.0);
        }
    }
}

struct CardInfoHandle(*mut snd_ctl_card_info_t);

impl Drop for CardInfoHandle {
    fn drop(&mut self) {
        unsafe {
            snd_ctl_card_info_free(self.0);
        }
    }
}

struct PcmInfoHandle(*mut snd_pcm_info_t);

impl Drop for PcmInfoHandle {
    fn drop(&mut self) {
        unsafe {
            snd_pcm_info_free(self.0);
        }
    }
}

pub fn enumerate_cards() -> Vec<CardInfo> {
    let mut cards = Vec::new();
    let mut card = -1;

    loop {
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
    let open_result = unsafe { snd_ctl_open(&mut raw_ctl, ctl_name.as_ptr(), 0) };
    if open_result < 0 {
        return CardInfo {
            card,
            id: String::new(),
            name: fallback_name,
            devices: Vec::new(),
            error: Some(format!(
                "contrôle ALSA inaccessible : {}",
                error_text(open_result)
            )),
        };
    }
    let ctl = Ctl(raw_ctl);

    let mut raw_info: *mut snd_ctl_card_info_t = std::ptr::null_mut();
    if unsafe { snd_ctl_card_info_malloc(&mut raw_info) } < 0 {
        return CardInfo {
            card,
            id: String::new(),
            name: fallback_name,
            devices: Vec::new(),
            error: Some("allocation des informations de carte impossible".to_string()),
        };
    }
    let card_info = CardInfoHandle(raw_info);
    if unsafe { snd_ctl_card_info(ctl.0, card_info.0) } < 0 {
        return CardInfo {
            card,
            id: String::new(),
            name: fallback_name,
            devices: Vec::new(),
            error: Some("lecture des informations de carte impossible".to_string()),
        };
    }

    let id = c_string(unsafe { snd_ctl_card_info_get_id(card_info.0) });
    let name = c_string(unsafe { snd_ctl_card_info_get_name(card_info.0) });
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
    if unsafe { snd_card_get_name(card, &mut pointer) } == 0 && !pointer.is_null() {
        let name = c_string(pointer);
        unsafe {
            libc::free(pointer.cast());
        }
        if !name.is_empty() {
            return name;
        }
    }
    format!("carte {card}")
}

fn enumerate_pcm_devices(ctl: *mut snd_ctl_t, card: i32) -> Vec<DeviceInfo> {
    let mut raw_info: *mut snd_pcm_info_t = std::ptr::null_mut();
    if unsafe { snd_pcm_info_malloc(&mut raw_info) } < 0 {
        return Vec::new();
    }
    let info = PcmInfoHandle(raw_info);
    let mut devices = Vec::new();
    let mut device: i32 = -1;

    loop {
        let result = unsafe { snd_ctl_pcm_next_device(ctl, &mut device) };
        if result < 0 || device < 0 {
            break;
        }

        let playback = query_stream(ctl, info.0, device as u32, SND_PCM_STREAM_PLAYBACK);
        let playback_name = if playback {
            c_string(unsafe { snd_pcm_info_get_name(info.0) })
        } else {
            String::new()
        };
        let capture = query_stream(ctl, info.0, device as u32, SND_PCM_STREAM_CAPTURE);
        let capture_name = if capture {
            c_string(unsafe { snd_pcm_info_get_name(info.0) })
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
            "Aucune carte ALSA accessible.\n\
             Vérifiez que /dev/snd existe et que l'utilisateur a les droits nécessaires.\n",
        );
        return output;
    }

    output.push_str("Cartes et PCM matériels ALSA :\n");
    for card in cards {
        let id = if card.id.is_empty() {
            String::new()
        } else {
            format!(" [{}]", card.id)
        };
        let _ = writeln!(output, "\nCarte {} : {}{}", card.card, card.name, id);
        if let Some(error) = &card.error {
            let _ = writeln!(output, "  ({error})");
        }
        if card.devices.is_empty() && card.error.is_none() {
            output.push_str("  (aucun PCM matériel)\n");
        }
        for device in &card.devices {
            let _ = writeln!(
                output,
                "  {:<12} {:16} {}",
                device.hw_name(),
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
        assert!(listing.contains("Aucune carte"));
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
        assert!(listing.contains("lecture + capture"));
        assert!(listing.contains("lecture seule"));
        assert!(!listing.contains("hw:1,2      capture seule"));
    }
}
