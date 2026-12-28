//! NSV, in chunks that each have a picture and the sound of the same time.
//!
//! A chunk has no time, but all pictures last equally long. Those that did not change are
//! empty. Some chunks start with what the decoder needs to know, so that a file can be
//! the middle of a stream.

use std::io::{Read, Seek};

use super::{Contents, MAX_TRACKS, Parts, Place, Unit, read, scaled};
use crate::avi::{Clock, video::Video};
use crate::frames::Framer;
use crate::source::Source;
use crate::windows::{text, u16_at, u32_at};
use crate::{AudioInfo, Codec, PcmFormat, Result, Track, TrackKind, VideoInfo, language};

const FILE: &[u8] = b"NSVf";
const SYNC: &[u8] = b"NSVs";
/// Before the other chunks.
const NO_SYNC: &[u8] = &[0xef, 0xbe];

const MAX_VIDEO: usize = 0x80000;
const MAX_SOUND: usize = 0x8000;

/// The start of a chunk that is not one of `SYNC`, and of one that is.
const HEAD: usize = 7;
const SYNC_HEAD: usize = 24;

/// How many bytes come before uncompressed sound.
const PCM_HEAD: usize = 4;

/// If chunks follow each other this often, it is no accident.
const CHAIN: usize = 3;

pub(super) fn detect(start: &[u8]) -> bool {
    if start.starts_with(FILE) && u32_at(start, 4).is_some_and(|size| size >= 28) {
        return true;
    }
    let mut from = 0;
    while let Some(found) = find(&start[from..], SYNC) {
        from += found;
        let mut at = from;
        let mut count = 0;
        while let Some(head) = start.get(at..).and_then(Head::parse) {
            at += head.end;
            count += 1;
            if count == CHAIN {
                return true;
            }
        }
        // A chunk can be larger than what there is here.
        if count > 0 && at >= start.len() && (from == 0 || count > 1) {
            return true;
        }
        from += SYNC.len();
    }
    false
}

fn find(data: &[u8], pattern: &[u8]) -> Option<usize> {
    data.windows(pattern.len()).position(|part| part == pattern)
}

/// What a chunk with `SYNC` says about those after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Sync {
    video: [u8; 4],
    sound: [u8; 4],
    width: u16,
    height: u16,
    /// A unit of time lasts `scale / rate` seconds.
    scale: u32,
    rate: u32,
    /// How much later the sound is than the pictures, in milliseconds.
    delay: i16,
}

struct Head {
    sync: Option<Sync>,
    /// How many other things come before the picture.
    extras: usize,
    /// Where the parts start and end, from the start of the chunk.
    start: usize,
    sound: usize,
    end: usize,
}

impl Head {
    fn parse(data: &[u8]) -> Option<Head> {
        let mut sync = None;
        let mut at = NO_SYNC.len();
        if data.starts_with(SYNC) {
            let fourcc = |at: usize| <[u8; 4]>::try_from(data.get(at..at + 4)?).ok();
            let (scale, rate) = rate(*data.get(16)?);
            let found = Sync {
                video: fourcc(4)?,
                sound: fourcc(8)?,
                width: u16_at(data, 12)?,
                height: u16_at(data, 14)?,
                scale,
                rate,
                delay: u16_at(data, 17)? as i16,
            };
            let mut letters = found.video.iter().chain(&found.sound);
            if !letters.all(|&byte| byte == 0 || (0x20..0x7f).contains(&byte)) {
                return None;
            }
            sync = Some(found);
            at = SYNC_HEAD - 5;
        } else if !data.starts_with(NO_SYNC) {
            return None;
        }
        let first = *data.get(at)?;
        let video = usize::from(u16_at(data, at + 1)?) << 4 | usize::from(first >> 4);
        let sound = usize::from(u16_at(data, at + 3)?);
        if video > MAX_VIDEO || sound > MAX_SOUND {
            return None;
        }
        let start = at + 5;
        Some(Head {
            sync,
            extras: usize::from(first & 15),
            start,
            sound: start + video,
            end: start + video + sound,
        })
    }
}

