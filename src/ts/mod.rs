//! MPEG transport streams (ISO/IEC 13818-1).
//!
//! These consist of small packets, each with a number (PID) that tells what it
//! belongs to. The packets with the same number carry tables that tell what is
//! in the stream, or the contents of a track.

pub(crate) mod descriptors;
pub(crate) mod layout;
mod seek;
pub(crate) mod tables;

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Seek};

use crate::frames::{Frame, Framer, Mark};
use crate::pes::{self, Parsed, nanoseconds};
use crate::source::Source;
use crate::{Codec, Error, Format, Packet, Program, Result, Track, TrackKind};
use layout::{Layout, PACKET};
use tables::{ProgramMap, Sections, Service};

/// How much to read to find the tracks, and to find the end.
const PROBE: u64 = 8 << 20;

/// PIDs of the tables that say which programs there are, and their names.
const PROGRAMS: u16 = 0;
const SERVICES: u16 = 0x11;

/// How many packets of each track to look at for the time of the start.
const FIRST_TIMES: usize = 32;

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    layout: Layout,
    /// Where the next packet is.
    position: u64,
    /// Whether everything was read.
    is_at_end: bool,
    programs: Vec<Program>,
    /// The only program of which there is anything, if the file tells.
    recorded: Option<u16>,
    /// Names of programs, also of others than those in the file.
    services: Vec<Service>,
    tracks: Vec<Track>,
    /// For each track, which packets to return.
    states: Vec<State>,
    /// Whether tracks that appear later are selected.
    selects_all: bool,
    /// For each PID, what it is for.
    pids: Vec<Pid>,
    streams: Vec<Stream>,
    sections: BTreeMap<u16, Table>,
    /// What was read but not returned yet, with the track.
    frames: VecDeque<(usize, Frame)>,
    /// Whether the tracks were found, and now it is about their contents.
    is_open: bool,
    duration: Option<i64>,
}

#[derive(Clone, Copy)]
struct State {
    is_selected: bool,
    start: Start,
}

/// Where the packets of a track start after seeking.
#[derive(Clone, Copy)]
enum Start {
    /// They have started already.
    Now,
    AtKey,
    /// At the key packet at this place in the file.
    At(u64),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pid {
    Unknown,
    Table,
    /// Index in `streams`.
    Stream(usize),
}

#[derive(Default)]
struct Table {
    sections: Sections,
    /// The last one that was used, because they are repeated all the time.
    last: Vec<u8>,
    counter: Option<u8>,
}

/// What comes with one PID.
struct Stream {
    /// Index of the track, and what divides it. A stream of TrueHD can also
    /// contain AC-3.
    parts: Vec<(usize, Framer)>,
    /// `continuity_counter` of the last packet.
    counter: Option<u8>,
    pes: Pes,
}

/// Where in a PES packet a stream is.
enum Pes {
    /// Before the next one.
    Waiting,
    /// In its header.
    Header {
        data: Vec<u8>,
        is_random_access: bool,
        offset: u64,
    },
    /// In its contents, with the index of what they are for.
    Contents { left: Option<usize>, part: usize },
}

impl Stream {
    fn new(track: usize, codec: Codec) -> Stream {
        Stream {
            parts: vec![(track, Framer::new(codec))],
            counter: None,
            pes: Pes::Waiting,
        }
    }
}

/// The part of a packet around its contents.
struct Header {
    pid: u16,
    is_start: bool,
    is_scrambled: bool,
    counter: u8,
    /// Whether the counter may jump.
    is_discontinuous: bool,
    is_random_access: bool,
}

/// Reads the header. Returns `None` for a packet without contents.
fn split(packet: &[u8; PACKET]) -> Option<(Header, &[u8])> {
    let has_error = packet[1] & 0x80 != 0;
    let has_contents = packet[3] & 0x10 != 0;
    let mut start = 4;
    let mut flags = 0;
    if packet[3] & 0x20 != 0 {
        start = 5 + usize::from(packet[4]);
        if packet[4] > 0 {
            flags = packet[5];
        }
    }
    let contents = packet.get(start..)?;
    if has_error || !has_contents {
        return None;
    }
    let header = Header {
        pid: u16::from_be_bytes([packet[1] & 0x1f, packet[2]]),
        is_start: packet[1] & 0x40 != 0,
        is_scrambled: packet[3] & 0xc0 != 0,
        counter: packet[3] & 15,
        is_discontinuous: flags & 0x80 != 0,
        is_random_access: flags & 0x40 != 0,
    };
    Some((header, contents))
}

/// Topfield's recorders put a header before the stream. The list of programs still has
/// all those of the channel, but only one is recorded, and the header has its number.
fn topfield_program<R: Read + Seek>(source: &mut Source<R>) -> Result<Option<u16>> {
    let mut header = [0; 20];
    let count = source.read_at(0, &mut header)?;
    let is_topfield = count == header.len() && header.starts_with(b"TFrc");
    Ok(is_topfield.then(|| u16::from_be_bytes([header[18], header[19]])))
}

pub(crate) fn is_sound_or_video(track: &Track) -> bool {
    matches!(track.kind(), TrackKind::Video | TrackKind::Audio)
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        let layout = Layout::find(&mut source)?;
        let recorded = topfield_program(&mut source)?;
        let mut demuxer = Demuxer {
            source,
            layout,
            position: layout.first,
            is_at_end: false,
            programs: Vec::new(),
            recorded,
            services: Vec::new(),
            tracks: Vec::new(),
            states: Vec::new(),
            selects_all: true,
            pids: vec![Pid::Unknown; 1 << 13],
            streams: Vec::new(),
            sections: BTreeMap::new(),
            frames: VecDeque::new(),
            is_open: false,
            duration: None,
        };
        demuxer.add_table(PROGRAMS);
        demuxer.add_table(SERVICES);
        demuxer.find_tracks()?;
        demuxer.is_open = true;
        if demuxer.tracks.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        demuxer.duration = demuxer.find_duration()?;
        demuxer.go_to(layout.first);
        Ok(demuxer)
    }

