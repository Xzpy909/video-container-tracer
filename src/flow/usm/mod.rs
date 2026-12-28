//! USM of CRI, in chunks that each have a picture, some sound or a subtitle.
//!
//! Tables at the start describe the streams. There is an index of key pictures too, but
//! not all files have it.

mod protection;
mod sound;
mod table;

use std::io::{Read, Seek};

use super::{Contents, MAX_TRACKS, Parts, Place, Unit, read, scaled};
use crate::avi::{Clock, video::Video};
use crate::source::Source;
use crate::windows::u32_at as little_u32_at;
use crate::{Codec, Error, Result, Track, TrackKind, VideoInfo};
use protection::Signs;
use sound::{Header, Sound};
use table::{Table, u16_at, u32_at};

/// The start of a chunk, with all that comes before the contents.
const HEAD: usize = 0x20;

/// Larger chunks only come from damage.
const MAX_CHUNK: u64 = 64 << 20;

/// Up to where to look for headers and signs of encryption.
const PROBE: u64 = 16 << 20;

/// How far the times of sound can be from what comes from counting, in nanoseconds.
const TOLERANCE: i64 = 200_000_000;

pub(super) fn detect(start: &[u8]) -> bool {
    let Some(head) = Head::parse(start) else {
        return false;
    };
    let table = start.get(head.start as usize..);
    start.starts_with(b"CRID") && table.is_some_and(|table| table.starts_with(b"@UTF"))
}

/// What a stream has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Video,
    /// Video that tells how transparent another one is.
    Alpha,
    Sound,
    Subtitle,
    Other,
}

/// What is in a chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    Stream,
    /// A table.
    Header,
    Other,
}

struct Head {
    kind: Kind,
    channel: u8,
    part: Part,
    /// When its contents start, in units of `1 / rate` seconds.
    time: u32,
    rate: u32,
    /// Where the contents start and end, and where the next chunk starts, from the start
    /// of this one.
    start: u64,
    end: u64,
    next: u64,
}

impl Head {
    fn parse(data: &[u8]) -> Option<Head> {
        let kind = match data.get(..4)? {
            b"@SFV" => Kind::Video,
            b"@ALP" => Kind::Alpha,
            b"@SFA" => Kind::Sound,
            b"@SBT" => Kind::Subtitle,
            b"CRID" | b"@CUE" | b"@AHX" | b"@USR" | b"@PST" | b"@STA" => Kind::Other,
            _ => return None,
        };
        let next = 8 + u64::from(u32_at(data, 4)?);
        let start = 8 + u64::from(*data.get(9)?);
        let end = next.checked_sub(u16_at(data, 10)?.into())?;
        if start < HEAD as u64 || start > end || next > MAX_CHUNK {
            return None;
        }
        Some(Head {
            kind,
            channel: *data.get(12)?,
            part: match data.get(15)? & 3 {
                0 => Part::Stream,
                1 => Part::Header,
                _ => Part::Other,
            },
            time: u32_at(data, 16)?,
            rate: u32_at(data, 20)?.max(1),
            start,
            end,
            next,
        })
    }
}

struct Stream {
    kind: Kind,
    channel: u8,
    /// For subtitles, the number of the language.
    language: u32,
    /// How many pictures there are in how many seconds.
    rate: (u32, u32),
    sound: Option<Sound>,
    signs: Signs,
}

/// What is known about the sound of a track before a chunk.
#[derive(Clone, Default)]
struct Progress {
    /// How many units there were since `base`.
    units: u64,
    base: Option<i64>,
    /// The start of a unit that goes on in the next chunk, and where that is.
    rest: Vec<u8>,
    offset: u64,
}

#[derive(Clone, Default)]
pub(crate) struct State {
    position: u64,
    /// For each track.
    progress: Vec<Progress>,
}

pub(crate) struct Usm<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    /// For each track.
    streams: Vec<Stream>,
    duration: Option<i64>,
}

