//! The parts of the file: the header, and the data packets after it.

use std::io::{Read, Seek};

use super::header::{self, Headers, OBJECT, u64_at};
use super::packet::{DataPacket, Payload};
use crate::source::Source;
use crate::{Error, Result};

/// Larger packets only come from damage. Usually they have less than 64 KB.
const MAX_PACKET: u32 = 16 << 20;
const MIN_PACKET: u32 = 16;

/// Pictures with cover art can be in the header.
const MAX_HEADER: u64 = 256 << 20;

/// How most programs start each data packet.
const PACKET_START: [u8; 3] = [0x82, 0, 0];

/// A data packet with its place and contents.
pub(crate) struct Loaded {
    pub offset: u64,
    pub data: Vec<u8>,
    pub payloads: Vec<Payload>,
}

/// Reads up to a number of bytes, or less at the end of the file.
pub(crate) fn read<R: Read + Seek>(source: &mut Source<R>, at: u64, size: u64) -> Result<Vec<u8>> {
    let size = size.min(source.length().saturating_sub(at));
    let mut data = vec![0; size as usize];
    let count = source.read_at(at, &mut data)?;
    data.truncate(count);
    Ok(data)
}

/// Finds the object with the data. Returns where it is, and where it ends if that
/// is known.
fn find_data<R: Read + Seek>(source: &mut Source<R>, header: u64) -> Result<(u64, Option<u64>)> {
    let mut at = header;
    // There should be nothing in between.
    for _ in 0..16 {
        let object = read(source, at, OBJECT as u64)?;
        let Some(size) = u64_at(&object, 16) else {
            break;
        };
        let end = at.checked_add(size);
        if object.starts_with(&header::DATA) {
            // If the recording was interrupted, the size is still missing.
            return Ok((at, end.filter(|_| size > DATA_HEADER)));
        }
        match end {
            Some(end) if size >= OBJECT as u64 => at = end,
            _ => break,
        }
    }
    // The size of the header can be wrong.
    const NEAR: u64 = 1 << 20;
    let data = read(source, 0, NEAR)?;
    let mut windows = data.windows(header::DATA.len());
    let at = windows.position(|window| window == header::DATA);
    Ok((at.ok_or(Error::Invalid("there is no data"))? as u64, None))
}

/// The data object has its type and size, an identifier, the number of packets and
/// two other bytes before the packets.
const DATA_HEADER: u64 = 50;

/// The data packets of a file.
pub(crate) struct Packets<R> {
    pub source: Source<R>,
    /// Where the data packets start and end.
    pub start: u64,
    pub end: u64,
    pub packet_size: u32,
    /// Whether all packets start with `PACKET_START`.
    has_usual_start: bool,
    /// Where the next data packet is.
    pub position: u64,
}

pub(crate) struct Opened<R> {
    pub packets: Packets<R>,
    pub headers: Headers,
    /// Where the object with the data ends, if the file knows it.
    pub data_end: Option<u64>,
}

impl<R: Read + Seek> Packets<R> {
    /// Reads the header.
    pub fn open(mut source: Source<R>) -> Result<Opened<R>> {
        const HEADER: u64 = 30;
        let start = read(&mut source, 0, HEADER)?;
        let size = u64_at(&start, 16).ok_or(Error::Invalid("ASF header"))?;
        let (at, data_end) = find_data(&mut source, size)?;
        let header_end = at.clamp(HEADER, MAX_HEADER);
        let header = read(&mut source, HEADER, header_end - HEADER)?;
        let length = source.length();
        let start = at + DATA_HEADER;
        let end = data_end.unwrap_or(length).min(length);
        let headers = header::parse(&header, data_end.unwrap_or(length).saturating_sub(start))?;
        if headers.streams.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        if !(MIN_PACKET..=MAX_PACKET).contains(&headers.packet_size) {
            return Err(Error::Invalid("size of ASF packets"));
        }
        let has_usual_start = read(&mut source, start, 3)? == PACKET_START;
        Ok(Opened {
            packets: Packets {
                source,
                start,
                end,
                packet_size: headers.packet_size,
                has_usual_start,
                position: start,
            },
            headers,
            data_end,
        })
    }

    /// Reads the data packet at the current position, or the next one after a
    /// damaged part. Also returns whether there was one.
    pub fn load(&mut self) -> Result<(Option<Loaded>, bool)> {
        let size = u64::from(self.packet_size);
        let mut is_damaged = false;
        let loaded = loop {
            if self.position >= self.end {
                break None;
            }
            let offset = self.position;
            let mut data = read(&mut self.source, offset, size.min(self.end - offset))?;
            if data.is_empty() {
                // The file has become shorter.
                self.position = self.end;
                break None;
            }
            self.position = offset + size;
            let count = data.len();
            // The rest of a file that was cut off counts as contents.
            data.resize(size as usize, 0);
            if let Some(mut packet) = self.parse(&data) {
                is_damaged |= packet.is_damaged;
                for payload in &mut packet.payloads {
                    payload.data.end = payload.data.end.min(count);
                    payload.data.start = payload.data.start.min(payload.data.end);
                }
                break Some(Loaded {
                    offset,
                    data,
                    payloads: packet.payloads,
                });
            }
            is_damaged = true;
            self.position = self.find_packet(offset)?;
        };
        Ok((loaded, is_damaged))
    }

    fn parse(&self, data: &[u8]) -> Option<DataPacket> {
        let is_usual = data.starts_with(&PACKET_START);
        (is_usual || !self.has_usual_start)
            .then(|| DataPacket::parse(data))
            .flatten()
    }

    /// Finds the next data packet after a damaged one. If something was removed or
    /// added, it may be at any place.
    fn find_packet(&mut self, damaged: u64) -> Result<u64> {
        let size = self.packet_size as usize;
        let next = damaged + size as u64;
        let data = read(&mut self.source, damaged, 4 * size as u64)?;
        let is_packet = |at: usize| {
            let data = data.get(at..at + size);
            data.and_then(|data| self.parse(data))
                .is_some_and(|packet| !packet.is_damaged)
        };
        if data.len() < 2 * size || is_packet(size) {
            return Ok(next);
        }
        let mut places = (1..2 * size).filter(|&at| data[at..].starts_with(&PACKET_START));
        let found = places.find(|&at| is_packet(at) && is_packet(at + size));
        Ok(found.map_or(next, |at| damaged + at as u64))
    }
}
