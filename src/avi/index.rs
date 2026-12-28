//! Finding the chunks with the contents of the streams.
//!
//! There are two kinds of index: `idx1` at the end of the first part of the file,
//! and those of OpenDML for large files, with one or more parts for each stream.
//! Both can be missing or wrong. Then this goes through the whole file.

use std::io::{Read, Seek};

use super::header::Stream;
use crate::Result;
use crate::source::Source;
use crate::windows::{u16_at, u32_at};

/// A chunk, or a part of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Entry {
    /// Where its contents start.
    pub offset: u64,
    pub size: u32,
    /// How many units of time come before it in its stream.
    pub units: u64,
    pub is_key: bool,
    /// Whether the header of the chunk is right before it.
    pub has_header: bool,
    /// Whether the file ends in it, or something else starts.
    pub is_cut: bool,
}

impl Entry {
    fn new(offset: u64, size: u32, is_key: bool) -> Entry {
        Entry {
            offset,
            size,
            units: 0,
            is_key,
            has_header: true,
            is_cut: false,
        }
    }

    pub fn end(&self) -> u64 {
        self.offset + u64::from(self.size)
    }
}

/// The large parts of the file.
#[derive(Debug, Default)]
pub(super) struct Parts {
    /// Where the contents of `hdrl` are, and their size.
    pub headers: Option<(u64, u64)>,
    /// Where the identifier `movi` is for the first time.
    pub contents: Option<u64>,
    /// Where the contents of `idx1` are, and their size.
    index: Option<(u64, u64)>,
    /// Whether there are more parts than the first, which OpenDML has.
    has_more: bool,
}

/// What the index says, for each stream.
#[derive(Debug, Default)]
pub(super) struct Index {
    pub entries: Vec<Vec<Entry>>,
    /// Whether it is known for some chunks that they are not keys.
    pub has_flags: bool,
}

/// What a chunk is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// It contains other chunks.
    List,
    Stream(usize),
    /// Nothing of interest.
    Skipped,
}

const HEADER: u64 = 8;

/// The number at the start of an identifier such as `01wb`.
pub(super) fn stream_of(id: [u8; 4]) -> Option<usize> {
    let digit = |byte: u8| char::from(byte).to_digit(10);
    Some((digit(id[0])? * 10 + digit(id[1])?) as usize)
}

/// `count` is the number of streams.
fn kind(id: [u8; 4], count: usize) -> Option<Kind> {
    match &id {
        b"RIFF" | b"LIST" => return Some(Kind::List),
        b"JUNK" | b"idx1" => return Some(Kind::Skipped),
        [b'i', b'x', ..] => return Some(Kind::Skipped),
        _ => {}
    }
    let stream = stream_of(id).filter(|&stream| stream < count)?;
    match &id[2..] {
        // Changes of the palette, and indexes.
        b"pc" | b"ix" => Some(Kind::Skipped),
        code if code.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_') => {
            Some(Kind::Stream(stream))
        }
        _ => None,
    }
}

fn header<R: Read + Seek>(source: &mut Source<R>, at: u64) -> Result<Option<([u8; 4], u32)>> {
    let mut data = [0; HEADER as usize];
    if at > source.length() || source.read_at(at, &mut data)? < data.len() {
        return Ok(None);
    }
    let [a, b, c, d, size @ ..] = data;
    Ok(Some(([a, b, c, d], u32::from_le_bytes(size))))
}

/// Reads a part of the file, or less at its end.
pub(super) fn read<R: Read + Seek>(
    source: &mut Source<R>,
    offset: u64,
    size: u64,
) -> Result<Vec<u8>> {
    let size = size.min(source.length().saturating_sub(offset));
    let mut data = vec![0; size as usize];
    let count = match size {
        0 => 0,
        _ => source.read_at(offset, &mut data)?,
    };
    data.truncate(count);
    Ok(data)
}

impl Parts {
    pub fn find<R: Read + Seek>(source: &mut Source<R>) -> Result<Parts> {
        let mut parts = Parts::default();
        // After `RIFF`, its size and `AVI `.
        let mut position = 12;
        while let Some((id, size)) = header(source, position)? {
            let start = position + HEADER;
            let size = u64::from(size);
            match &id {
                b"LIST" => {
                    let kind = read(source, start, 4)?;
                    let contents = (start + 4, size.saturating_sub(4));
                    match &kind[..] {
                        b"hdrl" => parts.headers = parts.headers.or(Some(contents)),
                        b"movi" => parts.contents = parts.contents.or(Some(start)),
                        _ => {}
                    }
                }
                b"idx1" => parts.index = Some((start, size)),
                b"RIFF" => {
                    parts.has_more = true;
                    break;
                }
                // Some programs do not pad chunks.
                _ if !id.iter().all(|byte| (b' '..=b'~').contains(byte)) => break,
                _ => {}
            }
            position = start + size + size % 2;
        }
        Ok(parts)
    }
}

