//! H.264, HEVC and VVC that are stored as in MP4: with the size before each NAL
//! unit instead of start codes, and with the parameter sets in a configuration.

use crate::bits::Bits;
use crate::{Codec, Track};

const START: [u8; 4] = [0, 0, 0, 1];

/// How many bytes the sizes have.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Lengths(usize);

impl Lengths {
    /// If the configuration of a track with H.264 is as in MP4, converts it to NAL
    /// units with start codes.
    pub fn find(track: &mut Track) -> Option<Lengths> {
        let config = track.config.as_ref();
        let config =
            config.filter(|config| track.codec == Codec::H264 && config[..].starts_with(&[1]))?;
        let (lengths, units) = Lengths::parse(track.codec, config)?;
        track.config = Some(units);
        Some(lengths)
    }

    /// Reads a configuration (ISO/IEC 14496-15). Also returns the NAL units in it,
    /// with start codes.
    pub fn parse(codec: Codec, config: &[u8]) -> Option<(Lengths, Vec<u8>)> {
        let mut units = Vec::new();
        let size = match codec {
            Codec::H264 => {
                let mut rest = config.get(5..)?;
                for mask in [31, 255] {
                    let (&count, after) = rest.split_first()?;
                    rest = add_units((count & mask).into(), after, &mut units)?;
                }
                config[4]
            }
            Codec::Hevc => {
                let (&arrays, mut rest) = config.get(22..)?.split_first()?;
                for _ in 0..arrays {
                    let (&[_, high, low], after) = rest.split_first_chunk()?;
                    rest = add_units(u16::from_be_bytes([high, low]), after, &mut units)?;
                }
                config[21]
            }
            Codec::Vvc => {
                let (&arrays, mut rest) = config.get(vvc_header(config)?..)?.split_first()?;
                for _ in 0..arrays {
                    let (&kind, after) = rest.split_first()?;
                    // There is only one of these.
                    let is_single = matches!(kind & 31, 12 | 13);
                    let (count, after) = match is_single {
                        true => (1, after),
                        false => {
                            let (&count, after) = after.split_first_chunk()?;
                            (u16::from_be_bytes(count), after)
                        }
                    };
                    rest = add_units(count, after, &mut units)?;
                }
                config[0] >> 1
            }
            _ => return None,
        };
        Some((Lengths(usize::from(size & 3) + 1), units))
    }

    /// Whether the data consists of units with sizes, up to its end.
    fn fits(&self, mut data: &[u8]) -> bool {
        while let Some((size, after)) = data.split_at_checked(self.0) {
            match after.get(number(size)..) {
                Some(rest) if !rest.is_empty() => data = rest,
                rest => return rest.is_some(),
            }
        }
        false
    }

    /// Replaces the sizes. If this is not possible, the data stays as it is.
    pub fn convert(&self, data: Vec<u8>) -> Vec<u8> {
        // A size of 256 to 511 looks like a start code too.
        let has_start = data.starts_with(&START) || data.starts_with(&START[1..]);
        if has_start && !self.fits(&data) {
            return data;
        }
        let mut out = Vec::with_capacity(data.len() + 16);
        let mut rest = &data[..];
        while let Some((size, after)) = rest.split_at_checked(self.0).filter(|_| !rest.is_empty()) {
            let size = number(size);
            // The last one can be cut off.
            let (unit, after) = after.split_at(size.min(after.len()));
            out.extend(START);
            out.extend(unit);
            rest = after;
        }
        if out.is_empty() { data } else { out }
    }
}

fn number(bytes: &[u8]) -> usize {
    let bytes = bytes.iter();
    bytes.fold(0, |number, &byte| number << 8 | usize::from(byte))
}