/// How long a unit of time is.
fn rate(byte: u8) -> (u32, u32) {
    if byte & 0x80 == 0 {
        return (1, u32::from(byte.max(1)));
    }
    let number = u32::from(byte >> 2 & 0x1f);
    let (mut scale, mut rate) = match number {
        16.. => (1, number - 15),
        _ => (number + 1, 1),
    };
    if byte & 1 != 0 {
        scale *= 1001;
        rate *= 1000;
    }
    rate *= match byte & 3 {
        3 => 24,
        2 => 25,
        _ => 30,
    };
    (scale, rate)
}

#[derive(Clone)]
pub(crate) struct State {
    position: u64,
    sync: Option<Sync>,
    /// The time of the last change of the rate, and how many chunks came since then.
    base: i64,
    count: u64,
    is_after_gap: bool,
}

pub(crate) struct Nsv<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    start: u64,
    duration: Option<i64>,
}

impl<R: Read + Seek> Nsv<R> {
    pub fn open(mut source: Source<R>) -> Result<Nsv<R>> {
        let mut start = 0;
        let mut duration = None;
        let header = read(&mut source, 0, 28)?;
        if header.starts_with(FILE) {
            start = u32_at(&header, 4).map_or(0, u64::from);
            let size = u32_at(&header, 8).map(u64::from);
            let is_whole = size.is_some_and(|size| size <= source.length());
            let time = u32_at(&header, 12).filter(|&time| time != 0 && time != u32::MAX);
            duration = time.filter(|_| is_whole);
        }
        Ok(Nsv {
            source,
            tracks: Vec::new(),
            start,
            duration: duration.map(|time| i64::from(time) * 1_000_000),
        })
    }

    fn head(&mut self, position: u64) -> Result<Option<Head>> {
        let mut data = read(&mut self.source, position, HEAD)?;
        if data.starts_with(SYNC) {
            data = read(&mut self.source, position, SYNC_HEAD)?;
        }
        Ok(Head::parse(&data))
    }

    /// Finds the next place that some chunks can follow.
    fn resync(&mut self, mut position: u64, needs_sync: bool) -> Result<u64> {
        const PART: usize = 64 << 10;
        /// In some files, a few bytes were added in many places.
        const NEAR: u64 = 16;
        let near = position + NEAR;
        loop {
            let data = read(&mut self.source, position, PART)?;
            if data.len() < HEAD {
                return Ok(self.source.length());
            }
            for (at, bytes) in (position..).zip(data.windows(4)) {
                if bytes != SYNC && (needs_sync || !bytes.starts_with(NO_SYNC)) {
                    continue;
                }
                let is_near = at < near && !needs_sync;
                if is_near && self.head(at)?.is_some() || self.is_chain(at)? {
                    return Ok(at);
                }
            }
            position += (data.len() - 3) as u64;
        }
    }

    fn is_chain(&mut self, mut position: u64) -> Result<bool> {
        for _ in 0..CHAIN {
            if position == self.source.length() {
                break;
            }
            let Some(head) = self.head(position)? else {
                return Ok(false);
            };
            position += head.end as u64;
        }
        Ok(true)
    }

    /// The track for contents of some kind, or `None` if there are too many.
    fn track(&mut self, wanted: Track) -> Option<usize> {
        let found = self.tracks.iter().position(|track| {
            let is_same = (track.kind(), track.fourcc) == (wanted.kind(), wanted.fourcc);
            is_same && track.name == wanted.name
        });
        found.or_else(|| {
            let is_free = self.tracks.len() < MAX_TRACKS;
            is_free.then(|| {
                self.tracks.push(wanted);
                self.tracks.len() - 1
            })
        })
    }

