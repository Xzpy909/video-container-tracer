//! What the headers of each codec in Ogg say, and what its positions mean.
//!
//! Each page has a position for the last packet that ends in it. Every codec counts
//! in its own way.

use super::comments::{self, About};
use super::dirac;
use super::ogm::{self, Ogm};
use super::vorbis::Vorbis;
use crate::avi::video::Video;
use crate::bits::Bits;
use crate::flv::codecs::{audio_info, flac_samples};
use crate::frames::{duration_of, opus_samples};
use crate::windows::u32_at;
use crate::{AudioInfo, Codec, Track, TrackKind, VideoInfo};

/// How many units there are in a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rate {
    pub units: u64,
    pub seconds: u64,
}

impl Rate {
    pub fn new(units: u64, seconds: u64) -> Option<Rate> {
        (units > 0 && seconds > 0).then_some(Rate { units, seconds })
    }

    /// Converts units to nanoseconds.
    pub fn time(&self, units: i64) -> i64 {
        let divisor = i128::from(self.units);
        let time = i128::from(units).saturating_mul(self.seconds.into());
        let time = time
            .saturating_mul(1_000_000_000)
            .saturating_add(divisor / 2);
        let time = time.div_euclid(divisor);
        // Far enough from the limits to add some.
        const MAX: i128 = i64::MAX as i128 / 4;
        time.clamp(-MAX, MAX) as i64
    }
}

/// What tells the times of packets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Layout {
    Theora {
        /// How many bits of a position are for the pictures after a key.
        shift: u32,
        /// Older versions have the number of a picture instead of the count.
        has_number: bool,
    },
    Vp8,
    Dirac,
    /// Before Dirac was finished.
    OldDirac,
    Vorbis(Vorbis),
    /// All packets have the same number of samples.
    Speex(u32),
    Opus,
    Flac,
    Kate {
        shift: u32,
    },
    Ogm(Ogm),
    /// This cannot be read, or the headers are damaged.
    Unknown,
}

/// The headers of a stream.
#[derive(Default)]
pub(super) struct Headers {
    pub packets: Vec<Vec<u8>>,
}

/// A stream whose headers were read.
pub(super) struct Contents {
    pub layout: Layout,
    pub rate: Rate,
    /// How many samples at the start of the stream are not for listening.
    pub skipped: i64,
    pub track: Track,
    /// The part of the configuration that decoding depends on.
    pub key: Vec<u8>,
}

/// What a packet is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Role {
    Header,
    Contents,
}

/// Damaged files can have any number.
const MAX_HEADERS: usize = 256;

const FLAC: &[u8] = b"\x7fFLAC";

impl Headers {
    fn first(&self) -> &[u8] {
        self.packets.first().map_or(&[], |packet| packet)
    }

    fn starts_with(&self, start: &[u8]) -> bool {
        self.first().starts_with(start)
    }

    /// Whether this describes the other streams.
    pub fn is_skeleton(&self) -> bool {
        self.starts_with(b"fishead\0")
    }

    /// Whether the next packet is still a header.
    pub fn role(&self, packet: &[u8]) -> Role {
        let count = self.packets.len();
        let is_header = count == 0
            || count < MAX_HEADERS
                && if self.starts_with(b"Speex   ") {
                    let more = u32_at(self.first(), 68).unwrap_or(0);
                    count < 2usize.saturating_add(more as usize)
                } else {
                    self.is_skeleton() || is_header(self.first(), packet)
                };
        if is_header {
            Role::Header
        } else {
            Role::Contents
        }
    }

    /// How many headers are needed.
    pub fn needed(&self) -> usize {
        if self.starts_with(b"\x80theora") || self.starts_with(b"\x01vorbis") {
            3
        } else if self.starts_with(b"\x80kate\0\0\0") {
            usize::from(*self.first().get(11).unwrap_or(&1)).max(1)
        } else if self.starts_with(b"fLaC") {
            2
        } else {
            1
        }
    }

