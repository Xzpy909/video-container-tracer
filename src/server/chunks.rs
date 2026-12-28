//! Finding the packets of GXF and LXF.

use std::io::{Read, Seek};

use super::{gxf, lxf};
use crate::Result;
use crate::source::Source;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Layout {
    Gxf,
    Lxf,
}

/// What the header of a packet says.
#[derive(Debug, Clone)]
pub(super) struct Item {
    /// Where the next packet starts.
    pub end: u64,
    /// If it belongs to a track.
    pub chunk: Option<Chunk>,
    /// Whether it lists the tracks.
    pub has_list: bool,
}

/// A picture or some sound.
#[derive(Debug, Clone)]
pub(super) struct Chunk {
    /// Where the packet starts.
    pub offset: u64,
    /// Where the contents start, and their size.
    pub data: u64,
    pub size: usize,
    /// The number of the track in the file.
    pub stream: u8,
    /// What it contains.
    pub kind: u8,
    /// In units of the file.
    pub time: i64,
    /// How long it lasts, in LXF.
    pub units: i64,
    /// The first and last sample, in a packet with space for more.
    pub samples: Option<(u32, u32)>,
    /// `None` if the file does not tell.
    pub is_key: Option<bool>,
    pub is_cut: bool,
}

/// Goes from packet to packet.
pub(super) struct Chunks<R> {
    pub source: Source<R>,
    pub layout: Layout,
    position: u64,
    /// What is at the position, if that is known.
    next: Option<Item>,
}

/// Enough for all headers.
const HEADER: usize = lxf::LARGEST;

/// How much to search at once.
const PART: usize = 64 << 10;

impl<R: Read + Seek> Chunks<R> {
    pub fn new(source: Source<R>, layout: Layout) -> Chunks<R> {
        Chunks {
            source,
            layout,
            position: 0,
            next: None,
        }
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    /// Goes to a place, which does not have to be the start of a packet.
    pub fn go_to(&mut self, position: u64) {
        self.position = position;
        self.next = None;
    }

    fn parse(&self, data: &[u8], offset: u64) -> Option<Item> {
        match self.layout {
            Layout::Gxf => gxf::parse(data, offset),
            Layout::Lxf => lxf::parse(data, offset),
        }
    }

    fn item_at(&mut self, position: u64) -> Result<Option<Item>> {
        let mut data = [0; HEADER];
        let count = self.source.read_at(position, &mut data)?;
        Ok(self.parse(&data[..count], position))
    }

    /// Finds the next packet from a position on.
    fn find(&mut self, mut position: u64) -> Result<Option<(u64, Item)>> {
        let sync = match self.layout {
            Layout::Gxf => gxf::SYNC,
            Layout::Lxf => lxf::SYNC,
        };
        let mut data = vec![0; PART];
        loop {
            let count = self.source.read_at(position, &mut data)?;
            let is_last = count < data.len();
            let end = if is_last { count } else { PART - HEADER };
            for at in 0..end {
                if data[at] == sync[0] && data[at..count].starts_with(sync) {
                    let offset = position + at as u64;
                    if let Some(item) = self.parse(&data[at..count], offset) {
                        return Ok(Some((offset, item)));
                    }
                }
            }
            if is_last {
                return Ok(None);
            }
            position += end as u64;
        }
    }

    /// Reads the header of the next packet. What is damaged is left out.
    pub fn next_item(&mut self) -> Result<Option<Item>> {
        let next = match self.next.take() {
            Some(item) => Some(item),
            None => self.item_at(self.position)?,
        };
        let mut item = match next {
            Some(item) => item,
            None => match self.find(self.position)? {
                Some((position, item)) => {
                    self.position = position;
                    item
                }
                None => {
                    self.position = self.source.length();
                    return Ok(None);
                }
            },
        };
        let length = self.source.length();
        if item.end != length {
            self.next = self.item_at(item.end)?;
            if self.next.is_none() {
                // The size can be wrong, so this searches in the packet too.
                let found = self.find(self.position + 1)?;
                let (end, next) = found.map_or((length, None), |(at, item)| (at, Some(item)));
                item.end = end;
                self.next = next;
            }
        }
        if let Some(chunk) = &mut item.chunk {
            let space = item.end.saturating_sub(chunk.data);
            if chunk.size as u64 > space {
                chunk.size = space as usize;
                chunk.is_cut = true;
            }
        }
        self.position = item.end;
        Ok(Some(item))
    }

    pub fn next_chunk(&mut self) -> Result<Option<Chunk>> {
        while let Some(item) = self.next_item()? {
            if item.chunk.is_some() {
                return Ok(item.chunk);
            }
        }
        Ok(None)
    }

    /// Reads the contents.
    pub fn read(&mut self, position: u64, size: usize) -> Result<Vec<u8>> {
        let rest = self.source.length().saturating_sub(position);
        let mut data = vec![0; size.min(rest.try_into().unwrap_or(usize::MAX))];
        let count = self.source.read_at(position, &mut data)?;
        data.truncate(count);
        Ok(data)
    }
}
