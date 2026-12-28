//! What the tracks contain.

use super::header::Stream;
use crate::frames::reduced;
use crate::windows::{self, Bitmap};
use crate::{
    AudioInfo, Codec, PcmFormat, SubtitlePage, SubtitlePageKind, Track, TrackKind, VideoInfo,
};

/// Describes a stream.
pub(super) fn track(stream: &Stream) -> Track {
    let tag = match stream.tag[..] {
        [a, b] => [a, b, 0, 0],
        [a, b, c, d] => [a, b, c, d],
        _ => [0; 4],
    };
    let mut track = Track {
        id: stream.number as u32,
        fourcc: (tag != [0; 4]).then_some(tag),
        config: Some(stream.config.clone()).filter(|config| !config.is_empty()),
        ..Track::default()
    };
    let small = |number: u64| u32::try_from(number).unwrap_or(0);
    let details = stream.details;
    let kind = match stream.class {
        0 => {
            track.codec = video_codec(tag);
            // MPlayer has the whole `BITMAPINFOHEADER` here.
            let has_header = stream.config.starts_with(&[40, 0, 0, 0]);
            let bitmap = Bitmap::parse(&stream.config).filter(|_| has_header);
            if let Some(bitmap) = bitmap.filter(|bitmap| bitmap.fourcc == tag) {
                track.windows_format = track.config.take();
                track.config = Some(bitmap.extra).filter(|extra| !extra.is_empty());
            }
            let (width, height) = (small(details[0]), small(details[1]));
            let aspect = (small(details[2]), small(details[3]));
            let is_known = aspect.0 > 0 && aspect.1 > 0;
            track.video = (width > 0 && height > 0).then(|| VideoInfo {
                width,
                height,
                pixel_aspect: is_known.then(|| reduced(aspect)),
            });
            TrackKind::Video
        }
        1 => {
            let channels = small(details[2]);
            let (codec, pcm) = sound_codec(tag, channels);
            track.codec = codec;
            if let [low, high, 0, 0] = tag {
                track.fourcc = None;
                track.format_tag = Some(u16::from_le_bytes([low, high]));
            }
            track.audio = Some(AudioInfo {
                channels,
                sample_rate: small(details[0].checked_div(details[1]).unwrap_or(0)),
                pcm,
            });
            TrackKind::Audio
        }
        2 => {
            track.codec = match &tag {
                b"UTF8" => Codec::Text,
                b"SSA\0" | b"ASS\0" => Codec::Ssa,
                b"DVDS" => Codec::DvdSubtitle,
                b"DVBS" => Codec::DvbSubtitle,
                b"DVBT" => Codec::Teletext,
                _ => Codec::Other,
            };
            TrackKind::Subtitle
        }
        _ => TrackKind::Other,
    };
    if track.codec == Codec::Other {
        track.other_kind = Some(kind);
    }
    let config = track.config.as_deref().unwrap_or_default();
    match track.codec {
        Codec::Flac if config.len() == 34 => {
            // Only `STREAMINFO`, without what comes before it in a file.
            track.config = Some([b"fLaC\x80\0\0\x22", config].concat());
        }
        Codec::Vorbis | Codec::Theora => {
            if let Some(config) = joined_headers(config) {
                track.config = Some(config);
            }
        }
        Codec::DvbSubtitle => {
            track.subtitle_pages = dvb_pages(config);
            track.config = None;
        }
        _ => {}
    }
    track
}

