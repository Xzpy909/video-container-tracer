//! Essence containers in which all pictures, or all sound, are together. The index
//! tells where each picture is, or else the contents have to.

use std::io::{Read, Seek};

use super::klv::{read, u32_at};
use crate::frames::{Framer, Mark};
use crate::source::Source;
use crate::{Codec, Result, TrackKind};

/// The contents of a track, in one or more parts of the file.
#[derive(Debug, Clone, Default)]
pub(super) struct Clip {
    /// Where each part is, and its size.
    pub parts: Vec<(u64, u64)>,
    pub units: Units,
    /// The next unit to read.
    pub next: u64,
    /// Whether the file ends before the clip does.
    pub is_cut: bool,
}

/// How a clip is divided.
#[derive(Debug, Clone, Default)]
pub(super) enum Units {
    /// It is a single packet.
    #[default]
    Whole,
    /// Each one has this size.
    Equal(u64),
    /// Where each one starts, and at the end where the last one ends.
    Listed(Vec<u64>),
}

impl Clip {
    pub fn length(&self) -> u64 {
        self.parts.iter().map(|part| part.1).sum()
    }

    pub fn count(&self) -> u64 {
        let length = self.length();
        match &self.units {
            Units::Whole => u64::from(length > 0),
            // What is left at the end is only a unit if the rest of it is missing.
            Units::Equal(size) if self.is_cut => length.div_ceil(*size),
            Units::Equal(size) => length / size,
            Units::Listed(starts) => starts.len().saturating_sub(1) as u64,
        }
    }

    /// Where a unit starts in the clip, and its size.
    fn range(&self, unit: u64) -> (u64, u64) {
        match &self.units {
            Units::Whole => (0, self.length()),
            Units::Equal(size) => (unit.saturating_mul(*size), *size),
            Units::Listed(starts) => {
                let at = unit as usize;
                match (starts.get(at), starts.get(at + 1)) {
                    (Some(&start), Some(&end)) => (start, end - start),
                    _ => (self.length(), 0),
                }
            }
        }
    }

