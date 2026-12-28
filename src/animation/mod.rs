//! Bink, Smacker, FLIC and ANIM: animations on early computers, and films in games.
//!
//! They have little in common in their details, but each is a list of frames with a
//! picture and the sound that comes with it. How long each frame lasts is known from
//! the start, but how much sound came before it is not. Seeking finds that out.

mod anim;
mod bink;
mod flic;
mod smacker;

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::server::scaled;
use crate::source::Source;
use crate::{Error, Format, Packet, Result, Track};

/// Tells these formats from others.
pub(crate) fn detect(start: &[u8]) -> Option<Format> {
    if smacker::detect(start) {
        return Some(Format::Smacker);
    }
    if bink::find(start).is_some() {
        return Some(Format::Bink);
    }
    if anim::detect(start) {
        return Some(Format::Anim);
    }
    flic::detect(start).then_some(Format::Flic)
}

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    contents: Contents,
    is_selected: Vec<bool>,
    packets: VecDeque<Packet>,
    /// The next frame to read.
    next: usize,
    /// Pictures of frames before this one are left out.
    first_picture: usize,
    /// Sound that ends at or before this time is left out.
    sound_from: i64,
    /// How many samples of each sound track come before each frame, and before the one
    /// that follows them. This has only the frames up to where someone looked.
    samples: Vec<u64>,
    /// How many frames are in `samples`, without the one that follows them.
    known: usize,
}

/// What each format finds when it opens a file.
struct Contents {
    layout: Layout,
    /// The first one is the video, and then come those of `sounds`.
    tracks: Vec<Track>,
    sounds: Vec<Sound>,
    frames: Vec<Frame>,
    /// A unit of time lasts so many seconds, as a fraction.
    unit: (u32, u32),
}

/// How the parts of a frame are found.
enum Layout {
    Flic,
    Anim,
    Smacker(Box<smacker::Layout>),
    Bink,
}

struct Frame {
    offset: u64,
    size: u32,
    /// When it is shown, and for how long, in units of the file.
    start: u64,
    duration: u32,
    is_key: bool,
}

struct Sound {
    sample_rate: u32,
    /// How many bytes a sample of all channels has, after decoding.
    sample_size: u32,
    /// Whether the size after decoding comes first.
    has_size: bool,
    /// Whether the channels come one after the other, and not in turn.
    is_planar: bool,
}

/// Where the contents of a frame are.
#[derive(Default)]
struct Parts {
    picture: Option<Part>,
    /// Whether it is known that something is missing in the picture.
    is_damaged: bool,
    /// With the index in [`Contents::sounds`].
    sounds: Vec<(usize, Part)>,
}

#[derive(Clone, Copy)]
struct Part {
    offset: u64,
    size: u32,
}

/// Reads a part of the file, or what is there of it.
fn read<R: Read + Seek>(source: &mut Source<R>, offset: u64, size: u64) -> Result<Vec<u8>> {
    let size = size.min(source.length().saturating_sub(offset));
    let mut data = vec![0; usize::try_from(size).unwrap_or(0)];
    let count = source.read_at(offset, &mut data)?;
    data.truncate(count);
    Ok(data)
}

/// A number with the lowest byte first.
fn le32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u32::from_le_bytes(*bytes))
}

fn le16(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..)?.first_chunk()?;
    Some(u16::from_le_bytes(*bytes))
}

/// Puts the samples of two channels in turn. Each has 1 byte or 2.
fn interleave(data: &[u8], size: usize) -> Vec<u8> {
    let half = data.len() / size / 2 * size;
    let (left, right) = data.split_at(half);
    let pairs = left.chunks_exact(size).zip(right.chunks_exact(size));
    pairs
        .flat_map(|(left, right)| left.iter().chain(right))
        .copied()
        .collect()
}

impl Frame {
    /// Frames that all last for one unit.
    fn regular(number: usize, offset: u64, size: u32, is_key: bool) -> Frame {
        Frame {
            offset,
            size,
            start: number as u64,
            duration: 1,
            is_key,
        }
    }
}

