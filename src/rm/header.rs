//! The objects before the data, and the headers of RealVideo and RealAudio in them.

use crate::frames::{aac_config, reduced};
use crate::windows::text;
use crate::{AudioInfo, Codec, Track, TrackKind, VideoInfo};

/// Starts the header of a sound track, and also files that have only that.
pub(super) const SOUND: [u8; 4] = *b".ra\xfd";

pub(super) fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(*data.get(at..)?.first_chunk()?))
}

pub(super) fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(*data.get(at..)?.first_chunk()?))
}

fn fourcc_at(data: &[u8], at: usize) -> Option<[u8; 4]> {
    data.get(at..)?.first_chunk().copied()
}

/// Reads a text that has its size in a byte before it, and returns what comes after
/// it.
fn short_text(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let (&size, rest) = data.split_first()?;
    rest.split_at_checked(size.into())
}

/// What an `MDPR` object says about a stream.
#[derive(Debug)]
pub(super) struct Stream {
    pub number: u16,
    /// Usually one. Recordings of streams have one for each bit rate that the server
    /// had, but only use some of them.
    pub versions: Vec<Version>,
    /// If there are several, which of them a rule stands for.
    rules: Vec<u16>,
}

/// How the contents of a stream are coded.
#[derive(Debug, Clone, Default)]
pub(super) struct Version {
    pub track: Track,
    pub layout: Layout,
}

/// How sound is stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Layout {
    pub order: Order,
    /// How many packets belong together, and the size of each.
    pub rows: usize,
    pub row: usize,
    /// The size of what the decoder takes at once, and how many samples per channel
    /// that is. They are 0 if they are not known.
    pub frame: usize,
    pub samples: u32,
}

/// The order of the frames of sound. They are mixed up, so that a packet that gets
/// lost does not leave a long gap.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Order {
    #[default]
    Plain,
    /// `Int4`, for RealAudio 2.
    Columns,
    /// `genr`, for RealAudio G2 and later.
    Generic,
    /// `sipr`, where parts of the frames are exchanged.
    Sipr,
    /// `vbrs` and `vbrf`, where packets start with the sizes of the frames.
    Sizes,
}

/// Larger groups of packets only come from damage. Usually they have 20 KB.
const MAX_GROUP: usize = 4 << 20;

impl Stream {
    /// The stream of a file with only sound.
    pub fn single(version: Version) -> Stream {
        Stream {
            number: 0,
            versions: vec![version],
            rules: Vec::new(),
        }
    }

    /// Reads an object, from its type on. Returns `None` for streams that only
    /// describe others.
    pub fn parse(object: &[u8]) -> Option<Stream> {
        let number = u16_at(object, 10)?;
        let (name, rest) = short_text(object.get(40..)?)?;
        let (kind, rest) = short_text(rest)?;
        let kind = text(kind);
        if kind
            .as_ref()
            .is_some_and(|kind| kind.starts_with("logical-"))
        {
            return None;
        }
        let size = u32_at(rest, 0)? as usize;
        let data = &rest[4..];
        let data = &data[..size.min(data.len())];
        let (mut rules, mut parts) = (Vec::new(), vec![data]);
        if let Some(found) = several(data) {
            (rules, parts) = found;
        }
        let version = |data: &&[u8]| {
            let mut version = Version::parse(data);
            let track = &mut version.track;
            track.id = number.into();
            track.name = text(name);
            track.mime_type = kind.clone();
            if track.other_kind.is_none() {
                track.other_kind = kind.as_ref().and_then(|kind| {
                    let is_sound = kind.starts_with("audio/").then_some(TrackKind::Audio);
                    is_sound.or(kind.starts_with("video/").then_some(TrackKind::Video))
                });
            }
            version
        };
        // Those for other bit rates often are the same.
        let same = |part: &&[u8]| parts.iter().position(|other| other == part).unwrap_or(0);
        let same: Vec<usize> = parts.iter().map(same).collect();
        for rule in &mut rules {
            *rule = same.get(usize::from(*rule)).copied().unwrap_or(0) as u16;
        }
        Some(Stream {
            number,
            versions: parts.iter().map(version).collect(),
            rules,
        })
    }

    /// Which version a packet is in.
    pub fn version(&self, rule: u16) -> usize {
        self.rules
            .get(usize::from(rule))
            .copied()
            .unwrap_or(0)
            .into()
    }
}

