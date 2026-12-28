//! FLIC of Autodesk Animator (`.fli`, `.flc`), and variants of it in games. All
//! numbers have the lowest byte first.
//!
//! The file is a list of chunks, each with its size and type. Most of them are
//! pictures, which again have chunks inside. There is no index.

use std::io::{Read, Seek};

use super::{Contents, Frame, Layout, Part, Parts, Sound, le16, le32, read};
use crate::frames::reduced;
use crate::source::Source;
use crate::{AudioInfo, Codec, Error, PcmFormat, Result, Track, VideoInfo};

const HEADER: u64 = 128;

/// In some games, the header is only the start of the usual one.
const SHORT_HEADER: u64 = 12;

/// How long pictures last if the file does not tell, in 1/70 seconds.
const USUAL_TIME: u32 = 5;

/// Files with 320x200 pixels and 64 levels of each color.
const FLI: u16 = 0xaf11;
const FLC: u16 = 0xaf12;
/// The same with more than 256 colors.
const FLX: u16 = 0xaf44;

const PICTURE: u16 = 0xf1fa;
const OTHER_PICTURE: u16 = 0xf5fa;
/// Sound, which only some games have.
const SOUND: u16 = 0xaaaa;
/// The size of a header after that of the chunk, which the size does not include.
const SOUND_HEADER: u32 = 10;
const SOUND_RATE: u32 = 22050;

fn has_short_header(start: &[u8]) -> bool {
    le16(start, 16) == Some(PICTURE)
}

pub(super) fn detect(start: &[u8]) -> bool {
    let number = |at| le16(start, at).unwrap_or(0);
    let is_small = number(8) <= 8192 && number(10) <= 8192;
    if !matches!(number(4), FLI | FLC | FLX) || !is_small {
        return false;
    }
    if has_short_header(start) {
        return true;
    }
    let is_known = matches!(
        number(HEADER as usize + 4),
        0xf100..=0xf1ff | OTHER_PICTURE | SOUND
    );
    is_known && number(12) <= 32 && le32(start, 16).is_some_and(|time| time <= 10_000)
}

/// What is at a place in the file.
struct Chunk {
    kind: u16,
    /// The size as the file says.
    size: u32,
    /// The size as the chunks inside of a picture say.
    inner_size: u64,
    is_key: bool,
}

impl Chunk {
    /// Whether the chunks inside fill this one, up to a few bytes.
    fn fits(&self) -> bool {
        let rest = u64::from(self.size).checked_sub(self.inner_size);
        rest.is_some_and(|rest| rest < 16)
    }

    /// Reads the headers of a chunk and of those inside of it, if this looks like one.
    fn read<R: Read + Seek>(source: &mut Source<R>, offset: u64) -> Result<Option<Chunk>> {
        /// The header of a picture.
        const PICTURE_HEADER: u32 = 16;
        /// More than any picture has.
        const MAX_CHUNKS: u16 = 64;
        let header = read(source, offset, PICTURE_HEADER.into())?;
        let (Some(size), Some(kind)) = (le32(&header, 0), le16(&header, 4)) else {
            return Ok(None);
        };
        let is_picture = matches!(kind, PICTURE | OTHER_PICTURE);
        let is_known = is_picture || matches!(kind, 0xf100..=0xf1ff | SOUND);
        // Pictures can be cut off, but anything else that is too large is something else.
        let is_whole = offset + u64::from(size) <= source.length();
        if !is_known || size < 6 || !is_picture && !is_whole {
            return Ok(None);
        }
        let mut chunk = Chunk {
            kind,
            size,
            inner_size: size.into(),
            is_key: false,
        };
        if kind == SOUND {
            chunk.size = size.saturating_add(6 + SOUND_HEADER);
            chunk.inner_size = chunk.size.into();
        }
        let Some(count) = le16(&header, 6).filter(|_| is_picture) else {
            return Ok(Some(chunk));
        };
        if size < PICTURE_HEADER || count > MAX_CHUNKS {
            return Ok(None);
        }
        let mut inside = u64::from(PICTURE_HEADER);
        let (mut has_colors, mut is_whole) = (false, false);
        for _ in 0..count {
            let start = read(source, offset + inside, 10)?;
            let (Some(size), Some(kind)) = (le32(&start, 0), le16(&start, 4)) else {
                break;
            };
            match kind {
                // One part with all 256 colors.
                4 | 11 => has_colors |= start.get(6..10) == Some(&[1, 0, 0, 0]),
                // Black, with a run length for each line, or not compressed.
                13 | 15 | 16 => is_whole = true,
                _ => {}
            }
            if size < 6 {
                break;
            }
            inside += u64::from(size);
        }
        chunk.inner_size = inside;
        chunk.is_key = is_whole && has_colors;
        Ok(Some(chunk))
    }
}

/// Finds the next picture after a damaged part.
fn find_picture<R: Read + Seek>(source: &mut Source<R>, from: u64) -> Result<Option<u64>> {
    const SIZE: u64 = 64 << 10;
    let mut position = from;
    while position < source.length() {
        let data = read(source, position, SIZE)?;
        for at in 0..data.len().saturating_sub(5) {
            if le16(&data, at + 4) != Some(PICTURE) {
                continue;
            }
            let place = position + at as u64;
            let chunk = Chunk::read(source, place)?;
            if chunk.is_some_and(|chunk| chunk.fits()) {
                return Ok(Some(place));
            }
        }
        // The next part can start with the end of a header that is cut in two.
        position += SIZE - 5;
    }
    Ok(None)
}

