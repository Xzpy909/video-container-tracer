//! MPEG-1 and MPEG-2 video without a container (`.m2v`, `.m1v`).
//!
//! There are no times in these files. They follow from the frame rate and from
//! how long each picture says it is shown.

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::bits::Bits;
use crate::frames::{Frame, Framer, Mark, PictureClock, precise_time, set_time, video_codec};
use crate::pes::nanoseconds;
use crate::source::Source;
use crate::ts::{descriptors, tables};
use crate::{Codec, Error, Format, Packet, Program, Result, Track};

/// The time that counts as 0, in units of 1/90000 seconds, so that decoding can
/// start earlier.
const START: u64 = 90_000;

/// The same in units of 1/27000000 seconds.
const PRECISE_START: u64 = START * 300;

/// How much to read at once.
const PART: usize = 64 << 10;

/// Up to this size, the whole file is read to find out how long it is.
const SMALL: u64 = 32 << 20;

/// In larger ones, this many samples of this size are enough for an estimate.
const SAMPLES: u64 = 16;
const SAMPLE: u64 = 1 << 20;

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    walker: Walker,
    /// Goes ahead to find the key pictures for seeking.
    scout: Walker,
    /// The key pictures that the scout has passed.
    keys: Vec<Key>,
    tracks: Vec<Track>,
    programs: Vec<Program>,
    is_selected: bool,
    duration: Option<i64>,
}

#[derive(Clone, Copy)]
struct Key {
    offset: u64,
    /// When it is shown, in units of 1/27000000 seconds.
    time: u64,
    /// When it is decoded, in units of 1/90000 seconds.
    decoding: Option<u64>,
}

/// Reads the pictures from some place on.
struct Walker {
    /// Where the framer started.
    start: u64,
    position: u64,
    framer: Framer,
    clock: PictureClock,
    /// The first picture, if that is not the first one of the file.
    key: Option<Key>,
    frames: VecDeque<Frame>,
    is_at_end: bool,
    /// When the last picture ends.
    end: u64,
}

impl Walker {
    /// Starts at a key picture, or at the start of the file. The clock is one of
    /// the same video.
    fn new(key: Option<Key>, clock: &PictureClock) -> Walker {
        let position = key.map_or(0, |key| key.offset);
        let mut framer = Framer::new(Codec::Mpeg2Video);
        framer.start(Mark::default());
        Walker {
            start: position,
            position,
            framer,
            clock: match key {
                Some(_) => clock.restarted(),
                None => PictureClock::starting_at(PRECISE_START),
            },
            key,
            frames: VecDeque::new(),
            is_at_end: false,
            end: PRECISE_START,
        }
    }

    fn next<R: Read + Seek>(&mut self, source: &mut Source<R>) -> Result<Option<Frame>> {
        let mut data = vec![0; if self.frames.is_empty() { PART } else { 0 }];
        while self.frames.is_empty() && !self.is_at_end {
            let count = source.read_at(self.position, &mut data)?;
            self.position += count as u64;
            self.framer.push(&data[..count]);
            self.is_at_end = count < data.len();
            if self.is_at_end {
                self.framer.end();
            }
            let mut frames = Vec::new();
            while let Some(mut frame) = self.framer.next_frame() {
                frame.offset = self.start + frame.position;
                if let Some(key) = self.key.take() {
                    set_time(&mut frame, key.time);
                    frame.decoding = key.decoding;
                }
                self.clock.push(frame, &mut frames);
            }
            if self.is_at_end {
                self.clock.end(&mut frames);
            }
            self.frames.extend(frames);
        }
        let frame = self.frames.pop_front();
        if let Some(frame) = &frame {
            let duration = frame.display.map_or(0, |display| display.duration);
            let end = precise_time(frame).map(|time| time + u64::from(duration));
            self.end = self.end.max(end.unwrap_or(0));
        }
        Ok(frame)
    }
}

fn time_of(time: u64) -> i64 {
    ((i128::from(time) - i128::from(PRECISE_START)) * 1000).div_euclid(27) as i64
}

