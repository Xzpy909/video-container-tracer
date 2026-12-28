//! Recordings of Windows Media Center: WTV, and DVR-MS before it.
//!
//! The containers have little in common, but both store the streams of a broadcast in
//! parts, and say in the same way what they are and when they start.

mod dvr_ms;
mod files;
mod media_type;
mod seek;
mod teletext;
mod wtv;

use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Seek};

use crate::asf::header::{RECORDED, u64_at};
use crate::frames::{Frame, Framer, Mark, PictureClock, video_codec};
use crate::source::Source;
use crate::ts::{descriptors, is_sound_or_video, tables};
use crate::{
    AudioInfo, Codec, Descriptor, Error, Format, Packet, Result, Track, TrackKind, VideoInfo,
};
use dvr_ms::DvrMs;
use media_type::{MediaType, Reading};
use wtv::Wtv;

/// How much to read for finding out what the tracks are.
const PROBE: u64 = 8 << 20;

/// Encrypted data can look like a frame of sound by chance, but not like this many.
const SOUND_IF_PROTECTED: usize = 8;

/// Tells these formats from others.
pub(crate) fn detect(start: &[u8]) -> Option<Format> {
    if start.starts_with(&files::WTV) {
        return Some(Format::Wtv);
    }
    let mut windows = start.windows(RECORDED.len());
    let is_dvr_ms = crate::asf::detect(start) && windows.any(|window| window == RECORDED);
    is_dvr_ms.then_some(Format::DvrMs)
}

/// When a part of a stream starts and ends, in units of 100 nanoseconds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Times {
    start: Option<u64>,
    end: Option<u64>,
    /// What this is, for captions.
    flags: u32,
}

impl Times {
    fn parse(data: &[u8], flags: Option<u32>) -> Times {
        // Larger ones, and negative ones, are not times.
        const MAX: u64 = 1 << 56;
        let time = |at| u64_at(data, at).filter(|&time| time < MAX);
        Times {
            start: time(8),
            end: time(16),
            flags: flags.unwrap_or(0),
        }
    }

    fn duration(&self) -> Option<i64> {
        // Some programs only store that the end is one unit later.
        const MIN: u64 = 10;
        let duration = self.end?.checked_sub(self.start?)?;
        (duration > MIN).then_some(duration as i64 * 100)
    }
}

/// A part of a stream. If it has no time, it continues the one before.
#[derive(Debug)]
struct Chunk {
    stream: u32,
    position: u64,
    times: Times,
    /// Whether something is missing at the end.
    is_cut: bool,
    data: Vec<u8>,
}

/// What comes next in a file.
#[derive(Debug)]
enum Event {
    /// A stream starts here, or changes.
    Stream {
        stream: u32,
        position: u64,
        kind: MediaType,
    },
    Detail(u32, Detail),
    Data(Chunk),
    /// Something is missing.
    Gap,
}

/// What a file says about a stream apart from its type.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Detail {
    Language([u8; 3]),
    /// Who the sound is for, with the numbers of `ISO_639_language_descriptor`.
    SoundPurpose(u8),
    Descriptor(u8, Vec<u8>),
    Scrambled(bool),
    Protected,
}

enum Container<R> {
    Wtv(Wtv<R>),
    DvrMs(DvrMs<R>),
}

impl<R: Read + Seek> Container<R> {
    fn next_event(&mut self) -> Result<Option<Event>> {
        match self {
            Container::Wtv(wtv) => wtv.next_event(),
            Container::DvrMs(dvr_ms) => dvr_ms.next_event(),
        }
    }

    fn go_to(&mut self, position: u64) {
        match self {
            Container::Wtv(wtv) => wtv.go_to(position),
            Container::DvrMs(dvr_ms) => dvr_ms.go_to(position),
        }
    }

    fn position(&self) -> u64 {
        match self {
            Container::Wtv(wtv) => wtv.position,
            Container::DvrMs(dvr_ms) => dvr_ms.position(),
        }
    }

