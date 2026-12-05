//! One parser for every way a card is chosen.
//!
//! The option, `settings.json`, the presets and the Audio page all name the
//! same thing.  ALSA itself reads a one- or two-digit card argument as an
//! index, so a bare number must never be mistaken for a card name.  Keeping
//! the conversion here gives every caller the same accepted forms, the same
//! canonical spelling and the same text when a value is refused.

/// Card indexes accepted by the ALSA `hw` plugin.
const MAX_CARD_INDEX: u32 = 31;
/// A card id is 15 bytes plus the terminator in the kernel.
const MAX_CARD_NAME_CHARS: usize = 15;

pub(crate) const HARDWARE_PCM_MESSAGE: &str = "the device must be an ALSA hardware PCM, such as hw:CARD=U192k,DEV=0 or hw:1,0 (see --list-devices)";
const EMPTY_MESSAGE: &str = "the device is empty; see --list-devices";
const TOO_MANY_FIELDS_MESSAGE: &str =
    "the device has too many fields; use CARD or CARD,DEVICE (see --list-devices)";
const EMPTY_FIELD_MESSAGE: &str = "the device has an empty field; use CARD or CARD,DEVICE";

/// Converts a device written by a user into the form saved in files.
///
/// `hw:` names that the ALSA `hw` plugin already understands in more than two
/// fields (explicit `CARD=`/`DEV=`/`SUBDEV=` arguments, or a subdevice) are
/// returned unchanged: rewriting them would lose information and they are
/// already unambiguous.
pub(crate) fn canonical_device(input: &str) -> Result<String, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err(EMPTY_MESSAGE.to_string());
    }
    if let Some(rest) = input.strip_prefix("hw:") {
        return canonical_hardware(rest, input);
    }
    if input == "default" || input.contains(':') {
        return Err(HARDWARE_PCM_MESSAGE.to_string());
    }
    canonical_fields(input.split(',').collect())
}

fn canonical_hardware(rest: &str, original: &str) -> Result<String, String> {
    if rest.contains('=') {
        return Ok(original.to_string());
    }
    let fields: Vec<&str> = rest.split(',').collect();
    if fields.len() >= 3 {
        return Ok(original.to_string());
    }
    canonical_fields(fields)
}

fn canonical_fields(fields: Vec<&str>) -> Result<String, String> {
    if fields.len() > 2 {
        return Err(TOO_MANY_FIELDS_MESSAGE.to_string());
    }
    let card = fields[0];
    if card.is_empty() {
        return Err(EMPTY_FIELD_MESSAGE.to_string());
    }
    let device = fields.get(1).copied().unwrap_or("0");
    if device.is_empty() {
        return Err(EMPTY_FIELD_MESSAGE.to_string());
    }
    let device = parse_device_number(device)?;

    if card.chars().all(|character| character.is_ascii_digit()) {
        let index = card
            .parse::<u32>()
            .map_err(|_| format!("card numbers go from 0 to 31, not {card}"))?;
        if index > MAX_CARD_INDEX {
            return Err(format!("card numbers go from 0 to 31, not {card}"));
        }
        return Ok(format!("hw:{index},{device}"));
    }

    let valid_name = card.chars().count() <= MAX_CARD_NAME_CHARS
        && card
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'));
    if !valid_name {
        return Err(format!(
            "a card name has 1 to 15 letters, digits, '_' or '-', not \"{card}\""
        ));
    }
    Ok(format!("hw:CARD={card},DEV={device}"))
}

fn parse_device_number(field: &str) -> Result<u32, String> {
    if !field.chars().all(|character| character.is_ascii_digit()) {
        return Err(format!(
            "the device number must be a whole number, not \"{field}\""
        ));
    }
    field
        .parse::<u32>()
        .map_err(|_| format!("the device number must be a whole number, not \"{field}\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_forms_become_the_saved_form() {
        for (input, expected) in [
            ("4", "hw:4,0"),
            ("31", "hw:31,0"),
            ("4,1", "hw:4,1"),
            ("U192k", "hw:CARD=U192k,DEV=0"),
            ("U192k,1", "hw:CARD=U192k,DEV=1"),
            ("hw:U192k,1", "hw:CARD=U192k,DEV=1"),
            ("hw:4", "hw:4,0"),
            ("Generic_1", "hw:CARD=Generic_1,DEV=0"),
            ("Loop-back", "hw:CARD=Loop-back,DEV=0"),
            ("hw:CARD=U192k,DEV=0", "hw:CARD=U192k,DEV=0"),
            ("hw:1,0,0", "hw:1,0,0"),
        ] {
            assert_eq!(
                canonical_device(input),
                Ok(expected.to_string()),
                "input {input:?}"
            );
        }
    }

    #[test]
    fn refused_forms_keep_their_exact_message() {
        for (input, expected) in [
            ("", "the device is empty; see --list-devices"),
            ("   ", "the device is empty; see --list-devices"),
            (
                "1,2,3",
                "the device has too many fields; use CARD or CARD,DEVICE (see --list-devices)",
            ),
            (
                "1,",
                "the device has an empty field; use CARD or CARD,DEVICE",
            ),
            (
                ",0",
                "the device has an empty field; use CARD or CARD,DEVICE",
            ),
            ("1,x", "the device number must be a whole number, not \"x\""),
            ("32", "card numbers go from 0 to 31, not 32"),
            (
                "a=b",
                "a card name has 1 to 15 letters, digits, '_' or '-', not \"a=b\"",
            ),
            ("default", HARDWARE_PCM_MESSAGE),
            ("plughw:1,0", HARDWARE_PCM_MESSAGE),
        ] {
            assert_eq!(
                canonical_device(input),
                Err(expected.to_string()),
                "input {input:?}"
            );
        }
    }
}