fn video_codec(tag: [u8; 4]) -> Codec {
    match &tag {
        [0, 0, 0, 0] => Codec::Other,
        b"theo" => Codec::Theora,
        b"drac" => Codec::Dirac,
        b"FFV1" => Codec::Ffv1,
        b"RV10" => Codec::Rv10,
        b"RV20" => Codec::Rv20,
        b"RV30" => Codec::Rv30,
        b"RV40" => Codec::Rv40,
        b"FLV1" => Codec::SorensonH263,
        b"FSV1" => Codec::ScreenVideo,
        b"VVC1" | b"vvc1" | b"H266" => Codec::Vvc,
        b"MJ2C" | b"mjp2" | b"LJ2C" | b"LJ2K" | b"IPJ2" => Codec::Jpeg2000,
        b"AVdn" | b"AVdh" => Codec::DnxHd,
        b"apch" | b"apcn" | b"apcs" | b"apco" | b"ap4h" | b"ap4x" => Codec::ProRes,
        b"CFHD" => Codec::CineForm,
        b"CHQX" => Codec::CanopusHqx,
        b"PIM2" => Codec::Mpeg2Video,
        // FFmpeg reads it as the second version.
        b"MPEG" => Codec::Mpeg2Video,
        _ if is_uncompressed(tag) => Codec::Uncompressed,
        _ => windows::video_codec(tag),
    }
}

/// Whether the tag is one of those that NUT has for pixels, or that are common
/// elsewhere.
fn is_uncompressed(tag: [u8; 4]) -> bool {
    let mut reversed = tag;
    reversed.reverse();
    [tag, reversed].iter().any(|tag| match tag {
        [b'R', b'G', b'B', bits] | [b'B', b'G', b'R', bits] => {
            matches!(bits, 0 | 4 | 8 | 12 | 15 | 16 | 24 | 48 | b'A')
        }
        [b'A', b'B', b'G', b'R'] | [b'A', b'R', b'G', b'B'] => true,
        [b'R' | b'B', b'B' | b'R', b'A', 64] => true,
        b"B1W0" | b"B0W1" | b"B4BY" | b"R4BY" => true,
        [b'4', b'1' | b'2' | b'4', b'0'..=b'4', b'P'] => true,
        // How many planes there are, how the colors are halved, and the bits.
        [b'Y', b'1'..=b'4', 0 | 1 | 10 | 11, 8..=16] => true,
        [b'G', b'3' | b'4', 0, 8..=16] => true,
        [b'X', b'Y', b'Z', 36] | [b'P', b'A', b'L', 8] => true,
        // The filter of a camera.
        [0xba, b'R' | b'G' | b'B', b'R' | b'G' | b'B', 8 | 16] => true,
        b"NV12" | b"NV21" | b"Y800" | b"Y8  " | b"GREY" | b"YV16" | b"YV24" | b"YVYU" | b"VYUY"
        | b"HDYC" | b"2vuy" | b"yuvs" | b"I422" | b"I444" | b"I411" | b"I440" | b"I410"
        | b"YVU9" | b"YUV9" | b"AYUV" => true,
        _ => false,
    })
}

fn sound_codec(tag: [u8; 4], channels: u32) -> (Codec, Option<PcmFormat>) {
    let pcm = |kind: u8, bits: u8, is_big_endian| {
        let format = PcmFormat {
            bits: bits.into(),
            is_float: kind == b'F',
            is_signed: kind != b'U',
            is_big_endian: is_big_endian && bits > 8,
        };
        (Codec::Pcm, Some(format))
    };
    let codec = match tag {
        [
            b'P',
            kind @ (b'S' | b'U' | b'F'),
            order,
            bits @ (8 | 16 | 24 | 32 | 64),
        ] if order == b'D' || order == b'P' && channels == 1 => {
            return pcm(kind, bits, false);
        }
        [
            bits @ (8 | 16 | 24 | 32 | 64),
            order,
            kind @ (b'S' | b'U' | b'F'),
            b'P',
        ] if order == b'D' || order == b'P' && channels == 1 => {
            return pcm(kind, bits, true);
        }
        [b'A', b'L', b'A', b'W'] => Codec::ALaw,
        [b'U', b'L', b'A', b'W'] => Codec::MuLaw,
        [b'M', b'P', b'3', b' '] => Codec::Mp3,
        [b'O', b'p', b'u', b's'] => Codec::Opus,
        [low, high, 0, 0] => match u16::from_le_bytes([low, high]) {
            1 => return pcm(b'S', 16, false),
            3 => return pcm(b'F', 32, false),
            6 => Codec::ALaw,
            7 | 0x6c75 => Codec::MuLaw,
            0x130 => Codec::Sipr,
            0x270 => Codec::Atrac3,
            0x4653 => Codec::FlashAdpcm,
            0x566f => Codec::Vorbis,
            0xa109 => Codec::Speex,
            0xf1ac => Codec::Flac,
            tag => windows::sound_codec(tag),
        },
        _ => Codec::Other,
    };
    (codec, None)
}