    pub fn read(&self, serial: u32) -> Contents {
        let known = self.parse().unwrap_or_else(|| {
            let kind = if self.starts_with(b"CELT    ") || self.starts_with(b"PCM     ") {
                TrackKind::Audio
            } else {
                TrackKind::Other
            };
            let track = Track {
                other_kind: Some(kind),
                ..Track::default()
            };
            Some(contents(Layout::Unknown, (1, 1), track))
        });
        let mut contents = known.unwrap_or_else(|| {
            // The start tells the codec, but nothing else is good.
            let codec = match self.first() {
                [0x80, b't', ..] => Codec::Theora,
                [0x80, b'k', ..] => Codec::Kate,
                [1, b'v', b'o', ..] => Codec::Vorbis,
                [b'O', b'V', ..] => Codec::Vp8,
                [b'O', ..] => Codec::Opus,
                [b'S', ..] => Codec::Speex,
                [b'B' | b'K', ..] => Codec::Dirac,
                [0x7f | b'f', ..] => Codec::Flac,
                _ => Codec::Other,
            };
            let track = Track {
                codec,
                ..Track::default()
            };
            contents(Layout::Unknown, (1, 1), track)
        });
        contents.track.id = serial;
        self.about(&contents).apply(&mut contents.track);
        contents
    }

    /// Reads the comments, for what they say about the track.
    fn about(&self, contents: &Contents) -> About {
        // Where they start, after a name.
        let start = match contents.track.codec {
            Codec::Theora | Codec::Vorbis | Codec::Vp8 => 7,
            Codec::Opus => 8,
            Codec::Kate => 9,
            Codec::Flac => 4,
            Codec::Speex => 0,
            _ if matches!(contents.layout, Layout::Ogm(_)) => 7,
            _ => return About::default(),
        };
        let comments = self.packets.get(1).and_then(|packet| packet.get(start..));
        let mut about = About::from_comments(&comments::parse(comments.unwrap_or(&[])));
        // For others, this is the title of the song or movie.
        let has_name =
            matches!(contents.layout, Layout::Ogm(_)) && contents.track.kind() != TrackKind::Video;
        if !has_name && contents.track.kind() != TrackKind::Subtitle {
            about.name = None;
        }
        about
    }

    /// Returns `None` if the codec is not known, and nothing inside if the headers
    /// are damaged.
    fn parse(&self) -> Option<Option<Contents>> {
        let first = self.first();
        Some(match first {
            [0x80, b't', b'h', b'e', b'o', b'r', b'a', ..] => self.theora(),
            [1, b'v', b'o', b'r', b'b', b'i', b's', ..] => self.vorbis(),
            _ if first.starts_with(b"OpusHead") => self.opus(),
            _ if first.starts_with(b"Speex   ") => self.speex(),
            _ if first.starts_with(FLAC) => self.flac(first.get(9..).unwrap_or(&[])),
            _ if first.starts_with(b"fLaC") => self.flac(&self.packets.concat()),
            _ if first.starts_with(b"OVP80") => self.vp8(),
            _ if first.starts_with(b"BBCD") => self.dirac(),
            _ if first.starts_with(b"KW-DIRAC") => self.old_dirac(),
            _ if first.starts_with(b"\x80kate\0\0\0") => self.kate(),
            _ => return ogm::parse(first),
        })
    }

    /// Joins headers as in Matroska.
    fn joined(&self, count: usize) -> Option<Vec<u8>> {
        let headers = self.packets.get(..count)?;
        let mut out = vec![u8::try_from(count - 1).ok()?];
        for header in &headers[..count - 1] {
            out.resize(out.len() + header.len() / 255, 255);
            out.push((header.len() % 255) as u8);
        }
        out.extend(headers.concat());
        Some(out)
    }

    /// What decoding depends on in codecs whose second header has comments.
    fn without_comments(&self) -> Vec<u8> {
        [self.first(), &self.packets[2..].concat()].concat()
    }

    fn theora(&self) -> Option<Contents> {
        let mut bits = Bits::new(self.first());
        bits.skip(7 * 8)?;
        let version = bits.read(24)?;
        if version < 0x03_02_00 {
            return None;
        }
        // The size in blocks, and then the visible one.
        bits.skip(2 * 16)?;
        let (width, height) = (bits.read(24)?, bits.read(24)?);
        bits.skip(16)?;
        let mut rate = (bits.read(32)?, bits.read(32)?);
        if rate.0 == 0 || rate.1 == 0 {
            rate = (25, 1);
        }
        let aspect = (bits.read(24)?, bits.read(24)?);
        // Colors, bit rate and quality.
        bits.skip(8 + 24 + 6)?;
        let layout = Layout::Theora {
            shift: bits.read(5)?,
            has_number: version < 0x03_02_01,
        };
        let track = Track {
            config: Some(self.joined(3)?),
            ..video(Codec::Theora, (width, height), aspect)
        };
        Some(Contents {
            key: self.without_comments(),
            ..contents(layout, (rate.0.into(), rate.1.into()), track)
        })
    }

