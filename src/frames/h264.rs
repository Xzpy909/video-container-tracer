//! The units of H.264 (ITU-T H.264), as far as they tell where pictures start.

use super::video::{Field, Role, Unit};
use crate::VideoInfo;
use crate::bits::{Bits, unescape};

/// The part of a slice header that is needed.
const SLICE_HEADER: usize = 32;

#[derive(Default)]
pub(super) struct Parser {
    /// By their numbers.
    sequences: [Option<Sequence>; 32],
    /// For each picture parameter set, its sequence parameter set.
    pictures: Vec<Option<u8>>,
    last: Option<Slice>,
    pub info: Option<VideoInfo>,
    /// Whether pictures are always shown in the order in which they are stored.
    pub is_in_order: bool,
}

/// What a sequence parameter set says about slice headers.
#[derive(Clone, Copy)]
struct Sequence {
    has_separate_planes: bool,
    frame_number_bits: u32,
    has_only_frames: bool,
}

/// What is the same in all slices of a picture.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Slice {
    picture_set: u32,
    frame_number: u32,
    /// Whether it is the bottom field, if it is a field.
    field: Option<bool>,
    is_reference: bool,
    is_idr: bool,
}

impl Parser {
    pub fn unit(&mut self, data: &[u8]) -> Unit {
        let header = Unit {
            role: Role::Header,
            ..Unit::default()
        };
        match data.first().map(|byte| byte & 31) {
            Some(1 | 2 | 5) => self.slice(data),
            Some(6) => Unit {
                is_key: has_recovery_point(&unescape(&data[1..], usize::MAX)),
                ..header
            },
            Some(7) => {
                self.sequence(&unescape(&data[1..], usize::MAX));
                header
            }
            Some(8) => {
                self.picture_set(&unescape(&data[1..], SLICE_HEADER));
                header
            }
            Some(9) => header,
            // Data partitions B and C.
            Some(3 | 4) => Unit {
                role: Role::Picture,
                ..Unit::default()
            },
            _ => Unit::default(),
        }
    }

    fn slice(&mut self, data: &[u8]) -> Unit {
        let is_idr = data[0] & 31 == 5;
        let contents = unescape(&data[1..], SLICE_HEADER);
        let mut bits = Bits::new(&contents);
        let first = bits.unsigned();
        let kind = bits.unsigned();
        let slice = self.slice_header(&mut bits, data[0]);
        // Without the parameter sets this is still a good sign.
        let is_new = match (&self.last, &slice) {
            (Some(last), Some(slice)) => first == Some(0) || last != slice,
            _ => first == Some(0),
        };
        self.last = slice;
        Unit {
            role: if is_new { Role::Start } else { Role::Picture },
            is_key: is_idr,
            is_intra: kind.is_some_and(|kind| matches!(kind % 5, 2 | 4)),
            field: slice.and_then(|slice| {
                Some(Field {
                    is_bottom: slice.field?,
                    frame: slice.frame_number,
                })
            }),
            ..Unit::default()
        }
    }

    /// Reads what comes after the type of the slice.
    fn slice_header(&self, bits: &mut Bits, start: u8) -> Option<Slice> {
        let picture_set = bits.unsigned()?;
        let sequence = (*self.pictures.get(picture_set as usize)?)?;
        let sequence = self.sequences[usize::from(sequence)]?;
        if sequence.has_separate_planes {
            bits.skip(2)?;
        }
        let frame_number = bits.read(sequence.frame_number_bits)?;
        let is_field = !sequence.has_only_frames && bits.flag()?;
        Some(Slice {
            picture_set,
            frame_number,
            field: if is_field { Some(bits.flag()?) } else { None },
            is_reference: start & 0x60 != 0,
            is_idr: start & 31 == 5,
        })
    }

    fn picture_set(&mut self, data: &[u8]) -> Option<()> {
        let mut bits = Bits::new(data);
        let number = bits.unsigned().filter(|&number| number < 256)? as usize;
        let sequence = bits.unsigned().filter(|&number| number < 32)?;
        if self.pictures.len() <= number {
            self.pictures.resize(number + 1, None);
        }
        self.pictures[number] = Some(sequence as u8);
        Some(())
    }

