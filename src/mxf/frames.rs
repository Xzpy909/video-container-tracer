//! Essence containers in which each edit unit has its own pictures and sound, one
//! after the other.

use std::io::{Read, Seek};

use super::index::Index;
use super::klv::{Kind, Klv, find_key, u64_at};
use crate::Result;
use crate::source::Source;

/// A part of the file that belongs to an essence container.
#[derive(Debug, Clone, Copy)]
pub(super) struct Region {
    pub start: u64,
    pub end: u64,
    /// How much of the container comes before it.
    pub offset: u64,
}

/// Pictures, sound or data of an edit unit.
#[derive(Debug, Clone, Copy)]
pub(super) struct Element {
    pub klv: Klv,
    pub number: u32,
    pub unit: u64,
    /// How many of the same track came before it in the unit.
    pub nth: u32,
    pub is_encrypted: bool,
    /// Whether a part of it is missing.
    pub is_cut: bool,
}

/// A place in the container.
#[derive(Debug, Clone, Default)]
pub(super) struct Cursor {
    region: usize,
    position: u64,
    pub unit: u64,
    /// Where the unit starts, and in which region.
    unit_start: u64,
    unit_region: usize,
    /// The tracks that were seen in this unit, and how often.
    seen: Vec<(u32, u32)>,
}

pub(super) struct Frames {
    pub map: Map,
    pub cursor: Cursor,
    /// Goes ahead to find out where units are that are not in the index.
    scout: Cursor,
    /// Where the units start that the scout passed, from the end of the index on.
    known: Vec<Cursor>,
    is_all_known: bool,
}

/// What is needed for finding edit units.
pub(super) struct Map {
    pub regions: Vec<Region>,
    pub index: Index,
    /// How often each track is in an edit unit, if that is known.
    pub shares: Vec<(u32, u32)>,
    /// Whether each edit unit starts with something other than its contents.
    pub has_system: bool,
}

impl Map {
    pub fn length(&self) -> u64 {
        let sizes = self.regions.iter().map(|region| region.end - region.start);
        sizes.sum()
    }

    /// The start of the container.
    pub fn start(&self) -> Cursor {
        let position = self.regions.first().map_or(0, |region| region.start);
        Cursor {
            position,
            unit_start: position,
            ..Cursor::default()
        }
    }

    /// Finds the place in the file for one in the container.
    fn place(&self, offset: u64) -> Option<(usize, u64)> {
        let regions = &self.regions;
        let after = regions.partition_point(|region| region.offset <= offset);
        let number = after.checked_sub(1)?;
        let region = &regions[number];
        let position = region.start.checked_add(offset - region.offset)?;
        (position < region.end).then_some((number, position))
    }

    /// Where an edit unit starts according to the index.
    fn indexed(&self, unit: u64) -> Option<Cursor> {
        let (region, position) = self.place(self.index.offset(unit)?)?;
        Some(Cursor {
            region,
            position,
            unit,
            unit_start: position,
            unit_region: region,
            seen: Vec::new(),
        })
    }

    fn share(&self, number: u32) -> u32 {
        let found = self.shares.iter().find(|share| share.0 == number);
        found.map_or(1, |share| share.1)
    }

    /// Reads on until there are pictures, sound or data.
    pub fn next<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        cursor: &mut Cursor,
    ) -> Result<Option<Element>> {
        while let Some(region) = self.regions.get(cursor.region) {
            if cursor.position >= region.end {
                cursor.region += 1;
                if let Some(next) = self.regions.get(cursor.region) {
                    cursor.position = next.start;
                    self.follow_index(cursor);
                }
                continue;
            }
            let klv = Klv::read(source, cursor.position)?;
            let is_last = region.end == source.length();
            let klv = klv.filter(|klv| klv.end() <= region.end || is_last);
            let Some(klv) = klv.filter(|klv| klv.kind() != Kind::Partition) else {
                self.recover(source, cursor)?;
                continue;
            };
            let is_encrypted = klv.kind() == Kind::Encrypted;
            match klv.kind() {
                Kind::System => {
                    self.follow_index(cursor);
                    if !cursor.seen.is_empty() && self.has_system {
                        cursor.next_unit();
                    }
                    cursor.position = klv.end();
                    continue;
                }
                Kind::Essence | Kind::Encrypted => {}
                _ => {
                    cursor.position = klv.end();
                    continue;
                }
            }
            self.follow_index(cursor);
            let number = match is_encrypted {
                true => encrypted_number(source, &klv)?.unwrap_or(0),
                false => klv.number(),
            };
            let count = |cursor: &Cursor| {
                let seen = cursor.seen.iter().find(|seen| seen.0 == number);
                seen.map_or(0, |seen| seen.1)
            };
            if count(cursor) >= self.share(number) {
                cursor.next_unit();
            }
            let nth = count(cursor);
            match cursor.seen.iter_mut().find(|seen| seen.0 == number) {
                Some(seen) => seen.1 += 1,
                None => cursor.seen.push((number, 1)),
            }
            cursor.position = klv.end().min(region.end);
            return Ok(Some(Element {
                klv,
                number,
                unit: cursor.unit,
                nth,
                is_encrypted,
                is_cut: klv.end() > region.end,
            }));
        }
        Ok(None)
    }

    /// Finds out whether a new edit unit starts here.
    fn follow_index(&self, cursor: &mut Cursor) {
        let Some(region) = self.regions.get(cursor.region) else {
            return;
        };
        let offset = region.offset + (cursor.position - region.start);
        // Most of the time, it is the same or the next one.
        let next = self.index.offset(cursor.unit + 1);
        if next.is_none_or(|next| next > offset) {
            return;
        }
        if let Some(unit) = self
            .index
            .unit_at(offset)
            .filter(|&unit| unit > cursor.unit)
        {
            cursor.unit = unit - 1;
            cursor.next_unit();
        }
    }

    /// Goes on after damage.
    fn recover<R: Read + Seek>(&self, source: &mut Source<R>, cursor: &mut Cursor) -> Result<()> {
        let region = &self.regions[cursor.region];
        let found = find_key(source, cursor.position + 1, region.end)?;
        cursor.position = found.map_or(region.end, |klv| klv.offset);
        Ok(())
    }
}

