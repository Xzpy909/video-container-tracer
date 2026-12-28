//! The tables that tell what is in a transport stream: which programs there are
//! (PAT), what each consists of (PMT), and what they are called (SDT).

use crate::Descriptor;

/// Puts the sections of tables together from the packets of a PID.
#[derive(Default)]
pub(crate) struct Sections {
    data: Vec<u8>,
    is_started: bool,
}

/// Sections have at most this size.
const MAX_SECTION: usize = 4096;

impl Sections {
    /// Takes the contents of a packet, and gives each section that is complete
    /// and not damaged to `found`.
    pub fn push(&mut self, payload: &[u8], is_start: bool, mut found: impl FnMut(&[u8])) {
        if !is_start {
            self.add(payload, &mut found);
            return;
        }
        let Some((&pointer, rest)) = payload.split_first() else {
            return;
        };
        let Some((end, start)) = rest.split_at_checked(pointer.into()) else {
            self.reset();
            return;
        };
        self.add(end, &mut found);
        self.data.clear();
        self.is_started = true;
        self.add(start, &mut found);
    }

    /// Forgets a section that has started, because something is missing.
    pub fn reset(&mut self) {
        self.data.clear();
        self.is_started = false;
    }

    fn add(&mut self, data: &[u8], found: &mut impl FnMut(&[u8])) {
        if !self.is_started {
            return;
        }
        self.data.extend(data);
        let mut from = 0;
        while let Some(&[id, high, low]) = self.data.get(from..from + 3) {
            let size = 3 + usize::from(u16::from_be_bytes([high & 15, low]));
            if id == 0xff || size > MAX_SECTION {
                // The rest of the packet is filled up.
                self.reset();
                return;
            }
            let Some(section) = self.data.get(from..from + size) else {
                break;
            };
            if crc32(section) == 0 {
                found(section);
            }
            from += size;
        }
        self.data.drain(..from);
    }
}

/// The CRC-32 of MPEG. It is 0 for data together with its checksum.
pub(crate) fn crc32(data: &[u8]) -> u32 {
    data.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte) << 24, |crc, _| {
            crc << 1 ^ (0x04c1_1db7 & (crc >> 31).wrapping_neg())
        })
    })
}

/// Number that a table is for, and its contents. `None` for one that is not
/// valid yet, or that is not of this kind.
fn table(section: &[u8], id: u8) -> Option<(u16, &[u8])> {
    let contents = section.get(8..section.len().checked_sub(4)?)?;
    let is_valid = section[0] == id && section[1] & 0x80 != 0 && section[5] & 1 != 0;
    let number = u16::from_be_bytes([section[3], section[4]]);
    is_valid.then_some((number, contents))
}

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at + 2)?;
    Some(u16::from_be_bytes([bytes[0], bytes[1]]))
}

/// Takes `count` bytes away from the start.
fn take<'a>(data: &mut &'a [u8], count: usize) -> Option<&'a [u8]> {
    let (first, rest) = data.split_at_checked(count)?;
    *data = rest;
    Some(first)
}

/// Reads the PAT: numbers of programs, and the PIDs of their PMTs.
pub(crate) fn programs(section: &[u8]) -> Option<Vec<(u16, u16)>> {
    let (_, contents) = table(section, 0)?;
    let entries = contents.chunks_exact(4).filter_map(|entry| {
        let number = u16_at(entry, 0)?;
        Some((number, u16_at(entry, 2)? & 0x1fff))
    });
    // Number 0 is for the network.
    Some(entries.filter(|&(number, _)| number != 0).collect())
}

/// What a PMT says about a program.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ProgramMap {
    pub number: u16,
    pub descriptors: Vec<Descriptor>,
    pub streams: Vec<StreamEntry>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct StreamEntry {
    pub kind: u8,
    pub pid: u16,
    pub descriptors: Vec<Descriptor>,
}

impl ProgramMap {
    pub fn parse(section: &[u8]) -> Option<ProgramMap> {
        let (number, mut rest) = table(section, 2)?;
        let start = take(&mut rest, 4)?;
        let size = usize::from(u16_at(start, 2)? & 0xfff);
        let mut map = ProgramMap {
            number,
            descriptors: descriptors(take(&mut rest, size)?),
            streams: Vec::new(),
        };
        while let Some(entry) = take(&mut rest, 5) {
            let size = usize::from(u16_at(entry, 3)? & 0xfff);
            let size = size.min(rest.len());
            map.streams.push(StreamEntry {
                kind: entry[0],
                pid: u16_at(entry, 1)? & 0x1fff,
                descriptors: descriptors(take(&mut rest, size)?),
            });
        }
        Some(map)
    }
}

