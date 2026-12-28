//! Puts pictures together.
//!
//! A packet has a part of a picture, a whole one, or several. Each part of a picture
//! is a slice that can be decoded alone, so the decoder needs to know where they
//! start.

use super::header::u16_at;
use crate::Codec;
use crate::bits::Bits;

/// Pictures have fewer parts. Those after that count as one.
const MAX_PARTS: usize = 256;

/// How much space to take before something arrives. Damaged files can have any size.
const MAX_RESERVED: usize = 64 << 10;

const MS: i64 = 1_000_000;

/// Puts the parts of the pictures of a track together.
pub(super) struct Video {
    codec: Codec,
    /// The version of the encoder, which tells what is in the pictures of RealVideo
    /// G2.
    version: u32,
    picture: Option<Picture>,
    /// When the last picture that others refer to is shown: in nanoseconds, and what
    /// is in the picture.
    reference: Option<(i64, u32)>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Picture {
    /// In nanoseconds.
    pub time: i64,
    /// Where the packet with its start is.
    pub offset: u64,
    pub is_key: bool,
    pub is_damaged: bool,
    number: u8,
    size: usize,
    /// Where the parts start.
    parts: Vec<u32>,
    data: Vec<u8>,
}

/// What a picture says about itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    is_key: bool,
    /// Whether others refer to it.
    is_reference: bool,
    /// The last 13 bits of the time in milliseconds.
    time: Option<u32>,
}

/// The number of different times in the pictures.
const TIMES: u32 = 1 << 13;

impl Header {
    fn parse(codec: Codec, version: u32, data: &[u8]) -> Option<Header> {
        let mut bits = Bits::new(data);
        let (kind, time) = match codec {
            Codec::Rv10 => {
                bits.skip(1)?;
                (2 * bits.read(1)?, None)
            }
            Codec::Rv20 => {
                let kind = bits.read(2)?;
                bits.skip(7)?;
                // Older ones count in pictures, but have none that are shown earlier.
                let has_time = version >> 20 & 15 >= 2;
                (kind, bits.read(13).filter(|_| has_time))
            }
            Codec::Rv30 => {
                bits.skip(3)?;
                let kind = bits.read(2)?;
                bits.skip(7)?;
                (kind, bits.read(13))
            }
            Codec::Rv40 => {
                bits.skip(1)?;
                let kind = bits.read(2)?;
                bits.skip(10)?;
                (kind, bits.read(13))
            }
            _ => return None,
        };
        Some(Header {
            is_key: kind < 2,
            is_reference: kind < 3,
            time,
        })
    }
}

/// Reads the size of the pictures from a key picture of RealVideo 9, which can be
/// different from the one in which they are shown.
pub(super) fn coded_size(data: &[u8]) -> Option<(u32, u32)> {
    const WIDTHS: [u32; 7] = [160, 172, 240, 320, 352, 640, 704];
    const HEIGHTS: [u32; 6] = [120, 132, 144, 240, 288, 480];
    const MORE_HEIGHTS: [[u32; 2]; 2] = [[180, 360], [576, 0]];
    fn other(bits: &mut Bits) -> Option<u32> {
        let mut size = 0;
        loop {
            let part = bits.read(8)?;
            size += 4 * part;
            if part < 255 {
                return Some(size);
            }
            if size > u16::MAX.into() {
                return None;
            }
        }
    }
    let start = 1 + 8 * (1 + usize::from(*data.first()?));
    let mut bits = Bits::new(data.get(start..)?);
    // The kind of the picture, the time, and others.
    bits.skip(1 + 2 + 5 + 2 + 2 + 1 + 13)?;
    let width = match WIDTHS.get(bits.read(3)? as usize) {
        Some(&width) => width,
        None => other(&mut bits)?,
    };
    let index = bits.read(3)? as usize;
    let height = match HEIGHTS.get(index) {
        Some(&height) => height,
        None => match MORE_HEIGHTS[index - 6][bits.read(1)? as usize] {
            0 => other(&mut bits)?,
            height => height,
        },
    };
    let is_size = |size: u32| (1..=u16::MAX.into()).contains(&size);
    (is_size(width) && is_size(height)).then_some((width, height))
}

/// Reads a number of 14 or 30 bits.
fn number(data: &mut &[u8]) -> Option<u32> {
    let high = u32::from(u16_at(data, 0)?) & 0x7fff;
    if high >= 0x4000 {
        *data = &data[2..];
        return Some(high - 0x4000);
    }
    let low = u16_at(data, 2)?;
    *data = &data[4..];
    Some(high << 16 | u32::from(low))
}

