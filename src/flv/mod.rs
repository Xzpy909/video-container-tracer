//! FLV of Flash, with the codecs that Enhanced RTMP adds.
//!
//! The file consists of tags, each with a type, a size and a time. There is one
//! for each picture, and one or more frames of sound in others. What the file has
//! is only known from its tags, because the header is often wrong.

mod body;
pub(crate) mod codecs;
mod script;
mod seek;
mod tags;

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{Read, Seek};

use crate::frames::{Framer, Mark};
use crate::lengths::Lengths;
use crate::source::Source;
use crate::{Codec, Error, Packet, Result, Track, TrackKind, VideoInfo};
use body::{Part, SCRIPT, SOUND, VIDEO};
use script::Value;
use tags::{Tag, Tags};

/// Tells FLV from other files.
pub(crate) fn detect(start: &[u8]) -> bool {
    let is_size = |size: &[u8]| size[..3] == [0; 3] && size[3] >= 9;
    start.starts_with(b"FLV") && start.get(5..9).is_some_and(is_size)
}

/// How much of the start to read, to find the tracks.
const PROBE: u64 = 8 << 20;

/// Damaged files can have any number.
const MAX_TRACKS: usize = 64;

/// Larger tags do not have configurations.
const MAX_CONFIG: u64 = 4 << 10;

pub(crate) struct Demuxer<R> {
    tags: Tags<R>,
    tracks: Vec<Track>,
    /// For each track.
    states: Vec<State>,
    /// For the type of a tag and the number in it, what the tags after a place in
    /// the file belong to.
    configs: HashMap<(u8, u8), BTreeMap<u64, Config>>,
    /// The size of the pictures in `onMetaData`.
    size: Option<(u32, u32)>,
    packets: VecDeque<Packet>,
    selects_all: bool,
    /// The time in the file that counts as 0.
    start: i64,
    duration: Option<i64>,
}

#[derive(Clone)]
struct Config {
    track: usize,
    /// For codecs with NAL units, the size of their sizes, and the parameter sets
    /// with start codes.
    units: Option<(Lengths, Vec<u8>)>,
}

struct State {
    is_selected: bool,
    start: Start,
    /// Divides sound that tells where its frames start.
    framer: Option<Framer>,
    /// The parameter sets that the decoder has.
    given: Option<Vec<u8>>,
    /// The time of the first packet in the file.
    first: Option<i64>,
}

/// Which packets to leave out after going to another place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Start {
    Now,
    AtKey,
    /// At a place in the file.
    At(u64),
    /// At the first packet that does not end before a time, or for video, at a
    /// key packet.
    AtTime(i64),
}

impl<R: Read + Seek> Demuxer<R> {
    pub fn open(source: Source<R>) -> Result<Demuxer<R>> {
        let mut demuxer = Demuxer {
            tags: Tags::new(source),
            tracks: Vec::new(),
            states: Vec::new(),
            configs: HashMap::new(),
            size: None,
            packets: VecDeque::new(),
            selects_all: true,
            start: 0,
            duration: None,
        };
        while !demuxer.has_both() && demuxer.tags.position() < PROBE {
            if !demuxer.read_tag()? {
                break;
            }
            demuxer.packets.clear();
        }
        if demuxer.tracks.is_empty() {
            return Err(Error::Invalid("there are no tracks"));
        }
        let firsts = demuxer.states.iter().filter_map(|state| state.first);
        demuxer.start = firsts.min().unwrap_or(0);
        demuxer.duration = demuxer.find_duration()?;
        demuxer.go_to(0);
        Ok(demuxer)
    }

