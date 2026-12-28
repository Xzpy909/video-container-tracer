//! Divides what a track carries into pictures, frames of sound and subtitles.
//!
//! Containers like MPEG-TS only have a stream of bytes with some times in it.
//! Where a picture ends and the next one starts has to be found in the stream.

mod audio;
mod clock;
mod detect;
mod dvd;
mod h264;
mod h265;
mod mpeg;
mod sound;
mod units;
mod video;

use std::collections::VecDeque;

use crate::bits::Bits;
use crate::{AudioInfo, Codec, TrackKind, VideoInfo};
pub(crate) use mpeg::reduced;
use sound::SoundFramer;
use units::UnitFramer;
pub(crate) use units::opus_samples;

pub(crate) use clock::{PictureClock, precise_time, set_time};
pub(crate) use detect::{sound_codec, video_codec};
use dvd::{PcmFramer, SubpictureFramer};
use video::VideoFramer;
pub(crate) use video::{Pictures, StoredPicture};

/// A place where the container tells the time.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Mark {
    /// In the units of the container.
    pub presentation: Option<u64>,
    pub decoding: Option<u64>,
    /// How many bytes after the mark something starts that gets it.
    pub distance: u64,
    /// Whether the container says that decoding can start here.
    pub is_random_access: bool,
    /// Where it is in the file.
    pub offset: u64,
}

/// A picture, a frame of sound or something else.
#[derive(Debug, Clone, Default)]
pub(crate) struct Frame {
    /// In the units of the container.
    pub presentation: Option<u64>,
    pub decoding: Option<u64>,
    /// How many bytes after the place of `presentation` the frame starts. For
    /// those with `delay`, that is for the frame that they count from.
    pub distance: u64,
    /// How much later than `presentation` it starts, in nanoseconds.
    pub delay: i64,
    pub duration: Option<i64>,
    pub trim_start: i64,
    pub trim_end: i64,
    pub is_key: bool,
    pub is_damaged: bool,
    pub offset: u64,
    /// Where it starts in everything that was given to the framer. This is only
    /// there for video.
    pub position: u64,
    /// How it is shown, for MPEG-1 and MPEG-2.
    pub display: Option<Display>,
    pub data: Vec<u8>,
}

/// What a picture says about when it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Display {
    /// Whether it is shown only when the next one like this is decoded. The
    /// others are shown at once.
    pub is_reference: bool,
    /// How long it is shown, in units of 1/27000000 seconds. 0 if it is not
    /// known.
    pub duration: u32,
}

impl Frame {
    fn new(mark: Mark, data: Vec<u8>) -> Frame {
        Frame {
            presentation: mark.presentation,
            decoding: mark.decoding,
            distance: mark.distance,
            offset: mark.offset,
            data,
            ..Frame::default()
        }
    }
}

/// Bytes of a track that were not divided yet.
#[derive(Default)]
struct Buffer {
    bytes: Vec<u8>,
    /// What comes before was taken already.
    head: usize,
    /// How much was removed before `bytes`.
    removed: u64,
    /// The marks after what was taken, and where they are.
    marks: VecDeque<(u64, Mark)>,
    /// Where something is missing.
    gaps: VecDeque<u64>,
    /// Offset of the last mark that was passed.
    offset: u64,
}

impl Buffer {
    fn data(&self) -> &[u8] {
        &self.bytes[self.head..]
    }

    fn end(&self) -> u64 {
        self.removed + self.bytes.len() as u64
    }

    fn mark(&mut self, mark: Mark) {
        self.marks.push_back((self.end(), mark));
    }

    fn push(&mut self, data: &[u8]) {
        if self.head > self.bytes.len() / 2 {
            self.bytes.drain(..self.head);
            self.removed += self.head as u64;
            self.head = 0;
        }
        self.bytes.extend(data);
    }

    fn gap(&mut self) {
        self.gaps.push_back(self.end());
    }

    /// Whether there is a mark exactly at a position in `data`.
    fn has_mark_at(&self, position: usize) -> bool {
        let position = self.removed + (self.head + position) as u64;
        self.marks.iter().any(|&(at, _)| at == position)
    }

    /// Takes the mark for something that starts at a position in `data`. The
    /// time of a mark is for the first thing that starts after it, so others
    /// only get the offset.
    fn mark_at(&mut self, position: usize) -> Mark {
        let position = self.removed + (self.head + position) as u64;
        let mut found = Mark::default();
        while let Some(&(at, mark)) = self.marks.front() {
            if at > position {
                break;
            }
            found = Mark {
                distance: position - at,
                ..mark
            };
            self.offset = mark.offset;
            self.marks.pop_front();
        }
        Mark {
            offset: self.offset,
            ..found
        }
    }

    /// Takes the first bytes. Also returns whether something is missing in or
    /// right after them.
    fn take(&mut self, count: usize) -> (Vec<u8>, bool) {
        let data = self.data()[..count].to_vec();
        let start = self.removed + self.head as u64;
        self.skip(count);
        let end = start + count as u64;
        let mut is_damaged = false;
        while self.gaps.front().is_some_and(|&gap| gap <= end) {
            is_damaged |= self.gaps.pop_front().is_some_and(|gap| gap > start);
        }
        (data, is_damaged)
    }