impl<R: Read + Seek> Usm<R> {
    /// Finds all tracks. For subtitles, this has to look at the start of each chunk.
    pub fn open(source: Source<R>) -> Result<Usm<R>> {
        let mut usm = Usm {
            source,
            tracks: Vec::new(),
            streams: Vec::new(),
            duration: None,
        };
        let mut position = 0;
        let mut has_subtitles = false;
        while let Some(head) = usm.go_to_head(&mut position)? {
            let is_known = |(track, stream): (&Track, &Stream)| match track.codec {
                Codec::Adx => stream.sound.is_some() && stream.signs.is_clear(),
                Codec::Hca => stream.sound.is_some(),
                Codec::Vp9 | Codec::Other => true,
                _ => stream.signs.is_clear(),
            };
            let is_complete = usm.tracks.iter().zip(&usm.streams).all(is_known);
            // All headers of streams are before their contents.
            let is_complete = is_complete && head.part == Part::Stream && !usm.streams.is_empty();
            let is_probed = position >= PROBE || is_complete;
            if is_probed && !has_subtitles {
                break;
            }
            has_subtitles |= head.kind == Kind::Subtitle;
            if head.kind == Kind::Other && position < PROBE && !has_subtitles {
                // This has a list of all streams, which may tell it before.
                let data = usm.read_chunk(position, &head)?;
                has_subtitles = data.windows(4).any(|part| part == b"@SBT");
            }
            if head.kind == Kind::Subtitle || position < PROBE && head.part != Part::Other {
                let data = usm.read_chunk(position, &head)?;
                usm.look(&head, &data);
            }
            position += head.next;
        }
        if usm.tracks.is_empty() {
            return Err(Error::Invalid("the headers of the streams are missing"));
        }
        // The same key is for all of them.
        let is_encrypted =
            |(track, stream): (&Track, &Stream)| track.is_encrypted || stream.signs.is_encrypted();
        if usm.tracks.iter().zip(&usm.streams).any(is_encrypted) {
            for track in &mut usm.tracks {
                track.is_encrypted = track.kind() != TrackKind::Subtitle;
            }
        }
        // Sound can start before the video in the file.
        let mut order: Vec<usize> = (0..usm.tracks.len()).collect();
        order.sort_by_key(|&index| usm.streams[index].kind as u8);
        let mut parts: Vec<_> = usm
            .tracks
            .drain(..)
            .zip(usm.streams.drain(..))
            .map(Some)
            .collect();
        let parts = order.into_iter().filter_map(|index| parts[index].take());
        (usm.tracks, usm.streams) = parts.unzip();
        Ok(usm)
    }

    /// The start of the next chunk. This skips what is damaged.
    fn go_to_head(&mut self, position: &mut u64) -> Result<Option<Head>> {
        const PART: usize = 64 << 10;
        while *position < self.source.length() {
            let data = read(&mut self.source, *position, HEAD)?;
            if let Some(head) = Head::parse(&data) {
                return Ok(Some(head));
            }
            *position += 1;
            loop {
                let data = read(&mut self.source, *position, PART)?;
                if data.len() < HEAD {
                    *position = self.source.length();
                    return Ok(None);
                }
                // The upper byte of the size is always 0, and the contents start here.
                let is_start =
                    |part: &[u8]| part[4] < 4 && part[9] == 0x18 && Head::parse(part).is_some();
                if let Some(found) = data.windows(HEAD).position(is_start) {
                    *position += found as u64;
                    break;
                }
                *position += (data.len() - HEAD + 1) as u64;
            }
        }
        Ok(None)
    }

    fn read_chunk(&mut self, position: u64, head: &Head) -> Result<Vec<u8>> {
        let size = (head.end - head.start) as usize;
        read(&mut self.source, position + head.start, size)
    }

    fn find(&self, head: &Head, language: u32) -> Option<usize> {
        self.streams.iter().position(|stream| {
            let is_same = (stream.kind, stream.channel) == (head.kind, head.channel);
            is_same && stream.language == language
        })
    }

