//! GXF (General Exchange Format, SMPTE ST 360 and RDD 14), which Grass Valley's
//! servers for television stations use to exchange recordings.
//!
//! The file consists of packets. Those with a map list the tracks, and those with media
//! have a picture or 32768 samples of one track.

use super::{Chunk, Item, Listed};
use crate::{Codec, TrackKind};

/// Size of the header of each packet, and of what comes after it in those with media.
const HEADER: usize = 16;

const MAP: u8 = 0xbc;
const MEDIA: u8 = 0xbf;

/// The start of each packet.
pub(super) const SYNC: &[u8] = &[0, 0, 0, 0, 1];

/// How many samples a packet with sound has space for.
pub(super) const SAMPLES: i64 = 32768;

/// All sound has this sample rate.
pub(super) const RATE: u32 = 48000;

/// What a track contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Media {
    Video(Codec),
    /// Bytes per sample.
    Sound(u32),
    Other(TrackKind),
}

impl Media {
    pub fn new(kind: u8) -> Media {
        match kind {
            3 | 4 => Media::Video(Codec::Mjpeg),
            9 => Media::Sound(3),
            10 => Media::Sound(2),
            11 | 12 | 20 => Media::Video(Codec::Mpeg2Video),
            13..=16 | 25 => Media::Video(Codec::Dv),
            // Half of the bits of AC-3 or something similar. The other half is in
            // another track.
            17 | 18 => Media::Other(TrackKind::Audio),
            22 | 23 => Media::Video(Codec::Mpeg1Video),
            26 | 29 => Media::Video(Codec::H264),
            // DNxHD.
            30 => Media::Other(TrackKind::Video),
            _ => Media::Other(TrackKind::Other),
        }
    }
}

/// What a map says about time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Timing {
    /// How many frames there are in how many seconds.
    pub rate: Option<(u32, u32)>,
    /// How many units of time a frame has. This is 2 for interlaced video.
    pub fields: Option<u32>,
}

/// How long the units of time are, if only the kind of a track is known.
pub(super) fn usual_timing(kind: u8) -> Timing {
    let rate = match kind {
        3 | 7 | 11 | 13 | 15 | 22 => Some((30_000, 1001)),
        4 | 8 | 12 | 14 | 16 | 23 => Some((25, 1)),
        _ => None,
    };
    Timing {
        rate,
        fields: rate.map(|_| 2),
    }
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at + 4)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

/// Reads the header of the packet at the start of the data.
pub(super) fn parse(data: &[u8], offset: u64) -> Option<Item> {
    let header = data.get(..HEADER)?;
    let kind = header[5];
    let is_valid = header.starts_with(SYNC)
        && matches!(kind, MAP | MEDIA | 0xfb..=0xfd)
        && header[10..] == [0, 0, 0, 0, 0xe1, 0xe2];
    let size = u32_at(header, 6)?;
    if !is_valid || (size as usize) < HEADER {
        return None;
    }
    let end = offset + u64::from(size);
    let preamble = data.get(HEADER..2 * HEADER);
    let preamble = preamble.filter(|_| kind == MEDIA && size as usize > 2 * HEADER);
    Some(Item {
        end,
        chunk: preamble.map(|preamble| chunk(preamble, offset, size as usize - 2 * HEADER)),
        has_list: kind == MAP,
    })
}

fn chunk(preamble: &[u8], offset: u64, mut size: usize) -> Chunk {
    let number = |at| u32_at(preamble, at).unwrap_or(0);
    let kind = preamble[0];
    let details = number(6);
    // The place on the time line is only there if a flag is set.
    let time = if preamble[14] & 1 == 1 {
        number(10)
    } else {
        number(2)
    };
    let mut start = 2 * HEADER;
    let mut samples = None;
    let mut is_key = None;
    let mut is_cut = false;
    match Media::new(kind) {
        Media::Sound(bytes) => {
            // Only some of the samples may be part of the recording.
            let (first, last) = (details >> 16, details & 0xffff);
            let count = size as u32 / bytes;
            let (first, last) = if first < last && last <= count {
                (first, last)
            } else {
                (0, count)
            };
            start += (first * bytes) as usize;
            size = ((last - first) * bytes) as usize;
            samples = Some((first, last));
        }
        Media::Video(Codec::Mpeg1Video | Codec::Mpeg2Video) => {
            let picture = (details & 0xff_ffff) as usize;
            if picture > 0 {
                is_cut = picture > size;
                size = size.min(picture);
            }
            is_key = Some(details >> 24 & 3).filter(|&kind| kind > 0);
        }
        Media::Video(Codec::Dv | Codec::Mjpeg) => is_key = Some(1),
        _ => {}
    }
    Chunk {
        offset,
        data: offset + start as u64,
        size,
        stream: preamble[1] & 0x3f,
        kind,
        time: time.into(),
        units: 0,
        samples,
        is_key: is_key.map(|kind| kind == 1),
        is_cut,
    }
}

/// Reads the list of tracks in a packet with a map, from after its header on.
pub(super) fn list(data: &[u8]) -> Vec<Listed> {
    let mut found = Vec::new();
    // The list comes after details of the whole recording.
    let mut rest = after_section(data.get(2..).unwrap_or(&[]));
    let size = section(rest).len();
    rest = rest.get(2..2 + size).unwrap_or(&[]);
    while let Some(&[kind, number, _, _]) = rest.get(..4) {
        let track = &rest[2..];
        if kind & 0x80 != 0 {
            found.push(Listed {
                kind: kind & 0x7f,
                stream: number & 0x3f,
                timing: timing(section(track)),
            });
        }
        rest = after_section(track);
    }
    found
}

/// What comes after the size of a section. It can be cut off.
fn section(data: &[u8]) -> &[u8] {
    let Some(&[high, low]) = data.get(..2) else {
        return &[];
    };
    let size = usize::from(u16::from_be_bytes([high, low]));
    &data[2..data.len().min(2 + size)]
}

fn after_section(data: &[u8]) -> &[u8] {
    data.get(2 + section(data).len()..).unwrap_or(&[])
}

fn timing(mut tags: &[u8]) -> Timing {
    const RATES: [(u32, u32); 8] = [
        (60, 1),
        (60_000, 1001),
        (50, 1),
        (30, 1),
        (30_000, 1001),
        (25, 1),
        (24, 1),
        (24_000, 1001),
    ];
    let mut timing = Timing::default();
    while let Some(&[tag, size]) = tags.get(..2) {
        let value = tags.get(2..2 + usize::from(size)).unwrap_or(&[]);
        let number = u32_at(value, 0).unwrap_or(0);
        match tag {
            0x50 => timing.rate = RATES.get((number as usize).wrapping_sub(1)).copied(),
            0x52 => timing.fields = Some(number).filter(|fields| (1..=2).contains(fields)),
            _ => {}
        }
        tags = tags.get(2 + usize::from(size)..).unwrap_or(&[]);
    }
    timing
}
