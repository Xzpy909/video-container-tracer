//! The times of pictures.
//!
//! ASF has one time for each picture, and it should be when the picture is shown.
//! But with B-frames, most programs write the time of decoding: the times go up,
//! although the pictures are stored in another order. A B-frame is shown when it
//! is decoded, and the others when the next one like them is decoded.

use crate::bits::{Bits, unescape};
use crate::frames::Pictures;
use crate::{Codec, Packet, VideoInfo};

/// What the times in the file mean.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Times {
    /// When pictures are shown.
    Shown,
    /// When pictures are decoded, and there are B-frames.
    Decoded,
    /// There were no B-frames at the start, so both are the same.
    Same,
    /// When pictures are decoded, but how they are shown is hard to find out.
    Unknown,
}

/// More B-frames in a row than this only come from damage.
const MAX_BIDIRECTIONAL: usize = 32;

pub(super) struct Video {
    pictures: Finder,
    times: Times,
    /// The shortest time between two pictures.
    distance: Option<i64>,
    /// The last time while learning.
    last: Option<i64>,
    has_bidirectional: bool,
    /// A picture and the B-frames after it, with the times in the file.
    group: Vec<Packet>,
}

/// Finds out which pictures are B-frames.
enum Finder {
    /// The codec has none.
    None,
    Wmv3(Wmv3),
    Vc1 {
        is_interlaced: bool,
    },
    /// Codecs with start codes.
    Pictures(Box<Pictures>),
    /// B-frames can be there, but are not found.
    Unknown(Option<Box<Pictures>>),
}

impl Video {
    pub fn new(codec: Codec, config: Option<&[u8]>) -> Video {
        let config = config.unwrap_or(&[]);
        let pictures = || {
            let mut pictures = Box::new(Pictures::new(codec)?);
            pictures.find(config);
            Some(pictures)
        };
        let pictures = match codec {
            Codec::Mpeg1Video | Codec::Mpeg2Video | Codec::Mpeg4Video => {
                pictures().map_or(Finder::None, Finder::Pictures)
            }
            Codec::H264 | Codec::Hevc | Codec::Vvc => Finder::Unknown(pictures()),
            Codec::Wmv3 => match Wmv3::parse(config) {
                Some(header) if header.has_bidirectional => Finder::Wmv3(header),
                Some(_) => Finder::None,
                None => Finder::Unknown(None),
            },
            Codec::Vc1 => Finder::Vc1 {
                is_interlaced: vc1_unit(config, 0x0f).is_some_and(is_interlaced),
            },
            _ => Finder::None,
        };
        Video {
            pictures,
            times: Times::Same,
            distance: None,
            last: None,
            has_bidirectional: false,
            group: Vec::new(),
        }
    }

    /// Whether there is something to learn from the first pictures.
    pub fn is_curious(&self) -> bool {
        !matches!(self.pictures, Finder::None)
    }

    /// Looks at one of the first pictures, with its time in the file.
    pub fn learn(&mut self, data: &[u8], time: i64) {
        let is_bidirectional = self.is_bidirectional(data);
        self.has_bidirectional |= is_bidirectional == Some(true);
        let before = self.last.replace(time);
        let Some(distance) = before.map(|before| time - before) else {
            return;
        };
        if distance > 0 {
            self.distance = Some(self.distance.map_or(distance, |other| other.min(distance)));
        } else if distance < 0 && is_bidirectional != Some(false) {
            self.times = Times::Shown;
        }
    }

    /// Decides what the times mean, after `learn`.
    pub fn decide(&mut self) {
        if self.times == Times::Shown {
            return;
        }
        self.times = match &self.pictures {
            _ if self.has_bidirectional => Times::Decoded,
            Finder::Unknown(pictures) => {
                let is_in_order = pictures.as_ref().is_some_and(|all| all.is_in_order());
                if is_in_order {
                    Times::Same
                } else {
                    Times::Unknown
                }
            }
            _ => Times::Same,
        };
    }

    pub fn info(&self) -> Option<&VideoInfo> {
        match &self.pictures {
            Finder::Pictures(pictures) => pictures.info(),
            Finder::Unknown(pictures) => pictures.as_ref()?.info(),
            _ => None,
        }
    }

    /// After going to another place.
    pub fn reset(&mut self) {
        self.group.clear();
    }

    /// Whether pictures wait for the next one, so that their times can be later than
    /// in the file.
    pub fn can_wait(&self) -> bool {
        let finds = !matches!(self.pictures, Finder::None | Finder::Unknown(_));
        finds && matches!(self.times, Times::Decoded | Times::Same)
    }