    fn add(&mut self, head: &Head, language: u32, track: Track) -> Option<&mut Stream> {
        if self.tracks.len() >= MAX_TRACKS || self.find(head, language).is_some() {
            return None;
        }
        self.tracks.push(track);
        self.streams.push(Stream {
            kind: head.kind,
            channel: head.channel,
            language,
            rate: (30, 1),
            sound: None,
            signs: Signs::default(),
        });
        self.streams.last_mut()
    }

    /// Learns from a chunk.
    fn look(&mut self, head: &Head, data: &[u8]) {
        let id = u32::from(head.channel);
        match (head.kind, head.part) {
            (Kind::Video | Kind::Alpha, Part::Header) => {
                let Some(table) = Table::parse(data) else {
                    return;
                };
                let codec = match table.get("mpeg_codec") {
                    None | Some(1) => Codec::Mpeg1Video,
                    Some(5) => Codec::H264,
                    Some(9) => Codec::Vp9,
                    Some(_) => Codec::Other,
                };
                let shown = table.get("disp_width").zip(table.get("disp_height"));
                let shown = shown.filter(|&(width, height)| width > 0 && height > 0);
                let size = shown.or_else(|| table.get("width").zip(table.get("height")));
                let track = Track {
                    id: id + if head.kind == Kind::Alpha { 0x200 } else { 0 },
                    codec,
                    other_kind: (codec == Codec::Other).then_some(TrackKind::Video),
                    video: size.map(|(width, height)| VideoInfo {
                        width,
                        height,
                        pixel_aspect: None,
                    }),
                    ..Track::default()
                };
                let rate = table.get("framerate_n").zip(table.get("framerate_d"));
                let rate = rate.filter(|&(count, time)| count > 0 && time > 0);
                let Some(stream) = self.add(head, 0, track) else {
                    return;
                };
                stream.rate = rate.unwrap_or(stream.rate);
                let (count, time) = stream.rate;
                if let Some(frames) = table.get("total_frames") {
                    self.lasts(scaled(frames.into(), time.into(), count.into()));
                }
            }
            (Kind::Sound, Part::Header) => {
                let Some(table) = Table::parse(data) else {
                    return;
                };
                let codec = match table.get("audio_codec") {
                    Some(2) => Codec::Adx,
                    Some(4) => Codec::Hca,
                    _ => Codec::Other,
                };
                let track = Track {
                    id: 0x100 + id,
                    codec,
                    other_kind: (codec == Codec::Other).then_some(TrackKind::Audio),
                    ..Track::default()
                };
                self.add(head, 0, track);
                let rate = table.get("sampling_rate").filter(|&rate| rate > 0);
                if let Some((samples, rate)) = table.get("total_samples").zip(rate) {
                    self.lasts(scaled(samples.into(), 1, rate.into()));
                }
            }
            (Kind::Video | Kind::Alpha, Part::Stream) => {
                if let Some(index) = self.find(head, 0) {
                    let track = &self.tracks[index];
                    let height = track.video.as_ref().map_or(0, |video| video.height);
                    self.streams[index].signs.picture(track.codec, height, data);
                }
            }
            (Kind::Sound, Part::Stream) => {
                let Some(index) = self.find(head, 0) else {
                    return;
                };
                let (track, stream) = (&mut self.tracks[index], &mut self.streams[index]);
                if let Some(sound) = &stream.sound {
                    return stream.signs.sound(sound, data);
                }
                if let Some(header) = Header::parse(data) {
                    track.codec = match header.sound {
                        Sound::Adx { .. } => Codec::Adx,
                        Sound::Hca { .. } => Codec::Hca,
                    };
                    track.other_kind = None;
                    track.config = Some(data[..header.size].to_vec());
                    track.audio = Some(header.info);
                    track.is_encrypted = header.is_encrypted;
                    stream.sound = Some(header.sound);
                }
            }
            (Kind::Subtitle, Part::Stream) => {
                if let Some(subtitle) = Subtitle::parse(data) {
                    let track = Track {
                        id: 0x300 + (id << 16) + subtitle.language,
                        codec: Codec::Text,
                        ..Track::default()
                    };
                    self.add(head, subtitle.language, track);
                }
            }
            _ => {}
        }
    }