/// If there are several versions, returns the one for each rule, and the headers of
/// all.
fn several(data: &[u8]) -> Option<(Vec<u16>, Vec<&[u8]>)> {
    if !data.starts_with(b"MLTI") {
        return None;
    }
    let count = usize::from(u16_at(data, 4)?);
    let (rules, rest) = data.get(6..)?.split_at_checked(2 * count)?;
    let rules = rules.chunks_exact(2).filter_map(|rule| u16_at(rule, 0));
    let count = u16_at(rest, 0)?;
    let mut rest = &rest[2..];
    let mut parts = Vec::new();
    for _ in 0..count {
        let Some(size) = u32_at(rest, 0) else {
            break;
        };
        let (part, after) = rest[4..].split_at(rest.len().saturating_sub(4).min(size as usize));
        parts.push(part);
        rest = after;
    }
    (!parts.is_empty()).then(|| (rules.collect(), parts))
}

impl Version {
    fn parse(data: &[u8]) -> Version {
        let version = if data.starts_with(&SOUND) {
            Version::sound(data).map(|(version, _)| version)
        } else if data.get(4..8) == Some(b"VIDO") {
            Version::video(data)
        } else if data.starts_with(b"LSD:") {
            Version::lossless(data)
        } else {
            None
        };
        version.unwrap_or_default()
    }

    fn video(data: &[u8]) -> Option<Version> {
        let fourcc = fourcc_at(data, 8)?;
        let info = VideoInfo {
            width: u16_at(data, 12)?.into(),
            height: u16_at(data, 14)?.into(),
            pixel_aspect: None,
        };
        let config = data.get(26..).filter(|config| !config.is_empty());
        let track = Track {
            codec: match &fourcc {
                b"RV10" | b"RV13" => Codec::Rv10,
                b"RV20" | b"RVTR" => Codec::Rv20,
                b"RV30" => Codec::Rv30,
                b"RV40" => Codec::Rv40,
                _ => Codec::Other,
            },
            other_kind: Some(TrackKind::Video),
            fourcc: Some(fourcc),
            config: config.map(<[u8]>::to_vec),
            video: Some(info).filter(|info| info.width > 0 && info.height > 0),
            ..Track::default()
        };
        Some(Version {
            track,
            layout: Layout::default(),
        })
    }

    fn lossless(data: &[u8]) -> Option<Version> {
        let track = Track {
            codec: Codec::Ralf,
            other_kind: Some(TrackKind::Audio),
            fourcc: fourcc_at(data, 0),
            config: Some(data.to_vec()),
            audio: Some(AudioInfo {
                channels: u16_at(data, 8)?.into(),
                sample_rate: u32_at(data, 12)?,
                pcm: None,
            }),
            ..Track::default()
        };
        Some(Version {
            track,
            layout: Layout::default(),
        })
    }