impl Contents {
    fn time(&self, units: u64) -> i64 {
        scaled(
            units.try_into().unwrap_or(i64::MAX),
            self.unit.0,
            self.unit.1,
        )
    }

    /// When a frame starts and ends.
    fn span(&self, frame: usize) -> (i64, i64) {
        let frame = &self.frames[frame];
        let end = frame.start.saturating_add(frame.duration.into());
        (self.time(frame.start), self.time(end))
    }
}

impl Sound {
    fn time(&self, samples: u64) -> i64 {
        scaled(samples.try_into().unwrap_or(i64::MAX), 1, self.sample_rate)
    }
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>, format: Format) -> Result<Demuxer<R>> {
        let mut contents = match format {
            Format::Smacker => smacker::open(&mut source)?,
            Format::Bink => bink::open(&mut source)?,
            Format::Anim => anim::open(&mut source)?,
            _ => flic::open(&mut source)?,
        };
        let length = source.length();
        contents.frames.retain(|frame| frame.offset < length);
        if contents.frames.is_empty() {
            return Err(Error::Invalid("there are no frames"));
        }
        Ok(Demuxer {
            source,
            is_selected: vec![true; contents.tracks.len()],
            packets: VecDeque::new(),
            next: 0,
            first_picture: 0,
            sound_from: i64::MIN,
            samples: vec![0; contents.sounds.len()],
            known: 0,
            contents,
        })
    }

    pub fn tracks(&self) -> &[Track] {
        &self.contents.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        let end = self.contents.span(self.contents.frames.len() - 1).1;
        Some(end).filter(|&end| end > 0)
    }

    pub fn select(&mut self, tracks: &[usize]) {
        for (track, is_selected) in self.is_selected.iter_mut().enumerate() {
            *is_selected = tracks.contains(&track);
        }
        let is_selected = &self.is_selected;
        self.packets.retain(|packet| is_selected[packet.track]);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() && self.next < self.contents.frames.len() {
            self.read_frame(self.next)?;
            self.next += 1;
        }
        Ok(self.packets.pop_front())
    }

    fn parts(&mut self, frame: usize) -> Result<Parts> {
        let number = frame;
        let frame = &self.contents.frames[number];
        match &self.contents.layout {
            Layout::Flic => flic::parts(&mut self.source, frame),
            Layout::Anim => anim::parts(&mut self.source, frame, self.contents.sounds.len()),
            Layout::Smacker(layout) => {
                layout.parts(&mut self.source, number, frame, &self.contents.sounds)
            }
            Layout::Bink => bink::parts(&mut self.source, frame, self.contents.sounds.len()),
        }
    }

    /// How many samples a part has.
    fn samples_in(&mut self, sound: usize, part: Part) -> Result<u64> {
        let sound = &self.contents.sounds[sound];
        let size = match sound.has_size {
            true => le32(&read(&mut self.source, part.offset, 4)?, 0).unwrap_or(0),
            false => part.size,
        };
        Ok(u64::from(size / sound.sample_size.max(1)))
    }

    /// How many samples of a sound track come before a frame that is known.
    fn samples_before(&self, frame: usize, sound: usize) -> u64 {
        self.samples[frame * self.contents.sounds.len() + sound]
    }

    /// Finds out how much sound comes before a frame.
    fn count_samples(&mut self, frame: usize) -> Result<()> {
        if self.contents.sounds.is_empty() {
            return Ok(());
        }
        while self.known < frame {
            let mut counts: Vec<u64> = (0..self.contents.sounds.len())
                .map(|sound| self.samples_before(self.known, sound))
                .collect();
            for (sound, part) in self.parts(self.known)?.sounds {
                let samples = self.samples_in(sound, part)?;
                counts[sound] = counts[sound].saturating_add(samples);
            }
            self.samples.extend(counts);
            self.known += 1;
        }
        Ok(())
    }

    fn read_frame(&mut self, frame: usize) -> Result<()> {
        self.count_samples(frame)?;
        let parts = self.parts(frame)?;
        let mut counts: Vec<u64> = (0..self.contents.sounds.len())
            .map(|sound| self.samples_before(frame, sound))
            .collect();
        for (sound, part) in parts.sounds {
            let from = counts[sound];
            let to = from.saturating_add(self.samples_in(sound, part)?);
            counts[sound] = to;
            let track = sound + 1;
            let sound = &self.contents.sounds[sound];
            let (start, end) = (sound.time(from), sound.time(to));
            if !self.is_selected[track] || end <= self.sound_from {
                continue;
            }
            let mut data = read(&mut self.source, part.offset, part.size.into())?;
            let is_damaged = data.len() < part.size as usize;
            if sound.is_planar {
                data = interleave(&data, sound.sample_size as usize / 2);
            }
            self.add(track, (start, end), true, is_damaged, part.offset, data);
        }
        if self.known == frame && !self.contents.sounds.is_empty() {
            self.samples.extend(counts);
            self.known += 1;
        }
        let Some(part) = parts.picture else {
            return Ok(());
        };
        if !self.is_selected[0] || frame < self.first_picture {
            return Ok(());
        }
        let mut data = read(&mut self.source, part.offset, part.size.into())?;
        let mut is_damaged = parts.is_damaged || data.len() < part.size as usize;
        let span = self.contents.span(frame);
        let Contents { layout, frames, .. } = &mut self.contents;
        if let Layout::Smacker(layout) = layout {
            let (start, has_colors) = layout.start_of_packet(&mut self.source, frame, frames)?;
            data.splice(..0, start);
            is_damaged |= !has_colors;
        }
        let is_key = frames[frame].is_key;
        self.add(0, span, is_key, is_damaged, part.offset, data);
        Ok(())
    }

    fn add(
        &mut self,
        track: usize,
        (start, end): (i64, i64),
        is_key: bool,
        is_damaged: bool,
        offset: u64,
        data: Vec<u8>,
    ) {
        if data.is_empty() {
            return;
        }
        self.packets.push_back(Packet {
            track,
            time: Some(start),
            decode_time: None,
            duration: Some(end - start),
            trim_start: 0,
            trim_end: 0,
            is_key,
            is_damaged,
            offset,
            data,
        });
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        let count = self.contents.frames.len();
        let sounds: Vec<usize> = (0..self.contents.sounds.len())
            .filter(|sound| self.is_selected[sound + 1])
            .collect();
        let mut from = count;
        let there;
        if self.is_selected[0] {
            let frames = &self.contents.frames;
            let is_before = |frame: &usize| self.contents.time(frames[*frame].start) <= time;
            let mut keys = (0..count).filter(|&frame| frames[frame].is_key);
            let first = keys.clone().next().unwrap_or(0);
            from = keys.rfind(is_before).unwrap_or(first);
            there = self.contents.span(from).0;
            self.count_samples(from + 1)?;
        } else if let Some(&lead) = sounds.first() {
            let mut end = 0;
            while self.known < count && end <= time {
                self.count_samples(self.known + 1)?;
                end = self.sound_end(self.known, lead);
            }
            // The last one if there is nothing at this time.
            end = self.sound_end(self.known, lead);
            there = time.min(end - 1);
        } else {
            return Ok(());
        }
        self.first_picture = from;
        // The sound can be in the file long before the picture that it belongs to.
        for sound in sounds {
            let (mut low, mut high) = (0, self.known.min(from));
            while low < high {
                let middle = low + (high - low) / 2;
                match self.sound_end(middle + 1, sound) <= there {
                    true => low = middle + 1,
                    false => high = middle,
                }
            }
            from = from.min(low);
        }
        self.packets.clear();
        self.next = from;
        self.sound_from = there;
        Ok(())
    }

    /// When the sound before a frame ends.
    fn sound_end(&self, frame: usize, sound: usize) -> i64 {
        self.contents.sounds[sound].time(self.samples_before(frame, sound))
    }
}
