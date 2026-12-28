//! The pages of an Ogg file (RFC 3533).

use std::io::{Read, Seek};

use super::codecs;
use crate::Result;
use crate::source::Source;
use crate::windows::u32_at;

/// The size of the header, without the sizes of the segments.
const HEADER: usize = 27;

/// No page is larger than this.
pub(super) const MAX_PAGE: u64 = (HEADER + 255 + 255 * 255) as u64;

const START: &[u8] = b"OggS\0";

/// The header of a page.
#[derive(Debug, Clone, Default)]
pub(super) struct Page {
    pub offset: u64,
    pub end: u64,
    /// The position in the stream after what ends in the page. What that means is
    /// different for each codec.
    pub granule: Option<i64>,
    /// The number of the stream.
    pub serial: u32,
    pub sequence: u32,
    /// Whether it starts with the rest of a packet.
    pub is_continued: bool,
    /// Whether a stream starts with it.
    pub is_first: bool,
    /// Whether a stream ends with it.
    pub is_last: bool,
    /// Some of it is wrong.
    pub is_damaged: bool,
    /// The sizes of the parts of packets. If one is less than 255, a packet ends.
    pub segments: Vec<u8>,
}

pub(super) struct Pages<R> {
    source: Source<R>,
    position: u64,
}

impl<R: Read + Seek> Pages<R> {
    pub fn new(source: Source<R>) -> Pages<R> {
        Pages {
            source,
            position: 0,
        }
    }

    pub fn length(&self) -> u64 {
        self.source.length()
    }

    /// Where the next page is searched for.
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Goes on from a place, which does not have to be the start of a page.
    pub fn go_to(&mut self, position: u64) {
        self.position = position;
    }

    /// Reads the next page with its contents. Damaged ones are marked, and what
    /// is no page is skipped.
    pub fn next(&mut self) -> Result<Option<(Page, Vec<u8>)>> {
        let mut is_searching = false;
        while let Some(mut page) = self.header()? {
            is_searching |= page.offset != self.position;
            let size = (page.end - page.offset) as usize;
            let mut data = vec![0; size];
            let count = self.source.read_at(page.offset, &mut data)?;
            data.truncate(count);
            if count < size {
                if is_searching {
                    self.position = page.offset + 1;
                    continue;
                }
                // The file is cut off.
                page.is_damaged = true;
            } else if !is_intact(&mut data) {
                if !self.is_page_end(page.end)? {
                    is_searching = true;
                    self.position = page.offset + 1;
                    continue;
                }
                page.is_damaged = true;
            }
            self.position = page.end;
            data.drain(..(HEADER + page.segments.len()).min(count));
            // Some programs mark pages in the middle too.
            page.is_first &= page.sequence == 0 || codecs::is_start(&data);
            return Ok(Some((page, data)));
        }
        Ok(None)
    }

    /// Reads the header of the next page without looking at its contents.
    pub fn next_header(&mut self) -> Result<Option<Page>> {
        while let Some(page) = self.header()? {
            let mut is_page = self.is_page_end(page.end)?;
            if !is_page && page.end < self.length() {
                let mut data = vec![0; (page.end - page.offset) as usize];
                self.source.read_at(page.offset, &mut data)?;
                is_page = is_intact(&mut data);
            }
            if is_page {
                self.position = page.end;
                return Ok(Some(page));
            }
            self.position = page.offset + 1;
        }
        Ok(None)
    }

    /// Whether another page starts at a place, or the file ends.
    fn is_page_end(&mut self, position: u64) -> Result<bool> {
        if position >= self.length() {
            return Ok(position == self.length());
        }
        let mut start = [0; START.len()];
        let count = self.source.read_at(position, &mut start)?;
        Ok(START.starts_with(&start[..count]))
    }

    /// Finds the next thing that looks like the header of a page.
    fn header(&mut self) -> Result<Option<Page>> {
        let mut data = [0; HEADER + 255];
        let mut from = self.position;
        let mut size = data.len();
        let mut more = Vec::new();
        loop {
            let buffer = if more.is_empty() {
                &mut data[..]
            } else {
                &mut more[..]
            };
            let count = self.source.read_at(from, buffer)?;
            size = size.min(count);
            let buffer = &buffer[..count];
            if size < HEADER {
                return Ok(None);
            }
            let starts = buffer.windows(START.len());
            let found = starts.enumerate().find_map(|(at, start)| {
                let header = &buffer[at..];
                (start == START && header.get(5).is_none_or(|&flags| flags < 8)).then_some(at)
            });
            match found {
                Some(at) => {
                    if let Some(page) = parse(&buffer[at..], from + at as u64) {
                        return Ok(Some(page));
                    }
                    if at == 0 {
                        return Ok(None);
                    }
                    from += at as u64;
                    more.clear();
                }
                None => {
                    from += (count - START.len() + 1) as u64;
                    more.resize(32 << 10, 0);
                }
            }
            size = data.len();
        }
    }
}

fn parse(data: &[u8], offset: u64) -> Option<Page> {
    let flags = *data.get(5)?;
    let count = usize::from(*data.get(HEADER - 1)?);
    let segments = data.get(HEADER..HEADER + count)?.to_vec();
    let size: usize = segments.iter().map(|&size| usize::from(size)).sum();
    let granule = i64::from_le_bytes(data[6..14].try_into().ok()?);
    Some(Page {
        offset,
        end: offset + (HEADER + count + size) as u64,
        granule: (granule != -1).then_some(granule),
        serial: u32_at(data, 14)?,
        sequence: u32_at(data, 18)?,
        is_continued: flags & 1 != 0,
        is_first: flags & 2 != 0,
        is_last: flags & 4 != 0,
        is_damaged: false,
        segments,
    })
}

/// Checks the checksum of a whole page. This sets it to 0.
fn is_intact(page: &mut [u8]) -> bool {
    let Some(place) = page.get_mut(22..26) else {
        return false;
    };
    let expected = u32::from_le_bytes([place[0], place[1], place[2], place[3]]);
    place.fill(0);
    checksum(page) == expected
}

const TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut byte = 0;
    while byte < 256 {
        let mut value = (byte as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            let high = value >> 31;
            value = (value << 1) ^ (0x04c1_1db7 * high);
            bit += 1;
        }
        table[byte] = value;
        byte += 1;
    }
    table
};

/// The CRC-32 of Ogg and NUT. For NUT, it is 0 for data together with its checksum.
pub(crate) fn checksum(data: &[u8]) -> u32 {
    data.iter().fold(0, |crc: u32, &byte| {
        crc << 8 ^ TABLE[((crc >> 24) as u8 ^ byte) as usize]
    })
}