    /// Where `data` starts in everything that was pushed.
    fn position(&self) -> u64 {
        self.removed + self.head as u64
    }

    fn skip(&mut self, count: usize) {
        self.head += count;
    }

    fn clear(&mut self) {
        self.skip(self.data().len());
        self.marks.clear();
        self.gaps.clear();
    }
}

/// Divides the contents of a track.
///
/// For each PES packet or similar part there is a call of `start`, some of
/// `push`, and one of `finish` if its end is known.
pub(crate) struct Framer {
    kind: Kind,
    frames: VecDeque<Frame>,
}

enum Kind {
    Video(VideoFramer),
    Sound(SoundFramer),
    Units(UnitFramer),
    Pcm(PcmFramer),
    Subpicture(SubpictureFramer),
}

impl Framer {
    pub fn new(codec: Codec) -> Framer {
        let kind = match (VideoFramer::new(codec), SoundFramer::new(codec)) {
            (Some(video), _) => Kind::Video(video),
            (_, Some(sound)) => Kind::Sound(sound),
            _ if SubpictureFramer::has(codec) => Kind::Subpicture(SubpictureFramer::new(codec)),
            _ => Kind::Units(UnitFramer::new(codec)),
        };
        Framer {
            kind,
            frames: VecDeque::new(),
        }
    }

    /// For uncompressed sound as on DVDs.
    pub fn dvd_pcm() -> Framer {
        Framer {
            kind: Kind::Pcm(PcmFramer::default()),
            frames: VecDeque::new(),
        }
    }

    pub fn start(&mut self, mark: Mark) {
        match &mut self.kind {
            Kind::Video(video) => video.buffer.mark(mark),
            Kind::Sound(sound) => sound.buffer.mark(mark),
            Kind::Units(units) => units.start(mark, &mut self.frames),
            Kind::Pcm(pcm) => pcm.start(mark),
            Kind::Subpicture(subpicture) => subpicture.start(mark),
        }
    }

    pub fn push(&mut self, data: &[u8]) {
        match &mut self.kind {
            Kind::Video(video) => video.push(data, &mut self.frames),
            Kind::Sound(sound) => sound.push(data, &mut self.frames),
            Kind::Units(units) => units.push(data),
            Kind::Pcm(pcm) => pcm.push(data),
            Kind::Subpicture(subpicture) => subpicture.push(data),
        }
    }

    pub fn finish(&mut self) {
        match &mut self.kind {
            Kind::Video(_) | Kind::Sound(_) => {}
            Kind::Units(units) => units.finish(&mut self.frames),
            Kind::Pcm(pcm) => pcm.finish(&mut self.frames),
            Kind::Subpicture(subpicture) => subpicture.finish(&mut self.frames),
        }
    }

    /// Something is missing between what came before and what comes next.
    pub fn gap(&mut self) {
        match &mut self.kind {
            Kind::Video(video) => video.buffer.gap(),
            Kind::Sound(sound) => sound.end(&mut self.frames),
            Kind::Units(units) => units.gap(),
            Kind::Pcm(pcm) => pcm.gap(),
            Kind::Subpicture(subpicture) => subpicture.gap(),
        }
    }

    /// Nothing comes after this.
    pub fn end(&mut self) {
        match &mut self.kind {
            Kind::Video(video) => video.end(&mut self.frames),
            Kind::Sound(sound) => sound.end(&mut self.frames),
            Kind::Units(units) => units.end(&mut self.frames),
            Kind::Pcm(pcm) => pcm.gap(),
            Kind::Subpicture(subpicture) => subpicture.end(&mut self.frames),
        }
    }

    pub fn next_frame(&mut self) -> Option<Frame> {
        self.frames.pop_front()
    }

    /// What was found out about the video so far.
    pub fn video(&self) -> Option<&VideoInfo> {
        match &self.kind {
            Kind::Video(video) => video.info(),
            _ => None,
        }
    }

    /// What was found out about the sound so far.
    pub fn audio(&self) -> Option<&AudioInfo> {
        match &self.kind {
            Kind::Sound(sound) => sound.info.as_ref(),
            Kind::Units(units) => units.info.as_ref(),
            Kind::Pcm(pcm) => pcm.info.as_ref(),
            Kind::Video(_) | Kind::Subpicture(_) => None,
        }
    }
}

/// Whether the packets of a codec can all be decoded without others before them.
fn has_only_keys(codec: Codec) -> bool {
    codec.kind() != TrackKind::Video
}

/// What the configuration of AAC says, and how many samples a frame has.
pub(crate) fn aac_config(config: &[u8]) -> Option<(AudioInfo, u32)> {
    let header = audio::aac_config(&mut Bits::new(config))?;
    let info = AudioInfo {
        channels: header.channels,
        sample_rate: header.sample_rate,
        pcm: None,
    };
    Some((info, header.samples))
}

/// How long some samples last, in nanoseconds.
pub(crate) fn duration_of(samples: u32, rate: u32) -> Option<i64> {
    let duration = u64::from(samples) * 1_000_000_000 + u64::from(rate) / 2;
    duration.checked_div(rate.into()).map(|time| time as i64)
}
