//! Finding tags. After the header of the file there is one for each picture and
//! each part of the sound, and after each tag its size again.

use std::io::{Read, Seek};

use super::body::{SCRIPT, SOUND, VIDEO};
use crate::Result;
use crate::source::Source;

/// Type, size, time and the number of the stream.
pub(super) const HEADER: u64 = 11;

/// The size after each tag.
const TRAILER: u64 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Tag {
    pub offset: u64,
    pub kind: u8,
    pub is_encrypted: bool,
    /// Size of the contents, as far as they are there.
    pub size: u64,
    /// In nanoseconds.
    pub time: i64,
    /// Whether the end is missing.
    pub is_cut: bool,
}

/// Reads the header of a tag.
fn parse(header: &[u8], offset: u64) -> Option<Tag> {
    let &[first, a, b, c, d, e, f, high, ..] = header else {
        return None;
    };
    let kind = first & 0x1f;
    if first >> 6 != 0 || !matches!(kind, SOUND | VIDEO | SCRIPT) {
        return None;
    }
    let time = i32::from_be_bytes([high, d, e, f]);
    Some(Tag {
        offset,
        kind,
        is_encrypted: first & 0x20 != 0,
        size: u32::from_be_bytes([0, a, b, c]).into(),
        time: i64::from(time) * 1_000_000,
        is_cut: false,
    })
}

/// Whether something looks like the start of a tag, or of another file that was
/// added to this one. The number of the stream is always 0.
fn can_start(header: &[u8]) -> bool {
    let is_tag = parse(header, 0).is_some() && header.get(8..11) == Some(&[0; 3]);
    is_tag || header.starts_with(b"FLV\x01")
}

pub(super) struct Tags<R> {
    source: Source<R>,
    position: u64,
    /// Whether a tag starts there. Otherwise this is any place in the file.
    is_synced: bool,
}

impl<R: Read + Seek> Tags<R> {
    pub fn new(source: Source<R>) -> Tags<R> {
        Tags {
            source,
            position: 0,
            is_synced: true,
        }
    }

    pub fn length(&self) -> u64 {
        self.source.length()
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    pub fn go_to(&mut self, position: u64) {
        self.position = position;
        self.is_synced = position == 0;
    }

    /// Finds the next tag. Damaged parts are skipped.
    pub fn next(&mut self) -> Result<Option<Tag>> {
        loop {
            let start = self.position;
            if !self.is_synced {
                self.position = self.find(start)?.unwrap_or(self.length());
                self.is_synced = true;
                continue;
            }
            let mut header = [0; HEADER as usize];
            let count = self.source.read_at(start, &mut header)?;
            if count < header.len() {
                self.position = self.length();
                return Ok(None);
            }
            if header.starts_with(b"FLV") {
                let size = u32::from_be_bytes([header[5], header[6], header[7], header[8]]);
                if (9..256).contains(&size) {
                    self.position = start + u64::from(size) + TRAILER;
                    continue;
                }
            }
            let Some(mut tag) = parse(&header, start) else {
                self.is_synced = false;
                self.position += 1;
                continue;
            };
            let contents = start + HEADER;
            if self.is_whole(&tag)? {
                self.position = contents + tag.size + TRAILER;
                return Ok(Some(tag));
            }
            // Something is missing, or the size is wrong.
            let next = self.find(start + 1)?;
            self.position = next.unwrap_or(self.length());
            let end = next.map_or(self.length(), |next| next.saturating_sub(TRAILER));
            tag.size = tag.size.min(end.saturating_sub(contents));
            tag.is_cut = true;
            return Ok(Some(tag));
        }
    }

    /// Whether the size is right: it comes again at the end, or another tag
    /// follows. Some programs write a wrong size at the end.
    fn is_whole(&mut self, tag: &Tag) -> Result<bool> {
        let end = tag.offset + HEADER + tag.size;
        if end > self.length() {
            return Ok(false);
        }
        let mut after = [0; (TRAILER + HEADER) as usize];
        let count = self.source.read_at(end, &mut after)?;
        let (trailer, next) = after[..count].split_at(count.min(TRAILER as usize));
        let is_same = <[u8; 4]>::try_from(trailer)
            .is_ok_and(|size| u64::from(u32::from_be_bytes(size)) == HEADER + tag.size);
        Ok(is_same || next.is_empty() || can_start(next))
    }

    /// Looks for a tag, or for another file, from a place on.
    fn find(&mut self, mut from: u64) -> Result<Option<u64>> {
        const WINDOW: usize = 32 << 10;
        let mut window = vec![0; WINDOW];
        loop {
            let count = self.source.read_at(from, &mut window)?;
            for (at, header) in window[..count].windows(HEADER as usize).enumerate() {
                if !can_start(header) {
                    continue;
                }
                let offset = from + at as u64;
                let is_right = match parse(header, offset) {
                    Some(tag) => tag.size > 0 && self.is_whole(&tag)?,
                    None => true,
                };
                if is_right {
                    return Ok(Some(offset));
                }
            }
            if count < window.len() {
                return Ok(None);
            }
            from += (count - (HEADER as usize - 1)) as u64;
        }
    }

    /// Reads the contents of a tag.
    pub fn contents(&mut self, tag: &Tag) -> Result<Vec<u8>> {
        let mut data = vec![0; tag.size as usize];
        let count = self.source.read_at(tag.offset + HEADER, &mut data)?;
        data.truncate(count);
        Ok(data)
    }
}
