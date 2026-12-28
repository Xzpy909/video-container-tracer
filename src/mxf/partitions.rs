//! The parts that a file is divided into. Each has pictures and sound, headers or
//! an index, or several of these.

use std::io::{Read, Seek};

use super::index::Segment;
use super::klv::{Kind, Klv, Label, find_key, kind_of, read, u32_at, u64_at};
use crate::source::Source;
use crate::{Error, Result};

/// How much can be before the first partition.
const RUN_IN: usize = 64 << 10;

#[derive(Debug, Clone)]
pub(super) struct Partition {
    pub offset: u64,
    /// Whether what it says is final.
    is_closed: bool,
    /// Where the one before it is, and the last one. Both count from the first
    /// partition.
    previous: u64,
    footer: u64,
    /// Size of the header metadata.
    header_size: u64,
    /// How much of the essence container comes before it.
    pub body_offset: u64,
    /// The number of its essence container, or 0 if it has none.
    pub body_id: u32,
    pub pattern: Label,
    /// Where the header metadata is.
    pub metadata: Option<(u64, u64)>,
    /// Where pictures and sound are. If there are none, both are the same.
    pub start: u64,
    pub end: u64,
}

impl Partition {
    fn read<R: Read + Seek>(source: &mut Source<R>, offset: u64) -> Result<Option<Partition>> {
        let klv = Klv::read(source, offset)?;
        let Some(klv) = klv.filter(|klv| klv.kind() == Kind::Partition) else {
            return Ok(None);
        };
        const SIZE: u64 = 80;
        let data = read(source, klv.value, SIZE.min(klv.length))?;
        let parse = || {
            Some(Partition {
                offset,
                is_closed: matches!(klv.key[14], 2 | 4),
                previous: u64_at(&data, 16)?,
                footer: u64_at(&data, 24)?,
                header_size: u64_at(&data, 32)?,
                body_offset: u64_at(&data, 52)?,
                body_id: u32_at(&data, 60)?,
                pattern: *data.get(64..)?.first_chunk()?,
                metadata: None,
                start: klv.end(),
                end: klv.end(),
            })
        };
        Ok(parse())
    }
}

/// Where the first partition starts.
pub(super) fn run_in(start: &[u8]) -> Option<usize> {
    let is_start = |data: &[u8]| {
        let key = data.first_chunk::<16>();
        key.is_some_and(|key| {
            key.starts_with(&super::klv::PREFIX) && kind_of(key) == Kind::Partition && key[13] == 2
        })
    };
    let end = start.len().min(RUN_IN + 16);
    (0..end).find(|&at| start[at] == 6 && is_start(&start[at..end]))
}

pub(super) struct Partitions {
    pub all: Vec<Partition>,
    pub segments: Vec<Segment>,
    /// Whether the end of the file is there.
    pub is_complete: bool,
}

impl Partitions {
    pub fn find<R: Read + Seek>(source: &mut Source<R>) -> Result<Partitions> {
        let start = read(source, 0, RUN_IN as u64 + 16)?;
        let base = run_in(&start).ok_or(Error::UnknownFormat)? as u64;
        let header = Partition::read(source, base)?.ok_or(Error::Invalid("partition"))?;
        let mut is_complete = true;
        let mut all = listed(source, base)?;
        if all.is_none() {
            all = linked(source, base, &header)?;
        }
        let mut all = match all {
            Some(all) => all,
            None => {
                is_complete = false;
                walk(source, header)?
            }
        };
        all.sort_by_key(|partition| partition.offset);
        all.dedup_by_key(|partition| partition.offset);
        let mut segments = Vec::new();
        for index in 0..all.len() {
            let next = all.get(index + 1).map(|next| next.offset);
            let end = next.unwrap_or(source.length());
            look_inside(source, &mut all[index], end, &mut segments)?;
        }
        Ok(Partitions {
            all,
            segments,
            is_complete,
        })
    }

    /// The header metadata to use. What is at the start may have been written
    /// before everything was known.
    pub fn metadata(&self) -> impl Iterator<Item = (u64, u64)> {
        let with_metadata = |is_closed| {
            let partitions = self.all.iter();
            partitions.filter(move |partition| partition.is_closed == is_closed)
        };
        let closed = with_metadata(true).rev();
        let open = with_metadata(false).rev();
        closed
            .chain(open)
            .filter_map(|partition| partition.metadata)
    }
}