    fn start(&self) -> u64 {
        match self {
            Container::Wtv(_) => 0,
            Container::DvrMs(dvr_ms) => dvr_ms.start(),
        }
    }

    fn end(&self) -> u64 {
        match self {
            Container::Wtv(wtv) => wtv.end(),
            Container::DvrMs(dvr_ms) => dvr_ms.end(),
        }
    }

    /// Where a position is in the file.
    fn place(&self, position: u64) -> u64 {
        match self {
            Container::Wtv(wtv) => wtv.place(position),
            Container::DvrMs(_) => position,
        }
    }

    fn is_protected(&self) -> bool {
        match self {
            Container::Wtv(wtv) => wtv.is_protected,
            Container::DvrMs(dvr_ms) => dvr_ms.is_protected,
        }
    }
}

pub(crate) struct Demuxer<R> {
    container: Container<R>,
    tracks: Vec<Track>,
    /// For each track.
    states: Vec<State>,
    streams: Vec<Stream>,
    /// Which one of `streams` has a number at the current position.
    current: BTreeMap<u32, usize>,
    /// What was said about streams.
    details: BTreeMap<u32, Vec<Detail>>,
    found: VecDeque<Found>,
    /// Whether everything after the last part was taken.
    is_at_end: bool,
    /// The times of encrypted sound and video from the last start of reading on: the
    /// first and the last one.
    encrypted: Option<(i64, i64)>,
    /// Whether everything is encrypted.
    is_protected: bool,
    is_open: bool,
    selects_all: bool,
    /// What counts as 0, in nanoseconds.
    base: i64,
    duration: Option<i64>,
}

/// A frame, and when it starts in the time of the file.
struct Found {
    track: usize,
    frame: Frame,
    time: Option<i64>,
}

#[derive(Debug, Clone, Copy)]
struct State {
    is_selected: bool,
    start: Start,
}

/// Which packets to leave out after going to another place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Now,
    AtKey,
    At(Key),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Key {
    position: u64,
    /// How many others start in the same place before it.
    skipped: u32,
    /// In nanoseconds, in the time of the file.
    time: i64,
}

struct Stream {
    id: u32,
    /// Where the file says what it is.
    position: u64,
    contents: Contents,
    track: usize,
    /// For captions, those of the other kind.
    second: Option<usize>,
    /// Whether what is known about the pictures or the sound is from themselves.
    has_info: bool,
    is_encrypted: bool,
}

enum Contents {
    /// The codec has to be found in the contents first.
    Unknown {
        is_video: bool,
        /// What the file says.
        declared: Codec,
        parts: Vec<(Mark, Vec<u8>)>,
        size: usize,
    },
    Known(Box<Known>),
    /// Each part is a packet.
    Whole,
    /// DVB subtitles, and what there is of the next one.
    Subtitle(Option<Frame>),
    Teletext,
    Captions,
}

struct Known {
    codec: Codec,
    framer: Framer,
    clock: Option<PictureClock>,
}

impl Contents {
    fn new(track: &Track, reading: Reading) -> Contents {
        match reading {
            // What the file says is often only what the first channel had.
            Reading::Frames => Contents::Unknown {
                is_video: track.kind() == TrackKind::Video,
                declared: track.codec,
                parts: Vec::new(),
                size: 0,
            },
            Reading::Whole => Contents::Whole,
            Reading::DvbSubtitle => Contents::Subtitle(None),
            Reading::Teletext => Contents::Teletext,
            Reading::Captions => Contents::Captions,
        }
    }

    fn known(codec: Codec) -> Contents {
        let has_clock = matches!(codec, Codec::Mpeg1Video | Codec::Mpeg2Video);
        Contents::Known(Box::new(Known {
            codec,
            framer: Framer::new(codec),
            clock: has_clock.then(PictureClock::default),
        }))
    }

