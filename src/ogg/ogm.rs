//! OGM, the way in which programs for Windows stored other codecs in Ogg. It was
//! never written down officially. What is known comes from the headers of the
//! programs that made it.
//!
//! Each packet starts with a byte of flags, and how long the packet lasts.

use super::codecs::{Contents, Details, Layout, contents};
use crate::avi::Clock;
use crate::frames::reduced;
use crate::windows::{Bitmap, Wave, u16_at, u32_at, video_codec};
use crate::{Codec, Track, TrackKind, VideoInfo};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Ogm {
    pub is_video: bool,
    is_text: bool,
    /// How long a packet lasts that does not tell it.
    usual: Option<i64>,
}

const KEY: u8 = 8;

/// Reads the first packet of a stream. Returns `None` if it is not OGM, and nothing
/// inside if it is damaged.
pub(super) fn parse(packet: &[u8]) -> Option<Option<Contents>> {
    let (1, header) = packet.split_first().map(|(&first, rest)| (first, rest))? else {
        return None;
    };
    Some(match header {
        [b'v', b'i', b'd', b'e', b'o', ..] => video(header),
        [b'a', b'u', b'd', b'i', b'o', ..] => audio(header),
        [b't', b'e', b'x', b't', ..] => text(header),
        _ if header.starts_with(b"Direct Show Samples embedded in Ogg") => old(packet),
        _ => return None,
    })
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    let bytes = data.get(at..at + 8)?;
    Some(u64::from_le_bytes(bytes.try_into().ok()?))
}

/// How many units there are in some seconds. The file has the time for some units, in
/// 100 nanoseconds.
fn rate(header: &[u8]) -> Option<(u64, u64)> {
    let time = u64_at(header, 16)?;
    let units = u64_at(header, 24)?.checked_mul(10_000_000)?;
    (time > 0 && units > 0 && time <= i64::MAX as u64).then_some((units, time))
}

fn stream(is_video: bool, usual: Option<i64>, rate: (u64, u64), track: Track) -> Contents {
    let layout = Layout::Ogm(Ogm {
        is_video,
        is_text: track.codec == Codec::Text,
        usual,
    });
    contents(layout, rate, track)
}

fn video(header: &[u8]) -> Option<Contents> {
    let fourcc = header.get(8..12)?.try_into().ok()?;
    let bits = u16_at(header, 40)?;
    let size = (u32_at(header, 44)?, u32_at(header, 48)?);
    // What the decoder needs can come after the header, but that was not common.
    let extra = header.get(56..).unwrap_or(&[]);
    let track = video_track(fourcc, size, bits, extra);
    Some(stream(true, Some(1), rate(header)?, track))
}

fn video_track(fourcc: [u8; 4], (width, height): (u32, u32), bits: u16, extra: &[u8]) -> Track {
    let mut format = 40u32.to_le_bytes().to_vec();
    format.extend(width.to_le_bytes());
    format.extend(height.to_le_bytes());
    format.extend([1, 0]);
    format.extend(bits.to_le_bytes());
    format.extend(fourcc);
    format.extend([0; 20]);
    format.extend(extra);
    let bitmap = Bitmap::parse(&format);
    let height = bitmap.map_or(height, |bitmap| bitmap.height);
    Track {
        codec: video_codec(fourcc),
        other_kind: Some(TrackKind::Video),
        fourcc: Some(fourcc),
        windows_format: Some(format),
        config: Some(extra.to_vec()).filter(|extra| !extra.is_empty()),
        video: (width > 0 && height > 0).then_some(VideoInfo {
            width,
            height,
            pixel_aspect: None,
        }),
        ..Track::default()
    }
}