/// Takes NAL units that have their size in 16 bits before them. Returns what comes
/// after them.
fn add_units<'a>(count: u16, mut rest: &'a [u8], units: &mut Vec<u8>) -> Option<&'a [u8]> {
    for _ in 0..count {
        let (&size, after) = rest.split_first_chunk()?;
        let (unit, after) = after.split_at_checked(u16::from_be_bytes(size).into())?;
        units.extend(START);
        units.extend(unit);
        rest = after;
    }
    Some(rest)
}

/// The size of what comes before the NAL units in the configuration of VVC.
fn vvc_header(config: &[u8]) -> Option<usize> {
    let has_profile = config.first()? & 1 == 1;
    if !has_profile {
        return Some(1);
    }
    let mut bits = Bits::new(&config[1..]);
    bits.skip(9)?;
    let layers = bits.read(3)?;
    bits.skip(12 + 2)?;
    let constraints = bits.read(6)? as usize;
    // Start of the levels of sublayers.
    let mut size = 1 + 4 + 2 + constraints;
    if layers > 1 {
        let flags = config.get(size)?;
        let count = (0..layers - 1).filter(|layer| flags << layer & 0x80 != 0);
        size += 1 + count.count();
    }
    let profiles = usize::from(*config.get(size)?);
    // Then the largest size of pictures and the frame rate.
    Some(size + 1 + 4 * profiles + 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_become_start_codes() {
        let mut track = Track {
            codec: Codec::H264,
            config: Some(vec![1, 66, 0, 10, 0xfd, 0xe1, 0, 2, 0x67, 7, 1, 0, 1, 0x68]),
            ..Track::default()
        };
        let lengths = Lengths::find(&mut track).unwrap();
        assert_eq!(
            track.config().unwrap(),
            [0, 0, 0, 1, 0x67, 7, 0, 0, 0, 1, 0x68]
        );
        let data = lengths.convert(vec![0, 1, 9, 0, 3, 0x65, 5, 5]);
        assert_eq!(data, [0, 0, 0, 1, 9, 0, 0, 0, 1, 0x65, 5, 5]);
        assert_eq!(lengths.convert(data.clone()), data);
    }

    #[test]
    fn sizes_that_look_like_start_codes() {
        let unit = [0x41; 0x141];
        for (size, count) in [(&[0, 0, 1, 0x41][..], 4), (&[0, 0, 1], 3)] {
            let unit = &unit[..if count == 4 { 0x141 } else { 1 }];
            let data = [size, unit, size, unit].concat();
            let expected = [&START[..], unit, &START, unit].concat();
            assert_eq!(Lengths(count).convert(data), expected);
        }
        let data = [&[0, 0, 1][..], &unit].concat();
        assert_eq!(
            Lengths(4).convert([&data[..], &[9, 9]].concat())[..4],
            [0, 0, 1, 0x41]
        );
    }

    #[test]
    fn configurations_of_other_codecs() {
        let units = [0x20, 0, 1, 0, 2, 0x40, 1, 0x21, 0, 1, 0, 1, 0x42];
        let expected = [0, 0, 0, 1, 0x40, 1, 0, 0, 0, 1, 0x42];
        let hevc = [&[1; 21][..], &[0xff, 2], &units].concat();
        let (lengths, found) = Lengths::parse(Codec::Hevc, &hevc).unwrap();
        assert_eq!((lengths.0, &found[..]), (4, &expected[..]));

        // A profile with three sublayers, one of which has a level, and one more
        // profile. The first array has no count.
        let mut vvc = vec![
            0xff, 0, 0x3f, 0xff, 1, 2, 0x33, 0, 0x40, 0x22, 1, 9, 9, 9, 9,
        ];
        vvc.extend([0, 64, 0, 48, 0, 25, 2, 0x8d, 0, 2, 0x40, 1]);
        vvc.extend(&units[7..]);
        let (lengths, found) = Lengths::parse(Codec::Vvc, &vvc).unwrap();
        assert_eq!((lengths.0, &found[..]), (4, &expected[..]));
        assert!(Lengths::parse(Codec::Vvc, &vvc[..vvc.len() - 1]).is_none());
    }
}
