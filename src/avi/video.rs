//! The times of pictures.
//!
//! AVI has a picture for each unit of time, in decoding order. It does not tell
//! when they are shown if that is in another order. With B-frames of MPEG-1 to
//! MPEG-4 it can be found out: they are shown at once, and the picture before
//! them after the last of them.

use super::Clock;
use crate::frames::{Pictures, StoredPicture};
use crate::{Codec, Packet, VideoInfo};

/// In which order pictures are shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Order {
    /// As they are stored.
    Stored,
    /// Pictures wait for the B-frames after them.
    Bidirectional,
    /// This is hard to find out.
    Unknown,
}

/// More B-frames in a row than this only come from damage.
const MAX_BIDIRECTIONAL: usize = 32;

pub(crate) struct Video {
    codec: Codec,
    order: Order,
    pictures: Option<Pictures>,
    /// How many pictures came early, because a chunk had two. DivX and Xvid do
    /// this with B-frames, and put an empty picture into a chunk after it.
    early: u64,
    /// A picture and the B-frames after it, with their places in decoding order.
    group: Vec<(u64, Packet)>,
}

impl Video {
    pub fn new(codec: Codec, config: Option<&[u8]>) -> Video {
        // The sequence header of WMV 9 has the largest number of B-frames.
        let has_none = || config?.get(3).map(|byte| byte >> 4 & 7 == 0);
        let order = match codec {
            Codec::Mpeg1Video | Codec::Mpeg2Video | Codec::Mpeg4Video => Order::Bidirectional,
            Codec::H264 | Codec::Hevc | Codec::Vvc | Codec::Vc1 => Order::Unknown,
            Codec::Wmv3 if has_none() != Some(true) => Order::Unknown,
            _ => Order::Stored,
        };
        let mut video = Video {
            codec,
            order,
            pictures: Pictures::new(codec),
            early: 0,
            group: Vec::new(),
        };
        if let Some(config) = config {
            video.look(config);
        }
        video
    }

    /// Learns from headers, without using pictures.
    pub fn look(&mut self, data: &[u8]) {
        if let Some(pictures) = &mut self.pictures {
            pictures.find(data);
        }
    }

    pub fn info(&self) -> Option<&VideoInfo> {
        self.pictures.as_ref()?.info()
    }

    /// Whether the pictures themselves tell which ones are keys.
    pub fn knows_keys(&self) -> bool {
        self.pictures.is_some() || is_key(self.codec, &[0; 8]).is_some()
    }

    /// After going to another place.
    pub fn reset(&mut self) {
        self.early = 0;
        self.group.clear();
    }

    /// Nothing changes for a unit of time.
    pub fn skip(&mut self) {
        self.early = self.early.saturating_sub(1);
    }

    /// Takes a chunk, whose key flag is from the index. What is complete is added
    /// to `packets`.
    pub fn push(&mut self, chunk: Packet, place: u64, clock: &Clock, packets: &mut Vec<Packet>) {
        let found = self.pictures.as_mut().map(|all| all.find(&chunk.data));
        let found = found.unwrap_or_default();
        if self.order != Order::Bidirectional || found.is_empty() {
            let mut packet = chunk;
            let has_key = |picture: &StoredPicture| picture.is_key;
            let is_intra = found.iter().all(|picture| picture.is_intra);
            packet.is_key = match is_key(self.codec, &packet.data) {
                Some(is_key) => is_key,
                None if found.is_empty() => packet.is_key,
                None => found.iter().any(has_key) || packet.is_key && is_intra,
            };
            let is_in_order = self.pictures.as_ref().is_some_and(Pictures::is_in_order);
            if self.order == Order::Unknown && !is_in_order {
                // Everything before a key picture is usually shown before it.
                packet.time = packet.is_key.then(|| clock.time(place, 0));
                packet.decode_time = (!packet.is_key).then(|| clock.time(place, 0));
                packets.push(packet);
            } else {
                self.add(packet, place, false, clock, packets);
            }
            return;
        }
        if self.early > 0 && found.len() == 1 && found[0].is_empty {
            self.early -= 1;
            return;
        }
        let mut start = 0;
        for (number, picture) in (0..).zip(&found) {
            let packet = Packet {
                is_key: picture.is_key,
                data: chunk.data[start..picture.end].to_vec(),
                ..chunk.clone()
            };
            start = picture.end;
            let place = place + self.early + number;
            self.add(packet, place, picture.is_bidirectional, clock, packets);
        }
        self.early += found.len() as u64 - 1;
    }

    fn add(
        &mut self,
        packet: Packet,
        place: u64,
        is_bidirectional: bool,
        clock: &Clock,
        packets: &mut Vec<Packet>,
    ) {
        if !is_bidirectional || self.group.len() > MAX_BIDIRECTIONAL {
            self.finish(clock, packets);
        }
        self.group.push((place, packet));
        if self.order != Order::Bidirectional {
            self.finish(clock, packets);
        }
    }

    /// Takes the pictures that wait, because no more B-frames follow.
    pub fn finish(&mut self, clock: &Clock, packets: &mut Vec<Packet>) {
        let Some(&(last, _)) = self.group.last() else {
            return;
        };
        let mut before = None;
        for (place, mut packet) in self.group.drain(..) {
            let shown = before.unwrap_or(last);
            before = Some(place);
            packet.time = Some(clock.time(shown, 0));
            if shown > place {
                // B-frames are decoded when they are shown, so this has to be
                // earlier.
                packet.decode_time = Some(clock.time(place.saturating_sub(1), 0));
            }
            packets.push(packet);
        }
    }
}

/// Whether decoding can start with a picture, for codecs where that is easy to
/// see.
fn is_key(codec: Codec, data: &[u8]) -> Option<bool> {
    let first = *data.first()?;
    match codec {
        Codec::Mjpeg | Codec::Dv | Codec::Uncompressed => Some(true),
        // After a start code and the number of the picture.
        Codec::MsMpeg4V1 => Some(data.get(4)? >> 1 & 3 == 0),
        Codec::MsMpeg4V2 | Codec::MsMpeg4V3 | Codec::Wmv1 => Some(first >> 6 == 0),
        Codec::Wmv2 => Some(first >> 7 == 0),
        Codec::Vp8 => Some(first & 1 == 0),
        _ => None,
    }
}