fn byte(data: &mut &[u8]) -> Option<u8> {
    let (&byte, rest) = data.split_first()?;
    *data = rest;
    Some(byte)
}

impl Picture {
    fn add(&mut self, part: &[u8]) {
        let missing = self.size.saturating_sub(self.data.len());
        let part = &part[..part.len().min(missing)];
        if part.is_empty() {
            return;
        }
        if self.parts.len() < MAX_PARTS {
            self.parts.push(self.data.len() as u32);
        }
        self.data.extend(part);
    }

    /// The picture as decoders expect it: the number of parts, where they start, and
    /// their contents.
    pub fn contents(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1 + 8 * self.parts.len() + self.data.len());
        out.push((self.parts.len() - 1) as u8);
        for part in &self.parts {
            out.extend(1u32.to_le_bytes());
            out.extend(part.to_le_bytes());
        }
        out.extend(&self.data);
        out
    }
}

impl Video {
    pub fn new(codec: Codec, config: Option<&[u8]>) -> Video {
        let version = config.and_then(|config| super::header::u32_at(config, 4));
        Video {
            codec,
            version: version.unwrap_or(0),
            picture: None,
            reference: None,
        }
    }

    pub fn reset(&mut self) {
        self.picture = None;
        self.reference = None;
    }

    /// Whether a picture is not complete.
    pub fn is_busy(&self) -> bool {
        self.picture.is_some()
    }

    /// Reads a packet. `time` is in milliseconds as in the file, and `start` is the
    /// one that counts as 0.
    pub fn push(
        &mut self,
        mut data: &[u8],
        (time, start): (i64, i64),
        offset: u64,
        is_key: bool,
        found: &mut Vec<Picture>,
    ) {
        let first = Picture {
            time: (time - start) * MS,
            offset,
            is_key,
            ..Picture::default()
        };
        while !data.is_empty() {
            if self.part(&mut data, &first, time, found).is_none() {
                // Something is missing at the end of the packet.
                if let Some(picture) = &mut self.picture {
                    picture.is_damaged = true;
                }
                break;
            }
        }
    }

    fn part(
        &mut self,
        data: &mut &[u8],
        first: &Picture,
        time: i64,
        found: &mut Vec<Picture>,
    ) -> Option<()> {
        const WHOLE: u8 = 1;
        const LAST: u8 = 2;
        const ONE_OF_SEVERAL: u8 = 3;
        let kind = byte(data)? >> 6;
        // The first part has 1.
        let part = match kind {
            ONE_OF_SEVERAL => 1,
            _ => byte(data)? & 0x7f,
        };
        if kind == WHOLE {
            self.end(found);
            let mut picture = first.clone();
            picture.size = data.len();
            picture.add(std::mem::take(data));
            self.finish(picture, found);
            return Some(());
        }
        let size = number(data)? as usize;
        let place = number(data)?;
        let picture_number = byte(data)?;
        if kind == ONE_OF_SEVERAL {
            self.end(found);
            let (contents, rest) = data.split_at(size.min(data.len()));
            *data = rest;
            // It has its own time instead of a place, of which only 30 bits are there.
            let distance = (i64::from(place) - time) << 34 >> 34;
            let mut picture = Picture {
                time: first.time + distance * MS,
                size,
                ..first.clone()
            };
            picture.add(contents);
            picture.is_damaged = contents.len() < size;
            self.finish(picture, found);
            return Some(());
        }

        let is_last = kind == LAST;
        let place = place as usize;
        let count = if is_last { place } else { data.len() };
        let (contents, rest) = data.split_at(count.min(data.len()));
        *data = rest;
        let is_same = |picture: &Picture| picture.number == picture_number && part != 1;
        if !self.picture.as_ref().is_some_and(is_same) {
            self.end(found);
            // Nothing can be done with the others if the first part is missing.
            if part != 1 {
                return Some(());
            }
            self.picture = Some(Picture {
                number: picture_number,
                size,
                data: Vec::with_capacity(size.min(MAX_RESERVED)),
                ..first.clone()
            });
        }
        let picture = self.picture.as_mut()?;
        // The last part tells its size instead of its place.
        let place = if is_last {
            size.checked_sub(place)
        } else {
            Some(place)
        };
        picture.is_damaged |= place != Some(picture.data.len()) || contents.len() < count;
        picture.add(contents);
        if is_last || picture.data.len() >= picture.size {
            self.end(found);
        }
        Some(())
    }