impl Index {
    pub fn find<R: Read + Seek>(
        source: &mut Source<R>,
        parts: &Parts,
        streams: &[Stream],
    ) -> Result<Index> {
        // Without it, there is only the end of the headers to start from.
        let first = parts.contents.or(parts.headers.map(|(at, _)| at));
        let first = first.map_or(12, |at| at + 4);
        let index = Index::read(source, parts, streams)?;
        let mut index = match index {
            Some(index) => index,
            None => {
                let mut index = Index {
                    entries: vec![Vec::new(); streams.len()],
                    has_flags: false,
                };
                index.scan(source, first)?;
                return Ok(index);
            }
        };
        // Recording may have gone on after the index was written.
        let all = index.entries.iter().flatten();
        let end = all.map(|entry| entry.end() + entry.end() % 2).max();
        index.scan(source, end.unwrap_or(first))?;
        Ok(index)
    }

    /// Reads the indexes. Returns `None` if they do not have everything.
    fn read<R: Read + Seek>(
        source: &mut Source<R>,
        parts: &Parts,
        streams: &[Stream],
    ) -> Result<Option<Index>> {
        // There cannot be more chunks than fit into the file.
        let mut room = source.length() / HEADER;
        let mut entries = Vec::new();
        for (number, stream) in streams.iter().enumerate() {
            let Some(found) = open_dml(source, &stream.index, number, &mut room)? else {
                return Ok(None);
            };
            entries.push(found);
        }
        // `idx1` is only about the first part.
        if entries.iter().any(Vec::is_empty) && !parts.has_more {
            let old = old_index(source, parts, streams.len())?;
            for (entries, old) in entries.iter_mut().zip(old.unwrap_or_default()) {
                if entries.is_empty() {
                    *entries = old;
                }
            }
        }
        let is_missing = |(entries, stream): (&Vec<Entry>, &Stream)| {
            let is_unknown = parts.has_more && stream.index.is_empty();
            entries.is_empty() && (stream.length > 0 || is_unknown)
        };
        if entries.iter().zip(streams).any(is_missing) {
            return Ok(None);
        }
        let length = source.length();
        for (number, entries) in entries.iter_mut().enumerate() {
            if !is_valid(source, entries, number)? {
                return Ok(None);
            }
            // The end of the file can be missing. A chunk that is there twice
            // means that the picture stays the same.
            let there = entries.partition_point(|entry| entry.offset < length);
            entries.truncate(there);
            let mut end = 0;
            for entry in entries {
                if entry.offset < end {
                    entry.size = 0;
                }
                if entry.end() > length {
                    entry.size = (length - entry.offset) as u32;
                    entry.is_cut = true;
                }
                end = end.max(entry.end());
            }
        }
        Ok(Some(Index {
            entries,
            has_flags: true,
        }))
    }

    /// Goes through all chunks from a position on.
    fn scan<R: Read + Seek>(&mut self, source: &mut Source<R>, from: u64) -> Result<()> {
        let count = self.entries.len();
        let length = source.length();
        let mut position = from;
        while let Some((id, size)) = header(source, position)? {
            let start = position + HEADER;
            let end = start + u64::from(size);
            let padded = end + end % 2;
            // Chunks start at even places, except for when nothing is padded.
            let next = match is_chunk(source, padded, count)? {
                false if is_chunk(source, end, count)? => end,
                _ => padded,
            };
            // One with a wrong size is good enough here.
            let after = header(source, next)?.and_then(|(id, _)| kind(id, count));
            let is_followed = next >= length || after.is_some();
            match kind(id, count) {
                Some(Kind::List) => position = start + 4,
                Some(Kind::Stream(stream)) => {
                    let mut stop = end.min(length);
                    position = next;
                    if !is_followed || end > length {
                        // Its size is wrong, or what follows is damaged.
                        let found = search(source, start, count)?;
                        stop = found.unwrap_or(length).min(stop);
                        position = found.unwrap_or(length);
                    }
                    let mut entry = Entry::new(start, (stop - start) as u32, false);
                    entry.is_cut = stop < end;
                    self.entries[stream].push(entry);
                }
                Some(Kind::Skipped) if end <= length => position = next,
                None if is_followed && id.is_ascii() && end <= length => position = next,
                _ => {
                    let Some(found) = search(source, position.saturating_sub(1), count)? else {
                        return Ok(());
                    };
                    position = found;
                }
            }
        }
        Ok(())
    }
}

/// Whether a chunk starts at a position that fits into the file, or nothing.
fn is_chunk<R: Read + Seek>(source: &mut Source<R>, at: u64, count: usize) -> Result<bool> {
    let length = source.length();
    let Some((id, size)) = header(source, at)? else {
        return Ok(at == length);
    };
    Ok(match kind(id, count) {
        // The size of these can be missing if the recording was interrupted.
        Some(Kind::List) => true,
        Some(_) => at + HEADER + u64::from(size) <= length,
        None => false,
    })
}

