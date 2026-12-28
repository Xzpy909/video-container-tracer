//! MPEG program streams, as on DVDs and Video CDs and from DVD recorders
//! (ISO/IEC 11172-1 and 13818-1).
//!
//! These consist of packs with a clock, and packets in them that belong to
//! streams. Usually nothing tells what is in a stream, so this looks at the
//! contents.

mod packs;
mod psp;
mod seek;
mod segments;

use std::collections::VecDeque;

use crate::frames::{Frame, Framer, Mark, PictureClock, set_time, sound_codec, video_codec};
use crate::pes::{PesHeader, nanoseconds};
use crate::ts::{descriptors, tables};
use crate::{Codec, Descriptor, Error, Packet, Program, Result, Track, TrackKind};
use packs::EXTENDED;
pub(crate) use packs::{Item, Kind, PRIVATE_1, Pack, Packets, Packs, detect, packet};
use psp::SteadyClock;
use segments::Segment;

/// How much to read to find the tracks. Some come later than others.
const PROBE: u64 = 4 << 20;

/// How much to read if there is a track without contents.
const MAX_PROBE: u64 = 8 << 20;

/// How much of a stream to look at to find out what it is.
const MAX_UNKNOWN: usize = 1 << 20;
const MAX_UNKNOWN_SOUND: usize = 64 << 10;

/// The captions of both fields, in recordings of TiVo. MPEG does not use these IDs.
pub(crate) const CAPTIONS_1: u8 = 1;
pub(crate) const CAPTIONS_2: u8 = 2;

pub(crate) struct Demuxer<P> {
    packs: P,
    /// Where the next pack or packet is.
    position: u64,
    /// Whether everything was read.
    is_at_end: bool,
    /// The clock of the last pack.
    clock: Option<u64>,
    /// Parts of the file with a clock of their own.
    segments: Vec<Segment>,
    /// Which of them is being read.
    segment: usize,
    /// Whether to look for more of them.
    finds_segments: bool,
    /// Always one.
    programs: Vec<Program>,
    tracks: Vec<Track>,
    /// For each track, which packets to return.
    states: Vec<State>,
    /// Whether tracks that appear later are selected.
    selects_all: bool,
    streams: Vec<Stream>,
    /// What the program stream map says about streams.
    map: Vec<Entry>,
    /// What was read but not returned yet.
    frames: VecDeque<Found>,
    /// Whether the tracks were found, and now it is about their contents.
    is_open: bool,
    duration: Option<i64>,
}

struct Found {
    track: usize,
    segment: usize,
    frame: Frame,
}

struct Entry {
    id: u8,
    track: Track,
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
    At(Key),
}

/// A key packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    /// The packet that it starts in.
    position: u64,
    /// How many other key packets start there before it.
    skipped: usize,
    /// When it is shown, in units of 1/27000000 seconds.
    time: u64,
    /// When it is decoded, in units of 1/90000 seconds.
    decoding: Option<u64>,
}

struct Stream {
    id: u32,
    contents: Contents,
    /// The track, which there is as soon as it has contents.
    track: Option<usize>,
    is_encrypted: bool,
}

enum Contents {
    /// It is not known what is in it. This is what there was so far.
    Unknown {
        parts: Vec<(Mark, Vec<u8>)>,
    },
    Known(Box<Known>),
}

struct Known {
    codec: Codec,
    framer: Framer,
    /// For video that may lack times.
    clock: Option<PictureClock>,
    /// For video of the PSP.
    steady: Option<SteadyClock>,
}

/// What a packet belongs to.
struct Route {
    id: u32,
    /// Bytes before the contents.
    header: usize,
    codec: Option<Codec>,
}

impl Contents {
    fn new(route: &Route) -> Contents {
        match route.codec {
            Some(codec) => Contents::known(codec),
            None => Contents::Unknown { parts: Vec::new() },
        }
    }

    fn known(codec: Codec) -> Contents {
        let has_clock = matches!(codec, Codec::Mpeg1Video | Codec::Mpeg2Video);
        Contents::Known(Box::new(Known {
            codec,
            framer: match codec {
                Codec::Pcm => Framer::dvd_pcm(),
                codec => Framer::new(codec),
            },
            clock: has_clock.then(PictureClock::default),
            steady: None,
        }))
    }