/// Whether the data starts with a valid sequence header.
pub(crate) fn detect(start: &[u8]) -> bool {
    let zeros = start.iter().take_while(|&&byte| byte == 0).count();
    let header = start.get(zeros..).unwrap_or(&[]);
    let is_valid = || {
        let mut bits = Bits::new(header.strip_prefix(&[1, 0xb3])?);
        let (width, height) = (bits.read(12)?, bits.read(12)?);
        let (aspect, rate) = (bits.read(4)?, bits.read(4)?);
        bits.skip(18)?;
        let is_marked = bits.flag()?;
        Some(width > 0 && height > 0 && aspect > 0 && (1..=8).contains(&rate) && is_marked)
    };
    zeros >= 2 && is_valid() == Some(true)
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        let mut start = vec![0; PART];
        let count = source.read_at(0, &mut start)?;
        let codec = video_codec(&start[..count]).unwrap_or(Codec::Mpeg2Video);
        let entry = tables::StreamEntry {
            kind: 0,
            pid: 0,
            descriptors: Vec::new(),
        };
        let mut demuxer = Demuxer {
            source,
            walker: Walker::new(None, &PictureClock::default()),
            scout: Walker::new(None, &PictureClock::default()),
            keys: Vec::new(),
            tracks: vec![Track {
                codec,
                ..descriptors::track(&entry, 1, false)
            }],
            programs: vec![Program {
                number: 1,
                name: None,
                provider: None,
                start_time: None,
            }],
            is_selected: true,
            duration: None,
        };
        demuxer.advance()?;
        if demuxer.scout.framer.video().is_none() || demuxer.scout.end == PRECISE_START {
            return Err(Error::Invalid("there are no pictures"));
        }
        demuxer.tracks[0].video = demuxer.scout.framer.video().cloned();
        if demuxer.source.length() <= SMALL {
            while demuxer.advance()? {}
        } else {
            demuxer.duration = demuxer.estimate()?;
        }
        Ok(demuxer)
    }

    pub fn format(&self) -> Format {
        Format::MpegVideo
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn programs(&self) -> &[Program] {
        &self.programs
    }

    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    /// Lets the scout read a picture. Returns `false` at the end.
    fn advance(&mut self) -> Result<bool> {
        let Some(frame) = self.scout.next(&mut self.source)? else {
            self.duration = Some(time_of(self.scout.end));
            return Ok(false);
        };
        if let Some(time) = precise_time(&frame).filter(|_| frame.is_key) {
            self.keys.push(Key {
                offset: frame.offset,
                time,
                decoding: frame.decoding,
            });
        }
        Ok(true)
    }

    /// Calculates how long the file is from how many pictures there are in some
    /// parts of it.
    fn estimate(&mut self) -> Result<Option<i64>> {
        let length = self.source.length();
        let mut time = 0;
        let mut size = 0;
        for number in 0..SAMPLES {
            let from = (length - SAMPLE) / (SAMPLES - 1) * number;
            let mut data = vec![0; SAMPLE as usize];
            let count = self.source.read_at(from, &mut data)?;
            let mut framer = Framer::new(Codec::Mpeg2Video);
            framer.push(&data[..count]);
            let mut first = None;
            let mut sum = 0;
            while let Some(frame) = framer.next_frame() {
                // From one key picture to the last one.
                let duration = frame
                    .display
                    .map_or(0, |display| u64::from(display.duration));
                if frame.is_key && duration > 0 {
                    let (position, _) = *first.get_or_insert((frame.position, sum));
                    if frame.position > position {
                        let before = first.map_or(0, |first| first.1);
                        first = Some((frame.position, sum));
                        time += sum - before;
                        size += frame.position - position;
                    }
                }
                sum += duration;
            }
        }
        let time = u128::from(time) * 1000 / 27;
        let duration = (time * u128::from(length)).checked_div(size.into());
        Ok(duration.map(|duration| duration as i64))
    }

    pub fn select(&mut self, tracks: &[usize]) {
        self.is_selected = tracks.contains(&0);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        if !self.is_selected {
            return Ok(None);
        }
        let frame = self.walker.next(&mut self.source)?;
        Ok(frame.map(|frame| Packet {
            track: 0,
            time: precise_time(&frame).map(time_of),
            decode_time: frame.decoding.map(|time| nanoseconds(time, START)),
            duration: None,
            trim_start: 0,
            trim_end: 0,
            is_key: frame.is_key,
            is_damaged: false,
            offset: frame.offset,
            data: frame.data,
        }))
    }

    pub fn seek(&mut self, time: i64) -> Result<()> {
        if !self.is_selected {
            return Ok(());
        }
        while self.keys.last().is_none_or(|key| time_of(key.time) <= time) {
            if !self.advance()? {
                break;
            }
        }
        let after = self.keys.partition_point(|key| time_of(key.time) <= time);
        let key = self.keys.get(after.saturating_sub(1));
        self.walker = Walker::new(key.copied().filter(|key| key.offset > 0), &self.scout.clock);
        Ok(())
    }
}