/// Reads the list at the end of the file.
fn listed<R: Read + Seek>(source: &mut Source<R>, base: u64) -> Result<Option<Vec<Partition>>> {
    let length = source.length();
    let size = read(source, length.saturating_sub(4), 4)?;
    let size = u32_at(&size, 0).unwrap_or(0).into();
    let Some(offset) = length.checked_sub(size).filter(|_| size > 16) else {
        return Ok(None);
    };
    let klv = Klv::read(source, offset)?;
    let Some(klv) = klv.filter(|klv| klv.kind() == Kind::RandomIndex) else {
        return Ok(None);
    };
    let data = read(source, klv.value, klv.length)?;
    let mut all = Vec::new();
    for entry in data.chunks_exact(12) {
        let offset = u64_at(entry, 4).and_then(|offset| offset.checked_add(base));
        let partition = match offset {
            Some(offset) => Partition::read(source, offset)?,
            None => None,
        };
        match partition {
            Some(partition) => all.push(partition),
            None => return Ok(None),
        }
    }
    let has_header = all.iter().any(|partition| partition.offset == base);
    Ok(Some(all).filter(|_| has_header))
}

/// Goes from the last partition back to the first one.
fn linked<R: Read + Seek>(
    source: &mut Source<R>,
    base: u64,
    header: &Partition,
) -> Result<Option<Vec<Partition>>> {
    let mut all = Vec::new();
    let mut next = header.footer;
    if next == 0 {
        return Ok(None);
    }
    loop {
        let offset = next.saturating_add(base);
        let Some(partition) = Partition::read(source, offset)? else {
            return Ok(None);
        };
        let previous = partition.previous;
        all.push(partition);
        if offset == base {
            return Ok(Some(all));
        }
        if previous >= next {
            return Ok(None);
        }
        next = previous;
    }
}

/// Goes through the whole file.
fn walk<R: Read + Seek>(source: &mut Source<R>, header: Partition) -> Result<Vec<Partition>> {
    let length = source.length();
    let mut position = header.start;
    let mut all = vec![header];
    while position < length {
        let klv = match Klv::read(source, position)? {
            Some(klv) => klv,
            None => match find_key(source, position, length)? {
                Some(klv) => klv,
                None => break,
            },
        };
        if klv.kind() == Kind::Partition {
            all.extend(Partition::read(source, klv.offset)?);
        }
        position = klv.end();
    }
    Ok(all)
}

/// Finds out where the headers, the index, and pictures and sound are.
fn look_inside<R: Read + Seek>(
    source: &mut Source<R>,
    partition: &mut Partition,
    end: u64,
    segments: &mut Vec<Segment>,
) -> Result<()> {
    let mut position = partition.start;
    let mut has_primer = false;
    while position < end {
        let Some(klv) = Klv::read(source, position)? else {
            break;
        };
        match klv.kind() {
            Kind::Fill => {}
            Kind::Primer if !has_primer => {
                has_primer = true;
                let size = partition.header_size.min(end - position);
                partition.metadata = Some((position, size));
                // Checks that the size is right.
                let after = position + size;
                if size > klv.end() - position
                    && (after == end || Klv::read(source, after)?.is_some())
                {
                    position = after;
                    continue;
                }
            }
            Kind::Set | Kind::Primer | Kind::Unknown => {
                if let Some((from, size)) = &mut partition.metadata {
                    *size = (*size).max(klv.end().min(end) - *from);
                }
            }
            Kind::Index => {
                let data = read(source, klv.value, klv.length.min(end - klv.value.min(end)))?;
                segments.extend(Segment::parse(&data));
            }
            Kind::System | Kind::Essence | Kind::Encrypted => {
                partition.start = position;
                partition.end = end;
                return Ok(());
            }
            Kind::Partition | Kind::RandomIndex => break,
        }
        position = klv.end();
    }
    let position = position.min(end);
    (partition.start, partition.end) = (position, position);
    Ok(())
}
