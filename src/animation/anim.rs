//! ANIM of the Amiga, which is IFF with a picture (`ILBM`) for each frame. All
//! numbers have the highest byte first.
//!
//! The first picture is whole, and most others are changes (`DLTA`). These are for the
//! picture before the last one, because programs drew on two in turn. Some files have
//! sound in the same chunks (`SXHD` and `SBDY`).

use std::io::{Read, Seek};

use super::{Contents, Frame, Layout, Part, Parts, Sound, read};
use crate::frames::reduced;
use crate::source::Source;
use crate::{AudioInfo, Codec, Error, PcmFormat, Result, Track, VideoInfo};

/// Units of time in a second.
const RATE: u32 = 60;

/// How long pictures last if the file does not tell. This is a guess.
const USUAL_TIME: u32 = 4;

pub(super) fn detect(start: &[u8]) -> bool {
    start.starts_with(b"FORM") && start.get(8..12) == Some(b"ANIM")
}

fn be32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u32::from_be_bytes(*bytes))
}

fn be16(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u16::from_be_bytes(*bytes).into())
}

#[derive(Clone, Copy)]
struct Chunk {
    name: [u8; 4],
    /// Where the contents start.
    offset: u64,
    size: u32,
}

impl Chunk {
    fn read<R: Read + Seek>(source: &mut Source<R>, offset: u64) -> Result<Option<Chunk>> {
        let header = read(source, offset, 8)?;
        let name = header.first_chunk().copied();
        let is_name = |name: &[u8; 4]| name.iter().all(|byte| (b' '..=b'~').contains(byte));
        let chunk = name.filter(is_name).zip(be32(&header, 4));
        Ok(chunk.map(|(name, size)| Chunk {
            name,
            offset: offset + 8,
            size,
        }))
    }

    fn end(&self) -> u64 {
        self.offset + u64::from(self.size)
    }

    /// Where the next one starts.
    fn next(&self) -> u64 {
        self.end() + u64::from(self.size & 1)
    }

    fn contents<R: Read + Seek>(&self, source: &mut Source<R>) -> Result<Vec<u8>> {
        /// More than the chunks have that this is for.
        const MAX: u32 = 1 << 20;
        read(source, self.offset, self.size.min(MAX).into())
    }

    /// The chunks in the one with a frame. The last ones can have more sound than there
    /// is space for, because some program did not count it.
    fn inside<R: Read + Seek>(&self, source: &mut Source<R>) -> Result<Vec<Chunk>> {
        /// More than any picture has.
        const MAX: usize = 256;
        let mut chunks = Vec::new();
        let mut position = self.offset + 4;
        while position + 8 <= self.end() && chunks.len() < MAX {
            let Some(mut chunk) = Chunk::read(source, position)? else {
                break;
            };
            position = chunk.next();
            if chunk.end() > self.end() {
                let is_last = !is_frame(source, self.next())?;
                if &chunk.name != b"SBDY" || !is_last {
                    chunk.size = (self.end() - chunk.offset) as u32;
                }
            }
            chunks.push(chunk);
        }
        Ok(chunks)
    }
}

fn is_frame<R: Read + Seek>(source: &mut Source<R>, offset: u64) -> Result<bool> {
    let start = read(source, offset, 12)?;
    Ok(start.starts_with(b"FORM") && start.get(8..12) == Some(b"ILBM"))
}

/// Finds the next frame after a damaged part.
fn find_frame<R: Read + Seek>(source: &mut Source<R>, from: u64) -> Result<Option<u64>> {
    const SIZE: u64 = 64 << 10;
    const NAME: u64 = 12;
    let mut position = from;
    while position < source.length() {
        let data = read(source, position, SIZE)?;
        let found = data.windows(NAME as usize).position(|name| {
            let (start, end) = (&name[..4], &name[8..]);
            start == b"FORM" && end == b"ILBM"
        });
        if let Some(at) = found {
            return Ok(Some(position + at as u64));
        }
        position += SIZE - NAME + 1;
    }
    Ok(None)
}

/// What is known about a frame before all of them are.
#[derive(Default)]
struct Picture {
    offset: u64,
    size: u32,
    /// The time in its header.
    time: Option<u32>,
    /// Whether it needs no other picture, and has its colors.
    is_whole: bool,
    /// Whether it is a change of the picture right before it.
    is_from_last: bool,
    is_empty: bool,
}

/// Describes the sound from the contents of `SXHD`.
fn sound(header: &[u8]) -> Option<(Track, Sound)> {
    /// The rate of the clock that the sound chip divides.
    const CLOCK: u32 = 3_579_545;
    let bits = u32::from(*header.first()?);
    let period = be32(header, 6)?;
    let compression = be32(header, 10)?;
    let channels = if *header.get(15)? == 2 { 2 } else { 1 };
    let sample_rate = match be32(header, 16)? {
        0 => CLOCK.checked_div(period)?,
        rate => rate,
    };
    if !matches!(bits, 8 | 16) || compression != 0 || sample_rate == 0 {
        return None;
    }
    let pcm = PcmFormat {
        bits,
        is_float: false,
        is_signed: true,
        is_big_endian: true,
    };
    let track = Track {
        id: 1,
        codec: Codec::Pcm,
        audio: Some(AudioInfo {
            channels,
            sample_rate,
            pcm: Some(pcm),
        }),
        ..Track::default()
    };
    let sound = Sound {
        sample_rate,
        sample_size: channels * bits / 8,
        has_size: false,
        is_planar: channels == 2,
    };
    Some((track, sound))
}

