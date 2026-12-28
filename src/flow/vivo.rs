//! VIVO, in small packets that have parts of pictures or some sound.
//!
//! A picture has the number of its unit of time as in H.263, of which only the lower
//! bits are there. Sound has no times.

use std::io::{Read, Seek};

use super::{Contents, Parts, Unit, read, scaled};
use crate::source::Source;
use crate::{AudioInfo, Codec, Result, Track, VideoInfo};

/// Before packets that tell their size, also those that have always the same.
const HAS_SIZE: u8 = 0x82;

/// The kinds of packets.
const TEXT: u8 = 0;
const VIDEO: u8 = 1;
const VIDEO_END: u8 = 2;
const SIREN: u8 = 3;
const G7231: u8 = 4;

/// Pictures are much smaller.
const MAX_PICTURE: usize = 1 << 20;

/// How many packets to look at for finding out about the tracks.
const PROBE: usize = 2000;
/// How many pictures to look at, if there is sound.
const PICTURES: u32 = 20;

pub(super) fn detect(start: &[u8]) -> bool {
    /// This is after an empty line.
    const VERSION: &[u8] = b"Version:Vivo/";
    let head = &start[..start.len().min(32)];
    head.first() == Some(&0) && head.windows(VERSION.len()).any(|text| text == VERSION)
}

/// The start of a packet.
struct Head {
    kind: u8,
    /// The lower bits of a number that counts units of time, for video.
    number: u8,
    has_size: bool,
    /// Where the contents start and end, from the start of the packet.
    start: usize,
    end: usize,
}

