//! GXF and LXF, the formats of servers for television stations.
//!
//! They have little in common in their details, but both consist of packets with a
//! picture or some sound, each with its time, and work without an index.

mod chunks;
mod gxf;
mod lxf;
mod seek;

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::avi::{self, video::Video};
use crate::dv;
use crate::frames::{Framer, video_codec};
use crate::source::Source;
use crate::{
    AudioInfo, Codec, Error, Format, Packet, PcmFormat, Result, Track, TrackKind, VideoInfo,
};
use chunks::{Chunk, Chunks, Item, Layout};
use gxf::{Media, Timing};

/// How much to read for finding the tracks.
const PROBE: u64 = 32 << 20;

pub(crate) struct Demuxer<R> {
    chunks: Chunks<R>,
    tracks: Vec<Track>,
    /// For each track.
    states: Vec<State>,
    packets: VecDeque<Packet>,
    clock: Clock,
    /// Where the first packet with media is.
    first: u64,
    selects_all: bool,
    duration: Option<i64>,
}

/// The units of time in the file.
#[derive(Debug, Clone, Copy)]
struct Clock {
    /// How many units there are in how many seconds.
    rate: (u32, u32),
    /// How many a picture lasts.
    picture: u32,
    /// What counts as 0.
    start: i64,
}

impl Clock {
    /// Converts a part of the units to nanoseconds.
    fn duration(&self, units: i64) -> i64 {
        scaled(units, self.rate.1, self.rate.0)
    }

    fn time(&self, units: i64) -> i64 {
        self.duration(units.saturating_sub(self.start))
    }
}

/// So many times `scale / rate` seconds, in nanoseconds.
pub(crate) fn scaled(units: i64, scale: u32, rate: u32) -> i64 {
    let rate = i128::from(rate);
    let time = i128::from(units) * i128::from(scale) * 1_000_000_000;
    let time = (time + rate / 2).div_euclid(rate);
    time.clamp(i64::MIN.into(), i64::MAX.into()) as i64
}

struct State {
    /// The number of the track in the file.
    stream: u8,
    contents: Contents,
    is_selected: bool,
    start: Start,
}

enum Contents {
    Video {
        video: Video,
        /// The time of the first picture.
        first: i64,
    },
    Sound {
        /// How many samples after the start of the file the first packet starts, with
        /// those that are not part of the recording.
        first: i64,
    },
    Other,
}

/// Which packets to leave out after going to another place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Now,
    /// Those before a place in the file, and up to the next key.
    AtKey(u64),
    /// Those that end before a time.
    After(i64),
}

/// A track in the list of GXF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Listed {
    kind: u8,
    stream: u8,
    timing: Timing,
}

/// Tells these formats from others.
pub(crate) fn detect(start: &[u8]) -> Option<Format> {
    if start.starts_with(lxf::SYNC) {
        return Some(Format::Lxf);
    }
    gxf::parse(start, 0).map(|_| Format::Gxf)
}

/// Describes a track, whose first contents may be known.
fn describe(layout: Layout, stream: u8, kind: u8, data: &[u8], channels: u32) -> Track {
    let mut track = Track {
        id: stream.into(),
        stream_type: kind,
        ..Track::default()
    };
    let sound = |bits, channels| {
        let pcm = PcmFormat {
            bits,
            is_float: false,
            is_signed: true,
            is_big_endian: false,
        };
        Some(AudioInfo {
            channels,
            sample_rate: gxf::RATE,
            pcm: Some(pcm),
        })
    };
    let codec = match (layout, Media::new(kind)) {
        (Layout::Gxf, Media::Sound(bytes)) => {
            track.audio = sound(bytes * 8, 1);
            Codec::Pcm
        }
        (Layout::Gxf, Media::Other(kind)) => {
            track.other_kind = Some(kind);
            Codec::Other
        }
        (Layout::Gxf, Media::Video(codec)) => codec,
        (Layout::Lxf, _) if stream == lxf::SOUND => {
            track.stream_type = 0;
            if kind == 0 {
                track.other_kind = Some(TrackKind::Audio);
                Codec::Other
            } else {
                track.audio = sound(u32::from(kind).next_multiple_of(8), channels);
                Codec::Pcm
            }
        }
        (Layout::Lxf, _) => lxf::codec(kind),
    };
    track.codec = codec;
    if track.codec.kind() == TrackKind::Audio || track.other_kind.is_some() {
        return track;
    }
    if codec == Codec::Other {
        track.codec = video_codec(data).unwrap_or(codec);
    }
    // Real servers write fields of Motion JPEG without the headers of JPEG, and with
    // their own instead.
    if codec == Codec::Mjpeg && !data.is_empty() && !data.starts_with(&[0xff, 0xd8]) {
        track.codec = Codec::Other;
    }
    if track.codec == Codec::Other {
        track.other_kind = Some(TrackKind::Video);
    }
    track
}