    fn video_track(&mut self, sync: &Sync) -> Option<usize> {
        let codec = match &sync.video {
            b"NONE" | &[0, 0, 0, 0] => return None,
            b"VP3 " | b"VP30" | b"VP31" => Codec::Vp3,
            [b'V', b'P', b'5', _] => Codec::Vp5,
            [b'V', b'P', b'6', _] => Codec::Vp6,
            b"RGB3" | b"YV12" => Codec::Uncompressed,
            fourcc => crate::windows::video_codec(*fourcc),
        };
        self.track(Track {
            id: 0,
            codec,
            other_kind: (codec == Codec::Other).then_some(TrackKind::Video),
            fourcc: Some(sync.video),
            video: Some(VideoInfo {
                width: sync.width.into(),
                height: sync.height.into(),
                pixel_aspect: None,
            }),
            ..Track::default()
        })
    }

    /// `data` is some of the sound, or empty.
    fn sound_track(&mut self, sync: &Sync, data: &[u8]) -> Option<usize> {
        let codec = match &sync.sound {
            b"NONE" | &[0, 0, 0, 0] => return None,
            b"MP3 " => Codec::Mp3,
            b"AAC " | b"AACP" | b"VLB " => Codec::Aac,
            b"PCM " => Codec::Pcm,
            b"SPX " => Codec::Speex,
            _ => Codec::Other,
        };
        let track = self.track(Track {
            id: 1,
            codec,
            other_kind: (codec == Codec::Other).then_some(TrackKind::Audio),
            fourcc: Some(sync.sound),
            ..Track::default()
        })?;
        let audio = &mut self.tracks[track].audio;
        let is_new = codec == Codec::Pcm && audio.is_none();
        if let (true, &[bits, channels, first, second, ..]) = (is_new, data) {
            *audio = Some(AudioInfo {
                channels: channels.into(),
                sample_rate: u16::from_le_bytes([first, second]).into(),
                pcm: Some(PcmFormat {
                    bits: bits.into(),
                    is_float: false,
                    is_signed: bits > 8,
                    is_big_endian: false,
                }),
            });
        }
        Some(track)
    }

    /// Subtitles start some pictures after this one.
    fn add_subtitles(
        &mut self,
        mut data: &[u8],
        state: &State,
        offset: u64,
        units: &mut Vec<Unit>,
    ) {
        let Some(sync) = state.sync else {
            return;
        };
        while let Some(size) = u16_at(data, 0).map(usize::from).filter(|&size| size > 0) {
            let Some(entry) = data.get(2..2 + size) else {
                return;
            };
            data = &data[2 + size..];
            let mut parts = entry.splitn(3, |&byte| byte == 0);
            let (Some(name), Some(words), Some(rest)) = (parts.next(), parts.next(), parts.next())
            else {
                continue;
            };
            let (Some(delay), Some(count)) = (u16_at(rest, 0), u32_at(rest, 2)) else {
                continue;
            };
            let name = text(name).filter(|name| !name.is_empty());
            let track = self.track(Track {
                id: 2,
                codec: Codec::Text,
                language: name.as_deref().and_then(language::find),
                name,
                ..Track::default()
            });
            let Some(track) = track.filter(|_| !words.is_empty()) else {
                continue;
            };
            let time = |count: u64| scaled(count as i64, sync.scale.into(), sync.rate.into());
            units.push(Unit {
                track,
                time: Some(state.base + time(state.count + u64::from(delay))),
                duration: Some(time(count.into())),
                is_key: true,
                offset,
                data: words.to_vec(),
                ..Unit::default()
            });
        }
    }
}

/// Whether decoding can start with a picture, for the codecs of On2.
fn is_key(codec: Codec, picture: &[u8]) -> bool {
    match codec {
        Codec::Vp3 | Codec::Vp5 | Codec::Vp6 => picture.first().is_some_and(|byte| byte < &0x80),
        Codec::Uncompressed => true,
        _ => false,
    }
}

impl<R: Read + Seek> Parts for Nsv<R> {
    type State = State;