impl Head {
    fn parse(data: &[u8]) -> Option<Head> {
        let (has_size, first) = match *data.first()? {
            HAS_SIZE => (true, 1),
            _ => (false, 0),
        };
        let byte = *data.get(first)?;
        let kind = byte >> 4;
        let mut start = first + 1;
        let mut size = match kind {
            VIDEO => 128,
            SIREN => 40,
            G7231 => 24,
            TEXT | VIDEO_END => 0,
            _ => return None,
        };
        if has_size || matches!(kind, TEXT | VIDEO_END) {
            size = 0;
            loop {
                let byte = *data.get(start)?;
                size = size << 7 | usize::from(byte & 0x7f);
                start += 1;
                if byte & 0x80 == 0 {
                    break;
                }
                if start > first + 3 {
                    return None;
                }
            }
        }
        Some(Head {
            kind,
            number: byte & 15,
            has_size,
            start,
            end: start + size,
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct State {
    position: u64,
    /// The unit of time of the last picture, and what the file says of it.
    time: i64,
    number: u8,
    /// How many frames of both kinds of sound there were.
    frames: [i64; 2],
}

/// A picture that is not complete yet.
struct Picture {
    offset: u64,
    /// That of its first packet.
    number: u8,
    data: Vec<u8>,
}

pub(crate) struct Vivo<R> {
    source: Source<R>,
    tracks: Vec<Track>,
    is_version_2: bool,
    /// Whether numbers in packets tell how much time passed. This also means that pictures
    /// have eight bits of their time and not five.
    is_relative: bool,
    /// Whether pictures tell how much time passed too. Vivo's program for the Mac wrote
    /// such files.
    has_steps: bool,
    /// How many pictures look like that, and how many there were.
    signs: (u32, u32),
    /// A unit of time lasts `scale / rate` seconds.
    scale: u64,
    rate: u64,
    size: Option<(u32, u32)>,
    duration: Option<i64>,
}

impl<R: Read + Seek> Vivo<R> {
    pub fn open(source: Source<R>) -> Result<Vivo<R>> {
        let mut vivo = Vivo {
            source,
            tracks: Vec::new(),
            is_version_2: false,
            is_relative: false,
            has_steps: false,
            signs: (0, 0),
            scale: 1,
            rate: 30,
            size: None,
            duration: None,
        };
        vivo.read_header()?;
        let mut state = State::default();
        for _ in 0..PROBE {
            let is_complete = vivo.tracks.len() > 1 && vivo.signs.1 >= PICTURES;
            if is_complete || !vivo.next(&mut state, &mut Vec::new())? {
                break;
            }
        }
        let (same, all) = vivo.signs;
        vivo.has_steps = vivo.is_relative && all > 2 && same * 5 > all * 4;
        vivo.tracks.sort_by_key(|track| track.id);
        Ok(vivo)
    }

    fn read_header(&mut self) -> Result<()> {
        const MAX_TEXT: usize = 64 << 10;
        let data = read(&mut self.source, 0, MAX_TEXT)?;
        let mut text = String::new();
        let mut rest = &data[..];
        while let Some(head) = Head::parse(rest).filter(|head| head.kind == TEXT) {
            let end = head.end.min(rest.len());
            text.push_str(&String::from_utf8_lossy(&rest[head.start..end]));
            text.push('\n');
            rest = &rest[end..];
        }
        // A second time, some are for something else.
        let find = |name: &str| {
            let mut lines = text
                .split(['\r', '\n'])
                .filter_map(|line| line.split_once(':'));
            let found = lines.find(|(key, _)| key.trim() == name);
            found.map(|(_, value)| value.trim().to_owned())
        };
        let number = |name| find(name)?.parse::<u32>().ok().filter(|&number| number > 0);
        self.is_version_2 = find("Version").is_some_and(|version| version.starts_with("Vivo/2"));
        self.is_relative = find("TimestampType").is_some_and(|kind| kind == "relative");
        let unit = number("TimeUnitNumerator").zip(number("TimeUnitDenominator"));
        if let Some((scale, rate)) = unit {
            (self.scale, self.rate) = (scale.into(), u64::from(rate) * 1000);
        }
        self.size = number("Width").zip(number("Height"));
        // Often there is only a part of the file.
        let is_whole = number("Length").is_none_or(|size| u64::from(size) <= self.source.length());
        let duration = number("Duration").filter(|_| is_whole);
        self.duration = duration.map(|duration| i64::from(duration) * 1_000_000);
        Ok(())
    }

    fn head(&mut self, position: u64) -> Result<Option<Head>> {
        Ok(Head::parse(&read(&mut self.source, position, 5)?))
    }

    /// Finds the next place that many packets can follow.
    fn resync(&mut self, mut position: u64) -> Result<u64> {
        const PACKETS: usize = 12;
        while position < self.source.length() {
            let mut next = position;
            let mut count = 0;
            while count < PACKETS && next < self.source.length() {
                let Some(head) = self.head(next)? else {
                    break;
                };
                if head.kind == TEXT {
                    break;
                }
                next += head.end as u64;
                count += 1;
            }
            if count == PACKETS || count > 0 && next == self.source.length() {
                return Ok(position);
            }
            position += 1;
        }
        Ok(position)
    }

    /// The track that packets of a kind belong to.
    fn track(&mut self, kind: u8) -> usize {
        let found = self.tracks.iter().position(|track| track.id == kind.into());
        found.unwrap_or_else(|| {
            let sound = |sample_rate| {
                Some(AudioInfo {
                    channels: 1,
                    sample_rate,
                    pcm: None,
                })
            };
            let (codec, audio) = match kind {
                SIREN => (Codec::Siren, sound(16000)),
                G7231 => (Codec::G7231, sound(8000)),
                _ if self.is_version_2 => (Codec::VivoVideo, None),
                _ => (Codec::H263, None),
            };
            self.tracks.push(Track {
                id: kind.into(),
                codec,
                audio,
                ..Track::default()
            });
            self.tracks.len() - 1
        })
    }

    fn add_sound(&mut self, state: &mut State, kind: u8, data: &[u8], units: &mut Vec<Unit>) {
        let (size, duration) = match kind {
            SIREN => (40, 20_000_000),
            _ => (24, 30_000_000),
        };
        let track = self.track(kind);
        let count = &mut state.frames[usize::from(kind == SIREN)];
        for frame in data.chunks(size) {
            units.push(Unit {
                track,
                time: Some(*count * duration),
                duration: Some(duration),
                is_key: true,
                is_damaged: frame.len() < size,
                offset: state.position,
                data: frame.to_vec(),
                ..Unit::default()
            });
            *count += 1;
        }
    }

    fn add_picture(
        &mut self,
        state: &mut State,
        picture: Picture,
        is_damaged: bool,
        units: &mut Vec<Unit>,
    ) {
        let &[_, _, first, second, third, ..] = &picture.data[..] else {
            return;
        };
        let number = (first & 3) << 6 | second >> 2;
        let step = number.wrapping_sub(state.number);
        state.time += i64::from(match (self.is_relative, self.has_steps) {
            (false, _) => step & 31,
            (true, false) => step,
            (true, true) => number,
        });
        state.number = number;
        self.signs.0 += u32::from(number & 15 == picture.number);
        self.signs.1 += 1;
        let track = self.track(VIDEO);
        if self.tracks[track].video.is_none() {
            let size = self.size.or(match third >> 2 & 7 {
                1 => Some((128, 96)),
                2 => Some((176, 144)),
                3 => Some((352, 288)),
                _ => None,
            });
            self.tracks[track].video = size.map(|(width, height)| VideoInfo {
                width,
                height,
                pixel_aspect: None,
            });
        }
        units.push(Unit {
            track,
            time: Some(scaled(state.time, self.scale, self.rate)),
            is_key: third & 2 == 0,
            is_damaged,
            offset: picture.offset,
            data: picture.data,
            ..Unit::default()
        });
    }
}

impl<R: Read + Seek> Parts for Vivo<R> {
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

    fn contents(&self, _: usize) -> Contents {
        Contents::Whole
    }

    fn duration(&self) -> Option<i64> {
        self.duration
    }

    /// Goes on until a picture is complete. There is some sound before it or between.
    fn next(&mut self, state: &mut State, units: &mut Vec<Unit>) -> Result<bool> {
        const MAX_PACKETS: usize = 2000;
        let mut picture: Option<Picture> = None;
        for _ in 0..MAX_PACKETS {
            let Some(head) = self.head(state.position)? else {
                if let Some(picture) = picture.take() {
                    self.add_picture(state, picture, true, units);
                }
                if state.position >= self.source.length() {
                    return Ok(false);
                }
                state.position = self.resync(state.position + 1)?;
                continue;
            };
            let start = state.position + head.start as u64;
            let size = head.end - head.start;
            let data = match head.kind {
                TEXT => Vec::new(),
                _ => read(&mut self.source, start, size)?,
            };
            let is_cut = data.len() < size;
            let is_sound = matches!(head.kind, SIREN | G7231);
            if head.kind == TEXT {
                state.position += head.end as u64;
                continue;
            }
            // Sound with its size is the end of a picture, if one is not complete.
            if is_sound && (picture.is_none() || !head.has_size) {
                self.add_sound(state, head.kind, &data, units);
                state.position += head.end as u64;
                continue;
            }
            let is_start = matches!(data[..], [0, 0, 0x80..=0x83, ..]);
            if is_start || data.is_empty() {
                if let Some(picture) = picture.take() {
                    // An empty part is there if the size of the last one is not special.
                    // Otherwise, this one comes with the next part.
                    let is_end = data.is_empty() && !is_cut;
                    state.position += if is_end { head.end as u64 } else { 0 };
                    self.add_picture(state, picture, !is_end, units);
                    return Ok(true);
                }
            }
            let offset = state.position;
            state.position += head.end as u64;
            if is_start {
                picture = Some(Picture {
                    offset,
                    number: head.number,
                    data: Vec::new(),
                });
            }
            // Without its start, it is of no use.
            let Some(mut open) = picture.take() else {
                continue;
            };
            open.data.extend(data);
            let is_end = head.kind != VIDEO || head.has_size;
            if is_end || is_cut || open.data.len() > MAX_PICTURE {
                self.add_picture(state, open, !is_end || is_cut, units);
                return Ok(true);
            }
            picture = Some(open);
        }
        if let Some(picture) = picture {
            self.add_picture(state, picture, true, units);
        }
        Ok(true)
    }
}