    fn reset(&mut self) {
        match self {
            Contents::Unknown { parts } => parts.clear(),
            Contents::Known(known) => {
                let clock = known.clock.as_ref().map(PictureClock::restarted);
                let steady = known.steady.as_ref().map(SteadyClock::restarted);
                *self = Contents::known(known.codec);
                if let Contents::Known(known) = self {
                    known.clock = clock;
                    known.steady = steady;
                }
            }
        }
    }

    fn add(&mut self, mark: Mark, data: &[u8]) {
        match self {
            Contents::Unknown { parts } => parts.push((mark, data.to_vec())),
            Contents::Known(known) => {
                known.framer.start(mark);
                known.framer.push(data);
                known.framer.finish();
            }
        }
    }

    /// Finds out what it is, if there is enough.
    fn recognize(&mut self, is_video: bool) {
        let Contents::Unknown { parts } = self else {
            return;
        };
        let data: Vec<u8> = parts.iter().flat_map(|(_, data)| data).copied().collect();
        // Not after every packet, because this looks at everything again.
        if parts.len() > 16 && !parts.len().is_power_of_two() {
            return;
        }
        let (codec, usual, limit) = match is_video {
            true => (video_codec(&data), Codec::Mpeg2Video, MAX_UNKNOWN),
            false => (sound_codec(&data), Codec::Mp3, MAX_UNKNOWN_SOUND),
        };
        let usual = (data.len() > limit).then_some(usual);
        if let Some(codec) = codec.or(usual) {
            let parts = std::mem::take(parts);
            *self = Contents::known(codec);
            for (mark, data) in parts {
                self.add(mark, &data);
            }
        }
    }
}

impl<P: Packets> Demuxer<P> {
    pub fn open(packs: P) -> Result<Demuxer<P>> {
        let mut demuxer = Demuxer {
            packs,
            position: 0,
            is_at_end: false,
            clock: None,
            segments: vec![Segment::default()],
            segment: 0,
            finds_segments: false,
            programs: vec![Program {
                number: 1,
                name: None,
                provider: None,
                start_time: None,
            }],
            tracks: Vec::new(),
            states: Vec::new(),
            selects_all: true,
            streams: Vec::new(),
            map: Vec::new(),
            frames: VecDeque::new(),
            is_open: false,
            duration: None,
        };
        demuxer.find_segments()?;
        demuxer.find_tracks()?;
        demuxer.measure_all()?;
        if demuxer.tracks.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        demuxer.sort_tracks();
        demuxer.is_open = true;
        demuxer.finds_segments = true;
        demuxer.go_to(0);
        Ok(demuxer)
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
        self.go_to(0);
        loop {
            let goes_on = self.read_item()?;
            self.frames.clear();
            let is_unknown = |stream: &Stream| stream.track.is_none();
            let is_waiting = self.tracks.is_empty() || self.streams.iter().any(is_unknown);
            let limit = if is_waiting { MAX_PROBE } else { PROBE };
            if !goes_on || self.position > limit {
                break;
            }
        }
        // Encrypted ones have no contents, but they are there.
        for index in 0..self.streams.len() {
            let stream = &self.streams[index];
            if stream.is_encrypted && stream.track.is_none() {
                let codec = match (&stream.contents, stream.id) {
                    (Contents::Known(known), _) => known.codec,
                    (_, 0xe0..=0xef) => Codec::Mpeg2Video,
                    _ => Codec::Mp3,
                };
                self.add_track(index, codec);
            }
        }
        Ok(())
    }

