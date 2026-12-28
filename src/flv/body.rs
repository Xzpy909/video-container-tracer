//! What is at the start of tags with sound and video, and in those of Enhanced
//! RTMP.

use crate::{AudioInfo, Codec, PcmFormat};

pub(super) const SOUND: u8 = 8;
pub(super) const VIDEO: u8 = 9;
pub(super) const SCRIPT: u8 = 18;

/// What a tag has for a track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Part<'a> {
    /// The number of the track, which is usually 0.
    pub number: u8,
    pub codec: Codec,
    pub fourcc: Option<[u8; 4]>,
    /// The number that stands for the codec, without `fourcc`.
    pub id: u8,
    /// What the tag says about sound. It is only right for some codecs.
    pub audio: Option<AudioInfo>,
    /// Whether this is what the decoder needs before the first packet.
    pub is_config: bool,
    pub is_key: bool,
    /// How much later than the time of the tag to decode it, in nanoseconds.
    pub delay: i64,
    /// How much later than that to show it, in milliseconds.
    pub composition: i64,
    pub data: &'a [u8],
}

struct Data<'a>(&'a [u8]);

impl<'a> Data<'a> {
    fn take(&mut self, size: usize) -> Option<&'a [u8]> {
        let (data, rest) = self.0.split_at_checked(size)?;
        self.0 = rest;
        Some(data)
    }

    fn byte(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn fourcc(&mut self) -> Option<[u8; 4]> {
        self.take(4)?.try_into().ok()
    }

    fn u24(&mut self) -> Option<u32> {
        let bytes = self.take(3)?;
        Some(u32::from_be_bytes([0, bytes[0], bytes[1], bytes[2]]))
    }

    /// The signed offset from decoding to showing a picture.
    fn composition(&mut self) -> Option<i64> {
        Some(i64::from((self.u24()? << 8) as i32 >> 8))
    }
}

/// Reads the contents of a tag with sound or video.
pub(super) fn parse(kind: u8, data: &[u8]) -> Vec<Part<'_>> {
    let mut parts = Vec::new();
    let data = Data(data);
    // If it ends too early, the parts before that are still there.
    let _ = match (kind, data.0.first()) {
        (SOUND, Some(first)) if first >> 4 == 9 => enhanced(false, data, &mut parts),
        (VIDEO, Some(first)) if first >> 7 == 1 => enhanced(true, data, &mut parts),
        (SOUND, _) => sound(data).map(|part| parts.push(part)),
        (VIDEO, _) => video(data).map(|part| parts.push(part)),
        _ => None,
    };
    parts
}

fn sound(mut data: Data) -> Option<Part> {
    let first = data.byte()?;
    let id = first >> 4;
    let codec = match id {
        // The first one has the byte order of the computer that made it, which is
        // almost always the same as in the other.
        0 | 3 => Codec::Pcm,
        1 => Codec::FlashAdpcm,
        2 | 14 => Codec::Mp3,
        4..=6 => Codec::Nellymoser,
        7 => Codec::ALaw,
        8 => Codec::MuLaw,
        10 => Codec::Aac,
        11 => Codec::Speex,
        _ => Codec::Other,
    };
    let sample_rate = match id {
        4 | 11 => 16000,
        5 | 7 | 8 | 14 => 8000,
        _ => [5512, 11025, 22050, 44100][usize::from(first >> 2 & 3)],
    };
    let is_mono = matches!(id, 4 | 5 | 11) || first & 1 == 0;
    let bits = if first & 2 == 0 { 8 } else { 16 };
    let pcm = PcmFormat {
        bits,
        is_float: false,
        is_signed: bits > 8,
        is_big_endian: false,
    };
    let is_config = codec == Codec::Aac && data.byte()? == 0;
    Some(Part {
        number: 0,
        codec,
        fourcc: None,
        id,
        audio: Some(AudioInfo {
            channels: if is_mono { 1 } else { 2 },
            sample_rate,
            pcm: (codec == Codec::Pcm).then_some(pcm),
        }),
        is_config,
        is_key: true,
        delay: 0,
        composition: 0,
        data: data.0,
    })
}

/// Whether there are no pictures but something for the player.
fn is_command(first: u8) -> bool {
    first >> 4 & 7 == 5
}

fn video(mut data: Data) -> Option<Part> {
    let first = data.byte()?;
    if is_command(first) {
        return None;
    }
    let id = first & 15;
    let codec = match id {
        2 => Codec::SorensonH263,
        3 => Codec::ScreenVideo,
        4 => Codec::Vp6,
        5 => Codec::Vp6Alpha,
        6 => Codec::ScreenVideo2,
        7 => Codec::H264,
        // This is not in a specification, but was common before Enhanced RTMP.
        12 => Codec::Hevc,
        _ => Codec::Other,
    };
    let mut composition = 0;
    let mut is_config = false;
    if matches!(codec, Codec::H264 | Codec::Hevc) {
        is_config = match data.byte()? {
            0 => true,
            1 => false,
            // The end.
            _ => return None,
        };
        composition = data.composition()?;
    }
    Some(Part {
        number: 0,
        codec,
        fourcc: None,
        id,
        audio: None,
        is_config,
        is_key: first >> 4 == 1,
        delay: 0,
        composition,
        data: data.0,
    })
}