    fn vp8(&self) -> Option<Contents> {
        let mut bits = Bits::new(self.first());
        bits.skip(8 * 8)?;
        let size = (bits.read(16)?, bits.read(16)?);
        let aspect = (bits.read(24)?, bits.read(24)?);
        let rate = (bits.read(32)?, bits.read(32)?);
        let track = video(Codec::Vp8, size, aspect);
        rate_of(rate.0, rate.1).map(|rate| contents(Layout::Vp8, rate, track))
    }

    fn dirac(&self) -> Option<Contents> {
        let (info, rate) = dirac::sequence(self.first())?;
        let track = Track {
            codec: Codec::Dirac,
            video: Some(info),
            config: Some(self.first().to_vec()),
            ..Track::default()
        };
        // Fields are counted.
        Some(contents(
            Layout::Dirac,
            (rate.units * 2, rate.seconds),
            track,
        ))
    }

    fn old_dirac(&self) -> Option<Contents> {
        let mut bits = Bits::new(self.first());
        bits.skip(8 * 8)?;
        let rate = rate_of(bits.read(32)?, bits.read(32)?)?;
        let track = Track {
            codec: Codec::Dirac,
            ..Track::default()
        };
        Some(contents(Layout::OldDirac, rate, track))
    }

    fn vorbis(&self) -> Option<Contents> {
        let first = self.first();
        let track = Track {
            config: Some(self.joined(3)?),
            ..audio(Codec::Vorbis, (*first.get(11)?).into(), u32_at(first, 12)?)
        };
        let layout = Layout::Vorbis(Vorbis::parse(first, &self.packets[2])?);
        let rate = rate_of(u32_at(first, 12)?, 1)?;
        Some(Contents {
            key: self.without_comments(),
            ..contents(layout, rate, track)
        })
    }

    fn speex(&self) -> Option<Contents> {
        let first = self.first();
        let rate = u32_at(first, 36)?;
        let track = Track {
            config: Some(first.to_vec()),
            ..audio(Codec::Speex, u32_at(first, 48)?, rate)
        };
        let samples = u32_at(first, 56)?.checked_mul(u32_at(first, 64)?.max(1))?;
        let layout = Layout::Speex(samples);
        Some(contents(layout, rate_of(rate, 1)?, track))
    }

    fn opus(&self) -> Option<Contents> {
        let first = self.first();
        // From the ninth byte on, it is as in MP4 and others.
        let track = Track {
            codec: Codec::Opus,
            config: Some(first.to_vec()),
            audio: audio_info(Codec::Opus, first),
            ..Track::default()
        };
        let skipped = u16::from_le_bytes([*first.get(10)?, *first.get(11)?]);
        Some(Contents {
            skipped: skipped.into(),
            ..contents(Layout::Opus, (48000, 1), track)
        })
    }

    /// Takes the start of a FLAC file.
    fn flac(&self, start: &[u8]) -> Option<Contents> {
        // The name, and the header and contents of `STREAMINFO`.
        let mut config = start.get(..4 + 4 + 34)?.to_vec();
        if config[4] & 0x7f != 0 {
            return None;
        }
        // No other block follows.
        config[4] |= 0x80;
        let info = audio_info(Codec::Flac, &config)?;
        let rate = rate_of(info.sample_rate, 1)?;
        let track = Track {
            codec: Codec::Flac,
            config: Some(config),
            audio: Some(info),
            ..Track::default()
        };
        Some(contents(Layout::Flac, rate, track))
    }

    fn kate(&self) -> Option<Contents> {
        let first = self.first();
        let shift = u32::from(*first.get(15)?);
        let rate = rate_of(u32_at(first, 24)?, u32_at(first, 28)?)?;
        let text = |from: usize| crate::windows::text(first.get(from..from + 16)?);
        let track = Track {
            codec: Codec::Kate,
            config: Some(self.joined(self.packets.len())?),
            language: text(32).and_then(|name| crate::language::code(&name)),
            is_for_hearing_impaired: text(48).as_deref() == Some("CC"),
            ..Track::default()
        };
        (shift < 64).then(|| contents(Layout::Kate { shift }, rate, track))
    }
}

