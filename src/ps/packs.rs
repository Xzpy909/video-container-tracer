//! Finding the packs and packets of a program stream in a file (ISO/IEC 11172-1
//! and 13818-1, clause 2.5).

use std::io::{Read, Seek};
use std::ops::Range;

use crate::pes::{self, Parsed, PesHeader, timestamp};
use crate::source::Source;
use crate::{Error, Format, Result};

/// How far into the file the first pack may be.
const SEARCH: usize = 64 << 10;

/// The longest packet, with the start code of what follows.
const MAX_PACKET: usize = 6 + 0xffff + 4;

/// A packet of video may have no size. Damaged files must not fill the memory.
const MAX_OPEN_PACKET: usize = 16 << 20;

/// A sector of a CD, and which part of it has the contents on a Video CD.
const SECTOR: u64 = 2352;
const CONTENTS: Range<usize> = 24..2348;
const CONTENTS_SIZE: u64 = 2324;
const SECTOR_SYNC: [u8; 12] = [0, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 0];

const PACK: u8 = 0xba;
const END: u8 = 0xb9;
const MAP: u8 = 0xbc;
const PADDING: u8 = 0xbe;
pub(crate) const PRIVATE_1: u8 = 0xbd;
pub(super) const EXTENDED: u8 = 0xfd;

/// Where the packets come from. Other formats have the same kind of contents in
/// packets of their own.
pub(crate) trait Packets {
    /// Whether the stream ID tells all. In program streams, private streams can have
    /// several tracks, with a header that tells which.
    const IS_PLAIN: bool;

    /// Whether the clock comes from the times of pictures and sound, which are not quite
    /// in order.
    const HAS_ROUGH_CLOCK: bool;

    /// The size of everything, in the same units as positions.
    fn length(&self) -> u64;

    /// Whether it is from the PSP, where private streams have other contents.
    fn is_psp(&self) -> bool {
        false
    }

    /// Where a position is in the file.
    fn offset(&self, position: u64) -> u64;

    /// The contents of the last item.
    fn contents(&self, range: Range<usize>) -> &[u8];

    /// Reads what is at a position, or after it if there is something else, and
    /// moves the position after it. Returns `None` at the end.
    fn next(&mut self, position: &mut u64) -> Result<Option<Item>>;

    /// Finds the first item with a clock from a position on.
    fn find_pack(&mut self, mut position: u64) -> Result<Option<(u64, Pack)>> {
        /// Damaged files may have no clock for long.
        const FAR: u64 = 4 << 20;
        let end = position.saturating_add(FAR);
        while position < end {
            let Some(item) = self.next(&mut position)? else {
                break;
            };
            if let Some(pack) = item.pack {
                return Ok(Some((item.position, pack)));
            }
        }
        Ok(None)
    }

    /// The next clock from a position on, if it is close.
    fn next_clock(&mut self, mut position: u64) -> Result<Option<u64>> {
        for _ in 0..64 {
            match self.next(&mut position)? {
                Some(Item {
                    pack: Some(pack), ..
                }) => return Ok(Some(pack.clock)),
                Some(_) => {}
                None => break,
            }
        }
        Ok(None)
    }
}

pub(crate) struct Packs<R> {
    source: Source<R>,
    /// How large the header of a file of the PSP is, which is left out.
    psp: Option<u64>,
    /// Where the sectors start, if there are any.
    sectors: Option<u64>,
    /// The last sector that was read, and its number.
    sector: (u64, Vec<u8>),
    length: u64,
    buffer: Vec<u8>,
}

/// A pack header or a packet.
pub(crate) struct Item {
    pub position: u64,
    /// Where the next one starts.
    pub end: u64,
    pub kind: Kind,
    /// The clock, if there is one here.
    pub pack: Option<Pack>,
    /// Whether something before it was skipped.
    pub is_after_gap: bool,
    /// Whether its end is missing.
    pub is_cut: bool,
}