/// What the first picture says about its size, and how many there are in how many
/// seconds.
fn look(codec: Codec, data: &[u8]) -> (Option<VideoInfo>, Option<(u32, u32)>) {
    if codec == Codec::Dv {
        let system = dv::System::find(data, None);
        let info = system.map(|system| system.info(data));
        return (info, system.map(|system| system.rate()));
    }
    if !matches!(
        codec,
        Codec::Mpeg1Video | Codec::Mpeg2Video | Codec::H264 | Codec::Hevc
    ) {
        return (None, None);
    }
    let mut framer = Framer::new(codec);
    framer.push(data);
    framer.end();
    let display = framer.next_frame().and_then(|frame| frame.display);
    let duration = display.map_or(0, |display| display.duration);
    let rate = (duration > 0).then_some((27_000_000, duration));
    (framer.video().cloned(), rate)
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(source: Source<R>, format: Format) -> Result<Demuxer<R>> {
        let layout = match format {
            Format::Lxf => Layout::Lxf,
            _ => Layout::Gxf,
        };
        let mut demuxer = Demuxer {
            chunks: Chunks::new(source, layout),
            tracks: Vec::new(),
            states: Vec::new(),
            packets: VecDeque::new(),
            clock: Clock {
                rate: (1, 1),
                picture: 1,
                start: 0,
            },
            first: 0,
            selects_all: true,
            duration: None,
        };
        let (listed, found) = demuxer.probe()?;
        let Some(first) = found.first() else {
            return Err(Error::Invalid("there are no tracks"));
        };
        demuxer.first = first.offset;
        // The ones in the list keep its order.
        let mut order: Vec<(u8, u8)> = listed.iter().map(|one| (one.stream, one.kind)).collect();
        order.extend(found.iter().map(|chunk| (chunk.stream, chunk.kind)));
        if layout == Layout::Lxf {
            order.sort();
        }
        let mut rate = None;
        for (stream, kind) in order {
            if demuxer.states.iter().any(|state| state.stream == stream) {
                continue;
            }
            let chunk = found.iter().find(|chunk| chunk.stream == stream);
            let seen = demuxer.add_track(stream, kind, chunk)?;
            rate = rate.or(seen);
        }
        let has_fields = lxf::has_fields(&demuxer.chunks.read(first.offset, 16)?);
        demuxer.clock = demuxer.find_clock(&listed, &found, rate, has_fields);
        for chunk in &found {
            demuxer.set_first(chunk);
        }
        demuxer.duration = demuxer.find_duration()?;
        demuxer.chunks.go_to(demuxer.first);
        Ok(demuxer)
    }

    /// Reads from the start on. Returns the list of tracks, and the first packet of
    /// each track.
    fn probe(&mut self) -> Result<(Vec<Listed>, Vec<Chunk>)> {
        /// No list is larger.
        const LIST: usize = 128 << 10;
        let mut listed: Vec<Listed> = Vec::new();
        let mut found: Vec<Chunk> = Vec::new();
        while self.chunks.position() < PROBE {
            let start = self.chunks.position();
            let Some(item) = self.chunks.next_item()? else {
                break;
            };
            if item.has_list && listed.is_empty() {
                let size = (item.end - start).min(LIST as u64) as usize;
                listed = gxf::list(&self.chunks.read(start + 16, size.saturating_sub(16))?);
            }
            if let Some(chunk) = item.chunk {
                if found.iter().all(|other| other.stream != chunk.stream) {
                    found.push(chunk);
                }
            }
            let has = |stream| found.iter().any(|chunk| chunk.stream == stream);
            let is_complete = match self.chunks.layout {
                Layout::Gxf => !listed.is_empty() && listed.iter().all(|one| has(one.stream)),
                Layout::Lxf => has(lxf::VIDEO) && has(lxf::SOUND),
            };
            if is_complete {
                break;
            }
        }
        Ok((listed, found))
    }

    /// Adds a track with its first packet, if that was found. Returns the frame rate if
    /// the contents tell.
    fn add_track(
        &mut self,
        stream: u8,
        kind: u8,
        chunk: Option<&Chunk>,
    ) -> Result<Option<(u32, u32)>> {
        let mut data = Vec::new();
        let mut channels = 0;
        if let Some(chunk) = chunk {
            const ENOUGH: usize = 256 << 10;
            data = self.chunks.read(chunk.data, chunk.size.min(ENOUGH))?;
            if let Some((first, last)) = chunk.samples {
                let bits = u64::from(chunk.kind) * u64::from(last - first);
                channels = (chunk.size as u64 * 8).checked_div(bits).unwrap_or(0) as u32;
            }
        }
        let mut track = describe(self.chunks.layout, stream, kind, &data, channels);
        let (info, rate) = look(track.codec, &data);
        track.video = info;
        let contents = match track.kind() {
            TrackKind::Video => Contents::Video {
                video: Video::new(track.codec, None),
                first: self.clock.start,
            },
            TrackKind::Audio if track.codec == Codec::Pcm => Contents::Sound { first: 0 },
            _ => Contents::Other,
        };
        self.tracks.push(track);
        self.states.push(State {
            stream,
            contents,
            is_selected: self.selects_all,
            start: Start::Now,
        });
        if let Some(chunk) = chunk {
            self.set_first(chunk);
        }
        Ok(rate)
    }

    /// Remembers where a track starts.
    fn set_first(&mut self, chunk: &Chunk) {
        let clock = self.clock;
        let states = self.states.iter_mut();
        let Some(state) = states
            .into_iter()
            .find(|state| state.stream == chunk.stream)
        else {
            return;
        };
        match &mut state.contents {
            Contents::Video { first, .. } => *first = chunk.time,
            Contents::Sound { first } => {
                let before = chunk.samples.map_or(0, |samples| samples.0);
                *first = samples_at(&clock, chunk.time) - i64::from(before);
            }
            Contents::Other => {}
        }
    }

    /// Finds out how long the units of time are. The rate is that of the video, if it
    /// tells.
    fn find_clock(
        &self,
        listed: &[Listed],
        found: &[Chunk],
        seen: Option<(u32, u32)>,
        has_fields: bool,
    ) -> Clock {
        let start = found.iter().map(|chunk| chunk.time).min().unwrap_or(0);
        let picture = found.iter().find(|chunk| chunk.stream == lxf::VIDEO);
        let picture = picture.map_or(0, |chunk| chunk.units);
        let mut clock = Clock {
            rate: (lxf::UNITS, 1),
            picture: picture.try_into().unwrap_or(0).max(1),
            start,
        };
        let times = |(frames, seconds): (u32, u32), fields: u32| match frames.checked_mul(fields) {
            Some(frames) => (frames, seconds),
            None => (frames, (seconds / fields).max(1)),
        };
        if self.chunks.layout == Layout::Lxf {
            let sound = found.iter().find(|chunk| chunk.stream == lxf::SOUND);
            let sound = sound.and_then(|chunk| Some((chunk.units, chunk.samples?.1)));
            if has_fields {
                clock.picture = 2;
                let by_sound = sound.and_then(|(fields, samples)| {
                    let fields = u32::try_from(fields).ok().filter(|&fields| fields > 0)?;
                    let rate = (fields.checked_mul(lxf::RATE)?, samples);
                    let per_second = rate.0.checked_div(rate.1)?;
                    (20..=130).contains(&per_second).then_some(rate)
                });
                let by_video = seen.map(|rate| times(rate, 2));
                clock.rate = by_sound.or(by_video).unwrap_or((50, 1));
            }
            return clock;
        }
        let video = |kind| matches!(Media::new(kind), Media::Video(_));
        let known = listed.iter().filter(|one| one.timing.rate.is_some());
        let timing = known
            .clone()
            .find(|one| video(one.kind))
            .or(known.clone().next());
        let kinds = listed.iter().map(|one| one.kind);
        let mut kinds = kinds.chain(found.iter().map(|chunk| chunk.kind));
        let usual = kinds.find_map(|kind| {
            let timing = gxf::usual_timing(kind);
            timing.rate.map(|_| timing)
        });
        let timing = timing.map(|one| one.timing).or(usual).unwrap_or(Timing {
            rate: seen,
            fields: None,
        });
        // Without video, fields as in the USA are the unit.
        let rate = timing.rate.unwrap_or((30_000, 1001));
        let is_fast = rate.0 / rate.1 >= 47;
        clock.picture = timing.fields.unwrap_or(if is_fast { 1 } else { 2 });
        clock.rate = times(rate, clock.picture);
        clock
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
            let was_selected = state.is_selected;
            state.is_selected = tracks.contains(&index);
            if state.is_selected && !was_selected {
                state.reset(Start::Now);
            }
        }
        let states = &self.states;
        self.packets
            .retain(|packet| states[packet.track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() {
            let Some(chunk) = self.chunks.next_chunk()? else {
                for track in 0..self.states.len() {
                    self.finish(track);
                }
                break;
            };
            let known = self
                .states
                .iter()
                .position(|state| state.stream == chunk.stream);
            let track = match known {
                Some(track) => track,
                None => {
                    self.add_track(chunk.stream, chunk.kind, Some(&chunk))?;
                    self.states.len() - 1
                }
            };
            if self.states[track].is_selected {
                self.read_chunk(track, &chunk)?;
            }
        }
        Ok(self.packets.pop_front())
    }

    /// When a packet starts and ends.
    fn span(&self, track: usize, chunk: &Chunk) -> (i64, i64) {
        let start = self.clock.time(chunk.time);
        match (&self.states[track].contents, chunk.samples) {
            (Contents::Sound { first }, Some((from, to))) if self.chunks.layout == Layout::Gxf => {
                // The time is rounded up to whole fields, but the packets always have
                // the same number of samples.
                let near = samples_at(&self.clock, chunk.time);
                let place = |near: i64| {
                    let number = (near - first + gxf::SAMPLES / 2).div_euclid(gxf::SAMPLES);
                    let place = first + number * gxf::SAMPLES;
                    (place, (place - near).abs())
                };
                // It is not clear if the time is that of the first sample that is part
                // of the recording.
                let places = [near, near - i64::from(from)].map(place);
                let best = places.into_iter().min_by_key(|place| place.1);
                let two_fields = samples_at(&self.clock, self.clock.start.saturating_add(2));
                let place = match best {
                    Some((place, distance)) if distance <= two_fields => place,
                    _ => near,
                };
                let time = |sample: u32| scaled(place + i64::from(sample), 1, gxf::RATE);
                (time(from), time(to))
            }
            (_, Some((from, to))) => {
                let duration = scaled(i64::from(to - from), 1, lxf::RATE);
                (start, start.saturating_add(duration))
            }
            (Contents::Video { .. }, None) => {
                let end = chunk.time.saturating_add(self.clock.picture.into());
                (start, self.clock.time(end))
            }
            _ => (start, start),
        }
    }

    /// Reads a packet, and adds what is complete with it.
    fn read_chunk(&mut self, track: usize, chunk: &Chunk) -> Result<()> {
        let (start, end) = self.span(track, chunk);
        match self.states[track].start {
            Start::AtKey(offset) if chunk.offset < offset || chunk.is_key == Some(false) => {
                return Ok(());
            }
            Start::After(time) if end <= time && end > start => return Ok(()),
            Start::After(time) if start < time && end == start => return Ok(()),
            Start::After(_) => self.states[track].start = Start::Now,
            // Pictures between this one and the next are needed for its time.
            Start::AtKey(_) if chunk.is_key == Some(true) => self.states[track].start = Start::Now,
            _ => {}
        }
        let mut data = self.chunks.read(chunk.data, chunk.size)?;
        let codec = self.tracks[track].codec;
        if codec == Codec::Dv {
            // The rest is filled up with something else.
            let size = dv::System::find(&data, None).map_or(0, |system| system.size());
            let count = data.len().checked_div(size).unwrap_or(0);
            if count > 0 {
                data.truncate(count * size);
            }
        }
        if let (Codec::Pcm, Some((from, to))) = (codec, chunk.samples) {
            if self.chunks.layout == Layout::Lxf {
                data = lxf::interleave(&data, chunk.kind, to - from);
            }
        }
        if data.is_empty() {
            return Ok(());
        }
        let clock = self.clock;
        let packet = Packet {
            track,
            time: Some(start),
            decode_time: None,
            duration: Some(end - start).filter(|&duration| duration > 0),
            trim_start: 0,
            trim_end: 0,
            is_key: chunk.is_key.unwrap_or(true),
            is_damaged: chunk.is_cut,
            offset: chunk.offset,
            data,
        };
        let Contents::Video { video, first } = &mut self.states[track].contents else {
            self.packets.push_back(packet);
            return Ok(());
        };
        let mut packets = Vec::new();
        let picture = i64::from(clock.picture);
        let place = chunk
            .time
            .saturating_sub(*first)
            .saturating_add(picture / 2);
        let place = place.div_euclid(picture).max(0) as u64;
        video.push(packet, place, &clock.of_pictures(), &mut packets);
        self.add_video(track, packets);
        Ok(())
    }

    /// Takes the pictures that wait for others.
    fn finish(&mut self, track: usize) {
        let clock = self.clock.of_pictures();
        if let Contents::Video { video, .. } = &mut self.states[track].contents {
            let mut packets = Vec::new();
            video.finish(&clock, &mut packets);
            self.add_video(track, packets);
        }
    }

    fn add_video(&mut self, track: usize, packets: Vec<Packet>) {
        let state = &mut self.states[track];
        let Contents::Video { first, .. } = &state.contents else {
            return;
        };
        let shift = self.clock.time(*first);
        for mut packet in packets {
            if matches!(state.start, Start::AtKey(_)) && !packet.is_key {
                continue;
            }
            state.start = Start::Now;
            for time in [&mut packet.time, &mut packet.decode_time] {
                *time = time.map(|time| time.saturating_add(shift));
            }
            self.packets.push_back(packet);
        }
    }

    /// Looks at the end of the file for when the last picture or sound ends.
    fn find_duration(&mut self) -> Result<Option<i64>> {
        let length = self.chunks.source.length();
        let mut size = 4 << 20;
        loop {
            let from = length.saturating_sub(size).max(self.first);
            self.chunks.go_to(from);
            // Damage can make a time too large, so only the last ones count.
            let mut ends = vec![None; self.tracks.len()];
            let mut has_video = self
                .tracks
                .iter()
                .all(|track| track.kind() != TrackKind::Video);
            while let Some(chunk) = self.chunks.next_chunk()? {
                let mut states = self.states.iter();
                let Some(track) = states.position(|state| state.stream == chunk.stream) else {
                    continue;
                };
                has_video |= self.tracks[track].kind() == TrackKind::Video;
                ends[track] = Some(self.span(track, &chunk).1);
            }
            if has_video || from == self.first || size > PROBE {
                return Ok(ends.into_iter().flatten().max().filter(|&end| end > 0));
            }
            size *= 4;
        }
    }
}

impl Clock {
    /// The same with pictures as units, from the first one on.
    fn of_pictures(&self) -> avi::Clock {
        let (scale, rate) = match self.rate.1.checked_mul(self.picture) {
            Some(scale) => (scale, self.rate.0),
            None => (1, 25),
        };
        avi::Clock {
            scale,
            rate,
            size: 0,
            start: 0,
        }
    }
}

/// How many samples there are before a time of the file.
fn samples_at(clock: &Clock, time: i64) -> i64 {
    let units = i128::from(time) - i128::from(clock.start);
    let (units_per, seconds) = (i128::from(clock.rate.0), i128::from(clock.rate.1));
    (units * seconds * i128::from(gxf::RATE)).div_euclid(units_per) as i64
}

impl State {
    fn reset(&mut self, start: Start) {
        self.start = start;
        if let Contents::Video { video, .. } = &mut self.contents {
            video.reset();
        }
    }
}
