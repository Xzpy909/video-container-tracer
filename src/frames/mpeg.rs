//! The units of MPEG-1 and MPEG-2 video (ISO/IEC 11172-2 and 13818-2), MPEG-4
//! Part 2 (14496-2) and VC-1 (SMPTE ST 421), as far as they tell where pictures
//! start.

use super::video::{Field, Role, Unit};
use crate::VideoInfo;
use crate::bits::{Bits, unescape};

/// Divides both by what they have in common.
fn reduced((mut a, mut b): (u32, u32)) -> (u32, u32) {
    let (first, second) = (a, b);
    while b > 0 {
        (a, b) = (b, a % b);
    }
    (first / a.max(1), second / a.max(1))
}

/// MPEG-1 and MPEG-2.
#[derive(Default)]
pub(super) struct Mpeg {
    /// Of the last picture.
    number: u32,
    /// Code for the aspect ratio.
    aspect: u32,
    pub info: Option<VideoInfo>,
}

impl Mpeg {
    pub fn unit(&mut self, data: &[u8]) -> Unit {
        let Some((&code, contents)) = data.split_first() else {
            return Unit::default();
        };
        let mut bits = Bits::new(contents);
        match code {
            0 => {
                self.number = bits.read(10).unwrap_or(0);
                Unit {
                    role: Role::Start,
                    is_key: bits.read(3) == Some(1),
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
            0xb5 => {
                let field = match bits.read(4) {
                    Some(1) => {
                        self.sequence_extension(&mut bits);
                        None
                    }
                    Some(8) => bits.skip(18).and_then(|()| bits.read(2)),
                    _ => None,
                };
                Unit {
                    field: field
                        .filter(|&field| field == 1 || field == 2)
                        .map(|field| Field {
                            is_bottom: field == 2,
                            frame: self.number,
                        }),
                    ..Unit::default()
                }
            }
            _ => Unit::default(),
        }
    }

    fn sequence(&mut self, bits: &mut Bits) -> Option<()> {
        let width = bits.read(12)?;
        let height = bits.read(12)?;
        self.aspect = bits.read(4)?;
        // The other codes of MPEG-1 are for pixels, those of MPEG-2 for the
        // picture. There, an extension follows.
        self.info = Some(VideoInfo {
            width,
            height,
            pixel_aspect: (self.aspect == 1).then_some((1, 1)),
        });
        Some(())
    }

    fn sequence_extension(&mut self, bits: &mut Bits) -> Option<()> {
        bits.skip(11)?;
        let (width, height) = (bits.read(2)?, bits.read(2)?);
        let info = self.info.as_mut()?;
        info.width = info.width & 0xfff | width << 12;
        info.height = info.height & 0xfff | height << 12;
        let picture = match self.aspect {
            2 => (4, 3),
            3 => (16, 9),
            4 => (221, 100),
            _ => return None,
        };
        let aspect = (picture.0 * info.height, picture.1 * info.width);
        info.pixel_aspect = Some(reduced(aspect)).filter(|a| a.0 > 0 && a.1 > 0);
        Some(())
    }
}

#[derive(Default)]
pub(super) struct Mpeg4 {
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
            self.info = layer(contents).or(self.info.take());
        }
        Unit {
            role,
            is_key: code == 0xb6 && contents.first().is_some_and(|byte| byte >> 6 == 0),
            ..Unit::default()
        }
    }
}

/// Reads the header of a video object layer.
fn layer(data: &[u8]) -> Option<VideoInfo> {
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
    if bits.flag()? {
        // As many bits as the largest number below the resolution needs.
        let count = u32::BITS - resolution.saturating_sub(1).leading_zeros();
        bits.skip(count.max(1) as usize)?;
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
