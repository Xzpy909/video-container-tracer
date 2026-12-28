//! Smacker of RAD Game Tools. All numbers have the lowest byte first.
//!
//! The header is followed by the sizes of all frames, by what each of them has, and by
//! the Huffman trees for the video. A frame can have a change of the palette and
//! sound before the picture.

use std::io::{Read, Seek};

use super::{Contents, Frame, Part, Parts, Sound, le32, read};
use crate::source::Source;
use crate::{AudioInfo, Codec, Error, PcmFormat, Result, Track, VideoInfo};

const HEADER: usize = 104;
const SOUNDS: usize = 7;

/// Red, green and blue of 256 colors.
type Palette = [u8; 768];

/// How many changes of the palette there are between those that are kept.
const CHANGES: usize = 32;

pub(super) struct Layout {
    /// What each frame has: the lowest bit is for a palette, and the others are for
    /// the sound tracks.
    flags: Vec<u8>,
    /// The index of each sound track of the file, if it is used.
    sounds: [Option<usize>; SOUNDS],
    palette: Palette,
    /// The first frame whose change is not in `palette`.
    next: usize,
    changes: usize,
    /// Palettes with the number of the frame that they are complete before.
    kept: Vec<(usize, Box<Palette>)>,
}

pub(super) fn detect(start: &[u8]) -> bool {
    start.starts_with(b"SMK2") || start.starts_with(b"SMK4")
}

/// Describes a sound track from its number in the header.
fn sound(number: usize, format: u32) -> (Track, Sound) {
    let flags = (format >> 24) as u8;
    let has = |flag| flags & flag != 0;
    let sample_rate = format & 0xff_ffff;
    let channels = if has(0x10) { 2 } else { 1 };
    let is_wide = has(0x20);
    let bits = if is_wide { 16 } else { 8 };
    let codec = match () {
        () if has(8) => Codec::BinkAudioRdft,
        () if has(4) => Codec::BinkAudioDct,
        () if has(0x80) => Codec::SmackerAudio,
        () => Codec::Pcm,
    };
    let pcm = PcmFormat {
        bits,
        is_float: false,
        is_signed: is_wide,
        is_big_endian: false,
    };
    let track = Track {
        id: number as u32,
        codec,
        audio: Some(AudioInfo {
            channels,
            sample_rate,
            pcm: (codec == Codec::Pcm).then_some(pcm),
        }),
        ..Track::default()
    };
    let sound = Sound {
        sample_rate,
        sample_size: channels * bits / 8,
        has_size: codec != Codec::Pcm,
        is_planar: false,
    };
    (track, sound)
}

pub(super) fn open<R: Read + Seek>(source: &mut Source<R>) -> Result<Contents> {
    let header = read(source, 0, HEADER as u64)?;
    let number = |at| le32(&header, at).ok_or(Error::Invalid("the header of Smacker"));
    let count = u64::from(number(12)?);
    let unit = match number(16)? as i32 {
        0 => (1, 10),
        time @ 1.. => (time as u32, 1000),
        time => (time.unsigned_abs(), 100_000),
    };
    let flags = number(20)?;
    let has_last = flags & 1 != 0;
    // Either every second line stays empty, or lines are doubled.
    let is_low = flags & 6 != 0;
    let tree_size = u64::from(number(52)?);

    let mut tracks = vec![Track {
        codec: Codec::SmackerVideo,
        fourcc: header.first_chunk().copied(),
        video: Some(VideoInfo {
            width: number(4)?,
            height: number(8)?,
            pixel_aspect: is_low.then_some((1, 2)),
        }),
        ..Track::default()
    }];
    let mut sounds = Vec::new();
    let mut indices = [None; SOUNDS];
    for (index, place) in indices.iter_mut().enumerate() {
        let format = number(72 + index * 4)?;
        if format & 0xff_ffff != 0 {
            let (track, sound) = sound(index, format);
            *place = Some(sounds.len());
            tracks.push(track);
            sounds.push(sound);
        }
    }

    // One more frame leads back to the start for repeating.
    let all = count + u64::from(has_last);
    let sizes = read(source, HEADER as u64, all * 4)?;
    let at = HEADER as u64 + all * 4;
    let flags = read(source, at, count)?;
    let trees = at + all;
    let mut config = header[56..72].to_vec();
    config.extend(read(source, trees, tree_size)?);
    tracks[0].config = Some(config);

    let mut offset = trees + tree_size;
    let mut frames = Vec::new();
    let sizes = sizes.chunks_exact(4).filter_map(|size| le32(size, 0));
    for (number, size) in sizes.take(count as usize).enumerate() {
        let is_key = number == 0 || size & 1 != 0;
        frames.push(Frame::regular(number, offset, size & !3, is_key));
        offset += u64::from(size & !3);
    }
    frames.truncate(flags.len());
    let layout = Layout {
        flags,
        sounds: indices,
        palette: [0; 768],
        next: 0,
        changes: 0,
        kept: vec![(0, Box::new([0; 768]))],
    };
    Ok(Contents {
        layout: super::Layout::Smacker(Box::new(layout)),
        tracks,
        sounds,
        frames,
        unit,
    })
}