pub(crate) enum Kind {
    /// The program stream map, which is in this part of `Packs::contents`.
    Map(Range<usize>),
    /// The stream ID, and where the contents are.
    Packet(u8, PesHeader, Range<usize>),
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Pack {
    /// When it arrives, in units of 1/90000 seconds.
    pub clock: u64,
    /// The highest number of bytes in a second.
    pub rate: u64,
}

/// Reads a pack header, and tells how long it is.
fn pack(data: &[u8]) -> Option<(Pack, usize)> {
    if !data.starts_with(&[0, 0, 1, PACK]) || data.len() < 12 {
        return None;
    }
    let rate = |bits: u32| u64::from(bits) * 50;
    if data[4] >> 4 == 2 {
        let clock = timestamp(&data[4..9])?;
        let bits = u32::from_be_bytes([0, data[9] & 0x7f, data[10], data[11]]) >> 1;
        let rate = rate(bits);
        return Some((Pack { clock, rate }, 12));
    }
    if data.len() < 13 || data[4] & 0xc4 != 0x44 || data[6] & data[8] & 4 == 0 {
        return None;
    }
    let byte = |index: usize| u64::from(data[index]);
    let clock = (byte(4) >> 3 & 7) << 30
        | (byte(4) & 3) << 28
        | byte(5) << 20
        | (byte(6) >> 3) << 15
        | (byte(6) & 3) << 13
        | byte(7) << 5
        | byte(8) >> 3;
    let bits = u32::from_be_bytes([0, data[10], data[11], data[12]]) >> 2;
    let rate = rate(bits);
    Some((Pack { clock, rate }, 14))
}

/// How many bytes without a meaning follow a pack header of this size.
fn stuffing(data: &[u8], size: usize) -> usize {
    match size {
        14 => usize::from(data.get(13).map_or(0, |byte| byte & 7)),
        _ => 0,
    }
}

/// Reads the header of a packet of MPEG-1, which can be mixed with those of
/// MPEG-2.
pub(crate) fn packet(data: &[u8]) -> Parsed {
    let Some(&[_, _, _, id, high, low]) = data.first_chunk() else {
        return Parsed::Incomplete;
    };
    let filler = data[6..].iter().take(16).take_while(|&&byte| byte == 0xff);
    let mut position = 6 + filler.count();
    let is_newer = data.get(6).is_none_or(|byte| byte >> 6 == 2);
    if is_newer || matches!(id, 0xbc | 0xbe | 0xbf | 0xf0..=0xf2 | 0xf8 | 0xff) {
        return pes::parse(data);
    }
    // The size of the buffer.
    if data.get(position).is_some_and(|byte| byte >> 6 == 1) {
        position += 2;
    }
    let time = |at: usize| data.get(at..at + 5).map(timestamp);
    let mut header = PesHeader::default();
    match data.get(position).map(|byte| byte >> 4) {
        None => return Parsed::Incomplete,
        Some(2) => {
            let Some(presentation) = time(position) else {
                return Parsed::Incomplete;
            };
            header.presentation = presentation;
            position += 5;
        }
        Some(3) => {
            let Some((presentation, decoding)) = time(position).zip(time(position + 5)) else {
                return Parsed::Incomplete;
            };
            (header.presentation, header.decoding) = (presentation, decoding);
            position += 10;
        }
        Some(0) if data[position] == 15 => position += 1,
        Some(_) => return Parsed::Invalid,
    }
    let length = usize::from(u16::from_be_bytes([high, low]));
    if length > 0 {
        header.size = Some((length + 6).saturating_sub(position));
    }
    Parsed::Header(header, position)
}

/// Whether something of a program stream starts at the start of the data. Video
/// has other start codes.
fn is_start(data: &[u8]) -> bool {
    matches!(data, [0, 0, 1, END..=0xff, ..])
}

/// The size of a packet from its header. The header must be there.
fn size_of(data: &[u8]) -> usize {
    6 + usize::from(u16::from_be_bytes([data[4], data[5]]))
}

/// How many packs and packets follow each other, up to 4.
fn chain(data: &[u8], mut at: usize) -> usize {
    let mut count = 0;
    while count < 4 {
        let rest = data.get(at..).unwrap_or(&[]);
        if !is_start(rest) {
            // There can be zeros between them.
            match rest.iter().position(|&byte| byte != 0) {
                Some(zeros) if zeros > 2 && count > 0 => {
                    at += zeros - 2;
                    if is_start(&data[at..]) {
                        continue;
                    }
                }
                _ => {}
            }
            return count;
        }
        at += match (rest[3], pack(rest)) {
            (PACK, None) => return count,
            (PACK, Some((_, size))) => size + stuffing(rest, size),
            (END, _) => 4,
            _ if rest.len() < 6 => return count + 1,
            _ => size_of(rest),
        };
        count += 1;
    }
    count
}

/// Whether the data is from the start of a program stream.
fn is_program_stream(data: &[u8]) -> bool {
    let zeros = data.iter().take_while(|&&byte| byte == 0).count();
    let first = zeros.saturating_sub(2);
    let has_pack = |at: usize| pack(&data[at..]).is_some();
    if has_pack(first) && chain(data, first) >= 2 || chain(data, first) == 4 {
        return true;
    }
    let end = data.len().min(SEARCH);
    (first..end).any(|at| data[at] == 0 && has_pack(at) && chain(data, at) == 4)
}

/// Where the sectors of a Video CD start. Windows puts a header before them.
fn find_sectors(data: &[u8]) -> Option<u64> {
    let mut at = 0;
    if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"CDXA") {
        at = 12;
        loop {
            let header: &[u8; 8] = data.get(at..)?.first_chunk()?;
            let (name, size) = header.split_at(4);
            at += 8;
            if name == b"data" {
                break;
            }
            let size = size.try_into().map(u32::from_le_bytes).ok()?;
            at = at.checked_add(size.next_multiple_of(2) as usize)?;
        }
    }
    // Their second mode.
    let is_sector = data.get(at..)?.starts_with(&SECTOR_SYNC) && data.get(at + 15) == Some(&2);
    is_sector.then_some(at as u64)
}

