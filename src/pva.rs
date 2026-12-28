//! PVA, which TechnoTrend made for recordings of its cards for digital television.
//!
//! It has one video and one audio track in small packets. Video comes without the
//! headers of PES packets, and only with the lower 32 bits of its times. Sound still
//! has these headers, so its times are complete.

use std::io::{Read, Seek};
use std::ops::Range;

use crate::Result;
use crate::pes::{self, Parsed, PesHeader};
use crate::ps::{self, Item, Kind, PRIVATE_1, Pack};
use crate::source::Source;

const HEADER: usize = 8;

/// The most contents a packet can have.
const MAX_CONTENTS: usize = 0x17f8;

const VIDEO: u8 = 1;
const SOUND: u8 = 2;

/// The flag for a time at the start of video.
const HAS_TIME: u8 = 0x10;

/// Which ID the video gets, as in a program stream.
const VIDEO_ID: u8 = 0xe0;

/// No recording has more bytes in a second.
const RATE: u64 = 4_000_000;

/// How much to read at once when looking for a packet.
const PART: usize = 64 << 10;

/// How far away the sound may be that completes the time of a picture.
const NEAR: u64 = 4 << 20;

pub(crate) struct Packets<R> {
    source: Source<R>,
    buffer: Vec<u8>,
    /// The ID of the sound, which only the first part of a PES packet has.
    sound: Option<u8>,
    /// The last packet, and the last counters of video and sound before its end.
    last: (Range<u64>, [Option<u8>; 2]),
    /// The last time of the sound, and the next one with the part of the file that it
    /// comes after.
    last_sound: Option<u64>,
    next_sound: Option<(Range<u64>, Option<u64>)>,
}

#[derive(Clone, Copy)]
struct Header {
    stream: u8,
    counter: u8,
    flags: u8,
    size: usize,
}

fn header(data: &[u8]) -> Option<Header> {
    let &[b'A', b'V', stream, counter, 0x55, flags, high, low] = data.first_chunk()? else {
        return None;
    };
    let size = usize::from(u16::from_be_bytes([high, low]));
    let is_valid = stream > 0 && flags & 0xe0 == 0 && size <= MAX_CONTENTS;
    is_valid.then_some(Header {
        stream,
        counter,
        flags,
        size,
    })
}

/// Whether a packet starts at a place, and another one after it if the data is long
/// enough.
fn is_packet(data: &[u8], at: usize) -> bool {
    header(&data[at..]).is_some_and(|this| {
        let rest = data.get(at + HEADER + this.size..).unwrap_or(&[]);
        rest.len() < HEADER || header(rest).is_some()
    })
}

pub(crate) fn detect(start: &[u8]) -> bool {
    let is_known = |header: Header| matches!(header.stream, VIDEO | SOUND);
    header(start).is_some_and(is_known) && is_packet(start, 0)
}

/// Reads the header of the PES packet that starts with some sound, if one does.
fn sound_header(data: &[u8]) -> Option<(u8, PesHeader, usize)> {
    let id = *data.get(3)?;
    if !matches!(id, 0xc0..=0xdf | PRIVATE_1) {
        return None;
    }
    match pes::parse(data) {
        Parsed::Header(header, size) => Some((id, header, size)),
        Parsed::Incomplete | Parsed::Invalid => None,
    }
}

/// Completes a time of which only 32 bits are known with one that is close.
fn complete(time: u32, near: u64) -> u64 {
    const RANGE: u64 = 1 << 33;
    let distance = |time: &u64| {
        let ahead = time.wrapping_sub(near) % RANGE;
        ahead.min(RANGE - ahead)
    };
    let time = u64::from(time);
    let other = time + RANGE / 2;
    [time, other]
        .into_iter()
        .min_by_key(distance)
        .unwrap_or(time)
}

impl<R: Read + Seek> Packets<R> {
    pub fn new(source: Source<R>) -> Packets<R> {
        Packets {
            source,
            buffer: Vec::new(),
            sound: None,
            last: (0..0, [None; 2]),
            last_sound: None,
            next_sound: None,
        }
    }

    /// Reads into the buffer.
    fn fill(&mut self, position: u64, size: usize) -> Result<()> {
        self.buffer.resize(size, 0);
        let count = self.source.read_at(position, &mut self.buffer)?;
        self.buffer.truncate(count);
        Ok(())
    }

    /// Finds the next packet from a position on.
    fn search(&mut self, mut position: u64) -> Result<Option<u64>> {
        const OVERLAP: usize = 2 * HEADER + MAX_CONTENTS;
        loop {
            self.fill(position, PART)?;
            let is_last = self.buffer.len() < PART;
            let end = match is_last {
                true => self.buffer.len(),
                false => PART - OVERLAP,
            };
            if let Some(at) = (0..end).find(|&at| is_packet(&self.buffer, at)) {
                return Ok(Some(position + at as u64));
            }
            if is_last {
                return Ok(None);
            }
            position += end as u64;
        }
    }

