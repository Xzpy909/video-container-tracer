//! Recordings of TiVo.
//!
//! On the recorder, and in `.ty` files that people took from there, a recording
//! consists of chunks of 128 KB, each with a list of records. These have parts of PES
//! packets, or captions. A `.tmf` file is a TAR archive of such files. There is no
//! public specification, so this follows real files and what others found out.
//!
//! A `.TiVo` file is what the recorder gives to a computer: a header, and an encrypted
//! program or transport stream.

mod chunk;

use std::io::{Read, Seek};
use std::ops::Range;

use crate::ps::{Item, Packets};
use crate::source::Source;
use crate::{Error, Result};
use chunk::{CHUNK, Chunk, is_master};

/// A block of a TAR archive.
const BLOCK: usize = 512;

/// The encrypted stream of a `.TiVo` file.
pub(crate) struct Protected {
    pub start: u64,
    pub is_transport_stream: bool,
}

/// Reads the header of a `.TiVo` file, and returns `None` if it is another one.
pub(crate) fn protected_part(start: &[u8]) -> Option<Protected> {
    let header: &[u8; 16] = start.strip_prefix(b"TiVo")?.first_chunk()?;
    let place = [header[6], header[7], header[8], header[9]];
    Some(Protected {
        start: u32::from_be_bytes(place).into(),
        is_transport_stream: header[3] & 0x20 != 0,
    })
}

pub(crate) fn detect(start: &[u8]) -> bool {
    let is_archive = || {
        let file = archived(start.first_chunk()?)?;
        Some(file.is_recording || file.is_description)
    };
    protected_part(start).is_some()
        || is_master(start)
        || is_archive() == Some(true)
        || chunk::detect(start)
}

/// What the header of a file in a TAR archive says.
struct Archived {
    size: u64,
    is_recording: bool,
    /// Whether it is what comes first in a `.tmf` file.
    is_description: bool,
}

fn archived(header: &[u8; BLOCK]) -> Option<Archived> {
    let octal = |field: &[u8]| {
        let text = std::str::from_utf8(field).ok()?;
        u64::from_str_radix(text.trim_matches(['\0', ' ']), 8).ok()
    };
    // The checksum counts itself as spaces.
    let sum = |bytes: &[u8]| bytes.iter().map(|&byte| u64::from(byte)).sum::<u64>();
    let expected = sum(&header[..148]) + 8 * 32 + sum(&header[156..]);
    if octal(&header[148..156])? != expected {
        return None;
    }
    let size = &header[124..136];
    let size = match size[0] & 0x80 {
        0 => octal(size)?,
        // Large files have a binary number.
        _ => u64::from_be_bytes(*size.last_chunk()?),
    };
    let name = &header[..100];
    let end = name.iter().position(|&byte| byte == 0);
    let name = name[..end.unwrap_or(name.len())].to_ascii_lowercase();
    let is_file = matches!(header[156], 0 | b'0');
    Some(Archived {
        size,
        is_recording: is_file && (name.ends_with(b".ty") || name.ends_with(b".ty+")),
        is_description: is_file && name.ends_with(b"showing.xml"),
    })
}

/// One of the files that a recording is divided into.
#[derive(Clone, Copy)]
struct Part {
    /// The number of its first chunk.
    first: u64,
    offset: u64,
    size: u64,
}

/// The records of a recording. Positions count as if all parts were one file, and are
/// the places in the lists of the chunks where the records are described.
pub(crate) struct Records<R> {
    source: Source<R>,
    parts: Vec<Part>,
    /// How many chunks there are.
    count: u64,
    /// The last one that was read, and its number.
    chunk: Option<(u64, Chunk)>,
}

impl<R: Read + Seek> Records<R> {
    pub fn open(mut source: Source<R>) -> Result<Records<R>> {
        let mut parts = find_parts(&mut source)?;
        if parts.is_empty() {
            parts.push(Part {
                first: 0,
                offset: 0,
                size: source.length(),
            });
        }
        let last = parts.last();
        let count = last.map_or(0, |last| last.first + last.size.div_ceil(CHUNK));
        Ok(Records {
            source,
            parts,
            count,
            chunk: None,
        })
    }

    fn part(&self, chunk: u64) -> Part {
        let after = self.parts.partition_point(|part| part.first <= chunk);
        self.parts[after.saturating_sub(1)]
    }

    /// Reads a chunk, with the header that the one before it has started.
    fn read(&mut self, number: u64, header: Vec<u8>) -> Result<Chunk> {
        let part = self.part(number);
        let from = (number - part.first) * CHUNK;
        let mut data = vec![0; part.size.saturating_sub(from).min(CHUNK) as usize];
        let count = self.source.read_at(part.offset + from, &mut data)?;
        data.truncate(count);
        Ok(Chunk::parse(data, number * CHUNK, header))
    }

    fn load(&mut self, number: u64) -> Result<()> {
        if self.chunk.as_ref().is_some_and(|chunk| chunk.0 == number) {
            return Ok(());
        }
        let header = match (self.chunk.take(), number.checked_sub(1)) {
            (_, None) => Vec::new(),
            (Some((last, chunk)), Some(before)) if last == before => chunk.header,
            (_, Some(before)) => self.read(before, Vec::new())?.header,
        };
        self.chunk = Some((number, self.read(number, header)?));
        Ok(())
    }
}

/// Finds the parts of the recording in a TAR archive. There are none if it is not one.
fn find_parts<R: Read + Seek>(source: &mut Source<R>) -> Result<Vec<Part>> {
    /// More are not likely.
    const MAX_FILES: usize = 10_000;
    let length = source.length();
    let mut parts = Vec::new();
    let (mut position, mut first) = (0u64, 0);
    let mut is_archive = false;
    for _ in 0..MAX_FILES {
        let mut header = [0; BLOCK];
        if source.read_at(position, &mut header)? < BLOCK {
            break;
        }
        let Some(file) = archived(&header) else {
            break;
        };
        is_archive = true;
        let offset = position + BLOCK as u64;
        // The last one can be cut off.
        let size = file.size.min(length - offset);
        if file.is_recording && size > 0 {
            parts.push(Part {
                first,
                offset,
                size,
            });
            first += size.div_ceil(CHUNK);
        }
        position = offset + size.next_multiple_of(BLOCK as u64);
    }
    if is_archive && parts.is_empty() {
        return Err(Error::Invalid("there is no recording in the archive"));
    }
    Ok(parts)
}

impl<R: Read + Seek> Packets for Records<R> {
    const IS_PLAIN: bool = true;
    const HAS_ROUGH_CLOCK: bool = true;

    fn length(&self) -> u64 {
        self.count * CHUNK
    }

    fn offset(&self, position: u64) -> u64 {
        let part = self.part(position / CHUNK);
        part.offset + (position - part.first * CHUNK)
    }

    fn contents(&self, range: Range<usize>) -> &[u8] {
        let chunk = self.chunk.as_ref();
        chunk.map_or(&[], |(_, chunk)| &chunk.data[range])
    }

    fn next(&mut self, position: &mut u64) -> Result<Option<Item>> {
        let mut is_after_gap = false;
        loop {
            let number = *position / CHUNK;
            if number >= self.count {
                return Ok(None);
            }
            self.load(number)?;
            if let Some((_, chunk)) = &self.chunk {
                if let Some(mut item) = chunk.next(*position) {
                    item.is_after_gap = is_after_gap;
                    *position = item.end;
                    return Ok(Some(item));
                }
                is_after_gap |= chunk.is_damaged;
            }
            *position = (number + 1) * CHUNK;
        }
    }
}