pub(crate) fn detect(start: &[u8]) -> Option<Format> {
    if psp_header(start).is_some() {
        return Some(Format::Psmf);
    }
    if find_sectors(start).is_some() {
        return Some(Format::VideoCd);
    }
    is_program_stream(start).then_some(Format::MpegPs)
}

/// The size of the header that files of the PSP (PSMF) have before the program stream.
fn psp_header(start: &[u8]) -> Option<u64> {
    let &[b'P', b'S', b'M', b'F', b'0', _, _, _, a, b, c, d] = start.first_chunk()? else {
        return None;
    };
    let size = u32::from_be_bytes([a, b, c, d]);
    (size >= 16).then_some(size.into())
}

impl<R: Read + Seek> Packs<R> {
    pub fn open(mut source: Source<R>, format: Format) -> Result<Packs<R>> {
        let mut psp = None;
        if format == Format::Psmf {
            let mut start = [0; 16];
            let count = source.read_at(0, &mut start)?;
            psp = psp_header(&start[..count]);
            source.skip(psp.unwrap_or(0));
        }
        let length = source.length();
        let mut packs = Packs {
            source,
            psp,
            sectors: None,
            sector: (u64::MAX, Vec::new()),
            length,
            buffer: Vec::new(),
        };
        let mut start = vec![0; SEARCH + MAX_PACKET];
        if format == Format::VideoCd {
            let count = packs.read_at(0, &mut start)?;
            let first = find_sectors(&start[..count]).ok_or(Error::UnknownFormat)?;
            packs.sectors = Some(first);
            packs.length = (length - first) / SECTOR * CONTENTS_SIZE;
            // It can be another kind of CD.
            let count = packs.read_at(0, &mut start)?;
            if !is_program_stream(&start[..count]) {
                return Err(Error::Unsupported("CD without MPEG video"));
            }
        }
        Ok(packs)
    }

    /// Reads as much of the program stream as fits into `data`, or less at the
    /// end.
    fn read_at(&mut self, position: u64, data: &mut [u8]) -> Result<usize> {
        let Some(first) = self.sectors else {
            return self.source.read_at(position, data);
        };
        let mut count = 0;
        while count < data.len() {
            let position = position + count as u64;
            if position >= self.length {
                break;
            }
            let number = position / CONTENTS_SIZE;
            if self.sector.0 != number {
                let mut sector = vec![0; SECTOR as usize];
                self.sector.0 = u64::MAX;
                self.source.read_at(first + number * SECTOR, &mut sector)?;
                // Sectors of other data and empty ones do not belong to it.
                if !sector.starts_with(&SECTOR_SYNC) || sector[18] & 0x20 == 0 {
                    sector.fill(0);
                }
                self.sector = (number, sector);
            }
            let rest = &self.sector.1[CONTENTS][(position % CONTENTS_SIZE) as usize..];
            let size = rest.len().min(data.len() - count);
            data[count..count + size].copy_from_slice(&rest[..size]);
            count += size;
        }
        Ok(count)
    }