    /// Forgets what is not complete.
    fn reset(&mut self) {
        match self {
            Contents::Unknown { parts, size, .. } => {
                parts.clear();
                *size = 0;
            }
            Contents::Known(known) => {
                let clock = known.clock.as_ref().map(PictureClock::restarted);
                known.framer = Framer::new(known.codec);
                known.clock = clock;
            }
            Contents::Subtitle(subtitle) => *subtitle = None,
            Contents::Whole | Contents::Teletext | Contents::Captions => {}
        }
    }

    /// Finds out what it is, if there is enough.
    fn recognize(&mut self, is_end: bool) {
        // The start of a broadcast can have a long time without a sequence header.
        const MAX_VIDEO: usize = 4 << 20;
        const MAX_SOUND: usize = 128 << 10;
        /// So much of what the file says would show itself.
        const ENOUGH: usize = 16 << 10;
        const OTHERS: [Codec; 4] = [Codec::Mp3, Codec::Ac3, Codec::Aac, Codec::AacLatm];
        let Contents::Unknown {
            is_video,
            declared,
            parts,
            size,
        } = self
        else {
            return;
        };
        // Not after every part, because this looks at everything again.
        let is_time = parts.len() <= 16 || parts.len().is_power_of_two();
        let is_last = is_end || *size > if *is_video { MAX_VIDEO } else { MAX_SOUND };
        if parts.is_empty() || !(is_time || is_last) {
            return;
        }
        let data: Vec<u8> = parts.iter().flat_map(|(_, data)| data).copied().collect();
        let has_frame = |&codec: &Codec| {
            let mut framer = Framer::new(codec);
            framer.start(Mark::default());
            framer.push(&data);
            if is_end {
                framer.end();
            }
            framer.next_frame().is_some()
        };
        let declared = Some(*declared).filter(|&codec| codec != Codec::Other);
        let codec = if *is_video {
            let usual = declared.unwrap_or(Codec::Mpeg2Video);
            video_codec(&data).or(is_last.then_some(usual))
        } else {
            let others = OTHERS.into_iter().filter(|_| is_last || *size > ENOUGH);
            let found = declared.into_iter().chain(others).find(has_frame);
            found.or(declared.filter(|_| is_last))
        };
        let parts = match codec {
            Some(_) => std::mem::take(parts),
            None if is_last => {
                *self = Contents::Whole;
                return;
            }
            None => return,
        };
        *self = codec.map_or(Contents::Whole, Contents::known);
        if let Contents::Known(known) = self {
            for (mark, data) in parts {
                known.framer.start(mark);
                known.framer.push(&data);
            }
        }
    }
}

/// Whether all segments of DVB subtitles are there.
fn is_whole_subtitle(data: &[u8]) -> bool {
    // After an identifier and the number of the stream.
    let mut rest = data.get(2..).unwrap_or(&[]);
    while let [0x0f, _, _, _, high, low, after @ ..] = rest {
        let size = usize::from(u16::from_be_bytes([*high, *low]));
        rest = after.get(size..).unwrap_or(&[]);
    }
    rest.first() == Some(&0xff)
}

/// Changes a time to the units of `PictureClock`, without losing anything.
fn to_clock(frame: &mut Frame) {
    if let Some(time) = frame.presentation {
        let ticks = time * 9 / 1000;
        frame.presentation = Some(ticks);
        frame.delay += time as i64 * 100 - of_clock(ticks);
    }
}