/// FFmpeg can have the size of each header of Theora in 16 bits before it. Returns
/// them as in Matroska.
fn joined_headers(config: &[u8]) -> Option<Vec<u8>> {
    let mut headers = Vec::new();
    let mut rest = config;
    while let Some((&size, after)) = rest.split_first_chunk() {
        let header;
        (header, rest) = after.split_at_checked(u16::from_be_bytes(size).into())?;
        headers.push(header);
    }
    let [first, second, third] = headers[..] else {
        return None;
    };
    // The first one starts with its type and the name of the codec.
    if !matches!(first.first(), Some(1 | 0x80)) || !rest.is_empty() {
        return None;
    }
    let mut out = vec![2];
    for header in [first, second] {
        out.resize(out.len() + header.len() / 255, 255);
        out.push((header.len() % 255) as u8);
    }
    for header in [first, second, third] {
        out.extend(header);
    }
    Some(out)
}

/// The pages of DVB subtitles, as FFmpeg stores them: two numbers for each, and for
/// a single one maybe what it is for.
fn dvb_pages(config: &[u8]) -> Vec<SubtitlePage> {
    let size = if config.len() % 5 == 0 { 5 } else { 4 };
    let pages = config.chunks_exact(size).map(|page| SubtitlePage {
        language: None,
        kind: match page.get(4) {
            Some(0x20..=0x26) => SubtitlePageKind::HearingImpaired,
            _ => SubtitlePageKind::Normal,
        },
        number: u16::from_be_bytes([page[0], page[1]]),
        ancillary: Some(u16::from_be_bytes([page[2], page[3]])),
    });
    pages.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tags() {
        for (tag, codec) in [
            (*b"H264", Codec::H264),
            (*b"XVID", Codec::Mpeg4Video),
            (*b"mpg1", Codec::Mpeg1Video),
            (*b"RGB\x18", Codec::Uncompressed),
            (*b"\x10RGB", Codec::Uncompressed),
            (*b"RGBA", Codec::Uncompressed),
            (*b"Y3\x0b\x0a", Codec::Uncompressed),
            (*b"\x0a\x0b3Y", Codec::Uncompressed),
            (*b"422P", Codec::Uncompressed),
            (*b"I420", Codec::Uncompressed),
            (*b"SNOW", Codec::Other),
            ([0; 4], Codec::Other),
        ] {
            assert_eq!(video_codec(tag), codec, "{tag:?}");
        }
        let (codec, pcm) = sound_codec([24, b'D', b'S', b'P'], 2);
        let pcm = pcm.unwrap();
        assert_eq!((codec, pcm.bits), (Codec::Pcm, 24));
        assert!(pcm.is_big_endian && pcm.is_signed && !pcm.is_float);
        assert_eq!(sound_codec(*b"PSP\x10", 2).0, Codec::Other);
        assert_eq!(sound_codec([0x55, 0, 0, 0], 2).0, Codec::Mp3);
    }

    #[test]
    fn configurations() {
        let config = [&[0, 2, 0x80, 1, 0, 1, 7, 0, 3][..], &[4; 3]].concat();
        let expected = [2, 2, 1, 0x80, 1, 7, 4, 4, 4];
        assert_eq!(joined_headers(&config).unwrap(), expected);
        assert_eq!(joined_headers(&expected), None);

        let stream = Stream {
            class: 1,
            tag: vec![0xac, 0xf1],
            config: vec![5; 34],
            details: [96000, 2, 1, 0],
            ..Stream::default()
        };
        let track = track(&stream);
        assert_eq!(
            (track.codec(), track.format_tag()),
            (Codec::Flac, Some(0xf1ac))
        );
        assert_eq!(track.audio().unwrap().sample_rate, 48000);
        assert_eq!(track.config().unwrap()[..9], *b"fLaC\x80\0\0\x22\x05");
    }
}