    /// Finds the next time of the sound. Also returns the place where it is, or where the
    /// search ended.
    fn sound_after(&mut self, mut position: u64) -> Result<(u64, Option<u64>)> {
        let end = position.saturating_add(NEAR);
        while position < end {
            self.fill(position, HEADER + 32)?;
            let Some(this) = header(&self.buffer) else {
                match self.search(position)? {
                    Some(next) => position = next,
                    None => break,
                }
                continue;
            };
            let sound = sound_header(&self.buffer[HEADER..]).filter(|_| this.stream == SOUND);
            if let Some(time) = sound.and_then(|(_, header, _)| header.presentation) {
                return Ok((position, Some(time)));
            }
            position += (HEADER + this.size) as u64;
        }
        Ok((end, None))
    }

    /// The whole time of a picture.
    fn video_time(&mut self, time: u32, position: u64) -> Result<u64> {
        // What comes next has the same clock, even if another recording starts here.
        let near = match &self.next_sound {
            Some((part, near)) if part.contains(&position) => *near,
            _ => {
                let (end, near) = self.sound_after(position)?;
                self.next_sound = Some((position..end, near));
                near
            }
        };
        let near = near.or(self.last_sound);
        Ok(near.map_or(time.into(), |near| complete(time, near)))
    }
}

impl<R: Read + Seek> ps::Packets for Packets<R> {
    const IS_PLAIN: bool = true;
    const HAS_ROUGH_CLOCK: bool = true;

    fn length(&self) -> u64 {
        self.source.length()
    }

    fn offset(&self, position: u64) -> u64 {
        position
    }

    fn contents(&self, range: Range<usize>) -> &[u8] {
        &self.buffer[range]
    }

    fn next(&mut self, position: &mut u64) -> Result<Option<Item>> {
        self.fill(*position, HEADER)?;
        let mut is_after_gap = false;
        if header(&self.buffer).is_none() {
            let Some(found) = self.search(*position)? else {
                return Ok(None);
            };
            is_after_gap = true;
            *position = found;
            self.fill(found, HEADER)?;
        }
        let Some(this) = header(&self.buffer) else {
            return Ok(None);
        };
        let start = *position;
        let size = HEADER + this.size;
        let time = match (this.stream, this.flags & HAS_TIME) {
            (VIDEO, HAS_TIME) => {
                self.fill(start, HEADER + 4)?;
                let time = self.buffer[HEADER..].first_chunk().copied();
                let time = time.filter(|_| this.size >= 4).map(u32::from_be_bytes);
                time.map(|time| self.video_time(time, start)).transpose()?
            }
            _ => None,
        };
        // Together with the start of the next one, to see if this is whole.
        self.fill(start, size + HEADER)?;
        let mut is_cut = self.buffer.len() < size;
        let mut end = start + size.min(self.buffer.len()) as u64;
        let next = self.buffer.get(size..).unwrap_or(&[]);
        if next.len() == HEADER && header(next).is_none() {
            // Something is missing, so the next packet can be inside of this one.
            let inside = (HEADER..size).find(|&at| header(&self.buffer[at..]).is_some());
            end = inside.map_or(end, |at| start + at as u64);
            is_cut = true;
        }
        self.buffer.truncate((end - start) as usize);

        let (last, mut counters) = self.last.clone();
        let is_again = last == (start..end);
        if last.end != start && !is_again {
            // The rest of a PES packet has no use without its start.
            counters = [None; 2];
            self.sound = None;
        }
        if let Some(last) = counters.get_mut(usize::from(this.stream) - 1) {
            let expected = last.filter(|_| !is_again).map(|last| last.wrapping_add(1));
            is_after_gap |= expected.is_some_and(|expected| expected != this.counter);
            *last = Some(this.counter);
        }
        self.last = (start..end, counters);
        *position = end;

        let mut pack = None;
        let all = self.buffer.len();
        let kind = match this.stream {
            VIDEO => {
                pack = time.map(|clock| Pack { clock, rate: RATE });
                let header = PesHeader {
                    presentation: time,
                    ..PesHeader::default()
                };
                let time = if time.is_some() { 4 } else { 0 };
                Kind::Packet(VIDEO_ID, header, (HEADER + time).min(all)..all)
            }
            SOUND => match (sound_header(&self.buffer[HEADER..]), self.sound) {
                (Some((id, header, size)), _) => {
                    self.sound = Some(id);
                    if let Some(clock) = header.presentation {
                        self.last_sound = Some(clock);
                        pack = Some(Pack { clock, rate: RATE });
                    }
                    Kind::Packet(id, header, HEADER + size..all)
                }
                (None, Some(id)) => Kind::Packet(id, PesHeader::default(), HEADER..all),
                (None, None) => Kind::Other,
            },
            _ => Kind::Other,
        };
        Ok(Some(Item {
            position: start,
            end,
            kind,
            pack,
            is_after_gap,
            is_cut,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn completing_times() {
        const HALF: u64 = 1 << 32;
        assert_eq!(complete(5, 100), 5);
        assert_eq!(complete(5, HALF + 100), HALF + 5);
        assert_eq!(complete(5, HALF - 100), HALF + 5);
        assert_eq!(complete(u32::MAX, HALF + 100), HALF - 1);
        // The whole time starts again too.
        assert_eq!(complete(5, 2 * HALF - 100), 5);
        assert_eq!(complete(u32::MAX, 100), 2 * HALF - 1);
    }
}