fn video(header: &[u8]) -> Option<VideoInfo> {
    let pixel_aspect = match (header.get(14), header.get(15)) {
        (Some(&x @ 1..), Some(&y @ 1..)) => Some(reduced((x.into(), y.into()))),
        _ => None,
    };
    Some(VideoInfo {
        width: be16(header, 0)?,
        height: be16(header, 2)?,
        pixel_aspect,
    })
}

/// How many pictures there are without those that lead back to the start, if the file
/// tells.
fn count(listed: Option<usize>, order: Option<&[u8]>, all: usize) -> usize {
    // The highest number in the order. The numbers start with 1.
    let entries = order.unwrap_or(&[]).chunks_exact(4);
    let numbers = entries.filter_map(|entry| be16(entry, 0));
    let highest = numbers.max().map(|number| number as usize);
    let count = listed.or(highest).unwrap_or(all);
    // There are two of them, or some programs wrote only one.
    let is_likely = count > 0 && count < all && count + 2 >= all;
    if is_likely { count } else { all }
}

pub(super) fn open<R: Read + Seek>(source: &mut Source<R>) -> Result<Contents> {
    let mut pictures: Vec<Picture> = Vec::new();
    let mut track = Track {
        codec: Codec::Anim,
        ..Track::default()
    };
    let mut sound_track = None;
    let mut listed = None;
    let mut position = 12;
    while position < source.length() {
        let is_frame = is_frame(source, position)?;
        let chunk = Chunk::read(source, position)?;
        // This can also be something damaged with a wrong size.
        let chunk = chunk.filter(|chunk| is_frame || chunk.end() <= source.length());
        let Some(chunk) = chunk else {
            match find_frame(source, position + 1)? {
                Some(next) => position = next,
                None => break,
            }
            continue;
        };
        if !is_frame {
            if &chunk.name == b"ANSQ" {
                track.config = Some(chunk.contents(source)?);
            }
            position = chunk.next();
            continue;
        }
        let inside = chunk.inside(source)?;
        let mut picture = Picture {
            offset: position,
            is_empty: true,
            ..Picture::default()
        };
        position = chunk.next();
        let (mut has_picture, mut has_colors) = (false, false);
        for part in inside {
            match &part.name {
                b"BMHD" if track.video.is_none() => track.video = video(&part.contents(source)?),
                b"DPAN" if listed.is_none() => {
                    listed = be16(&part.contents(source)?, 2).map(|count| count as usize);
                }
                b"ANHD" => {
                    let header = part.contents(source)?;
                    picture.time = be32(&header, 14);
                    picture.is_from_last = header.get(18) == Some(&1);
                }
                b"SXHD" if sound_track.is_none() => sound_track = sound(&part.contents(source)?),
                b"CMAP" => has_colors = true,
                b"BODY" => (has_picture, picture.is_empty) = (true, false),
                b"DLTA" => picture.is_empty = false,
                _ => {}
            }
            position = position.max(part.next());
        }
        picture.is_whole = has_picture && has_colors;
        picture.size = (position - picture.offset).try_into().unwrap_or(u32::MAX);
        pictures.push(picture);
    }
    if pictures.is_empty() {
        return Err(Error::Invalid("there are no pictures"));
    }

    let count = count(listed, track.config.as_deref(), pictures.len());
    let has_times = pictures.iter().any(|picture| picture.time > Some(0));
    // If the first picture has a time, all of them tell how long they are shown.
    // Otherwise it is how long the one before was shown.
    let is_own = pictures[0].time > Some(0);
    let mut frames = Vec::new();
    let mut start = 0u64;
    for (number, picture) in pictures.iter().take(count).enumerate() {
        let next = pictures.get(number + 1);
        let from = match is_own {
            true => picture,
            false => next.unwrap_or(picture),
        };
        let duration = match has_times {
            true => from.time.unwrap_or(0),
            false => USUAL_TIME,
        };
        // The next change can be for the picture before this one.
        let is_enough = next.is_none_or(|next| next.is_whole || next.is_from_last);
        frames.push(Frame {
            offset: picture.offset,
            size: picture.size,
            start,
            duration,
            is_key: !picture.is_empty && (number == 0 || picture.is_whole && is_enough),
        });
        start = start.saturating_add(duration.into());
    }
    let (sound_track, sound) = sound_track.unzip();
    Ok(Contents {
        layout: Layout::Anim,
        tracks: [Some(track), sound_track].into_iter().flatten().collect(),
        sounds: sound.into_iter().collect(),
        frames,
        unit: (1, RATE),
    })
}

pub(super) fn parts<R: Read + Seek>(
    source: &mut Source<R>,
    frame: &Frame,
    sound_count: usize,
) -> Result<Parts> {
    let mut parts = Parts::default();
    let Some(chunk) = Chunk::read(source, frame.offset)? else {
        return Ok(parts);
    };
    let part = |chunk: &Chunk| Part {
        offset: chunk.offset,
        size: chunk.size,
    };
    for inner in chunk.inside(source)? {
        match &inner.name {
            b"SBDY" if sound_count > 0 => parts.sounds.push((0, part(&inner))),
            b"BODY" | b"DLTA" => parts.picture = Some(part(&chunk)),
            _ => {}
        }
    }
    Ok(parts)
}
