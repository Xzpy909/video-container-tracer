//! MXF, the format of professional cameras, broadcasters, editing programs and
//! digital cinema.
//!
//! Everything has a key of 16 bytes and a length. The file is divided into
//! partitions. Sets of properties tell which tracks there are. Pictures and sound
//! are in essence containers: either those of each edit unit one after the other,
//! or everything of a track together. An index tells where each edit unit is.

mod avci;
mod clips;
mod frames;
mod index;
mod klv;
mod labels;
mod metadata;
mod partitions;
mod seek;
mod video;

use std::collections::VecDeque;
use std::io::{Read, Seek};

use crate::dv::System;
use crate::frames::{Framer, Mark, reduced, video_codec};
use crate::source::Source;
use crate::{AudioInfo, Codec, Error, Packet, PcmFormat, Result, Track, TrackKind, VideoInfo};
use clips::{Clip, Units};
use frames::{Element, Frames, Map, Region};
use index::{Index, Segment};
use klv::{Kind, Klv, Label};
use labels::Wrapping;
use metadata::{Descriptor, FileTrack, Metadata, scale};
use partitions::Partitions;
use video::Video;

/// Tells MXF from other files. There can be something else before it.
pub(crate) fn detect(start: &[u8]) -> bool {
    partitions::run_in(start).is_some()
}

/// Units of the times here in a second.
const NANOSECONDS: (u32, u32) = (1_000_000_000, 1);

/// How much of a picture is enough to find out what it is.
const HEAD: u64 = 64 << 10;

/// Larger header metadata is not real.
const MAX_METADATA: u64 = 256 << 20;

pub(crate) struct Demuxer<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    /// For each track.
    states: Vec<State>,
    containers: Vec<Container>,
    packets: VecDeque<Packet>,
    duration: Option<i64>,
}

/// An essence container in which tracks are mixed.
struct Container {
    frames: Frames,
    /// The time of the next edit unit is the same for all of its tracks.
    rate: (u32, u32),
    is_done: bool,
}

struct State {
    place: Place,
    /// How the keys of its contents end.
    number: u32,
    /// How many parts it has in each edit unit, if each has its own time.
    share: u32,
    /// Parts in some seconds.
    rate: (u32, u32),
    /// The time in its edit units that counts as 0, in nanoseconds.
    start: i64,
    contents: Contents,
    is_selected: bool,
    /// Whether to leave out what comes before a key packet.
    waits_for_key: bool,
    /// Leaves out what ends before this time.
    until: Option<i64>,
}

enum Place {
    /// In a container with the contents of each edit unit together.
    Mixed(usize),
    Clip(Clip),
}

enum Contents {
    Video(Box<Video>),
    /// Samples of all channels, with a fixed size.
    Samples {
        rate: u32,
        size: u32,
        /// How to take them out of the AES3 frames of D-10.
        aes3: Option<Aes3>,
        /// The number of the sample after the last one, and the edit unit it was in.
        last: (i64, i64),
    },
    /// Frames start anywhere.
    Sound(Box<Framer>),
    /// The part is a packet.
    Other,
    /// A subtitle file.
    File,
    /// This cannot be read.
    Encrypted,
}

#[derive(Debug, Clone, Copy)]
struct Aes3 {
    channels: u32,
    bytes: u32,
}

impl Aes3 {
    /// Takes the samples out of the 8 channels that are always there (SMPTE ST 331).
    fn samples(self, data: &[u8]) -> Vec<u8> {
        const CHANNELS: usize = 8;
        let mut out = Vec::with_capacity(data.len());
        // First comes which channels there are, and how many samples.
        for frame in data.get(4..).unwrap_or(&[]).chunks_exact(4 * CHANNELS) {
            for channel in frame.chunks_exact(4).take(self.channels as usize) {
                let word = u32::from_le_bytes([channel[0], channel[1], channel[2], channel[3]]);
                let sample = (word >> 4 & 0xff_ffff).to_le_bytes();
                out.extend(&sample[3 - self.bytes as usize..3]);
            }
        }
        out
    }
}

/// What the start of an essence container has.
struct Probe {
    elements: Vec<Element>,
    has_system: bool,
}