    /// A stream has this duration.
    fn lasts(&mut self, duration: i64) {
        if duration > 0 {
            self.duration = self.duration.max(Some(duration));
        }
    }

    fn add_pictures(&self, track: usize, head: &Head, unit: Unit, units: &mut Vec<Unit>) {
        let (count, seconds) = self.streams[track].rate;
        let place = u128::from(head.time) * u128::from(count);
        let divisor = u128::from(head.rate) * u128::from(seconds);
        let place = ((place + divisor / 2) / divisor).min(1 << 40) as u64;
        let mut add = |number, is_key, data: Vec<u8>| {
            units.push(Unit {
                track,
                is_damaged: unit.is_damaged,
                offset: unit.offset,
                place: Some(Place {
                    number: place + number,
                    clock: Clock {
                        scale: seconds,
                        rate: count,
                        size: 0,
                        start: 0,
                    },
                    base: 0,
                }),
                is_key,
                data,
                ..Unit::default()
            });
        };
        if self.tracks[track].codec != Codec::Vp9 {
            // The contents tell more.
            return add(0, false, unit.data);
        }
        // This is a file in IVF.
        const FRAME_HEAD: usize = 12;
        let mut rest = &unit.data[..];
        if rest.starts_with(b"DKIF") {
            rest = rest.get(32..).unwrap_or_default();
        }
        for number in 0.. {
            let Some(size) = little_u32_at(rest, 0) else {
                return;
            };
            let end = (FRAME_HEAD + size as usize).min(rest.len());
            let frame = rest.get(FRAME_HEAD..end).unwrap_or_default();
            if !frame.is_empty() {
                add(number, is_vp9_key(frame), frame.to_vec());
            }
            rest = &rest[end..];
        }
    }

    fn add_sound(
        &self,
        track: usize,
        time: i64,
        unit: Unit,
        progress: &mut Progress,
        units: &mut Vec<Unit>,
    ) {
        let Some(sound) = self.streams[track].sound else {
            return;
        };
        let mut data = &unit.data[..];
        // The header is the configuration.
        let config = self.tracks[track].config.as_deref().unwrap_or_default();
        if !config.is_empty() && data.starts_with(config) {
            data = &data[config.len()..];
            *progress = Progress::default();
        }
        let (samples, rate) = sound.samples();
        let time_of = |units: u64| scaled(units as i64, samples.into(), rate.into());
        let expected = |progress: &Progress| Some(progress.base? + time_of(progress.units));
        if unit.is_after_gap
            || expected(progress).is_none_or(|expected| expected.abs_diff(time) > TOLERANCE as u64)
        {
            *progress = Progress {
                base: Some(time),
                ..Progress::default()
            };
        }
        let has_rest = !progress.rest.is_empty();
        let offset = if has_rest {
            progress.offset
        } else {
            unit.offset
        };
        let mut all = std::mem::take(&mut progress.rest);
        all.extend(data);
        let parts = all.chunks_exact(sound.unit());
        let rest = parts.remainder().to_vec();
        let count = parts.clone().take_while(|part| !sound.is_end(part)).count();
        let is_end = count < parts.len() || sound.is_end(&rest);
        let step = sound.packet(count).max(1);
        let mut first = progress.units;
        for data in all[..count * sound.unit()].chunks(step * sound.unit()) {
            let next = first + (data.len() / sound.unit()) as u64;
            let base = progress.base.unwrap_or(time);
            units.push(Unit {
                track,
                time: Some(base + time_of(first)),
                duration: Some(time_of(next) - time_of(first)),
                is_key: true,
                offset: if first == progress.units {
                    offset
                } else {
                    unit.offset
                },
                data: data.to_vec(),
                ..Unit::default()
            });
            first = next;
        }
        progress.units = first;
        // After the end there is only padding.
        progress.rest = if is_end { Vec::new() } else { rest };
        progress.offset = if has_rest && count == 0 {
            offset
        } else {
            unit.offset
        };
    }
}