    /// Takes a picture with its time in the file. What is complete is added to
    /// `packets`.
    pub fn push(&mut self, mut packet: Packet, packets: &mut Vec<Packet>) {
        if self.times == Times::Unknown && !packet.is_key {
            packet.decode_time = packet.time.take();
        }
        if !self.can_wait() {
            packets.push(packet);
            return;
        }
        let is_bidirectional = self.is_bidirectional(&packet.data) == Some(true);
        if !is_bidirectional || self.group.len() > MAX_BIDIRECTIONAL {
            self.finish_before(packet.time, packets);
        }
        self.group.push(packet);
    }

    /// Takes the pictures that wait, because no more B-frames follow.
    pub fn finish(&mut self, packets: &mut Vec<Packet>) {
        self.finish_before(None, packets);
    }

    /// Takes the pictures that wait. The next one has a time in the file.
    fn finish_before(&mut self, next: Option<i64>, packets: &mut Vec<Packet>) {
        let mut times: Vec<_> = self.group.iter().map(|packet| packet.time).collect();
        times.sort();
        let Some(&last) = times.last() else {
            return;
        };
        let set = |packet: &mut Packet, time: Option<i64>, decode_time: Option<i64>| {
            packet.time = time;
            packet.decode_time = decode_time.filter(|_| decode_time != time);
        };
        let first = &mut self.group[0];
        if self.times == Times::Decoded {
            let end = last.map(|last| last.saturating_add(self.distance.unwrap_or(0)));
            let next = next.filter(|_| next >= last);
            set(first, next.or(end), first.time);
        } else {
            // B-frames came late. The times stay the same, but for other pictures.
            let decoded = times.iter().copied();
            for (packet, time) in self.group[1..].iter_mut().zip(decoded) {
                set(packet, time, time);
            }
            set(&mut self.group[0], last, times[0]);
        }
        packets.append(&mut self.group);
    }

    fn is_bidirectional(&mut self, data: &[u8]) -> Option<bool> {
        match &mut self.pictures {
            Finder::None => Some(false),
            Finder::Wmv3(header) => header.is_bidirectional(data),
            Finder::Vc1 { is_interlaced: all } => {
                if let Some(header) = vc1_unit(data, 0x0f) {
                    *all = is_interlaced(header);
                }
                // The start code is often missing.
                let picture = vc1_unit(data, 0x0d);
                is_vc1_bidirectional(picture.unwrap_or(data), *all)
            }
            Finder::Pictures(pictures) => {
                let found = pictures.find(data);
                Some(found.first()?.is_bidirectional)
            }
            Finder::Unknown(pictures) => {
                if let Some(pictures) = pictures {
                    pictures.find(data);
                }
                None
            }
        }
    }
}

/// What the sequence header of WMV 9 says about the headers of pictures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Wmv3 {
    has_range: bool,
    has_bidirectional: bool,
    has_interpolation: bool,
}

impl Wmv3 {
    fn parse(config: &[u8]) -> Option<Wmv3> {
        let flags = config.get(3)?;
        Some(Wmv3 {
            has_range: flags & 0x80 != 0,
            has_bidirectional: flags & 0x70 != 0,
            has_interpolation: flags & 2 != 0,
        })
    }

    fn is_bidirectional(&self, data: &[u8]) -> Option<bool> {
        let mut bits = Bits::new(data);
        // The number of the picture has two bits.
        let before = 2 + usize::from(self.has_range) + usize::from(self.has_interpolation);
        bits.skip(before)?;
        // 1 is a P-frame, 01 an I-frame and 00 a B-frame.
        Some(!bits.flag()? && !bits.flag()?)
    }
}

/// Finds a unit of VC-1 with a start code. Returns what follows it.
fn vc1_unit(data: &[u8], code: u8) -> Option<&[u8]> {
    // They are at the start, but the configuration has a byte before that.
    const SEARCHED: usize = 128;
    let start = &data[..data.len().min(SEARCHED)];
    if !start.get(..4)?.windows(3).any(|three| three == [0, 0, 1]) {
        return None;
    }
    let at = start.windows(4).position(|four| four == [0, 0, 1, code])?;
    data.get(at + 4..)
}

/// Whether the sequence header of VC-1 says that there can be interlaced pictures.
fn is_interlaced(header: &[u8]) -> bool {
    let header = unescape(header, 8);
    let mut bits = Bits::new(&header);
    bits.skip(41).and_then(|()| bits.flag()).unwrap_or_default()
}

/// Looks at the header of a picture in the Advanced Profile.
fn is_vc1_bidirectional(data: &[u8], is_interlaced: bool) -> Option<bool> {
    let mut bits = Bits::new(data);
    if is_interlaced && bits.flag()? && bits.flag()? {
        // Two fields, of which both are B or none.
        return bits.flag();
    }
    // 0 is a P-frame, 10 a B-frame, 110 an I-frame, 1110 one that is shown like a
    // B-frame, and 1111 repeats the last one.
    let mut ones = 0;
    while ones < 4 && bits.flag()? {
        ones += 1;
    }
    Some(matches!(ones, 1 | 3))
}
