//! LXF, which servers of Leitch (later Harris) for television stations use.
//!
//! The file consists of packets, each with a header that starts with the name of the
//! company. The first packet is about the whole recording. Each other one has a
//! picture, or all channels of the sound for some pictures. There is no public
//! specification. What is needed of it here is known from FFmpeg and from real files.

use super::{Chunk, Item};
use crate::Codec;
use crate::windows::u32_at;

/// The start of each packet.
pub(super) const SYNC: &[u8] = b"LEITCH\0\0";

/// The numbers of the tracks.
pub(super) const VIDEO: u8 = 0;
pub(super) const SOUND: u8 = 1;

/// The largest header.
pub(super) const LARGEST: usize = 256;

/// The sample rate of all sound.
pub(super) const RATE: u32 = 48000;

/// Units of time in a second in newer files. In older ones they are fields.
pub(super) const UNITS: u32 = 720_000;

pub(super) fn codec(kind: u8) -> Codec {
    match kind {
        0 => Codec::Mjpeg,
        1 => Codec::Mpeg1Video,
        2 | 3 | 9 => Codec::Mpeg2Video,
        4..=6 => Codec::Dv,
        // 7 and 8 are pictures without compression, for logos.
        _ => Codec::Other,
    }
}

/// Whether the times are in fields, in the header at the start of the data.
pub(super) fn has_fields(data: &[u8]) -> bool {
    u32_at(data, 8) == Some(0)
}

/// Reads the header of the packet at the start of the data.
pub(super) fn parse(data: &[u8], offset: u64) -> Option<Item> {
    if !data.starts_with(SYNC) {
        return None;
    }
    let is_old = has_fields(data);
    let size = u32_at(data, 12)? as usize;
    let least = if is_old { 60 } else { 72 };
    if size < least || size > LARGEST || size % 4 != 0 {
        return None;
    }
    let header = data.get(..size)?;
    let number = |at| u32_at(header, at).unwrap_or(0);
    let numbers = (0..size).step_by(4).map(number);
    // Together they have to be 0.
    if numbers.fold(0u32, u32::wrapping_add) != 0 {
        return None;
    }
    let long = |at| i64::from(number(at)) | i64::from(number(at + 4) & 0x7fff_ffff) << 32;
    let (time, units, details) = match is_old {
        true => (number(24).into(), number(28).into(), 32),
        false => (long(24), long(32), 40),
    };
    let start = offset + size as u64;
    let mut chunk = Chunk {
        offset,
        data: start,
        size: 0,
        stream: 0,
        kind: 0,
        time,
        units,
        samples: None,
        is_key: None,
        is_cut: false,
    };
    match number(16) {
        0 => {
            let format = number(details);
            // Lines from outside of the picture, and other data.
            let before = u64::from(number(details + 12)) + u64::from(number(details + 20));
            chunk.data += before;
            chunk.size = number(details + 4) as usize;
            chunk.stream = VIDEO;
            chunk.kind = (format & 15) as u8;
            // 0 and 1 are keys, 2 refers to others, and 3 has B-frames.
            chunk.is_key = Some(format >> 22 & 3 < 2);
        }
        1 => {
            let details = details + if is_old { 8 } else { 0 };
            let format = number(details);
            let bits = format & 63;
            let channels = number(details + 4).count_ones();
            let bytes = u64::from(channels) * u64::from(number(details + 8));
            chunk.size = usize::try_from(bytes).ok()?;
            chunk.stream = SOUND;
            chunk.kind = bits as u8;
            if format >> 6 & 63 != bits || !matches!(bits, 16 | 20 | 24 | 32) || channels == 0 {
                // Not known.
                chunk.kind = 0;
            } else {
                let count = u64::from(number(details + 8)) * 8 / u64::from(bits);
                chunk.samples = Some((0, u32::try_from(count).ok()?));
            }
        }
        _ => {
            let more = if number(details) == 1 {
                number(details + 8)
            } else {
                0
            };
            return Some(Item {
                end: start + u64::from(number(details + 4)) + u64::from(more),
                chunk: None,
                has_list: false,
            });
        }
    }
    Some(Item {
        end: chunk.data + chunk.size as u64,
        chunk: Some(chunk),
        has_list: false,
    })
}

/// Puts the samples of the channels next to each other. In the file, one channel comes
/// after the other. 20 bits become 24.
pub(super) fn interleave(data: &[u8], bits: u8, samples: u32) -> Vec<u8> {
    let samples = samples as usize;
    let width = usize::from(bits.div_ceil(8));
    // Two samples of 20 bits are together.
    let size = samples * usize::from(bits) / 8;
    if size == 0 {
        return Vec::new();
    }
    let channels = data.len() / size;
    let frame = channels * width;
    let mut out = vec![0; samples * frame];
    for (channel, data) in data.chunks_exact(size).enumerate() {
        let mut put = |sample: usize, bytes: &[u8]| {
            let at = sample * frame + channel * width;
            if let Some(place) = out.get_mut(at..at + width) {
                place.copy_from_slice(bytes);
            }
        };
        if bits == 20 {
            for (pair, bytes) in data.chunks(5).enumerate() {
                let value = bytes
                    .iter()
                    .rev()
                    .fold(0, |value, &byte| value << 8 | u64::from(byte));
                for half in 0..2 {
                    let sample = (value >> (20 * half) & 0xf_ffff) << 4;
                    put(2 * pair + half, &sample.to_le_bytes()[..3]);
                }
            }
        } else {
            let samples = data.chunks_exact(width).enumerate();
            samples.for_each(|(sample, bytes)| put(sample, bytes));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channels_next_to_each_other() {
        let data = [1, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(interleave(&data, 16, 2), [1, 2, 5, 6, 3, 4, 7, 8]);
        // 0x12345 and 0xabcde.
        let data = [0x45, 0x23, 0xe1, 0xcd, 0xab];
        let expected = [0x50, 0x34, 0x12, 0xe0, 0xcd, 0xab];
        assert_eq!(interleave(&data, 20, 2), expected);
    }
}