    pub fn format(&self) -> Format {
        self.layout.format()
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

    /// Says that everything is encrypted, also what does not look like it.
    pub fn mark_encrypted(&mut self) {
        let tracks = self.tracks.iter_mut();
        tracks.for_each(|track| track.is_encrypted = true);
    }

    /// Reads the start of the file, until every track has shown what it is.
    fn find_tracks(&mut self) -> Result<()> {
        // Pictures are not in the order in which they are shown, so the first
        // ones do not have the earliest time.
        const PICTURES: usize = 8;
        let mut times: Vec<Vec<u64>> = Vec::new();
        let mut counts: Vec<usize> = Vec::new();
        loop {
            let goes_on = self.read_packet()?;
            times.resize(self.tracks.len(), Vec::new());
            counts.resize(self.tracks.len(), 0);
            for (track, frame) in self.frames.drain(..) {
                counts[track] += 1;
                let times = &mut times[track];
                times.extend(frame.presentation.filter(|_| times.len() < FIRST_TIMES));
            }
            let is_ready = |(track, &count): (&Track, &usize)| match track.kind() {
                _ if track.is_encrypted => true,
                TrackKind::Video => count >= PICTURES,
                TrackKind::Audio => count > 0,
                _ => true,
            };
            let has_map = |program: &Program| {
                let mut tracks = self.tracks.iter();
                tracks.any(|track| track.program == program.number)
            };
            let is_complete = !self.tracks.is_empty()
                && self.programs.iter().all(has_map)
                && self.tracks.iter().zip(&counts).all(is_ready);
            let is_enough = self.position.saturating_sub(self.layout.first) > PROBE;
            if !goes_on || is_complete || is_enough {
                break;
            }
        }
        for program in &mut self.programs {
            let all = || {
                let all = self.tracks.iter().zip(&times);
                all.filter(|(track, _)| track.program == program.number)
            };
            let of_main = all().filter(|(track, _)| is_sound_or_video(track));
            let mut times: Vec<u64> = of_main.flat_map(|(_, times)| times).copied().collect();
            if times.is_empty() {
                times = all().flat_map(|(_, times)| times).copied().collect();
            }
            // After an interruption they can be from another time.
            const NEAR: i64 = 10_000_000_000;
            if let Some(&first) = times.first() {
                let near = times
                    .into_iter()
                    .filter(|&time| nanoseconds(time, first) > -NEAR);
                program.start_time = near.min_by_key(|&time| nanoseconds(time, first));
            }
        }
        Ok(())
    }

    pub fn select(&mut self, tracks: &[usize]) {
        self.selects_all = false;
        for (index, state) in self.states.iter_mut().enumerate() {
            let is_selected = tracks.contains(&index);
            if is_selected && !state.is_selected {
                state.start = Start::Now;
            }
            state.is_selected = is_selected;
        }
        let states = &self.states;
        self.frames.retain(|&(track, _)| states[track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.frames.is_empty() {
            if self.is_at_end || !self.read_packet()? {
                break;
            }
        }
        let next = self.frames.pop_front();
        Ok(next.map(|(track, frame)| self.packet(track, frame)))
    }

    fn packet(&mut self, track: usize, frame: Frame) -> Packet {
        let number = self.tracks[track].program;
        let program = self.programs.iter_mut().find(|p| p.number == number);
        let start = program.and_then(|program| {
            // If there was nothing at the start of the file, it starts here.
            program.start_time = program.start_time.or(frame.presentation);
            program.start_time
        });
        let time_of = |time: Option<u64>| Some(nanoseconds(time?, start?));
        Packet {
            track,
            time: time_of(frame.presentation).map(|time| time.saturating_add(frame.delay)),
            decode_time: time_of(frame.decoding),
            duration: frame.duration,
            trim_start: frame.trim_start,
            trim_end: frame.trim_end,
            is_key: frame.is_key,
            is_damaged: frame.is_damaged,
            offset: frame.offset,
            data: frame.data,
        }
    }

    /// Goes to another place in the file, and forgets everything from this one.
    fn go_to(&mut self, position: u64) {
        self.position = position;
        self.is_at_end = false;
        self.frames.clear();
        for stream in &mut self.streams {
            for (track, framer) in &mut stream.parts {
                *framer = Framer::new(self.tracks[*track].codec);
            }
            stream.counter = None;
            stream.pes = Pes::Waiting;
        }
        for table in self.sections.values_mut() {
            table.sections.reset();
            table.counter = None;
        }
    }

    /// Reads a packet, and adds what is complete with it to `frames`. Returns
    /// `false` at the end.
    fn read_packet(&mut self) -> Result<bool> {
        let mut packet = [0; PACKET];
        let mut position = self.position;
        if !self
            .layout
            .read(&mut self.source, &mut position, &mut packet)?
        {
            self.is_at_end = true;
            for index in 0..self.streams.len() {
                let stream = &mut self.streams[index];
                stream.parts.iter_mut().for_each(|(_, framer)| framer.end());
                self.take_frames(index);
            }
            return Ok(false);
        }
        self.position = position + self.layout.stride as u64;
        let Some((header, contents)) = split(&packet) else {
            return Ok(true);
        };
        match self.pids[usize::from(header.pid)] {
            Pid::Table => self.read_table(&header, contents),
            Pid::Stream(index) => {
                self.read_stream(index, &header, contents, self.layout.offset(position));
            }
            Pid::Unknown => {
                // Without a list of programs, their maps can still be found.
                let is_map = || {
                    let start = 1 + usize::from(*contents.first()?);
                    let section = contents.get(start..start + 2)?;
                    Some(section[0] == 2 && section[1] & 0xf0 == 0xb0)
                };
                let has_list = !self.sections[&PROGRAMS].last.is_empty();
                if !has_list && header.is_start && is_map() == Some(true) {
                    self.add_table(header.pid);
                    self.read_table(&header, contents);
                }
            }
        }
        Ok(true)
    }

    fn add_table(&mut self, pid: u16) {
        self.pids[usize::from(pid)] = Pid::Table;
        self.sections.entry(pid).or_default();
    }

    fn read_table(&mut self, header: &Header, contents: &[u8]) {
        let Some(table) = self.sections.get_mut(&header.pid) else {
            return;
        };
        let expected = table.counter.map(|counter| (counter + 1) & 15);
        if table.counter == Some(header.counter) || header.is_scrambled {
            return;
        }
        if expected.is_some_and(|expected| expected != header.counter) {
            table.sections.reset();
        }
        table.counter = Some(header.counter);
        let last = &table.last;
        let mut found = Vec::new();
        table.sections.push(contents, header.is_start, |section| {
            if section != last {
                found.push(section.to_vec());
            }
        });
        for section in found {
            let is_used = match header.pid {
                PROGRAMS => self.use_programs(&section),
                SERVICES => self.use_services(&section),
                _ => self.use_map(&section),
            };
            if let Some(table) = self.sections.get_mut(&header.pid).filter(|_| is_used) {
                table.last = section;
            }
        }
    }

    fn use_programs(&mut self, section: &[u8]) -> bool {
        let Some(programs) = tables::programs(section) else {
            return false;
        };
        let is_recorded = |number: u16| self.recorded == Some(number);
        let has_recorded = programs.iter().any(|&(number, _)| is_recorded(number));
        for (number, pid) in programs {
            if has_recorded && self.recorded != Some(number) {
                continue;
            }
            self.add_program(number);
            if self.pids[usize::from(pid)] == Pid::Unknown {
                self.add_table(pid);
            }
        }
        true
    }

    fn add_program(&mut self, number: u16) {
        if self.programs.iter().all(|program| program.number != number) {
            self.programs.push(Program {
                number,
                name: None,
                provider: None,
                start_time: None,
            });
            self.name_programs();
        }
    }

    fn use_services(&mut self, section: &[u8]) -> bool {
        let Some(services) = tables::services(section) else {
            return false;
        };
        for service in services {
            self.services.retain(|other| other.number != service.number);
            self.services.push(service);
        }
        self.name_programs();
        true
    }

    fn name_programs(&mut self) {
        for program in &mut self.programs {
            let mut services = self.services.iter();
            if let Some(service) = services.find(|service| service.number == program.number) {
                program.name = service.name.clone();
                program.provider = service.provider.clone();
            }
        }
    }

    fn use_map(&mut self, section: &[u8]) -> bool {
        let Some(map) = ProgramMap::parse(section) else {
            return false;
        };
        self.add_program(map.number);
        let is_bluray = self.layout.format() == Format::M2ts
            || descriptors::registration(&map.descriptors) == Some(*b"HDMV");
        for entry in &map.streams {
            let track = descriptors::track(entry, map.number, is_bluray);
            let pid = usize::from(entry.pid);
            let current = match self.pids[pid] {
                Pid::Table => continue,
                Pid::Stream(index) => Some(self.streams[index].parts[0].0),
                Pid::Unknown => None,
            };
            let is_same = |other: &Track| {
                (other.id, other.program, other.codec) == (track.id, track.program, track.codec)
            };
            let known = self.tracks.iter().position(is_same);
            if let Some(known) = known {
                // Such as the language, for the next broadcast.
                let old = &mut self.tracks[known];
                *old = Track {
                    config: track.config.or(old.config.take()),
                    video: old.video.take(),
                    audio: old.audio.take(),
                    is_encrypted: old.is_encrypted,
                    ..track
                };
                if current == Some(known) {
                    continue;
                }
                self.set_stream(pid, known);
                continue;
            }
            // Programs can share tracks.
            let is_shared = current.is_some_and(|current| {
                let other = &self.tracks[current];
                other.program != track.program && other.codec == track.codec
            });
            if !is_shared {
                let index = self.add_track(track);
                self.set_stream(pid, index);
            }
        }
        true
    }

    fn add_track(&mut self, track: Track) -> usize {
        self.tracks.push(track);
        self.states.push(State {
            is_selected: self.selects_all,
            start: Start::Now,
        });
        self.tracks.len() - 1
    }

    /// Uses a PID for a track from now on.
    fn set_stream(&mut self, pid: usize, track: usize) {
        let stream = Stream::new(track, self.tracks[track].codec);
        match self.pids[pid] {
            Pid::Stream(index) => {
                let old = &mut self.streams[index];
                old.parts.iter_mut().for_each(|(_, framer)| framer.end());
                self.take_frames(index);
                self.streams[index] = stream;
            }
            _ => {
                self.pids[pid] = Pid::Stream(self.streams.len());
                self.streams.push(stream);
            }
        }
    }

    fn read_stream(&mut self, index: usize, header: &Header, contents: &[u8], offset: u64) {
        let stream = &mut self.streams[index];
        let mut parts = stream.parts.iter();
        if !parts.any(|&(track, _)| self.states[track].is_selected) {
            if stream.counter.is_some() {
                *stream = Stream::new(stream.parts[0].0, self.tracks[stream.parts[0].0].codec);
            }
            return;
        }
        // A packet can be sent twice.
        if stream.counter == Some(header.counter) && !header.is_discontinuous {
            return;
        }
        let expected = stream.counter.map(|counter| (counter + 1) & 15);
        let is_missing = expected.is_some_and(|expected| expected != header.counter);
        stream.counter = Some(header.counter);
        if is_missing || header.is_scrambled {
            for (_, framer) in &mut stream.parts {
                match header.is_discontinuous {
                    // Something else starts here.
                    true => framer.end(),
                    false => framer.gap(),
                }
            }
            if header.is_discontinuous || matches!(stream.pes, Pes::Header { .. }) {
                stream.pes = Pes::Waiting;
            }
        }
        if header.is_scrambled {
            for &(track, _) in &stream.parts {
                self.tracks[track].is_encrypted |= !self.is_open;
            }
            self.take_frames(index);
            return;
        }
        if header.is_start {
            if let Pes::Contents { part, .. } = stream.pes {
                stream.parts[part].1.finish();
            }
            stream.pes = Pes::Header {
                data: Vec::new(),
                is_random_access: header.is_random_access,
                offset,
            };
        }
        self.read_pes(index, contents);
        self.take_frames(index);
    }

    fn read_pes(&mut self, index: usize, contents: &[u8]) {
        let stream = &mut self.streams[index];
        let mut contents = contents;
        let header;
        if let Pes::Header {
            data,
            is_random_access,
            offset,
        } = &mut stream.pes
        {
            data.extend(contents);
            let (found, size) = match pes::parse(data) {
                Parsed::Header(header, size) => (header, size),
                Parsed::Incomplete => return,
                Parsed::Invalid => {
                    stream.pes = Pes::Waiting;
                    return;
                }
            };
            let mark = Mark {
                presentation: found.presentation,
                decoding: found.decoding,
                is_random_access: *is_random_access,
                offset: *offset,
                ..Mark::default()
            };
            header = std::mem::take(data);
            contents = &header[size..];
            let part = self.part_for(index, found.extension);
            let stream = &mut self.streams[index];
            stream.parts[part].1.start(mark);
            stream.pes = Pes::Contents {
                left: found.size,
                part,
            };
        }
        let stream = &mut self.streams[index];
        if let Pes::Contents { left, part } = &mut stream.pes {
            let framer = &mut stream.parts[*part].1;
            let size = left.unwrap_or(usize::MAX).min(contents.len());
            framer.push(&contents[..size]);
            if let Some(left) = left {
                *left -= size;
                if *left == 0 {
                    framer.finish();
                    stream.pes = Pes::Waiting;
                }
            }
        }
    }

    /// Which part of a stream a PES packet is for. The AC-3 in TrueHD becomes a
    /// track when it is there for the first time.
    fn part_for(&mut self, index: usize, extension: Option<u8>) -> usize {
        const CORE: u8 = 0x76;
        let track = self.streams[index].parts[0].0;
        if self.tracks[track].codec != Codec::TrueHd || extension != Some(CORE) {
            return 0;
        }
        if self.streams[index].parts.len() == 1 {
            let core = Track {
                codec: Codec::Ac3,
                audio: None,
                ..self.tracks[track].clone()
            };
            let is_core = |other: &Track| {
                (other.id, other.program, other.codec) == (core.id, core.program, Codec::Ac3)
            };
            let known = self.tracks.iter().position(is_core);
            let track = known.unwrap_or_else(|| self.add_track(core));
            let framer = Framer::new(Codec::Ac3);
            self.streams[index].parts.push((track, framer));
        }
        1
    }

    /// Moves what is complete in a stream to `frames`.
    fn take_frames(&mut self, index: usize) {
        for (track, framer) in &mut self.streams[index].parts {
            let state = &mut self.states[*track];
            let is_video = self.tracks[*track].kind() == TrackKind::Video;
            while let Some(frame) = framer.next_frame() {
                let has_started = match state.start {
                    Start::Now => true,
                    Start::AtKey => frame.is_key || !is_video,
                    Start::At(offset) => frame.is_key && frame.offset >= offset,
                };
                if has_started && state.is_selected {
                    state.start = Start::Now;
                    self.frames.push_back((*track, frame));
                }
            }
            let track = &mut self.tracks[*track];
            if track.video.is_none() {
                track.video = framer.video().cloned();
            }
            if track.audio.is_none() {
                track.audio = framer.audio().cloned();
            }
        }
    }
}