    /// Reads a unit, or only its start. Returns where it is in the file, its
    /// contents, and whether something is missing.
    pub fn read<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        unit: u64,
        limit: u64,
    ) -> Result<(u64, Vec<u8>, bool)> {
        let (start, size) = self.range(unit);
        let wanted = size.min(limit);
        let (offset, data) = self.read_at(source, start, wanted)?;
        let is_cut = (data.len() as u64) < wanted;
        Ok((offset, data, is_cut))
    }

    /// Reads from a place in the clip.
    fn read_at<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        mut from: u64,
        mut size: u64,
    ) -> Result<(u64, Vec<u8>)> {
        let mut data = Vec::new();
        let mut offset = None;
        for &(start, length) in &self.parts {
            if from >= length {
                from -= length;
                continue;
            }
            offset.get_or_insert(start + from);
            let count = size.min(length - from);
            data.extend(read(source, start + from, count)?);
            size -= count;
            from = 0;
            if size == 0 {
                break;
            }
        }
        Ok((offset.unwrap_or(0), data))
    }

    /// Finds out from the contents where pictures or frames of sound start.
    pub fn divide<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        codec: Codec,
    ) -> Result<Option<Units>> {
        let starts = match codec {
            Codec::ProRes => self.chain(source, |data, _| {
                let is_frame = data.get(4..8) == Some(b"icpf");
                Some(u32_at(data, 0)?.into()).filter(|_| is_frame)
            })?,
            Codec::Jpeg2000 => self.codestreams(source)?,
            Codec::DnxHd | Codec::Dv | Codec::CanopusHq => {
                return Ok(self.repeating(source)?.map(Units::Equal));
            }
            Codec::Mpeg1Video
            | Codec::Mpeg2Video
            | Codec::Mpeg4Video
            | Codec::H264
            | Codec::Hevc
            | Codec::Vc1
            | Codec::Mp3
            | Codec::Ac3
            | Codec::Dts
            | Codec::Aac
            | Codec::AacLatm => self.framed(source, codec)?,
            _ => Vec::new(),
        };
        Ok((starts.len() > 1).then_some(Units::Listed(starts)))
    }

    /// Goes from one unit to the next one, if each one tells its size.
    fn chain<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        size: impl Fn(&[u8], u64) -> Option<u64>,
    ) -> Result<Vec<u64>> {
        let length = self.length();
        let mut starts = vec![0];
        let mut at = 0;
        while at < length {
            let (_, data) = self.read_at(source, at, 64)?;
            let Some(size) = size(&data, at).filter(|&size| size > 0) else {
                break;
            };
            at = at.saturating_add(size).min(length);
            starts.push(at);
        }
        Ok(starts)
    }

    /// Finds where each picture of JPEG 2000 starts.
    fn codestreams<R: Read + Seek>(&self, source: &mut Source<R>) -> Result<Vec<u64>> {
        let length = self.length();
        let mut starts = Vec::new();
        let mut at = 0;
        // Where the tile starts that is being read.
        while at < length {
            let (_, data) = self.read_at(source, at, 12)?;
            let Some(&[0xff, marker]) = data.first_chunk() else {
                break;
            };
            let size = u32_at(&data, 2).map_or(0, |size| u64::from(size >> 16));
            at += match marker {
                0x4f => {
                    starts.push(at);
                    2
                }
                // The end.
                0xd9 => 2,
                // A part of a tile tells its size.
                0x90 => match u32_at(&data, 6) {
                    Some(size) if size > 12 => size.into(),
                    _ => break,
                },
                _ if size >= 2 => 2 + size,
                _ => break,
            };
        }
        if !starts.is_empty() {
            starts.push(at.min(length));
        }
        Ok(starts)
    }

    /// Finds the size of pictures that all have the same one, and the same start.
    fn repeating<R: Read + Seek>(&self, source: &mut Source<R>) -> Result<Option<u64>> {
        const LARGEST: u64 = 16 << 20;
        // The smallest unit that sizes are a multiple of.
        const STEP: usize = 16;
        const SAME: usize = 8;
        let length = self.length();
        let (_, start) = self.read_at(source, 0, LARGEST.min(length))?;
        let Some(first) = start.first_chunk::<SAME>() else {
            return Ok(None);
        };
        let mut at = STEP;
        while let Some(data) = start.get(at..at + SAME) {
            if data == first {
                let size = at as u64;
                let (_, next) = self.read_at(source, 2 * size, SAME as u64)?;
                if next.is_empty() || next == first {
                    return Ok(Some(size));
                }
            }
            at += STEP;
        }
        Ok((length < LARGEST).then_some(length))
    }

    /// Divides everything into frames, and only keeps where they start.
    fn framed<R: Read + Seek>(&self, source: &mut Source<R>, codec: Codec) -> Result<Vec<u64>> {
        const PART: u64 = 256 << 10;
        let length = self.length();
        let is_video = codec.kind() == TrackKind::Video;
        let mut framer = Framer::new(codec);
        let mut starts = Vec::new();
        let mut from = 0;
        let mut end = 0;
        while from < length {
            let (_, data) = self.read_at(source, from, PART)?;
            framer.start(Mark {
                presentation: Some(from),
                ..Mark::default()
            });
            framer.push(&data);
            from += data.len() as u64;
            let is_last = from >= length || data.is_empty();
            if is_last {
                framer.end();
            }
            while let Some(frame) = framer.next_frame() {
                let start = match frame.presentation {
                    _ if is_video => frame.position,
                    Some(from) if frame.delay == 0 => from + frame.distance,
                    _ => end,
                };
                if starts.last().is_none_or(|&last| last < start) {
                    starts.push(start);
                }
                end = start + frame.data.len() as u64;
            }
            if data.is_empty() {
                break;
            }
        }
        if starts.last().is_some_and(|&last| last < end) {
            starts.push(end.min(length));
        }
        Ok(starts)
    }
}
