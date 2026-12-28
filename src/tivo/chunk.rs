//! The chunks of a recording, and the records in them.

use std::ops::Range;

use crate::pes::{Parsed, PesHeader};
use crate::ps::{CAPTIONS_1, CAPTIONS_2, Item, Kind, PRIVATE_1, Pack, packet};

pub(super) const CHUNK: u64 = 128 << 10;

/// The size of the start of a chunk, and of each entry in its list.
const START: usize = 4;
const ENTRY: usize = 16;

/// The start of a chunk that describes a part of the recording.
const MASTER: [u8; 4] = [0xf5, 0x46, 0x7a, 0xbd];

const VIDEO: u8 = 0xe0;
const SOUND: u8 = 0xc0;

/// No recording has more bytes in a second.
const RATE: u64 = 4_000_000;

/// How far into a record a header can start.
const SEARCH: usize = 5;

/// The most that a header can have.
const MAX_HEADER: usize = 9 + 255;

/// An entry in the list of a chunk.
#[derive(Clone, Copy)]
struct Record {
    /// What it belongs to, and which part of that it is.
    kind: u8,
    part: u8,
    /// Captions are in the list itself. Others only have a size.
    contents: Contents,
}

#[derive(Clone, Copy)]
enum Contents {
    Captions([u8; 2]),
    Size(usize),
}

impl Record {
    fn parse(entry: &[u8]) -> Record {
        let value = u32::from_be_bytes([0, entry[0], entry[1], entry[2]]) >> 4;
        let contents = match entry[0] & 0x80 {
            0 => Contents::Size(value as usize),
            _ => Contents::Captions((value as u16).to_be_bytes()),
        };
        Record {
            kind: entry[3],
            part: entry[2] & 15,
            contents,
        }
    }

    fn size(&self) -> usize {
        match self.contents {
            Contents::Captions(_) => 0,
            Contents::Size(size) => size,
        }
    }
}

/// How many records there are.
fn count(data: &[u8]) -> usize {
    match data {
        [low, high, _, 0x80..=0xff, ..] => usize::from(u16::from_le_bytes([*low, *high])),
        // Version 1.3 has only 8 bits, and few records.
        [low, _, _, _, ..] => (*low).into(),
        _ => 0,
    }
}

/// Reads the list of a chunk. Returns `None` if it cannot be one.
fn list(data: &[u8]) -> Option<Vec<Record>> {
    let count = count(data);
    let entries = data.get(START..START + count * ENTRY)?;
    let records: Vec<_> = entries.chunks_exact(ENTRY).map(Record::parse).collect();
    let size = records.iter().map(Record::size).sum::<usize>();
    let fits = START + entries.len() + size <= CHUNK as usize;
    (count > 0 && fits).then_some(records)
}

pub(super) fn is_master(data: &[u8]) -> bool {
    data.starts_with(&MASTER)
}

/// Whether the data starts with a chunk of a recording. Not all have a master chunk
/// before that.
pub(super) fn detect(start: &[u8]) -> bool {
    // The rest of the list may be missing.
    let count = count(start).min(start.len().saturating_sub(START) / ENTRY);
    let entries = start.get(START..START + count * ENTRY).unwrap_or(&[]);
    let records = entries.chunks_exact(ENTRY).map(Record::parse);
    let (mut size, mut videos) = (0, 0);
    for record in records {
        // Data services have small numbers.
        if !matches!(record.kind, 0..=5 | 0x20 | SOUND | VIDEO) {
            return false;
        }
        let is_captions = matches!(record.contents, Contents::Captions(_));
        if is_captions && !matches!(record.kind, CAPTIONS_1 | CAPTIONS_2) {
            return false;
        }
        size += record.size();
        videos += usize::from(record.kind == VIDEO && record.size() > 0);
    }
    count >= 5 && videos > 0 && size <= CHUNK as usize && size > 1000
}

/// Something in a record.
struct Entry {
    position: u64,
    /// What it belongs to, as in a program stream.
    id: u8,
    header: PesHeader,
    /// The contents, in the data of the chunk.
    range: Range<usize>,
    is_cut: bool,
}

