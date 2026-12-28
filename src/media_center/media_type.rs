//! What Windows says about the contents of a stream (`AM_MEDIA_TYPE`): a type, a
//! subtype and a format, such as `WAVEFORMATEX`.

use crate::asf::header::{Guid, guid};
use crate::windows::{Bitmap, Wave, u32_at, video_codec};
use crate::{Codec, Track, TrackKind, VideoInfo};

/// Numbers of 32 bits, such as four letters, become an identifier with this end.
const fn from_number(number: u32) -> Guid {
    guid(number, 0, 0x0010, 0x8000_00aa_0038_9b71)
}

const AUDIO: Guid = from_number(u32::from_le_bytes(*b"auds"));
/// The same in DVR-MS.
const AUDIO_IN_ASF: Guid = guid(0x31178c9d, 0x03e1, 0x4528, 0xb582_3df9_db22_f503);
const VIDEO: Guid = from_number(u32::from_le_bytes(*b"vids"));
const PES: Guid = guid(0xe06d8020, 0xdb46, 0x11cf, 0xb4d1_0080_5f6c_bbea);
const CAPTION: Guid = guid(0xb88b8a89, 0xb049, 0x4c80, 0xadcf_5898_985e_22c1);
const LINE_21: Guid = guid(0x670aea80, 0x3a82, 0x11d0, 0xb79b_00aa_0037_67a7);

const DVB_SUBTITLE: Guid = guid(0x34ffcbc3, 0xd5b3, 0x4171, 0x9002_d4c6_0301_697f);
const TELETEXT: Guid = guid(0xf72a76e3, 0xeb0a, 0x11d0, 0xace4_0000_c0cc_16ba);
/// Captions of both kinds.
const DTV_CAPTION: Guid = guid(0xf52addaa, 0x36f0, 0x43f5, 0x95ea_6d86_6484_262a);
const BYTE_PAIR: Guid = guid(0x6e8d4a22, 0x310c, 0x11d0, 0xb79a_00aa_0037_67a7);

const MPEG_2_VIDEO: Guid = guid(0xe06d8026, 0xdb46, 0x11cf, 0xb4d1_0080_5f6c_bbea);
const MPEG_2_AUDIO: Guid = guid(0xe06d802b, 0xdb46, 0x11cf, 0xb4d1_0080_5f6c_bbea);
const AC_3: Guid = guid(0xe06d802c, 0xdb46, 0x11cf, 0xb4d1_0080_5f6c_bbea);
const DTS: Guid = guid(0xe06d8033, 0xdb46, 0x11cf, 0xb4d1_0080_5f6c_bbea);
const E_AC_3: Guid = guid(0xa7fb87af, 0x2d02, 0x42fb, 0xa4d4_05cd_9384_3bdd);
/// MPEG-1, for sound and video.
const MPEG_1: Guid = guid(0xe436eb81, 0x524f, 0x11ce, 0x9f53_0020_af0b_a770);

const WAVE: Guid = guid(0x05589f81, 0xc356, 0x11ce, 0xbf01_00aa_0055_595a);
const VIDEO_INFO: Guid = guid(0x05589f80, 0xc356, 0x11ce, 0xbf01_00aa_0055_595a);
const VIDEO_INFO_2: Guid = guid(0xf72a76a0, 0xeb0a, 0x11d0, 0xace4_0000_c0cc_16ba);
/// Starts in the same way as the one before.
const MPEG_2_INFO: Guid = guid(0xe06d80e3, 0xdb46, 0x11cf, 0xb4d1_0080_5f6c_bbea);

/// Subtypes of what went through a filter for protection, also if it is not
/// protected. The actual subtype and the type of the format are at the end of the
/// format then.
const FILTERED: [Guid; 2] = [
    guid(0x46adbd28, 0x6fd0, 0x4796, 0x93b2_155c_51dc_048d),
    guid(0xc4c4c4d0, 0x0049, 0x4e2b, 0x98fb_9537_f6ce_516d),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MediaType {
    kind: Guid,
    subtype: Guid,
    format_kind: Guid,
    format: Vec<u8>,
}

/// How to read a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reading {
    /// Frames and pictures start anywhere.
    Frames,
    /// Each part is a packet.
    Whole,
    DvbSubtitle,
    Teletext,
    Captions,
}