    /// Reads into the buffer.
    fn fill(&mut self, position: u64, size: usize) -> Result<()> {
        let mut buffer = std::mem::take(&mut self.buffer);
        buffer.resize(size, 0);
        let count = self.read_at(position, &mut buffer)?;
        buffer.truncate(count);
        self.buffer = buffer;
        Ok(())
    }

    /// Reads what starts at a position, whose start is in the buffer. Returns
    /// `None` if it is not valid.
    fn item(&mut self, position: u64) -> Result<Option<Item>> {
        let item = |size: usize, kind: Kind| Item {
            position,
            end: position + size as u64,
            kind,
            pack: None,
            is_after_gap: false,
            is_cut: false,
        };
        let id = self.buffer[3];
        if id == PACK {
            let Some((pack, size)) = pack(&self.buffer) else {
                return Ok(None);
            };
            let size = size + stuffing(&self.buffer, size);
            return Ok(Some(Item {
                pack: Some(pack),
                ..item(size, Kind::Other)
            }));
        }
        if id == END {
            return Ok(Some(item(4, Kind::Other)));
        }
        if self.buffer.len() < 6 {
            return Ok(None);
        }
        let mut size = size_of(&self.buffer);
        let mut is_cut = false;
        if size == 6 && matches!(id, 0xe0..=0xef) {
            size = self.open_packet(position)?;
        } else {
            self.fill(position, size + 4)?;
            if self.buffer.len() < size {
                is_cut = true;
                size = self.buffer.len();
            }
            // After a hole in the file, the size is wrong.
            let next = &self.buffer[size..];
            if !next.iter().zip(&[0, 0]).all(|(a, b)| a == b) || next.get(2) > Some(&1) {
                let mut packs = self.buffer.windows(14).enumerate().skip(6);
                if let Some((at, _)) = packs.find(|(_, data)| pack(data).is_some()) {
                    size = at;
                }
                is_cut = true;
            }
        }
        let kind = match id {
            PADDING => Kind::Other,
            MAP => Kind::Map(6..size),
            _ => match packet(&self.buffer[..size]) {
                Parsed::Header(header, start) => Kind::Packet(id, header, start..size),
                Parsed::Incomplete | Parsed::Invalid => Kind::Other,
            },
        };
        Ok(Some(Item {
            is_cut,
            ..item(size, kind)
        }))
    }

    /// Reads a packet that does not tell its size, and returns the size.
    fn open_packet(&mut self, position: u64) -> Result<usize> {
        let mut size = SEARCH;
        let mut searched = 6;
        loop {
            self.fill(position, size)?;
            let mut rest = self.buffer.windows(4).enumerate().skip(searched);
            if let Some((at, _)) = rest.find(|(_, data)| is_start(data)) {
                return Ok(at);
            }
            if self.buffer.len() < size || size >= MAX_OPEN_PACKET {
                return Ok(self.buffer.len());
            }
            searched = size - 3;
            size *= 4;
        }
    }