    /// Puts the tracks into the order of their numbers, because the one that comes
    /// first in the file is not special. Video is before sound and subtitles.
    fn sort_tracks(&mut self) {
        let kind = |track: &Track| match track.kind() {
            TrackKind::Video => 0,
            TrackKind::Audio => 1,
            TrackKind::Subtitle => 2,
            TrackKind::Other => 3,
        };
        self.tracks.sort_by_key(|track| (kind(track), track.id));
        for stream in &mut self.streams {
            let mut tracks = self.tracks.iter();
            let index = tracks.position(|track| track.id == stream.id);
            stream.track = stream.track.and(index);
        }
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
        self.frames.retain(|found| states[found.track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.frames.is_empty() {
            if self.is_at_end || !self.read_item()? {
                break;
            }
        }
        let next = self.frames.pop_front();
        Ok(next.map(|found| self.packet(found)))
    }

    fn packet(&mut self, found: Found) -> Packet {
        let Found {
            track,
            segment,
            frame,
        } = found;
        let segment = &mut self.segments[segment];
        // If there was nothing at its start, it starts here.
        segment.start = segment.start.or(frame.presentation);
        let segment = *segment;
        Packet {
            track,
            time: segment.time_of(&frame),
            decode_time: frame.decoding.and_then(|time| segment.time(time)),
            duration: frame.duration,
            trim_start: frame.trim_start,
            trim_end: frame.trim_end,
            is_key: frame.is_key,
            is_damaged: frame.is_damaged,
            offset: self.packs.offset(frame.offset),
            data: frame.data,
        }
    }

    /// Goes to another place in the file, and forgets everything from this one.
    fn go_to(&mut self, position: u64) {
        self.position = position;
        self.is_at_end = false;
        self.clock = None;
        self.segment = self.segment_at(position);
        self.frames.clear();
        let streams = self.streams.iter_mut();
        streams.for_each(|stream| stream.contents.reset());
    }

    /// Reads a pack or packet, and adds what is complete with it to `frames`.
    /// Returns `false` at the end.
    fn read_item(&mut self) -> Result<bool> {
        let Some(mut item) = self.packs.next(&mut self.position)? else {
            self.is_at_end = true;
            self.end_streams();
            return Ok(false);
        };
        let next = self.segments.get(self.segment + 1);
        if next.is_some_and(|next| item.position >= next.position) {
            self.end_streams();
            self.segment = self.segment_at(item.position);
            self.clock = None;
        }
        if item.is_after_gap {
            self.add_gap();
        }
        if let Some(pack) = item.pack {
            if self.read_pack(item.position, item.end, pack)? {
                // Something else was read, so its contents are gone.
                self.position = item.position;
                let Some(again) = self.packs.next(&mut self.position)? else {
                    return Ok(true);
                };
                item = again;
            }
        }
        match item.kind {
            Kind::Map(range) => self.read_map(range),
            Kind::Packet(id, header, range) => {
                self.read_packet(item.position, id, &header, range);
            }
            Kind::Other => {}
        }
        if item.is_cut {
            // It is not known where in it something is missing.
            for found in &mut self.frames {
                found.frame.is_damaged |= found.frame.offset == item.position;
            }
            self.add_gap();
        }
        Ok(true)
    }

    /// Notes that something is missing here.
    fn add_gap(&mut self) {
        for index in 0..self.streams.len() {
            if let Contents::Known(known) = &mut self.streams[index].contents {
                known.framer.gap();
            }
            self.take_frames(index, false);
        }
    }

    /// Takes the last contents of all streams.
    fn end_streams(&mut self) {
        for index in 0..self.streams.len() {
            if let Contents::Known(known) = &mut self.streams[index].contents {
                known.framer.end();
            }
            self.take_frames(index, true);
        }
    }

    /// Looks for a new start of the clock. Returns whether that had to read
    /// something else.
    fn read_pack(&mut self, position: u64, end: u64, pack: Pack) -> Result<bool> {
        let is_jump = |last| segments::is_jump::<P>(last, pack.clock);
        if !self.clock.is_some_and(is_jump) {
            self.clock = Some(pack.clock);
            return Ok(false);
        }
        // Otherwise only this one is wrong.
        if self.is_confirmed(pack.clock, end)? {
            self.clock = Some(pack.clock);
            if self.finds_segments {
                self.end_streams();
                self.add_segment(position)?;
                self.clock = Some(pack.clock);
            }
        }
        Ok(true)
    }

    /// Reads the program stream map, which few files have.
    fn read_map(&mut self, range: std::ops::Range<usize>) {
        let contents = self.packs.contents(range);
        let part = |data: &[u8], at: usize| -> Option<Vec<u8>> {
            let size = u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]);
            Some(data.get(at + 2..at + 2 + usize::from(size))?.to_vec())
        };
        let entries = part(contents, 2).and_then(|info| part(contents, 4 + info.len()));
        let mut entries = &entries.unwrap_or_default()[..];
        let mut map = Vec::new();
        while let (Some(&[kind, id]), Some(data)) = (entries.first_chunk(), part(entries, 2)) {
            entries = &entries[4 + data.len()..];
            let entry = tables::StreamEntry {
                kind,
                pid: id.into(),
                descriptors: tables::descriptors(&data),
            };
            let track = descriptors::track(&entry, 1, false);
            map.push(Entry { id, track });
        }
        if !map.is_empty() {
            self.map = map;
        }
    }

