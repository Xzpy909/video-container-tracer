//! RealMedia, with the extensions `.rm` and `.rmvb`, and files of RealAudio (`.ra`).
//!
//! The file consists of objects: some with the properties of the file and of each
//! stream, one or more with the data, and indexes. The data has packets as they are
//! sent over a network. A picture is often divided into several of them, and frames
//! of sound are mixed up over some that belong together.
//!
//! There is no public specification of RealVideo and RealAudio. What is needed of
//! them here is known from descriptions of others.

mod chunk;
mod header;
mod seek;
mod sound;
mod video;

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::frames::{Framer, Mark};
use crate::source::Source;
use crate::{Codec, Error, Packet, Result, Track, TrackKind};
use chunk::{Chunk, DATA_HEADER, Header, OBJECT, Packets, Time, read};
use header::{Layout, Order, Stream, Version, u32_at};
use sound::{Frames, Group, Start};
use video::{Picture, Video};

const FILE: [u8; 5] = *b".RMF\0";

/// Tells RealMedia from other files.
pub(crate) fn detect(start: &[u8]) -> bool {
    let is_sound = |rest: &[u8]| rest[0] == 0 && (3..=5).contains(&rest[1]);
    start.starts_with(&FILE)
        || start.starts_with(&header::SOUND) && start.get(4..6).is_some_and(is_sound)
}

/// Other objects before the data are smaller.
const MAX_OBJECT: usize = 1 << 20;

/// Damaged files can have any number.
const MAX_OBJECTS: usize = 1000;
const MAX_STREAMS: usize = 256;
const MAX_CHUNKS: usize = 256;

/// How much of each part to look at to find out which tracks there are.
const PROBE: u64 = 1 << 20;

const MS: i64 = 1_000_000;

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    streams: Vec<Stream>,
    /// The numbers of all streams, also those without tracks.
    numbers: Vec<u16>,
    chunks: Vec<Chunk>,
    tracks: Vec<Track>,
    /// For each track.
    states: Vec<State>,
    packets: VecDeque<Packet>,
    selects_all: bool,
    /// Whether everything was taken after the last packet.
    has_ended: bool,
    /// The time in the file that counts as 0, in milliseconds.
    base: i64,
    duration: Option<i64>,
}

struct State {
    /// Index in `streams`, and which version of it.
    stream: usize,
    version: usize,
    layout: Layout,
    contents: Contents,
    is_selected: bool,
    /// Leaves out what comes before this place.
    from: u64,
    wanted: Wanted,
}

/// Which packets to leave out after going to another place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wanted {
    All,
    /// Those from the first key packet on that is not before a time.
    KeyFrom(i64),
    /// Those from the first one on that does not end before a time.
    EndingAfter(i64),
}

enum Contents {
    Video(Box<Video>),
    Sound(Group),
    /// Frames of AC-3 can start anywhere.
    Ac3(Box<Framer>),
    Whole,
}

impl Contents {
    fn new(track: &Track, layout: Layout) -> Contents {
        match track.codec {
            Codec::Rv10 | Codec::Rv20 | Codec::Rv30 | Codec::Rv40 => {
                Contents::Video(Box::new(Video::new(track.codec, track.config())))
            }
            // Other video of Real has the same packets.
            Codec::Other if track.fourcc.is_some() && track.kind() == TrackKind::Video => {
                Contents::Video(Box::new(Video::new(track.codec, None)))
            }
            Codec::Ac3 => Contents::Ac3(Box::new(Framer::new(Codec::Ac3))),
            _ if layout.rows > 0 => Contents::Sound(Group::new(layout)),
            _ => Contents::Whole,
        }
    }

    fn reset(&mut self) {
        match self {
            Contents::Video(video) => video.reset(),
            Contents::Sound(group) => group.reset(),
            Contents::Ac3(framer) => **framer = Framer::new(Codec::Ac3),
            Contents::Whole => {}
        }
    }