    /// Reads the header of RealAudio. Also returns the size of the header that files
    /// with nothing else have.
    pub fn sound(data: &[u8]) -> Option<(Version, usize)> {
        let number = u16_at(data, 4)?;
        let mut layout = Layout {
            rows: 1,
            ..Layout::default()
        };
        let mut track = Track {
            other_kind: Some(TrackKind::Audio),
            ..Track::default()
        };
        if number == 3 {
            track.codec = Codec::Ra144;
            track.fourcc = Some(*b"lpcJ");
            track.audio = Some(AudioInfo {
                channels: 1,
                sample_rate: 8000,
                pcm: None,
            });
            (layout.row, layout.frame, layout.samples) = (240, 20, 160);
            let size = 8 + usize::from(u16_at(data, 6)?);
            return Some((Version { track, layout }, size));
        }
        if !matches!(number, 4 | 5) {
            return None;
        }
        let size = (u32_at(data, 18)? as usize).saturating_add(16);
        let flavor = u16_at(data, 22)?;
        let coded = u32_at(data, 24)? as usize;
        layout.rows = usize::from(u16_at(data, 40)?).max(1);
        layout.row = u16_at(data, 42)?.into();
        let part = usize::from(u16_at(data, 44)?);
        let at = if number == 5 { 54 } else { 48 };
        let info = AudioInfo {
            channels: u16_at(data, at + 6)?.into(),
            sample_rate: u16_at(data, at)?.into(),
            pcm: None,
        };
        let rest = &data[at + 8..];
        let (order, fourcc, rest) = if number == 5 {
            (fourcc_at(rest, 0)?, fourcc_at(rest, 4)?, &rest[8..])
        } else {
            let (order, rest) = short_text(rest)?;
            let (fourcc, rest) = short_text(rest)?;
            (fourcc_at(order, 0)?, fourcc_at(fourcc, 0)?, rest)
        };
        // Some bytes come before the configuration and its size.
        let config = || {
            let rest = rest.get(usize::from(number) - 1..)?;
            let size = u32_at(rest, 0)? as usize;
            let config = &rest[4..];
            Some(&config[..size.min(config.len())]).filter(|config| !config.is_empty())
        };
        let mut config = config().filter(|_| number == 5);
        layout.order = match &order {
            b"Int4" => Order::Columns,
            b"genr" => Order::Generic,
            b"sipr" => Order::Sipr,
            b"vbrs" | b"vbrf" => Order::Sizes,
            _ => Order::Plain,
        };
        track.fourcc = Some(fourcc);
        (track.codec, layout.frame, layout.samples) = match &fourcc {
            b"lpcJ" => (Codec::Ra144, 20, 160),
            b"28_8" => (Codec::Ra288, coded, 160),
            b"dnet" => (Codec::Ac3, 0, 1536),
            b"sipr" => {
                const FRAMES: [(usize, u32); 4] = [(29, 288), (19, 144), (37, 480), (20, 160)];
                let frame = FRAMES.get(usize::from(flavor)).copied();
                let (size, samples) = frame.unwrap_or_default();
                (Codec::Sipr, size, samples)
            }
            b"cook" => {
                let samples = config.and_then(|config| u16_at(config, 4)).unwrap_or(0);
                let samples = u32::from(samples).checked_div(info.channels);
                (Codec::Cook, part, samples.unwrap_or(0))
            }
            b"atrc" => (Codec::Atrac3, part, 1024),
            b"raac" | b"racp" => {
                // A byte that tells the type comes before it.
                config = config.and_then(|config| config.get(1..));
                let samples = config
                    .and_then(aac_config)
                    .map_or(0, |(_, samples)| samples);
                (Codec::Aac, 0, samples)
            }
            _ => (Codec::Other, part, 0),
        };
        track.config = config.map(<[u8]>::to_vec);
        let aac = config.filter(|_| track.codec == Codec::Aac);
        track.audio = Some(aac.and_then(aac_config).map_or(info, |(info, _)| info));
        layout.check();
        Some((Version { track, layout }, size))
    }
}

impl Layout {
    /// Makes sure that the sizes go together.
    fn check(&mut self) {
        let Layout {
            rows, row, frame, ..
        } = *self;
        let is_right = frame > 0
            && rows * row <= MAX_GROUP
            && match self.order {
                Order::Plain | Order::Sizes => true,
                Order::Columns => rows % 2 == 0 && rows / 2 * frame == row,
                Order::Generic => row > 0 && row % frame == 0,
                Order::Sipr => row > 0 && rows * row % 48 == 0,
            };
        if !is_right && self.order != Order::Sizes {
            self.order = Order::Plain;
        }
        if self.order == Order::Plain {
            self.rows = 1;
            // Otherwise a packet is something that was not described correctly.
            let is_whole = frame > 0 && row > 0 && row % frame == 0;
            self.frame = if is_whole { frame } else { 0 };
        }
    }

    /// How long the packets that belong together last, in nanoseconds.
    pub fn duration(&self, rate: u32) -> Option<i64> {
        let frames = match self.frame {
            0 => 1,
            frame => self.rows * self.row / frame,
        };
        let duration = self.time_of(frames, rate);
        duration.filter(|&duration| duration > 0)
    }

    /// When a frame starts after the first one, in nanoseconds.
    pub fn time_of(&self, frame: usize, rate: u32) -> Option<i64> {
        let samples = frame as u64 * u64::from(self.samples);
        let time = (samples * 1_000_000_000 + u64::from(rate) / 2).checked_div(rate.into())?;
        Some(time as i64)
    }
}

/// Sets the size of the pictures as they are coded. The one in the header is for
/// showing them.
pub(super) fn set_size(info: &mut VideoInfo, (width, height): (u32, u32)) {
    let aspect = (info.width * height, info.height * width);
    info.pixel_aspect = Some(reduced(aspect));
    (info.width, info.height) = (width, height);
}
