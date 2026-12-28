//! The building blocks of MXF: a key of 16 bytes, a length, and a value.

use std::io::{Read, Seek};

use crate::Result;
use crate::source::Source;

/// A key, or a label that tells what something is.
pub(super) type Label = [u8; 16];

/// What all keys of SMPTE start with.
pub(super) const PREFIX: [u8; 4] = [6, 0x0e, 0x2b, 0x34];

/// The size of a key and the longest length.
const MAX_HEADER: usize = 16 + 9;

pub(super) fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*data.get(at..)?.first_chunk()?))
}

pub(super) fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*data.get(at..)?.first_chunk()?))
}

pub(super) fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(*data.get(at..)?.first_chunk()?))
}

/// What a key is for, as far as it matters here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Partition,
    /// The list of tags at the start of the header metadata.
    Primer,
    /// A set of the header metadata.
    Set,
    Index,
    /// The list of all partitions at the end.
    RandomIndex,
    Fill,
    /// What comes before the pictures and sound of an edit unit.
    System,
    /// Pictures, sound or data.
    Essence,
    /// The same, but encrypted.
    Encrypted,
    Unknown,
}

pub(super) fn kind_of(key: &Label) -> Kind {
    if !key.starts_with(&PREFIX) {
        return Kind::Unknown;
    }
    // The version does not matter.
    match (key[4], key[5], &key[8..]) {
        (2, 5, [0x0d, 1, 2, 1, 1, 2..=4, ..]) => Kind::Partition,
        (2, 5, [0x0d, 1, 2, 1, 1, 5, ..]) => Kind::Primer,
        (2, 5, [0x0d, 1, 2, 1, 1, 0x11, ..]) => Kind::RandomIndex,
        (2, _, [0x0d, 1, 2, 1, 1, 0x10, ..]) => Kind::Index,
        (2, 4, [0x0d, 1, 3, 1, 2, 0x7e, ..]) => Kind::Encrypted,
        (2, _, [0x0d, 1, 3, 1, 4 | 0x14, ..]) => Kind::System,
        (2, 0x53, _) => Kind::Set,
        (1, 1, [3, 1, 2, 0x10, ..]) => Kind::Fill,
        (1, 2, _) => Kind::Essence,
        _ => Kind::Unknown,
    }
}

/// Where a key, its length and its value are.
#[derive(Debug, Clone, Copy)]
pub(super) struct Klv {
    pub key: Label,
    /// Where the key starts.
    pub offset: u64,
    /// Where the value starts.
    pub value: u64,
    pub length: u64,
}

impl Klv {
    /// Reads a key and a length from the start of some data that is at a place in
    /// the file.
    pub fn parse(data: &[u8], offset: u64) -> Option<Klv> {
        Klv::parse_any(data, offset).filter(|klv| klv.key.starts_with(&PREFIX))
    }

    /// The same, also for keys that are not from SMPTE. Avid has some of these in the
    /// header metadata.
    pub fn parse_any(data: &[u8], offset: u64) -> Option<Klv> {
        let key: Label = *data.first_chunk()?;
        let first = *data.get(16)?;
        let (count, length) = match first {
            0..=0x7f => (0, first.into()),
            0x81..=0x88 => {
                let count = usize::from(first & 0x7f);
                let bytes = data.get(17..17 + count)?.iter();
                (
                    count,
                    bytes.fold(0, |sum, &byte| sum << 8 | u64::from(byte)),
                )
            }
            _ => return None,
        };
        Some(Klv {
            key,
            offset,
            value: offset + 17 + count as u64,
            length,
        })
    }

    /// Reads what is at a place in the file. Returns `None` if that is not a key.
    pub fn read<R: Read + Seek>(source: &mut Source<R>, offset: u64) -> Result<Option<Klv>> {
        let mut data = [0; MAX_HEADER];
        if offset >= source.length() {
            return Ok(None);
        }
        let count = source.read_at(offset, &mut data)?;
        Ok(Klv::parse(&data[..count], offset))
    }

    pub fn kind(&self) -> Kind {
        kind_of(&self.key)
    }

    pub fn end(&self) -> u64 {
        self.value.saturating_add(self.length)
    }

    /// The last 4 bytes, which are the number of the track for pictures and sound.
    pub fn number(&self) -> u32 {
        u32_at(&self.key, 12).unwrap_or(0)
    }
}

/// Reads up to `size` bytes, or less if the file ends before that.
pub(super) fn read<R: Read + Seek>(
    source: &mut Source<R>,
    from: u64,
    size: u64,
) -> Result<Vec<u8>> {
    let size = size.min(source.length().saturating_sub(from));
    let mut data = vec![0; size as usize];
    let count = source.read_at(from, &mut data)?;
    data.truncate(count);
    Ok(data)
}

/// Finds the next key that is known here, for going on after damage.
pub(super) fn find_key<R: Read + Seek>(
    source: &mut Source<R>,
    mut from: u64,
    end: u64,
) -> Result<Option<Klv>> {
    const PART: u64 = 64 << 10;
    while from < end {
        let data = read(source, from, (end - from).min(PART))?;
        let mut at = 0;
        while let Some(found) = data[at..].windows(4).position(|bytes| bytes == PREFIX) {
            at += found;
            let klv = match data.len() - at < MAX_HEADER {
                true => Klv::read(source, from + at as u64)?,
                false => Klv::parse(&data[at..], from + at as u64),
            };
            let is_known = |klv: &Klv| klv.kind() != Kind::Unknown && klv.end() <= end;
            if let Some(klv) = klv.filter(is_known) {
                return Ok(Some(klv));
            }
            at += 1;
        }
        if data.len() < PART as usize {
            break;
        }
        // A key can be in both parts.
        from += PART - 3;
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths() {
        let mut data = PREFIX.to_vec();
        data.resize(16, 1);
        for (length, size, value) in [
            (&[5][..], 5, 17),
            (&[0x83, 0, 1, 2], 258, 20),
            (&[0x88, 0, 0, 0, 0, 0, 0, 0, 9], 9, 25),
        ] {
            let klv = Klv::parse(&[&data, length].concat(), 100).unwrap();
            assert_eq!((klv.length, klv.value), (size, 100 + value));
        }
        for length in [&[0x80][..], &[0x89], &[0x83, 0], &[]] {
            assert!(Klv::parse(&[&data, length].concat(), 0).is_none());
        }
    }
}