    /// Whether something is not complete.
    fn is_busy(&self) -> bool {
        match self {
            Contents::Video(video) => video.is_busy(),
            Contents::Sound(group) => group.start.is_some(),
            Contents::Ac3(_) | Contents::Whole => false,
        }
    }
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        let start = read(&mut source, 0, OBJECT)?;
        let mut demuxer = Demuxer {
            source,
            streams: Vec::new(),
            numbers: Vec::new(),
            chunks: Vec::new(),
            tracks: Vec::new(),
            states: Vec::new(),
            packets: VecDeque::new(),
            selects_all: true,
            has_ended: false,
            base: 0,
            duration: None,
        };
        if start.starts_with(&FILE) {
            demuxer.read_objects()?;
        } else {
            demuxer.read_sound_header()?;
        }
        demuxer.find_tracks()?;
        if demuxer.tracks.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        demuxer.find_sizes()?;
        demuxer.duration = demuxer.find_duration()?;
        demuxer.reset();
        Ok(demuxer)
    }

    /// Reads the header of a file with only sound.
    fn read_sound_header(&mut self) -> Result<()> {
        // It has some texts, each of up to 255 bytes.
        const HEADER: usize = 4 << 10;
        let data = read(&mut self.source, 0, HEADER)?;
        let header = Version::sound(&data);
        let (version, size) = header.ok_or(Error::Invalid("RealAudio header"))?;
        let layout = version.layout;
        let rate = version.track.audio().map_or(0, |audio| audio.sample_rate);
        let duration = layout.duration(rate);
        if layout.row == 0 {
            return Err(Error::Invalid("RealAudio header"));
        }
        let packets = Packets::Sound {
            size: layout.row,
            group: layout.rows,
            duration: duration.ok_or(Error::Invalid("RealAudio header"))?,
        };
        let end = self.source.length();
        self.chunks.push(Chunk::new(size as u64, end, packets));
        self.streams.push(Stream::single(version));
        self.numbers.push(0);
        Ok(())
    }

    /// Reads the objects before the data, and finds the data.
    fn read_objects(&mut self) -> Result<()> {
        let mut at = 0;
        let mut index = 0;
        let mut data = None;
        let mut data_offset = 0;
        for _ in 0..MAX_OBJECTS {
            let start = read(&mut self.source, at, OBJECT)?;
            let Some(size) = u32_at(&start, 4) else {
                break;
            };
            let kind = &start[..4];
            if kind == b"DATA" {
                data = Some(at);
                break;
            }
            let object = |demuxer: &mut Self| {
                let size = (size as usize).min(MAX_OBJECT);
                read(&mut demuxer.source, at, size)
            };
            match kind {
                b"PROP" => {
                    let object = object(self)?;
                    index = u32_at(&object, 38).unwrap_or(0).into();
                    data_offset = u32_at(&object, 42).unwrap_or(0).into();
                }
                b"MDPR" => {
                    let object = object(self)?;
                    let number = header::u16_at(&object, 10);
                    let has_room = self.numbers.len() < MAX_STREAMS;
                    let is_new = |number: &u16| has_room && !self.numbers.contains(number);
                    if let Some(number) = number.filter(is_new) {
                        self.numbers.push(number);
                        self.streams.extend(Stream::parse(&object));
                    }
                }
                _ => {}
            }
            if (size as usize) < OBJECT {
                break;
            }
            at += u64::from(size);
        }
        // The size of an object can be wrong.
        let start = match data {
            Some(start) => start,
            None => {
                let start = read(&mut self.source, data_offset, OBJECT)?;
                let has_data = start.starts_with(b"DATA").then_some(data_offset);
                has_data.ok_or(Error::Invalid("there is no data"))?
            }
        };
        self.find_chunks(start, index)
    }

    fn find_chunks(&mut self, mut start: u64, index: u64) -> Result<()> {
        let mut starts = Vec::new();
        while starts.len() < MAX_CHUNKS {
            let object = read(&mut self.source, start, DATA_HEADER as usize)?;
            starts.push(start);
            let next = u64::from(u32_at(&object, 14).unwrap_or(0));
            if next <= start || !read(&mut self.source, next, 4)?.starts_with(b"DATA") {
                break;
            }
            start = next;
        }
        let has_index = read(&mut self.source, index, 4)?.starts_with(b"INDX");
        let end = match has_index && index > start {
            true => index,
            false => self.source.length(),
        };
        let ends = starts.iter().skip(1).copied().chain([end]);
        let chunks = starts.iter().zip(ends);
        let chunk = |(start, end)| Chunk::new(start + DATA_HEADER, end, Packets::Usual);
        self.chunks = chunks.map(chunk).collect();
        Ok(())
    }

    /// Finds out which streams are in the data, and when it starts.
    fn find_tracks(&mut self) -> Result<()> {
        const ENOUGH: usize = 512;
        // For each stream, which versions there are.
        let mut found = vec![Vec::new(); self.streams.len()];
        let mut first: Option<i64> = None;
        for index in 0..self.chunks.len() {
            for _ in 0..ENOUGH {
                let Some(header) = self.peek(index)? else {
                    break;
                };
                let chunk = &mut self.chunks[index];
                chunk.advance();
                if header.offset - chunk.start > PROBE {
                    break;
                }
                if !chunk.streams.contains(&header.stream) {
                    chunk.streams.push(header.stream);
                    if let Time::Milliseconds(time) = header.time {
                        first = Some(first.map_or(time.into(), |first| first.min(time.into())));
                    }
                }
                let mut streams = self.streams.iter();
                if let Some(stream) = streams.position(|stream| stream.number == header.stream) {
                    let version = self.streams[stream].version(header.rule);
                    if !found[stream].contains(&version) {
                        found[stream].push(version);
                    }
                }
            }
            self.chunks[index].go_to(0);
        }
        self.base = first.unwrap_or(0);
        for (stream, versions) in found.iter_mut().enumerate() {
            // Files for several bit rates describe some streams that they do not have.
            let is_simple = self.streams[stream].versions.len() == 1 && self.chunks.len() == 1;
            if is_simple && versions.is_empty() {
                versions.push(0);
            }
            versions.sort_unstable();
            for &version in &*versions {
                self.add_track(stream, version);
            }
        }
        Ok(())
    }

    fn add_track(&mut self, stream: usize, version: usize) -> usize {
        let Version { track, layout } = self.streams[stream].versions[version].clone();
        self.states.push(State {
            stream,
            version,
            layout,
            contents: Contents::new(&track, layout),
            is_selected: self.selects_all,
            from: 0,
            wanted: Wanted::All,
        });
        self.tracks.push(track);
        self.tracks.len() - 1
    }

    /// Finds out in which size the pictures of RealVideo 9 are coded.
    fn find_sizes(&mut self) -> Result<()> {
        for index in 0..self.chunks.len() {
            let is_missing = |demuxer: &Self| {
                let chunk = &demuxer.chunks[index];
                demuxer.tracks.iter().any(|track| {
                    let is_there = chunk.streams.contains(&(track.id as u16));
                    let has_size = |video: &crate::VideoInfo| video.pixel_aspect.is_some();
                    is_there && track.codec == Codec::Rv40 && !track.video().is_some_and(has_size)
                })
            };
            while is_missing(self) {
                let start = self.chunks[index].start;
                let is_near = |header: Header| header.offset - start <= PROBE;
                if !self.peek(index)?.is_some_and(is_near) {
                    break;
                }
                self.read_packet(index)?;
                for packet in self.packets.drain(..) {
                    let track = &mut self.tracks[packet.track];
                    let is_rv40 = track.codec == Codec::Rv40 && packet.is_key;
                    let info = track.video.as_mut().filter(|_| is_rv40);
                    let info = info.filter(|info| info.pixel_aspect.is_none());
                    if let Some((info, size)) = info.zip(video::coded_size(&packet.data)) {
                        header::set_size(info, size);
                    }
                }
            }
        }
        Ok(())
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    pub fn select(&mut self, tracks: &[usize]) {
        self.selects_all = false;
        for (index, state) in self.states.iter_mut().enumerate() {
            let is_selected = tracks.contains(&index);
            if is_selected && !state.is_selected {
                state.reset();
            }
            state.is_selected = is_selected;
        }
        let states = &self.states;
        self.packets
            .retain(|packet| states[packet.track].is_selected);
    }

    /// Goes to the start.
    fn reset(&mut self) {
        self.chunks.iter_mut().for_each(|chunk| chunk.go_to(0));
        self.states.iter_mut().for_each(State::reset);
        self.packets.clear();
        self.has_ended = false;
    }

    fn peek(&mut self, chunk: usize) -> Result<Option<Header>> {
        self.chunks[chunk].peek(&mut self.source, &self.numbers)
    }

    /// The time of a packet from the start, in nanoseconds.
    fn time_of(&self, header: &Header) -> i64 {
        match header.time {
            Time::Milliseconds(time) => (i64::from(time) - self.base) * MS,
            Time::Nanoseconds(time) => time,
        }
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() && !self.has_ended {
            match self.next_chunk()? {
                Some(chunk) => self.read_packet(chunk)?,
                None => {
                    self.has_ended = true;
                    (0..self.tracks.len()).for_each(|track| self.finish(track, false));
                }
            }
        }
        Ok(self.packets.pop_front())
    }

    /// Which part of the data goes on first. They are for the same time.
    fn next_chunk(&mut self) -> Result<Option<usize>> {
        let mut best: Option<(i64, usize)> = None;
        for chunk in 0..self.chunks.len() {
            let is_needed = |state: &State| {
                let number = self.streams[state.stream].number;
                state.is_selected && self.chunks[chunk].streams.contains(&number)
            };
            let is_only = self.chunks.len() == 1;
            if !is_only && !self.selects_all && !self.states.iter().any(is_needed) {
                continue;
            }
            if let Some(header) = self.peek(chunk)? {
                let time = self.time_of(&header);
                if best.is_none_or(|(first, _)| time < first) {
                    best = Some((time, chunk));
                }
            }
        }
        Ok(best.map(|(_, chunk)| chunk))
    }

    /// The track that a packet belongs to. It can be new.
    fn track_of(&mut self, header: &Header) -> Option<usize> {
        let mut streams = self.streams.iter();
        let stream = streams.position(|stream| stream.number == header.stream)?;
        let version = self.streams[stream].version(header.rule);
        let is_same = |state: &State| (state.stream, state.version) == (stream, version);
        let track = self.states.iter().position(is_same);
        Some(track.unwrap_or_else(|| self.add_track(stream, version)))
    }

    /// Reads the next packet of a part of the data, and adds what is complete with
    /// it.
    fn read_packet(&mut self, chunk: usize) -> Result<()> {
        let Some(header) = self.peek(chunk)? else {
            return Ok(());
        };
        if self.chunks[chunk].advance() {
            for track in 0..self.tracks.len() {
                let number = self.tracks[track].id as u16;
                if self.chunks[chunk].streams.contains(&number) {
                    self.finish(track, true);
                }
            }
        }
        let Some(track) = self.track_of(&header) else {
            return Ok(());
        };
        let streams = &mut self.chunks[chunk].streams;
        if !streams.contains(&header.stream) {
            streams.push(header.stream);
        }
        let state = &self.states[track];
        if !state.is_selected || header.offset < state.from {
            return Ok(());
        }
        let mut data = read(&mut self.source, header.data, header.size)?;
        let is_cut = data.len() < header.size;
        let time = self.time_of(&header);
        let (mut pictures, mut frames) = (Vec::new(), Vec::new());
        match &mut self.states[track].contents {
            Contents::Video(video) => {
                let time = match header.time {
                    Time::Milliseconds(time) => time.into(),
                    Time::Nanoseconds(_) => 0,
                };
                let times = (time, self.base);
                video.push(&data, times, header.offset, header.is_key, &mut pictures);
            }
            Contents::Sound(group) => {
                let start = Start {
                    offset: header.offset,
                    time,
                };
                group.push(&data, start, header.is_key, &mut frames);
            }
            Contents::Ac3(framer) => {
                framer.start(Mark {
                    // It can be before 0.
                    presentation: Some(time as u64),
                    offset: header.offset,
                    ..Mark::default()
                });
                data.chunks_exact_mut(2).for_each(|pair| pair.swap(0, 1));
                framer.push(&data);
                if is_cut {
                    framer.gap();
                }
                self.take_ac3(track);
            }
            Contents::Whole if data.is_empty() => {}
            Contents::Whole => {
                let is_video = self.tracks[track].kind() == TrackKind::Video;
                let packet = Packet {
                    is_key: header.is_key || !is_video,
                    is_damaged: is_cut,
                    ..packet(track, time, header.offset, data)
                };
                self.add_packet(packet);
            }
        }
        self.add_pictures(track, pictures);
        self.add_frames(track, frames);
        Ok(())
    }

    /// Takes what is not complete. Either nothing more comes, or something is missing.
    fn finish(&mut self, track: usize, is_damaged: bool) {
        let (mut pictures, mut frames) = (Vec::new(), Vec::new());
        match &mut self.states[track].contents {
            Contents::Video(video) => video.end(&mut pictures),
            Contents::Sound(group) => group.end(is_damaged, &mut frames),
            Contents::Ac3(framer) => {
                match is_damaged {
                    true => framer.gap(),
                    false => framer.end(),
                }
                self.take_ac3(track);
            }
            Contents::Whole => {}
        }
        self.add_pictures(track, pictures);
        self.add_frames(track, frames);
    }

    fn add_pictures(&mut self, track: usize, pictures: Vec<Picture>) {
        for picture in pictures {
            let packet = Packet {
                is_key: picture.is_key,
                is_damaged: picture.is_damaged,
                ..packet(track, picture.time, picture.offset, picture.contents())
            };
            self.add_packet(packet);
        }
    }

    fn add_frames(&mut self, track: usize, groups: Vec<Frames>) {
        let layout = self.states[track].layout;
        let rate = self.tracks[track]
            .audio()
            .map_or(0, |audio| audio.sample_rate);
        // The number of samples is only for frames that are known.
        let has_frames = layout.frame > 0 || layout.order == Order::Sizes;
        let rate = if has_frames && layout.samples > 0 {
            rate
        } else {
            0
        };
        for group in groups {
            let Start { offset, time } = group.start;
            for (number, data) in group.frames {
                let place = layout.time_of(number, rate);
                let packet = Packet {
                    duration: layout.time_of(1, rate),
                    is_damaged: group.is_damaged,
                    ..packet(track, time.saturating_add(place.unwrap_or(0)), offset, data)
                };
                self.add_packet(packet);
            }
        }
    }

    fn take_ac3(&mut self, track: usize) {
        while let Contents::Ac3(framer) = &mut self.states[track].contents {
            let Some(frame) = framer.next_frame() else {
                return;
            };
            let time = frame.presentation.map(|time| time as i64);
            let packet = Packet {
                time: time.map(|time| time.saturating_add(frame.delay)),
                duration: frame.duration,
                is_damaged: frame.is_damaged,
                ..packet(track, 0, frame.offset, frame.data)
            };
            self.add_packet(packet);
        }
    }

    fn add_packet(&mut self, packet: Packet) {
        let state = &mut self.states[packet.track];
        if state.is_selected && state.wanted.has(&packet) {
            state.wanted = Wanted::All;
            self.packets.push_back(packet);
        }
    }
}

impl State {
    /// Before reading somewhere else.
    fn reset(&mut self) {
        self.contents.reset();
        self.from = 0;
        self.wanted = Wanted::All;
    }
}

impl Wanted {
    fn has(self, packet: &Packet) -> bool {
        match self {
            Wanted::All => true,
            Wanted::KeyFrom(start) => packet.is_key && packet.time.is_none_or(|time| time >= start),
            Wanted::EndingAfter(start) => packet.time.is_none_or(|time| match packet.duration {
                Some(duration) => time.saturating_add(duration) > start,
                None => time >= start,
            }),
        }
    }
}

fn packet(track: usize, time: i64, offset: u64, data: Vec<u8>) -> Packet {
    Packet {
        track,
        time: Some(time),
        decode_time: None,
        duration: None,
        trim_start: 0,
        trim_end: 0,
        is_key: true,
        is_damaged: false,
        offset,
        data,
    }
}
