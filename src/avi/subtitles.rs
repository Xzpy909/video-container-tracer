//! Subtitles in AVI: XSUB of DivX, and files in a `GAB2` chunk.

use crate::windows::{text, u16_at, u32_at};

/// How long the times at the start of XSUB are.
pub(super) const XSUB_TIMES: usize = 27;

/// When a subtitle of XSUB starts and ends, in nanoseconds. Its text is like
/// `[00:00:05.120-00:00:07.000]`.
pub(super) fn xsub_times(data: &[u8]) -> Option<(i64, i64)> {
    let text = data.get(..XSUB_TIMES)?;
    if text[0] != b'[' || text[13] != b'-' || text[26] != b']' {
        return None;
    }
    let time = |text: &[u8]| {
        let mut time = 0;
        for (at, &byte) in text.iter().enumerate() {
            // The value of a digit in milliseconds, or none for a separator.
            const VALUES: [i64; 12] = [
                36_000_000, 3_600_000, 0, 600_000, 60_000, 0, 10_000, 1000, 0, 100, 10, 1,
            ];
            match (VALUES[at], char::from(byte).to_digit(10)) {
                (0, None) => {}
                (value @ 1.., Some(digit)) => time += value * i64::from(digit),
                _ => return None,
            }
        }
        Some(time * 1_000_000)
    };
    Some((time(&text[1..13])?, time(&text[14..26])?))
}

/// Reads the header of a chunk with a subtitle file. Returns the name of the
/// subtitles, and where the file starts.
pub(super) fn file(data: &[u8]) -> Option<(Option<String>, usize)> {
    const START: &[u8] = b"GAB2\0";
    if !data.starts_with(START) || u16_at(data, 5)? != 2 {
        return None;
    }
    let size = u32_at(data, 7)? as usize;
    let name = data.get(11..11usize.checked_add(size)?)?;
    // It has 16 bits per letter, but some programs do not know.
    let name = match name.get(1) {
        Some(0) => {
            let units = name.chunks_exact(2);
            let units = units.map(|unit| u16::from_le_bytes([unit[0], unit[1]]));
            let units: Vec<u16> = units.take_while(|&unit| unit != 0).collect();
            Some(String::from_utf16_lossy(&units)).filter(|name| !name.is_empty())
        }
        _ => text(name),
    };
    // Another type and the size of the file.
    Some((name, 11 + size + 6))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        let times = xsub_times(b"[01:02:03.004-11:00:00.500]rest").unwrap();
        assert_eq!(times, (3_723_004_000_000, 39_600_500_000_000));
        assert_eq!(xsub_times(b"[01:02:03.004-11:00:00.50"), None);
        assert_eq!(xsub_times(b"[01:02:03.0x4-11:00:00.500]"), None);
    }

    #[test]
    fn names_of_files() {
        let mut data = b"GAB2\0\x02\0\x06\0\0\0F\0r\0\0\0\x04\0\x03\0\0\0".to_vec();
        data.extend(b"1\n0");
        let (name, start) = file(&data).unwrap();
        assert_eq!(name.as_deref(), Some("Fr"));
        assert_eq!(&data[start..], b"1\n0");
    }
}
