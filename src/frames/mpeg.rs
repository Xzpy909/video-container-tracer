//! The units of MPEG-1 and MPEG-2 video (ISO/IEC 11172-2 and 13818-2), MPEG-4
//! Part 2 (14496-2) and VC-1 (SMPTE ST 421), as far as they tell where pictures
//! start.

use super::Display;
use super::video::{Field, Role, Unit};
use crate::VideoInfo;
use crate::bits::{Bits, unescape};

/// Divides both by what they have in common.
pub(crate) fn reduced((mut a, mut b): (u32, u32)) -> (u32, u32) {
    let (first, second) = (a, b);
    while b > 0 {
        (a, b) = (b, a % b);
    }
    (first / a.max(1), second / a.max(1))
}

/// Units of 1/27000000 seconds, which all usual frame rates divide evenly.
const CLOCK: u64 = 27_000_000;

/// MPEG-1 and MPEG-2.
#[derive(Default)]
pub(super) struct Mpeg {
    /// Of the last picture.
    number: u32,
    /// Of the last picture.
    display: Option<Display>,
    /// Code for the aspect ratio.
    aspect: u32,
    /// How long a frame lasts, in units of `CLOCK`. 0 if it is not known.
    duration: u32,
    /// Whether all frames of the sequence are progressive.
    is_progressive: bool,
    /// What the last sequence header said. An extension can follow.
    sequence: Option<VideoInfo>,
    pub info: Option<VideoInfo>,
}

impl Mpeg {
    pub fn unit(&mut self, data: &[u8]) -> Unit {
        let Some((&code, contents)) = data.split_first() else {
            return Unit::default();
        };
        let mut bits = Bits::new(contents);
        if code == 0xb5 {
            return self.extension(&mut bits);
        }
        self.info = self.sequence.take().or(self.info.take());
        match code {
            0 => {
                self.number = bits.read(10).unwrap_or(0);
                let kind = bits.read(3);
                self.display = kind.map(|kind| Display {
                    is_reference: kind == 1 || kind == 2,
                    duration: self.duration,
                });
                Unit {
                    role: Role::Start,
                    is_key: kind == Some(1),
                    is_bidirectional: kind == Some(3),
                    display: self.display,
                    ..Unit::default()
                }
            }
            1..=0xaf => Unit {
                role: Role::Picture,
                ..Unit::default()
            },
            0xb3 => {
                self.sequence(&mut bits);
                Unit {
                    role: Role::Header,
                    ..Unit::default()
                }
            }
            0xb8 => Unit {
                role: Role::Header,
                ..Unit::default()
            },
            _ => Unit::default(),
        }
    }

    fn sequence(&mut self, bits: &mut Bits) -> Option<()> {
        // Frames in some seconds.
        const RATES: [(u64, u64); 8] = [
            (24000, 1001),
            (24, 1),
            (25, 1),
            (30000, 1001),
            (30, 1),
            (50, 1),
            (60000, 1001),
            (60, 1),
        ];
        // Height of a pixel of MPEG-1 for a width of 10000, from code 2 on. The
        // codes of MPEG-2 are for the whole picture. There, an extension follows.
        const HEIGHTS: [u32; 13] = [
            6735, 7031, 7615, 8055, 8437, 8935, 9157, 9815, 10255, 10695, 10950, 11575, 12015,
        ];
        let width = bits.read(12)?;
        let height = bits.read(12)?;
        self.aspect = bits.read(4)?;
        let rate = RATES.get((bits.read(4)? as usize).wrapping_sub(1));
        self.duration = rate.map_or(0, |rate| (CLOCK * rate.1 / rate.0) as u32);
        self.is_progressive = false;
        let pixel_height = match self.aspect {
            0 => None,
            1 => Some(10000),
            code => HEIGHTS.get(code as usize - 2).copied(),
        };
        self.sequence = Some(VideoInfo {
            width,
            height,
            pixel_aspect: pixel_height.map(|height| reduced((10000, height))),
        });
        Some(())
    }

    fn extension(&mut self, bits: &mut Bits) -> Unit {
        let mut unit = Unit::default();
        match bits.read(4) {
            Some(1) => {
                self.sequence_extension(bits);
            }
            Some(8) => {
                let structure = bits.skip(16 + 2).and_then(|()| bits.read(2));
                unit.field = structure
                    .filter(|&field| field == 1 || field == 2)
                    .map(|field| Field {
                        is_bottom: field == 2,
                        frame: self.number,
                    });
                if unit.field.is_none() {
                    self.repeat(bits);
                }
                unit.display = self.display;
            }
            _ => {}
        }
        unit
    }

    /// Reads whether a frame is shown for longer than usual, as movies are for
    /// televisions with 60 Hz.
    fn repeat(&mut self, bits: &mut Bits) -> Option<()> {
        let is_top_first = bits.flag()?;
        bits.skip(5)?;
        let repeats = bits.flag()?;
        bits.skip(1)?;
        let is_progressive = bits.flag()?;
        let display = self.display.as_mut()?;
        let halves = match (repeats, self.is_progressive) {
            (true, true) if is_top_first => 6,
            (true, true) => 4,
            (true, false) if is_progressive => 3,
            _ => 2,
        };
        display.duration = self.duration.saturating_mul(halves) / 2;
        Some(())
    }

