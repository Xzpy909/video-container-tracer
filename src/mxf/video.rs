//! Which pictures are keys, and when they are shown.

use super::index::Order;
use crate::frames::Pictures;
use crate::{Codec, Packet};

/// In which order pictures are shown.
enum Times {
    /// As they are stored.
    Stored,
    /// The index tells.
    Indexed(Order),
    /// Pictures wait for the B-frames after them, as in MPEG-2.
    Bidirectional,
    /// The file does not tell.
    Unknown,
}

/// More B-frames in a row than this only come from damage.
const MAX_BIDIRECTIONAL: usize = 32;

pub(super) struct Video {
    pub pictures: Option<Pictures>,
    codec: Codec,
    has_only_keys: bool,
    times: Times,
    /// A picture and the B-frames after it, with their places in the file.
    group: Vec<(i64, Packet)>,
}

/// What a picture says about itself.
#[derive(Debug, Clone, Copy)]
pub(super) struct Picture {
    pub is_key: bool,
    is_bidirectional: bool,
}

impl Video {
    pub fn new(codec: Codec, has_only_keys: bool, order: Option<Order>) -> Video {
        let times = match codec {
            _ if has_only_keys => Times::Stored,
            Codec::Mpeg1Video | Codec::Mpeg2Video | Codec::Mpeg4Video => Times::Bidirectional,
            Codec::H264 | Codec::Hevc | Codec::Vvc | Codec::Vc1 | Codec::Wmv3 => match order {
                Some(order) => Times::Indexed(order),
                None => Times::Unknown,
            },
            _ => Times::Stored,
        };
        Video {
            pictures: Pictures::new(codec),
            codec,
            has_only_keys,
            times,
            group: Vec::new(),
        }
    }

    /// Looks at a picture, or at its start. The index can say that decoding can
    /// start there.
    pub fn look(&mut self, data: &[u8], is_indexed_key: bool) -> Picture {
        let found = self.pictures.as_mut().map(|all| all.find(data));
        let found = found.unwrap_or_default();
        let is_key = match found.is_empty() {
            _ if self.has_only_keys => true,
            // The first thing in a picture, which is half of the range of a number.
            _ if self.codec == Codec::Ffv1 => match data {
                &[high, low, ..] => u16::from_be_bytes([high, low]) >= 0x7f80,
                _ => false,
            },
            // Codecs that this does not know.
            true => self.pictures.is_none() || is_indexed_key,
            false => {
                let is_intra = found.iter().all(|picture| picture.is_intra);
                found.iter().any(|picture| picture.is_key) || is_intra && is_indexed_key
            }
        };
        Picture {
            is_key,
            is_bidirectional: found.first().is_some_and(|first| first.is_bidirectional),
        }
    }

    /// Whether the time of a picture depends on those after it.
    pub fn waits(&self) -> bool {
        matches!(self.times, Times::Bidirectional)
    }

    pub fn waits_for(&self, next: Picture) -> bool {
        self.waits() && next.is_bidirectional
    }

    /// When a key picture is shown, in edit units. The B-frames after it were
    /// counted.
    pub fn shown(&self, stored: i64, bidirectional: i64) -> i64 {
        match &self.times {
            Times::Indexed(order) => shown(order, stored).unwrap_or(stored),
            Times::Bidirectional => stored + bidirectional,
            _ => stored,
        }
    }

    /// After going to another place.
    pub fn reset(&mut self) {
        self.group.clear();
    }

    /// Takes a picture. What is complete is added to `packets`. The time of an edit
    /// unit comes from `time`.
    pub fn push(
        &mut self,
        mut packet: Packet,
        stored: i64,
        is_indexed_key: bool,
        time: impl Fn(i64) -> i64,
        packets: &mut Vec<Packet>,
    ) {
        let picture = self.look(&packet.data, is_indexed_key);
        packet.is_key = picture.is_key;
        let is_in_order = self.pictures.as_ref().is_some_and(Pictures::is_in_order);
        match &self.times {
            Times::Bidirectional => {
                if !picture.is_bidirectional || self.group.len() > MAX_BIDIRECTIONAL {
                    self.finish(time, packets);
                }
                self.group.push((stored, packet));
                return;
            }
            Times::Indexed(order) if shown(order, stored).is_some() => {
                let shown = shown(order, stored).unwrap_or(stored);
                let decoded = stored - order.delay;
                packet.time = Some(time(shown));
                packet.decode_time = (decoded != shown).then(|| time(decoded));
            }
            Times::Unknown | Times::Indexed(_) if !is_in_order => {
                // Everything before a key picture is usually shown before it.
                packet.time = packet.is_key.then(|| time(stored));
                packet.decode_time = (!packet.is_key).then(|| time(stored));
            }
            _ => packet.time = Some(time(stored)),
        }
        packets.push(packet);
    }

    /// Takes the pictures that wait, because no more B-frames follow.
    pub fn finish(&mut self, time: impl Fn(i64) -> i64, packets: &mut Vec<Packet>) {
        let Some(&(last, _)) = self.group.last() else {
            return;
        };
        let mut before = None;
        for (stored, mut packet) in self.group.drain(..) {
            let shown = before.unwrap_or(last);
            before = Some(stored);
            packet.time = Some(time(shown));
            if shown > stored {
                // B-frames are decoded when they are shown, so this has to be
                // earlier.
                packet.decode_time = Some(time(stored - 1));
            }
            packets.push(packet);
        }
    }
}

fn shown(order: &Order, stored: i64) -> Option<i64> {
    *order.shown.get(usize::try_from(stored).ok()?)?
}