    /// Whether video and sound have started.
    fn has_both(&self) -> bool {
        [TrackKind::Video, TrackKind::Audio].iter().all(|&kind| {
            let mut all = self.tracks.iter().zip(&self.states);
            all.any(|(track, state)| track.kind() == kind && state.first.is_some())
        })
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
                state.reset(&self.tracks[index]);
                state.start = Start::Now;
            }
        }
        let states = &self.states;
        self.packets
            .retain(|packet| states[packet.track].is_selected);
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>> {
        while self.packets.is_empty() && self.read_tag()? {}
        Ok(self.packets.pop_front())
    }

    /// Reads from a place on, which does not have to be the start of a tag.
    fn go_to(&mut self, position: u64) {
        self.tags.go_to(position);
        self.packets.clear();
        for (state, track) in self.states.iter_mut().zip(&self.tracks) {
            state.reset(track);
        }
    }

    /// Whether anything is needed from a type of tags.
    fn needs(&self, kind: u8) -> bool {
        let kind = match kind {
            SOUND => TrackKind::Audio,
            VIDEO => TrackKind::Video,
            _ => TrackKind::Subtitle,
        };
        let mut all = self.tracks.iter().zip(&self.states);
        self.selects_all || all.any(|(track, state)| state.is_selected && track.kind() == kind)
    }

    /// Reads a tag and adds the packets in it. Returns `false` at the end of the
    /// file, after which there can still be packets.
    fn read_tag(&mut self) -> Result<bool> {
        let Some(tag) = self.tags.next()? else {
            for track in 0..self.tracks.len() {
                if let Some(framer) = &mut self.states[track].framer {
                    framer.end();
                }
                self.take_frames(track);
            }
            return Ok(false);
        };
        if tag.size == 0 || tag.size > MAX_CONFIG && !self.needs(tag.kind) {
            return Ok(true);
        }
        let data = self.tags.contents(&tag)?;
        if tag.kind == SCRIPT {
            if !tag.is_encrypted {
                self.read_script(&tag, &data);
            }
            return Ok(true);
        }
        for part in body::parse(tag.kind, &data) {
            if part.is_config {
                // It is of no use without its end.
                if !tag.is_cut && !tag.is_encrypted {
                    self.read_config(&tag, &part);
                }
            } else if !part.data.is_empty() {
                self.read_frames(&tag, &part);
            }
        }
        Ok(true)
    }

    fn read_script(&mut self, tag: &Tag, data: &[u8]) {
        let Some((name, value)) = script::parse(data) else {
            return;
        };
        match &name[..] {
            "onMetaData" => {
                let size = value.integer("width").zip(value.integer("height"));
                self.size = size.filter(|&(x, y)| x > 0 && y > 0).or(self.size);
            }
            "onTextData" => self.read_text(tag, &value),
            _ => {}
        }
    }

    fn read_text(&mut self, tag: &Tag, value: &Value) {
        let Some(text) = value.text("text").filter(|text| !text.is_empty()) else {
            return;
        };
        let number = value.integer("trackid").unwrap_or(0) as u8;
        let id = track_id(SCRIPT, number);
        let found = self.tracks.iter().position(|track| track.id == id);
        let track = found.or_else(|| {
            let is_code =
                |code: &&str| code.len() == 3 && code.bytes().all(|b| b.is_ascii_lowercase());
            self.add_track(Track {
                id,
                codec: Codec::Text,
                language: value.text("language").filter(is_code).map(str::to_owned),
                ..Track::default()
            })
        });
        if let Some(track) = track {
            let packet = Packet {
                is_damaged: tag.is_cut,
                ..packet(track, tag.time - self.start, tag.offset, text.into())
            };
            self.add_packet(packet);
        }
    }

    fn add_track(&mut self, track: Track) -> Option<usize> {
        if self.tracks.len() == MAX_TRACKS {
            return None;
        }
        let framer = match track.codec {
            Codec::Mp3 | Codec::Ac3 | Codec::Eac3 => Some(Framer::new(track.codec)),
            Codec::Aac if track.config.is_none() => Some(Framer::new(Codec::Aac)),
            _ => None,
        };
        let mut state = State {
            is_selected: self.selects_all,
            start: Start::Now,
            framer,
            given: None,
            first: None,
        };
        state.reset(&track);
        self.states.push(state);
        self.tracks.push(track);
        Some(self.tracks.len() - 1)
    }

    /// Finds the track that a configuration is for, or adds it.
    fn read_config(&mut self, tag: &Tag, part: &Part) {
        let units = match part.codec {
            Codec::H264 | Codec::Hevc | Codec::Vvc => {
                let Some(units) = Lengths::parse(part.codec, part.data) else {
                    return;
                };
                Some(units)
            }
            _ => None,
        };
        let config = units.as_ref().map_or(part.data, |(_, units)| units);
        let id = track_id(tag.kind, part.number);
        // Video repeats what changes in the packets. Sound does not, so another
        // configuration is another track.
        let is_same = |track: &Track| {
            let is_video = tag.kind == VIDEO;
            track.id == id
                && (track.codec, track.fourcc) == (part.codec, part.fourcc)
                && (is_video || track.config() == Some(config))
        };
        let found = self.tracks.iter().position(is_same);
        let track = found.or_else(|| self.add_part(tag, part, config, &[]));
        if let Some(track) = track {
            let all = self.configs.entry((tag.kind, part.number)).or_default();
            all.insert(tag.offset, Config { track, units });
        }
    }

    fn add_part(&mut self, tag: &Tag, part: &Part, config: &[u8], data: &[u8]) -> Option<usize> {
        let is_video = tag.kind == VIDEO;
        let kind = if is_video {
            TrackKind::Video
        } else {
            TrackKind::Audio
        };
        let mut video = None;
        if is_video {
            video = codecs::video_info(part.codec, config, data).or_else(|| {
                let (width, height) = self.size.filter(|_| part.number == 0)?;
                Some(VideoInfo {
                    width,
                    height,
                    pixel_aspect: None,
                })
            });
        }
        self.add_track(Track {
            id: track_id(tag.kind, part.number),
            stream_type: part.id,
            codec: part.codec,
            other_kind: Some(kind),
            fourcc: part.fourcc,
            config: Some(config.to_vec()).filter(|config| !config.is_empty()),
            video,
            audio: codecs::audio_info(part.codec, config).or(part.audio.clone()),
            is_encrypted: tag.is_encrypted,
            ..Track::default()
        })
    }

    /// Reads pictures or sound.
    fn read_frames(&mut self, tag: &Tag, part: &Part) {
        let key = (tag.kind, part.number);
        let all = self.configs.get(&key);
        let config = all.and_then(|all| {
            let before = all.range(..tag.offset).next_back();
            // After going to another place, the one before may not be known.
            let config = before.or_else(|| all.iter().next())?.1;
            let track = &self.tracks[config.track];
            ((track.codec, track.fourcc) == (part.codec, part.fourcc)).then_some(config)
        });
        let units = config.and_then(|config| config.units.clone());
        let mut data = part.data;
        let track = match config {
            Some(config) => config.track,
            None => {
                let mut config = &[][..];
                match part.codec {
                    // Nothing can be decoded without it.
                    Codec::H264 | Codec::Hevc | Codec::Vvc => return,
                    Codec::Aac if data[0] != 0xff && !tag.is_encrypted => return,
                    Codec::Vp6 | Codec::Vp6Alpha => (config, data) = data.split_at(1),
                    _ => {}
                }
                let id = track_id(tag.kind, part.number);
                // The other codecs of sound tell what it is themselves.
                let has_details = matches!(
                    part.codec,
                    Codec::Pcm | Codec::FlashAdpcm | Codec::Nellymoser
                );
                let is_same = |track: &Track| {
                    track.id == id
                        && (track.codec, track.fourcc) == (part.codec, part.fourcc)
                        && track.stream_type == part.id
                        && (!has_details || track.audio == part.audio)
                };
                let found = self.tracks.iter().position(is_same);
                match found.or_else(|| self.add_part(tag, part, config, data)) {
                    Some(track) => track,
                    None => return,
                }
            }
        };

        let decoding = tag.time + part.delay;
        let presentation = decoding + part.composition * 1_000_000;
        let state = &mut self.states[track];
        if state.first.is_none() {
            state.first = Some(presentation);
            self.tracks[track].is_encrypted |= tag.is_encrypted;
        }
        if !state.is_selected || tag.is_encrypted || data.is_empty() {
            return;
        }
        if let Some(framer) = &mut state.framer {
            framer.start(Mark {
                // This can be negative.
                presentation: Some(presentation as u64),
                offset: tag.offset,
                ..Mark::default()
            });
            framer.push(data);
            if tag.is_cut {
                framer.gap();
            }
            self.take_frames(track);
            return;
        }

        let mut packet = packet(track, presentation - self.start, tag.offset, Vec::new());
        packet.decode_time = (decoding != presentation).then_some(decoding - self.start);
        packet.is_key = part.is_key;
        packet.is_damaged = tag.is_cut;
        let info = &self.tracks[track];
        packet.duration = info
            .audio()
            .and_then(|audio| codecs::duration(part.codec, audio, info.config(), data));
        if !self.states[track].is_wanted(info, &packet) {
            return;
        }
        packet.data = match units {
            None => data.to_vec(),
            Some((lengths, units)) => {
                let data = lengths.convert(data.to_vec());
                // The parameter sets have changed.
                let given = &mut self.states[track].given;
                if given.as_ref() == Some(&units) {
                    data
                } else {
                    let all = [&units[..], &data].concat();
                    *given = Some(units);
                    all
                }
            }
        };
        self.packets.push_back(packet);
    }

    /// Takes what the framer of a track has found.
    fn take_frames(&mut self, track: usize) {
        while let Some(framer) = &mut self.states[track].framer {
            let Some(frame) = framer.next_frame() else {
                return;
            };
            let time = frame.presentation.map(|time| time as i64 - self.start);
            let packet = Packet {
                time: time.map(|time| time.saturating_add(frame.delay)),
                duration: frame.duration,
                is_key: frame.is_key,
                is_damaged: frame.is_damaged,
                ..packet(track, 0, frame.offset, frame.data)
            };
            self.add_packet(packet);
        }
    }

    fn add_packet(&mut self, packet: Packet) {
        let state = &mut self.states[packet.track];
        if state.is_wanted(&self.tracks[packet.track], &packet) {
            self.packets.push_back(packet);
        }
    }
}

impl State {
    /// Before reading somewhere else.
    fn reset(&mut self, track: &Track) {
        if self.framer.is_some() {
            self.framer = Some(Framer::new(track.codec));
        }
        self.given = track.config.clone();
    }

    /// Whether a packet comes after the start.
    fn is_wanted(&mut self, track: &Track, packet: &Packet) -> bool {
        let is_wanted = match self.start {
            Start::Now => true,
            Start::AtKey => packet.is_key,
            Start::At(offset) => packet.offset >= offset,
            Start::AtTime(start) => {
                let is_video = track.kind() == TrackKind::Video;
                let duration = packet.duration.filter(|_| !is_video);
                packet.time.is_none_or(|time| match duration {
                    Some(duration) => time.saturating_add(duration) > start,
                    None => time >= start,
                }) && packet.is_key
            }
        };
        let is_wanted = is_wanted && self.is_selected;
        if is_wanted {
            self.start = Start::Now;
        }
        is_wanted
    }
}

fn track_id(kind: u8, number: u8) -> u32 {
    match number {
        0 => kind.into(),
        _ => u32::from(kind) << 8 | u32::from(number),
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
