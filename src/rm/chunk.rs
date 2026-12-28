//! Packets in the data. Files can have several `DATA` objects, each with some of the
//! tracks.

use std::io::{Read, Seek};

use super::header::u16_at;
use crate::Result;
use crate::source::Source;

/// The size of the type and size of an object, with its version.
pub(super) const OBJECT: usize = 10;

/// What comes before the packets in a `DATA` object.
pub(super) const DATA_HEADER: u64 = 18;

/// How much of a damaged part to look at at once.
const PART: usize = 64 << 10;

/// The largest header of a packet.
const HEADER: usize = 13;

/// What the start of a packet says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Header {
    pub offset: u64,
    /// Where the contents are.
    pub data: u64,
    pub size: usize,
    pub stream: u16,
    pub rule: u16,
    pub time: Time,
    /// Whether it is, or belongs to, something that can be decoded alone. For sound
    /// this is where a group of packets starts.
    pub is_key: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Time {
    /// As in the file.
    Milliseconds(u32),
    /// Counted by this library, for files that have none.
    Nanoseconds(i64),
}

/// How the packets are stored.
#[derive(Debug, Clone, Copy)]
pub(super) enum Packets {
    /// With headers.
    Usual,
    /// Files with only sound have none. All packets have the same size, and some of
    /// them belong together. These have a duration in nanoseconds.
    Sound {
        size: usize,
        group: usize,
        duration: i64,
    },
}

#[derive(Debug)]
pub(super) struct Chunk {
    pub start: u64,
    pub end: u64,
    pub packets: Packets,
    /// The streams that are in it.
    pub streams: Vec<u16>,
    position: u64,
    next: Option<Header>,
    /// Whether something was left out before `next`.
    has_gap: bool,
}

/// Reads up to a number of bytes, or less at the end of the file.
pub(super) fn read<R: Read + Seek>(
    source: &mut Source<R>,
    at: u64,
    size: usize,
) -> Result<Vec<u8>> {
    let rest = source.length().saturating_sub(at);
    let mut data = vec![0; rest.min(size as u64) as usize];
    let count = source.read_at(at, &mut data)?;
    data.truncate(count);
    Ok(data)
}

/// Reads the header of a packet, if there can be one.
fn parse(data: &[u8], offset: u64, streams: &[u16]) -> Option<Header> {
    let version = u16_at(data, 0)?;
    let header = match version {
        0 => 12,
        1 => 13,
        _ => return None,
    };
    let size = usize::from(u16_at(data, 2)?).checked_sub(header)?;
    let stream = u16_at(data, 4)?;
    if !streams.contains(&stream) || data.len() < header {
        return None;
    }
    let time = super::header::u32_at(data, 6)?;
    let (rule, is_key) = match version {
        0 => (data[10].into(), data[11] & 2 != 0),
        // Streams usually have two rules, and the server only starts to send with the
        // first one.
        _ => {
            let rule = u16_at(data, 10)?;
            (rule, rule % 2 == 0)
        }
    };
    Some(Header {
        offset,
        data: offset + header as u64,
        size,
        stream,
        rule,
        time: Time::Milliseconds(time),
        is_key,
    })
}

impl Chunk {
    pub fn new(start: u64, end: u64, packets: Packets) -> Chunk {
        Chunk {
            start,
            end: end.max(start),
            packets,
            streams: Vec::new(),
            position: start,
            next: None,
            has_gap: false,
        }
    }

    pub fn go_to(&mut self, position: u64) {
        self.position = position.clamp(self.start, self.end);
        self.next = None;
        self.has_gap = false;
    }

    /// Where reading goes on.
    pub fn position(&self) -> u64 {
        self.next.map_or(self.position, |next| next.offset)
    }

    /// The next packet, which stays the next one.
    pub fn peek<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        streams: &[u16],
    ) -> Result<Option<Header>> {
        if self.next.is_none() && self.position < self.end {
            self.next = match self.packets {
                Packets::Usual => self.find(source, streams)?,
                Packets::Sound {
                    size,
                    group,
                    duration,
                } => {
                    let number = (self.position - self.start).div_ceil(size as u64);
                    let offset = self.start + number * size as u64;
                    let group_number = (number / group as u64) as i64;
                    (offset < self.end).then(|| Header {
                        offset,
                        data: offset,
                        size: size.min((self.end - offset) as usize),
                        stream: 0,
                        rule: 0,
                        time: Time::Nanoseconds(group_number.saturating_mul(duration)),
                        is_key: number % group as u64 == 0,
                    })
                }
            };
            self.position = match &self.next {
                Some(next) => next.data + next.size as u64,
                None => self.end,
            };
        }
        Ok(self.next)
    }

    /// Goes on after the next packet. Returns whether something was left out before
    /// it.
    pub fn advance(&mut self) -> bool {
        self.next = None;
        std::mem::take(&mut self.has_gap)
    }

    /// Finds the packet at the current position or after a damaged part.
    fn find<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        streams: &[u16],
    ) -> Result<Option<Header>> {
        let start = read(source, self.position, HEADER)?;
        if let Some(header) = parse(&start, self.position, streams) {
            return Ok(Some(header));
        }
        // The size of the data is often wrong, but this is what comes after it.
        if start.starts_with(b"INDX") || start.starts_with(b"DATA") {
            return Ok(None);
        }
        self.has_gap = true;
        let mut from = self.position;
        while from < self.end {
            let data = read(source, from, PART + HEADER)?;
            let count = data.len().min(PART);
            for at in 0..count {
                // Most places are not even close.
                if data[at] != 0 || data.get(at + 1).is_none_or(|&version| version > 1) {
                    continue;
                }
                let offset = from + at as u64;
                if offset >= self.end {
                    break;
                }
                let Some(header) = parse(&data[at..], offset, streams) else {
                    continue;
                };
                if self.goes_on(source, &header, streams)? {
                    return Ok(Some(header));
                }
            }
            if count < PART {
                break;
            }
            from += PART as u64;
        }
        Ok(None)
    }

    /// Whether other packets follow.
    fn goes_on<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        header: &Header,
        streams: &[u16],
    ) -> Result<bool> {
        const ENOUGH: usize = 3;
        let mut next = header.data + header.size as u64;
        for _ in 0..ENOUGH {
            if next == self.end {
                return Ok(true);
            }
            let data = read(source, next, HEADER)?;
            let Some(header) = parse(&data, next, streams) else {
                return Ok(data.starts_with(b"INDX"));
            };
            next = header.data + header.size as u64;
        }
        Ok(true)
    }
}
