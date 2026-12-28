//! DVR-MS, the format of Windows Media Center before 2008. This is ASF, but the
//! media objects are parts of streams as they were sent, and their times are in an
//! extension.

use std::collections::VecDeque;
use std::io::{Read, Seek};

use super::media_type::MediaType;
use super::{Chunk, Detail, Event, Times};
use crate::Result;
use crate::asf::file::{Loaded, Packets};
use crate::asf::header::{self, Extension, Headers, Kind};
use crate::asf::packet::Payload;
use crate::source::Source;
use crate::windows::{u16_at, u32_at};

pub(super) struct DvrMs<R> {
    file: Packets<R>,
    pub is_protected: bool,
    streams: Vec<Stream>,
    events: VecDeque<Event>,
    /// Whether everything was taken after the last data packet.
    has_ended: bool,
}

struct Stream {
    number: u8,
    extensions: Vec<(Extension, Option<usize>)>,
    /// What is not complete yet, with its number and size.
    object: Option<(u32, usize, Chunk)>,
}

/// Tells how sound or something else is coded.
fn media_type(stream: &header::Stream) -> Option<MediaType> {
    match stream.kind {
        Kind::Binary => MediaType::parse(&stream.format),
        Kind::Audio => Some(MediaType::sound(stream.format.clone())),
        Kind::Video => Some(MediaType::video(&stream.format)),
        Kind::Jpeg | Kind::Other => None,
    }
}

impl<R: Read + Seek> DvrMs<R> {
    pub fn open(source: Source<R>) -> Result<DvrMs<R>> {
        let opened = Packets::open(source)?;
        let Headers {
            streams,
            is_protected,
            ..
        } = opened.headers;
        let mut events = VecDeque::new();
        for header in &streams {
            let Some(kind) = media_type(header) else {
                continue;
            };
            let stream = header.number.into();
            events.push_back(Event::Stream {
                stream,
                position: 0,
                kind,
            });
            if header.is_encrypted {
                events.push_back(Event::Detail(stream, Detail::Protected));
            }
        }
        Ok(DvrMs {
            file: opened.packets,
            is_protected,
            events,
            streams: (streams.into_iter())
                .map(|stream| Stream {
                    number: stream.number,
                    extensions: stream.extensions,
                    object: None,
                })
                .collect(),
            has_ended: false,
        })
    }

    pub fn start(&self) -> u64 {
        self.file.start
    }

    pub fn end(&self) -> u64 {
        self.file.end
    }

    pub fn position(&self) -> u64 {
        self.file.position
    }

    /// Goes to a position, or to the next data packet after it.
    pub fn go_to(&mut self, position: u64) {
        let size = u64::from(self.file.packet_size);
        let distance = position.saturating_sub(self.file.start);
        self.file.position = self.file.start + distance.div_ceil(size) * size;
        self.events.clear();
        self.has_ended = false;
        for stream in &mut self.streams {
            stream.object = None;
        }
    }

    pub fn next_event(&mut self) -> Result<Option<Event>> {
        while self.events.is_empty() && !self.has_ended {
            let (loaded, is_damaged) = self.file.load()?;
            if is_damaged {
                self.events.push_back(Event::Gap);
            }
            match loaded {
                Some(loaded) => self.add(&loaded),
                None => {
                    self.has_ended = true;
                    for stream in &mut self.streams {
                        self.events.extend(stream.take());
                    }
                }
            }
        }
        Ok(self.events.pop_front())
    }

    /// Adds the payloads of a data packet.
    fn add(&mut self, loaded: &Loaded) {
        for payload in &loaded.payloads {
            let mut streams = self.streams.iter_mut();
            let Some(stream) = streams.find(|stream| stream.number == payload.stream) else {
                continue;
            };
            let is_same = |&(number, ..): &(u32, usize, Chunk)| number == payload.object;
            if payload.start == 0 || !stream.object.as_ref().is_some_and(is_same) {
                self.events.extend(stream.take());
            }
            if payload.start == 0 {
                let chunk = stream.chunk(payload, loaded);
                stream.object = Some((payload.object, payload.size as usize, chunk));
            }
            // Nothing can be done with a part without the start.
            let Some((_, size, chunk)) = &mut stream.object else {
                continue;
            };
            let size = *size;
            chunk.is_cut |= chunk.data.len() != payload.start as usize;
            if !chunk.is_cut {
                let data = &loaded.data[payload.data.clone()];
                let missing = size - chunk.data.len();
                chunk.data.extend(&data[..data.len().min(missing)]);
            }
            if chunk.data.len() == size {
                self.events.extend(stream.take());
            }
        }
    }
}

impl Stream {
    /// Takes what came so far, because no more follows.
    fn take(&mut self) -> Option<Event> {
        let (_, size, mut chunk) = self.object.take()?;
        chunk.is_cut |= chunk.data.len() < size;
        (!chunk.data.is_empty()).then_some(Event::Data(chunk))
    }

    /// What starts with a payload, still without contents.
    fn chunk(&self, payload: &Payload, loaded: &Loaded) -> Chunk {
        let mut times = Times::default();
        let mut rest = &loaded.data[payload.extensions.clone()];
        for &(kind, size) in &self.extensions {
            let size = match (size, u16_at(rest, 0)) {
                (Some(size), _) => size,
                (None, Some(size)) => {
                    rest = &rest[2..];
                    size.into()
                }
                (None, None) => break,
            };
            let Some((data, after)) = rest.split_at_checked(size) else {
                break;
            };
            if kind == Extension::Recorded {
                times = Times::parse(data, u32_at(data, 24));
            }
            rest = after;
        }
        Chunk {
            stream: self.number.into(),
            position: loaded.offset,
            times,
            is_cut: false,
            data: Vec::new(),
        }
    }
}
