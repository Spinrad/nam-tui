//! Card identity for waiting after a USB interface is unplugged.
//!
//! The kernel card number can change when a card is plugged back in, while its
//! id (`/proc/asound/cardN/id`) stays.  Every read of `/proc/asound` goes
//! through `AsoundRoot` so tests can use a temporary tree.

use std::path::PathBuf;

/// Path of `/proc/asound`; replaceable in tests.
#[derive(Clone, Debug)]
pub(crate) struct AsoundRoot {
    path: PathBuf,
}

impl Default for AsoundRoot {
    fn default() -> Self {
        Self::new("/proc/asound")
    }
}

impl AsoundRoot {
    pub(crate) fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The hardware PCM path to wait for and to open again.
    pub(crate) fn expected_card(&self, device: &str) -> String {
        let Some(spec) = parse_device(device) else {
            return device.to_string();
        };
        let name = match spec.card {
            CardSelector::Name(name) => name.to_string(),
            CardSelector::Number(index) => match self.read_id(index) {
                Some(name) => name,
                None => return device.to_string(),
            },
        };
        match spec.subdevice {
            Some(subdevice) => format!("hw:CARD={name},DEV={},SUBDEV={subdevice}", spec.device),
            None => format!("hw:CARD={name},DEV={}", spec.device),
        }
    }

    /// True when a card with this id and a duplex PCM device is present.
    pub(crate) fn card_present(&self, device: &str) -> bool {
        let Some(spec) = parse_device(device) else {
            return false;
        };
        match spec.card {
            CardSelector::Number(index) => {
                let dir = self.path.join(format!("card{index}"));
                dir.is_dir() && has_duplex_pcm(&dir, spec.device)
            }
            CardSelector::Name(name) => {
                let Ok(entries) = std::fs::read_dir(&self.path) else {
                    return false;
                };
                entries.flatten().any(|entry| {
                    let dir = entry.path();
                    let Some(file_name) = dir.file_name().and_then(|name| name.to_str()) else {
                        return false;
                    };
                    if !file_name.starts_with("card") {
                        return false;
                    }
                    let Ok(id) = std::fs::read_to_string(dir.join("id")) else {
                        return false;
                    };
                    id.trim() == name && has_duplex_pcm(&dir, spec.device)
                })
            }
        }
    }

    /// The candidate device on the expected card, keeping its device and
    /// subdevice numbers.
    pub(crate) fn named_card_device(&self, expected_card: &str, candidate: &str) -> Option<String> {
        let expected = parse_device(expected_card)?;
        let CardSelector::Name(name) = expected.card else {
            return None;
        };
        let candidate = parse_device(candidate)?;
        Some(match candidate.subdevice {
            Some(subdevice) => {
                format!("hw:CARD={name},DEV={},SUBDEV={subdevice}", candidate.device)
            }
            None => format!("hw:CARD={name},DEV={}", candidate.device),
        })
    }

    fn read_id(&self, card: u32) -> Option<String> {
        let text = std::fs::read_to_string(self.path.join(format!("card{card}/id"))).ok()?;
        let id = text.trim();
        (!id.is_empty()).then(|| id.to_string())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CardSelector<'a> {
    Number(u32),
    Name(&'a str),
}

struct DeviceSpec<'a> {
    card: CardSelector<'a>,
    device: &'a str,
    subdevice: Option<&'a str>,
}

fn parse_device(device: &str) -> Option<DeviceSpec<'_>> {
    let rest = device.strip_prefix("hw:")?;
    if rest.contains('=') {
        let mut card = None;
        let mut dev = None;
        let mut subdevice = None;
        for field in rest.split(',') {
            if let Some(value) = field.strip_prefix("CARD=") {
                if card.replace(value).is_some() {
                    return None;
                }
                continue;
            }
            if let Some(value) = field.strip_prefix("DEV=") {
                if dev.replace(value).is_some() {
                    return None;
                }
                continue;
            }
            if let Some(value) = field.strip_prefix("SUBDEV=") {
                if subdevice.replace(value).is_some() {
                    return None;
                }
                continue;
            }
            return None;
        }
        let card = card?;
        let device = dev.unwrap_or("0");
        if card.is_empty()
            || !is_device_number(device)
            || subdevice.is_some_and(|value| !is_device_number(value))
        {
            return None;
        }
        let card = if card.chars().all(|character| character.is_ascii_digit()) {
            CardSelector::Number(card.parse().ok()?)
        } else {
            CardSelector::Name(card)
        };
        return Some(DeviceSpec {
            card,
            device,
            subdevice,
        });
    }
    let fields: Vec<&str> = rest.split(',').collect();
    if fields.len() > 3 || fields[0].is_empty() {
        return None;
    }
    let device = fields.get(1).copied().unwrap_or("0");
    if !is_device_number(device) {
        return None;
    }
    let subdevice = fields.get(2).copied();
    if subdevice.is_some_and(|value| !is_device_number(value)) {
        return None;
    }
    let card = fields[0];
    let card = if card.chars().all(|character| character.is_ascii_digit()) {
        CardSelector::Number(card.parse().ok()?)
    } else {
        CardSelector::Name(card)
    };
    Some(DeviceSpec {
        card,
        device,
        subdevice,
    })
}