/// Converts 6 bits to 8.
fn color(value: u8) -> u8 {
    let value = value & 0x3f;
    value << 2 | value >> 4
}

/// Changes a palette. Returns whether nothing was missing.
fn change(palette: &mut Palette, data: &[u8]) -> bool {
    let old = *palette;
    let mut data = data.iter().copied();
    let mut index = 0;
    while index < 256 {
        let Some(first) = data.next() else {
            return false;
        };
        let count = usize::from(first & 0x7f) + 1;
        if first & 0x80 != 0 {
            index += count;
        } else if first & 0x40 != 0 {
            let count = usize::from(first & 0x3f) + 1;
            let Some(from) = data.next().map(usize::from) else {
                return false;
            };
            if from + count > 256 {
                return false;
            }
            let count = count.min(256 - index);
            let colors = &old[from * 3..(from + count) * 3];
            palette[index * 3..(index + count) * 3].copy_from_slice(colors);
            index += count;
        } else {
            let (Some(green), Some(blue)) = (data.next(), data.next()) else {
                return false;
            };
            let colors = [first, green, blue].map(color);
            palette[index * 3..index * 3 + 3].copy_from_slice(&colors);
            index += 1;
        }
    }
    true
}

impl Layout {
    /// The size of the palette at the start of a frame.
    fn palette_size<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        number: usize,
        frame: &Frame,
    ) -> Result<u32> {
        if self.flags[number] & 1 == 0 {
            return Ok(0);
        }
        let first = read(source, frame.offset, 1)?;
        Ok(first.first().map_or(0, |&size| u32::from(size) * 4))
    }

    pub fn parts<R: Read + Seek>(
        &self,
        source: &mut Source<R>,
        number: usize,
        frame: &Frame,
        sounds: &[Sound],
    ) -> Result<Parts> {
        let mut parts = Parts::default();
        let skipped = self.palette_size(source, number, frame)?;
        let Some(mut rest) = frame.size.checked_sub(skipped) else {
            return Ok(parts);
        };
        let mut offset = frame.offset + u64::from(skipped);
        for (index, sound) in self.sounds.iter().enumerate() {
            if self.flags[number] >> (index + 1) & 1 == 0 {
                continue;
            }
            let has_size = sound.is_some_and(|sound| sounds[sound].has_size);
            let least = if has_size { 8 } else { 4 };
            let size = le32(&read(source, offset, 4)?, 0);
            let Some(size) = size.filter(|size| (least..=rest).contains(size)) else {
                return Ok(parts);
            };
            if let Some(sound) = sound {
                let part = Part {
                    offset: offset + 4,
                    size: size - 4,
                };
                parts.sounds.push((*sound, part));
            }
            offset += u64::from(size);
            rest -= size;
        }
        parts.picture = Some(Part { offset, size: rest });
        Ok(parts)
    }

    /// What comes before the picture in a packet: a byte that tells if the palette
    /// changes and if the picture is a key, and the whole palette. Also returns whether
    /// that is complete.
    pub fn start_of_packet<R: Read + Seek>(
        &mut self,
        source: &mut Source<R>,
        number: usize,
        frames: &[Frame],
    ) -> Result<(Vec<u8>, bool)> {
        if self.next > number {
            let place = self.kept.partition_point(|kept| kept.0 <= number);
            let (next, palette) = &self.kept[place - 1];
            self.palette = **palette;
            self.next = *next;
            self.changes = (place - 1) * CHANGES;
        }
        let mut is_complete = true;
        while self.next <= number {
            let frame = &frames[self.next];
            let size = self.palette_size(source, self.next, frame)?;
            if size > 0 {
                let size = size.min(frame.size);
                let data = read(source, frame.offset, size.into())?;
                is_complete = change(&mut self.palette, data.get(1..).unwrap_or(&[]));
                self.changes += 1;
            }
            self.next += 1;
            if size > 0 && self.changes == self.kept.len() * CHANGES {
                self.kept.push((self.next, Box::new(self.palette)));
            }
        }
        let is_changed = self.flags[number] & 1;
        let is_key = u8::from(frames[number].is_key);
        let mut start = vec![is_changed | is_key << 1];
        start.extend(self.palette);
        Ok((start, is_complete))
    }
}