/// Reads a tag of Enhanced RTMP, which can have several tracks.
fn enhanced<'a>(is_video: bool, mut data: Data<'a>, parts: &mut Vec<Part<'a>>) -> Option<()> {
    const START: u8 = 0;
    const FRAMES: u8 = 1;
    /// Without the time to show it.
    const FRAMES_AT_ONCE: u8 = 3;
    const EXTENSION: u8 = 7;
    let several = if is_video { 6 } else { 5 };

    let first = data.byte()?;
    if is_video && is_command(first) {
        return None;
    }
    let mut kind = first & 15;
    let mut delay = 0;
    while kind == EXTENSION {
        let mut size = usize::from(data.byte()?) + 1;
        if size == 256 {
            size = usize::from(u16::from_be_bytes(data.take(2)?.try_into().ok()?)) + 1;
        }
        let extension = data.take(size)?;
        let next = data.byte()?;
        kind = next & 15;
        // Nanoseconds after the time of the tag.
        if next >> 4 == 0 {
            delay = Data(extension).u24().map_or(0, i64::from);
        }
    }
    // One track with a number, several, or several with different codecs.
    let mut tracks = None;
    if kind == several {
        let next = data.byte()?;
        tracks = Some(next >> 4);
        kind = next & 15;
    }
    let mut fourcc = match tracks {
        Some(2) => [0; 4],
        _ => data.fourcc()?,
    };
    loop {
        if tracks == Some(2) {
            fourcc = data.fourcc()?;
        }
        let number = tracks.map_or(Some(0), |_| data.byte())?;
        let mut contents = match tracks {
            None | Some(0) => Data(data.take(data.0.len())?),
            Some(_) => {
                let size = data.u24()? as usize;
                // It can be cut off.
                Data(data.take(size.min(data.0.len()))?)
            }
        };
        let codec = match (&fourcc, is_video) {
            (b"vp08", true) => Codec::Vp8,
            (b"vp09", true) => Codec::Vp9,
            (b"av01", true) => Codec::Av1,
            (b"avc1", true) => Codec::H264,
            (b"hvc1", true) => Codec::Hevc,
            (b"vvc1", true) => Codec::Vvc,
            (b"ac-3", false) => Codec::Ac3,
            (b"ec-3", false) => Codec::Eac3,
            (b"Opus", false) => Codec::Opus,
            (b".mp3", false) => Codec::Mp3,
            (b"fLaC", false) => Codec::Flac,
            (b"mp4a", false) => Codec::Aac,
            _ => Codec::Other,
        };
        let has_composition =
            kind == FRAMES && matches!(codec, Codec::H264 | Codec::Hevc | Codec::Vvc);
        let composition = match has_composition {
            true => contents.composition(),
            false => Some(0),
        };
        if let Some(composition) = composition {
            if matches!(kind, START | FRAMES) || is_video && kind == FRAMES_AT_ONCE {
                parts.push(Part {
                    number,
                    codec,
                    fourcc: Some(fourcc),
                    id: 0,
                    audio: None,
                    is_config: kind == START,
                    is_key: !is_video || first >> 4 & 7 == 1,
                    delay,
                    composition,
                    data: contents.0,
                });
            }
        }
        if data.0.is_empty() {
            return Some(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn several_tracks() {
        // With 500 ns, and for each its codec and number.
        let mut data = vec![0x97, 2, 0, 1, 0xf4, 6, 0x21];
        data.extend(b"hvc1\0\0\0\x05\xff\xff\xfeab");
        data.extend(b"av01\x03\0\0\x02cd");
        let parts = parse(VIDEO, &data);
        assert_eq!(parts.len(), 2);
        assert_eq!((parts[0].codec, parts[0].number), (Codec::Hevc, 0));
        assert_eq!((parts[0].composition, parts[0].data), (-2, &b"ab"[..]));
        assert_eq!((parts[1].codec, parts[1].number), (Codec::Av1, 3));
        assert_eq!((parts[1].composition, parts[1].data), (0, &b"cd"[..]));
        assert!(parts.iter().all(|part| part.is_key && part.delay == 500));

        let parts = parse(SOUND, b"\x95\x01Opus\x02ab");
        assert_eq!((parts[0].number, parts[0].data), (2, &b"ab"[..]));
        // The end of a track, and a command.
        assert!(parse(SOUND, b"\x92Opus").is_empty());
        assert!(parse(VIDEO, &[0x57, 0]).is_empty());
    }
}