/// Whether the first packet of a stream is that of a known codec.
pub(super) fn is_start(packet: &[u8]) -> bool {
    const STARTS: [&[u8]; 17] = [
        b"\x80theora",
        b"\x80kate",
        b"\x01vorbis",
        b"\x01video",
        b"\x01audio",
        b"\x01text",
        b"\x01Direct Show",
        b"OpusHead",
        b"OVP80",
        b"Speex   ",
        FLAC,
        b"fLaC",
        b"BBCD\0",
        b"KW-DIRAC",
        b"fishead\0",
        b"CELT    ",
        b"PCM     ",
    ];
    STARTS.iter().any(|start| packet.starts_with(start))
}

fn rate_of(units: u32, seconds: u32) -> Option<(u64, u64)> {
    (units > 0 && seconds > 0).then_some((units.into(), seconds.into()))
}

/// Gives a stream the rest of what it needs. The rate must not have a 0.
pub(super) fn contents(layout: Layout, rate: (u64, u64), track: Track) -> Contents {
    Contents {
        layout,
        rate: Rate {
            units: rate.0.max(1),
            seconds: rate.1.max(1),
        },
        skipped: 0,
        key: track.config.clone().unwrap_or_default(),
        track,
    }
}

fn video(codec: Codec, (width, height): (u32, u32), aspect: (u32, u32)) -> Track {
    Track {
        codec,
        video: Some(VideoInfo {
            width,
            height,
            pixel_aspect: Some(aspect).filter(|aspect| aspect.0 > 0 && aspect.1 > 0),
        }),
        ..Track::default()
    }
}

fn audio(codec: Codec, channels: u32, sample_rate: u32) -> Track {
    Track {
        codec,
        audio: Some(AudioInfo {
            channels,
            sample_rate,
            pcm: None,
        }),
        ..Track::default()
    }
}

/// Whether a packet is a header, for codecs whose packets tell. They have to be left
/// out also in the middle of a stream.
fn is_header(first: &[u8], packet: &[u8]) -> bool {
    let byte = packet.first().copied().unwrap_or(0);
    match first {
        [0x80, b't' | b'k', ..] => byte & 0x80 != 0,
        [0x7f, b'F', ..] | [b'f', b'L', ..] => byte != 0xff && !packet.is_empty(),
        [b'O', b'V', ..] => packet.starts_with(b"OVP80"),
        [b'O', b'p', ..] => packet.starts_with(b"OpusTags"),
        [1, ..] => byte & 1 != 0,
        _ => false,
    }
}

/// What a position means.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Position {
    /// Where the last packet ends.
    End(i64),
    /// Where the last packet starts.
    Start(i64),
    /// When the last packet is shown, and when it is decoded.
    Both(i64, i64),
    /// The packets tell their times.
    None,
}

/// What a packet says about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Details {
    /// How many units it lasts, as far as it is known.
    pub units: Option<i64>,
    /// When it starts, in units.
    pub start: Option<i64>,
    pub is_key: bool,
    /// How many bytes at its start do not belong to the contents.
    pub header: usize,
    /// How many bytes at its end do not belong to the contents.
    pub trailer: usize,
    /// The size of the block, for Vorbis.
    pub block: Option<u32>,
    /// There is nothing in it for a decoder.
    pub is_empty: bool,
    /// Nothing is shown.
    pub is_hidden: bool,
}

impl Layout {
    /// Whether this packet has to be left out.
    pub fn is_header(&self, packet: &[u8]) -> bool {
        let first: &[u8] = match self {
            Layout::Theora { .. } => b"\x80t",
            Layout::Kate { .. } => b"\x80k",
            Layout::Vorbis(_) | Layout::Ogm(_) => b"\x01",
            Layout::Flac => FLAC,
            Layout::Vp8 => b"OV",
            Layout::Opus => b"Op",
            _ => return false,
        };
        is_header(first, packet)
    }

