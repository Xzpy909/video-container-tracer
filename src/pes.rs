//! Headers of PES packets, which carry the contents of the tracks (ISO/IEC
//! 13818-1, clause 2.4.3.6).

/// What the header of a PES packet says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct PesHeader {
    /// When to present what starts in it, in units of 1/90000 seconds.
    pub presentation: Option<u64>,
    pub decoding: Option<u64>,
    /// Tells apart what is mixed in one stream.
    pub extension: Option<u8>,
    /// Whether the contents are encrypted.
    pub is_scrambled: bool,
    /// Size of the contents after the header, or `None` up to the next one.
    pub size: Option<usize>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// The header, and how long it is.
    Header(PesHeader, usize),
    /// It continues after the data.
    Incomplete,
    Invalid,
}

/// Reads the header at the start of the data.
pub(crate) fn parse(data: &[u8]) -> Parsed {
    let prefix = &data[..data.len().min(3)];
    if !prefix.iter().zip(&[0, 0, 1]).all(|(a, b)| a == b) {
        return Parsed::Invalid;
    }
    let Some(&[.., id, high, low]) = data.get(..6) else {
        return Parsed::Incomplete;
    };
    let length = usize::from(u16::from_be_bytes([high, low]));
    let mut header = PesHeader::default();
    // Padding.
    if id == 0xbe {
        return Parsed::Invalid;
    }
    // These have no more header: program stream map and directory, private stream
    // 2, ECM, EMM, DSM-CC and H.222.1 type E.
    if matches!(id, 0xbc | 0xbf | 0xf0 | 0xf1 | 0xf2 | 0xf8 | 0xff) {
        header.size = Some(length);
        return Parsed::Header(header, 6);
    }
    let Some(&[_, flags, rest]) = data.get(6..9) else {
        return Parsed::Incomplete;
    };
    if data[6] >> 6 != 2 {
        return Parsed::Invalid;
    }
    header.is_scrambled = data[6] & 0x30 != 0;
    let end = 9 + usize::from(rest);
    let Some(fields) = data.get(9..end) else {
        return Parsed::Incomplete;
    };
    if length > 0 {
        // A header longer than the packet leaves nothing.
        header.size = Some((length + 6).saturating_sub(end));
    }
    if flags & 0x80 != 0 {
        header.presentation = fields.get(..5).and_then(timestamp);
    }
    if flags & 0xc0 == 0xc0 {
        header.decoding = fields.get(5..10).and_then(timestamp);
    }
    header.extension = extension(flags, fields);
    Parsed::Header(header, end)
}

/// Nanoseconds between two times in the file. These have 33 bits, and start
/// again from 0 after about 26 hours. The first may be up to 3 hours earlier.
pub(crate) fn nanoseconds(time: u64, start: u64) -> i64 {
    const RANGE: i64 = 1 << 33;
    let mut ticks = (time as i64 - start as i64).rem_euclid(RANGE);
    if ticks >= RANGE / 8 * 7 {
        ticks -= RANGE;
    }
    // 100000 / 9 nanoseconds each, rounded.
    (ticks * 200_000 + 9).div_euclid(18)
}

/// 33 bits in 5 bytes, with marker bits between them. The data must have all 5.
pub(crate) fn timestamp(data: &[u8]) -> Option<u64> {
    if data[0] & data[2] & data[4] & 1 == 0 {
        return None;
    }
    let byte = |index: usize| u64::from(data[index]);
    let high = byte(0) >> 1 & 7;
    Some(high << 30 | byte(1) << 22 | byte(2) >> 1 << 15 | byte(3) << 7 | byte(4) >> 1)
}

/// `stream_id_extension`, which is at the very end.
fn extension(flags: u8, fields: &[u8]) -> Option<u8> {
    let sizes = [
        (0xc0, 5),
        (0x40, 5),
        (0x20, 6),
        (0x10, 3),
        (8, 1),
        (4, 1),
        (2, 2),
    ];
    if flags & 1 == 0 {
        return None;
    }
    let mut position = 0;
    for (index, (bit, size)) in sizes.into_iter().enumerate() {
        let is_there = match index {
            0 => flags & 0x80 != 0,
            1 => flags & 0xc0 == 0xc0,
            _ => flags & bit != 0,
        };
        position += if is_there { size } else { 0 };
    }
    let more = *fields.get(position)?;
    position += 1;
    if more & 0x80 != 0 {
        position += 16;
    }
    if more & 0x40 != 0 {
        position += 1 + usize::from(*fields.get(position)?);
    }
    if more & 0x20 != 0 {
        position += 2;
    }
    if more & 0x10 != 0 {
        position += 2;
    }
    if more & 1 == 0 || fields.get(position)? & 0x7f == 0 {
        return None;
    }
    let extension = *fields.get(position + 1)?;
    (extension & 0x80 == 0).then_some(extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_wrap_around() {
        let end = 1 << 33;
        assert_eq!(nanoseconds(90_000, 0), 1_000_000_000);
        assert_eq!(nanoseconds(1, 0), 11_111);
        assert_eq!(nanoseconds(0, 2), -22_222);
        assert_eq!(nanoseconds(89_999, end - 1), 1_000_000_000);
        assert_eq!(nanoseconds(end - 90_000, 0), -1_000_000_000);
        // 20 hours.
        assert_eq!(nanoseconds(6_480_000_000, 0), 72_000_000_000_000);
    }

    #[test]
    fn times_and_extension() {
        let time = |start: u8, time: u64| {
            let part = |shift: u32| (time >> shift) as u8;
            [
                start << 4 | (part(30) & 7) << 1 | 1,
                part(22),
                part(14) | 1,
                part(7),
                part(0) << 1 | 1,
            ]
        };
        let mut data = vec![0, 0, 1, 0xfd, 0, 30, 0x80, 0xc1, 13];
        data.extend(time(3, 0x1_2345_6789));
        data.extend(time(1, 0x1_ffff_ffff));
        data.extend([0x0f, 0x81, 0x76]);
        let expected = PesHeader {
            presentation: Some(0x1_2345_6789),
            decoding: Some(0x1_ffff_ffff),
            extension: Some(0x76),
            size: Some(14),
            is_scrambled: false,
        };
        assert_eq!(parse(&data), Parsed::Header(expected, 22));
        for end in 0..data.len() {
            assert_eq!(parse(&data[..end]), Parsed::Incomplete);
        }
        data[2] = 2;
        assert_eq!(parse(&data), Parsed::Invalid);
    }
}