    fn sequence(&mut self, data: &[u8]) -> Option<()> {
        let mut bits = Bits::new(data);
        let profile = bits.read(8)?;
        bits.skip(16)?;
        let number = bits.unsigned().filter(|&number| number < 32)? as usize;
        let mut chroma = 1;
        let mut has_separate_planes = false;
        if matches!(
            profile,
            100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
        ) {
            chroma = bits.unsigned()?;
            if chroma == 3 {
                has_separate_planes = bits.flag()?;
            }
            bits.unsigned()?;
            bits.unsigned()?;
            bits.skip(1)?;
            if bits.flag()? {
                for list in 0..if chroma == 3 { 12 } else { 8 } {
                    if bits.flag()? {
                        skip_scaling_list(&mut bits, if list < 6 { 16 } else { 64 })?;
                    }
                }
            }
        }
        let frame_number_bits = bits.unsigned().filter(|&bits| bits <= 12)? + 4;
        let order_type = bits.unsigned()?;
        // The Baseline Profile has no B-slices.
        self.is_in_order = order_type == 2 || profile == 66;
        match order_type {
            0 => {
                bits.unsigned()?;
            }
            1 => {
                bits.skip(1)?;
                bits.signed()?;
                bits.signed()?;
                for _ in 0..bits.unsigned().filter(|&count| count < 256)? {
                    bits.signed()?;
                }
            }
            _ => {}
        }
        bits.unsigned()?;
        bits.skip(1)?;
        let width = bits.unsigned()?.checked_add(1)?.checked_mul(16)?;
        let height = bits.unsigned()?.checked_add(1)?.checked_mul(16)?;
        let has_only_frames = bits.flag()?;
        self.sequences[number] = Some(Sequence {
            has_separate_planes,
            frame_number_bits,
            has_only_frames,
        });
        let height = match has_only_frames {
            true => height,
            false => {
                bits.skip(1)?;
                height.checked_mul(2)?
            }
        };
        bits.skip(1)?;
        let mut crop = [0; 4];
        if bits.flag()? {
            for side in &mut crop {
                *side = bits.unsigned()?;
            }
        }
        let (across, down) = match (chroma, has_separate_planes) {
            (1, _) => (2, 2),
            (2, _) => (2, 1),
            _ => (1, 1),
        };
        let down = if has_only_frames { down } else { 2 * down };
        let cropped = |size: u32, before: u32, after: u32, unit: u32| {
            size.checked_sub(before.checked_add(after)?.checked_mul(unit)?)
        };
        let has_details = bits.flag()?;
        self.info = Some(VideoInfo {
            width: cropped(width, crop[0], crop[1], across)?,
            height: cropped(height, crop[2], crop[3], down)?,
            pixel_aspect: match has_details && bits.flag()? {
                true => pixel_aspect(&mut bits),
                false => None,
            },
        });
        Some(())
    }
}

fn skip_scaling_list(bits: &mut Bits, size: u32) -> Option<()> {
    let mut last = 8;
    let mut next = 8;
    for _ in 0..size {
        if next != 0 {
            next = (last + bits.signed()?).rem_euclid(256);
        }
        last = if next == 0 { last } else { next };
    }
    Some(())
}

/// Reads the aspect ratio of pixels, which is the same in H.264 and HEVC.
pub(super) fn pixel_aspect(bits: &mut Bits) -> Option<(u32, u32)> {
    const KNOWN: [(u32, u32); 16] = [
        (1, 1),
        (12, 11),
        (10, 11),
        (16, 11),
        (40, 33),
        (24, 11),
        (20, 11),
        (32, 11),
        (80, 33),
        (18, 11),
        (15, 11),
        (64, 33),
        (160, 99),
        (4, 3),
        (3, 2),
        (2, 1),
    ];
    let aspect = match bits.read(8)? {
        255 => (bits.read(16)?, bits.read(16)?),
        code => *KNOWN.get(code.checked_sub(1)? as usize)?,
    };
    (aspect.0 > 0 && aspect.1 > 0).then_some(aspect)
}

/// Whether supplemental information says that decoding can start here, although
/// the pictures before may be needed for some that are shown earlier.
fn has_recovery_point(mut data: &[u8]) -> bool {
    /// Reads a number that is the sum of bytes, up to one that is not 255.
    fn number(data: &mut &[u8]) -> Option<usize> {
        let mut sum = 0;
        loop {
            let (&byte, rest) = data.split_first()?;
            *data = rest;
            sum += usize::from(byte);
            if byte < 255 {
                return Some(sum);
            }
        }
    }
    // The last byte only marks the end.
    while data.len() > 1 {
        let (Some(kind), Some(size)) = (number(&mut data), number(&mut data)) else {
            return false;
        };
        if kind == 6 {
            return true;
        }
        data = data.get(size..).unwrap_or(&[]);
    }
    false
}