    fn sequence_extension(&mut self, bits: &mut Bits) -> Option<()> {
        // The profile and level.
        bits.skip(8)?;
        self.is_progressive = bits.flag()?;
        bits.skip(2)?;
        let (width, height) = (bits.read(2)?, bits.read(2)?);
        let info = self.sequence.as_mut()?;
        info.width = info.width & 0xfff | width << 12;
        info.height = info.height & 0xfff | height << 12;
        let picture = match self.aspect {
            1 => None,
            2 => Some((4, 3)),
            3 => Some((16, 9)),
            4 => Some((221, 100)),
            _ => Some((0, 0)),
        };
        if let Some(picture) = picture {
            let aspect = (picture.0 * info.height, picture.1 * info.width);
            info.pixel_aspect = Some(reduced(aspect)).filter(|a| a.0 > 0 && a.1 > 0);
        }
        // More of the bit rate and the buffer size.
        bits.skip(12 + 1 + 8 + 1)?;
        let (times, divisor) = (bits.read(2)? + 1, bits.read(5)? + 1);
        let duration = u64::from(self.duration) * u64::from(divisor) / u64::from(times);
        self.duration = duration as u32;
        Some(())
    }
}

#[derive(Default)]
pub(super) struct Mpeg4 {
    /// How many bits the time of a picture has, if known.
    time_bits: Option<usize>,
    pub info: Option<VideoInfo>,
}

impl Mpeg4 {
    pub fn unit(&mut self, data: &[u8]) -> Unit {
        let Some((&code, contents)) = data.split_first() else {
            return Unit::default();
        };
        let role = match code {
            0xb6 => Role::Start,
            0..=0x2f | 0xb0 | 0xb3 | 0xb5 => Role::Header,
            _ => Role::Other,
        };
        if matches!(code, 0x20..=0x2f) {
            self.info = self.layer(contents).or(self.info.take());
        }
        let kind = contents.first().filter(|_| code == 0xb6);
        let kind = kind.map(|byte| byte >> 6);
        Unit {
            role,
            is_key: kind == Some(0),
            is_bidirectional: kind == Some(2),
            is_empty: kind.is_some() && self.is_coded(contents) == Some(false),
            ..Unit::default()
        }
    }

    /// Whether a picture has contents. Otherwise it is the same as before.
    fn is_coded(&self, data: &[u8]) -> Option<bool> {
        let mut bits = Bits::new(data);
        bits.skip(2)?;
        while bits.flag()? {}
        bits.skip(self.time_bits? + 2)?;
        bits.flag()
    }

    /// Reads the header of a video object layer.
    fn layer(&mut self, data: &[u8]) -> Option<VideoInfo> {
        let mut bits = Bits::new(data);
        bits.skip(9)?;
        let version = match bits.flag()? {
            true => {
                let version = bits.read(4)?;
                bits.skip(3)?;
                version
            }
            false => 1,
        };
        let pixel_aspect = match bits.read(4)? {
            1 => Some((1, 1)),
            2 => Some((12, 11)),
            3 => Some((10, 11)),
            4 => Some((16, 11)),
            5 => Some((40, 33)),
            15 => Some((bits.read(8)?, bits.read(8)?)),
            _ => None,
        };
        if bits.flag()? {
            bits.skip(3)?;
            if bits.flag()? {
                bits.skip(79)?;
            }
        }
        let shape = bits.read(2)?;
        if shape == 3 && version != 1 {
            bits.skip(4)?;
        }
        bits.skip(1)?;
        let resolution = bits.read(16)?;
        bits.skip(1)?;
        // As many bits as the largest number below the resolution needs.
        let count = u32::BITS - resolution.saturating_sub(1).leading_zeros();
        let count = count.max(1) as usize;
        self.time_bits = Some(count);
        if bits.flag()? {
            bits.skip(count)?;
        }
        // Only rectangles have a size here.
        if shape != 0 {
            return None;
        }
        bits.skip(1)?;
        let width = bits.read(13)?;
        bits.skip(1)?;
        let height = bits.read(13)?;
        Some(VideoInfo {
            width,
            height,
            pixel_aspect: pixel_aspect.filter(|aspect| aspect.0 > 0 && aspect.1 > 0),
        })
    }
}

#[derive(Default)]
pub(super) struct Vc1 {
    pub info: Option<VideoInfo>,
}

impl Vc1 {
    pub fn unit(&mut self, data: &[u8]) -> Unit {
        let Some((&code, contents)) = data.split_first() else {
            return Unit::default();
        };
        if code == 0x0f {
            let contents = unescape(contents, 16);
            self.info = advanced_sequence(&mut Bits::new(&contents)).or(self.info.take());
        }
        Unit {
            role: match code {
                0x0d => Role::Start,
                // A slice, and the second field.
                0x0b | 0x0c => Role::Picture,
                0x0e | 0x0f => Role::Header,
                _ => Role::Other,
            },
            // The entry point.
            is_key: code == 0x0e,
            ..Unit::default()
        }
    }
}

fn advanced_sequence(bits: &mut Bits) -> Option<VideoInfo> {
    if bits.read(2)? != 3 {
        return None;
    }
    bits.skip(14)?;
    Some(VideoInfo {
        width: (bits.read(12)? + 1) * 2,
        height: (bits.read(12)? + 1) * 2,
        pixel_aspect: None,
    })
}