    pub fn position(&self, granule: i64, is_last_hidden: bool) -> Position {
        // Dirac has negative ones, and in OGM they can move a track against others.
        if granule < 0 && !matches!(self, Layout::Dirac | Layout::Ogm(_)) {
            return Position::None;
        }
        match self {
            Layout::Theora { shift, has_number } => {
                let after = granule & ((1 << shift) - 1);
                Position::End((granule >> shift) + after + i64::from(*has_number))
            }
            // A picture that is not shown has the position after the next one.
            Layout::Vp8 => Position::End((granule >> 32) - i64::from(is_last_hidden)),
            Layout::Vorbis(_) | Layout::Speex(_) | Layout::Opus | Layout::Flac => {
                Position::End(granule)
            }
            Layout::Dirac => {
                let decoding = granule >> 31;
                Position::Both(decoding + (granule >> 9 & 0x1fff), decoding)
            }
            Layout::OldDirac => Position::Start((granule >> 30) + (granule & 0x3fff_ffff)),
            Layout::Ogm(_) => Position::Start(granule),
            Layout::Kate { .. } | Layout::Unknown => Position::None,
        }
    }

    /// About when something is in the file, in units.
    pub fn place(&self, granule: i64) -> Option<i64> {
        match self.position(granule, false) {
            Position::End(units) | Position::Start(units) | Position::Both(_, units) => Some(units),
            Position::None => None,
        }
    }

    /// Reads the start of a packet. For Vorbis this needs the size of the block
    /// before it.
    pub fn details(&self, packet: &[u8], before: Option<u32>) -> Details {
        let known = |units: Option<u32>| Details {
            units: units.map(i64::from),
            is_key: true,
            ..Details::default()
        };
        let byte = |at: usize| packet.get(at).copied().unwrap_or(0);
        match self {
            Layout::Theora { .. } => Details {
                is_key: byte(0) & 0x40 == 0 && !packet.is_empty(),
                ..known(Some(1))
            },
            Layout::Vp8 => {
                let is_shown = byte(0) >> 4 & 1;
                Details {
                    is_key: byte(0) & 1 == 0 && !packet.is_empty(),
                    is_hidden: is_shown == 0,
                    ..known(Some(is_shown.into()))
                }
            }
            Layout::Dirac | Layout::OldDirac => {
                let length = if *self == Layout::Dirac { 2 } else { 1 };
                // Type 0 is a sequence header, and 16 the end of a sequence.
                let mut units = dirac::units(packet).peekable();
                let has_units = units.peek().is_some();
                let types: Vec<u8> = units.filter(|&kind| kind != 0x10).collect();
                Details {
                    is_key: types.contains(&0),
                    is_empty: has_units && types.is_empty(),
                    ..known(Some(length))
                }
            }
            Layout::Vorbis(vorbis) => match vorbis.samples(packet, before) {
                Some((samples, block)) => Details {
                    block: Some(block),
                    ..known(Some(samples))
                },
                None => known(None),
            },
            Layout::Speex(samples) => known(Some(*samples)),
            Layout::Opus => known(opus_samples(packet)),
            Layout::Flac => known(flac_samples(packet)),
            Layout::Kate { .. } => {
                let number = |at: usize| {
                    let bytes = packet.get(at..at + 8)?;
                    let number = i64::from_le_bytes(bytes.try_into().ok()?);
                    (number >= 0).then_some(number)
                };
                Details {
                    units: number(9),
                    start: number(1),
                    is_key: true,
                    // Others keep the stream going, end it, or repeat something.
                    is_empty: byte(0) != 0,
                    ..Details::default()
                }
            }
            Layout::Ogm(ogm) => ogm.details(packet),
            Layout::Unknown => known(None),
        }
    }

    /// Finds the times of pictures if the file has another order.
    pub fn video(&self, track: &Track, rate: Rate) -> Option<(Video, crate::avi::Clock)> {
        match self {
            Layout::Ogm(ogm) if ogm.is_video => {
                Some((Video::new(track.codec, track.config()), ogm::clock(rate)))
            }
            _ => None,
        }
    }
}

/// How long some units last, in nanoseconds.
pub(super) fn duration(rate: Rate, units: i64) -> i64 {
    match (u32::try_from(units), u32::try_from(rate.units)) {
        (Ok(units), Ok(per_second)) if rate.seconds == 1 => {
            duration_of(units, per_second).unwrap_or(0)
        }
        _ => rate.time(units),
    }
}