/// Finds the next chunk after damage.
fn search<R: Read + Seek>(source: &mut Source<R>, from: u64, count: usize) -> Result<Option<u64>> {
    const PART: u64 = 64 << 10;
    let mut position = from;
    loop {
        let data = read(source, position, PART + 3)?;
        for (at, id) in data.windows(4).enumerate() {
            let is_known = kind([id[0], id[1], id[2], id[3]], count).is_some();
            let at = position + at as u64;
            if is_known && at + HEADER <= source.length() && is_chunk(source, at, count)? {
                return Ok(Some(at));
            }
        }
        if data.len() < PART as usize + 3 {
            return Ok(None);
        }
        position += PART;
    }
}

/// Compares some entries with the headers of the chunks.
fn is_valid<R: Read + Seek>(
    source: &mut Source<R>,
    entries: &[Entry],
    stream: usize,
) -> Result<bool> {
    if !entries.is_sorted_by_key(|entry| entry.offset) {
        return Ok(false);
    }
    let there = entries.partition_point(|entry| entry.offset < source.length());
    if there == 0 {
        return Ok(entries.is_empty());
    }
    for at in [0, there / 2, there - 1] {
        let entry = entries[at];
        let Some(at) = entry.offset.checked_sub(HEADER) else {
            return Ok(false);
        };
        let id = header(source, at)?.map(|(id, _)| id);
        if id.and_then(stream_of) != Some(stream) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Reads the index of OpenDML for a stream. Returns no entries if there is none,
/// and `None` if it is damaged.
fn open_dml<R: Read + Seek>(
    source: &mut Source<R>,
    index: &[u8],
    stream: usize,
    room: &mut u64,
) -> Result<Option<Vec<Entry>>> {
    let mut entries = Vec::new();
    let Some(list) = index.get(24..) else {
        return Ok(Some(entries));
    };
    if index[3] == 1 {
        return Ok(open_dml_part(index, room, &mut entries).map(|()| entries));
    }
    let count = u32_at(index, 4).unwrap_or(0) as usize;
    for part in list.chunks_exact(16).take(count) {
        let [offset @ .., _, _, _, _, _, _, _, _] = part else {
            continue;
        };
        let offset = offset.try_into().map_or(0, u64::from_le_bytes);
        if offset == 0 {
            continue;
        }
        let Some((id, size)) = header(source, offset)? else {
            return Ok(None);
        };
        // Named `ix00`, or `00ix` by some programs.
        let is_index = id.starts_with(b"ix") || id.ends_with(b"ix");
        if !is_index || u64::from(size) > (*room + 4) * 8 {
            return Ok(None);
        }
        let data = read(source, offset + HEADER, size.into())?;
        if open_dml_part(&data, room, &mut entries).is_none() {
            return Ok(None);
        }
    }
    // Some programs give the places of the headers.
    if !is_valid(source, &entries, stream)? {
        for entry in &mut entries {
            entry.offset = entry.offset.saturating_add(HEADER);
        }
    }
    Ok(Some(entries))
}

/// Reads an index of chunks.
fn open_dml_part(data: &[u8], room: &mut u64, entries: &mut Vec<Entry>) -> Option<()> {
    // Those for fields have the place of the second one too.
    let size = usize::from(u16_at(data, 0)?) * 4;
    let count = u32_at(data, 4)? as usize;
    if data.get(3) != Some(&1) || size < 8 {
        return None;
    }
    let base = u64::from(u32_at(data, 12)?) | u64::from(u32_at(data, 16)?) << 32;
    let list = data.get(24..)?.get(..count.checked_mul(size)?)?;
    *room = room.checked_sub(count as u64)?;
    for entry in list.chunks_exact(size) {
        let size = u32_at(entry, 4)?;
        entries.push(Entry::new(
            base.checked_add(u32_at(entry, 0)?.into())?,
            size & 0x7fff_ffff,
            size >> 31 == 0,
        ));
    }
    Some(())
}

/// Reads `idx1`.
fn old_index<R: Read + Seek>(
    source: &mut Source<R>,
    parts: &Parts,
    count: usize,
) -> Result<Option<Vec<Vec<Entry>>>> {
    const KEY: u32 = 0x10;
    let (Some((at, size)), Some(contents)) = (parts.index, parts.contents) else {
        return Ok(None);
    };
    let data = read(source, at, size)?;
    let mut entries = vec![Vec::new(); count];
    // Places are relative to `movi`, or to the start of the file.
    let mut base = None;
    for entry in data.chunks_exact(16) {
        let id = [entry[0], entry[1], entry[2], entry[3]];
        let Some(Kind::Stream(stream)) = kind(id, count) else {
            continue;
        };
        let number = |at| u32_at(entry, at).unwrap_or(0);
        let offset = u64::from(number(8));
        let base = match base {
            Some(base) => base,
            None => {
                let mut found = None;
                for start in [contents, 0, contents + 4] {
                    if header(source, start + offset)?.is_some_and(|(there, _)| there == id) {
                        found = found.or(Some(start));
                    }
                }
                let Some(found) = found else {
                    return Ok(None);
                };
                *base.insert(found)
            }
        };
        let is_key = number(4) & KEY != 0;
        entries[stream].push(Entry::new(base + offset + HEADER, number(12), is_key));
    }
    Ok(Some(entries))
}