pub(super) struct Chunk {
    pub data: Vec<u8>,
    entries: Vec<Entry>,
    /// The ID of the sound. Parts of it that continue others do not tell.
    sound: u8,
    /// The start of a header of sound that continues in the next chunk.
    pub header: Vec<u8>,
    /// Whether nothing in it can be read.
    pub is_damaged: bool,
}

impl Chunk {
    /// Reads a chunk, which starts at a position. `header` is what the one before it had
    /// at its end.
    pub fn parse(data: Vec<u8>, position: u64, header: Vec<u8>) -> Chunk {
        let records = match is_master(&data) {
            true => None,
            false => list(&data),
        };
        let is_empty = || data.iter().all(|&byte| byte == 0);
        let is_damaged = records.is_none() && !is_master(&data) && !is_empty();
        let mut chunk = Chunk {
            data,
            entries: Vec::new(),
            sound: SOUND,
            header,
            is_damaged,
        };
        let records = records.unwrap_or_default();
        let is_ac3 = |record: &Record| record.kind == SOUND && record.part == 9;
        if records.iter().any(is_ac3) {
            chunk.sound = PRIVATE_1;
        }
        let mut start = START + records.len() * ENTRY;
        let mut captions = Vec::new();
        for (index, record) in records.iter().enumerate() {
            let position = position + (START + index * ENTRY) as u64;
            if let Contents::Captions(pair) = record.contents {
                captions.push((position, record.kind, pair));
                continue;
            }
            let end = (start + record.size()).min(chunk.data.len());
            let range = start.min(end)..end;
            let is_cut = range.len() < record.size();
            match record.kind {
                VIDEO => chunk.add_video(position, record, range, is_cut),
                SOUND => chunk.add_sound(position, record, range, is_cut),
                _ => {}
            }
            start += record.size();
        }
        chunk.add_captions(&records, position, &captions);
        chunk
    }

    /// The first entry at or after a position.
    pub fn next(&self, position: u64) -> Option<Item> {
        let index = self
            .entries
            .partition_point(|entry| entry.position < position);
        let entry = self.entries.get(index)?;
        let is_captions = matches!(entry.id, CAPTIONS_1 | CAPTIONS_2);
        let clock = entry.header.presentation.filter(|_| !is_captions);
        Some(Item {
            position: entry.position,
            end: entry.position + 1,
            kind: Kind::Packet(entry.id, entry.header, entry.range.clone()),
            pack: clock.map(|clock| Pack { clock, rate: RATE }),
            is_after_gap: false,
            is_cut: entry.is_cut,
        })
    }

    fn add(&mut self, position: u64, id: u8, header: PesHeader, range: Range<usize>, is_cut: bool) {
        self.entries.push(Entry {
            position,
            id,
            header,
            range,
            is_cut,
        });
    }

    fn add_video(&mut self, position: u64, record: &Record, range: Range<usize>, is_cut: bool) {
        let mut header = PesHeader::default();
        let mut start = range.start;
        if record.part != 2 {
            let data = &self.data[range.clone()];
            if let Some(at) = find_header(data, |id| id == VIDEO) {
                if let Parsed::Header(found, size) = packet(&data[at..]) {
                    header = found;
                    start += at + size;
                }
            }
        }
        self.add(position, VIDEO, header, start..range.end, is_cut);
    }