    /// Finds the next pack or packet. Also returns whether there are only zeros
    /// before it.
    fn search(&mut self, mut position: u64, only_packs: bool) -> Result<Option<(u64, bool)>> {
        let mut is_empty = true;
        loop {
            self.fill(position, 2 * MAX_PACKET)?;
            let data = &self.buffer;
            let is_last = data.len() < 2 * MAX_PACKET;
            let end = if is_last {
                data.len().saturating_sub(3)
            } else {
                MAX_PACKET
            };
            let mut at = 0;
            while at < end {
                // Most bytes cannot be the end of a start code.
                if data[at + 2] > 1 {
                    is_empty = false;
                    at += 3;
                    continue;
                }
                let rest = &data[at..];
                if is_start(rest) {
                    let is_valid = match rest[3] {
                        PACK => pack(rest).is_some(),
                        END => false,
                        _ if only_packs || rest.len() < 6 => false,
                        // Something has to follow, or a filler.
                        _ => match &rest[size_of(rest).min(rest.len())..] {
                            [] => size_of(rest) == rest.len(),
                            next => is_start(next) || next.starts_with(&[0; 4]),
                        },
                    };
                    if is_valid {
                        return Ok(Some((position + at as u64, is_empty)));
                    }
                }
                is_empty &= rest[0] == 0;
                at += 1;
            }
            if is_last {
                return Ok(None);
            }
            position += at as u64;
        }
    }
}

impl<R: Read + Seek> Packets for Packs<R> {
    const IS_PLAIN: bool = false;
    const HAS_ROUGH_CLOCK: bool = false;

    fn length(&self) -> u64 {
        self.length
    }

    fn is_psp(&self) -> bool {
        self.psp.is_some()
    }

    fn offset(&self, position: u64) -> u64 {
        match self.sectors {
            Some(first) => {
                let sector = first + position / CONTENTS_SIZE * SECTOR;
                sector + CONTENTS.start as u64 + position % CONTENTS_SIZE
            }
            None => position + self.psp.unwrap_or(0),
        }
    }

    fn contents(&self, range: Range<usize>) -> &[u8] {
        &self.buffer[range]
    }

    fn next(&mut self, position: &mut u64) -> Result<Option<Item>> {
        let mut is_after_gap = false;
        loop {
            self.fill(*position, 14)?;
            if self.buffer.len() < 4 {
                return Ok(None);
            }
            if is_start(&self.buffer) {
                if let Some(mut item) = self.item(*position)? {
                    item.is_after_gap = is_after_gap;
                    *position = item.end;
                    return Ok(Some(item));
                }
                *position += 4;
                is_after_gap = true;
            }
            let Some((found, is_empty)) = self.search(*position, false)? else {
                *position = self.length;
                return Ok(None);
            };
            is_after_gap |= !is_empty;
            *position = found;
        }
    }

    fn find_pack(&mut self, position: u64) -> Result<Option<(u64, Pack)>> {
        let Some((position, _)) = self.search(position, true)? else {
            return Ok(None);
        };
        self.fill(position, 14)?;
        Ok(pack(&self.buffer).map(|(pack, _)| (position, pack)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs() {
        let data = [
            0, 0, 1, 0xba, 0x44, 0, 0x04, 0, 0x0c, 1, 0, 0x31, 0x3b, 0xf8,
        ];
        let (found, size) = pack(&data).unwrap();
        assert_eq!((found.clock, size), (1, 14));
        assert_eq!(found.rate, 157_500);
        // MPEG-1.
        let data = [0, 0, 1, 0xba, 0x21, 0, 1, 0, 3, 0x80, 0x1b, 0x91];
        let (found, size) = pack(&data).unwrap();
        assert_eq!((found.clock, size), (1, 12));
        assert_eq!(found.rate, 176_400);
    }

    #[test]
    fn packets_of_mpeg_1() {
        let start = [0, 0, 1, 0xc0, 0, 20];
        let parse = |rest: &[u8]| packet(&[&start, rest].concat());
        let times = |presentation, decoding, size| PesHeader {
            presentation,
            decoding,
            size: Some(size),
            ..PesHeader::default()
        };
        let time = [0x31, 0, 1, 0, 3, 0x11, 0, 1, 0, 5];
        let all = [&[0xff, 0xff, 0x40, 32], &time[..]].concat();
        let expected = times(Some(1), Some(2), 6);
        assert_eq!(parse(&all), Parsed::Header(expected, 20));
        for end in 1..all.len() {
            assert_eq!(parse(&all[..end]), Parsed::Incomplete);
        }
        assert_eq!(
            parse(&[0x21, 0, 1, 0, 3]),
            Parsed::Header(times(Some(1), None, 15), 11)
        );
        assert_eq!(parse(&[15]), Parsed::Header(times(None, None, 19), 7));
        assert_eq!(parse(&[0]), Parsed::Invalid);
    }
}