/// Finds where a chunk ends, and where the next one starts.
fn find_end<R: Read + Seek>(
    source: &mut Source<R>,
    offset: u64,
    chunk: &Chunk,
) -> Result<(u64, Option<u64>)> {
    let end = offset + u64::from(chunk.size);
    let inner_end = offset + chunk.inner_size;
    // In some games, the first picture is smaller than it says.
    for end in [end, inner_end] {
        if end == source.length() {
            return Ok((end, None));
        }
        if Chunk::read(source, end)?.is_some() {
            return Ok((end, Some(end)));
        }
    }
    // If something is missing in this chunk, the next one starts before its end.
    let next = find_picture(source, offset + 6)?;
    Ok((next.map_or(end, |next| next.min(end)), next))
}

pub(super) fn open<R: Read + Seek>(source: &mut Source<R>) -> Result<Contents> {
    let mut header = read(source, 0, HEADER)?;
    let number = |at| le16(&header, at).ok_or(Error::Invalid("the header of FLIC"));
    let (kind, count) = (number(4)?, number(6)?);
    let (width, height) = (number(8)?, number(10)?);
    let is_short = has_short_header(&header);
    let time = match is_short {
        true => 0,
        false => le32(&header, 16).unwrap_or(0),
    };
    let mut unit = match (time, kind) {
        (0, _) => (USUAL_TIME, 70),
        (_, FLI) => (time, 70),
        _ => (time, 1000),
    };
    // The numbers are for 320x200 pixels on a screen with 4:3, where the pixels are
    // higher than wide, and there they are 6 and 5.
    let aspect = (le16(&header, 40), le16(&header, 38));
    let pixel_aspect = match aspect {
        (Some(x @ 1..), Some(y @ 1..)) if kind != FLI && !is_short => {
            Some(reduced((x.into(), y.into())))
        }
        _ => None,
    };

    let mut frames: Vec<Frame> = Vec::new();
    let mut pictures = 0;
    let mut sound_size = 0;
    let mut position = Some(if is_short { SHORT_HEADER } else { HEADER });
    // Where sound starts that belongs to the next picture.
    let mut start = None;
    while let Some(offset) = position {
        let Some(chunk) = Chunk::read(source, offset)? else {
            position = find_picture(source, offset)?;
            continue;
        };
        let (end, next) = find_end(source, offset, &chunk)?;
        position = next;
        let is_picture = matches!(chunk.kind, PICTURE | OTHER_PICTURE);
        if chunk.kind == SOUND {
            if sound_size == 0 {
                sound_size = chunk.size - 6 - SOUND_HEADER;
            }
            if start.is_none() && next.is_some() {
                start = Some(offset);
                continue;
            }
        }
        if is_picture || chunk.kind == SOUND {
            let offset = start.take().unwrap_or(offset);
            let size = (end - offset).try_into().unwrap_or(u32::MAX);
            let is_key = is_picture && (pictures == 0 || chunk.is_key);
            let mut frame = Frame::regular(pictures, offset, size, is_key);
            frame.duration = is_picture.into();
            frames.push(frame);
            pictures += usize::from(is_picture);
        }
    }
    // One more picture leads back to the start for repeating.
    if count > 0 && pictures == usize::from(count) + 1 {
        if let Some(last) = frames.iter().rposition(|frame| frame.duration > 0) {
            frames.remove(last);
        }
    }

    header.truncate(if is_short { SHORT_HEADER } else { HEADER } as usize);
    let mut tracks = vec![Track {
        codec: Codec::Flic,
        config: Some(header),
        video: (width > 0 && height > 0).then_some(VideoInfo {
            width: width.into(),
            height: height.into(),
            pixel_aspect,
        }),
        ..Track::default()
    }];
    let mut sounds = Vec::new();
    if sound_size > 0 {
        // The header is wrong about the time then.
        unit = (sound_size, SOUND_RATE);
        let pcm = PcmFormat {
            bits: 8,
            is_float: false,
            is_signed: false,
            is_big_endian: false,
        };
        tracks.push(Track {
            id: 1,
            codec: Codec::Pcm,
            audio: Some(AudioInfo {
                channels: 1,
                sample_rate: SOUND_RATE,
                pcm: Some(pcm),
            }),
            ..Track::default()
        });
        sounds.push(Sound {
            sample_rate: SOUND_RATE,
            sample_size: 1,
            has_size: false,
            is_planar: false,
        });
    }
    Ok(Contents {
        layout: Layout::Flic,
        tracks,
        sounds,
        frames,
        unit,
    })
}

pub(super) fn parts<R: Read + Seek>(source: &mut Source<R>, frame: &Frame) -> Result<Parts> {
    let mut parts = Parts::default();
    let mut offset = frame.offset;
    let end = frame.offset + u64::from(frame.size);
    while offset < end {
        let start = read(source, offset, 6)?;
        let (Some(size), Some(kind)) = (le32(&start, 0), le16(&start, 4)) else {
            break;
        };
        let rest = (end - offset) as u32;
        if kind == SOUND {
            let header = 6 + SOUND_HEADER;
            let part = Part {
                offset: offset + u64::from(header),
                size: size.min(rest.saturating_sub(header)),
            };
            parts.sounds.push((0, part));
            offset += u64::from(header) + u64::from(size);
        } else if matches!(kind, PICTURE | OTHER_PICTURE) {
            let chunk = Chunk::read(source, offset)?;
            parts.is_damaged = chunk.is_none_or(|chunk| chunk.inner_size > rest.into());
            let size = size.min(rest);
            parts.picture = Some(Part { offset, size });
            break;
        } else {
            offset += u64::from(size.max(6));
        }
    }
    Ok(parts)
}
