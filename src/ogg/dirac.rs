//! The sequence header of Dirac (Dirac Specification, section 10), as far as it
//! tells the size and the speed.

use super::codecs::Rate;
use crate::VideoInfo;
use crate::bits::Bits;

/// The header before each unit, which starts with `BBCD`.
const UNIT: usize = 13;

/// Pictures in some seconds, from number 1 on.
const RATES: [(u32, u32); 10] = [
    (24000, 1001),
    (24, 1),
    (25, 1),
    (30000, 1001),
    (30, 1),
    (50, 1),
    (60000, 1001),
    (60, 1),
    (15000, 1001),
    (25, 2),
];

/// Shapes of pixels, from number 1 on.
const ASPECTS: [(u32, u32); 6] = [(1, 1), (10, 11), (12, 11), (40, 33), (16, 11), (4, 3)];

/// Width, height, and the numbers of the speed and the shape for each format.
const FORMATS: [(u32, u32, usize, usize); 23] = [
    (640, 480, 1, 1),
    (176, 120, 9, 2),
    (176, 144, 10, 3),
    (352, 240, 9, 2),
    (352, 288, 10, 3),
    (704, 480, 9, 2),
    (704, 576, 10, 3),
    (720, 480, 4, 2),
    (720, 576, 3, 3),
    (1280, 720, 7, 1),
    (1280, 720, 6, 1),
    (1920, 1080, 4, 1),
    (1920, 1080, 3, 1),
    (1920, 1080, 7, 1),
    (1920, 1080, 6, 1),
    (2048, 1080, 2, 1),
    (4096, 2160, 2, 1),
    (3840, 2160, 7, 1),
    (3840, 2160, 6, 1),
    (7680, 4320, 7, 1),
    (7680, 4320, 6, 1),
    (1920, 1080, 1, 1),
    (720, 486, 4, 2),
];

/// The types of the units in a packet.
pub(super) fn units(packet: &[u8]) -> impl Iterator<Item = u8> {
    let mut rest = packet;
    std::iter::from_fn(move || {
        let unit = rest.get(..UNIT).filter(|unit| unit.starts_with(b"BBCD"))?;
        // The last one can have 0 as its size.
        let size = u32::from_be_bytes([unit[5], unit[6], unit[7], unit[8]]) as usize;
        rest = rest
            .get(size.max(UNIT)..)
            .filter(|_| size > 0)
            .unwrap_or(&[]);
        Some(unit[4])
    })
}

/// A number whose bits are mixed with those that tell its length.
fn number(bits: &mut Bits) -> Option<u32> {
    let mut value: u32 = 1;
    while !bits.flag()? {
        value = value.checked_mul(2)? | u32::from(bits.flag()?);
    }
    Some(value - 1)
}

/// Something that is either in a list, or told by two numbers.
fn fraction(bits: &mut Bits, usual: usize, list: &[(u32, u32)]) -> Option<(u32, u32)> {
    let usual = *list.get(usual - 1)?;
    if !bits.flag()? {
        return Some(usual);
    }
    match number(bits)? as usize {
        0 => Some((number(bits)?, number(bits)?)),
        index => list.get(index - 1).copied(),
    }
}

/// Reads the size, and how many pictures there are in a second.
pub(super) fn sequence(packet: &[u8]) -> Option<(VideoInfo, Rate)> {
    let mut bits = Bits::new(packet.get(UNIT..)?);
    // The version, the profile and the level.
    for _ in 0..4 {
        number(&mut bits)?;
    }
    let format = number(&mut bits)? as usize;
    let &(mut width, mut height, rate, aspect) = FORMATS.get(format)?;
    if bits.flag()? {
        (width, height) = (number(&mut bits)?, number(&mut bits)?);
    }
    // How colors are stored, and whether it is interlaced.
    for _ in 0..2 {
        if bits.flag()? {
            number(&mut bits)?;
        }
    }
    let rate = fraction(&mut bits, rate, &RATES)?;
    let aspect = fraction(&mut bits, aspect, &ASPECTS)?;
    let info = VideoInfo {
        width,
        height,
        pixel_aspect: Some(aspect).filter(|aspect| aspect.0 > 0 && aspect.1 > 0),
    };
    Some((info, Rate::new(rate.0.into(), rate.1.into())?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        // 1, 001, 011, 00001
        let mut bits = Bits::new(&[0b1001_0110, 0b0001_0000]);
        let numbers = [(); 4].map(|()| number(&mut bits).unwrap());
        assert_eq!(numbers, [0, 1, 2, 3]);
    }
}