impl Cursor {
    fn next_unit(&mut self) {
        self.unit += 1;
        self.unit_start = self.position;
        self.unit_region = self.region;
        self.seen.clear();
    }

    /// Starts again at the first part of the unit.
    fn at_unit(&self) -> Cursor {
        Cursor {
            region: self.unit_region,
            position: self.unit_start,
            seen: Vec::new(),
            ..self.clone()
        }
    }
}

/// The track of something encrypted. The original key is after a link, whose length
/// is before it, and the size of what is not encrypted.
fn encrypted_number<R: Read + Seek>(source: &mut Source<R>, klv: &Klv) -> Result<Option<u32>> {
    let data = super::klv::read(source, klv.value, klv.length.min(88))?;
    let mut rest = &data[..];
    let mut number = None;
    for item in 0..3 {
        // Each has a length of 1 to 9 bytes.
        let Some(&first) = rest.first() else {
            break;
        };
        let (header, size) = match first {
            0..=0x7f => (1, usize::from(first)),
            _ => {
                let count = usize::from(first & 0x7f).min(8);
                let mut bytes = [0; 8];
                let from = rest.get(1..1 + count).unwrap_or(&[]);
                bytes[8 - from.len()..].copy_from_slice(from);
                let size = u64_at(&bytes, 0).unwrap_or(0);
                (1 + count, size.min(1 << 20) as usize)
            }
        };
        let value = rest.get(header..header + size).unwrap_or(&[]);
        if item == 2 {
            number = value.get(12..16).and_then(|end| super::klv::u32_at(end, 0));
        }
        rest = rest.get(header + size..).unwrap_or(&[]);
    }
    Ok(number)
}

impl Frames {
    pub fn new(map: Map) -> Frames {
        let start = map.start();
        // After the index, the scout has to count.
        let last = match map.index.count() {
            Some(count) if count > 0 => {
                let limit = map.length();
                let within = |unit| map.index.offset(unit).is_some_and(|offset| offset < limit);
                let mut last = count - 1;
                if !within(last) {
                    last = map.index.unit_at(limit.saturating_sub(1)).unwrap_or(0);
                }
                map.indexed(last)
            }
            _ => None,
        };
        let scout = last.unwrap_or(start.clone());
        Frames {
            map,
            cursor: start,
            scout,
            known: Vec::new(),
            is_all_known: false,
        }
    }

    /// Lets the scout go on to the next edit unit.
    fn advance<R: Read + Seek>(&mut self, source: &mut Source<R>) -> Result<()> {
        let next = self.map.next(source, &mut self.scout)?;
        let Some(next) = next else {
            self.is_all_known = true;
            return Ok(());
        };
        if self.known.last().is_none_or(|last| last.unit < next.unit) {
            self.known.push(self.scout.at_unit());
        }
        Ok(())
    }

    /// Where an edit unit starts, or `None` if there is no such unit.
    pub fn find<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        unit: u64,
    ) -> Result<Option<Cursor>> {
        if let Some(cursor) = self.map.indexed(unit) {
            if Klv::read(source, cursor.position)?.is_some() {
                return Ok(Some(cursor));
            }
        }
        while !self.is_all_known && self.known.last().is_none_or(|last| last.unit < unit) {
            self.advance(source)?;
        }
        let at = self.known.partition_point(|known| known.unit < unit);
        Ok(self.known.get(at).cloned())
    }

    /// How many edit units there are.
    pub fn count<R: Read + Seek>(&mut self, source: &mut Source<R>) -> Result<u64> {
        if !self.map.index.is_empty() && self.map.index.count().is_none() {
            let last = self.map.length().checked_sub(1);
            let last = last.and_then(|last| self.map.index.unit_at(last));
            return Ok(last.map_or(0, |last| last + 1));
        }
        while !self.is_all_known {
            self.advance(source)?;
        }
        Ok(self.known.last().map_or(0, |last| last.unit + 1))
    }
}