fn is_device_number(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|character| character.is_ascii_digit())
}

/// The card name of a device written by name, if it has one.
pub(crate) fn device_card_name(device: &str) -> Option<String> {
    match parse_device(device)?.card {
        CardSelector::Name(name) => Some(name.to_string()),
        CardSelector::Number(_) => None,
    }
}

/// The card number of a numeric device, if it has one.
pub(crate) fn device_card_number(device: &str) -> Option<u32> {
    match parse_device(device)?.card {
        CardSelector::Number(number) => Some(number),
        CardSelector::Name(_) => None,
    }
}

fn has_duplex_pcm(card_dir: &std::path::Path, device: &str) -> bool {
    card_dir.join(format!("pcm{device}c")).is_dir()
        && card_dir.join(format!("pcm{device}p")).is_dir()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempRoot(PathBuf);

    impl TempRoot {
        fn new(label: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "nam-tui-card-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).expect("temporary asound root");
            Self(path)
        }

        fn root(&self) -> AsoundRoot {
            AsoundRoot::new(&self.0)
        }

        fn card(&self, number: u32, id: &str) -> PathBuf {
            let dir = self.0.join(format!("card{number}"));
            std::fs::create_dir_all(&dir).expect("card directory");
            std::fs::write(dir.join("id"), format!("{id}\n")).expect("card id");
            dir
        }

        fn duplex_pcm(&self, number: u32, device: u32) {
            let dir = self.0.join(format!("card{number}"));
            std::fs::create_dir_all(dir.join(format!("pcm{device}c"))).expect("capture pcm");
            std::fs::create_dir_all(dir.join(format!("pcm{device}p"))).expect("playback pcm");
        }
    }

    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn expected_card_reads_the_kernel_card_id() {
        let tree = TempRoot::new("name");
        tree.card(1, "U192k");
        assert_eq!(tree.root().expected_card("hw:1,0"), "hw:CARD=U192k,DEV=0");
        assert_eq!(tree.root().expected_card("hw:1,1"), "hw:CARD=U192k,DEV=1");
        assert_eq!(
            std::fs::read_to_string(Path::new(&tree.0).join("card1/id")).expect("id"),
            "U192k\n"
        );
    }

    #[test]
    fn expected_card_keeps_the_original_when_the_id_is_unreadable() {
        let tree = TempRoot::new("unreadable");
        assert_eq!(tree.root().expected_card("hw:1,0"), "hw:1,0");
        tree.card(1, "");
        assert_eq!(tree.root().expected_card("hw:1,0"), "hw:1,0");
    }

    #[test]
    fn expected_card_keeps_a_named_device_unchanged() {
        let tree = TempRoot::new("named");
        assert_eq!(
            tree.root().expected_card("hw:CARD=U192k,DEV=0"),
            "hw:CARD=U192k,DEV=0"
        );
    }

    #[test]
    fn card_presence_finds_the_name_and_both_streams() {
        let tree = TempRoot::new("presence");
        assert!(!tree.root().card_present("hw:CARD=U192k,DEV=0"));
        tree.card(1, "U192k");
        tree.duplex_pcm(1, 0);
        assert!(tree.root().card_present("hw:CARD=U192k,DEV=0"));
    }

    #[test]
    fn card_presence_follows_the_name_to_another_card_number() {
        let tree = TempRoot::new("renumbered");
        tree.card(4, "U192k");
        tree.duplex_pcm(4, 0);
        assert!(tree.root().card_present("hw:CARD=U192k,DEV=0"));
        assert!(!tree.root().card_present("hw:CARD=U192k,DEV=1"));
    }

    #[test]
    fn card_presence_requires_capture_and_playback() {
        let tree = TempRoot::new("streams");
        let dir = tree.card(2, "U192k");
        std::fs::create_dir_all(dir.join("pcm0c")).expect("capture only");
        assert!(!tree.root().card_present("hw:CARD=U192k,DEV=0"));
        std::fs::create_dir_all(dir.join("pcm0p")).expect("playback");
        assert!(tree.root().card_present("hw:CARD=U192k,DEV=0"));
    }

    #[test]
    fn card_presence_accepts_an_original_numeric_device() {
        let tree = TempRoot::new("numeric");
        assert!(!tree.root().card_present("hw:1,0"));
        tree.card(1, "U192k");
        assert!(!tree.root().card_present("hw:1,0"));
        tree.duplex_pcm(1, 0);
        assert!(tree.root().card_present("hw:1,0"));
    }

    #[test]
    fn malformed_devices_are_refused_and_kept_as_they_are() {
        for device in [
            "hw:CARD=,DEV=0",
            "hw:CARD=U192k,DEV=",
            "hw:CARD=U192k,DEV=x",
            "hw:CARD=A,CARD=B,DEV=0",
            "hw:CARD=A,DEV=0,DEV=1",
            "hw:CARD=A,DEV=0,SUBDEV=1,SUBDEV=2",
            "hw:CARD=A,DEV=0,SUBDEV=",
            "hw:CARD=A,DEV=0,SUBDEV=x",
            "hw:CARD=A,DEV=0,OTHER=1",
            "hw:1,0,",
            "hw:1,0,x",
            "hw:1,0,0,0",
            "hw:,0",
            "hw:1,",
            "hw:1,x",
            "hw:",
            "default",
        ] {
            assert!(parse_device(device).is_none(), "device {device:?}");
            let tree = TempRoot::new("malformed");
            assert_eq!(tree.root().expected_card(device), device);
            assert!(!tree.root().card_present(device));
        }
    }

    #[test]
    fn valid_devices_parse_and_default_the_missing_device_number() {
        assert!(parse_device("hw:1,0").is_some());
        assert!(parse_device("hw:1").is_some());
        let tree = TempRoot::new("default-device");
        tree.card(1, "U192k");
        assert_eq!(tree.root().expected_card("hw:1"), "hw:CARD=U192k,DEV=0");
        assert_eq!(
            tree.root().expected_card("hw:CARD=U192k"),
            "hw:CARD=U192k,DEV=0"
        );
        assert_eq!(
            tree.root().expected_card("hw:DEV=0,CARD=U192k"),
            "hw:CARD=U192k,DEV=0"
        );
    }

    #[test]
    fn subdevice_forms_keep_the_card_and_device_for_presence() {
        let tree = TempRoot::new("subdevice");
        tree.card(1, "U192k");
        tree.duplex_pcm(1, 0);
        for device in [
            "hw:1,0",
            "hw:1,0,0",
            "hw:CARD=U192k,DEV=0",
            "hw:CARD=U192k,DEV=0,SUBDEV=0",
        ] {
            assert!(
                tree.root().card_present(device),
                "device {device:?} must be present"
            );
        }
        assert!(tree.root().card_present("hw:1,0,3"));
        assert_eq!(
            tree.root().expected_card("hw:1,0,0"),
            "hw:CARD=U192k,DEV=0,SUBDEV=0"
        );
        assert_eq!(
            tree.root().expected_card("hw:CARD=U192k,DEV=0,SUBDEV=0"),
            "hw:CARD=U192k,DEV=0,SUBDEV=0"
        );
    }

    #[test]
    fn named_card_device_keeps_numbers_and_subdevices() {
        let tree = TempRoot::new("identity");
        tree.card(4, "U192k");
        let root = tree.root();
        assert_eq!(
            root.named_card_device("hw:CARD=U192k,DEV=0", "hw:1,0"),
            Some("hw:CARD=U192k,DEV=0".to_string())
        );
        assert_eq!(
            root.named_card_device("hw:CARD=U192k,DEV=0", "hw:1,2,3"),
            Some("hw:CARD=U192k,DEV=2,SUBDEV=3".to_string())
        );
        assert_eq!(root.named_card_device("hw:1,0", "hw:1,0"), None);
    }
}
