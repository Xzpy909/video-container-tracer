//! Bink of RAD Game Tools, versions 1.x. All numbers have the lowest byte first.
//!
//! The header is followed by the places of all frames. A frame has the size and the
//! contents of each sound track, and then the picture.

use std::io::{Read, Seek};

use super::{Contents, Frame, Layout, Part, Parts, Sound, le16, le32, read};
use crate::source::Source;
use crate::{AudioInfo, Codec, Error, Result, Track, VideoInfo};

/// The size of the header without what depends on the version and the sound tracks.
const HEADER: usize = 44;

/// More than any file has.
const MAX_SOUNDS: u32 = 256;

const STEREO: u16 = 0x2000;
const DCT: u16 = 0x1000;

/// Finds the header. In files of SMUSH, it follows after some blocks.
pub(super) fn find(start: &[u8]) -> Option<usize> {
    const BLOCK: usize = 512;
    let is_header = |at: &usize| {
        let header = &start[*at..];
        let number = |at| le32(header, at).unwrap_or(0);
        matches!(header, [b'B', b'I', b'K', b'b' | b'f'..=b'i' | b'k', ..])
            && number(8) > 0
            && (1..=32768).contains(&number(20))
            && (1..=32768).contains(&number(24))
            && number(28) > 0
            && number(32) > 0
    };
    let last = match start.starts_with(b"SMUS") {
        true => start.len(),
        false => 1,
    };
    (0..last.min(start.len())).step_by(BLOCK).find(is_header)
}

/// The shape of the pixels, if the picture is to be made larger in one direction.
fn pixel_aspect(flags: u32) -> Option<(u32, u32)> {
    match flags >> 28 {
        1 | 2 => Some((1, 2)),
        3 => Some((2, 1)),
        _ => None,
    }
}

pub(super) fn open<R: Read + Seek>(source: &mut Source<R>) -> Result<Contents> {
    let start = read(source, 0, 128 << 10)?;
    let base = find(&start).ok_or(Error::Invalid("the header of Bink"))? as u64;
    let header = read(source, base, HEADER as u64)?;
    let number = |at| le32(&header, at).ok_or(Error::Invalid("the header of Bink"));
    let end = base + u64::from(number(4)?) + 8;
    let (count, sound_count) = (number(8)?, number(40)?);
    if sound_count > MAX_SOUNDS {
        return Err(Error::Invalid("the number of sound tracks"));
    }
    let fourcc = *header.first_chunk().unwrap_or(b"BIKi");
    let mut tracks = vec![Track {
        codec: Codec::BinkVideo,
        fourcc: Some(fourcc),
        config: Some(header[36..40].to_vec()),
        video: Some(VideoInfo {
            width: number(20)?,
            height: number(24)?,
            pixel_aspect: pixel_aspect(number(36)?),
        }),
        ..Track::default()
    }];

    // Version k has something else in between.
    let mut at = base + HEADER as u64 + if fourcc[3] == b'k' { 4 } else { 0 };
    // Three lists: how large the sound can be, its format, and its number.
    let lists = read(source, at, u64::from(sound_count) * 12)?;
    at += u64::from(sound_count) * 12;
    let mut sounds = Vec::new();
    for sound in 0..sound_count as usize {
        let format = (sound_count as usize + sound) * 4;
        let id = le32(&lists, (2 * sound_count as usize + sound) * 4);
        let (Some(rate), Some(flags), Some(id)) =
            (le16(&lists, format), le16(&lists, format + 2), id)
        else {
            return Err(Error::Invalid("the sound tracks"));
        };
        let channels = if flags & STEREO != 0 { 2 } else { 1 };
        tracks.push(Track {
            id,
            codec: match flags & DCT != 0 {
                true => Codec::BinkAudioDct,
                false => Codec::BinkAudioRdft,
            },
            fourcc: Some(fourcc),
            config: Some(fourcc.to_vec()),
            audio: Some(AudioInfo {
                channels,
                sample_rate: rate.into(),
                pcm: None,
            }),
            ..Track::default()
        });
        sounds.push(Sound {
            sample_rate: u32::from(rate).max(1),
            sample_size: 2 * channels,
            has_size: true,
            is_planar: false,
        });
    }

    let table = read(source, at, u64::from(count) * 4)?;
    let places = table.chunks_exact(4).filter_map(|place| le32(place, 0));
    let places: Vec<u32> = places.collect();
    let mut frames = Vec::new();
    // If the list is damaged, no part of the file is in more than one frame.
    let mut last_end = 0;
    for (number, &place) in places.iter().enumerate() {
        let offset = base + u64::from(place & !1);
        let next = places.get(number + 1);
        let next = next.map_or(end, |next| base + u64::from(next & !1));
        let size = next.saturating_sub(offset).try_into().unwrap_or(u32::MAX);
        if offset >= last_end && size > 0 && size >= sound_count * 4 {
            let is_key = number == 0 || place & 1 != 0;
            frames.push(Frame::regular(number, offset, size, is_key));
            last_end = next;
        }
    }
    Ok(Contents {
        layout: Layout::Bink,
        tracks,
        sounds,
        frames,
        unit: (number(32)?, number(28)?),
    })
}

pub(super) fn parts<R: Read + Seek>(
    source: &mut Source<R>,
    frame: &Frame,
    sound_count: usize,
) -> Result<Parts> {
    let mut parts = Parts::default();
    let mut offset = frame.offset;
    let mut rest = frame.size;
    for sound in 0..sound_count {
        let size = le32(&read(source, offset, 4)?, 0);
        let left = rest.checked_sub(4);
        let Some((size, left)) = size.zip(left).filter(|(size, left)| size <= left) else {
            return Ok(parts);
        };
        offset += 4;
        // Smaller ones are empty.
        if size >= 4 {
            parts.sounds.push((sound, Part { offset, size }));
        }
        offset += u64::from(size);
        rest = left - size;
    }
    parts.picture = Some(Part { offset, size: rest });
    Ok(parts)
}