    fn add_sound(&mut self, position: u64, record: &Record, range: Range<usize>, is_cut: bool) {
        let id = |byte| if byte == PRIVATE_1 { PRIVATE_1 } else { SOUND };
        let mut start = range.start;
        if !self.header.is_empty() {
            // The rest of the header is here.
            let before = self.header.len();
            let end = range.end.min(range.start + MAX_HEADER);
            self.header.extend_from_slice(&self.data[range.start..end]);
            match packet(&self.header) {
                Parsed::Incomplete => return,
                Parsed::Header(header, size) => {
                    let id = id(self.header[3]);
                    self.header.clear();
                    start += size.saturating_sub(before);
                    self.add(position, id, header, start..range.end, is_cut);
                    return;
                }
                Parsed::Invalid => self.header.clear(),
            }
        }
        let data = &self.data[range.clone()];
        let at = match record.part {
            3 | 9 => find_header(data, |id| matches!(id, SOUND..=0xdf | PRIVATE_1)),
            _ => None,
        };
        if let Some(at) = at {
            let parsed = packet(&data[at..]);
            let found = id(data[at + 3]);
            if at > 0 {
                // The end of the packet before.
                let range = start..start + at;
                self.add(position, found, PesHeader::default(), range, false);
            }
            start += at;
            match parsed {
                Parsed::Header(header, size) => {
                    // Not the same place as the part before it.
                    let position = position + u64::from(at > 0);
                    self.add(position, found, header, start + size..range.end, is_cut);
                    return;
                }
                Parsed::Incomplete => {
                    self.header = self.data[start..range.end].to_vec();
                    return;
                }
                Parsed::Invalid => {}
            }
        }
        self.add(
            position,
            self.sound,
            PesHeader::default(),
            start..range.end,
            is_cut,
        );
    }

    /// Adds the captions, which are not in the order of decoding like the pictures but
    /// in that in which they are shown. So each belongs to what is shown when the next
    /// picture is decoded.
    fn add_captions(&mut self, records: &[Record], start: u64, captions: &[(u64, u8, [u8; 2])]) {
        let pictures = self.pictures(records, start);
        let mut added: Vec<Entry> = Vec::new();
        let mut bytes: Vec<u8> = Vec::new();
        for field in [CAPTIONS_1, CAPTIONS_2] {
            let mut last = None;
            for &(position, _, pair) in captions.iter().filter(|caption| caption.1 == field) {
                // Nothing is in most of them.
                if pair.iter().all(|byte| byte & 0x7f == 0) {
                    continue;
                }
                let next = pictures.partition_point(|picture| picture.0 < position);
                let at = self.data.len() + bytes.len();
                bytes.extend(pair);
                if last == Some(next) {
                    if let Some(entry) = added.last_mut() {
                        entry.range.end = at + 2;
                    }
                    continue;
                }
                last = Some(next);
                let time = pictures
                    .get(next)
                    .or(pictures.last())
                    .map(|picture| picture.1);
                added.push(Entry {
                    position,
                    id: field,
                    header: PesHeader {
                        presentation: time,
                        ..PesHeader::default()
                    },
                    range: at..at + 2,
                    is_cut: false,
                });
            }
        }
        self.data.extend(bytes);
        self.entries.extend(added);
        self.entries.sort_by_key(|entry| entry.position);
    }

    /// The place of each picture, and the time of the one that is shown when it is
    /// decoded.
    fn pictures(&self, records: &[Record], start: u64) -> Vec<(u64, u64)> {
        let mut pictures = Vec::new();
        let mut time = None;
        for entry in self.entries.iter().filter(|entry| entry.id == VIDEO) {
            time = entry.header.presentation.or(time);
            let index = (entry.position - start) as usize / ENTRY;
            let part = records.get(index).map_or(0, |record| record.part);
            // I, P and B. Others are headers and the rest of pictures.
            if let (8 | 10 | 11, Some(time)) = (part, time.filter(|_| part >= 8)) {
                pictures.push((entry.position, time, part == 11));
            }
        }
        let is_before = |a: u64, b: u64| b.wrapping_sub(a) % (1 << 33) < 1 << 32;
        let mut before = None;
        let shown = |(index, &(position, time, is_shown_now)): (usize, &(u64, u64, bool))| {
            if is_shown_now {
                return (position, time);
            }
            // The last one that others refer to is shown now. If that is in another chunk,
            // this is about as early as the next pictures.
            let earliest = pictures[index..].iter().map(|picture| picture.1);
            let earliest = earliest.reduce(|a, b| if is_before(a, b) { a } else { b });
            let shown = before.replace(time).or(earliest).unwrap_or(time);
            (position, shown)
        };
        pictures.iter().enumerate().map(shown).collect()
    }
}

/// Finds the start of a PES packet close to the start of a record.
fn find_header(data: &[u8], is_known: impl Fn(u8) -> bool) -> Option<usize> {
    let mut starts = data.windows(4).take(SEARCH);
    starts.position(|start| start[..3] == [0, 0, 1] && is_known(start[3]))
}
