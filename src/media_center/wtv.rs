//! WTV, the format of Windows Media Center since 2008. The contents are in a file
//! named `timeline`, which consists of chunks: descriptions of the streams, times, and
//! parts of the streams.

use std::io::{Read, Seek};

use super::files::{Directory, File};
use super::media_type::MediaType;
use super::{Chunk, Detail, Event, Times};
use crate::asf::header::{Guid, guid, text};
use crate::source::Source;
use crate::windows::u32_at;
use crate::{Error, Result};

const DATA: Guid = guid(0xc2d2c395, 0x9a7e, 0x11da, 0x8bf7_0007_e95e_ad8d);
const TIMES: Guid = guid(0x1be6055b, 0xa997, 0x4349, 0x8817_1a65_5a29_8a97);
const SYNC: Guid = guid(0xc2d2c397, 0x9a7e, 0x11da, 0x8bf7_0007_e95e_ad8d);
const INDEX: Guid = guid(0xc2d2c396, 0x9a7e, 0x11da, 0x8bf7_0007_e95e_ad8d);
const STREAM: Guid = guid(0x2313a4ed, 0xbf2d, 0x454f, 0xad8a_d95b_a7f9_1fee);

const LANGUAGE: Guid = guid(0xe292666d, 0x9c02, 0x448d, 0xaa8d_781a_93fd_c395);
const SOUND_PURPOSE: Guid = guid(0x501cbfbe, 0xb849, 0x42ce, 0x9be9_3db8_69fb_82b3);
const SCRAMBLING: Guid = guid(0x4bd4e1c4, 0x90a1, 0x4109, 0x8236_27f0_0e7d_cc5b);
const PROTECTION: Guid = guid(0x40749583, 0x6b9d, 0x4eec, 0xb43c_67a1_801e_1a9b);
/// These have a descriptor as in the tables of a broadcast: for the sound, what the
/// receiver should tell apart, subtitles and teletext.
const DESCRIPTORS: [Guid; 4] = [
    guid(0x107bd41c, 0xa6da, 0x4691, 0x8369_11b2_cdaa_288e),
    guid(0xcaf1ab68, 0xe153, 0x4d41, 0xa6b3_a7c9_98db_75ee),
    guid(0x5dcec048, 0xd0b9, 0x4163, 0x872c_4f32_223b_e88a),
    guid(0x9599d950, 0x5f33, 0x4617, 0xaf7c_1e54_b510_daa3),
];

const ATTRIBUTE: Guid = guid(0x6dd7fe5a, 0x1dc8, 0x4a8f, 0x9922_fab1_1c38_1453);

/// Type, size, stream and the number of the chunk.
const HEADER: u64 = 32;

/// Larger chunks only come from damage.
const MAX_CHUNK: u32 = 64 << 20;

/// Chunks start at multiples of this.
const ALIGNMENT: u64 = 8;

pub(super) struct Wtv<R> {
    source: Source<R>,
    timeline: File,
    /// Where the next chunk is.
    pub position: u64,
    /// Whether there may be no chunk at this position.
    is_lost: bool,
    /// Whether the recording is protected against copies.
    pub is_protected: bool,
    /// Where the times of the next part of a stream are, the stream, and the times.
    times: Option<(u64, u32, Times)>,
}

impl<R: Read + Seek> Wtv<R> {
    pub fn open(mut source: Source<R>) -> Result<Wtv<R>> {
        const MAX_ATTRIBUTES: u64 = 16 << 20;
        let directory = Directory::read(&mut source)?;
        let timeline = directory.open(&mut source, "timeline")?;
        let timeline = timeline.ok_or(Error::Invalid("there is no timeline"))?;
        let mut is_protected = false;
        let attributes = "table.0.entries.legacy_attrib";
        // If they are damaged, nothing else depends on them.
        if let Ok(Some(file)) = directory.open(&mut source, attributes) {
            let size = file.length().min(MAX_ATTRIBUTES);
            let data = file.read(&mut source, 0, size)?;
            is_protected = has_protection(&data);
        }
        Ok(Wtv {
            source,
            timeline,
            position: 0,
            is_lost: false,
            is_protected,
            times: None,
        })
    }

    pub fn end(&self) -> u64 {
        self.timeline.length()
    }

    /// Where a position in the timeline is in the file.
    pub fn place(&self, position: u64) -> u64 {
        self.timeline.place(position)
    }

    /// Goes to a position, or to the next chunk after it.
    pub fn go_to(&mut self, position: u64) {
        self.position = position.next_multiple_of(ALIGNMENT);
        self.is_lost = true;
        self.times = None;
    }

