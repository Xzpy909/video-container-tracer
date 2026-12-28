//! WTV is a file system: a directory with files, which are divided into sectors
//! at any places.

use std::collections::BTreeMap;
use std::io::{Read, Seek};

use crate::asf::file::read;
use crate::asf::header::{Guid, guid, text, u64_at};
use crate::source::Source;
use crate::windows::{u16_at, u32_at};
use crate::{Error, Result};

pub(super) const WTV: Guid = guid(0x2000d8b7, 0x4937, 0x11da, 0xa64e_0007_e95e_ad8d);
const ENTRY: Guid = guid(0x9174b792, 0x7059, 0x4470, 0x88df_063b_82cc_213d);

/// Places are counted in units of this size, and lists of sectors have it.
const UNIT: u64 = 4 << 10;

/// Large files have sectors of this size, and small ones a unit.
const SECTOR: u64 = 256 << 10;

/// A file in the directory.
struct Entry {
    name: String,
    length: u64,
    sector: u64,
    first: u32,
    /// How many lists there are one after the other to get to the sectors.
    depth: u32,
}

pub(super) struct Directory(Vec<Entry>);

impl Directory {
    pub fn read<R: Read + Seek>(source: &mut Source<R>) -> Result<Directory> {
        const DAMAGED: Error = Error::Invalid("WTV directory");
        let header = read(source, 0, 60)?;
        let size = u32_at(&header, 48).ok_or(DAMAGED)?;
        let first = u32_at(&header, 56).ok_or(DAMAGED)?;
        let size = u64::from(size).min(SECTOR);
        let data = read(source, u64::from(first) * UNIT, size)?;
        let mut entries = Vec::new();
        let mut rest = &data[..];
        while rest.starts_with(&ENTRY) {
            let Some(size) = u16_at(rest, 16).filter(|&size| size > 0) else {
                break;
            };
            entries.extend(Directory::entry(rest));
            rest = rest.get(size.into()..).unwrap_or(&[]);
        }
        Ok(Directory(entries))
    }

    fn entry(data: &[u8]) -> Option<Entry> {
        const IS_SMALL: u64 = 1 << 63;
        let length = u64_at(data, 24)?;
        let size = (u32_at(data, 32)? as usize).checked_mul(2)?;
        let (name, rest) = data.get(40..)?.split_at_checked(size)?;
        Some(Entry {
            name: text(name),
            // The upper bits say how it is stored.
            length: length & 0xffff_ffff_ffff,
            sector: if length & IS_SMALL != 0 { UNIT } else { SECTOR },
            first: u32_at(rest, 0)?,
            depth: u32_at(rest, 4)?,
        })
    }

    pub fn open<R: Read + Seek>(&self, source: &mut Source<R>, name: &str) -> Result<Option<File>> {
        const MAX_DEPTH: u32 = 2;
        let Some(entry) = self.0.iter().find(|entry| entry.name == name) else {
            return Ok(None);
        };
        if entry.depth > MAX_DEPTH {
            return Err(Error::Unsupported("sectors of a WTV file"));
        }
        let mut sectors = vec![entry.first];
        for _ in 0..entry.depth {
            let mut next = Vec::new();
            for list in sectors {
                let list = read(source, u64::from(list) * UNIT, UNIT)?;
                let numbers = list.chunks_exact(4).filter_map(|four| u32_at(four, 0));
                next.extend(numbers.filter(|&number| number > 0));
                // There are no more sectors than fit into the file.
                if next.len() as u64 > source.length().div_ceil(entry.sector) {
                    break;
                }
            }
            sectors = next;
        }
        Ok(Some(File::new(entry, &sectors, source.length())))
    }
}

/// A file inside of the file.
pub(super) struct File {
    /// Where the sectors start.
    sectors: Vec<u64>,
    sector: u64,
    length: u64,
}

impl File {
    /// Takes the sectors up to the first one that is not there or was there before.
    fn new(entry: &Entry, numbers: &[u32], end: u64) -> File {
        let mut known = BTreeMap::new();
        let mut file = File {
            sectors: Vec::new(),
            sector: entry.sector,
            length: 0,
        };
        for &number in numbers {
            let start = u64::from(number) * UNIT;
            let near = start.saturating_sub(entry.sector - 1)..start + entry.sector;
            if start >= end || known.range(near).next().is_some() {
                break;
            }
            known.insert(start, ());
            file.sectors.push(start);
            file.length += entry.sector.min(end - start);
            if end - start < entry.sector {
                break;
            }
        }
        file.length = file.length.min(entry.length);
        file
    }

    pub fn length(&self) -> u64 {
        self.length
    }

    /// Where a position is in the whole file.
    pub fn place(&self, position: u64) -> u64 {
        let sector = self.sectors.get((position / self.sector) as usize);
        sector.map_or(0, |start| start + position % self.sector)
    }

    /// Reads some bytes, or less at the end.
    pub fn read<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        mut position: u64,
        size: u64,
    ) -> Result<Vec<u8>> {
        let end = position.saturating_add(size).min(self.length);
        let mut data = Vec::with_capacity(end.saturating_sub(position) as usize);
        while position < end {
            let left = self.sector - position % self.sector;
            let part = read(source, self.place(position), left.min(end - position))?;
            if part.is_empty() {
                break;
            }
            position += part.len() as u64;
            data.extend(part);
        }
        Ok(data)
    }
}