    /// Tells what a packet belongs to.
    fn route(&self, id: u8, header: &PesHeader, data: &[u8]) -> Option<Route> {
        let in_map = || {
            let mut map = self.map.iter();
            let codec = map.find(|entry| entry.id == id)?.track.codec;
            (codec != Codec::Other).then_some(codec)
        };
        let route = |number: Option<u8>, header: usize, codec: Option<Codec>| {
            let id = u32::from(id);
            Some(Route {
                id: number.map_or(id, |number| id << 8 | u32::from(number)),
                header,
                codec,
            })
        };
        if P::IS_PLAIN {
            return match id {
                0xc0..=0xef => route(None, 0, None),
                PRIVATE_1 => route(None, 0, Some(Codec::Ac3)),
                CAPTIONS_1 | CAPTIONS_2 => route(None, 0, Some(Codec::Cea608)),
                _ => None,
            };
        }
        if self.packs.is_psp() && id == PRIVATE_1 {
            // After the number of the track, there is one more byte and where the next
            // frame starts.
            let &number = data.first()?;
            let codec = match number {
                0..=0x0f => Codec::Atrac3Plus,
                _ => Codec::Other,
            };
            return route(Some(number), 4, Some(codec));
        }
        match id {
            0xc0..=0xef => route(None, 0, in_map()),
            EXTENDED => match header.extension? {
                number @ 0x55..=0x5f => route(Some(number), 0, Some(Codec::Vc1)),
                _ => None,
            },
            PRIVATE_1 => {
                // Without the numbers of a DVD there is only one track.
                let is_single = |stream: &Stream| stream.id == u32::from(PRIVATE_1);
                if let Some(codec) = in_map() {
                    return route(None, 0, Some(codec));
                }
                if data.starts_with(&[0x0b, 0x77]) || self.streams.iter().any(is_single) {
                    return route(None, 0, Some(Codec::Ac3));
                }
                let &number = data.first()?;
                let number_and = |header, codec| route(Some(number), header, Some(codec));
                match number {
                    // Version 1 of DVB subtitles, and the start of a segment.
                    0x20 if matches!(data, [_, 0, 0x0f, 0x10..=0x14 | 0x80, ..]) => {
                        route(None, 0, Some(Codec::DvbSubtitle)).map(|route| Route {
                            id: u32::from(PRIVATE_1) << 8 | 0xff,
                            ..route
                        })
                    }
                    0..=3 => number_and(1, Codec::CvdSubtitle),
                    0x10..=0x1f => route(Some(0x10), 0, Some(Codec::Teletext)),
                    0x20..=0x3f => number_and(1, Codec::DvdSubtitle),
                    // The number of the track comes after this.
                    0x70 => {
                        let number = *data.get(1)?;
                        let id = number.checked_add(0x70).filter(|&id| id < 0x80)?;
                        route(Some(id), 2, Some(Codec::SvcdSubtitle))
                    }
                    0x80..=0x87 => number_and(4, Codec::Ac3),
                    0x88..=0x8f | 0x98..=0x9f => number_and(4, Codec::Dts),
                    // The sound needs a part of the header.
                    0xa0..=0xa7 => number_and(2, Codec::Pcm),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn read_packet(
        &mut self,
        position: u64,
        id: u8,
        header: &PesHeader,
        range: std::ops::Range<usize>,
    ) {
        let data = self.packs.contents(range.clone());
        let Some(route) = self.route(id, header, data) else {
            return;
        };
        let mut streams = self.streams.iter();
        let index = streams.position(|stream| stream.id == route.id);
        let index = index.unwrap_or_else(|| {
            self.streams.push(Stream {
                id: route.id,
                contents: Contents::new(&route),
                track: None,
                is_encrypted: false,
            });
            self.streams.len() - 1
        });
        let stream = &mut self.streams[index];
        let is_selected = |track: usize| self.states[track].is_selected;
        if !stream.track.is_none_or(is_selected) {
            stream.contents.reset();
            return;
        }
        if header.is_scrambled {
            if !self.is_open {
                stream.is_encrypted = true;
                let mut tracks = self.tracks.iter_mut();
                if let Some(track) = tracks.find(|track| track.id == route.id) {
                    track.is_encrypted = true;
                }
            }
            if let Contents::Known(known) = &mut stream.contents {
                known.framer.gap();
            }
            self.take_frames(index, false);
            return;
        }
        let mark = Mark {
            presentation: header.presentation,
            decoding: header.decoding,
            offset: position,
            ..Mark::default()
        };
        let data = self.packs.contents(range);
        stream
            .contents
            .add(mark, data.get(route.header..).unwrap_or(&[]));
        stream.contents.recognize(id >= 0xe0);
        self.take_frames(index, false);
    }

    fn add_track(&mut self, stream: usize, codec: Codec) -> usize {
        let Stream {
            id, is_encrypted, ..
        } = self.streams[stream];
        let mut map = self.map.iter();
        let mapped = map.find(|entry| u32::from(entry.id) == id);
        let track = match mapped {
            Some(entry) => entry.track.clone(),
            None => {
                let entry = tables::StreamEntry {
                    kind: 0,
                    pid: 0,
                    descriptors: Vec::<Descriptor>::new(),
                };
                descriptors::track(&entry, 1, false)
            }
        };
        self.tracks.push(Track {
            id,
            codec,
            is_encrypted,
            ..track
        });
        self.states.push(State {
            is_selected: self.selects_all,
            start: Start::Now,
        });
        self.streams[stream].track = Some(self.tracks.len() - 1);
        self.tracks.len() - 1
    }

    /// Moves what is complete in a stream to `frames`. At the end, that is
    /// everything.
    fn take_frames(&mut self, index: usize, is_end: bool) {
        let stream = &mut self.streams[index];
        let Contents::Known(known) = &mut stream.contents else {
            return;
        };
        let Known {
            codec,
            framer,
            clock,
            steady,
        } = &mut **known;
        let codec = *codec;
        if self.packs.is_psp() && codec == Codec::H264 && steady.is_none() {
            *steady = Some(SteadyClock::default());
        }
        let needs_time = P::HAS_ROUGH_CLOCK && codec.kind() == TrackKind::Audio;
        let mut frames = Vec::new();
        let state = stream.track.map(|track| self.states[track]);
        let mut start = state.map_or(Start::Now, |state| state.start);
        while let Some(mut frame) = framer.next_frame() {
            if let Some(steady) = steady {
                steady.complete(&mut frame);
            }
            match &mut start {
                Start::Now => {}
                // The rest of a PES packet comes before the next time.
                Start::AtKey if needs_time && frame.presentation.is_none() => continue,
                Start::AtKey if frame.is_key => {}
                Start::At(key) if frame.is_key && frame.offset >= key.position => {
                    if frame.offset == key.position && key.skipped > 0 {
                        key.skipped -= 1;
                        continue;
                    }
                    if frame.offset == key.position && frame.presentation.is_none() {
                        set_time(&mut frame, key.time);
                        frame.decoding = key.decoding;
                        if let Some(steady) = steady {
                            steady.complete(&mut frame);
                        }
                    }
                }
                Start::AtKey | Start::At(_) => continue,
            }
            start = Start::Now;
            match clock {
                Some(clock) => clock.push(frame, &mut frames),
                None => frames.push(frame),
            }
        }
        if let Some(clock) = clock.as_mut().filter(|_| is_end) {
            clock.end(&mut frames);
        }
        let video = framer.video().cloned();
        let audio = framer.audio().cloned();
        let track = match self.streams[index].track {
            Some(track) => track,
            None if frames.is_empty() => return,
            None => self.add_track(index, codec),
        };
        self.states[track].start = start;
        if self.states[track].is_selected {
            let segment = self.segment;
            self.frames.extend(frames.into_iter().map(|frame| Found {
                track,
                segment,
                frame,
            }));
        }
        let track = &mut self.tracks[track];
        track.video = track.video.take().or(video);
        track.audio = track.audio.take().or(audio);
    }
}

impl Segment {
    /// A time from the start of the file.
    fn time(&self, time: u64) -> Option<i64> {
        Some(nanoseconds(time, self.start?).saturating_add(self.offset))
    }

    fn time_of(&self, frame: &Frame) -> Option<i64> {
        Some(self.time(frame.presentation?)?.saturating_add(frame.delay))
    }
}