/// Units of 1/90000 seconds in nanoseconds.
fn of_clock(ticks: u64) -> i64 {
    (u128::from(ticks) * 100_000 / 9) as i64
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(source: Source<R>, format: Format) -> Result<Demuxer<R>> {
        let container = match format {
            Format::Wtv => Container::Wtv(Wtv::open(source)?),
            _ => Container::DvrMs(DvrMs::open(source)?),
        };
        let mut demuxer = Demuxer {
            container,
            tracks: Vec::new(),
            states: Vec::new(),
            streams: Vec::new(),
            current: BTreeMap::new(),
            details: BTreeMap::new(),
            found: VecDeque::new(),
            is_at_end: false,
            encrypted: None,
            is_protected: false,
            is_open: false,
            selects_all: true,
            base: 0,
            duration: None,
        };
        demuxer.find_tracks()?;
        if demuxer.tracks.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        demuxer.is_open = true;
        demuxer.duration = demuxer.find_duration()?;
        demuxer.go_to(demuxer.container.start());
        Ok(demuxer)
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    /// Reads the start of the file, until each track has shown what it is.
    fn find_tracks(&mut self) -> Result<()> {
        /// So many pictures of video, because the first ones may not be the first to
        /// be shown.
        const PICTURES: usize = 8;
        let mut counts = Vec::new();
        let mut times = Vec::new();
        loop {
            let goes_on = self.read_event()?;
            counts.resize(self.tracks.len(), 0);
            for found in self.found.drain(..) {
                counts[found.track] += 1;
                if is_sound_or_video(&self.tracks[found.track]) {
                    times.extend(found.time);
                }
            }
            let has_enough = self.tracks.iter().zip(&counts).all(|(track, &count)| {
                let needed = match track.kind() {
                    TrackKind::Video => PICTURES,
                    TrackKind::Audio if self.container.is_protected() => SOUND_IF_PROTECTED,
                    TrackKind::Audio => 1,
                    _ => 0,
                };
                track.is_encrypted || count >= needed
            });
            let is_empty = times.is_empty() && self.encrypted.is_none();
            let read = self.container.position() - self.container.start();
            if !goes_on || read > PROBE || (has_enough && !is_empty) {
                break;
            }
        }
        counts.resize(self.tracks.len(), 0);
        if self.container.is_protected() && !self.is_readable(&counts) {
            self.is_protected = true;
            self.tracks
                .iter_mut()
                .for_each(|track| track.is_encrypted = true);
            self.go_to(self.container.start());
            while self.encrypted.is_none() && self.read_event()? {}
            times.clear();
        }
        // Something much earlier is from before a jump of the clock.
        const NEAR: i64 = 10_000_000_000;
        let first = times.first().copied();
        let near = times.iter().filter(|&&time| Some(time + NEAR) >= first);
        let base = near.min().copied();
        self.base = base.or(self.encrypted.map(|(first, _)| first)).unwrap_or(0);
        Ok(())
    }

    /// Whether there is something to see or hear. Some recordings say that they are
    /// protected, but are not encrypted. `counts` is how many frames of each track
    /// there are.
    fn is_readable(&self, counts: &[usize]) -> bool {
        let has_video = self
            .tracks
            .iter()
            .any(|track| track.kind() == TrackKind::Video);
        let mut streams = self.streams.iter();
        streams.any(|stream| match self.tracks[stream.track].kind() {
            TrackKind::Video => stream.has_info,
            TrackKind::Audio => !has_video && counts[stream.track] >= SOUND_IF_PROTECTED,
            _ => false,
        })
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
        self.found.retain(|found| states[found.track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.found.is_empty() {
            if self.is_at_end || !self.read_event()? {
                break;
            }
        }
        let next = self.found.pop_front();
        Ok(next.map(|Found { track, frame, time }| Packet {
            track,
            time: time.map(|time| time - self.base),
            decode_time: None,
            duration: frame.duration,
            trim_start: frame.trim_start,
            trim_end: frame.trim_end,
            is_key: frame.is_key,
            is_damaged: frame.is_damaged,
            offset: self.container.place(frame.offset),
            data: frame.data,
        }))
    }

    /// Goes to another place in the file, and forgets everything from this one.
    fn go_to(&mut self, position: u64) {
        self.container.go_to(position);
        self.is_at_end = false;
        self.encrypted = None;
        self.found.clear();
        for stream in &mut self.streams {
            stream.contents.reset();
            stream.is_encrypted = self.tracks[stream.track].is_encrypted;
        }
        // What the streams are here, as far as this is known.
        let mut order: Vec<usize> = (0..self.streams.len()).collect();
        order.sort_by_key(|&index| self.streams[index].position);
        self.current.clear();
        for index in order {
            let stream = &self.streams[index];
            if stream.position <= position || !self.current.contains_key(&stream.id) {
                self.current.insert(stream.id, index);
            }
        }
    }

    /// Reads the next part of the file, and adds what is complete with it to `found`.
    /// Returns `false` at the end.
    fn read_event(&mut self) -> Result<bool> {
        let Some(event) = self.container.next_event()? else {
            self.is_at_end = true;
            for index in 0..self.streams.len() {
                self.end_stream(index);
            }
            return Ok(false);
        };
        match event {
            Event::Stream {
                stream,
                position,
                kind,
            } => self.set_stream(stream, position, &kind),
            Event::Detail(stream, detail) => self.add_detail(stream, detail),
            Event::Data(chunk) => self.add_chunk(chunk),
            Event::Gap => {
                for index in 0..self.streams.len() {
                    self.add_gap(index);
                }
            }
        }
        Ok(true)
    }

    fn set_stream(&mut self, id: u32, position: u64, kind: &MediaType) {
        let (track, reading) = kind.track(id);
        if let Some(&index) = self.current.get(&id) {
            let now = &self.streams[index];
            let old = &self.tracks[now.track];
            // The rest are details, such as the size of the pictures.
            if (old.label, &old.config) == (track.label, &track.config) {
                return;
            }
            self.end_stream(index);
            let is_same = |stream: &Stream| stream.id == id && stream.position == position;
            if let Some(index) = self.streams.iter().position(is_same) {
                self.current.insert(id, index);
                return;
            }
        }
        let contents = Contents::new(&track, reading);
        let is_encrypted = self.is_protected;
        let index = self.streams.len();
        self.streams.push(Stream {
            id,
            position,
            contents,
            track: self.tracks.len(),
            second: None,
            has_info: false,
            is_encrypted,
        });
        self.current.insert(id, index);
        self.add_track(Track {
            is_encrypted,
            ..track
        });
        for detail in self.details.get(&id).cloned().unwrap_or_default() {
            self.apply(index, &detail);
        }
    }

    fn add_track(&mut self, track: Track) {
        self.tracks.push(track);
        self.states.push(State {
            is_selected: self.selects_all,
            start: Start::Now,
        });
    }

    fn add_detail(&mut self, id: u32, detail: Detail) {
        if let Some(&index) = self.current.get(&id) {
            self.apply(index, &detail);
        }
        let details = self.details.entry(id).or_default();
        if !details.contains(&detail) {
            // Only the last one of these counts.
            if matches!(detail, Detail::Scrambled(_)) {
                details.retain(|detail| !matches!(detail, Detail::Scrambled(_)));
            }
            details.push(detail);
        }
    }

    fn apply(&mut self, index: usize, detail: &Detail) {
        let stream = &mut self.streams[index];
        let track = &mut self.tracks[stream.track];
        match detail {
            Detail::Language(code) => {
                // Short for a narrative, which describes the pictures.
                if code == b"nar" {
                    track.is_for_visual_impaired = true;
                } else {
                    track.language = descriptors::language(code).or(track.language.take());
                }
            }
            Detail::SoundPurpose(purpose) => {
                track.is_for_hearing_impaired |= *purpose == 2;
                track.is_for_visual_impaired |= *purpose == 3;
            }
            Detail::Descriptor(tag, data) => {
                let descriptor = Descriptor {
                    tag: *tag,
                    data: data.clone(),
                };
                if track.descriptors.contains(&descriptor) {
                    return;
                }
                track.descriptors.push(descriptor);
                let entry = tables::StreamEntry {
                    kind: 0,
                    pid: 0,
                    descriptors: track.descriptors.clone(),
                };
                let told = descriptors::track(&entry, 0, false);
                track.language = track.language.take().or(told.language);
                track.is_for_hearing_impaired |= told.is_for_hearing_impaired;
                track.is_for_visual_impaired |= told.is_for_visual_impaired;
                track.subtitle_pages = told.subtitle_pages;
            }
            Detail::Scrambled(false) => stream.is_encrypted = track.is_encrypted,
            Detail::Scrambled(true) | Detail::Protected => {
                stream.is_encrypted = true;
                track.is_encrypted |= !self.is_open;
            }
        }
    }

    fn add_chunk(&mut self, chunk: Chunk) {
        let Some(&index) = self.current.get(&chunk.stream) else {
            return;
        };
        let stream = &mut self.streams[index];
        if stream.is_encrypted {
            if let Some(time) = chunk.times.start {
                if is_sound_or_video(&self.tracks[stream.track]) {
                    let time = time as i64 * 100;
                    let (first, last) = self.encrypted.unwrap_or((time, time));
                    self.encrypted = Some((first.min(time), last.max(time)));
                }
            }
            self.add_gap(index);
            return;
        }
        let is_selected = |track: usize| self.states[track].is_selected;
        if !is_selected(stream.track) && !stream.second.is_some_and(is_selected) {
            stream.contents.reset();
            return;
        }
        let is_cut = chunk.is_cut;
        let mark = Mark {
            presentation: chunk.times.start,
            offset: chunk.position,
            ..Mark::default()
        };
        match &mut stream.contents {
            Contents::Unknown { parts, size, .. } => {
                *size += chunk.data.len();
                parts.push((mark, chunk.data));
                self.recognize(index, false);
                self.take_frames(index, false);
            }
            Contents::Known(known) => {
                known.framer.start(mark);
                known.framer.push(&chunk.data);
                self.take_frames(index, false);
            }
            Contents::Subtitle(_) => self.add_subtitle(index, chunk),
            Contents::Whole => {
                let track = stream.track;
                self.add_whole(track, chunk);
            }
            Contents::Teletext => {
                let track = stream.track;
                let data = match chunk.data.first() {
                    // As in the packets of a broadcast.
                    Some(0x10..=0x1f) if chunk.data.len() % 46 == 1 => Some(chunk.data),
                    _ => teletext::to_units(&chunk.data),
                };
                if let Some(data) = data {
                    self.add_whole(track, Chunk { data, ..chunk });
                }
            }
            Contents::Captions => {
                const CEA_708: u32 = 0x100;
                let mut track = stream.track;
                if chunk.times.flags & CEA_708 != 0 {
                    let is_new = stream.second.is_none();
                    let second = *stream.second.get_or_insert(self.tracks.len());
                    if is_new {
                        let codec = Codec::Cea708;
                        let first = self.tracks[track].clone();
                        self.add_track(Track { codec, ..first });
                    }
                    track = second;
                }
                self.add_whole(track, chunk);
            }
        }
        if is_cut {
            self.add_gap(index);
        }
    }

    /// Adds a part that is a packet.
    fn add_whole(&mut self, track: usize, chunk: Chunk) {
        self.push(
            track,
            Frame {
                presentation: chunk.times.start,
                duration: chunk.times.duration(),
                is_key: true,
                is_damaged: chunk.is_cut,
                offset: chunk.position,
                data: chunk.data,
                ..Frame::default()
            },
        );
    }

    /// Adds a frame, if it is wanted.
    fn push(&mut self, track: usize, frame: Frame) {
        let state = &mut self.states[track];
        if let Start::At(key) = &mut state.start {
            if frame.offset < key.position {
                return;
            }
            if frame.offset == key.position && key.skipped > 0 {
                key.skipped -= 1;
                return;
            }
        }
        state.start = Start::Now;
        if state.is_selected {
            let time = frame.presentation.map(|time| time as i64 * 100);
            let time = time.map(|time| time.saturating_add(frame.delay));
            self.found.push_back(Found { track, frame, time });
        }
    }

    /// Adds a part of DVB subtitles.
    fn add_subtitle(&mut self, index: usize, chunk: Chunk) {
        const MAX: usize = 1 << 20;
        let is_new = chunk.times.start.is_some() || chunk.data.starts_with(&[0x20, 0, 0x0f]);
        if is_new {
            self.end_subtitle(index);
        }
        let Contents::Subtitle(subtitle) = &mut self.streams[index].contents else {
            return;
        };
        if is_new {
            *subtitle = Some(Frame {
                presentation: chunk.times.start,
                duration: chunk.times.duration(),
                is_key: true,
                offset: chunk.position,
                ..Frame::default()
            });
        }
        let Some(frame) = subtitle else {
            return;
        };
        frame.data.extend(chunk.data);
        if is_whole_subtitle(&frame.data) || frame.data.len() > MAX {
            self.end_subtitle(index);
        }
    }

    fn end_subtitle(&mut self, index: usize) {
        let stream = &mut self.streams[index];
        let Contents::Subtitle(subtitle) = &mut stream.contents else {
            return;
        };
        if let Some(mut frame) = subtitle.take() {
            frame.is_damaged = !is_whole_subtitle(&frame.data);
            let track = stream.track;
            self.push(track, frame);
        }
    }

    /// Finds out what a stream is.
    fn recognize(&mut self, index: usize, is_end: bool) {
        let stream = &mut self.streams[index];
        stream.contents.recognize(is_end);
        if let Contents::Known(known) = &stream.contents {
            self.tracks[stream.track].codec = known.codec;
        }
    }

    /// Notes that something is missing here.
    fn add_gap(&mut self, index: usize) {
        self.recognize_rest(index);
        if let Contents::Known(known) = &mut self.streams[index].contents {
            known.framer.gap();
        }
        self.take_frames(index, false);
        self.end_subtitle(index);
    }

    /// Takes the last contents of a stream.
    fn end_stream(&mut self, index: usize) {
        self.recognize(index, true);
        if let Contents::Known(known) = &mut self.streams[index].contents {
            known.framer.end();
        }
        self.take_frames(index, true);
        self.end_subtitle(index);
    }

    /// Before a gap, what is not known yet has to start again.
    fn recognize_rest(&mut self, index: usize) {
        self.recognize(index, false);
        if let Contents::Unknown { .. } = &self.streams[index].contents {
            self.streams[index].contents.reset();
        }
    }

    /// Moves what is complete in a stream to `found`. At the end, that is everything.
    fn take_frames(&mut self, index: usize, is_end: bool) {
        let stream = &mut self.streams[index];
        let track = stream.track;
        let Contents::Known(known) = &mut stream.contents else {
            return;
        };
        let Known { framer, clock, .. } = &mut **known;
        let mut frames = Vec::new();
        let state = &mut self.states[track];
        while let Some(mut frame) = framer.next_frame() {
            match &mut state.start {
                Start::Now => {}
                Start::AtKey if frame.is_key => {}
                Start::At(key) if frame.is_key && frame.offset >= key.position => {
                    if frame.offset == key.position && key.skipped > 0 {
                        key.skipped -= 1;
                        continue;
                    }
                    if frame.offset == key.position && frame.presentation.is_none() {
                        frame.presentation = Some(key.time as u64 / 100);
                        frame.delay = key.time % 100;
                    }
                }
                Start::AtKey | Start::At(_) => continue,
            }
            state.start = Start::Now;
            match clock {
                Some(clock) => {
                    to_clock(&mut frame);
                    clock.push(frame, &mut frames);
                }
                None => frames.push(frame),
            }
        }
        if let Some(clock) = clock.as_mut().filter(|_| is_end) {
            clock.end(&mut frames);
        }
        let has_clock = clock.is_some();
        if !stream.has_info {
            let (video, audio): (Option<VideoInfo>, Option<AudioInfo>) =
                (framer.video().cloned(), framer.audio().cloned());
            stream.has_info = video.is_some() || audio.is_some();
            let track = &mut self.tracks[track];
            track.video = video.or(track.video.take());
            track.audio = audio.or(track.audio.take());
        }
        if self.states[track].is_selected {
            self.found.extend(frames.into_iter().map(|frame| {
                let time = frame.presentation.map(|time| match has_clock {
                    true => of_clock(time),
                    false => time as i64 * 100,
                });
                let time = time.map(|time| time.saturating_add(frame.delay));
                Found { track, frame, time }
            }));
        }
    }
}