fn kind_of_element(klv: &Klv) -> TrackKind {
    match klv.key[12] & 0xf {
        5 | 8 => TrackKind::Video,
        6 => TrackKind::Audio,
        _ => TrackKind::Other,
    }
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(mut source: Source<R>) -> Result<Demuxer<R>> {
        let partitions = Partitions::find(&mut source)?;
        let mut metadata = Metadata::default();
        let mut found = Vec::new();
        for (from, size) in partitions.metadata() {
            let data = klv::read(&mut source, from, size.min(MAX_METADATA))?;
            metadata = Metadata::parse(&data);
            found = metadata.tracks();
            if !found.is_empty() {
                break;
            }
        }
        drop(metadata);
        let mut demuxer = Demuxer {
            source,
            tracks: Vec::new(),
            states: Vec::new(),
            containers: Vec::new(),
            packets: VecDeque::new(),
            duration: None,
        };
        let mut ids: Vec<u32> = Vec::new();
        let with_contents = partitions.all.iter().filter(|part| part.start < part.end);
        for partition in with_contents {
            if !ids.contains(&partition.body_id) {
                ids.push(partition.body_id);
            }
        }
        if ids.is_empty() {
            return Err(match found.is_empty() {
                true => Error::Invalid("there are no tracks"),
                false => Error::Unsupported("MXF without contents"),
            });
        }
        // The tracks of all containers, in the order of the headers.
        let mut order = Vec::new();
        for &id in &ids {
            let is_mine = |track: &FileTrack| match track.body_id {
                Some(other) if ids.contains(&other) => other == id,
                _ => ids.len() == 1,
            };
            let mine: Vec<_> = (0..)
                .zip(&found)
                .filter(|(_, track)| is_mine(track))
                .collect();
            let numbers = demuxer.add_container(&partitions, id, &mine)?;
            order.extend(numbers);
        }
        demuxer.sort_tracks(order);
        if demuxer.tracks.is_empty() {
            return Err(Error::Unsupported("MXF whose contents are in other files"));
        }
        demuxer.duration = demuxer.find_duration(&found, partitions.is_complete)?;
        Ok(demuxer)
    }

    /// Puts the tracks into the order that belongs to these numbers.
    fn sort_tracks(&mut self, order: Vec<usize>) {
        let tracks = std::mem::take(&mut self.tracks);
        let states = std::mem::take(&mut self.states);
        let mut all: Vec<_> = order
            .into_iter()
            .zip(tracks.into_iter().zip(states))
            .collect();
        all.sort_by_key(|(number, _)| *number);
        (self.tracks, self.states) = all.into_iter().map(|(_, track)| track).unzip();
    }

    /// Adds the tracks of an essence container. Returns the number of each one in the
    /// header, or a larger one if it is not there.
    fn add_container(
        &mut self,
        partitions: &Partitions,
        id: u32,
        tracks: &[(usize, &FileTrack)],
    ) -> Result<Vec<usize>> {
        let regions = regions(partitions, id);
        let segments = segments_of(&partitions.segments, id, tracks);
        let rate = segments.iter().find_map(|segment| {
            let (rate, per) = segment.rate;
            (rate > 0 && per > 0).then_some((rate, per))
        });
        let mut map = Map {
            regions,
            index: Index::default(),
            shares: Vec::new(),
            has_system: true,
        };
        let probe = self.probe(&map)?;
        let index = Index::new(segments.into_iter());

        // Which track each part belongs to.
        let mut numbers: Vec<Element> = Vec::new();
        for element in &probe.elements {
            if numbers.iter().all(|other| other.number != element.number) {
                numbers.push(*element);
            }
        }
        let mut pairs: Vec<(usize, FileTrack, Option<Element>)> = Vec::new();
        for &(at, track) in tracks {
            let exact = numbers
                .iter()
                .position(|element| element.number == track.number);
            pairs.push((at, track.clone(), exact.map(|exact| numbers.remove(exact))));
        }
        for (_, track, element) in pairs.iter_mut().filter(|pair| pair.2.is_none()) {
            // The number can be wrong or missing.
            let same = numbers.iter().position(|element| {
                let kind = kind_of_element(&element.klv);
                track.kind.is_none_or(|other| other == kind)
            });
            *element = same.map(|same| numbers.remove(same));
        }
        // Those without contents at the start may have some later.
        pairs.retain(|(_, track, element)| element.is_some() || track.number != 0);
        for element in numbers {
            let track = FileTrack {
                id: element.number,
                number: element.number,
                kind: Some(kind_of_element(&element.klv)),
                ..FileTrack::default()
            };
            pairs.push((usize::MAX, track, Some(element)));
        }

        let is_clip = is_clip(partitions, &probe, &map, &index, &pairs);
        // The rate of pictures is also that of the edit units.
        let of_video = pairs
            .iter()
            .find(|pair| pair.1.kind == Some(TrackKind::Video));
        let of_track = |track: &FileTrack| {
            let descriptor = track.descriptor.as_ref().map(|descriptor| descriptor.rate);
            let is_sound = track.kind == Some(TrackKind::Audio);
            let rates = match is_sound {
                true => [descriptor.unwrap_or((0, 1)), track.rate],
                false => [track.rate, descriptor.unwrap_or((0, 1))],
            };
            // Sound can have its samples as edit units.
            let mut rates = rates.into_iter();
            rates.find(|&(rate, per)| rate > 0 && per > 0 && rate / per < 1000)
        };
        let of_video = of_video.and_then(|pair| of_track(&pair.1));
        let of_others = pairs.iter().find_map(|pair| of_track(&pair.1));
        let unit_rate = of_video
            .or(rate.filter(|&(rate, per)| rate / per < 1000))
            .or(of_others)
            .unwrap_or((25, 1));

        let mut added = Vec::new();
        if is_clip {
            let clips = self.find_clips(&map)?;
            for (at, track, element) in pairs {
                let number = element.map_or(track.number, |element| element.number);
                let clip = clips.iter().find(|clip| clip.0 == number);
                let clip = clip.map(|clip| clip.1.clone()).unwrap_or_default();
                let is_only = clips.len() == 1;
                let index = is_only.then_some(&index);
                self.add_clip(&track, element, clip, index, unit_rate)?;
                added.push(at);
            }
            return Ok(added);
        }

        let is_right = is_right(&index, &map, &probe);
        map.index = if is_right { index } else { Index::default() };
        map.has_system = probe.has_system;
        map.shares = shares(&probe);
        let container = self.containers.len();
        for (at, track, element) in pairs {
            let number = element.map_or(track.number, |element| element.number);
            let is_double = track
                .descriptor
                .as_ref()
                .is_some_and(|descriptor| descriptor.is_stereoscopic);
            let share = map.shares.iter().find(|share| share.0 == number);
            let share = share.map_or(1, |share| share.1);
            let is_video = track.kind == Some(TrackKind::Video);
            let share = if is_video && !is_double { share } else { 1 };
            self.add_mixed(&track, element, number, container, share, unit_rate, &map)?;
            added.push(at);
        }
        self.containers.push(Container {
            frames: Frames::new(map),
            rate: unit_rate,
            is_done: false,
        });
        Ok(added)
    }

    /// Looks at the first parts of a container.
    fn probe(&mut self, map: &Map) -> Result<Probe> {
        const ENOUGH: usize = 400;
        let mut cursor = map.start();
        let mut elements: Vec<Element> = Vec::new();
        while elements.len() < ENOUGH && cursor.unit < 4 {
            match map.next(&mut self.source, &mut cursor)? {
                Some(element) => elements.push(element),
                None => break,
            }
        }
        // Whether something comes before the contents of each unit. Counting tracks
        // that repeat finds the end of units too, but not if they repeat in one.
        let first = elements.first();
        let has_system = match first {
            Some(first) => {
                let start = map.regions.first().map_or(0, |region| region.start);
                first.klv.offset > start && {
                    let klv = Klv::read(&mut self.source, start)?;
                    klv.is_some_and(|klv| klv.kind() == Kind::System)
                }
            }
            None => false,
        };
        if has_system {
            // Now for real: with these, a track can be in a unit several times.
            let shares = elements.iter().map(|element| (element.number, u32::MAX));
            let several = Map {
                regions: map.regions.clone(),
                index: Index::default(),
                shares: shares.collect(),
                has_system,
            };
            let count = elements.len();
            let mut cursor = map.start();
            let mut again = Vec::new();
            while again.len() < count {
                match several.next(&mut self.source, &mut cursor)? {
                    Some(element) => again.push(element),
                    None => break,
                }
            }
            let units = again.last().map_or(0, |last| last.unit);
            // Some files have it only once.
            if units > 0 || elements.iter().all(|element| element.unit == 0) {
                return Ok(Probe {
                    elements: again,
                    has_system,
                });
            }
        }
        Ok(Probe {
            elements,
            has_system: false,
        })
    }

    /// Finds everything in a container in which the contents of each track are
    /// together.
    fn find_clips(&mut self, map: &Map) -> Result<Vec<(u32, Clip)>> {
        let mut clips: Vec<(u32, Clip)> = Vec::new();
        let mut cursor = map.start();
        while let Some(element) = map.next(&mut self.source, &mut cursor)? {
            if element.is_encrypted {
                continue;
            }
            let at = clips.iter().position(|clip| clip.0 == element.number);
            let at = at.unwrap_or_else(|| {
                clips.push((element.number, Clip::default()));
                clips.len() - 1
            });
            let clip = &mut clips[at].1;
            let end = element.klv.end().min(self.source.length());
            let size = end.saturating_sub(element.klv.value);
            if size > 0 {
                clip.parts.push((element.klv.value, size));
            }
            clip.is_cut = element.is_cut;
        }
        Ok(clips)
    }

    /// The start of the contents of a part.
    fn head(&mut self, element: &Element) -> Result<Vec<u8>> {
        if element.is_encrypted {
            return Ok(Vec::new());
        }
        klv::read(
            &mut self.source,
            element.klv.value,
            element.klv.length.min(HEAD),
        )
    }

    fn add_clip(
        &mut self,
        file_track: &FileTrack,
        element: Option<Element>,
        mut clip: Clip,
        index: Option<&Index>,
        rate: (u32, u32),
    ) -> Result<()> {
        let start = clip.parts.first().map_or(0, |part| part.0);
        let head = klv::read(&mut self.source, start, clip.length().min(HEAD))?;
        let mut track = describe(file_track, element.as_ref(), &head);
        let mut state = State {
            place: Place::Clip(Clip::default()),
            number: file_track.number,
            share: 1,
            rate,
            start: scale(file_track.start, file_track.rate, NANOSECONDS),
            contents: Contents::Other,
            is_selected: true,
            waits_for_key: false,
            until: None,
        };
        let is_encrypted = element.is_some_and(|element| element.is_encrypted);
        let descriptor = file_track.descriptor.as_ref();
        if is_encrypted {
            track.is_encrypted = true;
            state.contents = Contents::Encrypted;
        } else if track.codec == Codec::SubtitleFile {
            state.contents = Contents::File;
        } else if let Some((sample_rate, size)) = sample_size(&track) {
            // As many as for 25 pictures per second.
            let count = (sample_rate / 25).max(1);
            clip.units = Units::Equal(u64::from(count) * u64::from(size));
            // The last one can be shorter.
            clip.is_cut = true;
            state.rate = (sample_rate, count);
            state.contents = Contents::Samples {
                rate: sample_rate,
                size,
                aes3: None,
                last: (0, -1),
            };
        } else {
            let has_index = index.and_then(|index| units_of_index(index, &clip, element));
            let is_sound = track.kind() == TrackKind::Audio;
            clip.units = match has_index.filter(|_| !is_sound) {
                Some(units) => units,
                None => match clip.divide(&mut self.source, track.codec)? {
                    Some(units) => units,
                    None => equal_units(&clip, descriptor),
                },
            };
            if is_sound {
                let mut framer = Framer::new(track.codec);
                framer.start(Mark::default());
                framer.push(&head);
                let duration = framer.next_frame().and_then(|frame| frame.duration);
                track.audio = framer.audio().cloned().or(track.audio);
                let duration = duration.and_then(|duration| u32::try_from(duration).ok());
                let duration = duration.filter(|&duration| duration > 0);
                state.rate = duration.map_or(rate, |duration| (NANOSECONDS.0, duration));
            }
            if track.kind() == TrackKind::Video {
                let first = clip.read(&mut self.source, 0, HEAD)?.1;
                let second = match clip.count() > 1 {
                    true => clip.read(&mut self.source, 1, HEAD)?.1,
                    false => Vec::new(),
                };
                let video = video_of(&mut track, descriptor, index, [&first, &second]);
                state.contents = Contents::Video(Box::new(video));
            }
        }
        state.place = Place::Clip(clip);
        self.tracks.push(track);
        self.states.push(state);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn add_mixed(
        &mut self,
        file_track: &FileTrack,
        element: Option<Element>,
        number: u32,
        container: usize,
        share: u32,
        rate: (u32, u32),
        map: &Map,
    ) -> Result<()> {
        let head = match &element {
            Some(element) => self.head(element)?,
            None => Vec::new(),
        };
        let mut track = describe(file_track, element.as_ref(), &head);
        let descriptor = file_track.descriptor.as_ref();
        let is_encrypted = element.is_some_and(|element| element.is_encrypted);
        let contents = if is_encrypted || element.is_none() && is_marked_encrypted(descriptor) {
            track.is_encrypted = true;
            Contents::Encrypted
        } else if let Some((rate, size)) = sample_size(&track) {
            // D-10 has AES3 frames with a header.
            let is_aes3 = element.is_some_and(|element| element.klv.key[12..15] == [6, 1, 0x10]);
            let channels = track.audio.as_ref().map_or(0, |audio| audio.channels);
            let aes3 = Some(Aes3 {
                channels: channels.min(8),
                bytes: if size / channels.max(1) > 2 { 3 } else { 2 },
            });
            Contents::Samples {
                rate,
                size,
                aes3: aes3.filter(|_| is_aes3 && channels > 0),
                last: (0, -1),
            }
        } else {
            match track.kind() {
                TrackKind::Video => {
                    let second = self.second_head(map, number)?;
                    // Without an order of its own for each part.
                    let index = (share == 1).then_some(&map.index);
                    let video = video_of(&mut track, descriptor, index, [&head, &second]);
                    Contents::Video(Box::new(video))
                }
                TrackKind::Audio if is_framed(track.codec) => {
                    let mut framer = Framer::new(track.codec);
                    framer.start(Mark::default());
                    framer.push(&head);
                    track.audio = framer.audio().cloned().or(track.audio);
                    Contents::Sound(Box::new(Framer::new(track.codec)))
                }
                _ if track.codec == Codec::SubtitleFile => Contents::File,
                _ => Contents::Other,
            }
        };
        self.tracks.push(track);
        self.states.push(State {
            place: Place::Mixed(container),
            number,
            share,
            rate: (rate.0.saturating_mul(share), rate.1),
            start: scale(file_track.start, file_track.rate, NANOSECONDS),
            contents,
            is_selected: true,
            waits_for_key: false,
            until: None,
        });
        Ok(())
    }

    /// The start of the second picture of a track.
    fn second_head(&mut self, map: &Map, number: u32) -> Result<Vec<u8>> {
        const FAR: usize = 200;
        let mut cursor = map.start();
        let mut count = 0;
        for _ in 0..FAR {
            let Some(element) = map.next(&mut self.source, &mut cursor)? else {
                break;
            };
            if element.number == number {
                count += 1;
                if count == 2 {
                    return self.head(&element);
                }
            }
        }
        Ok(Vec::new())
    }

    fn find_duration(&mut self, found: &[FileTrack], is_complete: bool) -> Result<Option<i64>> {
        if is_complete {
            // What is shown can be shorter than what is there.
            let ends = found.iter().filter_map(|track| track.duration);
            if let Some(end) = ends.max() {
                return Ok(Some(end));
            }
        }
        let mut end = None;
        for track in 0..self.states.len() {
            let state = &self.states[track];
            let is_file = matches!(state.contents, Contents::File);
            if self.tracks[track].kind() == TrackKind::Other || is_file {
                continue;
            }
            let count = match &state.place {
                Place::Clip(clip) => match (&state.contents, &clip.units) {
                    (Contents::Samples { rate, size, .. }, _) => {
                        let samples = clip.length() / u64::from(*size);
                        let time = scale(samples as i64, (*rate, 1), NANOSECONDS);
                        end = end.max(Some(time.saturating_sub(state.start)));
                        continue;
                    }
                    (_, Units::Whole) => continue,
                    _ => clip.count(),
                },
                &Place::Mixed(container) => {
                    let frames = &mut self.containers[container].frames;
                    frames.count(&mut self.source)? * u64::from(state.share)
                }
            };
            end = end.max(Some(self.states[track].time(count as i64)));
        }
        Ok(end.filter(|&end| end > 0))
    }

    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    pub fn duration(&self) -> Option<i64> {
        self.duration
    }

    pub fn select(&mut self, tracks: &[usize]) {
        // Clips can start at the time where the others are.
        let now = self.next_place().map(|(_, time)| time);
        for track in 0..self.states.len() {
            let is_selected = tracks.contains(&track);
            let was_selected = std::mem::replace(&mut self.states[track].is_selected, is_selected);
            if is_selected && !was_selected {
                self.states[track].reset(self.tracks[track].codec);
                self.go_to_time(track, now.unwrap_or(i64::MAX));
                self.states[track].waits_for_key = false;
            }
        }
        let states = &self.states;
        self.packets
            .retain(|packet| states[packet.track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() {
            let Some((place, _)) = self.next_place() else {
                break;
            };
            match place {
                Next::Track(track) => self.read_clip(track)?,
                Next::Container(container) => self.read_mixed(container)?,
            }
        }
        Ok(self.packets.pop_front())
    }

    /// Where to read from, and the time there.
    fn next_place(&self) -> Option<(Next, i64)> {
        let mut first: Option<(Next, i64)> = None;
        let mut consider = |next, time| {
            if first.as_ref().is_none_or(|first| time < first.1) {
                first = Some((next, time));
            }
        };
        for (track, state) in self.states.iter().enumerate() {
            let Place::Clip(clip) = &state.place else {
                continue;
            };
            let is_readable = !matches!(state.contents, Contents::Encrypted);
            if !state.is_selected || !is_readable || clip.next >= clip.count() {
                continue;
            }
            let time = match state.contents {
                Contents::File => i64::MIN,
                _ => state.time(clip.next as i64),
            };
            consider(Next::Track(track), time);
        }
        for (number, container) in self.containers.iter().enumerate() {
            let mut states = self.states.iter();
            let state = states.find(|state| {
                let is_here = matches!(state.place, Place::Mixed(other) if other == number);
                is_here && state.is_selected
            });
            if let Some(state) = state.filter(|_| !container.is_done) {
                let unit = container.frames.cursor.unit as i64;
                let time = scale(unit, container.rate, NANOSECONDS).saturating_sub(state.start);
                consider(Next::Container(number), time);
            }
        }
        first
    }

    fn read_clip(&mut self, track: usize) -> Result<()> {
        let state = &mut self.states[track];
        let Place::Clip(clip) = &mut state.place else {
            return Ok(());
        };
        let unit = clip.next;
        // Counts even if it fails, so that reading can go on.
        clip.next += 1;
        let is_last = clip.next >= clip.count();
        let (offset, data, is_cut) = clip.read(&mut self.source, unit, u64::MAX)?;
        // The last part of sound can be shorter.
        let is_cut = is_cut && !matches!(state.contents, Contents::Samples { .. });
        self.add_part(track, unit as i64, 0, offset, data, is_cut);
        if is_last {
            self.finish(track);
        }
        Ok(())
    }

    fn read_mixed(&mut self, number: usize) -> Result<()> {
        let container = &mut self.containers[number];
        let frames = &mut container.frames;
        let is_mine = |state: &State| matches!(state.place, Place::Mixed(other) if other == number);
        let Some(element) = frames.map.next(&mut self.source, &mut frames.cursor)? else {
            container.is_done = true;
            for track in 0..self.states.len() {
                if is_mine(&self.states[track]) {
                    self.finish(track);
                }
            }
            return Ok(());
        };
        let mut states = self.states.iter();
        let track = states.position(|state| is_mine(state) && state.number == element.number);
        let Some(track) = track.filter(|_| !element.is_encrypted) else {
            return Ok(());
        };
        let state = &self.states[track];
        if !state.is_selected {
            return Ok(());
        }
        let klv = element.klv;
        let data = klv::read(&mut self.source, klv.value, klv.length)?;
        let is_cut = element.is_cut || (data.len() as u64) < klv.length;
        let (unit, nth) = match state.share {
            1 => (element.unit as i64, element.nth),
            share => (
                (element.unit * u64::from(share) + u64::from(element.nth)) as i64,
                0,
            ),
        };
        self.add_part(track, unit, nth, klv.offset, data, is_cut);
        Ok(())
    }

    /// Makes packets of what a track has for an edit unit.
    fn add_part(
        &mut self,
        track: usize,
        unit: i64,
        nth: u32,
        offset: u64,
        data: Vec<u8>,
        is_cut: bool,
    ) {
        if data.is_empty() {
            return;
        }
        let mut found = Vec::new();
        let mut packet = Packet {
            track,
            time: None,
            decode_time: None,
            duration: None,
            trim_start: 0,
            trim_end: 0,
            is_key: true,
            is_damaged: is_cut,
            offset,
            data,
        };
        let is_indexed_key = self.is_indexed_key(track, unit);
        let state = &mut self.states[track];
        let (rate, start) = (state.rate, state.start);
        let time = |unit| scale(unit, rate, NANOSECONDS).saturating_sub(start);
        match &mut state.contents {
            Contents::Video(video) => {
                video.push(packet, unit, is_indexed_key, time, &mut found);
            }
            Contents::Samples {
                rate: sample_rate,
                size,
                aes3,
                last,
            } => {
                let sample_rate = (*sample_rate, 1);
                if let Some(aes3) = aes3 {
                    packet.data = aes3.samples(&packet.data);
                }
                let count = (packet.data.len() / *size as usize) as i64;
                // Edit units do not always have the same number of samples.
                let first = match nth > 0 && last.1 == unit {
                    true => last.0,
                    false => scale(unit, rate, sample_rate),
                };
                *last = (first + count, unit);
                packet.time = Some(scale(first, sample_rate, NANOSECONDS).saturating_sub(start));
                packet.duration = Some(scale(count, sample_rate, NANOSECONDS));
                if !packet.data.is_empty() {
                    found.push(packet);
                }
            }
            Contents::Sound(framer) => {
                framer.start(Mark {
                    presentation: u64::try_from(unit).ok(),
                    offset,
                    ..Mark::default()
                });
                framer.push(&packet.data);
                if is_cut {
                    framer.gap();
                }
                add_frames(framer, track, time, &mut found);
            }
            Contents::File => {
                packet.time = Some(0);
                found.push(packet);
            }
            Contents::Other => {
                packet.time = Some(time(unit));
                found.push(packet);
            }
            Contents::Encrypted => {}
        }
        for packet in found {
            self.add_packet(packet);
        }
    }

    /// Whether the index says that decoding can start at an edit unit.
    fn is_indexed_key(&self, track: usize, unit: i64) -> bool {
        match &self.states[track].place {
            &Place::Mixed(container) if self.states[track].share == 1 => {
                let index = &self.containers[container].frames.map.index;
                index.is_key(unit as u64)
            }
            _ => false,
        }
    }

    /// Takes what still waits at the end.
    fn finish(&mut self, track: usize) {
        let mut found = Vec::new();
        let state = &mut self.states[track];
        let (rate, start) = (state.rate, state.start);
        let time = |unit| scale(unit, rate, NANOSECONDS).saturating_sub(start);
        match &mut state.contents {
            Contents::Video(video) => video.finish(time, &mut found),
            Contents::Sound(framer) => {
                framer.end();
                add_frames(framer, track, time, &mut found);
            }
            _ => {}
        }
        for packet in found {
            self.add_packet(packet);
        }
    }

    fn add_packet(&mut self, packet: Packet) {
        let state = &mut self.states[packet.track];
        if state.waits_for_key && !packet.is_key || !state.is_selected {
            return;
        }
        state.waits_for_key = false;
        if let Some(until) = state.until {
            let end = packet.time.zip(packet.duration);
            if end.is_some_and(|(time, duration)| time.saturating_add(duration) <= until) {
                return;
            }
            state.until = None;
        }
        self.packets.push_back(packet);
    }
}

enum Next {
    Track(usize),
    Container(usize),
}

impl State {
    fn time(&self, unit: i64) -> i64 {
        scale(unit, self.rate, NANOSECONDS).saturating_sub(self.start)
    }

    /// The edit unit at a time.
    fn unit_at(&self, time: i64) -> u64 {
        let time = time.saturating_add(self.start).max(0);
        let ratio = i128::from(self.rate.0).max(1);
        let per = i128::from(self.rate.1).max(1) * i128::from(NANOSECONDS.0);
        let unit = i128::from(time) * ratio / per;
        let mut unit = i64::try_from(unit).unwrap_or(i64::MAX - 1);
        // Times are rounded.
        let next = scale(unit + 1, self.rate, NANOSECONDS);
        let next = match self.contents {
            // To whole samples too.
            Contents::Samples { rate, .. } => {
                let sample = scale(unit + 1, self.rate, (rate, 1));
                next.min(scale(sample, (rate, 1), NANOSECONDS))
            }
            _ => next,
        };
        if next <= time {
            unit += 1;
        }
        unit as u64
    }

    /// Forgets what is not complete.
    fn reset(&mut self, codec: Codec) {
        self.until = None;
        self.waits_for_key = false;
        match &mut self.contents {
            Contents::Video(video) => video.reset(),
            Contents::Sound(framer) => **framer = Framer::new(codec),
            Contents::Samples { last, .. } => *last = (0, -1),
            _ => {}
        }
    }
}

/// The parts of the file with an essence container.
fn regions(partitions: &Partitions, id: u32) -> Vec<Region> {
    let parts = partitions.all.iter();
    let parts = parts.filter(|part| part.body_id == id && part.start < part.end);
    let mut regions: Vec<Region> = parts
        .map(|part| Region {
            start: part.start,
            end: part.end,
            offset: part.body_offset,
        })
        .collect();
    // Larger numbers cannot be real.
    let is_small = regions.iter().all(|region| region.offset >> 60 == 0);
    let is_right = regions.windows(2).all(|two| {
        let size = two[0].end - two[0].start;
        // There can be something to fill the space at the end of a partition.
        two[1].offset > two[0].offset && two[1].offset - two[0].offset <= size
    });
    if !is_right || !is_small {
        let mut offset = 0;
        for region in &mut regions {
            region.offset = offset;
            offset += region.end - region.start;
        }
    }
    regions
}

/// The segments of the index for an essence container.
fn segments_of<'a>(
    segments: &'a [Segment],
    id: u32,
    tracks: &[(usize, &FileTrack)],
) -> Vec<&'a Segment> {
    let of_body: Vec<_> = segments
        .iter()
        .filter(|segment| segment.body_id == id && id != 0)
        .collect();
    if !of_body.is_empty() {
        return of_body;
    }
    let ids: Vec<u32> = tracks.iter().map(|track| track.1.index_id).collect();
    let is_mine = |segment: &&Segment| segment.index_id != 0 && ids.contains(&segment.index_id);
    let of_index: Vec<_> = segments.iter().filter(is_mine).collect();
    if !of_index.is_empty() {
        return of_index;
    }
    let first = segments.first();
    let is_same = |segment: &Segment| first.is_some_and(|first| first.index_id == segment.index_id);
    match segments.iter().all(is_same) {
        true => segments.iter().collect(),
        false => Vec::new(),
    }
}

/// Finds out whether the contents of each track are together, instead of those of
/// each edit unit.
fn is_clip(
    partitions: &Partitions,
    probe: &Probe,
    map: &Map,
    index: &Index,
    tracks: &[(usize, FileTrack, Option<Element>)],
) -> bool {
    let (Some(region), Some(first)) = (map.regions.first(), probe.elements.first()) else {
        return false;
    };
    let descriptors = tracks
        .iter()
        .filter_map(|track| track.1.descriptor.as_ref());
    let descriptors: Vec<_> = descriptors.collect();
    let mut wrappings = descriptors
        .iter()
        .map(|all| labels::wrapping(&all.container));
    let wrapping = wrappings.find(|&wrapping| wrapping != Wrapping::Unknown);
    // Sound tells how long it is.
    let is_long = tracks.iter().any(|(_, track, element)| {
        let Some((descriptor, element)) = track.descriptor.as_ref().zip(*element) else {
            return false;
        };
        let size = match descriptor.block {
            0 => u64::from(descriptor.channels) * u64::from(descriptor.bits.div_ceil(8)),
            block => block.into(),
        };
        let second = size.saturating_mul(descriptor.sample_rate.into());
        let is_sound = kind_of_element(&element.klv) == TrackKind::Audio;
        is_sound && second > 0 && element.klv.length > second
    });
    if is_long && wrapping.is_none() {
        return true;
    }
    let in_first = |element: &&Element| element.klv.offset < region.end;
    let here = probe.elements.iter().filter(in_first);
    let repeats = here.clone().any(|element| {
        let same = |other: &&Element| other.number == element.number;
        here.clone().filter(same).count() > 1
    });
    if repeats || probe.has_system {
        return false;
    }
    if is_long || wrapping == Some(Wrapping::Clip) {
        return true;
    }
    // The second unit would be in the first part.
    let end = (first.klv.end() - region.start).saturating_add(region.offset);
    let second = index.offset(1);
    if second.is_some_and(|offset| offset > 0 && offset < end) {
        return true;
    }
    // A single track in a file.
    let is_atom = matches!(partitions.all[0].pattern[12..14], [0x10, _]);
    let mut counts = descriptors.iter().map(|descriptor| descriptor.duration);
    let has_several = counts.any(|count| count.is_none_or(|count| count > 1));
    let is_unknown = descriptors.is_empty() && probe.elements.len() == 1;
    wrapping.is_none() && (is_atom && has_several || is_unknown)
}

/// Whether the index fits to what is there.
fn is_right(index: &Index, map: &Map, probe: &Probe) -> bool {
    let (Some(region), Some(first)) = (map.regions.first(), probe.elements.first()) else {
        return false;
    };
    if index.is_empty() {
        return false;
    }
    let place = |element: &Element| element.klv.offset - region.start + region.offset;
    // The last part that is in the same unit.
    let second = probe
        .elements
        .iter()
        .find(|element| element.unit > first.unit);
    let second = second.filter(|second| second.klv.offset < region.end);
    let before = probe
        .elements
        .iter()
        .take_while(|element| element.unit == first.unit);
    let Some((before, second)) = before.last().zip(second) else {
        return index.offset(0).is_some_and(|offset| offset <= place(first));
    };
    let is_in = |unit, from: u64, to: u64| {
        let offset = index.offset(unit);
        offset.is_some_and(|offset| offset >= from && offset <= to)
    };
    let end = (before.klv.end() - region.start).saturating_add(region.offset);
    let is_second = is_in(1, end, place(second));
    // A track can be in a unit several times without anything that tells so.
    let several = probe
        .elements
        .iter()
        .skip(1)
        .any(|element| !probe.has_system && index.offset(1) == Some(place(element)));
    region.offset == 0 && index.offset(0) <= Some(place(first)) && (is_second || several)
}

/// How often each track is in an edit unit.
fn shares(probe: &Probe) -> Vec<(u32, u32)> {
    let mut shares: Vec<(u32, u32)> = Vec::new();
    for element in &probe.elements {
        let count = element.nth + 1;
        match shares.iter_mut().find(|share| share.0 == element.number) {
            Some(share) => share.1 = share.1.max(count),
            None => shares.push((element.number, count)),
        }
    }
    shares
}

/// How a clip is divided according to the index.
fn units_of_index(index: &Index, clip: &Clip, element: Option<Element>) -> Option<Units> {
    let length = clip.length();
    if let Some(size) = index.size() {
        return (size > 0 && size <= length).then_some(Units::Equal(size));
    }
    let count = index.count()?;
    // The places can count from the key or from the value.
    let first = index.offset(0)?;
    let header = element.map_or(0, |element| element.klv.value - element.klv.offset);
    if first != 0 && first != header {
        return None;
    }
    let mut starts = Vec::new();
    for unit in 0..count {
        let start = index.offset(unit)?.checked_sub(first)?;
        if starts.last().is_some_and(|&last| last > start) {
            return None;
        }
        if start >= length {
            break;
        }
        starts.push(start);
    }
    let end = index
        .offset(count)
        .map_or(length, |end| end.saturating_sub(first));
    let last = *starts.last()?;
    starts.push(match starts.len() as u64 == count && end > last {
        true => end,
        false => length,
    });
    Some(Units::Listed(starts))
}

/// Divides a clip by the number of edit units that the header tells.
fn equal_units(clip: &Clip, descriptor: Option<&Descriptor>) -> Units {
    let count = descriptor.and_then(|descriptor| descriptor.duration);
    let length = clip.length();
    match count {
        Some(count) if count > 1 && length > 0 && length % count == 0 => {
            Units::Equal(length / count)
        }
        _ => Units::Whole,
    }
}

/// Whether frames of sound tell their size.
fn is_framed(codec: Codec) -> bool {
    matches!(
        codec,
        Codec::Mp3 | Codec::Ac3 | Codec::Dts | Codec::Aac | Codec::AacLatm
    )
}

fn is_marked_encrypted(descriptor: Option<&Descriptor>) -> bool {
    descriptor.is_some_and(|descriptor| descriptor.is_encrypted)
}

/// The sample rate and the bytes of a sample of all channels, if that is always the
/// same.
fn sample_size(track: &Track) -> Option<(u32, u32)> {
    let audio = track.audio.as_ref()?;
    if audio.sample_rate == 0 || audio.channels == 0 {
        return None;
    }
    let size = match track.codec {
        Codec::Pcm => audio.pcm?.bits / 8,
        Codec::ALaw | Codec::MuLaw => 1,
        _ => return None,
    };
    let size = size.checked_mul(audio.channels)?;
    (size > 0).then_some((audio.sample_rate, size))
}

/// Finds out what is known about a track.
fn describe(file_track: &FileTrack, element: Option<&Element>, head: &[u8]) -> Track {
    let descriptor = file_track.descriptor.as_ref();
    let kind = file_track
        .kind
        .or(element.map(|element| kind_of_element(&element.klv)));
    let mut codec = descriptor.map_or(Codec::Other, |descriptor| descriptor.codec(kind));
    let is_video = kind == Some(TrackKind::Video);
    if is_video {
        codec = sniff(codec, head);
    }
    let unknown = Label::default();
    let coding = descriptor.map_or(&unknown, |descriptor| &descriptor.coding);
    let container = descriptor.map_or(&unknown, |descriptor| &descriptor.container);
    let label = [coding, container]
        .into_iter()
        .find(|label| **label != unknown);
    let mut track = Track {
        id: file_track.id,
        codec,
        name: file_track.name.clone(),
        language: file_track.language.clone(),
        label: label.copied(),
        fourcc: labels::fourcc(coding),
        ..Track::default()
    };
    if codec == Codec::Other || matches!(codec, Codec::Ancillary | Codec::Vbi) {
        track.other_kind = kind;
    }
    let Some(descriptor) = descriptor else {
        return track;
    };
    if is_video && descriptor.width > 0 && descriptor.height > 0 {
        let (width, height) = (descriptor.width, descriptor.full_height());
        // The aspect of the picture, divided by that of its size.
        let aspect = descriptor
            .aspect
            .and_then(|(x, y)| Some(reduced((x.checked_mul(height)?, y.checked_mul(width)?))));
        track.video = Some(VideoInfo {
            width,
            height,
            pixel_aspect: aspect.filter(|aspect| aspect.0 > 0 && aspect.1 > 0),
        });
    }
    if let Some(system) = System::find(head, None).filter(|_| codec == Codec::Dv) {
        track.video = Some(system.info(head));
    }
    if codec == Codec::Uncompressed {
        let is_422 = descriptor.subsampling == (2, 1);
        // Older files do not say more.
        if track.fourcc.is_none() && is_422 && descriptor.depth == 8 {
            track.fourcc = Some(*b"UYVY");
        }
        track.config = descriptor.pixel_layout.clone();
    }
    if codec.kind() == TrackKind::Audio || kind == Some(TrackKind::Audio) {
        track.audio = Some(sound_info(codec, descriptor));
    }
    if track.config.is_none() {
        track.config = descriptor.config.clone();
    }
    track
}

fn sound_info(codec: Codec, descriptor: &Descriptor) -> AudioInfo {
    let channels = descriptor.channels;
    let mut bits = descriptor.bits.div_ceil(8).saturating_mul(8);
    // A sample can take more space than it needs.
    if let Some(rest) = descriptor.block.checked_rem(channels) {
        let each = (descriptor.block / channels).saturating_mul(8);
        if rest == 0 && each >= bits && (8..=32).contains(&each) {
            bits = each;
        }
    }
    if !(8..=32).contains(&bits) {
        bits = 16;
    }
    let pcm = PcmFormat {
        bits,
        is_float: false,
        is_signed: bits > 8,
        is_big_endian: labels::is_big_endian(&descriptor.coding),
    };
    AudioInfo {
        channels,
        sample_rate: descriptor.sample_rate,
        pcm: (codec == Codec::Pcm).then_some(pcm),
    }
}

/// Finds out the codec of video from its start, if that can be seen. Headers are
/// sometimes wrong or have only a label that is not known here.
fn sniff(codec: Codec, head: &[u8]) -> Codec {
    use Codec::*;
    let is_open = matches!(codec, Other | Uncompressed);
    match head {
        [0xff, 0x4f, 0xff, 0x51, ..] => Jpeg2000,
        [_, _, _, _, b'i', b'c', b'p', b'f', ..] => ProRes,
        [0, 0, 2, 0x80, 1..=3, ..] => DnxHd,
        // Its groups of pictures start like the sequences of MPEG-1.
        _ if codec == Mpeg4Video => codec,
        _ if is_open || matches!(codec, Mpeg1Video | Mpeg2Video | H264 | Hevc | Vc1) => {
            let is_start = head.starts_with(&[0, 0, 1]) || head.starts_with(&[0, 0, 0, 1]);
            match video_codec(head).filter(|_| is_start) {
                Some(found) => found,
                None => codec,
            }
        }
        _ => codec,
    }
}

/// Prepares reading the pictures of a track, the first two of which are given.
fn video_of(
    track: &mut Track,
    descriptor: Option<&Descriptor>,
    index: Option<&Index>,
    heads: [&[u8]; 2],
) -> Video {
    let unknown = Label::default();
    let coding = descriptor.map_or(&unknown, |descriptor| &descriptor.coding);
    let has_only_keys = labels::has_only_keys(track.codec, coding);
    let order = index.and_then(Index::order);
    let mut video = Video::new(track.codec, has_only_keys, order);
    if track.codec == Codec::H264 && track.config.is_none() {
        // Without them in the pictures, or only in the first one.
        track.config = match parameter_sets(heads[0]) {
            Some(sets) => {
                let is_alone = parameter_sets(heads[1]).is_none();
                let is_key = video.look(heads[0], false).is_key;
                (is_alone && is_key && video.look(heads[1], false).is_key).then_some(sets)
            }
            None => descriptor.and_then(|descriptor| {
                avci::parameter_sets(coding, descriptor.full_height(), descriptor.has_fields)
            }),
        };
    }
    if let Some(config) = &track.config {
        video.look(config, false);
    }
    video.look(heads[0], false);
    let info = video.pictures.as_ref().and_then(|pictures| pictures.info());
    if let Some(info) = info {
        track.video = Some(VideoInfo {
            pixel_aspect: pixel_aspect(track.video.as_ref(), info).or(info.pixel_aspect),
            ..info.clone()
        });
    }
    video
}

/// The parameter sets that a picture of H.264 has before its contents.
fn parameter_sets(picture: &[u8]) -> Option<Vec<u8>> {
    let mut sets = Vec::new();
    let mut rest = picture;
    while let Some(at) = rest.windows(3).position(|bytes| bytes == [0, 0, 1]) {
        rest = &rest[at + 3..];
        match rest.first().map(|first| first & 0x1f) {
            Some(7 | 8) => {
                let end = rest
                    .windows(3)
                    .position(|bytes| matches!(bytes, [0, 0, 0 | 1]));
                sets.extend([0, 0, 0, 1]);
                sets.extend(&rest[..end.unwrap_or(rest.len())]);
            }
            Some(1 | 5) | None => break,
            _ => {}
        }
    }
    Some(sets).filter(|sets| !sets.is_empty())
}

/// Finds the shape of the pixels from what the header says about the video. In IMX,
/// the stream also counts lines above the picture, so the header is better for this.
fn pixel_aspect(header: Option<&VideoInfo>, stream: &VideoInfo) -> Option<(u32, u32)> {
    let header = header?;
    let (mut across, mut down) = header.pixel_aspect?;
    // Some headers have the height of a picture where that of a field should be.
    if header.height / 2 >= stream.height {
        down = down.checked_mul(2)?;
    }
    // The width can be the one after stretching.
    across = across.checked_mul(header.width)?;
    down = down.checked_mul(stream.width)?;
    Some(reduced((across, down))).filter(|aspect| aspect.0 > 0 && aspect.1 > 0)
}

/// Takes all frames that a framer has.
fn add_frames(
    framer: &mut Framer,
    track: usize,
    time: impl Fn(i64) -> i64,
    packets: &mut Vec<Packet>,
) {
    while let Some(frame) = framer.next_frame() {
        let start = frame.presentation.map(|unit| time(unit as i64));
        packets.push(Packet {
            track,
            time: start.map(|start| start.saturating_add(frame.delay)),
            decode_time: None,
            duration: frame.duration,
            trim_start: 0,
            trim_end: 0,
            is_key: frame.is_key,
            is_damaged: frame.is_damaged,
            offset: frame.offset,
            data: frame.data,
        });
    }
}