    /// Takes a picture, even if it is not complete.
    pub fn end(&mut self, found: &mut Vec<Picture>) {
        if let Some(mut picture) = self.picture.take() {
            picture.is_damaged |= picture.data.len() < picture.size;
            self.finish(picture, found);
        }
    }

    fn finish(&mut self, mut picture: Picture, found: &mut Vec<Picture>) {
        if picture.data.is_empty() {
            return;
        }
        if let Some(header) = Header::parse(self.codec, self.version, &picture.data) {
            picture.is_key = header.is_key;
            if let Some(time) = header.time {
                if header.is_reference {
                    self.reference = Some((picture.time, time));
                } else if let Some((there, reference)) = self.reference {
                    // Packets have a time a little after that of the picture before
                    // them, only to be in order.
                    let distance = reference.wrapping_sub(time) % TIMES;
                    picture.time = there - i64::from(distance) * MS;
                }
            }
        }
        found.push(picture);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn video() -> Video {
        Video::new(Codec::Rv40, None)
    }

    /// The start of a picture of RealVideo 9.
    fn picture(kind: u32, time: u32) -> [u8; 5] {
        let [a, b, c, d] = (kind << 29 | time << 6).to_be_bytes();
        [a, b, c, d, 9]
    }

    #[test]
    fn parts_and_their_places() {
        let start = picture(0, 5);
        let first = [&[0, 1, 0x40, 8, 0x40, 0, 7][..], &start].concat();
        let last = [&[0x80, 2, 0x40, 8, 0x40, 3, 7][..], &[1, 2, 3]].concat();
        let mut found = Vec::new();
        let mut video = video();
        video.push(&first, (105, 100), 50, false, &mut found);
        assert!(found.is_empty() && video.is_busy());
        // Another picture follows in the same packet.
        let next = [&[0xc0, 0x40, 5, 0, 0, 0, 110, 8][..], &picture(2, 10)].concat();
        let both = [&last[..], &next].concat();
        video.push(&both, (105, 100), 90, false, &mut found);
        let [one, two] = &found[..] else {
            panic!("{found:?}");
        };
        assert!(one.is_key && !one.is_damaged && !video.is_busy());
        assert_eq!((one.time, one.offset), (5 * MS, 50));
        let places = [1, 1, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 5, 0, 0, 0];
        let expected = [&places[..], &start, &[1, 2, 3]].concat();
        assert_eq!(one.contents(), expected);
        assert_eq!((two.time, two.is_key, two.parts.len()), (10 * MS, false, 1));

        // Without the second of three parts, or without the first.
        found.clear();
        video.push(&first, (120, 100), 0, false, &mut found);
        let last = [0x80, 3, 0x40, 8, 0x40, 1, 7, 3];
        video.push(&last, (120, 100), 0, false, &mut found);
        assert!(found[0].is_damaged && found.len() == 1);
        video.push(&last, (120, 100), 0, false, &mut found);
        assert_eq!(found.len(), 1);
    }

    #[test]
    fn pictures_that_are_shown_earlier() {
        let mut found = Vec::new();
        let mut video = video();
        // The time in the pictures starts again at 8192.
        for (time, kind, own) in [(0, 0, 8100), (120, 2, 28), (121, 3, 8140), (122, 3, 8180)] {
            let data = [&[0x40, 1][..], &picture(kind, own)].concat();
            video.push(&data, (time, 0), 0, false, &mut found);
        }
        let times: Vec<_> = found.iter().map(|picture| picture.time / MS).collect();
        assert_eq!(times, [0, 120, 40, 80]);
    }

    #[test]
    fn sizes() {
        // 856 as a number, 544 as a number.
        let bits = format!("{:026b}111{:08b}111{:01b}{:08b}", 0, 214, 1, 136);
        let bytes = bits.as_bytes().chunks(8).map(|bits| {
            let bits = std::str::from_utf8(bits).unwrap();
            u8::from_str_radix(&format!("{bits:0<8}"), 2).unwrap()
        });
        let data: Vec<u8> = [0; 9].into_iter().chain(bytes).collect();
        assert_eq!(coded_size(&data), Some((856, 544)));
        assert_eq!(coded_size(&data[..12]), None);
    }
}