    pub fn next_event(&mut self) -> Result<Option<Event>> {
        if std::mem::take(&mut self.is_lost) {
            self.position = self.find_chunk(self.position)?;
        }
        loop {
            let at = self.position;
            let header = self.timeline.read(&mut self.source, at, HEADER)?;
            let mut found = chunk(&header);
            if let Some((_, size, _)) = found.filter(|_| !is_common(&header)) {
                // Others are only likely if something known follows, because the header
                // has nothing else to check.
                let next = at + u64::from(size).next_multiple_of(ALIGNMENT);
                let next = self.timeline.read(&mut self.source, next, HEADER)?;
                found = found.filter(|_| chunk(&next).is_some());
            }
            let Some((kind, size, stream)) = found else {
                self.times = None;
                self.position = self.find_chunk(at + ALIGNMENT)?;
                if self.position >= self.end() {
                    self.position = self.end();
                    return Ok(None);
                }
                return Ok(Some(Event::Gap));
            };
            self.position = at + u64::from(size).next_multiple_of(ALIGNMENT);
            let is_known = matches!(
                kind,
                DATA | TIMES | STREAM | LANGUAGE | SOUND_PURPOSE | SCRAMBLING | PROTECTION
            );
            if !is_known && !DESCRIPTORS.contains(&kind) {
                continue;
            }
            let size = u64::from(size) - HEADER;
            let contents = self.timeline.read(&mut self.source, at + HEADER, size)?;
            if kind == DATA {
                let times = self.times.take().filter(|&(_, of, _)| of == stream);
                if contents.is_empty() {
                    continue;
                }
                return Ok(Some(Event::Data(Chunk {
                    stream,
                    position: times.map_or(at, |(at, ..)| at),
                    times: times.map_or(Times::default(), |(.., times)| times),
                    is_cut: (contents.len() as u64) < size,
                    data: contents,
                })));
            }
            if kind == TIMES {
                let flags = u32_at(&contents, 32);
                let times = Times::parse(&contents, flags);
                self.times = Some((at, stream, times));
                continue;
            }
            if let Some(event) = describe(kind, stream, at, &contents) {
                return Ok(Some(event));
            }
        }
    }

    /// Finds the next chunk after a damaged part or in the middle of one.
    fn find_chunk(&mut self, mut from: u64) -> Result<u64> {
        const PART: u64 = 64 << 10;
        while from < self.end() {
            let data = self.timeline.read(&mut self.source, from, PART + HEADER)?;
            let places = (0..PART as usize).step_by(ALIGNMENT as usize);
            for at in places.take_while(|at| at + HEADER as usize <= data.len()) {
                let header = &data[at..at + HEADER as usize];
                if is_common(header) && chunk(header).is_some() {
                    return Ok(from + at as u64);
                }
            }
            from += PART;
        }
        Ok(self.end())
    }
}

/// Whether a chunk is one of those that every file has many of.
fn is_common(header: &[u8]) -> bool {
    let common = [DATA, TIMES, SYNC, INDEX, STREAM];
    common.iter().any(|kind| header.starts_with(kind))
}

/// Reads the header of a chunk: its type, size and stream.
fn chunk(header: &[u8]) -> Option<(Guid, u32, u32)> {
    let size = u32_at(header, 16)?;
    let stream = u32_at(header, 20)?;
    // What the upper two bits are for is not known.
    let is_likely = header.len() as u64 == HEADER
        && (HEADER as u32..=MAX_CHUNK).contains(&size)
        && stream & 0x3fff_8000 == 0;
    is_likely.then_some((*header.first_chunk()?, size, stream & 0x7fff))
}

/// Reads what a chunk says about a stream. `data` is what follows the header.
fn describe(kind: Guid, stream: u32, position: u64, data: &[u8]) -> Option<Event> {
    let detail = match kind {
        STREAM => {
            return Some(Event::Stream {
                stream,
                position,
                kind: MediaType::parse(data.get(28..)?)?,
            });
        }
        LANGUAGE => Detail::Language(*data.get(12..)?.first_chunk()?),
        SOUND_PURPOSE => Detail::SoundPurpose(*data.get(8)?),
        SCRAMBLING => Detail::Scrambled(u32_at(data, 12)? != 0),
        PROTECTION => Detail::Protected,
        _ => {
            let &[tag, size] = data.get(8..)?.first_chunk()?;
            let contents = data.get(10..)?;
            let size = usize::from(size).min(contents.len());
            Detail::Descriptor(tag, contents[..size].to_vec())
        }
    };
    Some(Event::Detail(stream, detail))
}

/// Whether the attributes of the recording say that it is protected.
fn has_protection(mut data: &[u8]) -> bool {
    while data.starts_with(&ATTRIBUTE) {
        let Some(size) = u32_at(data, 20) else {
            break;
        };
        let rest = &data[24..];
        let name = text(rest);
        let end = rest.chunks_exact(2).position(|unit| unit == [0, 0]);
        let Some(value) = end.and_then(|end| rest.get(2 * end + 2..)) else {
            break;
        };
        if name == "WM/WMRVContentProtected" {
            const TEXT: u32 = 1;
            return match u32_at(data, 16) {
                Some(TEXT) => text(value).eq_ignore_ascii_case("true"),
                _ => u32_at(value, 0).is_some_and(|value| value != 0),
            };
        }
        data = value.get(size as usize..).unwrap_or(&[]);
    }
    false
}