    fn start(&self) -> State {
        State {
            position: self.start,
            sync: None,
            base: 0,
            count: 0,
            is_after_gap: false,
        }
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
        let codec = self.tracks[track].codec;
        match codec {
            Codec::Mp3 | Codec::Aac => Contents::Stream(Box::new(Framer::new(codec))),
            _ if self.tracks[track].kind() == TrackKind::Video => {
                Contents::Pictures(Box::new(Video::new(codec, None)), None)
            }
            _ => Contents::Whole,
        }
    }

    fn duration(&self) -> Option<i64> {
        self.duration
    }

    fn next(&mut self, state: &mut State, units: &mut Vec<Unit>) -> Result<bool> {
        if state.position >= self.source.length() {
            return Ok(false);
        }
        let head = self.head(state.position)?;
        // Before the first `SYNC`, nothing is known.
        let head = head.filter(|head| state.sync.is_some() || head.sync.is_some());
        let Some(head) = head else {
            let from = state.position + u64::from(state.sync.is_some());
            state.position = self.resync(from, state.sync.is_none())?;
            state.is_after_gap = true;
            return Ok(true);
        };
        if let Some(sync) = head.sync {
            let before = state.sync.replace(sync);
            let is_other = |before: &Sync| (before.scale, before.rate) != (sync.scale, sync.rate);
            if let Some(before) = before.filter(is_other) {
                let passed = scaled(state.count as i64, before.scale.into(), before.rate.into());
                state.base = state.base.saturating_add(passed);
                state.count = 0;
            }
        }
        let Some(sync) = state.sync else {
            return Ok(true);
        };
        let offset = state.position;
        let mut data = read(&mut self.source, offset, head.end)?;
        state.position += head.end as u64;
        let is_cut = data.len() < head.end;
        data.resize(data.len().max(head.start), 0);
        let (rest, sound) = data.split_at(head.sound.min(data.len()));
        let mut picture = &rest[head.start..];
        let video_track = self.video_track(&sync);
        let sound_track = self.sound_track(&sync, sound);
        for _ in 0..head.extras {
            let Some(size) = u16_at(picture, 0).map(usize::from) else {
                break;
            };
            let end = (6 + size).min(picture.len());
            if picture.get(2..6) == Some(b"SUBT") {
                self.add_subtitles(&picture[6..end], state, offset, units);
            }
            picture = &picture[end..];
        }
        if let Some(track) = video_track.filter(|_| !picture.is_empty()) {
            units.push(Unit {
                track,
                place: Some(Place {
                    number: state.count,
                    clock: Clock {
                        scale: sync.scale,
                        rate: sync.rate,
                        size: 0,
                        start: 0,
                    },
                    base: state.base,
                }),
                is_key: is_key(self.tracks[track].codec, picture),
                is_damaged: is_cut && sound.is_empty(),
                offset,
                data: picture.to_vec(),
                ..Unit::default()
            });
        }
        if let Some(track) = sound_track.filter(|_| !sound.is_empty()) {
            let time = scaled(state.count as i64, sync.scale.into(), sync.rate.into());
            let is_pcm = self.tracks[track].codec == Codec::Pcm;
            let sound = match is_pcm {
                true => sound.get(PCM_HEAD..).unwrap_or_default(),
                false => sound,
            };
            let audio = self.tracks[track].audio.as_ref().filter(|_| is_pcm);
            let duration = audio.and_then(|audio| {
                let bits = u64::from(audio.channels) * u64::from(audio.pcm.as_ref()?.bits);
                let rate = bits / 8 * u64::from(audio.sample_rate);
                (rate > 0).then(|| scaled(sound.len() as i64, 1, rate))
            });
            units.push(Unit {
                track,
                time: Some(state.base + time + i64::from(sync.delay) * 1_000_000),
                duration,
                is_key: true,
                is_after_gap: state.is_after_gap,
                is_damaged: is_cut,
                offset,
                data: sound.to_vec(),
                ..Unit::default()
            });
            state.is_after_gap = false;
        }
        state.count += 1;
        Ok(true)
    }
}
