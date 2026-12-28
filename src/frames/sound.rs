//! Divides sound into frames, each of which tells its size at the start.

use std::collections::VecDeque;

use super::audio::{Header, Joins, Parser};
use super::{Buffer, Frame, duration_of};
use crate::{AudioInfo, Codec};

pub(super) struct SoundFramer {
    parser: Parser,
    pub buffer: Buffer,
    /// Whether the next frame starts where the last one ended.
    is_synced: bool,
    /// The last time in the stream.
    clock: Option<Clock>,
    pub info: Option<AudioInfo>,
}

/// A time in the stream, how far after it the first frame started, and how long
/// ago that is.
#[derive(Clone, Copy)]
struct Clock {
    time: u64,
    distance: u64,
    delay: i64,
}

/// What is at the start of the data.
enum Next {
    Frame(Header),
    /// This cannot be known yet.
    Unknown,
    /// Not a frame.
    Garbage,
}

impl SoundFramer {
    pub fn new(codec: Codec) -> Option<SoundFramer> {
        Some(SoundFramer {
            parser: Parser::new(codec)?,
            buffer: Buffer::default(),
            is_synced: false,
            clock: None,
            info: None,
        })
    }

    pub fn push(&mut self, data: &[u8], frames: &mut VecDeque<Frame>) {
        self.buffer.push(data);
        self.divide(false, frames);
    }

    /// Takes the last frames. What comes next does not belong to them.
    pub fn end(&mut self, frames: &mut VecDeque<Frame>) {
        self.divide(true, frames);
        self.buffer.clear();
        self.is_synced = false;
        self.clock = None;
    }

    fn divide(&mut self, is_end: bool, frames: &mut VecDeque<Frame>) {
        loop {
            match self.next(is_end) {
                Next::Unknown => return,
                Next::Garbage => {
                    self.is_synced = false;
                    let rest = &self.buffer.data()[1..];
                    let next = rest.iter().position(|&byte| self.parser.can_start(byte));
                    self.buffer.skip(1 + next.unwrap_or(rest.len()));
                }
                Next::Frame(header) => {
                    self.is_synced = true;
                    frames.push_back(self.take(&header));
                }
            }
        }
    }

    fn next(&mut self, is_end: bool) -> Next {
        let data = self.buffer.data();
        let mut header = match self.parser.parse(data, self.is_synced) {
            None if data.is_empty() || !is_end => return Next::Unknown,
            None | Some(Header { size: 0, .. }) => return Next::Garbage,
            Some(header) => header,
        };
        // What it belongs to is missing.
        if header.joins == Joins::Anything && !self.is_synced {
            return Next::Garbage;
        }
        let mut is_core = header.joins == Joins::Nothing;
        let mut is_confirmed = self.is_synced || header.is_certain;
        while self.parser.has_extensions() || !is_confirmed {
            let after = data.get(header.size..).unwrap_or(&[]);
            match self.parser.parse(after, true) {
                None if is_end => break,
                None => return Next::Unknown,
                Some(next) if next.size == 0 => {
                    if !is_confirmed {
                        return Next::Garbage;
                    }
                    break;
                }
                Some(next)
                    if next.joins == Joins::Anything || is_core && next.joins == Joins::Core =>
                {
                    header.size += next.size;
                    is_core = false;
                    is_confirmed = true;
                }
                Some(_) => break,
            }
        }
        match (header.size <= data.len(), is_end) {
            (true, _) => Next::Frame(header),
            (false, true) => Next::Garbage,
            (false, false) => Next::Unknown,
        }
    }

    fn take(&mut self, header: &Header) -> Frame {
        let mark = self.buffer.mark_at(0);
        let (data, _) = self.buffer.take(header.size);
        if let Some(time) = mark.presentation {
            self.clock = Some(Clock {
                time,
                distance: mark.distance,
                delay: 0,
            });
        }
        if self.info.is_none() || header.sample_rate > 0 {
            self.info = Some(AudioInfo {
                channels: header.channels,
                sample_rate: header.sample_rate,
                pcm: None,
            });
        }
        let duration = duration_of(header.samples, header.sample_rate);
        let duration = duration.filter(|&duration| duration > 0);
        let mut frame = Frame::new(mark, data);
        frame.is_key = header.is_key;
        frame.duration = duration;
        if let Some(clock) = self.clock {
            frame.presentation = Some(clock.time);
            frame.distance = clock.distance;
            frame.delay = clock.delay;
        }
        // Without a duration, the next frame has no time.
        self.clock = self.clock.zip(duration).map(|(clock, duration)| Clock {
            delay: clock.delay.saturating_add(duration),
            ..clock
        });
        frame
    }
}
