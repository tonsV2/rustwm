//! Who made a monitor, from the EDID block it reports. No calls to the GPU
//! here; [`crate::udev`] reads the block.

/// The makers' names by their three letters, one to a line after a tab. Other
/// compositors use them too, so kanshi profiles name monitors by them.
pub const MAKERS: &str = "/usr/share/hwdata/pnp.ids";

const HEADER: [u8; 8] = [0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x00];
const BLOCK_SIZE: usize = 128;
const DESCRIPTORS: [usize; 4] = [54, 72, 90, 108];
const DESCRIPTOR_SIZE: usize = 18;
const SERIAL_TAG: u8 = 0xff;
const NAME_TAG: u8 = 0xfc;

/// What display tools tell monitors apart by.
#[derive(Debug, Clone, PartialEq)]
pub struct Identity {
    pub make: String,
    pub model: String,
    pub serial: Option<String>,
}

impl Identity {
    pub fn unknown() -> Self {
        Self {
            make: "Unknown".into(),
            model: "Unknown".into(),
            serial: None,
        }
    }

    /// `None` when `edid` is not an EDID block. `makers` is the text of
    /// [`MAKERS`].
    pub fn from_edid(edid: &[u8], makers: &str) -> Option<Self> {
        let block = edid.get(..BLOCK_SIZE)?;
        if !block.starts_with(&HEADER) {
            return None;
        }
        let product = u16::from_le_bytes([block[10], block[11]]);
        let serial = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);
        Some(Self {
            make: maker(u16::from_be_bytes([block[8], block[9]]), makers),
            model: text(block, NAME_TAG).unwrap_or_else(|| format!("0x{product:04X}")),
            serial: text(block, SERIAL_TAG)
                .or_else(|| (serial != 0).then(|| format!("0x{serial:08X}"))),
        })
    }
}

/// The maker's name, or without one its three letters, which are packed in five
/// bits each with A as 1.
fn maker(id: u16, makers: &str) -> String {
    let letters = [id >> 10, id >> 5, id].map(|bits| (bits & 0x1f) as u8);
    if !letters.iter().all(|letter| (1..=26).contains(letter)) {
        return "Unknown".into();
    }
    let code: String = letters
        .iter()
        .map(|letter| char::from(b'A' + letter - 1))
        .collect();
    let name = makers
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .find(|(letters, _)| *letters == code)
        .map(|(_, name)| name.trim().to_string());
    name.filter(|name| !name.is_empty()).unwrap_or(code)
}

/// The text of the descriptor with `tag`. It ends with a newline, and only
/// printable characters are kept: a NUL cannot be sent over Wayland.
fn text(block: &[u8], tag: u8) -> Option<String> {
    let descriptor = DESCRIPTORS
        .iter()
        .map(|&start| &block[start..start + DESCRIPTOR_SIZE])
        .find(|descriptor| descriptor[..3] == [0, 0, 0] && descriptor[3] == tag)?;
    let text: String = descriptor[5..]
        .iter()
        .take_while(|&&byte| byte != b'\n')
        .filter(|byte| (b' '..=b'~').contains(byte))
        .map(|&byte| char::from(byte))
        .collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAMES: &str = "AAA\tAvolites Ltd\nDEL\tDell Inc.\n";

    fn block() -> [u8; BLOCK_SIZE] {
        let mut block = [0; BLOCK_SIZE];
        block[..8].copy_from_slice(&HEADER);
        // DEL
        block[8..10].copy_from_slice(&[0x10, 0xac]);
        block[10..12].copy_from_slice(&[0xb1, 0x41]);
        block[12..16].copy_from_slice(&[0x4c, 0x30, 0x30, 0x30]);
        block
    }

    fn describe(block: &mut [u8; BLOCK_SIZE], at: usize, tag: u8, text: &[u8]) {
        block[at + 3] = tag;
        block[at + 5..at + 5 + text.len()].copy_from_slice(text);
    }

    #[test]
    fn a_monitor_with_a_name_and_serial() {
        let mut block = block();
        describe(&mut block, 72, SERIAL_TAG, b"8YB0V83\n     ");
        describe(&mut block, 90, NAME_TAG, b"DELL U2720Q\n ");
        assert_eq!(
            Identity::from_edid(&block, NAMES),
            Some(Identity {
                make: "Dell Inc.".into(),
                model: "DELL U2720Q".into(),
                serial: Some("8YB0V83".into()),
            })
        );
    }

    #[test]
    fn the_letters_stand_in_for_an_unknown_maker() {
        for makers in ["", "AAA\tAvolites Ltd\n", "DEL\t\n", "DEL"] {
            let identity = Identity::from_edid(&block(), makers).unwrap();
            assert_eq!(identity.make, "DEL", "{makers:?}");
        }
    }

    #[test]
    fn numbers_stand_in_for_missing_texts() {
        let identity = Identity::from_edid(&block(), NAMES).unwrap();
        assert_eq!(identity.model, "0x41B1");
        assert_eq!(identity.serial.as_deref(), Some("0x3030304C"));
    }

    #[test]
    fn unprintable_text_is_dropped() {
        let mut block = block();
        block[8..16].fill(0);
        describe(&mut block, 54, NAME_TAG, b"\0A\xffB\n");
        let identity = Identity::from_edid(&block, NAMES).unwrap();
        assert_eq!(identity.make, "Unknown");
        assert_eq!(identity.model, "AB");
        assert_eq!(identity.serial, None);
    }

    #[test]
    fn not_an_edid() {
        assert_eq!(Identity::from_edid(&[], NAMES), None);
        assert_eq!(Identity::from_edid(&[0; BLOCK_SIZE], NAMES), None);
        assert_eq!(Identity::from_edid(&block()[..100], NAMES), None);
    }
}