impl MediaType {
    /// Reads it as it is stored in files.
    pub fn parse(data: &[u8]) -> Option<MediaType> {
        let id = |at: usize| data.get(at..)?.first_chunk().copied();
        let size = u32_at(data, 60)? as usize;
        let format = data.get(64..)?;
        let mut format = &format[..size.min(format.len())];
        let (mut subtype, mut format_kind) = (id(16)?, id(44)?);
        if FILTERED.contains(&subtype) {
            if let Some((rest, end)) = format.split_last_chunk::<32>() {
                format = rest;
                subtype = *end.first_chunk()?;
                format_kind = *end.last_chunk()?;
            }
        }
        Some(MediaType {
            kind: id(0)?,
            subtype,
            format_kind,
            format: format.to_vec(),
        })
    }

    /// Sound of which only the format is known.
    pub fn sound(format: Vec<u8>) -> MediaType {
        let tag = format
            .first_chunk()
            .map_or(0, |&tag| u16::from_le_bytes(tag));
        MediaType {
            kind: AUDIO,
            subtype: from_number(tag.into()),
            format_kind: WAVE,
            format,
        }
    }

    /// Video of which only `BITMAPINFOHEADER` is known.
    pub fn video(format: &[u8]) -> MediaType {
        const RATES: usize = 48;
        let fourcc = u32_at(format, 16).unwrap_or(0);
        MediaType {
            kind: VIDEO,
            subtype: from_number(fourcc),
            format_kind: VIDEO_INFO,
            format: [&[0; RATES], format].concat(),
        }
    }

    /// Makes a track. If the codec of video or sound is not known yet, it is
    /// `Codec::Other`.
    pub fn track(&self, id: u32) -> (Track, Reading) {
        let mut track = Track {
            id,
            label: Some(self.subtype),
            ..Track::default()
        };
        let number = u32_at(&self.subtype, 0).filter(|&n| from_number(n) == self.subtype);
        let reading = match (self.kind, self.subtype) {
            (AUDIO | AUDIO_IN_ASF, _) => {
                self.read_sound(&mut track, number);
                match track.codec {
                    // Frames of AAC without headers.
                    Codec::Aac if track.config.is_some() => Reading::Whole,
                    Codec::Aac | Codec::AacLatm | Codec::Mp3 => Reading::Frames,
                    Codec::Ac3 | Codec::Eac3 | Codec::Dts | Codec::Other => Reading::Frames,
                    _ => Reading::Whole,
                }
            }
            (VIDEO, _) => {
                self.read_video(&mut track, number);
                match track.codec {
                    Codec::Mpeg1Video | Codec::Mpeg2Video | Codec::Mpeg4Video => Reading::Frames,
                    Codec::H264 | Codec::Hevc | Codec::Vc1 | Codec::Other => Reading::Frames,
                    _ => Reading::Whole,
                }
            }
            (PES, DVB_SUBTITLE) => {
                track.codec = Codec::DvbSubtitle;
                Reading::DvbSubtitle
            }
            (CAPTION, TELETEXT) => {
                track.codec = Codec::Teletext;
                Reading::Teletext
            }
            (CAPTION, DTV_CAPTION) => {
                track.codec = Codec::Cea608;
                Reading::Captions
            }
            (LINE_21, BYTE_PAIR) => {
                track.codec = Codec::Cea608;
                Reading::Whole
            }
            _ => Reading::Whole,
        };
        (track, reading)
    }

    fn read_sound(&self, track: &mut Track, number: Option<u32>) {
        track.other_kind = Some(TrackKind::Audio);
        let wave = Wave::parse(&self.format).filter(|_| self.format_kind == WAVE);
        let tag = number.and_then(|number| u16::try_from(number).ok());
        track.codec = match self.subtype {
            MPEG_2_AUDIO | MPEG_1 => Codec::Mp3,
            AC_3 => Codec::Ac3,
            E_AC_3 => Codec::Eac3,
            DTS => Codec::Dts,
            _ => {
                let mut format = self.format.clone();
                if let (Some(tag), Some(start)) = (tag, format.first_chunk_mut()) {
                    *start = tag.to_le_bytes();
                }
                match (tag, Wave::parse(&format)) {
                    (Some(0x1ff), _) => Codec::AacLatm,
                    // With ADTS headers.
                    (Some(0x1600 | 0x1610), _) => Codec::Aac,
                    (Some(_), Some(wave)) => wave.codec,
                    _ => Codec::Other,
                }
            }
        };
        let Some(wave) = wave else {
            return;
        };
        track.format_tag = Some(tag.unwrap_or(wave.tag));
        track.windows_format = Some(self.format.clone());
        track.audio = Some(wave.info);
        let is_raw = track.codec == Codec::Aac && tag == Some(0xff);
        track.config = Some(wave.extra).filter(|extra| is_raw && extra.len() >= 2);
    }