fn audio(header: &[u8]) -> Option<Contents> {
    // The number of the codec as text, such as `0055`.
    let tag = header.get(8..12)?;
    let end = tag.iter().position(|&byte| byte == 0 || byte == b' ');
    let tag = std::str::from_utf8(&tag[..end.unwrap_or(4)]).ok()?;
    let tag = u16::from_str_radix(tag, 16).ok()?;
    let (units, time) = rate(header)?;
    let sample_rate = u32::try_from(units / time).ok()?;
    // As in `WAVEFORMATEX`.
    let mut format = tag.to_le_bytes().to_vec();
    format.extend(header.get(44..46)?);
    format.extend(sample_rate.to_le_bytes());
    format.extend(header.get(48..52)?);
    format.extend(header.get(46..48)?);
    format.extend(header.get(40..42)?);
    let extra = header.get(56..).unwrap_or(&[]);
    format.extend((extra.len().min(0xffff) as u16).to_le_bytes());
    format.extend(extra);
    let track = audio_track(format)?;
    let usual = u32_at(header, 32).filter(|&units| units > 1);
    Some(stream(false, usual.map(i64::from), (units, time), track))
}

fn audio_track(format: Vec<u8>) -> Option<Track> {
    let wave = Wave::parse(&format)?;
    let needs_config = wave.codec == Codec::Aac && !wave.extra.is_empty();
    Some(Track {
        codec: wave.codec,
        other_kind: Some(TrackKind::Audio),
        format_tag: Some(wave.tag),
        config: needs_config.then_some(wave.extra),
        audio: Some(wave.info),
        windows_format: Some(format),
        ..Track::default()
    })
}

fn text(header: &[u8]) -> Option<Contents> {
    let track = Track {
        codec: Codec::Text,
        ..Track::default()
    };
    Some(stream(false, None, rate(header)?, track))
}

/// The first version, which has the structures of DirectShow.
fn old(packet: &[u8]) -> Option<Contents> {
    const VIDEO: u32 = 0x0558_9f80;
    const AUDIO: u32 = 0x0558_9f81;
    match u32_at(packet, 96)? {
        VIDEO => {
            let time = u64_at(packet, 164).filter(|&time| time > 0 && time < 1 << 63)?;
            let fourcc = packet.get(68..72)?.try_into().ok()?;
            let size = (u32_at(packet, 176)?, u32_at(packet, 180)?);
            let bits = u16_at(packet, 186).unwrap_or(24);
            let track = video_track(fourcc, size, bits, &[]);
            Some(stream(true, Some(1), (10_000_000, time), track))
        }
        AUDIO => {
            let track = audio_track(packet.get(124..)?.to_vec())?;
            let sample_rate = track.audio.as_ref()?.sample_rate;
            (sample_rate > 0).then(|| stream(false, None, (sample_rate.into(), 1), track))
        }
        _ => None,
    }
}

/// For the times of pictures as in AVI.
pub(super) fn clock(rate: super::codecs::Rate) -> Clock {
    let (mut scale, mut rate) = (rate.seconds, rate.units);
    let (small_scale, small_rate) = match (u32::try_from(scale), u32::try_from(rate)) {
        (Ok(scale), Ok(rate)) => reduced((scale, rate)),
        _ => {
            while scale.max(rate) > u32::MAX.into() {
                (scale, rate) = (scale / 2, rate / 2);
            }
            (scale as u32, rate as u32)
        }
    };
    Clock {
        scale: small_scale.max(1),
        rate: small_rate.max(1),
        size: 0,
        start: 0,
    }
}

impl Ogm {
    pub fn details(&self, packet: &[u8]) -> Details {
        let flags = packet.first().copied().unwrap_or(0);
        // The number of bytes has its highest bit in another place.
        let count = usize::from(flags >> 6 | (flags & 2) << 1);
        let header = (1 + count).min(packet.len());
        let length = packet[..header].iter().skip(1).rev();
        let length = length.fold(0, |length: i64, &byte| {
            length.saturating_mul(256).saturating_add(byte.into())
        });
        let length = Some(length).filter(|&length| length > 0 && count > 0);
        let contents = &packet[header..];
        // Text ends with a 0. If there is no text, it only says that nothing is shown.
        let end = contents.iter().rposition(|&byte| byte != 0);
        let trailer = match end {
            _ if !self.is_text => 0,
            Some(end) => contents.len() - end - 1,
            None => contents.len(),
        };
        let is_blank = self.is_text && contents.iter().all(|&byte| byte <= b' ');
        Details {
            units: length.or(self.usual),
            is_key: flags & KEY != 0 || !self.is_video,
            header,
            trailer,
            is_empty: contents.is_empty() || is_blank,
            ..Details::default()
        }
    }
}