/// Reads descriptors up to where they are damaged.
pub(crate) fn descriptors(mut data: &[u8]) -> Vec<Descriptor> {
    let mut found = Vec::new();
    while let Some(header) = take(&mut data, 2) {
        let Some(contents) = take(&mut data, header[1].into()) else {
            break;
        };
        found.push(Descriptor {
            tag: header[0],
            data: contents.to_vec(),
        });
    }
    found
}

/// Name and provider of a program.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Service {
    pub number: u16,
    pub name: Option<String>,
    pub provider: Option<String>,
}

/// Reads the SDT for this transport stream (ETSI EN 300 468).
pub(crate) fn services(section: &[u8]) -> Option<Vec<Service>> {
    let (_, mut rest) = table(section, 0x42)?;
    take(&mut rest, 3)?;
    let mut found = Vec::new();
    while let Some(entry) = take(&mut rest, 5) {
        let size = usize::from(u16_at(entry, 3)? & 0xfff);
        let size = size.min(rest.len());
        let all = descriptors(take(&mut rest, size)?);
        let Some(service) = all.iter().find(|descriptor| descriptor.tag == 0x48) else {
            continue;
        };
        // The kind of service comes first.
        let mut data = service.data.get(1..).unwrap_or(&[]);
        let mut next = || {
            let size = take(&mut data, 1)?[0];
            Some(text(take(&mut data, size.into())?)).filter(|text| !text.is_empty())
        };
        found.push(Service {
            number: u16_at(entry, 0)?,
            provider: next(),
            name: next(),
        });
    }
    Some(found)
}

/// Decodes text. Its first byte can tell the character set.
fn text(data: &[u8]) -> String {
    let latin = |data: &[u8]| data.iter().map(|&byte| char::from(byte)).collect();
    let text: String = match data {
        [0x15, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        [0x11, rest @ ..] => {
            let units = rest.chunks_exact(2);
            let units = units.map(|unit| u16::from_be_bytes([unit[0], unit[1]]));
            char::decode_utf16(units)
                .map(|c| c.unwrap_or('\u{fffd}'))
                .collect()
        }
        // ISO 8859-1.
        [0x10, 0, 1, rest @ ..] => latin(rest),
        [0x10, _, _, rest @ ..] | [1..0x20, rest @ ..] | rest => {
            // The usual one is ISO 6937. It and the others are only like ASCII in
            // their first half.
            let known = |&byte: &u8| match byte {
                0x20..=0x7e => char::from(byte),
                0..0x20 | 0x7f..0xa0 => '\0',
                _ => '\u{fffd}',
            };
            rest.iter().map(known).collect()
        }
    };
    // Emphasis, line breaks and the like.
    text.chars().filter(|c| !c.is_control()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_checksum(mut section: Vec<u8>) -> Vec<u8> {
        let size = section.len() + 4 - 3;
        section[1] = 0xb0 | (size >> 8) as u8;
        section[2] = size as u8;
        let crc = crc32(&section);
        section.extend(crc.to_be_bytes());
        section
    }

    fn pat() -> Vec<u8> {
        with_checksum(vec![
            0, 0, 0, 0, 1, 0xc1, 0, 0, 0, 0, 0xe0, 0x10, 0, 7, 0xe1, 0,
        ])
    }

    #[test]
    fn program_association() {
        assert_eq!(programs(&pat()), Some(vec![(7, 0x100)]));
        assert_eq!(ProgramMap::parse(&pat()), None);
        for end in 0..pat().len() {
            programs(&pat()[..end]);
        }
    }

    #[test]
    fn sections_over_several_packets() {
        let mut data = [pat(), pat(), pat()].concat();
        data.extend([0xff; 9]);
        for size in 1..data.len() {
            let mut sections = Sections::default();
            let mut count = 0;
            let mut found = |section: &[u8]| {
                assert_eq!(section, pat());
                count += 1;
            };
            // The end of another one that is cut off comes first.
            let mut first = vec![2, 1, 2];
            first.extend(&data[..size]);
            sections.push(&first, true, &mut found);
            for part in data[size..].chunks(size) {
                sections.push(part, false, &mut found);
            }
            assert_eq!(count, 3, "{size}");
        }
    }

    #[test]
    fn damaged_sections_are_left_out() {
        let mut data = pat();
        data[13] ^= 1;
        data.insert(0, 0);
        Sections::default().push(&data, true, |_| panic!("wrong checksum"));
    }

    #[test]
    fn names() {
        assert_eq!(text(b"Moonforge"), "Moonforge");
        assert_eq!(text(b"\x15Moonf\xc3\xb6rge"), "Moonf\u{f6}rge");
        assert_eq!(text(b"\x10\x00\x01Moonf\xf6rge"), "Moonf\u{f6}rge");
        assert_eq!(text(b"\x11\x00M\x04\x16"), "M\u{416}");
        assert_eq!(text(b"\x05\x86Moon\x87"), "Moon");
        assert_eq!(text(b""), "");
    }
}