    fn read_video(&self, track: &mut Track, number: Option<u32>) {
        track.other_kind = Some(TrackKind::Video);
        track.fourcc = number.map(u32::to_le_bytes);
        track.codec = match self.subtype {
            MPEG_2_VIDEO => Codec::Mpeg2Video,
            MPEG_1 => Codec::Mpeg1Video,
            _ => track.fourcc.map_or(Codec::Other, video_codec),
        };
        // The rectangles and rates before `BITMAPINFOHEADER`.
        let start = match self.format_kind {
            VIDEO_INFO => 48,
            VIDEO_INFO_2 | MPEG_2_INFO => 72,
            _ => return,
        };
        let format = self.format.get(start..).unwrap_or(&[]);
        if let Some(bitmap) = Bitmap::parse(format) {
            track.windows_format = Some(format.to_vec());
            track.video = Some(VideoInfo {
                width: bitmap.width,
                height: bitmap.height,
                pixel_aspect: None,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(kind: Guid, subtype: Guid, format_kind: Guid, format: &[u8]) -> Vec<u8> {
        let mut data = [kind, subtype].concat();
        data.extend([0; 12]);
        data.extend(format_kind);
        data.extend((format.len() as u32).to_le_bytes());
        data.extend(format);
        data
    }

    fn track(data: &[u8]) -> (Track, Reading) {
        MediaType::parse(data).unwrap().track(7)
    }

    #[test]
    fn sound() {
        let wave = |tag: u16| {
            let mut wave = tag.to_le_bytes().to_vec();
            wave.extend([
                2, 0, 0x80, 0xbb, 0, 0, 0, 0, 0, 0, 0, 0, 16, 0, 2, 0, 0x11, 0x90,
            ]);
            wave
        };
        // The codec is behind the format, because it went through a filter.
        let format = [&wave(0x50)[..], &AC_3, &WAVE].concat();
        let (found, reading) = track(&stored(AUDIO, FILTERED[0], [1; 16], &format));
        assert_eq!((found.codec, reading), (Codec::Ac3, Reading::Frames));
        assert_eq!(found.audio.unwrap().sample_rate, 48000);
        assert_eq!(found.id, 7);
        for (tag, codec, has_config) in [
            (0xff, Codec::Aac, true),
            (0x1610, Codec::Aac, false),
            (0x1602, Codec::AacLatm, false),
            (0x2000, Codec::Ac3, false),
            (0x7777, Codec::Other, false),
        ] {
            let data = stored(AUDIO_IN_ASF, from_number(tag), WAVE, &wave(0));
            let (found, reading) = track(&data);
            assert_eq!((found.codec, found.config.is_some()), (codec, has_config));
            assert_eq!(reading == Reading::Whole, has_config);
            assert_eq!(found.kind(), TrackKind::Audio);
        }
    }

    #[test]
    fn video_and_others() {
        let mut format = vec![0; 72 + 40];
        (format[72 + 4], format[72 + 8]) = (64, 48);
        let h264 = from_number(u32::from_le_bytes(*b"H264"));
        for (subtype, codec) in [(MPEG_2_VIDEO, Codec::Mpeg2Video), (h264, Codec::H264)] {
            let (found, reading) = track(&stored(VIDEO, subtype, MPEG_2_INFO, &format));
            assert_eq!((found.codec, reading), (codec, Reading::Frames));
            let video = found.video.unwrap();
            assert_eq!((video.width, video.height), (64, 48));
        }
        let (found, _) = track(&stored(LINE_21, BYTE_PAIR, [0; 16], &[]));
        assert_eq!(found.codec, Codec::Cea608);
        let (found, reading) = track(&stored([9; 16], [8; 16], [0; 16], &[]));
        assert_eq!((found.kind(), reading), (TrackKind::Other, Reading::Whole));
        assert_eq!(found.label, Some([8; 16]));
        assert_eq!(MediaType::parse(&[0; 63]), None);
    }
}