/// Whether decoding can start with a frame of VP9.
fn is_vp9_key(frame: &[u8]) -> bool {
    let first = frame[0];
    // The profile has a bit more if it is 3.
    let shift = if first >> 4 & 3 == 3 { 1 } else { 2 };
    // It is not one that was decoded before, and does not refer to others.
    first >> 6 == 2 && first >> shift & 3 == 0
}

struct Subtitle<'a> {
    language: u32,
    time: i64,
    duration: i64,
    text: &'a [u8],
}

impl Subtitle<'_> {
    fn parse(data: &[u8]) -> Option<Subtitle<'_>> {
        /// There are never as many.
        const MAX_LANGUAGE: u32 = 0xff;
        const TEXT: usize = 20;
        let number = |index: usize| little_u32_at(data, 4 * index);
        let language = number(0).filter(|&language| language <= MAX_LANGUAGE)?;
        let rate = number(1).filter(|&rate| rate > 0)?;
        let time = |index| Some(scaled(number(index)?.into(), 1, rate.into()));
        let size = number(4)? as usize;
        let text = data.get(TEXT..)?;
        let text = &text[..size.min(text.len())];
        let end = text.iter().position(|&byte| byte == 0);
        Some(Subtitle {
            language,
            time: time(2)?,
            duration: time(3)?,
            text: &text[..end.unwrap_or(text.len())],
        })
    }
}

impl<R: Read + Seek> Parts for Usm<R> {
    type State = State;

    fn start(&self) -> State {
        State::default()
    }

    fn position(state: &State) -> u64 {
        state.position
    }

    fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    fn tracks_mut(&mut self) -> &mut Vec<Track> {
        &mut self.tracks
    }

    fn contents(&self, track: usize) -> Contents {
        match self.tracks[track].kind() {
            TrackKind::Video => {
                let video = Video::new(self.tracks[track].codec, None);
                Contents::Pictures(Box::new(video), None)
            }
            _ => Contents::Whole,
        }
    }

    fn duration(&self) -> Option<i64> {
        self.duration
    }

    fn next(&mut self, state: &mut State, units: &mut Vec<Unit>) -> Result<bool> {
        let mut position = state.position;
        let Some(head) = self.go_to_head(&mut position)? else {
            state.position = position;
            return Ok(false);
        };
        let is_after_gap = position != state.position;
        state.position = position + head.next;
        state
            .progress
            .resize(self.tracks.len(), Progress::default());
        if is_after_gap {
            state.progress.fill(Progress::default());
        }
        let is_wanted = head.kind != Kind::Other && head.part == Part::Stream;
        let is_free = |track: &usize| !self.tracks[*track].is_encrypted;
        let track = self.find(&head, 0).filter(is_free);
        if !is_wanted || track.is_none() && head.kind != Kind::Subtitle {
            return Ok(true);
        }
        let data = self.read_chunk(position, &head)?;
        let is_damaged = (data.len() as u64) < head.end - head.start;
        if head.kind == Kind::Subtitle {
            let Some(subtitle) = Subtitle::parse(&data) else {
                return Ok(true);
            };
            if let Some(track) = self.find(&head, subtitle.language) {
                units.push(Unit {
                    track,
                    time: Some(subtitle.time),
                    duration: Some(subtitle.duration),
                    is_key: true,
                    is_damaged,
                    offset: position,
                    data: subtitle.text.to_vec(),
                    ..Unit::default()
                });
            }
            return Ok(true);
        }
        let Some(track) = track else {
            return Ok(true);
        };
        let time = scaled(head.time.into(), 1, head.rate.into());
        let unit = Unit {
            track,
            is_after_gap,
            is_damaged,
            offset: position,
            data,
            ..Unit::default()
        };
        match head.kind {
            Kind::Sound if self.tracks[track].codec != Codec::Other => {
                self.add_sound(track, time, unit, &mut state.progress[track], units);
            }
            Kind::Sound => units.push(Unit {
                time: Some(time),
                is_key: true,
                ..unit
            }),
            _ => self.add_pictures(track, &head, unit, units),
        }
        Ok(true)
    }
}
